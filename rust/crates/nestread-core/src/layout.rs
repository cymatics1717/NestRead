//! Chapter pagination.
//!
//! The chapter DOM is flattened into blocks (paragraphs, images, rules,
//! tables), each paragraph is shaped with cosmic-text at the real viewport
//! width, and lines are greedily packed into screen-height pages. This
//! replaces the Qt `QTextDocument` measuring slicer: because the same engine
//! measures and later draws glyphs, page heights fit by construction.
//!
//! Styling fidelity intentionally mirrors the old RichText reader (embedded
//! and linked stylesheets are applied for a small CSS subset; no flex/grid,
//! no ruby layout, no SVG). Tables split between rows; a single row taller
//! than a page is placed whole and may clip — the same accepted limitation
//! as before.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use ego_tree::NodeRef;
use scraper::{Html, Node};

use crate::decode::decode_chapter_text;
use crate::paths::{rel_dir, resolve_rel};
use crate::store::BookStore;
use crate::text::{ParaAlign, RunStyle, TextEngine};

pub const LINE_HEIGHT_RATIO: f32 = 1.35;

// ---------------------------------------------------------------------------
// Output model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PageMetrics {
    /// Content width in logical px (viewport width minus page padding).
    pub width: f32,
    /// Page height in logical px (full container height).
    pub height: f32,
    pub font_px: f32,
}

#[derive(Debug, Clone)]
pub enum DrawItem {
    TextLine {
        x: f32,
        y: f32,
        width_box: f32,
        base_size: f32,
        line_height: f32,
        align: ParaAlign,
        fragments: Vec<(String, RunStyle)>,
    },
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        source: ImageSource,
    },
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: Option<[u8; 3]>,
        border: Option<[u8; 3]>,
    },
}

impl DrawItem {
    fn translated(&self, dx: f32, dy: f32) -> DrawItem {
        match self {
            DrawItem::TextLine { x, y, .. } => DrawItem::TextLine {
                x: x + dx,
                y: y + dy,
                width_box: *width_box_of(self),
                base_size: *base_size_of(self),
                line_height: *line_height_of(self),
                align: *align_of(self),
                fragments: fragments_of(self).to_vec(),
            },
            DrawItem::Image { x, y, w, h, source } => DrawItem::Image {
                x: x + dx,
                y: y + dy,
                w: *w,
                h: *h,
                source: source.clone(),
            },
            DrawItem::Rect { x, y, w, h, fill, border } => DrawItem::Rect {
                x: x + dx,
                y: y + dy,
                w: *w,
                h: *h,
                fill: *fill,
                border: *border,
            },
        }
    }
}

fn width_box_of(i: &DrawItem) -> &f32 {
    match i { DrawItem::TextLine { width_box, .. } => width_box, _ => unreachable!() }
}
fn base_size_of(i: &DrawItem) -> &f32 {
    match i { DrawItem::TextLine { base_size, .. } => base_size, _ => unreachable!() }
}
fn line_height_of(i: &DrawItem) -> &f32 {
    match i { DrawItem::TextLine { line_height, .. } => line_height, _ => unreachable!() }
}
fn align_of(i: &DrawItem) -> &ParaAlign {
    match i { DrawItem::TextLine { align, .. } => align, _ => unreachable!() }
}
fn fragments_of(i: &DrawItem) -> &[(String, RunStyle)] {
    match i { DrawItem::TextLine { fragments, .. } => fragments, _ => unreachable!() }
}

#[derive(Debug, Clone)]
pub enum ImageSource {
    Entry(String),
    Bytes(Arc<Vec<u8>>),
}

#[derive(Debug, Clone)]
pub struct LinkRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Raw href as written in the chapter (app resolves it).
    pub href: String,
}

#[derive(Debug, Clone, Default)]
pub struct PageLayout {
    pub items: Vec<DrawItem>,
    pub links: Vec<LinkRect>,
    /// Logical page size the items were laid out for.
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Default)]
pub struct SliceResult {
    pub pages: Vec<PageLayout>,
    /// fragment id/name -> page index (first placement wins)
    pub anchors: HashMap<String, usize>,
}

// ---------------------------------------------------------------------------
// Block model (DOM -> blocks)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Para {
    runs: Vec<(String, RunStyle)>,
    align: ParaAlign,
    font_scale: f32,
    line_height_px: Option<f32>,
    margin_before: f32,
    margin_after: f32,
    indent: f32,
    list_prefix: Option<String>,
    anchors: Vec<(String, usize)>, // id -> byte offset in plain runs text
}

#[derive(Debug, Clone)]
enum Block {
    Para(Box<Para>),
    Image { source: ImageSource, anchors: Vec<String> },
    Rule { anchors: Vec<String> },
    Table { rows: Vec<TableRow>, anchors: Vec<String> },
}

#[derive(Debug, Clone)]
struct TableRow {
    cells: Vec<TableCell>,
}
#[derive(Debug, Clone)]
struct TableCell {
    blocks: Vec<Block>,
    colspan: usize,
    header: bool,
}

// --- CSS subset -------------------------------------------------------------

#[derive(Debug, Clone)]
struct CssSelector {
    /// Compound selectors left-to-right (descendant-combined).
    parts: Vec<String>,
    specificity: usize,
}

#[derive(Debug, Clone)]
struct CssRule {
    selectors: Vec<CssSelector>,
    decls: Vec<(String, String)>,
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

fn parse_css(text: &str) -> Vec<CssRule> {
    // Strip /* */ comments.
    let mut clean = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
        } else {
            // push one UTF-8 char
            let ch_len = utf8_len(b[i]);
            let end = (i + ch_len).min(b.len());
            clean.push_str(&text[i..end]);
            i = end;
        }
    }
    let mut rules = Vec::new();
    let bytes = clean.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // skip whitespace / stray semicolons
        if bytes[i].is_ascii_whitespace() || bytes[i] == b';' { i += 1; continue; }
        if bytes[i] == b'@' {
            // at-rule: skip to ';' or balanced block
            let mut depth = 0i32;
            while i < bytes.len() {
                match bytes[i] {
                    b'{' => depth += 1,
                    b'}' => { depth -= 1; if depth <= 0 { i += 1; break; } }
                    b';' if depth == 0 => { i += 1; break; }
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        let sel_start = i;
        while i < bytes.len() && bytes[i] != b'{' { i += 1; }
        if i >= bytes.len() { break; }
        let selector_text = clean[sel_start..i].trim().to_string();
        i += 1; // {
        let decl_start = i;
        let mut depth = 1i32;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            if depth > 0 { i += 1; }
        }
        let decl_text = &clean[decl_start..i.min(clean.len())];
        i += 1; // }
        if selector_text.is_empty() { continue; }
        let decls: Vec<(String, String)> = decl_text
            .split(';')
            .filter_map(|d| {
                let (k, v) = d.split_once(':')?;
                Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect();
        let selectors: Vec<CssSelector> = selector_text
            .split(',')
            .map(|sel| {
                let parts: Vec<String> = sel
                    .split(|c| c == ' ' || c == '>')
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_string())
                    .collect();
                let spec = sel.chars().filter(|c| *c == '#').count() * 100
                    + sel.chars().filter(|c| *c == '.').count() * 10
                    + 1;
                CssSelector { parts, specificity: spec }
            })
            .filter(|sel| !sel.parts.is_empty())
            .collect();
        if !selectors.is_empty() && !decls.is_empty() {
            rules.push(CssRule { selectors, decls });
        }
    }
    rules
}

fn parse_inline_style(style: &str) -> Vec<(String, String)> {
    style
        .split(';')
        .filter_map(|d| {
            let (k, v) = d.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect()
}

fn tag_of(el: &scraper::node::Element) -> &str {
    el.name.local.as_ref()
}

fn elem_attr<'a>(el: &'a scraper::node::Element, local: &str) -> Option<&'a str> {
    el.attrs
        .iter()
        .find(|(q, _)| q.local.as_ref() == local)
        .map(|(_, v)| &**v)
}

fn matches_compound(el: &scraper::node::Element, compound: &str) -> bool {
    // compound: optional tag/* followed by .class / #id parts; pseudo stripped.
    let compound = compound.split(':').next().unwrap_or(compound);
    let mut idx = 0;
    let bytes = compound.as_bytes();
    let read_ident = |from: usize| -> (String, usize) {
        let mut j = from;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b'_' || bytes[j] >= 0x80) {
            j += 1;
        }
        (compound[from..j].to_string(), j)
    };
    let mut tag_ok = true;
    if idx < bytes.len() && bytes[idx] != b'.' && bytes[idx] != b'#' {
        let (tag, j) = read_ident(idx);
        idx = j;
        if tag != "*" && !tag.is_empty() {
            tag_ok = tag_of(el).eq_ignore_ascii_case(&tag);
        }
    }
    if !tag_ok { return false; }
    while idx < bytes.len() {
        match bytes[idx] {
            b'.' => {
                let (cls, j) = read_ident(idx + 1);
                idx = j;
                let classes = elem_attr(el, "class").unwrap_or("");
                if !classes.split_whitespace().any(|c| c == cls) { return false; }
            }
            b'#' => {
                let (id, j) = read_ident(idx + 1);
                idx = j;
                if elem_attr(el, "id") != Some(id.as_str()) { return false; }
            }
            _ => { idx += 1; }
        }
    }
    true
}

/// Does a (descendant-combined) selector match `node`?
fn matches_selector(node: NodeRef<'_, Node>, parts: &[String]) -> bool {
    if parts.is_empty() { return false; }
    let Some(el) = node.value().as_element() else { return false };
    if !matches_compound(el, &parts[parts.len() - 1]) { return false; }
    // Remaining compounds must match some ancestor chain (right to left).
    let mut anc = node.parent();
    for part in parts[..parts.len() - 1].iter().rev() {
        let mut found = false;
        while let Some(a) = anc {
            if let Some(ael) = a.value().as_element() {
                if matches_compound(ael, part) { found = true; anc = a.parent(); break; }
            }
            anc = a.parent();
        }
        if !found { return false; }
    }
    true
}

fn computed_style(node: NodeRef<'_, Node>, rules: &[CssRule]) -> HashMap<String, String> {
    let mut matched: Vec<(usize, usize, &CssRule)> = Vec::new();
    for (i, rule) in rules.iter().enumerate() {
        let mut best: Option<usize> = None;
        for sel in &rule.selectors {
            if matches_selector(node, &sel.parts) {
                let sp = sel.specificity;
                best = Some(best.map(|b| b.max(sp)).unwrap_or(sp));
            }
        }
        if let Some(sp) = best {
            matched.push((sp, i, rule));
        }
    }
    matched.sort_by_key(|(sp, i, _)| (*sp, *i));
    let mut out: HashMap<String, String> = HashMap::new();
    for (_, _, rule) in matched {
        for (k2, v) in &rule.decls {
            out.insert(k2.clone(), v.clone());
        }
    }
    if let Some(el) = node.value().as_element() {
        if let Some(style) = elem_attr(el, "style") {
            for (k2, v) in parse_inline_style(style) {
                out.insert(k2, v);
            }
        }
    }
    out
}

fn parse_css_color(v: &str) -> Option<[u8; 3]> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(hex) = v.strip_prefix('#') {
        if hex.len() == 3 {
            let n = |c: u8| -> Option<u8> { u8::from_str_radix(std::str::from_utf8(&[c, c]).ok()?, 16).ok() };
            let b = hex.as_bytes();
            return Some([n(b[0])?, n(b[1])?, n(b[2])?]);
        }
        if hex.len() >= 6 {
            let p = |s: &str| u8::from_str_radix(s, 16).ok();
            return Some([p(&hex[0..2])?, p(&hex[2..4])?, p(&hex[4..6])?]);
        }
        return None;
    }
    if let Some(inner) = v.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() >= 3 {
            let p = |s: &str| s.trim().parse::<u8>().ok();
            return Some([p(parts[0])?, p(parts[1])?, p(parts[2])?]);
        }
        return None;
    }
    let named = match v.as_str() {
        "black" => [0, 0, 0], "white" => [255, 255, 255], "red" => [255, 0, 0],
        "green" => [0, 128, 0], "blue" => [0, 0, 255], "gray" | "grey" => [128, 128, 128],
        "yellow" => [255, 255, 0], "silver" => [192, 192, 192], "maroon" => [128, 0, 0],
        "purple" => [128, 0, 128], "fuchsia" => [255, 0, 255], "lime" => [0, 255, 0],
        "olive" => [128, 128, 0], "navy" => [0, 0, 128], "teal" => [0, 128, 128],
        "aqua" => [0, 255, 255], "orange" => [255, 165, 0],
        _ => return None,
    };
    Some(named)
}

/// Parse a CSS length to em-relative units of `font_px` (absolute px result).
/// Handles px, pt, em, %.
fn css_len_px(v: &str, font_px: f32, current_scale: f32) -> Option<f32> {
    let v = v.trim().to_ascii_lowercase();
    let num_end = v.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(v.len());
    let num: f32 = v[..num_end].parse().ok()?;
    let unit = v[num_end..].trim();
    Some(match unit {
        "" | "px" => num,
        "pt" => num * 96.0 / 72.0,
        "em" => num * font_px * current_scale,
        "%" => num / 100.0 * font_px * current_scale,
        _ => return None,
    })
}

fn font_size_scale(v: &str, font_px: f32, current_scale: f32) -> Option<f32> {
    let v = v.trim().to_ascii_lowercase();
    let kw = match v.as_str() {
        "xx-small" => Some(0.6), "x-small" => Some(0.75), "small" => Some(0.85),
        "medium" => Some(1.0), "large" => Some(1.15), "x-large" => Some(1.3),
        "xx-large" => Some(1.5), "smaller" => Some(current_scale * 0.85),
        "larger" => Some(current_scale * 1.18),
        _ => None,
    };
    if let Some(s) = kw { return Some(s); }
    css_len_px(&v, font_px, current_scale).map(|px| px / font_px)
}

// --- DOM -> blocks ----------------------------------------------------------

#[derive(Clone)]
struct Ctx {
    bold: bool,
    italic: bool,
    mono: bool,
    color: Option<[u8; 3]>,
    size_scale: f32,
    underline: bool,
    link: Option<String>,
    align: ParaAlign,
    preserve: bool,
    list_depth: usize,
}

impl Ctx {
    fn style(&self) -> RunStyle {
        RunStyle {
            color: self.color,
            bold: self.bold,
            italic: self.italic,
            mono: self.mono,
            size_scale: self.size_scale,
            underline: self.underline,
            link: self.link.clone(),
        }
    }
}

struct ParaBuilder {
    para: Para,
    plain_len: usize,
}

struct Builder<'a> {
    rules: &'a [CssRule],
    chapter_dir: String,
    font_px: f32,
    out: Vec<Block>,
    cur: Option<ParaBuilder>,
    pending_anchors: Vec<String>,
    depth: usize,
    style_cache: HashMap<ego_tree::NodeId, std::rc::Rc<HashMap<String, String>>>,
}

const SKIP_TAGS: &[&str] = &["script", "style", "title", "head", "meta", "link", "noscript", "template", "svg", "math", "iframe", "object"];
const CONTAINER_TAGS: &[&str] = &[
    "html", "body", "div", "section", "article", "aside", "header", "footer", "main", "nav",
    "figure", "fieldset", "form", "details", "summary", "address", "center", "hgroup",
];

impl<'a> Builder<'a> {
    fn new(rules: &'a [CssRule], chapter_dir: String, font_px: f32) -> Builder<'a> {
        Builder {
            rules,
            chapter_dir,
            font_px,
            out: Vec::new(),
            cur: None,
            pending_anchors: Vec::new(),
            depth: 0,
            style_cache: HashMap::new(),
        }
    }

    fn note_anchor(&mut self, id: &str) {
        if id.is_empty() { return; }
        match &mut self.cur {
            Some(p) => p.para.anchors.push((id.to_string(), p.plain_len)),
            None => self.pending_anchors.push(id.to_string()),
        }
    }

    fn ensure_para(&mut self, ctx: &Ctx, font_scale: f32, margin_before: f32, margin_after: f32, indent: f32, line_height_px: Option<f32>, list_prefix: Option<String>) {
        if self.cur.is_none() {
            let mut anchors: Vec<(String, usize)> = self.pending_anchors.drain(..).map(|id| (id, 0)).collect();
            if anchors.is_empty() { anchors = Vec::new(); }
            self.cur = Some(ParaBuilder {
                para: Para {
                    runs: Vec::new(),
                    align: ctx.align,
                    font_scale,
                    line_height_px,
                    margin_before,
                    margin_after,
                    indent,
                    list_prefix,
                    anchors,
                },
                plain_len: 0,
            });
        }
    }

    fn flush_para(&mut self) {
        if let Some(mut pb) = self.cur.take() {
            // Trim boundary whitespace in runs.
            trim_runs(&mut pb.para.runs);
            let has_text = pb.para.runs.iter().any(|(t, _)| !t.trim().is_empty());
            if has_text || !pb.para.anchors.is_empty() || pb.para.list_prefix.is_some() {
                self.out.push(Block::Para(Box::new(pb.para)));
            } else if !pb.para.runs.is_empty() {
                // runs exist but all whitespace/breaks: keep a blank para only
                // if it contains a forced break.
                if pb.para.runs.iter().any(|(t, _)| t.contains('\n')) {
                    self.out.push(Block::Para(Box::new(pb.para)));
                }
            }
        }
    }

    fn add_text(&mut self, raw: &str, ctx: &Ctx) {
        if raw.is_empty() { return; }
        let text = if ctx.preserve {
            raw.to_string()
        } else {
            collapse_ws(raw)
        };
        if text.is_empty() { return; }
        self.ensure_para_ctx(ctx);
        let style = ctx.style();
        let pb = self.cur.as_mut().unwrap();
        // Merge into last run if same style.
        match pb.para.runs.last_mut() {
            Some((t, s)) if *s == style => t.push_str(&text),
            _ => pb.para.runs.push((text.clone(), style)),
        }
        pb.plain_len += text.len();
        // plain_len for anchor offsets counts merged text including prefix?
        // Paragraph plain text for shaping excludes list prefix, so anchors
        // recorded here (post-prefix run appends) are offset by prefix len
        // difference only when prefix present; anchors are near para start
        // in practice, and line lookup clamps. Acceptable.
    }

    fn ensure_para_ctx(&mut self, ctx: &Ctx) {
        if self.cur.is_none() {
            self.ensure_para(ctx, 1.0, 0.0, 0.55 * self.font_px, 0.0, None, None);
        }
    }

    fn drain_pending(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_anchors)
    }

    fn style_for(&mut self, node: NodeRef<'_, Node>) -> std::rc::Rc<HashMap<String, String>> {
        let id = node.id();
        if let Some(cached) = self.style_cache.get(&id) {
            return cached.clone();
        }
        let computed = std::rc::Rc::new(computed_style(node, self.rules));
        self.style_cache.insert(id, computed.clone());
        computed
    }

    fn walk_children(&mut self, node: NodeRef<'_, Node>, ctx: &Ctx) {
        for child in node.children() {
            self.walk(child, ctx);
        }
    }

    fn walk(&mut self, node: NodeRef<'_, Node>, ctx_in: &Ctx) {
        if self.depth > 200 { return; }
        match node.value() {
            scraper::Node::Text(t) => {
                self.add_text(&t.text, ctx_in);
            }
            scraper::Node::Element(el) => {
                let tag = tag_of(el).to_string();
                if SKIP_TAGS.contains(&tag.as_str()) { return; }
                self.depth += 1;
                self.walk_element(node, el, &tag, ctx_in);
                self.depth -= 1;
            }
            _ => {}
        }
    }

    fn walk_element(&mut self, node: NodeRef<'_, Node>, el: &scraper::node::Element, tag: &str, ctx_in: &Ctx) {
        // Anchors from id/name attributes.
        for attr_name in ["id", "name"] {
            if let Some(v) = elem_attr(el, attr_name) {
                if !v.is_empty() {
                    // For block containers the anchor belongs to the first
                    // inner block (pending), matching old slice behaviour.
                    let is_block = is_blockish(tag);
                    if is_block && self.cur.is_none() {
                        self.pending_anchors.push(v.to_string());
                    } else {
                        self.note_anchor(v);
                    }
                }
            }
        }

        let decls = self.style_for(node);
        if decls.get("display").map(|v| v.trim().eq_ignore_ascii_case("none")).unwrap_or(false) {
            return;
        }
        let mut ctx = ctx_in.clone();
        apply_decls(&mut ctx, &decls, self.font_px);

        match tag {
            "br" => {
                self.ensure_para_ctx(&ctx);
                let style = ctx.style();
                let pb = self.cur.as_mut().unwrap();
                match pb.para.runs.last_mut() {
                    Some((t, s)) if *s == style => t.push('\n'),
                    _ => pb.para.runs.push(("\n".to_string(), style)),
                }
                pb.plain_len += 1;
            }
            "img" => {
                self.flush_para();
                if let Some(src) = elem_attr(el, "src").or_else(|| elem_attr(el, "data-src")) {
                    if let Some(source) = self.image_source(src) {
                        let anchors = self.drain_pending();
                        self.out.push(Block::Image { source, anchors });
                    }
                }
            }
            "hr" => {
                self.flush_para();
                let anchors = self.drain_pending();
                self.out.push(Block::Rule { anchors });
            }
            "table" => {
                self.flush_para();
                let anchors = self.drain_pending();
                let table = self.build_table(node, &ctx);
                self.out.push(Block::Table { rows: table, anchors });
            }
            "ul" | "ol" => {
                self.flush_para();
                let ordered = tag == "ol";
                let start: i64 = elem_attr(el, "start").and_then(|v| v.parse().ok()).unwrap_or(1);
                let mut counter = start;
                let sub = Ctx { list_depth: ctx_in.list_depth + 1, ..ctx.clone() };
                for child in node.children() {
                    if let Some(cel) = child.value().as_element() {
                        if tag_of(cel) == "li" {
                            let prefix = if ordered { format!("{counter}. ") } else { "• ".to_string() };
                            if ordered { counter += 1; }
                            self.walk_list_item(child, &sub, prefix);
                            continue;
                        }
                    }
                    self.walk(child, &sub);
                }
            }
            "li" => {
                // li outside ul/ol (invalid) — treat as bulleted item.
                self.walk_list_item(node, &ctx, "• ".to_string());
            }
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre" | "figcaption" | "dt" | "dd" | "address" => {
                self.flush_para();
                let (font_scale, mb, ma, indent_extra) = block_defaults(tag, self.font_px);
                let mut ictx = ctx.clone();
                if tag == "pre" { ictx.mono = true; ictx.preserve = true; }
                if tag == "blockquote" { ictx.align = ctx_in.align; }
                let mut mb = mb;
                let mut ma = ma;
                let mut indent = indent_extra + ctx_in.list_depth as f32 * 1.2 * self.font_px;
                let mut line_height_px: Option<f32> = None;
                if let Some(v) = decls.get("margin-top") { if let Some(px) = css_len_px(v, self.font_px, font_scale) { mb = px; } }
                if let Some(v) = decls.get("margin-bottom") { if let Some(px) = css_len_px(v, self.font_px, font_scale) { ma = px; } }
                if let Some(v) = decls.get("margin-left") { if let Some(px) = css_len_px(v, self.font_px, font_scale) { indent += px; } }
                if let Some(v) = decls.get("line-height") { line_height_px = parse_line_height(v, self.font_px * font_scale); }
                if let Some(v) = decls.get("text-align") { ictx.align = parse_align(v).unwrap_or(ictx.align); }
                self.ensure_para(&ictx, font_scale, mb, ma, indent, line_height_px, None);
                self.walk_children(node, &ictx);
                self.flush_para();
            }
            _ if CONTAINER_TAGS.contains(&tag) => {
                // Containers are still block-level boxes in CSS: inline content
                // directly inside one must not merge with a sibling container's
                // text (e.g. a TOC page made of one <div> per entry would
                // otherwise collapse into a single space-separated paragraph).
                self.flush_para();
                let mut ictx = ctx.clone();
                if let Some(v) = decls.get("text-align") { ictx.align = parse_align(v).unwrap_or(ictx.align); }
                self.walk_children(node, &ictx);
                self.flush_para();
            }
            _ => {
                // Inline element: adjust ctx, walk children.
                let mut ictx = ctx.clone();
                apply_inline_tag(&mut ictx, tag, el);
                if tag == "a" {
                    if let Some(href) = elem_attr(el, "href") {
                        ictx.link = Some(href.to_string());
                        ictx.underline = true;
                    }
                }
                self.walk_children(node, &ictx);
            }
        }
    }

    fn walk_list_item(&mut self, node: NodeRef<'_, Node>, ctx: &Ctx, prefix: String) {
        self.flush_para();
        let depth_indent = (ctx.list_depth.saturating_sub(1)) as f32 * 1.2 * self.font_px;
        self.ensure_para(ctx, 1.0, 0.0, 0.25 * self.font_px, depth_indent, None, Some(prefix));
        self.walk_children(node, ctx);
        self.flush_para();
    }

    fn image_source(&self, src: &str) -> Option<ImageSource> {
        let src = src.trim();
        if let Some(data_url) = src.strip_prefix("data:") {
            let (_meta, b64) = data_url.split_once(',')?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
            return Some(ImageSource::Bytes(Arc::new(bytes)));
        }
        if src.starts_with("http://") || src.starts_with("https://") {
            return None; // reader never fetches remote images
        }
        let (path, _) = crate::paths::split_fragment(src);
        let path = if let Some(idx) = path.find("://") {
            // epub:///abs/path style
            let after = &path[idx + 3..];
            match after.find('/') { Some(i) => &after[i..], None => return None }
        } else { path };
        if path.is_empty() { return None; }
        Some(ImageSource::Entry(resolve_rel(&self.chapter_dir, path)))
    }

    fn build_table(&self, node: NodeRef<'_, Node>, ctx: &Ctx) -> Vec<TableRow> {
        let mut rows = Vec::new();
        let collect = |section: NodeRef<'_, Node>, rows: &mut Vec<TableRow>| {
            for child in section.children() {
                let Some(cel) = child.value().as_element() else { continue };
                if tag_of(cel) == "tr" {
                    rows.push(self.build_row(child, ctx));
                }
            }
        };
        for child in node.children() {
            let Some(cel) = child.value().as_element() else { continue };
            match tag_of(cel) {
                "tr" => rows.push(self.build_row(child, ctx)),
                "thead" | "tbody" | "tfoot" => collect(child, &mut rows),
                _ => {}
            }
        }
        rows
    }

    fn build_row(&self, node: NodeRef<'_, Node>, ctx: &Ctx) -> TableRow {
        let mut cells = Vec::new();
        for child in node.children() {
            let Some(cel) = child.value().as_element() else { continue };
            if tag_of(cel) == "td" || tag_of(cel) == "th" {
                let colspan: usize = elem_attr(cel, "colspan").and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(1);
                let mut sub = Builder::new(self.rules, self.chapter_dir.clone(), self.font_px);
                sub.depth = self.depth + 1;
                // inherit pending? cell anchors: ids on the cell itself go to first inner block
                if let Some(id) = elem_attr(cel, "id") {
                    if !id.is_empty() { sub.pending_anchors.push(id.to_string()); }
                }
                sub.walk_children(child, ctx);
                sub.flush_para();
                cells.push(TableCell { blocks: sub.out, colspan, header: tag_of(cel) == "th" });
            }
        }
        TableRow { cells }
    }
}

fn is_blockish(tag: &str) -> bool {
    matches!(tag, "p"|"h1"|"h2"|"h3"|"h4"|"h5"|"h6"|"div"|"section"|"article"|"aside"|"blockquote"|"li"|"pre"|"table"|"figure"|"figcaption"|"dt"|"dd"|"ul"|"ol"|"hr"|"img")
}

fn block_defaults(tag: &str, font_px: f32) -> (f32, f32, f32, f32) {
    // (font_scale, margin_before, margin_after, indent)
    match tag {
        "h1" => (1.9, 0.9 * font_px, 0.45 * font_px, 0.0),
        "h2" => (1.6, 0.8 * font_px, 0.4 * font_px, 0.0),
        "h3" => (1.35, 0.7 * font_px, 0.35 * font_px, 0.0),
        "h4" => (1.2, 0.6 * font_px, 0.3 * font_px, 0.0),
        "h5" | "h6" => (1.1, 0.55 * font_px, 0.3 * font_px, 0.0),
        "blockquote" | "dd" => (1.0, 0.3 * font_px, 0.55 * font_px, 1.2 * font_px),
        "dt" => (1.0, 0.45 * font_px, 0.15 * font_px, 0.0),
        "pre" => (0.92, 0.4 * font_px, 0.55 * font_px, 0.0),
        "figcaption" => (0.9, 0.2 * font_px, 0.45 * font_px, 0.0),
        _ => (1.0, 0.0, 0.55 * font_px, 0.0),
    }
}

fn parse_align(v: &str) -> Option<ParaAlign> {
    match v.trim().to_ascii_lowercase().as_str() {
        "left" | "start" => Some(ParaAlign::Left),
        "center" => Some(ParaAlign::Center),
        "right" | "end" => Some(ParaAlign::Right),
        "justify" => Some(ParaAlign::Justify),
        _ => None,
    }
}

fn parse_line_height(v: &str, font_px: f32) -> Option<f32> {
    let v = v.trim().to_ascii_lowercase();
    if v == "normal" { return None; }
    if v.ends_with('%') {
        return v.trim_end_matches('%').parse::<f32>().ok().map(|n| n / 100.0 * font_px * LINE_HEIGHT_RATIO);
    }
    if v.ends_with("px") || v.ends_with("pt") || v.ends_with("em") {
        return css_len_px(&v, font_px, 1.0);
    }
    v.parse::<f32>().ok().map(|n| n * font_px)
}

fn apply_inline_tag(ctx: &mut Ctx, tag: &str, el: &scraper::node::Element) {
    match tag {
        "strong" | "b" => ctx.bold = true,
        "em" | "i" | "cite" | "var" | "dfn" => ctx.italic = true,
        "code" | "kbd" | "samp" | "tt" => ctx.mono = true,
        "sub" | "sup" => ctx.size_scale *= 0.72,
        "small" => ctx.size_scale *= 0.85,
        "big" => ctx.size_scale *= 1.2,
        "u" | "ins" => ctx.underline = true,
        "rt" => ctx.size_scale *= 0.62,
        "font" => {
            if let Some(c) = elem_attr(el, "color") {
                if let Some(col) = parse_css_color(c) { ctx.color = Some(col); }
            }
            if let Some(sz) = elem_attr(el, "size") {
                let scale = match sz.trim() {
                    "1" => 0.65, "2" => 0.8, "3" => 1.0, "4" => 1.15,
                    "5" => 1.3, "6" => 1.5, "7" => 1.8,
                    _ => 1.0,
                };
                ctx.size_scale = scale;
            }
            if let Some(face) = elem_attr(el, "face") {
                let f = face.to_ascii_lowercase();
                if f.contains("mono") || f.contains("courier") || f.contains("console") {
                    ctx.mono = true;
                }
            }
        }
        _ => {}
    }
}

fn apply_decls(ctx: &mut Ctx, decls: &HashMap<String, String>, font_px: f32) {
    if let Some(v) = decls.get("font-weight") {
        let v = v.trim().to_ascii_lowercase();
        ctx.bold = v == "bold" || v == "bolder" || v.parse::<i32>().map(|n| n >= 600).unwrap_or(false);
    }
    if let Some(v) = decls.get("font-style") {
        let v = v.trim().to_ascii_lowercase();
        ctx.italic = v.contains("italic") || v.contains("oblique");
    }
    if let Some(v) = decls.get("color") {
        if let Some(c) = parse_css_color(v) { ctx.color = Some(c); }
    }
    if let Some(v) = decls.get("font-size") {
        if let Some(s) = font_size_scale(v, font_px, ctx.size_scale) {
            ctx.size_scale = s;
        }
    }
    if let Some(v) = decls.get("text-decoration") {
        ctx.underline = v.to_ascii_lowercase().contains("underline");
    }
    if let Some(v) = decls.get("vertical-align") {
        let v = v.trim().to_ascii_lowercase();
        if v == "super" || v == "sub" { ctx.size_scale *= 0.72; }
    }
    if let Some(v) = decls.get("font-family") {
        let f = v.to_ascii_lowercase();
        ctx.mono = f.contains("mono") || f.contains("courier") || f.contains("consolas");
    }
    if let Some(v) = decls.get("text-align") {
        if let Some(a) = parse_align(v) { ctx.align = a; }
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_ws = false;
    for c in s.chars() {
        let is_ws = c.is_whitespace() && c != '\u{a0}';
        if is_ws {
            if !last_ws { out.push(' '); }
            last_ws = true;
        } else {
            out.push(c);
            last_ws = false;
        }
    }
    out
}

fn trim_runs(runs: &mut Vec<(String, RunStyle)>) {
    // Leading spaces of first run (but keep newlines), trailing of last.
    if let Some((first, _)) = runs.first_mut() {
        let trimmed = first.trim_start_matches(' ').to_string();
        *first = trimmed;
    }
    if let Some((last, _)) = runs.last_mut() {
        let trimmed = last.trim_end_matches(' ').to_string();
        *last = trimmed;
    }
    runs.retain(|(t, _)| !t.is_empty());
}

// ---------------------------------------------------------------------------
// Blocks -> pages
// ---------------------------------------------------------------------------

struct ParaLineOut {
    top: f32,
    height: f32,
    items: Vec<DrawItem>,
    links: Vec<LinkRect>,
    anchor_ids: Vec<String>,
}

struct ParaLayoutOut {
    lines: Vec<ParaLineOut>,
    height: f32,
}

fn layout_para(para: &Para, content_width: f32, font_px: f32, engine: &mut TextEngine) -> ParaLayoutOut {
    let eff_size = font_px * para.font_scale;
    let line_height = para.line_height_px.unwrap_or(eff_size * LINE_HEIGHT_RATIO);
    let width = (content_width - para.indent).max(10.0);
    let mut runs: Vec<(String, RunStyle)> = Vec::new();
    if let Some(prefix) = &para.list_prefix {
        runs.push((prefix.clone(), RunStyle::default()));
    }
    runs.extend(para.runs.iter().cloned());
    // Anchor byte offsets in the shaping text (prefix excluded from Para
    // anchors; add prefix length so lookups line up with shaped text).
    let prefix_len = para.list_prefix.as_ref().map(|p| p.len()).unwrap_or(0);
    let shaped = engine.shape_paragraph(&runs, width, eff_size, line_height, para.align);
    let mut lines = Vec::with_capacity(shaped.lines.len());
    for line in &shaped.lines {
        let mut items = Vec::new();
        let mut links = Vec::new();
        // TextLine fragments: shaped fragment text/styles (x dropped —
        // draw re-shapes with alignment at render time).
        let fragments: Vec<(String, RunStyle)> = line
            .fragments
            .iter()
            .map(|f| (f.text.clone(), f.style.clone()))
            .collect();
        if !fragments.is_empty() || line.height > 0.0 {
            items.push(DrawItem::TextLine {
                x: para.indent,
                y: line.top,
                width_box: width,
                base_size: eff_size,
                line_height,
                align: para.align,
                fragments,
            });
        }
        for frag in &line.fragments {
            if let Some(href) = &frag.style.link {
                links.push(LinkRect {
                    x: para.indent + frag.x,
                    y: line.top,
                    w: frag.width,
                    h: line.height,
                    href: href.clone(),
                });
            }
        }
        // Anchors whose offset falls in this line.
        let mut anchor_ids = Vec::new();
        for (id, off) in &para.anchors {
            let o = off + prefix_len;
            if (o >= line.start_byte && o < line.end_byte)
                || (line.start_byte == line.end_byte && o == line.start_byte)
            {
                anchor_ids.push(id.clone());
            }
        }
        lines.push(ParaLineOut { top: line.top, height: line.height, items, links, anchor_ids });
    }
    // Anchors at/after the final line end map to the last line.
    if let Some(last_end) = shaped.lines.last().map(|l| l.end_byte) {
        let last_idx = lines.len().saturating_sub(1);
        for (id, off) in &para.anchors {
            let o = off + prefix_len;
            if o >= last_end {
                if !lines[last_idx].anchor_ids.iter().any(|a| a == id) {
                    lines[last_idx].anchor_ids.push(id.clone());
                }
            }
        }
    }
    ParaLayoutOut { lines, height: shaped.height.max(line_height) }
}

fn image_natural_size(source: &ImageSource, store: &BookStore) -> Option<(f32, f32)> {
    match source {
        ImageSource::Entry(rel) => store
            .image_entry(rel)
            .map(|img| (img.width() as f32, img.height() as f32)),
        ImageSource::Bytes(bytes) => image::load_from_memory(bytes)
            .ok()
            .map(|img| (img.width() as f32, img.height() as f32)),
    }
}

/// Flow-layout blocks at fixed width with no page breaks (table cells,
/// nested content). Returns items in cell-local coords, link rects, total
/// height and anchors as (id, y-offset).
struct FlowOut {
    items: Vec<DrawItem>,
    links: Vec<LinkRect>,
    height: f32,
    anchors: Vec<(String, f32)>,
}

fn flow_blocks(
    blocks: &[Block],
    width: f32,
    font_px: f32,
    engine: &mut TextEngine,
    store: &BookStore,
) -> FlowOut {
    let mut out = FlowOut { items: Vec::new(), links: Vec::new(), height: 0.0, anchors: Vec::new() };
    let mut y = 0f32;
    for block in blocks {
        match block {
            Block::Para(para) => {
                if y > 0.0 { y += para.margin_before; }
                let layout = layout_para(para, width, font_px, engine);
                let top = y;
                for line in &layout.lines {
                    for item in &line.items {
                        out.items.push(item.translated(0.0, top));
                    }
                    for link in &line.links {
                        out.links.push(LinkRect { y: link.y + top, ..link.clone() });
                    }
                    for id in &line.anchor_ids {
                        out.anchors.push((id.clone(), top + line.top));
                    }
                }
                y = top + layout.height + para.margin_after;
            }
            Block::Image { source, anchors } => {
                for id in anchors { out.anchors.push((id.clone(), y)); }
                if let Some((nw, nh)) = image_natural_size(source, store) {
                    let scale = (width / nw).min(1.0);
                    let w = nw * scale;
                    let h = nh * scale;
                    let x = ((width - w) / 2.0).max(0.0);
                    out.items.push(DrawItem::Image { x, y, w, h, source: source.clone() });
                    y += h;
                }
            }
            Block::Rule { anchors } => {
                for id in anchors { out.anchors.push((id.clone(), y)); }
                y += 0.5 * font_px;
                out.items.push(DrawItem::Rect { x: 0.0, y, w: width, h: 1.0, fill: Some([128, 128, 128]), border: None });
                y += 1.0 + 0.5 * font_px;
            }
            Block::Table { rows, anchors } => {
                for id in anchors { out.anchors.push((id.clone(), y)); }
                let (items, links, h, anchors2) = flow_table(rows, width, font_px, engine, store);
                for item in items { out.items.push(item.translated(0.0, y)); }
                for link in links { out.links.push(LinkRect { y: link.y + y, ..link }); }
                for (id, ay) in anchors2 { out.anchors.push((id, y + ay)); }
                y += h;
            }
        }
    }
    out.height = y;
    out
}

fn flow_table(
    rows: &[TableRow],
    width: f32,
    font_px: f32,
    engine: &mut TextEngine,
    store: &BookStore,
) -> (Vec<DrawItem>, Vec<LinkRect>, f32, Vec<(String, f32)>) {
    let ncols = rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.colspan).sum::<usize>())
        .max()
        .unwrap_or(1)
        .max(1);
    let col_w = width / ncols as f32;
    let mut items = Vec::new();
    let mut links = Vec::new();
    let mut anchors: Vec<(String, f32)> = Vec::new();
    let mut y = 0f32;
    let pad = 4.0f32;
    for row in rows {
        // Layout each cell.
        let mut cell_layouts: Vec<(FlowOut, f32, usize, bool)> = Vec::new();
        let mut row_h = 0f32;
        for cell in &row.cells {
            let cw = (col_w * cell.colspan as f32 - 2.0 * pad).max(10.0);
            let laid = flow_blocks(&cell.blocks, cw, font_px, engine, store);
            row_h = row_h.max(laid.height + 2.0 * pad);
            cell_layouts.push((laid, cw, cell.colspan, cell.header));
        }
        let mut x = 0f32;
        for (laid, _cw, colspan, header) in &cell_layouts {
            let cell_w = col_w * *colspan as f32;
            items.push(DrawItem::Rect {
                x,
                y,
                w: cell_w,
                h: row_h,
                fill: if *header { Some([230, 230, 230]) } else { None },
                border: Some([170, 170, 170]),
            });
            for item in &laid.items {
                items.push(item.translated(x + pad, y + pad));
            }
            for link in &laid.links {
                links.push(LinkRect { x: link.x + x + pad, y: link.y + y + pad, ..link.clone() });
            }
            for (id, ay) in &laid.anchors {
                anchors.push((id.clone(), y + pad + ay));
            }
            x += cell_w;
        }
        y += row_h;
    }
    (items, links, y, anchors)
}

// --- Pager ------------------------------------------------------------------

struct Pager<'a> {
    engine: &'a mut TextEngine,
    store: &'a BookStore,
    page_w: f32,
    page_h: f32,
    font_px: f32,
    pages: Vec<PageLayout>,
    cur: PageLayout,
    y: f32,
    anchors: HashMap<String, usize>,
}

impl<'a> Pager<'a> {
    fn page_idx(&self) -> usize {
        self.pages.len()
    }
    fn page_empty(&self) -> bool {
        self.cur.items.is_empty()
    }
    fn new_page(&mut self) {
        let finished = std::mem::take(&mut self.cur);
        self.pages.push(finished);
        self.cur = PageLayout { width: self.page_w, height: self.page_h, ..Default::default() };
        self.y = 0.0;
    }
    fn reset_cur(w: f32, h: f32) -> PageLayout {
        PageLayout { width: w, height: h, ..Default::default() }
    }
    fn add_anchor(&mut self, id: &str) {
        let idx = self.page_idx();
        self.anchors.entry(id.to_string()).or_insert(idx);
    }
    fn ensure(&mut self, h: f32) {
        if self.y + h > self.page_h && !self.page_empty() {
            self.new_page();
        }
    }

    fn place_para(&mut self, para: &Para) {
        let layout = layout_para(para, self.page_w, self.font_px, self.engine);
        // Margin before (dropped at page top).
        if !self.page_empty() {
            let first_h = layout.lines.first().map(|l| l.height).unwrap_or(0.0);
            if self.y + para.margin_before + first_h > self.page_h {
                self.new_page();
            } else {
                self.y += para.margin_before;
            }
        }
        if layout.lines.is_empty() {
            for (id, _) in &para.anchors { self.add_anchor(id); }
            self.y += para.margin_after;
            return;
        }
        let mut seg_top = layout.lines[0].top;
        let mut seg_y = self.y;
        let mut last_bottom = self.y;
        for line in &layout.lines {
            let rel_top = line.top - seg_top;
            if seg_y + rel_top + line.height > self.page_h && !self.page_empty() {
                self.new_page();
                seg_top = line.top;
                seg_y = 0.0;
            }
            let abs_top = seg_y + (line.top - seg_top);
            let dy = abs_top - line.top;
            for id in &line.anchor_ids {
                self.add_anchor(id);
            }
            for item in &line.items {
                self.cur.items.push(item.translated(0.0, dy));
            }
            for link in &line.links {
                self.cur.links.push(LinkRect { y: link.y + dy, ..link.clone() });
            }
            last_bottom = abs_top + line.height;
        }
        self.y = last_bottom + para.margin_after;
    }

    fn place_image(&mut self, source: &ImageSource, anchors: &[String]) {
        let Some((nw, nh)) = image_natural_size(source, self.store) else {
            for id in anchors { self.add_anchor(id); }
            return;
        };
        let scale = (self.page_w / nw).min(self.page_h / nh).min(1.0);
        let w = nw * scale;
        let h = nh * scale;
        self.ensure(h);
        for id in anchors { self.add_anchor(id); }
        let x = ((self.page_w - w) / 2.0).max(0.0);
        self.cur.items.push(DrawItem::Image { x, y: self.y, w, h, source: source.clone() });
        self.y += h;
    }

    fn place_rule(&mut self, anchors: &[String]) {
        self.ensure(2.0 * self.font_px);
        for id in anchors { self.add_anchor(id); }
        let my = self.y + 0.5 * self.font_px;
        self.cur.items.push(DrawItem::Rect {
            x: 0.0, y: my, w: self.page_w, h: 1.0,
            fill: Some([128, 128, 128]), border: None,
        });
        self.y += self.font_px + 1.0;
    }

    fn place_table(&mut self, rows: &[TableRow], anchors: &[String]) {
        for id in anchors { self.add_anchor(id); }
        let ncols = rows
            .iter()
            .map(|r| r.cells.iter().map(|c| c.colspan).sum::<usize>())
            .max()
            .unwrap_or(1)
            .max(1);
        let col_w = self.page_w / ncols as f32;
        let pad = 4.0f32;
        if !self.page_empty() {
            self.y += 0.5 * self.font_px;
        }
        for row in rows {
            let mut cell_layouts: Vec<(FlowOut, usize, bool)> = Vec::new();
            let mut row_h = 0f32;
            for cell in &row.cells {
                let cw = (col_w * cell.colspan as f32 - 2.0 * pad).max(10.0);
                let laid = flow_blocks(&cell.blocks, cw, self.font_px, self.engine, self.store);
                row_h = row_h.max(laid.height + 2.0 * pad);
                cell_layouts.push((laid, cell.colspan, cell.header));
            }
            self.ensure(row_h);
            for (laid, _, _) in &cell_layouts {
                for (id, _) in &laid.anchors {
                    self.add_anchor(id);
                }
            }
            let row_y = self.y;
            let mut x = 0f32;
            for (laid, colspan, header) in &cell_layouts {
                let cell_w = col_w * *colspan as f32;
                self.cur.items.push(DrawItem::Rect {
                    x, y: row_y, w: cell_w, h: row_h,
                    fill: if *header { Some([230, 230, 230]) } else { None },
                    border: Some([170, 170, 170]),
                });
                for item in &laid.items {
                    self.cur.items.push(item.translated(x + pad, row_y + pad));
                }
                for link in &laid.links {
                    self.cur.links.push(LinkRect { x: link.x + x + pad, y: link.y + row_y + pad, ..link.clone() });
                }
                x += cell_w;
            }
            self.y = row_y + row_h;
        }
        self.y += 0.5 * self.font_px;
    }

    fn place_block(&mut self, block: &Block) {
        match block {
            Block::Para(p) => self.place_para(p),
            Block::Image { source, anchors } => self.place_image(source, anchors),
            Block::Rule { anchors } => self.place_rule(anchors),
            Block::Table { rows, anchors } => self.place_table(rows, anchors),
        }
    }
}

/// Paginate one chapter. `chapter_rel` is the virtual path (for relative
/// resolution); `html_bytes` are the raw entry bytes.
pub fn paginate_chapter(
    engine: &mut TextEngine,
    store: &BookStore,
    chapter_rel: &str,
    html_bytes: &[u8],
    metrics: &PageMetrics,
) -> SliceResult {
    let chapter_dir = rel_dir(chapter_rel);
    let text = decode_chapter_text(html_bytes);
    let doc = Html::parse_document(&text);

    // Stylesheets: embedded <style> plus linked sheets (document order).
    let mut rules: Vec<CssRule> = Vec::new();
    let style_sel = scraper::Selector::parse("style").unwrap();
    for el in doc.select(&style_sel) {
        rules.extend(parse_css(&el.text().collect::<String>()));
    }
    let link_sel = scraper::Selector::parse("link").unwrap();
    for el in doc.select(&link_sel) {
        let elem = el.value();
        let rel = elem_attr(elem, "rel").unwrap_or("");
        if !rel.split_whitespace().any(|t| t.eq_ignore_ascii_case("stylesheet")) {
            continue;
        }
        let Some(href) = elem_attr(elem, "href") else { continue };
        let (path, _) = crate::paths::split_fragment(href);
        let css_rel = resolve_rel(&chapter_dir, path);
        if let Some(bytes) = store.read_entry(&css_rel) {
            rules.extend(parse_css(&decode_chapter_text(&bytes)));
        }
    }

    fn find_tag<'a>(node: NodeRef<'a, Node>, tag: &str) -> Option<NodeRef<'a, Node>> {
        if let Some(el) = node.value().as_element() {
            if tag_of(el) == tag {
                return Some(node);
            }
        }
        for child in node.children() {
            if let Some(found) = find_tag(child, tag) {
                return Some(found);
            }
        }
        None
    }
    let body = find_tag(doc.tree.root(), "body").unwrap_or_else(|| doc.tree.root());
    let ctx = Ctx {
        bold: false,
        italic: false,
        mono: false,
        color: None,
        size_scale: 1.0,
        underline: false,
        link: None,
        align: ParaAlign::Left,
        preserve: false,
        list_depth: 0,
    };
    let mut builder = Builder::new(&rules, chapter_dir.clone(), metrics.font_px);
    builder.walk_children(body, &ctx);
    builder.flush_para();
    let blocks = builder.out;

    let mut pager = Pager {
        engine,
        store,
        page_w: metrics.width.max(10.0),
        page_h: metrics.height.max(10.0),
        font_px: metrics.font_px,
        pages: Vec::new(),
        cur: Pager::reset_cur(metrics.width, metrics.height),
        y: 0.0,
        anchors: HashMap::new(),
    };
    for block in &blocks {
        pager.place_block(block);
    }
    pager.pages.push(pager.cur);
    // Drop a trailing empty page created by an overflow margin.
    if pager.pages.len() > 1 {
        if pager.pages.last().map(|p| p.items.is_empty()).unwrap_or(false) {
            pager.pages.pop();
        }
    }
    if pager.pages.is_empty() {
        pager.pages.push(Pager::reset_cur(metrics.width, metrics.height));
    }
    SliceResult { pages: pager.pages, anchors: pager.anchors }
}

/// Heuristic used by the browser preview: whether a spine entry is just a
/// title stub (used to skip straight to body content). Mirrors the original:
/// empty → false; contains `<img` in first 64 KiB → false; body text with
/// tags stripped ≤ 80 chars → true.
pub fn is_stub_chapter(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let head = &bytes[..bytes.len().min(64 * 1024)];
    let head_lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    if head_lower.contains("<img") {
        return false;
    }
    let text = decode_chapter_text(bytes);
    // Strip tags (naive, like the original regex).
    let mut stripped = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => stripped.push(c),
            _ => {}
        }
    }
    stripped.split_whitespace().collect::<Vec<_>>().join(" ").chars().count() <= 80
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_parse_basic() {
        let rules = parse_css("p { color: #f00; margin-left: 2em } .x { font-style: italic }");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].decls[0], ("color".to_string(), "#f00".to_string()));
    }

    #[test]
    fn stub_detection() {
        assert!(is_stub_chapter(b"<html><body><h1>Chapter 1</h1></body></html>"));
        assert!(!is_stub_chapter(b"<html><body><p>hello <img src=\"x.png\"/></p></body></html>"));
        assert!(!is_stub_chapter(b""));
    }

    #[test]
    fn clean_paths() {
        assert_eq!(crate::paths::clean_rel_path("a/../b"), "b");
    }

    fn blocks_of(html: &str) -> Vec<Block> {
        let doc = Html::parse_document(html);
        let body = doc
            .tree
            .root()
            .descendants()
            .find(|n| n.value().as_element().map(|e| tag_of(e) == "body").unwrap_or(false))
            .expect("body");
        let ctx = Ctx {
            bold: false,
            italic: false,
            mono: false,
            color: None,
            size_scale: 1.0,
            underline: false,
            link: None,
            align: ParaAlign::Left,
            preserve: false,
            list_depth: 0,
        };
        let mut builder = Builder::new(&[], String::new(), 16.0);
        builder.walk_children(body, &ctx);
        builder.flush_para();
        builder.out
    }

    fn para_text(block: &Block) -> Option<String> {
        match block {
            Block::Para(p) => Some(p.runs.iter().map(|(t, _)| t.as_str()).collect()),
            _ => None,
        }
    }

    #[test]
    fn sibling_block_containers_stay_separate() {
        // A TOC page made of one <div> per entry: each entry is its own line,
        // not one space-joined paragraph.
        let blocks = blocks_of(
            "<html><body><div class=\"toc\"><a href=\"#a\">第一章</a></div><div class=\"toc\"><a href=\"#b\">第二章</a></div></body></html>",
        );
        let paras: Vec<String> = blocks.iter().filter_map(para_text).collect();
        assert_eq!(paras, vec!["第一章".to_string(), "第二章".to_string()]);
    }

    #[test]
    fn block_container_wrapper_adds_no_empty_paragraphs() {
        let blocks = blocks_of("<html><body><div><p>a</p><p>b</p></div></body></html>");
        let paras: Vec<String> = blocks.iter().filter_map(para_text).collect();
        assert_eq!(paras, vec!["a".to_string(), "b".to_string()]);
    }
}
