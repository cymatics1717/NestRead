//! EPUB container/OPF/NCX/nav parsing.
//!
//! Behaviour follows the original Qt reader spec-for-spec
//! (see ../../TECH_DESIGN.md shared spec and ../TECH_DESIGN.md Rust design):
//! multi-rendition books list every `rootfile`, titles are disambiguated by
//! appending the OPF stem; metadata titles are "first non-empty direct
//! `dc:title`"; spine keeps `linear="no"` items; EPUB3 nav wins over NCX
//! unless it yields an empty TOC, in which case NCX is tried with its own
//! directory overwriting `toc_rel_dir`.

use std::collections::{HashMap, HashSet};

use roxmltree::{Document, Node};

use crate::decode::decode_chapter_text;
use crate::paths::{
    base_name_no_extension, clean_rel_path, percent_decode, rel_dir, resolve_rel, split_fragment,
    with_fragment,
};
use crate::store::BookStore;

#[derive(Debug, Clone, Default)]
pub struct TocEntry {
    pub title: String,
    /// Path relative to the book root, may contain "#fragment".
    pub link: String,
    pub children: Vec<TocEntry>,
}

#[derive(Debug, Clone)]
pub struct RenditionInfo {
    pub title: String,
    pub opf_rel: String,
}

#[derive(Debug, Clone)]
pub struct ParsedBook {
    pub title: String,
    pub version: String,
    /// Directory of the nav/NCX document (legacy relative-link resolution).
    pub toc_rel_dir: String,
    pub spines: Vec<String>,
    pub html_paths: HashSet<String>,
    pub toc: Vec<TocEntry>,
    pub renditions: Vec<RenditionInfo>,
    pub rendition_index: usize,
}

struct ManifestItem {
    href: String,
    properties: String,
    media_type: String,
}

// --- roxmltree helpers (local-name based, like the QDom helpers) ------------

fn is_el(n: &Node<'_, '_>, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}

fn child_elements<'a, 'i>(n: &Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    n.children().filter(|c| c.is_element())
}

fn first_child<'a, 'i>(n: &Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| is_el(c, name))
}

fn attr<'a, 'i>(n: &Node<'a, 'i>, local: &str) -> Option<&'a str> {
    n.attributes()
        .find(|a| a.name() == local)
        .map(|a| a.value())
}

fn collapsed_text(n: &Node<'_, '_>) -> String {
    let mut text = String::new();
    for d in n.descendants() {
        if d.is_text() {
            if let Some(t) = d.text() {
                text.push_str(t);
            }
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse XML from raw bytes (decoded first, like the original), running `f`
/// while the decoded text lives.
fn with_xml<R>(bytes: &[u8], f: impl FnOnce(&Document) -> R) -> Option<R> {
    if bytes.is_empty() {
        return None;
    }
    let text = decode_chapter_text(bytes);
    let doc = Document::parse(&text).ok()?;
    Some(f(&doc))
}

fn metadata_title(doc: &Document) -> Option<String> {
    let root = doc.root_element();
    for meta in child_elements(&root).filter(|n| is_el(n, "metadata")) {
        for title in child_elements(&meta).filter(|n| is_el(n, "title")) {
            let t = collapsed_text(&title);
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

/// `QFileInfo::completeBaseName`: everything before the first `.` in the
/// file name (or the whole name when there is none / it starts with `.`).
pub fn complete_base_name(path: &str) -> String {
    let name = &path.replace('\\', "/");
    let name = name.rsplit('/').next().unwrap_or(name);
    match name.find('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

fn opf_title(store: &BookStore, opf_rel: &str) -> String {
    let fallback = complete_base_name(opf_rel);
    let Some(bytes) = store.read_entry(opf_rel) else {
        return fallback;
    };
    with_xml(&bytes, metadata_title).flatten().unwrap_or(fallback)
}

// --- NCX --------------------------------------------------------------------

fn parse_ncx_points(parent: &Node<'_, '_>, ncx_dir: &str) -> Vec<TocEntry> {
    let mut out = Vec::new();
    for point in child_elements(parent).filter(|n| is_el(n, "navPoint")) {
        let title = first_child(&point, "navLabel")
            .map(|l| collapsed_text(&l))
            .unwrap_or_default();
        let link = first_child(&point, "content")
            .and_then(|c| attr(&c, "src").map(str::to_string))
            .map(|src| {
                let (path, frag) = split_fragment(&src);
                if path.is_empty() {
                    String::new()
                } else {
                    with_fragment(&resolve_rel(ncx_dir, path), frag.as_deref())
                }
            })
            .unwrap_or_default();
        let children = parse_ncx_points(&point, ncx_dir);
        if !title.is_empty() || !link.is_empty() || !children.is_empty() {
            out.push(TocEntry {
                title,
                link,
                children,
            });
        }
    }
    out
}

fn parse_ncx(bytes: &[u8], ncx_dir: &str) -> Vec<TocEntry> {
    with_xml(bytes, |doc| {
        let nav_map = doc
            .descendants()
            .find(|n| is_el(n, "navMap"));
        match nav_map {
            Some(m) => parse_ncx_points(&m, ncx_dir),
            None => Vec::new(),
        }
    })
    .unwrap_or_default()
}

// --- EPUB3 nav --------------------------------------------------------------

fn parse_nav_entries(ol: &Node<'_, '_>, nav_dir: &str) -> Vec<TocEntry> {
    let mut out = Vec::new();
    for li in child_elements(ol).filter(|n| is_el(n, "li")) {
        let mut title = String::new();
        let mut link = String::new();
        let mut children: Vec<TocEntry> = Vec::new();
        for child in child_elements(&li) {
            if is_el(&child, "a") || is_el(&child, "link") {
                if title.is_empty() {
                    let t = collapsed_text(&child);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                if let Some(href) = attr(&child, "href") {
                    let (path, frag) = split_fragment(href);
                    if !path.is_empty() {
                        link = with_fragment(&resolve_rel(nav_dir, path), frag.as_deref());
                    }
                }
            } else if is_el(&child, "ol") {
                children = parse_nav_entries(&child, nav_dir); // last ol wins
            }
        }
        if !title.is_empty() || !link.is_empty() || !children.is_empty() {
            out.push(TocEntry {
                title,
                link,
                children,
            });
        }
    }
    out
}

fn parse_nav(bytes: &[u8], nav_dir: &str) -> Vec<TocEntry> {
    with_xml(bytes, |doc| {
        let navs: Vec<Node<'_, '_>> = doc.descendants().filter(|n| is_el(n, "nav")).collect();
        if navs.is_empty() {
            return Vec::new();
        }
        let has_toc_type = |n: &Node<'_, '_>| {
            attr(n, "type")
                .map(|t| t.split_whitespace().any(|tok| tok == "toc"))
                .unwrap_or(false)
        };
        let chosen = navs.iter().find(|n| has_toc_type(n)).or_else(|| {
            navs.iter()
                .find(|n| child_elements(n).any(|c| is_el(&c, "ol")))
        });
        let chosen = chosen.unwrap_or(&navs[0]);
        let ol = first_child(chosen, "ol").or_else(|| {
            chosen
                .descendants()
                .find(|n| is_el(n, "ol"))
        });
        match ol {
            Some(ol) => parse_nav_entries(&ol, nav_dir),
            None => Vec::new(),
        }
    })
    .unwrap_or_default()
}

// --- Whole-book parse -------------------------------------------------------

/// Parse container + selected OPF + TOC. `override_opf` selects a rendition
/// by its virtual OPF path; `source_hint` is used for the title fallback.
pub fn parse_book(
    store: &BookStore,
    source_hint: &str,
    override_opf: Option<&str>,
    source_is_bytes: bool,
) -> Result<ParsedBook, String> {
    // container.xml -> rootfiles (dedup preserving first occurrence)
    let container_bytes = store
        .read_entry("META-INF/container.xml")
        .ok_or_else(|| "missing META-INF/container.xml".to_string())?;
    let rootfiles: Vec<String> = with_xml(&container_bytes, |doc| {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for el in doc.descendants().filter(|n| is_el(n, "rootfile")) {
            if let Some(fp) = attr(&el, "full-path") {
                let clean = clean_rel_path(fp);
                if !clean.is_empty() && seen.insert(clean.clone()) {
                    out.push(clean);
                }
            }
        }
        out
    })
    .ok_or_else(|| "unparseable META-INF/container.xml".to_string())?;
    if rootfiles.is_empty() {
        return Err("no rootfile in container.xml".to_string());
    }

    // Rendition titles for every rootfile.
    let mut renditions: Vec<RenditionInfo> = rootfiles
        .iter()
        .map(|opf| RenditionInfo {
            title: opf_title(store, opf),
            opf_rel: opf.clone(),
        })
        .collect();
    {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for r in &renditions {
            *counts.entry(r.title.clone()).or_default() += 1;
        }
        for r in &mut renditions {
            if counts.get(&r.title).copied().unwrap_or(0) > 1 {
                let stem = r.opf_rel.strip_suffix(".opf").unwrap_or(&r.opf_rel).to_string();
                r.title = format!("{} ({})", r.title, stem);
            }
        }
    }

    // Selection.
    let selected_idx = match override_opf {
        Some(opf) => {
            let clean = clean_rel_path(opf);
            rootfiles
                .iter()
                .position(|r| r == &clean)
                .unwrap_or(0)
        }
        None => 0,
    };
    let opf_rel = rootfiles[selected_idx].clone();
    let opf_bytes = store
        .read_entry(&opf_rel)
        .ok_or_else(|| format!("missing OPF {opf_rel}"))?;

    let mut manifest_by_id: HashMap<String, usize> = HashMap::new();

    let parsed = with_xml(&opf_bytes, |doc| {
        let root = doc.root_element();
        let ver = attr(&root, "version").unwrap_or("").to_string();
        let mut t = String::new();
        let mut man: Vec<(String, ManifestItem)> = Vec::new();
        let mut refs: Vec<String> = Vec::new();
        let mut toc_id = String::new();
        for child in child_elements(&root) {
            if is_el(&child, "metadata") {
                if t.is_empty() {
                    for title_el in child_elements(&child).filter(|n| is_el(n, "title")) {
                        let ct = collapsed_text(&title_el);
                        if !ct.is_empty() {
                            t = ct;
                            break;
                        }
                    }
                }
            } else if is_el(&child, "manifest") {
                for item in child_elements(&child).filter(|n| is_el(n, "item")) {
                    let Some(id) = attr(&item, "id") else { continue };
                    if id.is_empty() {
                        continue;
                    }
                    man.push((
                        id.to_string(),
                        ManifestItem {
                            href: attr(&item, "href").unwrap_or("").to_string(),
                            properties: attr(&item, "properties").unwrap_or("").to_string(),
                            media_type: attr(&item, "media-type").unwrap_or("").to_string(),
                        },
                    ));
                }
            } else if is_el(&child, "spine") {
                toc_id = attr(&child, "toc").unwrap_or("").to_string();
                for itemref in child_elements(&child).filter(|n| is_el(n, "itemref")) {
                    if let Some(idref) = attr(&itemref, "idref") {
                        if !idref.is_empty() {
                            refs.push(idref.to_string());
                        }
                    }
                }
            }
        }
        (ver, t, man, refs, toc_id)
    })
    .ok_or_else(|| format!("unparseable OPF {opf_rel}"))?;
    let (version, mut title, manifest, spine_refs, spine_toc_id) = parsed;
    for (i, (id, _)) in manifest.iter().enumerate() {
        manifest_by_id.insert(id.clone(), i); // duplicate ids: last wins
    }

    let opf_dir = rel_dir(&opf_rel);

    // Spine.
    let mut spines: Vec<String> = Vec::new();
    for idref in &spine_refs {
        let Some(&idx) = manifest_by_id.get(idref) else {
            continue;
        };
        let (path, _frag) = split_fragment(&manifest[idx].1.href);
        if path.is_empty() {
            continue;
        }
        let resolved = resolve_rel(&opf_dir, path);
        if !resolved.is_empty() {
            spines.push(resolved);
        }
    }
    if spines.is_empty() {
        return Err("empty spine".to_string());
    }

    // HTML-capable manifest entries (for preview MIME decisions).
    let mut html_paths: HashSet<String> = HashSet::new();
    for (_, item) in &manifest {
        if item.media_type == "application/xhtml+xml" || item.media_type == "text/html" {
            let (path, _) = split_fragment(&item.href);
            if !path.is_empty() {
                html_paths.insert(resolve_rel(&opf_dir, path));
            }
        }
    }

    if title.is_empty() {
        title = if source_is_bytes {
            base_name_no_extension(source_hint)
        } else {
            complete_base_name(source_hint)
        };
    }

    // TOC: EPUB3 nav first, NCX fallback when nav yields nothing.
    let nav_rel: Option<String> = manifest
        .iter()
        .find(|(_, item)| item.properties.split_whitespace().any(|t| t == "nav"))
        .map(|(_, item)| {
            let (path, _) = split_fragment(&item.href);
            resolve_rel(&opf_dir, path)
        });
    let ncx_rel: Option<String> = if !spine_toc_id.is_empty() {
        manifest_by_id.get(&spine_toc_id).map(|&idx| {
            let (path, _) = split_fragment(&manifest[idx].1.href);
            resolve_rel(&opf_dir, path)
        })
    } else {
        None
    };

    let mut toc: Vec<TocEntry> = Vec::new();
    let mut toc_rel_dir = rel_dir(&opf_rel);
    if let Some(nav) = &nav_rel {
        if let Some(dir) = Some(rel_dir(nav)) {
            toc_rel_dir = dir.clone();
            if let Some(bytes) = store.read_entry(nav) {
                toc = parse_nav(&bytes, &dir);
            }
        }
    }
    if toc.is_empty() {
        if let Some(ncx) = &ncx_rel {
            let dir = rel_dir(ncx);
            toc_rel_dir = dir.clone();
            if let Some(bytes) = store.read_entry(ncx) {
                toc = parse_ncx(&bytes, &dir);
            }
        }
    }

    Ok(ParsedBook {
        title,
        version,
        toc_rel_dir,
        spines,
        html_paths,
        toc,
        renditions,
        rendition_index: selected_idx,
    })
}

// --- Link resolution (shared by TOC clicks and in-chapter links) -----------

/// Outcome of resolving a user-supplied link against the current book.
pub enum LinkResolution {
    /// Fragment-only link: reload the current chapter, consume the anchor.
    ReloadCurrent,
    Chapter { rel: String, fragment: Option<String> },
    NoMatch,
}

/// Mirror of the original `loadPageByLink` candidate order:
/// as-is, then relative to the TOC document dir, then the current chapter
/// dir; scheme URLs (`epub/file/http/https`) contribute only their path and
/// lose their fragment (the UI tracks pending anchors separately).
pub fn resolve_chapter_link(
    link: &str,
    toc_rel_dir: &str,
    current_rel_dir: &str,
    has_entry: impl Fn(&str) -> bool,
    in_spine_index: impl Fn(&str) -> bool,
) -> LinkResolution {
    let trimmed = link.trim();
    if trimmed.is_empty() {
        return LinkResolution::NoMatch;
    }
    let (path_part, fragment): (String, Option<String>) = match scheme_of(trimmed) {
        Some(_) => (percent_decode(url_path_part(trimmed)), None),
        None => {
            let (p, f) = split_fragment(trimmed);
            (percent_decode(p), f)
        }
    };
    let is_absolute = path_part.starts_with('/');
    if clean_rel_path(&path_part).is_empty() {
        return LinkResolution::ReloadCurrent;
    }
    let mut candidates: Vec<String> = vec![clean_rel_path(&path_part)];
    if !is_absolute && !toc_rel_dir.is_empty() {
        candidates.push(clean_rel_path(&format!("{toc_rel_dir}/{path_part}")));
    }
    if !is_absolute && !current_rel_dir.is_empty() {
        candidates.push(clean_rel_path(&format!("{current_rel_dir}/{path_part}")));
    }
    for cand in candidates {
        if in_spine_index(&cand) || has_entry(&cand) {
            return LinkResolution::Chapter {
                rel: cand,
                fragment,
            };
        }
    }
    LinkResolution::NoMatch
}

pub fn scheme_of(s: &str) -> Option<String> {
    let i = s.find(':')?;
    let scheme = &s[..i];
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .map(|c| c.is_ascii_alphabetic())
            .unwrap_or(false)
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// Path portion of a URL string (after scheme://host), fragment excluded.
pub fn url_path_part(url: &str) -> &str {
    let after_scheme = match url.find(':') {
        Some(i) => &url[i + 1..],
        None => url,
    };
    let after_authority = if let Some(rest) = after_scheme.strip_prefix("//") {
        match rest.find('/') {
            Some(i) => &rest[i..],
            None => "",
        }
    } else {
        after_scheme
    };
    match after_authority.find('#') {
        Some(i) => &after_authority[..i],
        None => after_authority,
    }
}
