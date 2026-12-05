use super::*;

fn glyph_ids(text: &str) -> Vec<u32> {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich(text, &[], TextStyle::new(13.0, 400.0), 2.0, None);
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                ids.extend(run.glyphs().map(|g| g.id));
            }
        }
    }
    ids
}

/// Han text shapes with real glyphs (not .notdef) whenever a CJK font is installed; Latin
/// text keeps the app's own family.
#[test]
fn cjk_falls_back_to_an_installed_font() {
    if system_font_files(&CJK_FONT_FILES).is_empty() {
        eprintln!("skipping: no CJK font installed (set XDG_DATA_DIRS to a dir with fonts/)");
        return;
    }
    let han = glyph_ids("你好世界");
    assert_eq!(han.len(), 4);
    assert!(han.iter().all(|id| *id != 0), "tofu: {han:?}");
    assert_eq!(glyph_ids("Hello"), glyph_ids("Hello"));
}

/// Korean, Japanese and Chinese each shape without missing glyphs where a font for them is
/// installed (Hex #820: Hangul drew boxes on macOS, which ships Apple SD Gothic Neo).
#[test]
fn hangul_kana_and_han_fall_back_to_installed_fonts() {
    let installed = |fragments: &[&str]| !system_font_files(fragments).is_empty();
    let korean = installed(&["applesdgothicneo", "malgun", "notosanskr", "notosanscjk", "applegothic"]);
    let japanese = installed(&["hiragino", "yugoth", "meiryo", "notosansjp", "notosanscjk"]);
    for (text, has_font) in [("안녕하세요 세계", korean), ("こんにちは世界", japanese), ("你好世界", installed(&CJK_FONT_FILES))] {
        if !has_font {
            eprintln!("skipping {text}: no font for it installed");
            continue;
        }
        let ids = glyph_ids(text);
        assert!(ids.iter().all(|id| *id != 0), "tofu in {text}: {ids:?}");
    }
}

/// Han text falls back to the language's fonts: with Japanese and Simplified Chinese fonts both
/// installed, `ja` and `zh` draw the same characters from different fonts (Hex #1382: Japanese
/// interface text was drawn in a Chinese font's forms).
#[test]
fn han_text_falls_back_to_the_languages_font() {
    let japanese = !system_font_files(&["notosanscjkjp", "notosansjp", "yugoth", "meiryo", "hiragino"]).is_empty();
    let chinese = !system_font_files(&["notosanscjksc", "notosanssc", "msyh", "pingfang"]).is_empty();
    if !(japanese && chinese) {
        eprintln!("skipping: needs a Japanese and a Simplified Chinese font");
        return;
    }
    let fonts = |tag: &str| {
        let mut ts = TextSystem::default();
        ts.set_language(parley::fontique::Language::parse(tag).ok());
        let layout = ts.layout_rich("直骨", &[], TextStyle::new(13.0, 400.0), 2.0, None);
        let mut fonts = Vec::new();
        for line in layout.lines() {
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(run) = item {
                    let font = run.run().font();
                    fonts.push((font.data.id(), font.index));
                }
            }
        }
        fonts
    };
    assert_ne!(fonts("ja"), fonts("zh"));
}

/// A tab shapes as a space: no missing-glyph box, and the same advance.
#[test]
fn a_tab_draws_as_a_space() {
    assert_eq!(glyph_ids("a\tb"), glyph_ids("a b"));
    let mut ts = TextSystem::default();
    let sans = TextStyle::new(13.0, 400.0);
    assert_eq!(ts.measure("\tx", sans, 2.0), ts.measure(" x", sans, 2.0));
}

/// In monospace text (a mono style or mono spans) a tab reaches the next 4-column stop,
/// counted from the line or the mono run, and stays one byte.
#[test]
fn mono_tabs_fill_to_four_column_stops() {
    let mut ts = TextSystem::default();
    let mono = TextStyle::new(13.0, 400.0).family(Family::Mono);
    let width = |ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle| ts.layout_rich(text, spans, style, 2.0, None).full_width();
    for (tabbed, spaced) in [("\tx", "    x"), ("ab\tx", "ab  x"), ("abc\tx", "abc x"), ("abcd\tx", "abcd    x"), ("\t\tx", "        x"), ("  \tx", "    x")] {
        let (a, b) = (width(&mut ts, tabbed, &[], mono), width(&mut ts, spaced, &[], mono));
        assert!((a - b).abs() < 0.01, "{tabbed:?}: {a} vs {spaced:?}: {b}");
    }
    // A mono span counts from its own start, and from each line in it.
    let sans = TextStyle::new(13.0, 400.0);
    let span = |text: &str, from: usize| [Span::new(from, text.len()).mono()];
    let (tabbed, spaced) = ("Run a\tb", "Run a   b");
    let (a, b) = (width(&mut ts, tabbed, &span(tabbed, 4), sans), width(&mut ts, spaced, &span(spaced, 4), sans));
    assert!((a - b).abs() < 0.01, "{a} vs {b}");
    let layout = ts.layout_rich("x\n\ty", &span("x\n\ty", 0), sans, 2.0, None);
    let y = parley::Cluster::from_byte_index(&layout, 3).unwrap();
    let spaced = ts.layout_rich("x\n    y", &span("x\n    y", 0), sans, 2.0, None);
    let y_spaced = parley::Cluster::from_byte_index(&spaced, 6).unwrap();
    let x = |c: &parley::Cluster<'_, Ink>| c.visual_offset().unwrap_or_default();
    assert!((x(&y) - x(&y_spaced)).abs() < 0.01, "{} vs {}", x(&y), x(&y_spaced));
    // Proportional text keeps a tab one space wide.
    assert_eq!(ts.measure("\tx", sans, 2.0), ts.measure(" x", sans, 2.0));
}

/// Monospace text never takes ligatures or contextual alternates: Inter draws `->` as an
/// arrow in prose, but code keeps both characters.
#[test]
fn mono_text_has_no_ligatures() {
    let mut ts = TextSystem::new(&[], ("Inter", "Inter"));
    let ids = |ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle| -> Vec<u32> {
        let layout = ts.layout_rich(text, spans, style, 2.0, None);
        layout
            .lines()
            .flat_map(|line| line.items())
            .filter_map(|item| match item {
                PositionedLayoutItem::GlyphRun(run) => Some(run.glyphs().map(|g| g.id).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect()
    };
    let sans = TextStyle::new(13.0, 400.0);
    let mono = sans.family(Family::Mono);
    let apart: Vec<u32> = ["a", "-", ">", "b"].iter().flat_map(|c| ids(&mut ts, c, &[], mono)).collect();
    assert_ne!(ids(&mut ts, "a->b", &[], sans), apart, "fixture: Inter's arrow in prose");
    assert_eq!(ids(&mut ts, "a->b", &[], mono), apart);
    assert_eq!(ids(&mut ts, "a->b", &[Span::new(0, 4).mono()], sans), apart);
    // Under `trak` correction too, which turns optional ligatures back on for prose.
    assert_eq!(ids(&mut ts, "a->b", &[Span::new(0, 4).mono().size(20.0)], sans), apart);
    // Prose around an inline mono span keeps its ligatures.
    let prose_arrow = ids(&mut ts, "a->b", &[], sans);
    let mixed = ids(&mut ts, "a->ba->ba->b", &[Span::new(4, 8).mono()], sans);
    let expected: Vec<u32> = [prose_arrow.as_slice(), apart.as_slice(), prose_arrow.as_slice()].concat();
    assert_eq!(mixed, expected);
}

/// `Family::SystemMono` shapes with the platform's monospaced font when one is installed, so
/// every character advances the same; without one it is the app's mono slot.
#[test]
fn system_mono_is_monospaced_or_the_mono_slot() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(13.0, 400.0).family(Family::SystemMono);
    let width = |ts: &mut TextSystem, text: &str, style: TextStyle| ts.layout_rich(text, &[], style, 2.0, None).full_width();
    if ts.system_mono().is_empty() {
        eprintln!("skipping the monospace check: no system monospaced font installed");
        assert_eq!(width(&mut ts, "iiii MMMM", style), width(&mut ts, "iiii MMMM", style.mono()));
        return;
    }
    let (narrow, wide) = (width(&mut ts, "iiiiiiii", style), width(&mut ts, "MMMMMMMM", style));
    assert!((narrow - wide).abs() < 0.5, "{narrow} vs {wide}");
    assert!(width(&mut ts, "iiiiiiii", TextStyle::new(13.0, 400.0)) < narrow * 0.7, "the sans slot is proportional");
    let italic = width(&mut ts, "iiiiiiii", style.italic());
    assert!((italic - narrow).abs() < 0.5, "italic keeps the cell: {italic} vs {narrow}");
}

/// `ui-monospace` in the mono slot puts mono spans and `.mono()` in `Family::SystemMono`'s
/// font, so inline code matches a code block set in it.
#[test]
fn ui_monospace_in_the_mono_slot_is_system_mono() {
    let fonts = |ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle| {
        let mut ids = Vec::new();
        runs(ts, text, spans, style, |run, _| {
            let f = run.run().font();
            ids.push((f.data.id(), f.index));
        });
        ids
    };
    let code = &[Span { mono: true, ..Span::new(4, 8) }];
    let mut ts = TextSystem::new(&[], ("Inter", "ui-monospace, Inter"));
    let block = fonts(&mut ts, "code", &[], TextStyle::new(13.0, 400.0).family(Family::SystemMono));
    let spans = fonts(&mut ts, "see code", code, TextStyle::new(13.0, 400.0));
    assert_eq!(spans.last(), block.last(), "the span shapes with the code block's font");
    assert_eq!(fonts(&mut ts, "code", &[], TextStyle::new(13.0, 400.0).mono()), block);
    if !ts.system_mono().is_empty() {
        let mut plain = TextSystem::new(&[], ("Inter", "Inter"));
        assert_ne!(fonts(&mut plain, "see code", code, TextStyle::new(13.0, 400.0)).last(), block.last());
    }
}

/// With no monospace font to stand for `ui-monospace`, the mono slot falls back to sans
/// rather than to no named family at all.
#[test]
fn ui_monospace_with_no_mono_font_falls_back_to_sans() {
    let names = |list: &str, mono: &[String]| {
        family_list(list, mono, "Inter, sans-serif")
            .into_iter()
            .map(|f| match f { FontFamilyName::Named(n) => n.into_owned(), FontFamilyName::Generic(g) => format!("{g:?}") })
            .collect::<Vec<_>>()
    };
    assert_eq!(names("ui-monospace", &[]), ["Inter", "SansSerif"]);
    assert_eq!(names("ui-monospace", &["Menlo".into()]), ["Menlo"]);
    assert_eq!(names("ui-monospace, Iosevka", &[]), ["Iosevka"], "a named family after it still wins");
    assert_eq!(names("monospace", &[]), ["Monospace"], "only ui-monospace falls back");
}

/// The default mono slot resolves to the platform's monospaced font lazily: launch and
/// sans-only frames load no system fonts, and the first mono style or span loads it.
#[test]
fn default_mono_slot_is_monospaced_and_lazy() {
    let mut ts = TextSystem::default();
    assert_eq!(ts.families(), ("Inter", "ui-monospace"));
    assert!(ts.system_mono.is_none(), "launch must not load system monospace fonts");
    assert!(ts.font_files.is_empty(), "launch must not open system font files");
    assert!(ts.installed.is_empty(), "launch must not query installed fonts for ui-monospace");

    let sans = TextStyle::new(13.0, 400.0);
    let _ = ts.measure("Hello world 0123", sans, 2.0);
    assert!(ts.system_mono.is_none(), "sans-only layout must not load system monospace fonts");
    assert!(ts.font_files.is_empty(), "sans-only layout must not open system font files");
    assert!(ts.installed.is_empty(), "sans-only layout must not query installed fonts");

    let mono = sans.mono();
    let width = |ts: &mut TextSystem, text: &str, style: TextStyle| ts.layout_rich(text, &[], style, 2.0, None).full_width();
    let narrow = width(&mut ts, "iiiiiiii", mono);
    let wide = width(&mut ts, "MMMMMMMM", mono);
    assert!(ts.system_mono.is_some(), "mono layout loads system monospace lazily");
    if !ts.system_mono().is_empty() {
        assert!((narrow - wide).abs() < 0.5, "default mono slot must be fixed-pitch: {narrow} vs {wide}");
        assert!(width(&mut ts, "iiiiiiii", sans) < narrow * 0.7, "sans slot stays proportional");
    }

    // Inline mono spans also trigger lazy loading without loading during earlier sans layouts.
    let mut span_ts = TextSystem::default();
    let _ = span_ts.layout_rich("plain sans text", &[], sans, 2.0, None);
    assert!(span_ts.system_mono.is_none());
    let _ = span_ts.layout_rich("see code", &[Span::new(4, 8).mono()], sans, 2.0, None);
    assert!(span_ts.system_mono.is_some());
}

/// Each glyph run of `text` with the font it shaped with.
fn runs(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle, mut f: impl FnMut(&parley::GlyphRun<'_, Ink>, &FontRef<'_>)) {
    let layout = ts.layout_rich(text, spans, style, 2.0, None);
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(run) = item else { continue };
            let font = run.run().font();
            f(&run, &FontRef::from_index(font.data.as_ref(), font.index).unwrap());
        }
    }
}

/// `(text range, synthetic skew, face style)` of each glyph run of `text`.
fn run_skews(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(std::ops::Range<usize>, Option<f32>, String)> {
    use skrifa::MetadataProvider;
    let mut out = Vec::new();
    runs(ts, text, spans, style, |run, font| {
        out.push((run.run().text_range(), run.run().synthesis().skew(), format!("{:?}", font.attributes().style)));
    });
    out
}

/// A face without italics (bundled Inter) leans synthetically, in the whole style or one
/// span; a family with an italic face (system SF, DejaVu) uses it unskewed.
#[test]
fn italic_uses_the_real_face_or_a_synthetic_oblique() {
    let mut ts = TextSystem::default();
    let upright = TextStyle::new(13.0, 400.0);
    assert!(run_skews(&mut ts, "Hello", &[], upright).iter().all(|r| r.1.is_none()));
    assert!(run_skews(&mut ts, "Hello", &[], upright.italic()).iter().all(|r| r.1.is_some()), "Inter has no italic");
    let spans = [Span { italic: true, ..Span::new(6, 10) }];
    for (range, skew, _) in run_skews(&mut ts, "plain emph", &spans, upright) {
        assert_eq!(skew.is_some(), range.start >= 6, "{range:?}");
    }
    // The synthetic lean widens an upright stem's ink and moves its top right.
    let mut quads = |style| {
        let l = ts.layout_rich("l", &[], style, 2.0, None);
        let mut q = Vec::new();
        ts.glyphs_for_layout(&l, 2.0, [0.0, 0.0], false, &mut q);
        q[0]
    };
    let (a, b) = (quads(upright), quads(upright.italic()));
    assert!(b.rect[2] >= a.rect[2] + 3.0, "upright {:?}, oblique {:?}", a.rect, b.rect);

    let real = if cfg!(target_os = "macos") { "System Font" } else { "DejaVu Sans" };
    if ts.font_cx.collection.family_id(real).is_none() {
        eprintln!("skipping real italic: {real} not loaded");
        return;
    }
    let style = upright.family(Family::Named(real)).italic();
    for (range, skew, face) in run_skews(&mut ts, "Hello", &[], style) {
        assert!(skew.is_none() && face != "Normal", "{range:?} of {real}: skew {skew:?}, face {face}");
    }
}

/// Hebrew, Arabic, Devanagari, Bengali and Thai load their system fonts on first use and
/// shape with real glyphs; Latin text loads none of them.
#[test]
fn scripts_load_their_system_fonts_on_first_use() {
    let mut ts = TextSystem::default();
    ts.layout_rich("Hello, “café” — naïve…", &[], TextStyle::new(13.0, 400.0), 2.0, None);
    assert_eq!(ts.scripts, 0, "Latin text must not load script fallbacks");
    let samples = ["שלום עולם", "مرحبا بالعالم", "नमस्ते दुनिया", "ওহে বিশ্ব", "สวัสดีชาวโลก"];
    let mut tested = 0usize;
    for (fonts, sample) in fallback::SCRIPT_FONTS.iter().zip(samples) {
        assert!(sample.chars().any(|ch| fonts.covers(ch)), "{sample} is not {:?}", fonts.script);
        if system_font_files(fonts.files).is_empty() {
            eprintln!("skipping {}: no font installed", String::from_utf8_lossy(fonts.script));
            continue;
        }
        let glyphs = faces(&mut ts, &format!("a {sample}"), &[], TextStyle::new(13.0, 400.0));
        assert!(glyphs.iter().all(|(_, id)| *id != 0), "tofu in {sample}: {glyphs:?}");
        tested += 1;
        assert_eq!(ts.scripts.count_ones() as usize, tested, "{:?} should mark its script bit on first use", fonts.script);
    }
    assert_eq!(ts.scripts.count_ones() as usize, tested);
}

/// Fonts fontconfig knows outside the scanned directories (NixOS keeps them in its store) are
/// found too.
#[cfg(target_os = "linux")]
#[test]
fn system_fonts_include_fontconfig_files() {
    let Ok(out) = std::process::Command::new("fc-list").arg("--format=%{file}\n").output() else {
        eprintln!("skipping: no fc-list");
        return;
    };
    let found = system_font_files(&[""]);
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let font = [".ttf", ".otf", ".ttc", ".otc"].iter().any(|ext| line.to_lowercase().ends_with(ext));
        assert!(!font || found.iter().any(|path| path.as_os_str() == line), "{line} not found");
    }
}

#[test]
fn plex_keyboard_symbols_use_real_glyphs() {
    const PLEX: &[u8] = include_bytes!("../../../themes/opencode/assets/fonts/IBMPlexMono-Regular.ttf");
    let mut ts = TextSystem::new(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    ts.load_symbol_fonts();
    if ts.symbol_families.is_empty() {
        eprintln!("skipping: no symbol font installed");
        return;
    }
    use skrifa::MetadataProvider;
    let plex = FontRef::from_index(PLEX, 0).unwrap();
    assert!(plex.charmap().map('⌘').is_none_or(|g| g.to_u32() == 0), "fixture must need fallback");
    // Exercise standalone Common script, surrounding Latin and a mono rich-text span.
    for text in ["⌘⇧⏎⌥⌃⎋⌫←↑→↓↵", "Copy ⌘K ⇧⏎ ⌥⌃⎋⌫←↑→↓↵"] {
        for style in [TextStyle::new(13.0, 400.0), TextStyle::new(13.0, 400.0).mono()] {
            let spans = [Span { mono: true, ..Span::new(0, text.len()) }];
            for spans in [&[][..], &spans[..]] {
                let layout = ts.layout_rich(text, spans, style, 2.0, None);
                let mut count = 0;
                for line in layout.lines() {
                    for item in line.items() {
                        if let PositionedLayoutItem::GlyphRun(run) = item {
                            for glyph in run.glyphs() {
                                assert_ne!(glyph.id, 0, "missing symbol in {text:?}");
                                count += 1;
                            }
                        }
                    }
                }
                assert_eq!(count, text.chars().count());
            }
        }
    }
    let layout = ts.layout_rich("Hello", &[], TextStyle::new(13.0, 400.0), 2.0, None);
    let ids: Vec<_> = layout
        .lines()
        .flat_map(|line| line.items())
        .filter_map(|item| match item {
            PositionedLayoutItem::GlyphRun(run) => Some(run.glyphs().map(|glyph| glyph.id).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(ids, "Hello".chars().map(|ch| plex.charmap().map(ch).map_or(0, |g| g.to_u32())).collect::<Vec<_>>());
}

/// `(family, glyph id)` for every glyph of `text`, in visual order.
fn faces(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    runs(ts, text, spans, style, |run, font| {
        use skrifa::MetadataProvider;
        let family = font.localized_strings(skrifa::string::StringId::FAMILY_NAME).next().map(|s| s.to_string()).unwrap_or_default();
        out.extend(run.glyphs().map(|g| (family.clone(), g.id)));
    });
    out
}

/// Math alphanumerics load the math fallback on first use and shape from one math font,
/// mono spans included; Latin around them stays on the app's font.
#[test]
fn math_alphanumerics_use_one_math_font() {
    let mut ts = TextSystem::default();
    ts.layout_rich("Hello, “café” — naïve…", &[], TextStyle::new(13.0, 400.0), 2.0, None);
    assert!(ts.math.is_none(), "Latin text must not load the math fallback");
    if system_font_files(fallback::MATH_FONT_FILES).is_empty() {
        eprintln!("skipping: no math font installed");
        return;
    }
    let formula = "𝐀𝐁𝐂 𝑥𝑦𝑧 𝒜ℬ𝒞 𝔄𝔅 𝕒𝕓 ℝℂ 𝟎𝟏𝟐 𝛼𝛽𝛾";
    let latin = faces(&mut ts, "Let ", &[], TextStyle::new(13.0, 400.0));
    for (style, spans) in [
        (TextStyle::new(13.0, 400.0), vec![]),
        (TextStyle::new(13.0, 400.0).mono(), vec![]),
        (TextStyle::new(13.0, 400.0), vec![Span { mono: true, ..Span::new(4, 4 + formula.len()) }]),
    ] {
        let text = format!("Let {formula}");
        let glyphs = faces(&mut ts, &text, &spans, style);
        assert!(ts.math.as_ref().is_some_and(|m| !m.is_empty()));
        assert!(glyphs.iter().all(|(_, id)| *id != 0), "tofu in {text:?}: {glyphs:?}");
        if spans.is_empty() && style.family == Family::Sans {
            assert_eq!(glyphs[..4], latin[..], "Latin before a formula keeps the app font");
        }
        let math_glyphs: Vec<_> = text[4..].chars().zip(&glyphs[4..]).filter(|(ch, _)| !ch.is_whitespace()).collect();
        let family = &math_glyphs[0].1.0;
        assert!(fallback::MATH_FAMILIES.contains(&family.as_str()), "{family} is not a math font");
        assert!(math_glyphs.iter().all(|(_, g)| &g.0 == family), "mixed math designs: {math_glyphs:?}");
    }
}

#[test]
fn routes_merge_math_and_emoji_presentation() {
    assert_eq!(fallback::routes("a 𝐀𝐁 b 𝟎"), vec![(2..10, Route::Math), (13..17, Route::Math)]);
    assert!(fallback::routes("plain ascii").is_empty());
    let (heart, flag) = ("❤\u{FE0F}", "🏳\u{FE0F}\u{200D}🌈");
    let flag_at = 1 + heart.len() + '❤'.len_utf8();
    assert_eq!(fallback::routes(&format!("a{heart}❤{flag}")), vec![(1..1 + heart.len(), Route::Emoji), (flag_at..flag_at + flag.len(), Route::Emoji)]);
}

#[test]
fn emoji_default_presentation_routes() {
    assert_eq!(fallback::routes("😀😀 @kit 🎉 docs"), vec![(0..8, Route::Emoji), (14..18, Route::Emoji)]);
    for text in ["😀", "🎉", "✅", "⚡", "😀\u{FE0F}", "❤\u{FE0F}", "👩🏽\u{200D}💻", "🏳\u{FE0F}\u{200D}🌈", "🇫🇷"] {
        assert_eq!(fallback::routes(text), vec![(0..text.len(), Route::Emoji)], "{text:?}");
    }
    for text in ["❤ ☀ ✔ ☺ ©", "😀\u{FE0E}", "✅\u{FE0E}", "⚡\u{FE0E}", "plain ascii"] {
        assert!(fallback::routes(text).is_empty(), "{text:?} keeps text presentation");
    }
    assert_eq!(fallback::routes("😀\u{FE0E}😀"), vec![(7..11, Route::Emoji)]);
}

pub(super) fn colour(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> usize {
    let layout = ts.layout_rich(text, spans, style, 2.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 2.0, [0.0, 0.0], false, &mut quads);
    quads.iter().filter(|q| q.color != 0).count()
}

/// Default emoji and `U+FE0F` use the colour face; text-default symbols and `U+FE0E` keep text priority.
#[test]
fn emoji_presentation_selector_draws_in_colour() {
    let mut ts = TextSystem::default();
    ts.load_symbol_fonts();
    if ts.emoji.is_none() {
        eprintln!("skipping: no colour emoji font installed");
        return;
    }
    eprintln!("EMOJI COLOUR FAMILY: {}", ts.emoji.unwrap());
    let style = TextStyle::new(13.0, 400.0);
    assert_eq!(colour(&mut ts, "a❤\u{FE0F}b ☀\u{FE0F} ✔\u{FE0F}", &[], style), 3);
    assert_eq!(colour(&mut ts, "a❤b ☺\u{FE0E}", &[], style), 0);
    assert_eq!(colour(&mut ts, "🏳\u{FE0F}\u{200D}🌈 👩🏽\u{200D}💻", &[], style), 2, "ZWJ sequences stay one image each");
    let emoji = ts.emoji.unwrap();
    for (style, spans) in [
        (style, vec![]),
        (style.mono(), vec![]),
        (style, vec![Span::new(0, "😀😀 @kit 🎉 docs".len()).mono()]),
    ] {
        let mut cold = TextSystem::default();
        assert!(cold.emoji.is_none());
        assert_eq!(colour(&mut cold, "😀😀 @kit 🎉 docs", &spans, style), 3);
        assert_eq!(cold.emoji, Some(emoji));
        let glyphs = faces(&mut cold, "😀", &spans, style);
        assert_eq!(glyphs.len(), 1);
        assert!(glyphs.iter().all(|(family, id)| family == emoji && *id != 0));
        assert_eq!(colour(&mut cold, "✅ ⚡", &[], style), 2);
        assert_eq!(colour(&mut cold, "🇫🇷", &[], style), 1, "regional flags stay one image");
    }
    println!("EMOJI COLOUR PASS: cold, mono, rich, selectors, ZWJ and flag");
}

/// Each glyph's ink top and bottom in px above the baseline, with its run's weight axis.
fn ink_extents(ts: &mut TextSystem, text: &str, style: TextStyle) -> Vec<(f32, f32)> {
    use skrifa::MetadataProvider;
    use skrifa::instance::{LocationRef, NormalizedCoord, Size};
    use skrifa::outline::{DrawSettings, OutlinePen};
    struct YBounds(f32, f32);
    impl YBounds {
        fn add(&mut self, y: f32) { self.0 = self.0.max(y); self.1 = self.1.min(y); }
    }
    impl OutlinePen for YBounds {
        fn move_to(&mut self, _x: f32, y: f32) { self.add(y); }
        fn line_to(&mut self, _x: f32, y: f32) { self.add(y); }
        fn quad_to(&mut self, _cx0: f32, cy0: f32, _x: f32, y: f32) { self.add(cy0); self.add(y); }
        fn curve_to(&mut self, _c0x: f32, c0y: f32, _c1x: f32, c1y: f32, _x: f32, y: f32) { self.add(c0y); self.add(c1y); self.add(y); }
        fn close(&mut self) {}
    }
    let layout = ts.layout_rich(text, &[], style, 2.0, None);
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
            let run = glyph_run.run();
            let font = run.font();
            let font_ref = FontRef::from_index(font.data.as_ref(), font.index).unwrap();
            let coords: Vec<NormalizedCoord> = run.normalized_coords().iter().map(|c| NormalizedCoord::from_bits(c.to_bits())).collect();
            let outlines = font_ref.outline_glyphs();
            for g in glyph_run.glyphs() {
                let mut pen = YBounds(f32::NEG_INFINITY, f32::INFINITY);
                outlines.get(skrifa::GlyphId::new(g.id)).unwrap().draw(DrawSettings::unhinted(Size::new(run.font_size()), LocationRef::new(&coords)), &mut pen).unwrap();
                out.push((pen.0, pen.1));
            }
        }
    }
    out
}

/// Keyboard symbols a primary font lacks fall back to glyphs that stand on the baseline at
/// about cap height, so `⇧` and `⏎` don't shrink and sink next to the font's capitals.
#[test]
fn keyboard_symbol_fallbacks_match_cap_height() {
    const PLEX: &[u8] = include_bytes!("../../../themes/opencode/assets/fonts/IBMPlexMono-Regular.ttf");
    let mut ts = TextSystem::new(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
    if !cfg!(target_os = "macos") || system_font_files(&["sfnsttf"]).is_empty() {
        eprintln!("skipping: no macOS system font");
        return;
    }
    for size in [13.0, 15.0] {
        let glyphs = ink_extents(&mut ts, "H⌘⇧⏎⌫⎋⌥", TextStyle::new(size, 400.0).mono());
        let (cap, _) = glyphs[0];
        for (ch, (top, bottom)) in "H⌘⇧⏎⌫⎋⌥".chars().zip(&glyphs).skip(1) {
            assert!((top / cap - 1.0).abs() < 0.12, "{ch} at {size}pt: top {top:.1} vs cap {cap:.1}");
            assert!(bottom.abs() < cap * 0.06, "{ch} at {size}pt: bottom {bottom:.1} off the baseline");
        }
    }
}

/// Emoji shape with the system's colour emoji font and draw as colour images about the
/// size of the text around them, not as blank alpha glyphs.
#[test]
fn emoji_draw_as_colour_images_beside_text() {
    let mut ts = TextSystem::default();
    ts.load_symbol_fonts();
    if ts.emoji.is_none() {
        eprintln!("skipping: no colour emoji font installed");
        return;
    }
    let style = TextStyle::new(13.0, 400.0);
    let layout = ts.layout_rich("Done 🎉", &[], style, 2.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 2.0, [0.0, 0.0], false, &mut quads);
    let letters: Vec<_> = quads.iter().filter(|q| q.color == 0).collect();
    let emoji: Vec<_> = quads.iter().filter(|q| q.color != 0).collect();
    assert_eq!((letters.len(), emoji.len()), (4, 1), "{quads:?}");
    let e = emoji[0];
    let d = letters[0];
    assert!(e.rect[0] > letters[3].rect[0] + letters[3].rect[2], "after the text: {e:?}");
    assert!((20.0..40.0).contains(&e.rect[3]), "about 13pt at 2x: {e:?}");
    // It sits on the line: overlapping the capital D's ink, not above or below it.
    assert!(e.rect[1] < d.rect[1] + d.rect[3] && e.rect[1] + e.rect[3] > d.rect[1], "{e:?} vs {d:?}");
    let pixels = ts.color_glyph(e.color);
    let (w, h) = pixels.size();
    assert_eq!((w as f32, h as f32), (e.rect[2], e.rect[3]));
    let coloured = pixels.rgba().chunks(4).filter(|p| p[3] > 128 && (p[0].abs_diff(p[1]) > 40 || p[1].abs_diff(p[2]) > 40)).count();
    assert!(coloured > (w * h / 10) as usize, "only {coloured} coloured pixels");
    // Drawing it again reuses the image.
    let mut again = Vec::new();
    ts.glyphs_for_layout(&layout, 2.0, [0.0, 0.0], false, &mut again);
    assert_eq!(again.iter().filter(|q| q.color != 0).map(|q| q.color).collect::<Vec<_>>(), vec![e.color]);
    assert_eq!(ts.color_pixels.len(), 1);
}

#[test]
fn run_cells_draw_the_run_glyphs_and_marks_stay_with_their_base() {
    let mut ts = TextSystem::default();
    let style = rune_core::tok::type_::BODY;
    // No precomposed x-acute, so the accent is its own zero-advance glyph after "x".
    let run = Run::new("x\u{301}yAV");
    let r = ts.run_layout(&run, style, 2.0);
    let mut whole = Vec::new();
    ts.glyphs_for_layout(&r.layout, 2.0, [0.0, 0.0], false, &mut whole);
    let mut cells = Vec::new();
    for at in [0, 3, 4, 5] {
        let mut one = Vec::new();
        ts.glyphs_in(&r, at, 2.0, [0.0, 0.0], &mut one);
        cells.push(one);
    }
    assert_eq!(cells.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 1, 1], "the accent draws in the x cell");
    let rects: Vec<_> = cells.concat().iter().map(|q| q.rect).collect();
    assert_eq!(rects, whole.iter().map(|q| q.rect).collect::<Vec<_>>(), "cells draw exactly the run's glyphs");
    // Widths tile the run and sum to its measured width.
    let sum: f32 = [0, 3, 4, 5].iter().map(|&at| r.advance(at, 2.0).unwrap()).sum();
    assert!((sum - ts.measure(run.as_str(), style, 2.0).0).abs() < 1e-3, "{sum}");
}

#[test]
fn run_lookups_off_a_grapheme_start_find_nothing() {
    let mut ts = TextSystem::default();
    let run = Run::new("x\u{301}y");
    let r = ts.run_layout(&run, rune_core::tok::type_::BODY, 2.0);
    for at in [1, 2, 4, 99] {
        assert_eq!((r.x(at), r.advance(at, 2.0)), (None, None), "byte {at}");
        let mut out = Vec::new();
        ts.glyphs_in(&r, at, 2.0, [0.0, 0.0], &mut out);
        assert!(out.is_empty());
    }
}

/// Both current ("Noto Sans Symbols 2") and legacy ("Noto Sans Symbols2") Noto Symbols 2 family
/// names match Linux's symbol fallback list and resolve before colour emoji.
#[test]
fn linux_symbol_fallbacks_include_noto_sans_symbols_2() {
    use std::sync::Arc;
    use parley::fontique::{Blob, FontInfoOverride};

    const FONT: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

    let aliases = fonts::aliases::FamilyAliases::default();
    for family in ["Noto Sans Symbols 2", "Noto Sans Symbols2"] {
        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        collection.register_fonts(Blob::new(Arc::new(FONT)), Some(FontInfoOverride { family_name: Some(family), ..Default::default() }));
        assert_eq!(system_fonts::present_families(&mut collection, &aliases, system_fonts::LINUX_SYMBOL_FAMILIES), vec![family]);
    }
    let pos = |name: &str| system_fonts::LINUX_SYMBOL_FAMILIES.iter().position(|f| *f == name);
    assert!(pos("Noto Sans Symbols 2") < pos("Noto Color Emoji"));
    assert!(pos("Noto Sans Symbols2") < pos("Noto Color Emoji"));
}

/// Linux symbol fallbacks include Noto Sans right after DejaVu Sans so Latin combining marks
/// Inter lacks (U+0322, U+0335, U+0336) resolve on Noto-only systems without DejaVu Sans.
#[test]
fn linux_symbol_fallbacks_include_noto_sans_after_dejavu() {
    use std::sync::Arc;
    use parley::fontique::{Blob, FontInfoOverride};

    const FONT: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

    // Noto-only system (no DejaVu Sans): Noto Sans resolves ahead of symbol and emoji fonts.
    let mut noto_only = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    for family in ["Noto Sans", "Noto Sans Symbols 2", "Noto Color Emoji"] {
        noto_only.register_fonts(Blob::new(Arc::new(FONT)), Some(FontInfoOverride { family_name: Some(family), ..Default::default() }));
    }
    let aliases = fonts::aliases::FamilyAliases::default();
    assert_eq!(
        system_fonts::present_families(&mut noto_only, &aliases, system_fonts::LINUX_SYMBOL_FAMILIES),
        vec!["Noto Sans", "Noto Sans Symbols 2", "Noto Color Emoji"],
    );

    // When DejaVu Sans is also installed, it stays ahead of Noto Sans.
    let mut both = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    for family in ["Noto Sans", "DejaVu Sans"] {
        both.register_fonts(Blob::new(Arc::new(FONT)), Some(FontInfoOverride { family_name: Some(family), ..Default::default() }));
    }
    assert_eq!(
        system_fonts::present_families(&mut both, &aliases, system_fonts::LINUX_SYMBOL_FAMILIES),
        vec!["DejaVu Sans", "Noto Sans"],
    );

    // File-name fragments match Noto Sans's upright regular or variable file without matching
    // other Noto Sans* script families.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let matches_symbol_files = |file: &str| {
            let name = system_fonts::font_file_name(std::path::Path::new(file)).unwrap();
            system_fonts::LINUX_SYMBOL_FONT_FILES.iter().any(|frag| name.contains(frag))
        };
        assert!(matches_symbol_files("NotoSans-Regular.ttf"));
        assert!(matches_symbol_files("NotoSans[wdth,wght].ttf"));
        assert!(!matches_symbol_files("NotoSansArabic-Regular.ttf"));
        assert!(!matches_symbol_files("NotoSansCJK-Regular.ttc"));
        assert!(!matches_symbol_files("NotoSans-Italic.ttf"));
    }
}

/// Inserts an empty SFNT table record for `tag` into `font`'s table directory so parsers see
/// `tag` without changing any existing table's bytes.
fn with_sfnt_table(font: &[u8], tag: [u8; 4]) -> Vec<u8> {
    let num = u16::from_be_bytes([font[4], font[5]]) as usize;
    let dir_end = 12 + num * 16;
    let mut records: Vec<[u8; 16]> = font[12..dir_end]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|&rec| {
            let mut rec = rec;
            let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) + 16;
            rec[8..12].copy_from_slice(&off.to_be_bytes());
            rec
        })
        .collect();
    let mut added = [0u8; 16];
    added[0..4].copy_from_slice(&tag);
    let end = (font.len() as u32) + 16;
    added[8..12].copy_from_slice(&end.to_be_bytes());
    let at = records.partition_point(|rec| rec[0..4] < tag[..]);
    records.insert(at, added);
    let mut out = Vec::with_capacity(font.len() + 16);
    out.extend_from_slice(&font[0..4]);
    out.extend_from_slice(&((num + 1) as u16).to_be_bytes());
    out.extend_from_slice(&font[6..12]);
    for rec in records {
        out.extend_from_slice(&rec);
    }
    out.extend_from_slice(&font[dir_end..]);
    out
}

/// A colour emoji family whose name does not contain "Emoji" (such as Twemoji or JoyPixels) is
/// recognised by its colour tables and kept at the end of `symbol_families` when non-emoji
/// fallbacks are added later.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn non_emoji_named_color_emoji_stays_last_in_symbol_families() {
    const FONT: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

    let dir = std::env::temp_dir().join(format!("rune-text-emoji-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mono_path = dir.join("mono.ttf");
    let color_path = dir.join("color.ttf");
    std::fs::write(&mono_path, FONT).unwrap();
    std::fs::write(&color_path, with_sfnt_table(FONT, *b"COLR")).unwrap();

    // A non-emoji fallback added after `ts.emoji = Some("Twemoji")` inserts before Twemoji,
    // even though "Twemoji" does not contain "Emoji". Use `TextSystem::empty()` so host
    // slot/symbol fallbacks (e.g. Apple Color Emoji on macOS) do not pre-populate `emoji`.
    let mut ts = TextSystem::empty();
    ts.symbol_families = vec!["DejaVu Sans", "Twemoji"];
    ts.emoji = Some("Twemoji");
    ts.add_symbol_files(vec![mono_path.clone()]);
    assert_eq!(ts.symbol_families, vec!["DejaVu Sans", "IBM Plex Mono", "Twemoji"]);
    assert_eq!(ts.emoji, Some("Twemoji"));

    // A colour font file whose family name does not contain "Emoji" is recognised as the emoji
    // family and placed at the end.
    let mut ts_color = TextSystem::empty();
    ts_color.symbol_families = vec!["DejaVu Sans"];
    ts_color.add_symbol_files(vec![color_path.clone()]);
    assert_eq!(ts_color.emoji, Some("IBM Plex Mono"));
    assert_eq!(ts_color.symbol_families, vec!["DejaVu Sans", "IBM Plex Mono"]);

    // `add_fallback_emoji` loads the generic emoji family when none is set, and keeps
    // Noto Color Emoji first when it is already installed.
    let mut ts_fallback = TextSystem::empty();
    ts_fallback.symbol_families = vec!["DejaVu Sans"];
    ts_fallback.add_fallback_emoji("Twemoji", vec![color_path.clone()]);
    assert_eq!(ts_fallback.emoji, Some("IBM Plex Mono"));
    assert_eq!(ts_fallback.symbol_families, vec!["DejaVu Sans", "IBM Plex Mono"]);

    let mut ts_noto = TextSystem::empty();
    ts_noto.symbol_families = vec!["DejaVu Sans", "Noto Color Emoji"];
    ts_noto.emoji = Some("Noto Color Emoji");
    ts_noto.add_fallback_emoji("Twemoji", vec![color_path]);
    assert_eq!(ts_noto.emoji, Some("Noto Color Emoji"));
    assert_eq!(ts_noto.symbol_families, vec!["DejaVu Sans", "Noto Color Emoji"]);

    std::fs::remove_dir_all(&dir).ok();
}

/// `first_color_emoji_family` picks the first colour font (`COLR`, `CBDT` or `sbix`) from
/// `GenericFamily::Emoji`, skipping monochrome fonts such as DejaVu Sans or Noto Emoji, and
/// `reader_has_color_table` checks single SFNT files and TTC face indices without full reads.
#[test]
fn generic_emoji_lookup_picks_first_color_font() {
    use std::io::Cursor;
    use std::sync::Arc;
    use parley::fontique::{Blob, FontInfoOverride, GenericFamily};

    const FONT: &[u8] = include_bytes!("../../rune/assets/IBMPlexMono-Regular.ttf");

    let colr = with_sfnt_table(FONT, *b"COLR");
    let cbdt = with_sfnt_table(FONT, *b"CBDT");
    let sbix = with_sfnt_table(FONT, *b"sbix");

    assert!(!system_fonts::reader_has_color_table(&mut Cursor::new(FONT), Some(0)));
    assert!(system_fonts::reader_has_color_table(&mut Cursor::new(colr.as_slice()), Some(0)));
    assert!(system_fonts::reader_has_color_table(&mut Cursor::new(cbdt.as_slice()), Some(0)));
    assert!(system_fonts::reader_has_color_table(&mut Cursor::new(sbix.as_slice()), Some(0)));
    assert!(!system_fonts::reader_has_color_table(&mut Cursor::new(b""), None));
    assert!(!system_fonts::reader_has_color_table(&mut Cursor::new(b"not a font"), None));

    // Minimal TTC header with face 0 monochrome and face 1 COLR.
    let face0_off = 20u32;
    let face1_off = face0_off + 28;
    let mut ttc = Vec::new();
    ttc.extend_from_slice(b"ttcf");
    ttc.extend_from_slice(&[0, 1, 0, 0]);
    ttc.extend_from_slice(&2u32.to_be_bytes());
    ttc.extend_from_slice(&face0_off.to_be_bytes());
    ttc.extend_from_slice(&face1_off.to_be_bytes());
    // Face 0: 1 table ("head")
    ttc.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    ttc.extend_from_slice(b"head            ");
    // Face 1: 1 table ("COLR")
    ttc.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    ttc.extend_from_slice(b"COLR            ");
    assert!(!system_fonts::reader_has_color_table(&mut Cursor::new(ttc.as_slice()), Some(0)));
    assert!(system_fonts::reader_has_color_table(&mut Cursor::new(ttc.as_slice()), Some(1)));
    assert!(system_fonts::reader_has_color_table(&mut Cursor::new(ttc.as_slice()), None));
    assert!(!system_fonts::reader_has_color_table(&mut Cursor::new(ttc.as_slice()), Some(2)));

    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let dejavu = collection.register_fonts(
        Blob::new(Arc::new(FONT)),
        Some(FontInfoOverride { family_name: Some("DejaVu Sans"), ..Default::default() }),
    )[0].0;
    let noto_mono = collection.register_fonts(
        Blob::new(Arc::new(FONT)),
        Some(FontInfoOverride { family_name: Some("Noto Emoji"), ..Default::default() }),
    )[0].0;
    let twemoji = collection.register_fonts(
        Blob::new(Arc::new(colr)),
        Some(FontInfoOverride { family_name: Some("Twemoji"), ..Default::default() }),
    )[0].0;
    let joypixels = collection.register_fonts(
        Blob::new(Arc::new(cbdt)),
        Some(FontInfoOverride { family_name: Some("JoyPixels"), ..Default::default() }),
    )[0].0;

    // Skips monochrome families (DejaVu Sans, Noto Emoji) to find Twemoji.
    collection.set_generic_families(GenericFamily::Emoji, [dejavu, noto_mono, twemoji, joypixels].into_iter());
    assert_eq!(system_fonts::first_color_emoji_family(&mut collection), Some((twemoji, "Twemoji".into())));

    // Finds JoyPixels when it is first among colour emoji families.
    collection.set_generic_families(GenericFamily::Emoji, [joypixels, twemoji].into_iter());
    assert_eq!(system_fonts::first_color_emoji_family(&mut collection), Some((joypixels, "JoyPixels".into())));

    // Returns None when only monochrome families are installed.
    collection.set_generic_families(GenericFamily::Emoji, [dejavu, noto_mono].into_iter());
    assert_eq!(system_fonts::first_color_emoji_family(&mut collection), None);
}

/// On Windows, static system fonts use DirectWrite's weight pick for ASCII text too, so adding
/// a covered non-ASCII character (such as `…` or `é`) does not change the face or weight of
/// the shared ASCII prefix. Bundled fonts keep their own matching.
#[cfg(target_os = "windows")]
#[test]
fn windows_system_font_weight_matches_for_ascii_and_unicode() {
    let mut ts = TextSystem::default();
    ts.load_installed("Segoe UI");
    if ts.font_cx.collection.family_id("Segoe UI").is_none() {
        eprintln!("skipping: Segoe UI not installed");
        return;
    }
    let first_face = |ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle, at: usize| {
        let mut found = None;
        runs(ts, text, spans, style, |run, font| {
            if found.is_none() && run.run().text_range().contains(&at) {
                use skrifa::MetadataProvider;
                let raw = run.run().font();
                found = Some((raw.data.id(), raw.index, font.attributes().weight.value().round() as u16));
            }
        });
        found.expect("run covering byte offset")
    };

    let segoe = TextStyle::new(13.0, 500.0).family(Family::Named("Segoe UI"));
    let ascii = first_face(&mut ts, "Sample motion 'cafe' - ...", &[], segoe, 0);
    for text in [
        "Sample motion 'cafe' - …",
        "Sample motion 'café' - ...",
        "Sample motion — test",
    ] {
        let unicode = first_face(&mut ts, text, &[], segoe, 0);
        assert_eq!(ascii, unicode, "Segoe UI 500 ASCII prefix differed for {text:?}");
    }
    assert_eq!(ascii.2, 600, "DirectWrite breaks the 400/600 tie at 500 toward 600");

    // A weight-500 span inside a regular label behaves the same for ASCII and Unicode.
    let regular = TextStyle::new(13.0, 400.0).family(Family::Named("Segoe UI"));
    let span = [Span::new(6, 12).weight(500.0)];
    assert_eq!(
        first_face(&mut ts, "plain medium", &span, regular, 6),
        first_face(&mut ts, "plain medium…", &span, regular, 6),
    );

    // Exact weights keep their faces, and bundled Inter keeps its own 500 face.
    for weight in [400.0, 600.0, 700.0] {
        let style = TextStyle::new(13.0, weight).family(Family::Named("Segoe UI"));
        let face = first_face(&mut ts, "Sample", &[], style, 0);
        assert_eq!(face, first_face(&mut ts, "Sample…", &[], style, 0));
        assert_eq!(face.2, weight as u16);
    }
    let inter = TextStyle::new(13.0, 500.0);
    let inter_ascii = first_face(&mut ts, "Sample", &[], inter, 0);
    assert_eq!(inter_ascii, first_face(&mut ts, "Sample…", &[], inter, 0));
    assert_eq!(inter_ascii.2, 500);
}

#[test]
fn lend_reuses_spare_and_restores_on_panic() {
    std::thread::spawn(|| {
        assert!(!crate::measurer_initialized());
        let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
        let style = TextStyle::new(14.0, 400.0);
        let before = ts.shaped;
        crate::lend(&mut ts, || {
            crate::with_text(|t| {
                let _ = t.layout_rich("hello lend", &[], style, 1.0, None);
            });
        });
        assert!(ts.shaped > before, "with_text must shape into the lent TextSystem");
        assert!(!crate::measurer_initialized(), "lent calls must not initialize MEASURER");

        // Unwinding inside `lend` must still restore `ts` intact and allow subsequent lends.
        let shaped_before_panic = ts.shaped;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::lend(&mut ts, || {
                crate::with_text(|t| {
                    let _ = t.layout_rich("before unwind", &[], style, 1.0, None);
                });
                panic!("simulated unwind");
            });
        }));
        assert!(res.is_err());
        assert!(ts.shaped > shaped_before_panic, "ts must be restored with its mutations on panic");

        // Second lend reuses SPARE_EMPTY and continues shaping into `ts`.
        let shaped_after_panic = ts.shaped;
        crate::lend(&mut ts, || {
            crate::with_text(|t| {
                let _ = t.layout_rich("after unwind", &[], style, 1.0, None);
            });
        });
        assert!(ts.shaped > shaped_after_panic);
        assert!(!crate::measurer_initialized());
    })
    .join()
    .unwrap();
}

#[test]
fn cached_layout_probe_and_nowrap_reuse_without_leaking_wrap_anywhere() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);
    let opts_any = RichLayoutOptions::new().wrap_anywhere();
    let opts_norm = RichLayoutOptions::new();
    let text = "Supercalifragilisticexpialidocious";

    // Cold probe returns None without shaping or breaking.
    let (s0, r0) = (ts.shaped, ts.rebroken);
    assert!(ts.cached_layout_rich_with(text, &[], style, 1.0, None, opts_any).is_none());
    assert_eq!((ts.shaped, ts.rebroken), (s0, r0));

    // Shape unwrapped with `wrap_anywhere = true`.
    let any_unwrapped = ts.layout_rich_with(text, &[], style, 1.0, None, opts_any);
    assert_eq!(ts.shaped, s0 + 1);

    // Probe hits without shaping or re-breaking.
    let probed = ts.cached_layout_rich_with(text, &[], style, 1.0, None, opts_any).unwrap();
    assert_eq!(probed.full_width().to_bits(), any_unwrapped.full_width().to_bits());
    assert_eq!((ts.shaped, ts.rebroken), (s0 + 1, r0));

    // Plain `wrap_anywhere = false, max_width = None` reuses the cached unwrapped layout with
    // zero new shapes and zero re-breaks.
    let norm_unwrapped = ts.layout_rich_with(text, &[], style, 1.0, None, opts_norm);
    assert_eq!(norm_unwrapped.full_width().to_bits(), any_unwrapped.full_width().to_bits());
    assert_eq!((ts.shaped, ts.rebroken), (s0 + 1, r0));

    // A later wrapped `wrap_anywhere = false` request MUST NOT inherit `wrap_anywhere = true`
    // from `self.shapes`: a single long word stays on 1 line under OverflowWrap::Normal, whereas
    // `wrap_anywhere = true` breaks it across multiple lines.
    let narrow = 40.0;
    let norm_wrapped = ts.layout_rich_with(text, &[], style, 1.0, Some(narrow), opts_norm);
    let any_wrapped = ts.layout_rich_with(text, &[], style, 1.0, Some(narrow), opts_any);
    assert_eq!(norm_wrapped.len(), 1, "wrap_anywhere=false must keep unbroken word on 1 line");
    assert!(any_wrapped.len() > 1, "wrap_anywhere=true must break long word");
}

#[test]
fn ascii_line_max_width_rejects_controls_and_bounds_parley() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let opts = RichLayoutOptions::new().wrap_anywhere();
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let style = TextStyle::new(13.0, 400.0);
        let ascii = ts.ascii_line(style, scale, true).expect("Inter printable ASCII");
        // Control bytes and non-ASCII must be rejected (never panic or index out of bounds).
        for bad in ["\x00", "a\tb", "a\nb", "a\x1fb", "a\x7fb", "e\u{301}", "—"] {
            assert!(ascii.max_width(bad).is_none(), "must reject {bad:?}");
        }
        assert_eq!(
            ascii.max_width(""),
            Some(ts.layout_rich_with("", &[], style, scale, None, opts).full_width())
        );
        for sample in [
            "Ctrl+Alt+Shift+W",
            "Ctrl+Shift+Tab",
            "AVToWaYr)f\"(V'",
            "WWWWMMMM@@@@",
            "Trail   ",
            " ",
            "Quick brown fox jumps over 1234567890!",
        ] {
            let ub = ascii.max_width(sample).expect("Inter bound must exist");
            let actual = ts.layout_rich_with(sample, &[], style, scale, None, opts).full_width();
            assert!(
                ub >= actual,
                "scale={scale} sample={sample:?}: upper bound {ub} < actual {actual}"
            );
        }
    }
}

#[test]
fn non_color_face_uses_cached_face_kind_and_matches_masks() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(13.0, 400.0);
    for mode in [FontSmoothing::WindfoilChromium, FontSmoothing::On, FontSmoothing::Off] {
        ts.set_font_smoothing(mode);
        let mut quads = Vec::new();
        ts.glyphs("Shortcuts Ctrl+Alt+Shift+W", style, 1.0, [0.0, 0.0], &mut quads);
        assert!(!quads.is_empty(), "mode {mode:?} emitted glyphs");
        assert!(quads.iter().all(|q| q.color == 0), "plain face must emit non-color quads");
    }
    assert!(
        !ts.face_kinds.is_empty()
            && ts.face_kinds.values().all(|k| *k != crate::raster::windfoil::FaceKind::Color),
        "Inter must be cached as non-color"
    );
}

#[test]
fn fallback_coverage_cache_respects_family_mono_and_invalidates() {
    use parley::fontique::{Blob, FontInfoOverride, FontStyle, FontWeight};
    use skrifa::raw::FontRef;
    use skrifa::MetadataProvider;

    const INTER: &[u8] = include_bytes!("../../rune/assets/Inter-Regular.ttf");

    // Build a minimal SFNT copy of Inter whose `cmap` covers only `'é'` (U+00E9), omitting `'—'` (U+2014).
    let only_e_acute: Vec<u8> = {
        let gid_e = FontRef::new(INTER)
            .unwrap()
            .charmap()
            .map('é')
            .unwrap()
            .to_u32() as u16;
        let mut cmap = Vec::new();
        for w in [
            0u16, 1, 3, 1, 0, 12, // header + Platform 3 Encoding 1 at offset 12
            4, 32, 0, 4, 4, 1, 0, // Format 4 subtable (segCount=2)
            0x00E9, 0xFFFF, 0, // endCode + reservedPad
            0x00E9, 0xFFFF, // startCode
            gid_e.wrapping_sub(0x00E9), 1, // idDelta
            0, 0, // idRangeOffset
        ] {
            cmap.extend_from_slice(&w.to_be_bytes());
        }
        let u16_be = |b: &[u8], o: usize| u16::from_be_bytes([b[o], b[o + 1]]);
        let u32_be = |b: &[u8], o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let n = u16_be(INTER, 4) as usize;
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(n);
        for i in 0..n {
            let off = 12 + i * 16;
            let t: [u8; 4] = INTER[off..off + 4].try_into().unwrap();
            let t_off = u32_be(INTER, off + 8) as usize;
            let t_len = u32_be(INTER, off + 12) as usize;
            if t == *b"cmap" {
                tables.push((t, cmap.clone()));
            } else if t != *b"DSIG" {
                tables.push((t, INTER[t_off..t_off + t_len].to_vec()));
            }
        }
        tables.sort_by_key(|(t, _)| *t);
        let num = tables.len() as u16;
        let (mut es, mut sr) = (0u16, 16u16);
        while sr * 2 <= num * 16 {
            sr *= 2;
            es += 1;
        }
        let mut out = Vec::new();
        out.extend_from_slice(&u32_be(INTER, 0).to_be_bytes());
        for w in [num, sr, es, num * 16 - sr] {
            out.extend_from_slice(&w.to_be_bytes());
        }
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
    };

    let full_blob = Blob::new(std::sync::Arc::new(INTER));
    let partial_blob = Blob::new(std::sync::Arc::new(only_e_acute));

    let mut ts = TextSystem::new_local(&[], ("CovSans", "CovMono"));
    ts.symbol_families.clear();
    ts.fallbacks.set_symbols_loaded(true);
    ts.fallbacks.mark_asked('—');
    ts.fallbacks.invalidate_coverage();

    // Register contrasting faces so every key component flips true <-> false:
    // - CovSans 400 Normal: lacks `'—'`, covers `'é'`
    // - CovSans 700 Normal: covers `'—'` and `'é'` (weight contrast)
    // - CovSans 400 Italic: covers `'—'` and `'é'` (italic contrast)
    // - CovMono 400 Normal: covers `'—'` and `'é'` (Family::Mono + mono_span contrast)
    // - CovAlt  400 Normal: covers `'—'` and `'é'` (Family::Named + apply_families contrast)
    let register = |col: &mut parley::fontique::Collection,
                    blob: &Blob<u8>,
                    family: &str,
                    weight: f32,
                    italic: bool| {
        col.register_fonts(
            blob.clone(),
            Some(FontInfoOverride {
                family_name: Some(family),
                weight: Some(FontWeight::new(weight)),
                style: Some(if italic { FontStyle::Italic } else { FontStyle::Normal }),
                ..Default::default()
            }),
        );
    };
    register(&mut ts.font_cx.collection, &partial_blob, "CovSans", 400.0, false);
    register(&mut ts.font_cx.collection, &full_blob, "CovSans", 700.0, false);
    register(&mut ts.font_cx.collection, &full_blob, "CovSans", 400.0, true);
    register(&mut ts.font_cx.collection, &full_blob, "CovMono", 400.0, false);
    register(&mut ts.font_cx.collection, &full_blob, "CovAlt", 400.0, false);

    let sans_400 = TextStyle::new(13.0, 400.0);
    let sans_700 = TextStyle::new(13.0, 700.0);
    let sans_italic = TextStyle::new(13.0, 400.0).italic();
    let mono_400 = sans_400.mono();
    let named_alt = TextStyle { family: Family::Named("CovAlt"), ..sans_400 };
    let empty_mono = crate::layout::span_map::SpanMap::empty();
    let text = "é—";
    let routes = crate::fonts::fallback::routes(text);
    assert!(routes.is_empty());

    // 1. Char contrast on identical style: `'é'` covered (true), `'—'` uncovered (false).
    ts.load_fallbacks(text, sans_400, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, 'é'), Some(true));
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));
    let count_after_first = ts.fallbacks.coverage_cache_len();
    ts.load_fallbacks(text, sans_400, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_len(), count_after_first);

    // 2. Family contrast (`Sans` false vs `Mono` true vs `Named("CovAlt")` true).
    ts.load_fallbacks("—", mono_400, &[], &empty_mono, &[], &routes, None);
    ts.load_fallbacks("—", named_alt, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Mono, false, 400.0, false, '—'), Some(true));
    assert_eq!(
        ts.fallbacks.coverage_cache_get(Family::Named("CovAlt"), false, 400.0, false, '—'),
        Some(true)
    );
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));

    // 3. `mono_span` contrast (`Sans` + `mono_span=true` true vs `mono_span=false` false).
    let mono_span = crate::layout::span_map::SpanMap::new([(0.."—".len(), ())]);
    ts.load_fallbacks("—", sans_400, &[], &mono_span, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, true, 400.0, false, '—'), Some(true));
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));

    // 4. Weight contrast (`weight=700` true vs `weight=400` false).
    ts.load_fallbacks("—", sans_700, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 700.0, false, '—'), Some(true));
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));

    // 5. Italic contrast (`italic=true` true vs `italic=false` false).
    ts.load_fallbacks("—", sans_italic, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, true, '—'), Some(true));
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));

    // 6. Real mutation #1: `apply_families` invalidates cache and flips `'—'` false -> true,
    //    and suppresses fallback dispatch (`asked` stays clear when covered).
    ts.fallbacks.clear_asked();
    ts.apply_families("CovAlt", "CovMono");
    assert_eq!(ts.fallbacks.coverage_cache_len(), 0, "apply_families must invalidate coverage cache");
    ts.load_fallbacks("—", sans_400, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(true));
    assert!(
        !ts.fallbacks.was_asked('—'),
        "covered outcome must not dispatch missing-char fallback"
    );

    // 7. Real mutation #2: switch back to `CovSans` (caches false), then `add_symbol_files`
    //    (mutates collection + `symbol_families` without calling `drop_shaped`) invalidates the
    //    cache and flips `'—'` from false -> true.
    ts.apply_families("CovSans", "CovMono");
    ts.symbol_families.clear();
    ts.fallbacks.set_symbols_loaded(true);
    ts.fallbacks.mark_asked('—');
    ts.fallbacks.invalidate_coverage();
    ts.load_fallbacks("—", sans_400, &[], &empty_mono, &[], &routes, None);
    assert_eq!(ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'), Some(false));

    let inter_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/assets/Inter-Regular.ttf");
    ts.add_symbol_files(vec![inter_path]);
    assert_eq!(ts.fallbacks.coverage_cache_len(), 0, "add_symbol_files must invalidate coverage cache");
    ts.load_fallbacks("—", sans_400, &[], &empty_mono, &[], &routes, None);
    assert_eq!(
        ts.fallbacks.coverage_cache_get(Family::Sans, false, 400.0, false, '—'),
        Some(true),
        "newly added symbol fallback file must flip cached outcome false -> true"
    );
}
