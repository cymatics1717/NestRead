//! Text shaping/measurement engine on top of cosmic-text.
//!
//! All pagination measurements and all on-screen glyphs come from this one
//! engine, so measured page heights and rendered heights agree by
//! construction (the property the Qt slicer had to chase with a repair loop).

use cosmic_text::{
    Align, Attrs, Buffer, Cursor, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight,
};
use unicode_script::Script;

/// Font fallback chains. cosmic-text's built-in Android fallback list is
/// empty, which makes any glyph missing from the primary font render as
/// tofu on Android (and on Wasm, where only the embedded font exists).
/// Our chain ends with the embedded Droid Sans Fallback so coverage is
/// complete everywhere.
struct AppFallback;

const COMMON_FALLBACK: &[&str] = &[
    "Noto Sans",
    "Droid Sans",
    "DejaVu Sans",
    "Noto Sans CJK SC",
    "Noto Sans CJK TC",
    "Noto Sans CJK JP",
    "Noto Sans CJK KR",
    "Noto Sans CJK",
    "Droid Sans Fallback",
];

const CJK_FALLBACK: &[&str] = &[
    "Noto Sans CJK SC",
    "Noto Sans CJK TC",
    "Noto Sans CJK JP",
    "Noto Sans CJK KR",
    "Noto Sans CJK",
    "Droid Sans Fallback",
];

impl cosmic_text::Fallback for AppFallback {
    fn common_fallback(&self) -> &[&'static str] {
        COMMON_FALLBACK
    }
    fn forbidden_fallback(&self) -> &[&'static str] {
        &[]
    }
    fn script_fallback(&self, script: Script, _locale: &str) -> &[&'static str] {
        match script {
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul => CJK_FALLBACK,
            _ => &[],
        }
    }
}

/// Embedded CJK fallback used where the platform font database has no CJK
/// coverage (WebAssembly always; iOS as a safety net).
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub const EMBEDDED_CJK_FONT: &[u8] = include_bytes!("../../../fonts/DroidSansFallbackFull.ttf");

#[derive(Debug, Clone, PartialEq)]
pub struct RunStyle {
    /// None = inherit the page foreground colour.
    pub color: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    /// Font-size multiplier relative to the paragraph base size.
    pub size_scale: f32,
    pub underline: bool,
    /// Raw href when this run is (part of) a link.
    pub link: Option<String>,
}

impl Default for RunStyle {
    fn default() -> Self {
        RunStyle {
            color: None,
            bold: false,
            italic: false,
            mono: false,
            size_scale: 1.0,
            underline: false,
            link: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParaAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

impl ParaAlign {
    fn to_cosmic(self) -> Align {
        match self {
            ParaAlign::Left => Align::Left,
            ParaAlign::Center => Align::Center,
            ParaAlign::Right => Align::Right,
            ParaAlign::Justify => Align::Justified,
        }
    }
}

/// A shaped visual line, broken back into styled fragments for rendering.
#[derive(Debug, Clone)]
pub struct ShapedLine {
    /// Y of the line's top edge relative to the paragraph top.
    pub top: f32,
    pub height: f32,
    pub width: f32,
    /// Byte range in the paragraph's plain text.
    pub start_byte: usize,
    pub end_byte: usize,
    pub fragments: Vec<LineFragment>,
}

#[derive(Debug, Clone)]
pub struct LineFragment {
    pub text: String,
    pub style: RunStyle,
    pub x: f32,
    pub width: f32,
}

#[derive(Debug, Clone, Default)]
pub struct ShapedParagraph {
    pub lines: Vec<ShapedLine>,
    pub height: f32,
}

pub struct TextEngine {
    font_system: FontSystem,
    /// Reused across calls to avoid per-paragraph Buffer construction;
    /// metrics/size/text are reset on every use.
    buffer: Buffer,
    cache: SwashCache,
    /// Whether the font database has an italic face. cosmic-text's matcher
    /// filters by style (not family) and panics when nothing matches, so an
    /// italic request must degrade to normal when no italic face exists
    /// (Android loads only regular system fonts; Wasm/iOS embed a regular
    /// CJK fallback).
    italic_ok: bool,
}

fn font_system_has_italic(db: &fontdb::Database) -> bool {
    db.faces().any(|f| f.style == fontdb::Style::Italic)
}

fn has_family(db: &fontdb::Database, name: &str) -> bool {
    db.faces().any(|f| f.families.iter().any(|(family, _)| family == name))
}

/// Pick the first family that the database actually knows, so a generic
/// family never resolves to an empty match list.
fn resolve_family<'a>(db: &fontdb::Database, preferred: &'a str, fallbacks: &[&'a str]) -> &'a str {
    if has_family(db, preferred) {
        return preferred;
    }
    for family in fallbacks {
        if has_family(db, family) {
            return family;
        }
    }
    preferred
}

fn attrs_for(style: &RunStyle, base_size: f32, line_height: f32, italic_ok: bool) -> Attrs<'static> {
    let family = if style.mono {
        Family::Monospace
    } else {
        Family::SansSerif
    };
    let mut a = Attrs::new()
        .family(family)
        .weight(if style.bold { Weight::BOLD } else { Weight::NORMAL })
        .style(if style.italic && italic_ok {
            Style::Italic
        } else {
            Style::Normal
        });
    if let Some([r, g, b]) = style.color {
        a = a.color(cosmic_text::Color::rgb(r, g, b));
    }
    if (style.size_scale - 1.0).abs() > f32::EPSILON {
        a = a.metrics(Metrics::new(
            base_size * style.size_scale,
            line_height * style.size_scale.max(1.0),
        ));
    }
    a
}

impl TextEngine {
    pub fn new() -> TextEngine {
        TextEngine::with_font_data(&[])
    }

    pub fn with_font_data(extra: &[&[u8]]) -> TextEngine {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // fontdb's load_system_fonts is a no-op on Android: load the
        // platform fonts by path so Latin/digits/CJK all resolve
        // (the embedded Droid fallback alone has no Latin/digit glyphs).
        #[cfg(target_os = "android")]
        for path in [
            "/system/fonts/NotoSansCJK-Regular.ttc",
            "/system/fonts/Roboto-Regular.ttf",
            "/system/fonts/DroidSans.ttf",
            "/system/fonts/NotoSans-Regular.ttf",
            "/system/fonts/DroidSansMono.ttf",
            "/system/fonts/CutiveMono.ttf",
            "/system/fonts/SourceSansPro-Italic.ttf",
            "/system/fonts/SourceSansPro-BoldItalic.ttf",
            "/system/fonts/NotoSerif-Italic.ttf",
        ] {
            let _ = db.load_font_file(path);
        }
        for d in extra {
            db.load_font_source(fontdb::Source::Binary(std::sync::Arc::new((*d).to_vec())));
        }
        // Never point a generic family at a font that isn't in the database:
        // cosmic-text then builds an empty fallback iterator and panics with
        // "no default font found" while shaping (seen on Android for
        // monospace runs, since "Noto Sans Mono" is not a system font).
        let sans = resolve_family(&db, "Noto Sans", &["Droid Sans", "DejaVu Sans", "Droid Sans Fallback"]).to_string();
        let mono = resolve_family(
            &db,
            "Noto Sans Mono",
            &["Droid Sans Mono", "Cutive Mono", "DejaVu Sans Mono", "Droid Sans Fallback"],
        )
        .to_string();
        let serif = resolve_family(&db, "Noto Serif", &["DejaVu Serif", "Droid Sans Fallback"]).to_string();
        db.set_monospace_family(mono);
        db.set_sans_serif_family(sans);
        db.set_serif_family(serif);
        let locale = std::env::var("LANG").unwrap_or_else(|_| "en-US".to_string());
        let italic_ok = font_system_has_italic(&db);
        let mut font_system =
            FontSystem::new_with_locale_and_db_and_fallback(locale, db, AppFallback);
        let buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 20.0));
        TextEngine {
            font_system,
            buffer,
            cache: SwashCache::new(),
            italic_ok,
        }
    }

    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    pub fn with_platform_fonts() -> TextEngine {
        TextEngine::with_font_data(&[EMBEDDED_CJK_FONT])
    }

    /// Shape a paragraph (styled runs) at the given width, returning visual
    /// lines with heights. `line_height` is the base line height in px.
    pub fn shape_paragraph(
        &mut self,
        runs: &[(String, RunStyle)],
        width: f32,
        base_size: f32,
        line_height: f32,
        align: ParaAlign,
    ) -> ShapedParagraph {
        let plain: String = runs.iter().map(|(t, _)| t.as_str()).collect();
        if plain.trim().is_empty() {
            return ShapedParagraph {
                lines: vec![ShapedLine {
                    top: 0.0,
                    height: line_height,
                    width: 0.0,
                    start_byte: 0,
                    end_byte: 0,
                    fragments: Vec::new(),
                }],
                height: line_height,
            };
        }
        // Span ranges in the plain text.
        let mut spans: Vec<(usize, usize, usize)> = Vec::with_capacity(runs.len());
        {
            let mut off = 0;
            for (i, (t, _)) in runs.iter().enumerate() {
                spans.push((off, off + t.len(), i));
                off += t.len();
            }
        }
        // Original-line start offsets (split on '\n').
        let mut line_offsets: Vec<usize> = vec![0];
        for (i, ch) in plain.char_indices() {
            if ch == '\n' {
                line_offsets.push(i + 1);
            }
        }

        let mut lines: Vec<ShapedLine> = Vec::new();
        let italic_ok = self.italic_ok;
        {
            let Self { font_system, buffer, .. } = self;
            let mut borrowed = buffer.borrow_with(font_system);
            borrowed.set_metrics(Metrics::new(base_size, line_height));
            borrowed.set_size(Some(width.max(1.0)), None);
            borrowed.set_rich_text(
                runs.iter().map(|(t, s)| (t.as_str(), attrs_for(s, base_size, line_height, italic_ok))),
                &Attrs::new(),
                Shaping::Advanced,
                Some(align.to_cosmic()),
            );
            borrowed.shape_until_cursor(Cursor::default(), false);

            for run in borrowed.layout_runs() {
                let line_start_base = line_offsets.get(run.line_i).copied().unwrap_or(0);
                let mut fragments: Vec<LineFragment> = Vec::new();
                let mut frag_starts: Vec<usize> = Vec::new();
                let mut line_start = usize::MAX;
                let mut line_end = 0usize;
                let mut width = 0f32;
                for glyph in run.glyphs {
                    let g_start = line_start_base + glyph.start;
                    let g_end = line_start_base + glyph.end;
                    line_start = line_start.min(g_start);
                    line_end = line_end.max(g_end);
                    width = width.max(glyph.x + glyph.w);
                    let run_idx = spans
                        .iter()
                        .find(|(s, e, _)| g_start >= *s && g_start < *e)
                        .map(|s| s.2)
                        .unwrap_or(0);
                    let style = runs[run_idx].1.clone();
                    let extend = matches!(fragments.last(), Some(last)
                        if last.style == style && last.x + last.width <= glyph.x + 0.5);
                    if extend {
                        let last = fragments.last_mut().unwrap();
                        let fs = *frag_starts.last().unwrap();
                        let want = fs + last.text.len();
                        let text_end = g_end.min(plain.len());
                        if want < text_end && plain.is_char_boundary(want) && plain.is_char_boundary(text_end) {
                            last.text.push_str(&plain[want..text_end]);
                        }
                        last.width = (glyph.x + glyph.w) - last.x;
                    } else {
                        let text_end = g_end.min(plain.len());
                        let text = if g_start < text_end
                            && plain.is_char_boundary(g_start)
                            && plain.is_char_boundary(text_end)
                        {
                            plain[g_start..text_end].to_string()
                        } else {
                            String::new()
                        };
                        frag_starts.push(g_start);
                        fragments.push(LineFragment {
                            text,
                            style,
                            x: glyph.x,
                            width: glyph.w,
                        });
                    }
                }
                if line_start == usize::MAX {
                    line_start = line_start_base;
                    line_end = line_start_base;
                }
                lines.push(ShapedLine {
                    top: run.line_top,
                    height: run.line_height,
                    width,
                    start_byte: line_start,
                    end_byte: line_end,
                    fragments,
                });
            }
        }
        let height = lines
            .last()
            .map(|l| l.top + l.height)
            .unwrap_or(line_height);
        ShapedParagraph { lines, height }
    }

    /// Draw one already-shaped line's fragments at physical pixel origin
    /// (x, y) where y is the line's top edge. `f` receives per-pixel coverage
    /// callbacks (i32 x, i32 y, w, h, colour with alpha = coverage).
    pub fn draw_line<F: FnMut(i32, i32, u32, u32, cosmic_text::Color)>(
        &mut self,
        fragments: &[(String, RunStyle)],
        width: f32,
        base_size: f32,
        line_height: f32,
        origin_x: i32,
        origin_y: i32,
        default_color: cosmic_text::Color,
        mut f: F,
    ) {
        if fragments.is_empty() {
            return;
        }
        let italic_ok = self.italic_ok;
        let Self { font_system, buffer, cache, .. } = self;
        let mut borrowed = buffer.borrow_with(font_system);
        borrowed.set_metrics(Metrics::new(base_size, line_height));
        borrowed.set_size(Some(width.max(1.0)), None);
        borrowed.set_rich_text(
            fragments
                .iter()
                .map(|(t, s)| (t.as_str(), attrs_for(s, base_size, line_height, italic_ok))),
            &Attrs::new(),
            Shaping::Advanced,
            Some(Align::Left),
        );
        borrowed.shape_until_cursor(Cursor::default(), false);
        borrowed.draw(cache, default_color, |x, y, w, h, c| {
            f(origin_x + x, origin_y + y, w, h, c);
        });
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        TextEngine::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn italic_request_degrades_without_italic_face() {
        let italic = RunStyle { italic: true, ..Default::default() };
        let plain = attrs_for(&italic, 20.0, 28.0, false);
        assert_eq!(plain.style, Style::Normal);
        let fancy = attrs_for(&italic, 20.0, 28.0, true);
        assert_eq!(fancy.style, Style::Italic);
    }

    #[test]
    fn resolve_family_falls_back_to_loaded_font() {
        let mut db = fontdb::Database::new();
        db.load_font_source(fontdb::Source::Binary(std::sync::Arc::new(
            include_bytes!("../../../fonts/DroidSansFallbackFull.ttf").to_vec(),
        )));
        let picked = resolve_family(&db, "Noto Sans Mono", &["Droid Sans Mono", "Droid Sans Fallback"]);
        assert_eq!(picked, "Droid Sans Fallback");
    }

    #[test]
    fn shapes_cjk_and_latin() {
        let mut eng = TextEngine::new();
        let runs = vec![
            ("Hello ".to_string(), RunStyle::default()),
            (
                "世界你好".to_string(),
                RunStyle {
                    bold: true,
                    ..Default::default()
                },
            ),
        ];
        let shaped = eng.shape_paragraph(&runs, 200.0, 20.0, 28.0, ParaAlign::Left);
        assert!(!shaped.lines.is_empty(), "no lines shaped");
        assert!(shaped.height > 0.0);
        assert!(shaped.lines[0].width > 40.0, "width={}", shaped.lines[0].width);
    }
}
