//! Browser-preview HTTP semantics, ported 1:1 from the Qt reader.
//!
//! The app serves the book on 127.0.0.1 with injected sidebar/toolbar UI.
//! This module is transport-free: given a book snapshot + store it computes
//! the response for a request path/query, plus which app action (open book /
//! switch rendition) the request implies. The app's tiny_http loop is a
//! thin shell around [`serve_path`].

use std::collections::{HashMap, HashSet};

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};

use crate::book::{RenditionInfo, TocEntry};
use crate::decode::decode_chapter_text;
use crate::library::LibraryEntry;
use crate::paths::{clean_rel_path, percent_decode, rel_dir, split_fragment};
use crate::store::BookStore;

#[derive(Debug, Clone, Default)]
pub struct PreviewSnapshot {
    pub spines: Vec<String>,
    pub current_chapter: usize,
    pub html_paths: HashSet<String>,
    /// spine path -> index (last duplicate wins, like applyBook)
    pub spine_index: HashMap<String, usize>,
    pub applied_books: u64,
    pub toc_sidebar_html: String,
    pub library_panel_html: String,
    pub renditions: Vec<RenditionInfo>,
    /// Disambiguated display titles (may differ from renditions[i].title).
    pub rendition_titles: Vec<String>,
    pub current_rendition: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewAction {
    None,
    OpenBook(String),
    OpenRendition(usize),
}

pub struct PreviewResponse {
    pub status: u16,
    pub mime: String,
    pub body: Vec<u8>,
    pub action: PreviewAction,
}

impl PreviewResponse {
    fn not_found() -> PreviewResponse {
        PreviewResponse { status: 404, mime: "text/plain".into(), body: Vec::new(), action: PreviewAction::None }
    }
    fn ok(mime: &str, body: Vec<u8>) -> PreviewResponse {
        PreviewResponse { status: 200, mime: mime.into(), body, action: PreviewAction::None }
    }
}

fn pct_encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

/// Percent-encode each `/`-separated segment (Qt `encodeUrlPath`).
pub fn encode_url_path(path: &str) -> String {
    path.split('/').map(pct_encode).collect::<Vec<_>>().join("/")
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn poll_script(seed: Option<u64>) -> String {
    let seed_str = match seed {
        Some(v) => format!("'{v}'"),
        None => "null".to_string(),
    };
    format!(
        "<script>(function(){{var v={seed_str};setInterval(function(){{fetch('/__epub_version',{{cache:'no-store'}}).then(function(r){{return r.text();}}).then(function(t){{if(v===null){{v=t;}}else if(t!==v){{location.replace('/');}}}}).catch(function(){{}});}},1000);}})();</script>"
    )
}

pub fn font_script() -> &'static str {
    "<script>(function(){var KEY='og-font-scale';function current(){var s=parseFloat(localStorage.getItem(KEY)||'100');if(!isFinite(s))s=100;return Math.max(50,Math.min(200,s));}function apply(){var s=current();document.documentElement.style.fontSize=s+'%';var v=document.querySelector('.og-font-value');if(v)v.textContent=Math.round(s)+'%';}function setScale(s){s=Math.max(50,Math.min(200,s));localStorage.setItem(KEY,String(s));apply();}function delta(d){setScale(current()+d);}function wire(){apply();var b=document.getElementById('og-font-button');if(b)b.addEventListener('click',function(){document.documentElement.classList.toggle('og-font-open');});var dec=document.querySelector('.og-font-dec');if(dec)dec.addEventListener('click',function(){delta(-10);});var inc=document.querySelector('.og-font-inc');if(inc)inc.addEventListener('click',function(){delta(10);});var rst=document.querySelector('.og-font-reset');if(rst)rst.addEventListener('click',function(){setScale(100);});}if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',wire);else wire();})();</script>"
}

fn looks_like_html(data: &[u8]) -> bool {
    let n = data.len().min(2048);
    let head = String::from_utf8_lossy(&data[..n]).to_ascii_lowercase();
    head.contains("<html")
}

fn sniffed_mime(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        Some("image/jpeg")
    } else if data.len() >= 4 && &data[..4] == b"\x89PNG" {
        Some("image/png")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn mime_by_extension(rel: &str) -> Option<&'static str> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    Some(match ext.as_str() {
        "css" => "text/css",
        "js" | "mjs" => "application/javascript",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "xml" => "application/xml",
        "txt" => "text/plain",
        "json" => "application/json",
        "otf" => "font/otf",
        "ttf" => "font/ttf",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => return None,
    })
}

fn query_value(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if percent_decode(k) == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Core request handler. `url_path` is the raw (still percent-encoded)
/// request path, `query` the raw query string without '?'.
pub fn serve_path(
    store: &BookStore,
    snap: &PreviewSnapshot,
    url_path: &str,
    query: &str,
) -> PreviewResponse {
    let mut rel = clean_rel_path(&percent_decode(url_path));
    let root_alias = rel.is_empty();
    if root_alias {
        if snap.spines.is_empty() {
            return PreviewResponse::not_found();
        }
        let idx = if snap.current_chapter < snap.spines.len() { snap.current_chapter } else { 0 };
        rel = snap.spines[idx].clone();
    }
    if rel == "__epub_version" {
        return PreviewResponse::ok("text/plain", snap.applied_books.to_string().into_bytes());
    }
    if rel == "__epub_open" {
        let seed = snap.applied_books;
        let path = query_value(query, "path").unwrap_or_default();
        let action = if path.is_empty() { PreviewAction::None } else { PreviewAction::OpenBook(path) };
        let page = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"/><title>正在打开</title>{}</head><body><p>正在打开书籍…</p></body></html>",
            poll_script(Some(seed))
        );
        let mut resp = PreviewResponse::ok("text/html; charset=utf-8", page.into_bytes());
        resp.action = action;
        return resp;
    }
    if rel == "__epub_rendition" {
        let seed = snap.applied_books;
        let idx: i64 = query_value(query, "i").and_then(|v| v.parse().ok()).unwrap_or(0);
        let action = if idx >= 0 && (idx as usize) < snap.renditions.len() {
            PreviewAction::OpenRendition(idx as usize)
        } else {
            PreviewAction::None
        };
        let page = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"/><title>正在打开</title>{}</head><body><p>正在切换版本…</p></body></html>",
            poll_script(Some(seed))
        );
        let mut resp = PreviewResponse::ok("text/html; charset=utf-8", page.into_bytes());
        resp.action = action;
        return resp;
    }

    if !store.has_entry(&rel) {
        return PreviewResponse::not_found();
    }
    let Some(data) = store.read_entry(&rel) else {
        return PreviewResponse::not_found();
    };
    if data.is_empty() {
        return PreviewResponse::not_found();
    }
    let suffix = rel
        .rsplit('/')
        .next()
        .unwrap_or(&rel)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_html = matches!(suffix.as_str(), "xhtml" | "html" | "htm")
        || snap.html_paths.contains(&rel)
        || looks_like_html(&data);
    if is_html {
        let base_dir = if root_alias { rel_dir(&rel) } else { String::new() };
        let spine_idx = snap.spine_index.get(&rel).copied();
        let prev_rel = match spine_idx {
            Some(i) if i > 0 => snap.spines.get(i - 1).cloned().unwrap_or_default(),
            _ => String::new(),
        };
        let next_rel = match spine_idx {
            Some(i) if i + 1 < snap.spines.len() => snap.spines.get(i + 1).cloned().unwrap_or_default(),
            _ => String::new(),
        };
        let page = preview_html(&data, &base_dir, &prev_rel, &next_rel, snap);
        return PreviewResponse::ok("text/html; charset=utf-8", page);
    }
    let mime = mime_by_extension(&rel)
        .or_else(|| sniffed_mime(&data))
        .unwrap_or("application/octet-stream");
    PreviewResponse::ok(mime, (*data).clone())
}

const PREVIEW_STYLE: &str = concat!(
    "<style>img{max-width:100%;height:auto}",
    "html{-epub-writing-mode:horizontal-tb !important;writing-mode:horizontal-tb !important}",
    ".og-toc-sidebar{position:fixed;top:0;left:0;bottom:0;width:260px;max-width:80vw;overflow:auto;background:#f5f5f5;border-right:1px solid #ccc;padding:12px;transform:translateX(-280px);transition:transform .25s;z-index:9999;font-size:14px;line-height:1.6}",
    ".og-toc-sidebar ul{list-style:none;margin:0;padding-left:16px}",
    ".og-toc-sidebar ul:first-child{padding-left:0}",
    ".og-toc-sidebar a{color:#333;text-decoration:none}",
    ".og-toc-sidebar a:hover{text-decoration:underline}",
    ".og-toc-button{position:fixed;top:8px;left:8px;z-index:10000;background:#333;color:#fff;padding:6px 10px;border-radius:4px;cursor:pointer;font-size:14px}",
    ".og-toc-toggle{display:none}",
    ".og-toc-toggle:checked ~ .og-toc-sidebar{transform:none}",
    ".og-renditions{margin-bottom:10px;padding-bottom:8px;border-bottom:1px solid #ccc}",
    ".og-renditions a{margin-right:8px}",
    ".og-toolbar{position:fixed;left:50%;transform:translateX(-50%);bottom:12px;z-index:10001;display:flex;gap:6px;background:rgba(51,51,51,.92);padding:8px;border-radius:24px}",
    ".og-btn{color:#fff;text-decoration:none;padding:8px 14px;border-radius:16px;font-size:14px;cursor:pointer;background:transparent;border:0;font-family:inherit}",
    ".og-btn:hover{background:#555}",
    ".og-btn-disabled{opacity:.35;pointer-events:none}",
    ".og-lib-panel{position:fixed;top:0;right:0;bottom:0;width:300px;max-width:85vw;overflow:auto;background:#f5f5f5;border-left:1px solid #ccc;padding:12px;transform:translateX(320px);transition:transform .25s;z-index:9999;font-size:14px}",
    ".og-lib-panel a{display:block;padding:9px 6px;color:#333;text-decoration:none;border-bottom:1px solid #e3e3e3}",
    ".og-lib-panel a:hover{background:#eee}",
    ".og-lib-title{font-weight:bold;margin-bottom:8px}",
    ".og-lib-toggle{display:none}",
    ".og-lib-toggle:checked ~ .og-lib-panel{transform:none}",
    ".og-rend-panel{position:fixed;left:50%;transform:translateX(-50%);bottom:64px;z-index:10001;background:#fff;border:1px solid #ccc;border-radius:8px;padding:10px 14px;display:none;box-shadow:0 2px 12px rgba(0,0,0,.2);min-width:220px;font-size:14px}",
    ".og-rend-toggle{display:none}",
    ".og-rend-toggle:checked ~ .og-rend-panel{display:block}",
    ".og-rend-panel a{display:block;padding:7px 8px;color:#333;text-decoration:none}",
    ".og-rend-panel a:hover{background:#eee}",
    ".og-rend-current{padding:7px 8px;font-weight:bold}",
    ".og-font-panel{position:fixed;right:12px;bottom:64px;z-index:10001;background:#fff;border:1px solid #ccc;border-radius:8px;padding:10px 12px;display:none;box-shadow:0 2px 12px rgba(0,0,0,.2)}",
    "html.og-font-open .og-font-panel{display:block}",
    ".og-font-panel button{padding:6px 10px;margin:0 2px;cursor:pointer}",
    ".og-font-value{display:inline-block;min-width:44px;text-align:center}",
    "</style>",
);

pub fn preview_html(
    input: &[u8],
    base_dir_rel: &str,
    prev_rel: &str,
    next_rel: &str,
    snap: &PreviewSnapshot,
) -> Vec<u8> {
    if input.is_empty() {
        return input.to_vec();
    }
    let mut data: Vec<u8> = input.to_vec();
    // Strip BOM + leading whitespace + XML declaration.
    {
        let mut start = if data.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        while start < data.len() && matches!(data[start], b' ' | b'\n' | b'\r' | b'\t') {
            start += 1;
        }
        if data[start..].starts_with(b"<?xml") {
            if let Some(end) = find_subslice(&data[start..], b"?>") {
                data.drain(..start + end + 2);
            }
        }
    }

    let mut style = String::new();
    if !base_dir_rel.is_empty() {
        style.push_str(&format!("<base href=\"/{}/\"/>", encode_url_path(base_dir_rel)));
    }
    style.push_str(PREVIEW_STYLE);
    style.push_str(&poll_script(Some(snap.applied_books)));
    style.push_str(font_script());
    let style_bytes = style.into_bytes();

    // Insert style: before </head> (needle order), else after <head...>,
    // else before <body, else prepend.
    let mut inserted = false;
    for needle in [&b"</head>"[..], &b"</HEAD>"[..], &b"</Head>"[..]] {
        if let Some(pos) = find_subslice(&data, needle) {
            data.splice(pos..pos, style_bytes.iter().copied());
            inserted = true;
            break;
        }
    }
    if !inserted {
        for needle in [&b"<head>"[..], &b"<HEAD>"[..], &b"<head "[..], &b"<HEAD "[..]] {
            if let Some(pos) = find_subslice(&data, needle) {
                if let Some(gt_rel) = data[pos..].iter().position(|b| *b == b'>') {
                    let at = pos + gt_rel + 1;
                    data.splice(at..at, style_bytes.iter().copied());
                    inserted = true;
                    break;
                }
            }
        }
    }
    if !inserted {
        match find_subslice(&data, b"<body") {
            Some(pos) => {
                data.splice(pos..pos, style_bytes.iter().copied());
            }
            None => {
                let mut nd = style_bytes.clone();
                nd.extend_from_slice(&data);
                data = nd;
            }
        }
    }

    // Body payload: sidebar + library panel + rendition panel + toolbar.
    let nav_link = |rel: &str, label: &str| -> String {
        if rel.is_empty() {
            format!("<span class=\"og-btn og-btn-disabled\">{label}</span>")
        } else {
            format!("<a class=\"og-btn\" href=\"/{}\">{label}</a>", encode_url_path(rel))
        }
    };
    let mut rend_panel = String::new();
    if snap.renditions.len() > 1 {
        rend_panel.push_str("<input type=\"checkbox\" id=\"og-rend-toggle\" class=\"og-rend-toggle\"/><aside class=\"og-rend-panel\">");
        for i in 0..snap.renditions.len() {
            let title = html_escape(snap.rendition_titles.get(i).map(|s| s.as_str()).unwrap_or(""));
            if i == snap.current_rendition {
                rend_panel.push_str(&format!("<div class=\"og-rend-current\">✓ {title}</div>"));
            } else {
                rend_panel.push_str(&format!("<a href=\"/__epub_rendition?i={i}\">{title}</a>"));
            }
        }
        rend_panel.push_str("</aside>");
    }
    let rend_button = if snap.renditions.len() > 1 {
        "<label class=\"og-btn\" for=\"og-rend-toggle\">版本</label>"
    } else {
        ""
    };
    let payload = format!(
        "{}{}{}<div class=\"og-toolbar\">{}<label class=\"og-btn\" for=\"og-lib-toggle\">书库</label>{}<button type=\"button\" class=\"og-btn\" id=\"og-font-button\">字体</button>{}</div><div class=\"og-font-panel\" id=\"og-font-panel\"><button type=\"button\" class=\"og-font-dec\">A−</button><span class=\"og-font-value\">100%</span><button type=\"button\" class=\"og-font-inc\">A+</button><button type=\"button\" class=\"og-font-reset\">重置</button></div>",
        snap.toc_sidebar_html,
        snap.library_panel_html,
        rend_panel,
        nav_link(prev_rel, "‹ 上一章"),
        rend_button,
        nav_link(next_rel, "下一章 ›"),
    );
    if let Some(body_pos) = find_subslice(&data, b"<body") {
        if let Some(gt_rel) = data[body_pos..].iter().position(|b| *b == b'>') {
            let at = body_pos + gt_rel + 1;
            data.splice(at..at, payload.bytes());
        }
    }
    data
}

// --- Sidebar / panel builders ----------------------------------------------

fn is_stub_page(store: &BookStore, rel: &str) -> bool {
    let Some(data) = store.read_entry(rel) else { return false };
    if data.is_empty() {
        return false;
    }
    let head_len = data.len().min(64 * 1024);
    let lower = data[..head_len].to_ascii_lowercase();
    if find_subslice(&lower, b"<img").is_some() {
        return false;
    }
    let segment: &[u8] = match (find_subslice(&lower, b"<body"), find_subslice(&lower, b"</body")) {
        (Some(from), Some(to)) if to > from => &data[from..to],
        _ => &data[..],
    };
    let text = decode_chapter_text(segment);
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
    let simplified: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    simplified.chars().count() <= 80
}

pub fn build_toc_sidebar_html(
    store: &BookStore,
    toc: &[TocEntry],
    snap: &PreviewSnapshot,
) -> String {
    if toc.is_empty() {
        return String::new();
    }
    fn resolve_toc_path(
        store: &BookStore,
        path: &str,
        snap: &PreviewSnapshot,
    ) -> String {
        let clean = clean_rel_path(path);
        let Some(&mut_idx) = snap.spine_index.get(&clean) else {
            return clean;
        };
        let mut idx = mut_idx;
        while idx + 1 < snap.spines.len() && is_stub_page(store, &snap.spines[idx]) {
            idx += 1;
        }
        snap.spines.get(idx).cloned().unwrap_or(clean)
    }
    fn build_list(
        store: &BookStore,
        entries: &[TocEntry],
        snap: &PreviewSnapshot,
    ) -> String {
        let mut html = String::from("<ul>");
        for entry in entries {
            let title = html_escape(&entry.title);
            let (path, frag) = split_fragment(&entry.link);
            html.push_str("<li>");
            if path.is_empty() {
                html.push_str(&format!("<span>{title}</span>"));
            } else {
                let resolved = resolve_toc_path(store, path, snap);
                let mut href = format!("/{sold}", sold = encode_url_path(&resolved));
                if let Some(f) = &frag {
                    if !f.is_empty() && resolved == clean_rel_path(path) {
                        href.push('#');
                        href.push_str(&pct_encode(f));
                    }
                }
                html.push_str(&format!("<a href=\"{}\">{title}</a>", html_escape(&href)));
            }
            if !entry.children.is_empty() {
                html.push_str(&build_list(store, &entry.children, snap));
            }
            html.push_str("</li>");
        }
        html.push_str("</ul>");
        html
    }

    let mut renditions_html = String::new();
    if snap.renditions.len() > 1 {
        renditions_html.push_str("<div class=\"og-renditions\">版本：");
        for (i, r) in snap.renditions.iter().enumerate() {
            let title = html_escape(&r.title);
            if i == snap.current_rendition {
                renditions_html.push_str(&format!("<strong>{title}</strong> "));
            } else {
                renditions_html.push_str(&format!("<a href=\"/__epub_rendition?i={i}\">{title}</a> "));
            }
        }
        renditions_html.push_str("</div>");
    }
    format!(
        "<input type=\"checkbox\" id=\"og-toc-toggle\" class=\"og-toc-toggle\"/><label for=\"og-toc-toggle\" class=\"og-toc-button\">☰ 目录</label><aside class=\"og-toc-sidebar\">{}{}</aside>",
        renditions_html,
        build_list(store, toc, snap)
    )
}

pub fn build_library_panel_html(entries: &[LibraryEntry]) -> String {
    fn walk(entries: &[LibraryEntry], html: &mut String, count: &mut usize) {
        for entry in entries {
            let suffix = entry
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&entry.path)
                .rsplit('.')
                .next()
                .unwrap_or("");
            if suffix.eq_ignore_ascii_case("epub") {
                let href = format!("/__epub_open?path={}", pct_encode(&entry.path));
                html.push_str(&format!("<a href=\"{}\">{}</a>", html_escape(&href), html_escape(&entry.name)));
                *count += 1;
            } else {
                walk(&entry.children, html, count);
            }
        }
    }
    let mut html = String::from(
        "<input type=\"checkbox\" id=\"og-lib-toggle\" class=\"og-lib-toggle\"/><aside class=\"og-lib-panel\"><div class=\"og-lib-title\">书库</div>",
    );
    let mut count = 0usize;
    walk(entries, &mut html, &mut count);
    if count == 0 {
        html.push_str("<p>尚未加载书库，请先在应用内打开文件夹</p>");
    }
    html.push_str("</aside>");
    html
}
