//! One glyph's outline as the GPU reads it: quadratic Béziers in font units (y up), split into
//! xy-monotone pieces, CoreText's dilation pieces and bevel connectors, filed into row bands.
//!
//! The monotone split and the bands port windfoil-algorithm's `geometry.js` and `bands.js`
//! (Apache-2.0). Dilation is CoreGraphics' (see `text/macos/smoothing.rs`): every monotone piece
//! moves by the signs of its direction, sides ±r, tops +2r, bottoms not at all, and straight
//! bevels join the moved pieces. The moves are a code per piece, so one record serves every
//! radius and the shader applies `r` per pixel. A connector is a line between two moved copies of
//! one point, owned by a single band.

use std::cell::RefCell;

use swash::zeno::Command;

/// A flat quadratic: x0, y0, cx, cy, x1, y1.
type Quad = [f64; 6];

/// Reusable per-thread scratch buffers for [`build`], avoiding ~30-40 heap allocations per glyph.
#[derive(Default)]
struct Scratch {
    contours: Vec<Quad>,
    contour_ranges: Vec<(usize, usize)>,
    elements: Vec<Element>,
    pieces: Vec<(Quad, u32)>,
    buckets: Vec<Vec<(usize, f64)>>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

/// Pieces per band the bands aim for.
const TARGET_PER_BAND: usize = 10;
const MAX_BANDS: usize = 64;
/// Bands with more elements than this sort them by right edge, so the shader stops early.
pub(crate) const SORT_MIN: usize = 4;
/// Marks a connector in an element's code word.
pub(crate) const CONNECTOR: u32 = 1 << 8;

/// A built record, positions relative to its own first texel.
pub(crate) struct Built {
    pub texels: Vec<[u32; 4]>,
    /// Ink box in font units before dilation: x0, y0, x1, y1 (y up).
    pub bbox: [f32; 4],
    /// Font units per em.
    pub upem: f32,
}

/// Builds `commands` (y up, `unit` font units each) leaning `skew` (tan of the oblique angle),
/// or None for an empty outline.
pub(crate) fn build(commands: impl Iterator<Item = Command>, unit: f64, skew: f64) -> Option<Built> {
    SCRATCH.with_borrow_mut(|s| {
        contours_into(commands, unit, skew, &mut s.contours, &mut s.contour_ranges);
        if s.contours.is_empty() {
            return None;
        }
        let mut area = 0.0f64;
        let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for q in &s.contours {
            area += 2.0 * (q[0] * q[3] - q[1] * q[2])
                + (q[0] * q[5] - q[1] * q[4])
                + 2.0 * (q[2] * q[5] - q[3] * q[4]);
            bbox = [
                bbox[0].min(q[0]).min(q[2]).min(q[4]),
                bbox[1].min(q[1]).min(q[3]).min(q[5]),
                bbox[2].max(q[0]).max(q[2]).max(q[4]),
                bbox[3].max(q[1]).max(q[3]).max(q[5]),
            ];
        }
        if area < 0.0 {
            for &(start, end) in &s.contour_ranges {
                let slice = &mut s.contours[start..end];
                slice.reverse();
                for q in slice {
                    *q = [q[4], q[5], q[2], q[3], q[0], q[1]];
                }
            }
        }
        s.elements.clear();
        for &(start, end) in &s.contour_ranges {
            dilation_elements(&s.contours[start..end], &mut s.pieces, &mut s.elements);
        }
        (bbox[2] >= bbox[0] && bbox[3] >= bbox[1]).then(|| Built {
            texels: bands(&s.elements, bbox[1], bbox[3], &mut s.buckets),
            bbox: bbox.map(|v| v as f32),
            upem: 0.0,
        })
    })
}

/// One drawn element: a moved monotone piece, or a connector at `q[0..2]`.
struct Element {
    q: Quad,
    code: u32,
}

impl Element {
    fn connector(&self) -> bool { self.code & CONNECTOR != 0 }
    fn y_range(&self) -> (f64, f64) { (self.q[1].min(self.q[5]), self.q[1].max(self.q[5])) }
    fn x_max(&self) -> f64 { self.q[0].max(self.q[2]).max(self.q[4]) }
}

/// The contours of `commands` as flat quads + contour slices, cubics split into quads within a
/// tenth of a font unit, each closed by a line back to its start.
fn contours_into(
    commands: impl Iterator<Item = Command>,
    unit: f64,
    skew: f64,
    out: &mut Vec<Quad>,
    ranges: &mut Vec<(usize, usize)>,
) {
    out.clear();
    ranges.clear();
    let p = |v: swash::zeno::Point| [(v.x as f64 + v.y as f64 * skew) * unit, v.y as f64 * unit];
    let (mut cur, mut start, mut open, mut c_start) = ([0.0; 2], [0.0; 2], false, 0usize);
    let close = |out: &mut Vec<Quad>, ranges: &mut Vec<(usize, usize)>, c_start: usize, cur: [f64; 2], start: [f64; 2]| {
        if out.len() > c_start {
            out.push([cur[0], cur[1], (cur[0] + start[0]) / 2.0, (cur[1] + start[1]) / 2.0, start[0], start[1]]);
            ranges.push((c_start, out.len()));
        }
    };
    for command in commands {
        match command {
            Command::MoveTo(a) => {
                if open { close(out, ranges, c_start, cur, start); }
                (cur, start, open, c_start) = (p(a), p(a), true, out.len());
            }
            Command::LineTo(a) => {
                let a = p(a);
                if open { out.push([cur[0], cur[1], (cur[0] + a[0]) / 2.0, (cur[1] + a[1]) / 2.0, a[0], a[1]]); }
                cur = a;
            }
            Command::QuadTo(c1, a) => {
                let (c1, a) = (p(c1), p(a));
                if open { out.push([cur[0], cur[1], c1[0], c1[1], a[0], a[1]]); }
                cur = a;
            }
            Command::CurveTo(c1, c2, a) => {
                let (c1, c2, a) = (p(c1), p(c2), p(a));
                if open { cubic_quads([cur, c1, c2, a], out); }
                cur = a;
            }
            Command::Close => {
                if open { close(out, ranges, c_start, cur, start); }
                (cur, open) = (start, false);
            }
        }
    }
    if open { close(out, ranges, c_start, cur, start); }
}

/// A cubic as quadratics, as many as keep the error under `TOLERANCE` font units.
fn cubic_quads(p: [[f64; 2]; 4], out: &mut Vec<Quad>) {
    const TOLERANCE: f64 = 0.1;
    // The error of one quadratic is √3/36 of the third difference.
    let d = [p[3][0] - 3.0 * p[2][0] + 3.0 * p[1][0] - p[0][0], p[3][1] - 3.0 * p[2][1] + 3.0 * p[1][1] - p[0][1]];
    let err = (d[0] * d[0] + d[1] * d[1]).sqrt() * 3f64.sqrt() / 36.0;
    let n = ((err / TOLERANCE).cbrt().ceil() as usize).clamp(1, 16);
    let at = |t: f64| {
        let u = 1.0 - t;
        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        [0, 1].map(|k| w[0] * p[0][k] + w[1] * p[1][k] + w[2] * p[2][k] + w[3] * p[3][k])
    };
    let tangent = |t: f64| {
        let u = 1.0 - t;
        [0, 1].map(|k| 3.0 * (u * u * (p[1][k] - p[0][k]) + 2.0 * u * t * (p[2][k] - p[1][k]) + t * t * (p[3][k] - p[2][k])))
    };
    for i in 0..n {
        let (t0, t1) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
        let (a, b) = (at(t0), at(t1));
        // The control point where the end tangents of the segment meet; their midpoint estimate
        // when they're parallel.
        let (ta, tb) = (tangent(t0), tangent(t1));
        let den = ta[0] * tb[1] - ta[1] * tb[0];
        let c = if den.abs() > 1e-12 {
            let s = ((b[0] - a[0]) * tb[1] - (b[1] - a[1]) * tb[0]) / den;
            [a[0] + ta[0] * s, a[1] + ta[1] * s]
        } else {
            let m = at((t0 + t1) / 2.0);
            [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
        };
        // A control point far off the chord means an inflection: the midpoint fit is safer.
        let chord = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        let off = ((c[0] - (a[0] + b[0]) / 2.0).powi(2) + (c[1] - (a[1] + b[1]) / 2.0).powi(2)).sqrt();
        let c = if den.abs() > 1e-12 && off <= chord * 2.0 { c } else {
            let m = at((t0 + t1) / 2.0);
            [2.0 * m[0] - (a[0] + b[0]) / 2.0, 2.0 * m[1] - (a[1] + b[1]) / 2.0]
        };
        out.push([a[0], a[1], c[0], c[1], b[0], b[1]]);
    }
}

/// A contour's moved pieces and the bevels between them. The last piece is the closing line, or
/// a point where the contour already ended on its start: CoreGraphics moves that point up by r
/// alone, which shapes the bevel at the start.
fn dilation_elements(contour: &[Quad], pieces: &mut Vec<(Quad, u32)>, out: &mut Vec<Element>) {
    if contour.is_empty() {
        return;
    }
    pieces.clear();
    for q in contour {
        let degenerate = q[0] == q[4] && q[1] == q[5];
        if degenerate {
            pieces.push((*q, code(0, 1)));
            continue;
        }
        let mut split = [[0.0f64; 6]; 3];
        let count = monotone(q, &mut split);
        for &s in &split[..count] {
            pieces.push((s, direction_code(&s)));
        }
    }
    let n = pieces.len();
    for i in 0..n {
        let (q, c) = pieces[i];
        if q[1] != q[3] || q[1] != q[5] {
            out.push(Element { q, code: c | c << 4 });
        }
        let next = pieces[(i + 1) % n].1;
        if next != c {
            out.push(Element { q: [q[4], q[5], q[4], q[5], q[4], q[5]], code: c | next << 4 | CONNECTOR });
        }
    }
}

/// The move code of x step `x` (-1..=1) and y step `y` (0..=2), in r: `x + 1` in bits 0-1, `y`
/// in bits 2-3.
fn code(x: i32, y: i32) -> u32 {
    ((x + 1) | y << 2) as u32
}

/// CoreGraphics' move for a piece: its x by the sign of its y travel, its y up by r less r times
/// the sign of its x travel, signs taken in f32 as it takes them.
fn direction_code(q: &Quad) -> u32 {
    let sign = |v: f32| if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 };
    let (dx, dy) = ((q[4] as f32 - q[0] as f32), (q[5] as f32 - q[1] as f32));
    code(sign(dy), 1 - sign(dx))
}

fn extremum_t(p0: f64, p1: f64, p2: f64) -> Option<f64> {
    let a = p0 - 2.0 * p1 + p2;
    if a == 0.0 {
        return None;
    }
    let t = (p0 - p1) / a;
    (t > 0.0 && t < 1.0).then_some(t)
}

fn subdivide(q: &Quad, t: f64) -> (Quad, Quad) {
    let lerp = |a: f64, b: f64| a + (b - a) * t;
    let (x01, y01, x12, y12) = (lerp(q[0], q[2]), lerp(q[1], q[3]), lerp(q[2], q[4]), lerp(q[3], q[5]));
    let (xm, ym) = (lerp(x01, x12), lerp(y01, y12));
    ([q[0], q[1], x01, y01, xm, ym], [xm, ym, x12, y12, q[4], q[5]])
}

/// `geometry.js` `pushMonotonePieces`: `q` split at its x and y extrema into `out` (at most 3).
fn monotone(q: &Quad, out: &mut [Quad; 3]) -> usize {
    let (tx, ty) = (extremum_t(q[0], q[2], q[4]), extremum_t(q[1], q[3], q[5]));
    let (first, second) = match (tx, ty) {
        (Some(a), Some(b)) => (Some(a.min(b)), Some(a.max(b))),
        (a, b) => (a.or(b), None),
    };
    let mut rest = *q;
    let mut consumed = 0.0;
    let mut len = 0;
    for t in [first, second].into_iter().flatten() {
        let local = (t - consumed) / (1.0 - consumed);
        if !(local > 0.0 && local < 1.0) {
            continue;
        }
        let (l, r) = subdivide(&rest, local);
        out[len] = l;
        len += 1;
        rest = r;
        consumed = t;
    }
    out[len] = rest;
    len + 1
}

/// The record's texels: a header `[band base, band count, y0, 1 / band height]`, one texel per
/// band `[first element, count]`, then each band's elements, two texels each:
/// `[p0, p1]`, `[p2, code, right edge]`. Element and band offsets are relative to the header.
fn bands(elements: &[Element], y0: f64, y1: f64, buckets: &mut Vec<Vec<(usize, f64)>>) -> Vec<[u32; 4]> {
    let n = elements.len();
    let r = if n <= TARGET_PER_BAND { 1 } else { n.div_ceil(TARGET_PER_BAND).min(MAX_BANDS) };
    let inv_h = if r > 1 && y1 > y0 { r as f64 / (y1 - y0) } else { 0.0 };
    let r = if inv_h == 0.0 { 1 } else { r };
    let band = |y: f64| if inv_h == 0.0 { 0 } else { (((y - y0) * inv_h).floor().max(0.0) as usize).min(r - 1) };
    if buckets.len() < r {
        buckets.resize_with(r, Vec::new);
    }
    for bucket in &mut buckets[..r] {
        bucket.clear();
    }
    let mut total_entries = 0usize;
    for (k, e) in elements.iter().enumerate() {
        let (lo, hi) = e.y_range();
        let xmax = e.x_max();
        if e.connector() {
            buckets[band(lo)].push((k, xmax));
            total_entries += 1;
            continue;
        }
        let b0 = band(lo);
        let b1 = band(hi);
        for bucket in &mut buckets[b0..=b1] {
            bucket.push((k, xmax));
        }
        total_entries += b1 - b0 + 1;
    }
    let f = |v: f64| (v as f32).to_bits();
    let mut texels = Vec::with_capacity(1 + r + total_entries * 2);
    texels.push([1, r as u32, f(y0), (inv_h as f32).to_bits()]);
    texels.resize(1 + r, [0; 4]);
    for (b, bucket) in buckets[..r].iter_mut().enumerate() {
        if bucket.len() > SORT_MIN {
            bucket.sort_by(|a, c| c.1.total_cmp(&a.1));
        }
        texels[1 + b] = [texels.len() as u32, bucket.len() as u32, 0, 0];
        for &(k, xmax) in bucket.iter() {
            let e = &elements[k];
            texels.push([f(e.q[0]), f(e.q[1]), f(e.q[2]), f(e.q[3])]);
            texels.push([f(e.q[4]), f(e.q[5]), e.code, f(xmax)]);
        }
    }
    texels
}
