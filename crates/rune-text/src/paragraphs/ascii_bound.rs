//! Fail-closed, font-table-proven upper bound on shaped width for printable ASCII (`0x20..0x7f`).
//!
//! Reads unkerned advances from `hmtx`/`GlyphMetrics` at the exact resolved font size and
//! variation coordinates, then bounds every active OpenType `GSUB`, `GPOS`, and legacy `kern`
//! lookup that can touch printable ASCII (or glyphs substituted from it). Any AAT/tracking table
//! (`morx`/`mort`/`kerx`/`trak`), device-table adjustment, synthetic bold, tracking, or unverified
//! lookup returns `None` so callers fall back to exact Parley shaping.

use rune_core::HashSet as FxHashSet;
use rune_core::tok::TextStyle;
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::metrics::GlyphMetrics;
use skrifa::raw::tables::gpos::{PairPos, PositionSubtables, SinglePos, ValueFormat};
use skrifa::raw::tables::gsub::{SingleSubst, SubstitutionSubtables};
use skrifa::raw::tables::kern::SubtableKind as KernKind;
use skrifa::raw::tables::layout::{
    ChainedSequenceContext, CoverageTable, Feature, FeatureList, FeatureVariations, LangSys,
    ScriptList, SequenceContext,
};
use skrifa::raw::{FontRef, ReadError, TableProvider};
use skrifa::{GlyphId16, MetadataProvider, Tag};

use crate::layout::tabular::tables::active_feature_tags;

/// Computes per-byte (`0x20..0x7f`) upper-bound horizontal advances in device px for a single-run
/// printable ASCII face, or `None` if the face's tables cannot be conservatively bounded.
pub(super) fn compute_upper_advance(
    font_data: &[u8],
    font_index: u32,
    coords: &[i16],
    font_size: f32,
    embolden: bool,
    style: TextStyle,
) -> Option<[f32; 95]> {
    if style.tracking != 0.0 || embolden || !font_size.is_finite() || font_size <= 0.0 {
        return None;
    }
    let font = FontRef::from_index(font_data, font_index).ok()?;
    for table in [b"morx", b"mort", b"kerx", b"trak"] {
        if font.table_data(Tag::new(table)).is_some() {
            return None;
        }
    }
    let upem = f32::from(font.head().ok()?.units_per_em());
    if upem <= 0.0 {
        return None;
    }
    let px_per_unit = font_size / upem;
    let loc: Vec<NormalizedCoord> = coords
        .iter()
        .copied()
        .map(NormalizedCoord::from_bits)
        .collect();
    let metrics = GlyphMetrics::new(&font, Size::new(font_size), LocationRef::new(&loc));
    let charmap = font.charmap();
    let adv_of = |g: GlyphId16| -> Option<f32> {
        let a = metrics.advance_width(g.into())?;
        (a.is_finite() && a >= 0.0).then_some(a)
    };

    let mut ascii_gids = [GlyphId16::new(0); 95];
    // `Some(slot)` iff `g` is mapped by exactly one ASCII byte and never produced by GSUB;
    // `None` (or absent) routes `kern`/`GPOS` deltas on `g` into `global_extra`.
    let mut gid_owner: rune_core::HashMap<GlyphId16, Option<usize>> = Default::default();
    let mut reachable: FxHashSet<GlyphId16> = Default::default();
    let mut max_adv: rune_core::HashMap<GlyphId16, f64> = Default::default();
    for (slot, byte) in (0x20u8..0x7f).enumerate() {
        let gid = u16::try_from(charmap.map(byte as char)?.to_u32()).ok()?;
        let g16 = GlyphId16::new(gid);
        let adv = adv_of(g16)?;
        ascii_gids[slot] = g16;
        gid_owner
            .entry(g16)
            .and_modify(|owner| *owner = None)
            .or_insert(Some(slot));
        reachable.insert(g16);
        max_adv.insert(g16, f64::from(adv));
    }

    let active_tags = active_feature_tags(style);

    if font.table_data(Tag::new(b"GSUB")).is_some() {
        let gsub = font.gsub().ok()?;
        let sl = gsub.script_list().ok()?;
        let fl = gsub.feature_list().ok()?;
        let ll = gsub.lookup_list().ok()?;
        let lookups = ll.lookups();
        let mut active_lookups =
            collect_lookups(&sl, &fl, gsub.feature_variations(), &active_tags)?;
        let mut active_set: FxHashSet<u16> = active_lookups.iter().copied().collect();

        // Phase 1: fixed-point reachability over active + contextually-invoked GSUB lookups in
        // ascending OpenType order. Fails closed on Alternate, Reverse, or expanding MultipleSubst.
        loop {
            let prev_reachable = reachable.len();
            let prev_lookups = active_lookups.len();
            let mut new_lookups = Vec::new();
            for &idx in &active_lookups {
                let lookup = lookups.get(idx as usize).ok()?;
                match lookup.subtables().ok()? {
                    SubstitutionSubtables::EmptyExtension => {}
                    SubstitutionSubtables::Single(subs) => {
                        let snapshot: Vec<GlyphId16> = reachable.iter().copied().collect();
                        for sub in subs.iter() {
                            let sub = sub.ok()?;
                            for &g in &snapshot {
                                if let Some(next) = single_subst_target(&sub, g)? {
                                    let adv = adv_of(next)?;
                                    max_adv.entry(next).or_insert(f64::from(adv));
                                    if next != g {
                                        gid_owner.insert(next, None);
                                    }
                                    reachable.insert(next);
                                }
                            }
                        }
                    }
                    SubstitutionSubtables::Multiple(subs) => {
                        let snapshot: Vec<GlyphId16> = reachable.iter().copied().collect();
                        for sub in subs.iter() {
                            let sub = sub.ok()?;
                            let cov = sub.coverage().ok()?;
                            let seqs = sub.sequences();
                            for &g in &snapshot {
                                if let Some(i) = cov.get(g) {
                                    let seq = seqs.get(i as usize).ok()?;
                                    let outs = seq.substitute_glyph_ids();
                                    if outs.len() > 1 {
                                        return None;
                                    }
                                    if let Some(out_g) = outs.first() {
                                        let og = out_g.get();
                                        let adv = adv_of(og)?;
                                        max_adv.entry(og).or_insert(f64::from(adv));
                                        if og != g {
                                            gid_owner.insert(og, None);
                                        }
                                        reachable.insert(og);
                                    }
                                }
                            }
                        }
                    }
                    SubstitutionSubtables::Ligature(subs) => {
                        let snapshot: Vec<GlyphId16> = reachable.iter().copied().collect();
                        for sub in subs.iter() {
                            let sub = sub.ok()?;
                            let cov = sub.coverage().ok()?;
                            let sets = sub.ligature_sets();
                            for &g in &snapshot {
                                if let Some(i) = cov.get(g) {
                                    let set = sets.get(i as usize).ok()?;
                                    for lig in set.ligatures().iter() {
                                        let lig = lig.ok()?;
                                        if lig
                                            .component_glyph_ids()
                                            .iter()
                                            .all(|c| reachable.contains(&c.get()))
                                        {
                                            let lg = lig.ligature_glyph();
                                            let adv = adv_of(lg)?;
                                            max_adv.entry(lg).or_insert(f64::from(adv));
                                            gid_owner.insert(lg, None);
                                            reachable.insert(lg);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    SubstitutionSubtables::Contextual(subs) => {
                        for sub in subs.iter() {
                            collect_matching_seq_ctx(&sub.ok()?, &reachable, &mut new_lookups)?;
                        }
                    }
                    SubstitutionSubtables::ChainContextual(subs) => {
                        for sub in subs.iter() {
                            collect_matching_chain_ctx(&sub.ok()?, &reachable, &mut new_lookups)?;
                        }
                    }
                    SubstitutionSubtables::Alternate(subs) => {
                        for sub in subs.iter() {
                            let cov = sub.ok()?.coverage().ok()?;
                            if cov_intersects(&cov, &reachable) {
                                return None;
                            }
                        }
                    }
                    SubstitutionSubtables::Reverse(subs) => {
                        for sub in subs.iter() {
                            let cov = sub.ok()?.coverage().ok()?;
                            if cov_intersects(&cov, &reachable) {
                                return None;
                            }
                        }
                    }
                }
            }
            for idx in new_lookups {
                if active_set.insert(idx) {
                    active_lookups.push(idx);
                }
            }
            if active_lookups.len() != prev_lookups {
                active_lookups.sort_unstable();
            }
            if reachable.len() == prev_reachable && active_lookups.len() == prev_lookups {
                break;
            }
        }

        // Phase 2: relax per-glyph advance potential `max_adv` so every `1->1` rule satisfies
        // `max_adv[src] >= max_adv[dst]` and every `m->1` ligature satisfies
        // `sum(max_adv[comp]) >= max_adv[lg]`, holding regardless of lookup order or re-invocation.
        let mut single_edges: Vec<(GlyphId16, GlyphId16)> = Vec::new();
        let mut lig_rules: Vec<(Vec<GlyphId16>, GlyphId16)> = Vec::new();
        for &idx in &active_lookups {
            let lookup = lookups.get(idx as usize).ok()?;
            match lookup.subtables().ok()? {
                SubstitutionSubtables::Single(subs) => {
                    for sub in subs.iter() {
                        let sub = sub.ok()?;
                        for &g in &reachable {
                            if let Some(next) = single_subst_target(&sub, g)?
                                && next != g
                            {
                                single_edges.push((g, next));
                            }
                        }
                    }
                }
                SubstitutionSubtables::Multiple(subs) => {
                    for sub in subs.iter() {
                        let sub = sub.ok()?;
                        let cov = sub.coverage().ok()?;
                        let seqs = sub.sequences();
                        for &g in &reachable {
                            if let Some(i) = cov.get(g) {
                                let seq = seqs.get(i as usize).ok()?;
                                if let Some(out_g) = seq.substitute_glyph_ids().first() {
                                    let og = out_g.get();
                                    if og != g {
                                        single_edges.push((g, og));
                                    }
                                }
                            }
                        }
                    }
                }
                SubstitutionSubtables::Ligature(subs) => {
                    for sub in subs.iter() {
                        let sub = sub.ok()?;
                        let cov = sub.coverage().ok()?;
                        let sets = sub.ligature_sets();
                        for &g in &reachable {
                            if let Some(i) = cov.get(g) {
                                let set = sets.get(i as usize).ok()?;
                                for lig in set.ligatures().iter() {
                                    let lig = lig.ok()?;
                                    let comps = lig.component_glyph_ids();
                                    if comps.iter().all(|c| reachable.contains(&c.get())) {
                                        let mut all = Vec::with_capacity(1 + comps.len());
                                        all.push(g);
                                        all.extend(comps.iter().map(|c| c.get()));
                                        lig_rules.push((all, lig.ligature_glyph()));
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let max_iters = reachable.len().max(1) + 4;
        let mut converged = false;
        for _ in 0..max_iters {
            let mut changed = false;
            for &(src, dst) in &single_edges {
                let d = *max_adv.get(&dst)?;
                let s = max_adv.get_mut(&src)?;
                if d > *s {
                    *s = d;
                    changed = true;
                }
            }
            for (comps, lg) in &lig_rules {
                let lg_adv = *max_adv.get(lg)?;
                let mut comp_sum = 0.0f64;
                for c in comps {
                    comp_sum += *max_adv.get(c)?;
                }
                if lg_adv > comp_sum {
                    let share = if comps.len() == 1 {
                        lg_adv
                    } else {
                        (lg_adv / comps.len() as f64) * (1.0 + 1e-12)
                    };
                    for c in comps {
                        let cur = max_adv.get_mut(c)?;
                        if share > *cur {
                            *cur = share;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                converged = true;
                break;
            }
        }
        if !converged {
            return None;
        }
    }

    let mut per_char_extra = [0.0f32; 95];
    let mut global_extra = 0.0f32;
    let record_extra =
        |g: GlyphId16, delta: f32, sub_per_char: &mut [f32; 95], sub_global: &mut f32| {
            if let Some(&Some(slot)) = gid_owner.get(&g) {
                sub_per_char[slot] = sub_per_char[slot].max(delta);
            } else {
                *sub_global = sub_global.max(delta);
            }
        };

    if font.table_data(Tag::new(b"kern")).is_some() {
        let kern = font.kern().ok()?;
        let max_gid = reachable.iter().copied().max().unwrap_or(GlyphId16::new(0));
        for sub in kern.subtables() {
            let sub = sub.ok()?;
            if sub.is_state_machine() || sub.is_cross_stream() {
                return None;
            }
            let KernKind::Format0(f0) = sub.kind().ok()? else {
                return None;
            };
            let mut sub_per_char = [0.0f32; 95];
            let mut sub_global = 0.0f32;
            for pair in f0.pairs() {
                let v = pair.value();
                if v <= 0 {
                    continue;
                }
                let left = pair.left();
                let right = pair.right();
                if left <= max_gid
                    && right <= max_gid
                    && reachable.contains(&left)
                    && reachable.contains(&right)
                {
                    let delta = f32::from(v) * px_per_unit;
                    record_extra(left, delta, &mut sub_per_char, &mut sub_global);
                }
            }
            for (dst, src) in per_char_extra.iter_mut().zip(sub_per_char) {
                *dst += src;
            }
            global_extra += sub_global;
        }
    }

    if font.table_data(Tag::new(b"GPOS")).is_some() {
        let gpos = font.gpos().ok()?;
        let sl = gpos.script_list().ok()?;
        let fl = gpos.feature_list().ok()?;
        let ll = gpos.lookup_list().ok()?;
        let lookups = ll.lookups();
        let active = collect_lookups(&sl, &fl, gpos.feature_variations(), &active_tags)?;
        for idx in active {
            let lookup = lookups.get(idx as usize).ok()?;
            match lookup.subtables().ok()? {
                PositionSubtables::EmptyExtension => {}
                PositionSubtables::Single(subs) => {
                    let mut sub_per_char = [0.0f32; 95];
                    let mut sub_global = 0.0f32;
                    for sub in subs.iter() {
                        let sub = sub.ok()?;
                        match sub {
                            SinglePos::Format1(f1) => {
                                if f1.value_format().contains(ValueFormat::X_ADVANCE_DEVICE) {
                                    return None;
                                }
                                let dx = f1.value_record().x_advance().unwrap_or(0);
                                if dx > 0 {
                                    let cov = f1.coverage().ok()?;
                                    let delta = f32::from(dx) * px_per_unit;
                                    for &g in &reachable {
                                        if cov.get(g).is_some() {
                                            record_extra(
                                                g,
                                                delta,
                                                &mut sub_per_char,
                                                &mut sub_global,
                                            );
                                        }
                                    }
                                }
                            }
                            SinglePos::Format2(f2) => {
                                if f2.value_format().contains(ValueFormat::X_ADVANCE_DEVICE) {
                                    return None;
                                }
                                let cov = f2.coverage().ok()?;
                                let records = f2.value_records();
                                for &g in &reachable {
                                    if let Some(i) = cov.get(g) {
                                        let dx =
                                            records.get(i as usize).ok()?.x_advance().unwrap_or(0);
                                        if dx > 0 {
                                            let delta = f32::from(dx) * px_per_unit;
                                            record_extra(
                                                g,
                                                delta,
                                                &mut sub_per_char,
                                                &mut sub_global,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    for (dst, src) in per_char_extra.iter_mut().zip(sub_per_char) {
                        *dst += src;
                    }
                    global_extra += sub_global;
                }
                PositionSubtables::Pair(subs) => {
                    let mut sub_per_char = [0.0f32; 95];
                    let mut sub_global = 0.0f32;
                    for sub in subs.iter() {
                        let sub = sub.ok()?;
                        match sub {
                            PairPos::Format1(f1) => {
                                if f1.value_format1().contains(ValueFormat::X_ADVANCE_DEVICE)
                                    || f1.value_format2().contains(ValueFormat::X_ADVANCE_DEVICE)
                                {
                                    return None;
                                }
                                let cov = f1.coverage().ok()?;
                                let sets = f1.pair_sets();
                                for &g1 in &reachable {
                                    if let Some(i) = cov.get(g1) {
                                        let set = sets.get(i as usize).ok()?;
                                        for rec in set.pair_value_records().iter() {
                                            let rec = rec.ok()?;
                                            if !reachable.contains(&rec.second_glyph()) {
                                                continue;
                                            }
                                            let dx = i32::from(
                                                rec.value_record1().x_advance().unwrap_or(0),
                                            ) + i32::from(
                                                rec.value_record2().x_advance().unwrap_or(0),
                                            );
                                            if dx > 0 {
                                                let delta = dx as f32 * px_per_unit;
                                                record_extra(
                                                    g1,
                                                    delta,
                                                    &mut sub_per_char,
                                                    &mut sub_global,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            PairPos::Format2(f2) => {
                                if f2.value_format1().contains(ValueFormat::X_ADVANCE_DEVICE)
                                    || f2.value_format2().contains(ValueFormat::X_ADVANCE_DEVICE)
                                {
                                    return None;
                                }
                                let cov = f2.coverage().ok()?;
                                let cd1 = f2.class_def1().ok()?;
                                let cd2 = f2.class_def2().ok()?;
                                let class1_records = f2.class1_records();
                                let class2_used: Vec<u16> = {
                                    let set: FxHashSet<u16> =
                                        reachable.iter().map(|&g| cd2.get(g)).collect();
                                    set.into_iter().collect()
                                };
                                let mut c1_max: rune_core::HashMap<u16, f32> = Default::default();
                                for &g1 in &reachable {
                                    if cov.get(g1).is_none() {
                                        continue;
                                    }
                                    let c1 = cd1.get(g1);
                                    let delta = if let Some(&cached) = c1_max.get(&c1) {
                                        cached
                                    } else {
                                        let c1_rec = class1_records.get(c1 as usize).ok()?;
                                        let c2_recs = c1_rec.class2_records();
                                        let mut best = 0.0f32;
                                        for &c2 in &class2_used {
                                            let rec = c2_recs.get(c2 as usize).ok()?;
                                            let dx = i32::from(
                                                rec.value_record1().x_advance().unwrap_or(0),
                                            ) + i32::from(
                                                rec.value_record2().x_advance().unwrap_or(0),
                                            );
                                            if dx > 0 {
                                                best = best.max(dx as f32 * px_per_unit);
                                            }
                                        }
                                        c1_max.insert(c1, best);
                                        best
                                    };
                                    if delta > 0.0 {
                                        record_extra(g1, delta, &mut sub_per_char, &mut sub_global);
                                    }
                                }
                            }
                        }
                    }
                    for (dst, src) in per_char_extra.iter_mut().zip(sub_per_char) {
                        *dst += src;
                    }
                    global_extra += sub_global;
                }
                PositionSubtables::Cursive(subs) => {
                    for sub in subs.iter() {
                        let cov = sub.ok()?.coverage().ok()?;
                        if cov_intersects(&cov, &reachable) {
                            return None;
                        }
                    }
                }
                PositionSubtables::MarkToBase(subs) => {
                    for sub in subs.iter() {
                        let cov = sub.ok()?.mark_coverage().ok()?;
                        if cov_intersects(&cov, &reachable) {
                            return None;
                        }
                    }
                }
                PositionSubtables::MarkToLig(subs) => {
                    for sub in subs.iter() {
                        let cov = sub.ok()?.mark_coverage().ok()?;
                        if cov_intersects(&cov, &reachable) {
                            return None;
                        }
                    }
                }
                PositionSubtables::MarkToMark(subs) => {
                    for sub in subs.iter() {
                        let cov = sub.ok()?.mark1_coverage().ok()?;
                        if cov_intersects(&cov, &reachable) {
                            return None;
                        }
                    }
                }
                PositionSubtables::Contextual(subs) => {
                    let mut sink = Vec::new();
                    for sub in subs.iter() {
                        if collect_matching_seq_ctx(&sub.ok()?, &reachable, &mut sink)? {
                            return None;
                        }
                    }
                }
                PositionSubtables::ChainContextual(subs) => {
                    let mut sink = Vec::new();
                    for sub in subs.iter() {
                        if collect_matching_chain_ctx(&sub.ok()?, &reachable, &mut sink)? {
                            return None;
                        }
                    }
                }
            }
        }
    }

    let mut upper = [0.0f32; 95];
    for slot in 0..95 {
        // 1/64 px per glyph covers HarfBuzz 26.6 fixed-point + f32 accumulation rounding.
        let base = *max_adv.get(&ascii_gids[slot])? as f32;
        upper[slot] = base + per_char_extra[slot] + global_extra + (1.0 / 64.0);
    }
    Some(upper)
}

fn collect_lookups(
    script_list: &ScriptList<'_>,
    feature_list: &FeatureList<'_>,
    feature_variations: Option<Result<FeatureVariations<'_>, ReadError>>,
    active_tags: &[Tag],
) -> Option<Vec<u16>> {
    let f_data = feature_list.offset_data();
    let f_records = feature_list.feature_records();
    let mut active_features: FxHashSet<u16> = Default::default();

    for (fi, rec) in f_records.iter().enumerate() {
        if active_tags.contains(&rec.feature_tag()) {
            active_features.insert(u16::try_from(fi).ok()?);
        }
    }

    // HarfRust applies every LangSys `requiredFeatureIndex` (!= 0xFFFF) independently of the
    // feature-tag allowlist, so include every Script/LangSys required feature and its variations.
    let s_data = script_list.offset_data();
    let mut add_required = |ls: LangSys<'_>| -> Option<()> {
        let req = ls.required_feature_index();
        if req != 0xFFFF {
            if (req as usize) >= f_records.len() {
                return None;
            }
            active_features.insert(req);
        }
        Some(())
    };
    for srec in script_list.script_records() {
        let script = srec.script(s_data).ok()?;
        let sc_data = script.offset_data();
        if let Some(dls) = script.default_lang_sys() {
            add_required(dls.ok()?)?;
        }
        for lrec in script.lang_sys_records() {
            add_required(lrec.lang_sys(sc_data).ok()?)?;
        }
    }

    let mut lookups = Vec::new();
    for &fi in &active_features {
        let rec = f_records.get(fi as usize)?;
        let feat = rec.feature(f_data).ok()?;
        for idx in feat.lookup_list_indices() {
            lookups.push(idx.get());
        }
    }

    if let Some(fv) = feature_variations {
        let fv = fv.ok()?;
        let fv_data = fv.offset_data();
        for rec in fv.feature_variation_records() {
            let Some(subst) = rec.feature_table_substitution(fv_data) else {
                continue;
            };
            let subst = subst.ok()?;
            let sub_data = subst.offset_data();
            for srec in subst.substitutions() {
                if !active_features.contains(&srec.feature_index()) {
                    continue;
                }
                let alt_off = srec.alternate_feature_offset().to_u32() as usize;
                let alt_bytes = sub_data.slice(alt_off..)?;
                let feat = Feature::read(alt_bytes, Tag::new(b"    ")).ok()?;
                for idx in feat.lookup_list_indices() {
                    lookups.push(idx.get());
                }
            }
        }
    }

    lookups.sort_unstable();
    lookups.dedup();
    Some(lookups)
}

fn cov_intersects(cov: &CoverageTable<'_>, reachable: &FxHashSet<GlyphId16>) -> bool {
    reachable.iter().any(|&g| cov.get(g).is_some())
}

fn single_subst_target(sub: &SingleSubst<'_>, g: GlyphId16) -> Option<Option<GlyphId16>> {
    Some(match sub {
        SingleSubst::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            cov.get(g).map(|_| {
                GlyphId16::new((i32::from(g.to_u16()) + i32::from(f1.delta_glyph_id())) as u16)
            })
        }
        SingleSubst::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            match cov.get(g) {
                Some(i) => Some(f2.substitute_glyph_ids().get(i as usize)?.get()),
                None => None,
            }
        }
    })
}

fn collect_matching_seq_ctx(
    sub: &SequenceContext<'_>,
    reachable: &FxHashSet<GlyphId16>,
    out: &mut Vec<u16>,
) -> Option<bool> {
    let mut matched = false;
    match sub {
        SequenceContext::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            let sets = f1.seq_rule_sets();
            for &g in reachable {
                let Some(ci) = cov.get(g) else { continue };
                let Some(set) = sets.get(ci as usize) else {
                    continue;
                };
                for rule in set.ok()?.seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule
                        .input_sequence()
                        .iter()
                        .all(|c| reachable.contains(&c.get()))
                    {
                        let recs = rule.seq_lookup_records();
                        if !recs.is_empty() {
                            matched = true;
                            for rec in recs {
                                out.push(rec.lookup_list_index());
                            }
                        }
                    }
                }
            }
        }
        SequenceContext::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            let cd = f2.class_def().ok()?;
            let sets = f2.class_seq_rule_sets();
            let classes: FxHashSet<u16> = reachable.iter().map(|&g| cd.get(g)).collect();
            let covered_classes: FxHashSet<u16> = reachable
                .iter()
                .filter(|&&g| cov.get(g).is_some())
                .map(|&g| cd.get(g))
                .collect();
            for cls in covered_classes {
                let Some(set) = sets.get(cls as usize) else {
                    continue;
                };
                for rule in set.ok()?.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    if rule
                        .input_sequence()
                        .iter()
                        .all(|c| classes.contains(&c.get()))
                    {
                        let recs = rule.seq_lookup_records();
                        if !recs.is_empty() {
                            matched = true;
                            for rec in recs {
                                out.push(rec.lookup_list_index());
                            }
                        }
                    }
                }
            }
        }
        SequenceContext::Format3(f3) => {
            let mut all_hit = true;
            for cov in f3.coverages().iter() {
                if !cov_intersects(&cov.ok()?, reachable) {
                    all_hit = false;
                }
            }
            if all_hit {
                let recs = f3.seq_lookup_records();
                if !recs.is_empty() {
                    matched = true;
                    for rec in recs {
                        out.push(rec.lookup_list_index());
                    }
                }
            }
        }
    }
    Some(matched)
}

fn collect_matching_chain_ctx(
    sub: &ChainedSequenceContext<'_>,
    reachable: &FxHashSet<GlyphId16>,
    out: &mut Vec<u16>,
) -> Option<bool> {
    let mut matched = false;
    match sub {
        ChainedSequenceContext::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            let sets = f1.chained_seq_rule_sets();
            for &g in reachable {
                let Some(ci) = cov.get(g) else { continue };
                let Some(set) = sets.get(ci as usize) else {
                    continue;
                };
                for rule in set.ok()?.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    let ok = rule
                        .backtrack_sequence()
                        .iter()
                        .all(|c| reachable.contains(&c.get()))
                        && rule
                            .input_sequence()
                            .iter()
                            .all(|c| reachable.contains(&c.get()))
                        && rule
                            .lookahead_sequence()
                            .iter()
                            .all(|c| reachable.contains(&c.get()));
                    if ok {
                        let recs = rule.seq_lookup_records();
                        if !recs.is_empty() {
                            matched = true;
                            for rec in recs {
                                out.push(rec.lookup_list_index());
                            }
                        }
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            let b_cd = f2.backtrack_class_def().ok()?;
            let i_cd = f2.input_class_def().ok()?;
            let l_cd = f2.lookahead_class_def().ok()?;
            let sets = f2.chained_class_seq_rule_sets();
            let b_classes: FxHashSet<u16> = reachable.iter().map(|&g| b_cd.get(g)).collect();
            let i_classes: FxHashSet<u16> = reachable.iter().map(|&g| i_cd.get(g)).collect();
            let l_classes: FxHashSet<u16> = reachable.iter().map(|&g| l_cd.get(g)).collect();
            let covered_classes: FxHashSet<u16> = reachable
                .iter()
                .filter(|&&g| cov.get(g).is_some())
                .map(|&g| i_cd.get(g))
                .collect();
            for cls in covered_classes {
                let Some(set) = sets.get(cls as usize) else {
                    continue;
                };
                for rule in set.ok()?.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    let ok = rule
                        .backtrack_sequence()
                        .iter()
                        .all(|c| b_classes.contains(&c.get()))
                        && rule
                            .input_sequence()
                            .iter()
                            .all(|c| i_classes.contains(&c.get()))
                        && rule
                            .lookahead_sequence()
                            .iter()
                            .all(|c| l_classes.contains(&c.get()));
                    if ok {
                        let recs = rule.seq_lookup_records();
                        if !recs.is_empty() {
                            matched = true;
                            for rec in recs {
                                out.push(rec.lookup_list_index());
                            }
                        }
                    }
                }
            }
        }
        ChainedSequenceContext::Format3(f3) => {
            let mut all_hit = true;
            for cov in f3.backtrack_coverages().iter() {
                if !cov_intersects(&cov.ok()?, reachable) {
                    all_hit = false;
                }
            }
            for cov in f3.input_coverages().iter() {
                if !cov_intersects(&cov.ok()?, reachable) {
                    all_hit = false;
                }
            }
            for cov in f3.lookahead_coverages().iter() {
                if !cov_intersects(&cov.ok()?, reachable) {
                    all_hit = false;
                }
            }
            if all_hit {
                let recs = f3.seq_lookup_records();
                if !recs.is_empty() {
                    matched = true;
                    for rec in recs {
                        out.push(rec.lookup_list_index());
                    }
                }
            }
        }
    }
    Some(matched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RichLayoutOptions, TextSystem};

    const INTER_REGULAR: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");

    fn patch_sfnt(base: &[u8], replace: &[([u8; 4], Option<&[u8]>)]) -> Vec<u8> {
        let u16_be = |b: &[u8], o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
        let u32_be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let sfnt_ver = u32_be(base, 0);
        let n = u16_be(base, 4) as usize;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(n + replace.len());
        let mut seen = Vec::new();
        for i in 0..n {
            let off = 12 + i * 16;
            let t: [u8; 4] = base[off..off + 4].try_into().unwrap();
            let t_off = u32_be(base, off + 8) as usize;
            let t_len = u32_be(base, off + 12) as usize;
            if let Some((_, val)) = replace.iter().find(|(rt, _)| *rt == t) {
                seen.push(t);
                if let Some(payload) = val {
                    tables.push((t, payload.to_vec()));
                }
            } else if t != *b"DSIG" {
                tables.push((t, base[t_off..t_off + t_len].to_vec()));
            }
        }
        for &(t, val) in replace {
            if !seen.contains(&t)
                && let Some(payload) = val
            {
                tables.push((t, payload.to_vec()));
            }
        }
        tables.sort_by_key(|(t, _)| *t);
        let num = tables.len() as u16;
        let mut entry_selector = 0u16;
        let mut search_range = 16u16;
        while search_range * 2 <= num * 16 {
            search_range *= 2;
            entry_selector += 1;
        }
        let range_shift = num * 16 - search_range;
        let mut out = Vec::new();
        out.extend_from_slice(&sfnt_ver.to_be_bytes());
        out.extend_from_slice(&num.to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());
        let mut data_off = (12 + tables.len() * 16 + 3) & !3;
        let mut offsets = Vec::with_capacity(tables.len());
        for (t, data) in &tables {
            let mut sum = 0u32;
            for chunk in data.chunks(4) {
                let mut b = [0u8; 4];
                b[..chunk.len()].copy_from_slice(chunk);
                sum = sum.wrapping_add(u32::from_be_bytes(b));
            }
            out.extend_from_slice(t);
            out.extend_from_slice(&sum.to_be_bytes());
            out.extend_from_slice(&(data_off as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            offsets.push(data_off);
            data_off += (data.len() + 3) & !3;
        }
        for ((_, data), off) in tables.iter().zip(offsets) {
            out.resize(off, 0);
            out.extend_from_slice(data);
        }
        out.resize((out.len() + 3) & !3, 0);
        out
    }

    fn push_u16(b: &mut Vec<u8>, v: u16) {
        b.extend_from_slice(&v.to_be_bytes());
    }

    fn push_i16(b: &mut Vec<u8>, v: i16) {
        b.extend_from_slice(&v.to_be_bytes());
    }

    fn gid_of(font_bytes: &[u8], ch: char) -> u16 {
        FontRef::new(font_bytes)
            .unwrap()
            .charmap()
            .map(ch)
            .unwrap()
            .to_u32() as u16
    }

    fn build_layout_table(
        feat_tag: &[u8; 4],
        active_lookups: &[u16],
        lookups: &[Vec<u8>],
    ) -> Vec<u8> {
        let feat_len = 4 + 2 * active_lookups.len();
        let feature_list_off = 30usize;
        let lookup_list_off = feature_list_off + 8 + feat_len;
        let mut b = Vec::new();
        // Header (10B)
        push_u16(&mut b, 1);
        push_u16(&mut b, 0);
        push_u16(&mut b, 10);
        push_u16(&mut b, feature_list_off as u16);
        push_u16(&mut b, lookup_list_off as u16);
        // ScriptList at 10 (20B): DFLT -> defaultLangSys -> feature 0
        push_u16(&mut b, 1);
        b.extend_from_slice(b"DFLT");
        push_u16(&mut b, 8);
        push_u16(&mut b, 4);
        push_u16(&mut b, 0);
        push_u16(&mut b, 0);
        push_u16(&mut b, 0xffff);
        push_u16(&mut b, 1);
        push_u16(&mut b, 0);
        assert_eq!(b.len(), feature_list_off);
        // FeatureList (8 + feat_len)
        push_u16(&mut b, 1);
        b.extend_from_slice(feat_tag);
        push_u16(&mut b, 8);
        push_u16(&mut b, 0);
        push_u16(&mut b, active_lookups.len() as u16);
        for &idx in active_lookups {
            push_u16(&mut b, idx);
        }
        assert_eq!(b.len(), lookup_list_off);
        // LookupList
        push_u16(&mut b, lookups.len() as u16);
        let mut off = 2 + 2 * lookups.len();
        for l in lookups {
            push_u16(&mut b, off as u16);
            off += l.len();
        }
        for l in lookups {
            b.extend_from_slice(l);
        }
        b
    }

    fn lookup_single_subst(src: u16, dst: u16) -> Vec<u8> {
        let mut b = Vec::new();
        // Lookup: type=1, flag=0, subtableCount=1, subtableOff=8
        push_u16(&mut b, 1);
        push_u16(&mut b, 0);
        push_u16(&mut b, 1);
        push_u16(&mut b, 8);
        // SingleSubstFormat2: format=2, covOff=8, glyphCount=1, subst=dst
        push_u16(&mut b, 2);
        push_u16(&mut b, 8);
        push_u16(&mut b, 1);
        push_u16(&mut b, dst);
        // CoverageFormat1: format=1, count=1, glyph=src
        push_u16(&mut b, 1);
        push_u16(&mut b, 1);
        push_u16(&mut b, src);
        b
    }

    fn lookup_multiple_subst(src: u16, outs: &[u16]) -> Vec<u8> {
        let mut b = Vec::new();
        // Lookup: type=2, flag=0, subtableCount=1, subtableOff=8
        push_u16(&mut b, 2);
        push_u16(&mut b, 0);
        push_u16(&mut b, 1);
        push_u16(&mut b, 8);
        // MultipleSubstFormat1: format=1, covOff=8, seqCount=1, seqOff=14
        push_u16(&mut b, 1);
        push_u16(&mut b, 8);
        push_u16(&mut b, 1);
        push_u16(&mut b, 14);
        // CoverageFormat1 (6B)
        push_u16(&mut b, 1);
        push_u16(&mut b, 1);
        push_u16(&mut b, src);
        // SequenceTable
        push_u16(&mut b, outs.len() as u16);
        for &g in outs {
            push_u16(&mut b, g);
        }
        b
    }

    fn build_single_pair_kern(left: u16, right: u16, value: i16) -> Vec<u8> {
        let mut b = Vec::new();
        push_u16(&mut b, 0);
        push_u16(&mut b, 1);
        push_u16(&mut b, 0);
        push_u16(&mut b, 20);
        push_u16(&mut b, 1);
        push_u16(&mut b, 1);
        push_u16(&mut b, 6);
        push_u16(&mut b, 0);
        push_u16(&mut b, 0);
        push_u16(&mut b, left);
        push_u16(&mut b, right);
        push_i16(&mut b, value);
        b
    }

    fn build_ascii_cmap(gids: &[u16; 95]) -> Vec<u8> {
        let mut b = Vec::new();
        // cmap header: version=0, numTables=1
        push_u16(&mut b, 0);
        push_u16(&mut b, 1);
        // EncodingRecord: platform=3, encoding=1, offset=12
        push_u16(&mut b, 3);
        push_u16(&mut b, 1);
        b.extend_from_slice(&12u32.to_be_bytes());
        // Format 4 subtable (segCount=2: 0x20..=0x7e and 0xffff)
        let sub_len = (14 + 4 + 2 + 4 + 4 + 4 + 95 * 2) as u16;
        push_u16(&mut b, 4);
        push_u16(&mut b, sub_len);
        push_u16(&mut b, 0);
        push_u16(&mut b, 4); // segCountX2
        push_u16(&mut b, 4); // searchRange
        push_u16(&mut b, 1); // entrySelector
        push_u16(&mut b, 0); // rangeShift
        push_u16(&mut b, 0x007e);
        push_u16(&mut b, 0xffff);
        push_u16(&mut b, 0); // reservedPad
        push_u16(&mut b, 0x0020);
        push_u16(&mut b, 0xffff);
        push_u16(&mut b, 0); // idDelta[0]
        push_u16(&mut b, 1); // idDelta[1]
        push_u16(&mut b, 4); // idRangeOffset[0] -> glyphIdArray[0]
        push_u16(&mut b, 0); // idRangeOffset[1]
        for &g in gids {
            push_u16(&mut b, g);
        }
        b
    }

    #[test]
    fn multi_lookup_gsub_chain_widening_is_bounded_in_ascending_order() {
        // Pick narrow ASCII 'i', medium non-ASCII '©', and wider non-ASCII '—' (em dash).
        let gi = gid_of(INTER_REGULAR, 'i');
        let gx = gid_of(INTER_REGULAR, 'é');
        let gy = gid_of(INTER_REGULAR, '—');
        let font_ref = FontRef::new(INTER_REGULAR).unwrap();
        let metrics = GlyphMetrics::new(&font_ref, Size::new(14.0), LocationRef::default());
        assert!(
            metrics.advance_width(gy.into()).unwrap() > metrics.advance_width(gx.into()).unwrap()
        );
        assert!(
            metrics.advance_width(gx.into()).unwrap() > metrics.advance_width(gi.into()).unwrap()
        );

        // Lookup 0: 'i' -> x; Lookup 1: x -> wider y.
        let gsub = build_layout_table(
            b"liga",
            &[0, 1],
            &[lookup_single_subst(gi, gx), lookup_single_subst(gx, gy)],
        );
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GSUB", Some(&gsub)), (*b"GPOS", None), (*b"kern", None)],
        );
        let leaked: &'static [u8] = Box::leak(patched.into_boxed_slice());
        let mut ts = TextSystem::new(&[leaked], ("Inter", "Inter"));
        let style = TextStyle::new(14.0, 400.0);
        let opts = RichLayoutOptions::new().wrap_anywhere();
        let actual = ts
            .layout_rich_with("iiii", &[], style, 1.0, None, opts)
            .full_width();
        let expected_y = 4.0 * metrics.advance_width(gy.into()).unwrap();
        assert!(
            (actual - expected_y).abs() < 1.0,
            "Parley must apply lookup 0 -> lookup 1: actual={actual}, expected_y={expected_y}"
        );
        let ascii = ts.ascii_line(style, 1.0, true).expect("ascii_line");
        let ub = ascii.max_width("iiii").expect("upper bound");
        assert!(
            ub >= actual,
            "multi-lookup GSUB underestimated: ub={ub} < actual={actual}"
        );
    }

    #[test]
    fn aliased_cmap_gids_account_for_positive_kern_on_all_aliases() {
        let mut gids = [0u16; 95];
        for (slot, b) in (0x20u8..0x7f).enumerate() {
            gids[slot] = gid_of(INTER_REGULAR, b as char);
        }
        let g_upper_a = gids[(b'A' - 0x20) as usize];
        // Alias lowercase 'a' (0x61, after 'A' 0x41) to 'A's glyph ID.
        gids[(b'a' - 0x20) as usize] = g_upper_a;
        let cmap = build_ascii_cmap(&gids);
        let kern = build_single_pair_kern(g_upper_a, g_upper_a, 500);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[
                (*b"cmap", Some(&cmap)),
                (*b"kern", Some(&kern)),
                (*b"GSUB", None),
                (*b"GPOS", None),
            ],
        );
        let leaked: &'static [u8] = Box::leak(patched.into_boxed_slice());
        let mut ts = TextSystem::new(&[leaked], ("Inter", "Inter"));
        let style = TextStyle::new(14.0, 400.0);
        let opts = RichLayoutOptions::new().wrap_anywhere();
        let actual = ts
            .layout_rich_with("aa", &[], style, 1.0, None, opts)
            .full_width();
        let ascii = ts.ascii_line(style, 1.0, true).expect("ascii_line");
        let ub = ascii.max_width("aa").expect("upper bound");
        assert!(
            ub >= actual,
            "aliased cmap GID underestimated: ub={ub} < actual={actual}"
        );
    }

    #[test]
    fn gsub_to_ascii_substitution_accounts_for_target_gid_kern() {
        let ga = gid_of(INTER_REGULAR, 'a');
        let gb = gid_of(INTER_REGULAR, 'b');
        let gsub = build_layout_table(b"liga", &[0], &[lookup_single_subst(ga, gb)]);
        let kern = build_single_pair_kern(gb, gb, 500);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[
                (*b"GSUB", Some(&gsub)),
                (*b"kern", Some(&kern)),
                (*b"GPOS", None),
            ],
        );
        let leaked: &'static [u8] = Box::leak(patched.into_boxed_slice());
        let mut ts = TextSystem::new(&[leaked], ("Inter", "Inter"));
        let style = TextStyle::new(14.0, 400.0);
        let opts = RichLayoutOptions::new().wrap_anywhere();
        let actual = ts
            .layout_rich_with("aa", &[], style, 1.0, None, opts)
            .full_width();
        let ascii = ts.ascii_line(style, 1.0, true).expect("ascii_line");
        let ub = ascii.max_width("aa").expect("upper bound");
        assert!(
            ub >= actual,
            "GSUB-to-ASCII kern underestimated: ub={ub} < actual={actual}"
        );
    }

    #[test]
    fn multiple_subst_expansion_fails_closed() {
        let ga = gid_of(INTER_REGULAR, 'a');
        let gb = gid_of(INTER_REGULAR, 'b');
        let gsub = build_layout_table(b"liga", &[0], &[lookup_multiple_subst(ga, &[gb, gb, gb])]);
        let kern = build_single_pair_kern(gb, gb, 500);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[
                (*b"GSUB", Some(&gsub)),
                (*b"kern", Some(&kern)),
                (*b"GPOS", None),
            ],
        );
        let style = TextStyle::new(14.0, 400.0);
        assert!(
            compute_upper_advance(&patched, 0, &[], 14.0, false, style).is_none(),
            "MultipleSubst with out_len > 1 must fail closed"
        );
    }

    #[test]
    fn malformed_pair_pos_format2_fails_closed() {
        let ga = gid_of(INTER_REGULAR, 'a');
        let mut l = Vec::new();
        // Lookup: type=2 (PairPos), flag=0, subtableCount=1, subtableOff=8
        push_u16(&mut l, 2);
        push_u16(&mut l, 0);
        push_u16(&mut l, 1);
        push_u16(&mut l, 8);
        // PairPosFormat2 (16B header + 2B class1_records = 18B):
        // format=2, covOff=18, vf1=0x0004 (X_ADVANCE), vf2=0, cd1Off=24, cd2Off=34, c1Count=1, c2Count=1
        push_u16(&mut l, 2);
        push_u16(&mut l, 18);
        push_u16(&mut l, 0x0004);
        push_u16(&mut l, 0);
        push_u16(&mut l, 24);
        push_u16(&mut l, 34);
        push_u16(&mut l, 1);
        push_u16(&mut l, 1);
        // Class1Record[0] -> Class2Record[0] -> value1.x_advance = 0
        push_i16(&mut l, 0);
        // CoverageFormat1 at +18 (6B): ga
        push_u16(&mut l, 1);
        push_u16(&mut l, 1);
        push_u16(&mut l, ga);
        // ClassDefFormat2 at +24 (10B): maps ga..=ga to out-of-range class 5 (>= c1Count=1)
        push_u16(&mut l, 2);
        push_u16(&mut l, 1);
        push_u16(&mut l, ga);
        push_u16(&mut l, ga);
        push_u16(&mut l, 5);
        // ClassDefFormat2 at +34 (4B): empty (all glyphs class 0)
        push_u16(&mut l, 2);
        push_u16(&mut l, 0);

        let gpos = build_layout_table(b"kern", &[0], &[l]);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GPOS", Some(&gpos)), (*b"GSUB", None), (*b"kern", None)],
        );
        let style = TextStyle::new(14.0, 400.0);
        assert!(
            compute_upper_advance(&patched, 0, &[], 14.0, false, style).is_none(),
            "malformed PairPos::Format2 out-of-range class must fail closed"
        );
    }

    #[test]
    fn contextual_gpos_covering_ascii_fails_closed() {
        let ga = gid_of(INTER_REGULAR, 'a');
        // Lookup 0: GPOS Type 7 (SequenceContext Format 3) matching ga and invoking Lookup 1.
        let mut l0 = Vec::new();
        push_u16(&mut l0, 7);
        push_u16(&mut l0, 0);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 8);
        // SequenceContextFormat3 (12B): format=3, glyphCount=1, seqLookupCount=1, covOff=12, rec=(0,1)
        push_u16(&mut l0, 3);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 12);
        push_u16(&mut l0, 0);
        push_u16(&mut l0, 1);
        // CoverageFormat1 at +12: ga
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, ga);

        // Lookup 1: GPOS Type 1 (SinglePos Format 1) adding +400 x_advance to ga.
        let mut l1 = Vec::new();
        push_u16(&mut l1, 1);
        push_u16(&mut l1, 0);
        push_u16(&mut l1, 1);
        push_u16(&mut l1, 8);
        push_u16(&mut l1, 1);
        push_u16(&mut l1, 8);
        push_u16(&mut l1, 0x0004);
        push_i16(&mut l1, 400);
        push_u16(&mut l1, 1);
        push_u16(&mut l1, 1);
        push_u16(&mut l1, ga);

        let gpos = build_layout_table(b"kern", &[0], &[l0, l1]);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GPOS", Some(&gpos)), (*b"GSUB", None), (*b"kern", None)],
        );
        let style = TextStyle::new(14.0, 400.0);
        assert!(
            compute_upper_advance(&patched, 0, &[], 14.0, false, style).is_none(),
            "contextual GPOS matching reachable ASCII must fail closed"
        );
    }

    fn build_required_layout_table(
        feat_tag: &[u8; 4],
        req_feature_index: u16,
        base_lookups: &[u16],
        variation_lookups: Option<&[u16]>,
        lookups: &[Vec<u8>],
    ) -> Vec<u8> {
        let has_fv = variation_lookups.is_some();
        let header_len = if has_fv { 14usize } else { 10usize };
        let script_list_off = header_len;
        // ScriptList (18B): DFLT -> defaultLangSys with req_feature_index and 0 optional features
        let feature_list_off = script_list_off + 18;
        let feat_len = 4 + 2 * base_lookups.len();
        let lookup_list_off = feature_list_off + 8 + feat_len;
        let mut lookup_list = Vec::new();
        push_u16(&mut lookup_list, lookups.len() as u16);
        let mut off = 2 + 2 * lookups.len();
        for l in lookups {
            push_u16(&mut lookup_list, off as u16);
            off += l.len();
        }
        for l in lookups {
            lookup_list.extend_from_slice(l);
        }
        let fv_off = lookup_list_off + lookup_list.len();

        let mut b = Vec::new();
        push_u16(&mut b, 1);
        push_u16(&mut b, u16::from(has_fv));
        push_u16(&mut b, script_list_off as u16);
        push_u16(&mut b, feature_list_off as u16);
        push_u16(&mut b, lookup_list_off as u16);
        if has_fv {
            b.extend_from_slice(&(fv_off as u32).to_be_bytes());
        }
        assert_eq!(b.len(), script_list_off);
        // ScriptList (18B): scriptCount=1, tag=DFLT, scriptOff=8
        push_u16(&mut b, 1);
        b.extend_from_slice(b"DFLT");
        push_u16(&mut b, 8);
        // Script: defaultLangSysOff=4, langSysCount=0
        push_u16(&mut b, 4);
        push_u16(&mut b, 0);
        // LangSys: lookupOrder=0, requiredFeatureIndex=req_feature_index, featureIndexCount=0
        push_u16(&mut b, 0);
        push_u16(&mut b, req_feature_index);
        push_u16(&mut b, 0);
        assert_eq!(b.len(), feature_list_off);
        // FeatureList (8 + feat_len)
        push_u16(&mut b, 1);
        b.extend_from_slice(feat_tag);
        push_u16(&mut b, 8);
        push_u16(&mut b, 0);
        push_u16(&mut b, base_lookups.len() as u16);
        for &idx in base_lookups {
            push_u16(&mut b, idx);
        }
        assert_eq!(b.len(), lookup_list_off);
        b.extend_from_slice(&lookup_list);
        if let Some(vlookups) = variation_lookups {
            assert_eq!(b.len(), fv_off);
            // FeatureVariations: major=1, minor=0, recordCount=1 (8B)
            // + FeatureVariationRecord: conditionSetOff=0 (unconditional), featTableSubstOff=16 (8B)
            push_u16(&mut b, 1);
            push_u16(&mut b, 0);
            b.extend_from_slice(&1u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&16u32.to_be_bytes());
            // FeatureTableSubstitution at +16: major=1, minor=0, substCount=1 (6B)
            // + FeatureTableSubstitutionRecord: featureIndex=0, altFeatureOff=12 (6B)
            push_u16(&mut b, 1);
            push_u16(&mut b, 0);
            push_u16(&mut b, 1);
            push_u16(&mut b, 0);
            b.extend_from_slice(&12u32.to_be_bytes());
            // Alternate Feature table at +12: featureParams=0, lookupCount, indices
            push_u16(&mut b, 0);
            push_u16(&mut b, vlookups.len() as u16);
            for &idx in vlookups {
                push_u16(&mut b, idx);
            }
        }
        b
    }

    #[test]
    fn required_feature_gsub_widening_is_bounded() {
        let gi = gid_of(INTER_REGULAR, 'i');
        let gy = gid_of(INTER_REGULAR, '—');
        let font_ref = FontRef::new(INTER_REGULAR).unwrap();
        let metrics = GlyphMetrics::new(&font_ref, Size::new(14.0), LocationRef::default());
        assert!(
            metrics.advance_width(gy.into()).unwrap() > metrics.advance_width(gi.into()).unwrap()
        );
        // Non-allowlisted tag `RQD ` enabled strictly via LangSys requiredFeatureIndex = 0.
        let gsub =
            build_required_layout_table(b"RQD ", 0, &[0], None, &[lookup_single_subst(gi, gy)]);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GSUB", Some(&gsub)), (*b"GPOS", None), (*b"kern", None)],
        );
        let leaked: &'static [u8] = Box::leak(patched.into_boxed_slice());
        let mut ts = TextSystem::new(&[leaked], ("Inter", "Inter"));
        let style = TextStyle::new(14.0, 400.0);
        let opts = RichLayoutOptions::new().wrap_anywhere();
        let actual = ts
            .layout_rich_with("iiii", &[], style, 1.0, None, opts)
            .full_width();
        let expected_y = 4.0 * metrics.advance_width(gy.into()).unwrap();
        assert!(
            (actual - expected_y).abs() < 1.0,
            "Parley must apply required GSUB feature: actual={actual}, expected_y={expected_y}"
        );
        let ascii = ts.ascii_line(style, 1.0, true).expect("ascii_line");
        let ub = ascii.max_width("iiii").expect("upper bound");
        assert!(
            ub >= actual,
            "required GSUB feature underestimated: ub={ub} < actual={actual}"
        );
    }

    #[test]
    fn required_feature_gpos_widening_is_bounded() {
        let ga = gid_of(INTER_REGULAR, 'a');
        let font_ref = FontRef::new(INTER_REGULAR).unwrap();
        let metrics = GlyphMetrics::new(&font_ref, Size::new(14.0), LocationRef::default());
        let base_aaaa = 4.0 * metrics.advance_width(ga.into()).unwrap();
        // Lookup 0: GPOS Type 1 (SinglePos Format 1) adding +500 x_advance to 'a'.
        let mut l0 = Vec::new();
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 0);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 8);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 8);
        push_u16(&mut l0, 0x0004);
        push_i16(&mut l0, 500);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, 1);
        push_u16(&mut l0, ga);

        // Non-allowlisted tag `RQDP` enabled strictly via LangSys requiredFeatureIndex = 0.
        let gpos = build_required_layout_table(b"RQDP", 0, &[0], None, &[l0]);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GPOS", Some(&gpos)), (*b"GSUB", None), (*b"kern", None)],
        );
        let leaked: &'static [u8] = Box::leak(patched.into_boxed_slice());
        let mut ts = TextSystem::new(&[leaked], ("Inter", "Inter"));
        let style = TextStyle::new(14.0, 400.0);
        let opts = RichLayoutOptions::new().wrap_anywhere();
        let actual = ts
            .layout_rich_with("aaaa", &[], style, 1.0, None, opts)
            .full_width();
        assert!(
            actual > base_aaaa + 5.0,
            "Parley must apply required GPOS feature: actual={actual}, base_aaaa={base_aaaa}"
        );
        let ascii = ts.ascii_line(style, 1.0, true).expect("ascii_line");
        let ub = ascii.max_width("aaaa").expect("upper bound");
        assert!(
            ub >= actual,
            "required GPOS feature underestimated: ub={ub} < actual={actual}"
        );
    }

    #[test]
    fn required_feature_variation_widening_is_bounded() {
        let gi = gid_of(INTER_REGULAR, 'i');
        let gy = gid_of(INTER_REGULAR, '—');
        let font_ref = FontRef::new(INTER_REGULAR).unwrap();
        let metrics = GlyphMetrics::new(&font_ref, Size::new(14.0), LocationRef::default());
        // Required feature 0 (`RQDV`) has 0 base lookups, substituted via unconditional FeatureVariations.
        let gsub = build_required_layout_table(
            b"RQDV",
            0,
            &[],
            Some(&[0]),
            &[lookup_single_subst(gi, gy)],
        );
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GSUB", Some(&gsub)), (*b"GPOS", None), (*b"kern", None)],
        );
        let style = TextStyle::new(14.0, 400.0);
        let upper = compute_upper_advance(&patched, 0, &[], 14.0, false, style)
            .expect("required FeatureVariations must produce upper bound");
        let expected_y = metrics.advance_width(gy.into()).unwrap();
        let ub_i = upper[(b'i' - 0x20) as usize];
        assert!(
            ub_i >= expected_y,
            "required FeatureVariations underestimated: ub_i={ub_i} < expected_y={expected_y}"
        );
    }

    #[test]
    fn malformed_required_feature_index_fails_closed() {
        let gi = gid_of(INTER_REGULAR, 'i');
        let gy = gid_of(INTER_REGULAR, '—');
        // requiredFeatureIndex = 9 is out of bounds for featureCount = 1.
        let gsub =
            build_required_layout_table(b"RQD ", 9, &[0], None, &[lookup_single_subst(gi, gy)]);
        let patched = patch_sfnt(
            INTER_REGULAR,
            &[(*b"GSUB", Some(&gsub)), (*b"GPOS", None), (*b"kern", None)],
        );
        let style = TextStyle::new(14.0, 400.0);
        assert!(
            compute_upper_advance(&patched, 0, &[], 14.0, false, style).is_none(),
            "out-of-bounds LangSys requiredFeatureIndex must fail closed"
        );
    }
}
