//! Virtual path handling inside the EPUB container.
//!
//! Everything (zip entry names, hrefs, HTTP request paths) is normalised to a
//! single form: `/`-separated, `.`/`..` folded, no leading separator. Callers
//! then only ever look entries up in the store by this canonical form.

use percent_encoding::percent_decode_str;

/// Fold `.`/`..`/empty segments, like `QDir::cleanPath` followed by stripping
/// a leading `/`. Mirrors Qt semantics: a leading `../` in a relative path is
/// kept (`"../x" -> "../x"`), while `..` at the root of an absolute path is
/// dropped. Backslashes are treated as separators (some producers emit them
/// in zip names).
pub fn clean_rel_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(&s) if s != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

/// Percent-decode a URL path portion (lossy UTF-8).
pub fn percent_decode(p: &str) -> String {
    percent_decode_str(p).decode_utf8_lossy().into_owned()
}

/// Directory portion of a virtual path ("a/b/c.xhtml" -> "a/b", "c.xhtml" -> "").
pub fn rel_dir(rel: &str) -> String {
    match rel.rfind('/') {
        Some(i) => rel[..i].to_string(),
        None => String::new(),
    }
}

/// File-name portion of a virtual path.
pub fn base_name(rel: &str) -> &str {
    match rel.rfind('/') {
        Some(i) => &rel[i + 1..],
        None => rel,
    }
}

/// Resolve `href` against a base directory inside the container. The href is
/// percent-decoded as a whole first (`%2F` becomes `/`); a leading `/` makes
/// it root-relative. Callers split the fragment off before calling.
pub fn resolve_rel(base_dir: &str, href: &str) -> String {
    let decoded = percent_decode(href);
    if decoded.starts_with('/') {
        clean_rel_path(&decoded)
    } else if base_dir.is_empty() {
        clean_rel_path(&decoded)
    } else {
        clean_rel_path(&format!("{base_dir}/{decoded}"))
    }
}

/// Split "path#fragment" at the first `#`; the fragment is percent-decoded.
pub fn split_fragment(link: &str) -> (&str, Option<String>) {
    match link.find('#') {
        Some(i) => (&link[..i], Some(percent_decode(&link[i + 1..]))),
        None => (link, None),
    }
}

pub fn with_fragment(path: &str, fragment: Option<&str>) -> String {
    match fragment {
        Some(f) if !f.is_empty() => format!("{path}#{f}"),
        _ => path.to_string(),
    }
}

/// Turn a `file:` URL (or a plain path) into a local filesystem path.
/// Non-`file:` input is returned unchanged (callers handle `content://`
/// separately before this point).
pub fn local_path(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("file://") {
        let after = &input[input.len() - rest.len()..];
        // file:///path -> after starts with "/path"; file://host/path -> drop host.
        let path = if after.starts_with('/') {
            after
        } else {
            match after.find('/') {
                Some(i) => &after[i..],
                None => after,
            }
        };
        percent_decode(path)
    } else if let Some(rest) = lower.strip_prefix("file:") {
        percent_decode(&input[input.len() - rest.len()..])
    } else {
        input.to_string()
    }
}

/// Title fallback: file stem without directory and extension.
pub fn base_name_no_extension(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let name = base_name(&replaced);
    match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_folds() {
        assert_eq!(clean_rel_path("/a/./b/../c.xhtml"), "a/c.xhtml");
        assert_eq!(clean_rel_path("a//b"), "a/b");
        // Qt QDir::cleanPath keeps leading ../ in relative paths.
        assert_eq!(clean_rel_path("../x"), "../x");
        assert_eq!(clean_rel_path(".."), "..");
        assert_eq!(clean_rel_path("/../x"), "x");
        assert_eq!(clean_rel_path(""), "");
        assert_eq!(clean_rel_path("."), "");
        assert_eq!(clean_rel_path("a\\b\\c"), "a/b/c");
    }

    #[test]
    fn resolve_and_fragment() {
        assert_eq!(resolve_rel("OEBPS", "../mimetype"), "mimetype");
        assert_eq!(resolve_rel("OEBPS", "/root.xhtml"), "root.xhtml");
        let (p, f) = split_fragment("ch1.xhtml#s2");
        assert_eq!((p, f.as_deref()), ("ch1.xhtml", Some("s2")));
        assert_eq!(with_fragment("ch1.xhtml", f.as_deref()), "ch1.xhtml#s2");
    }

    #[test]
    fn file_url() {
        assert_eq!(local_path("file:///home/a%20b.epub"), "/home/a b.epub");
        assert_eq!(local_path("/plain/path.epub"), "/plain/path.epub");
    }
}
