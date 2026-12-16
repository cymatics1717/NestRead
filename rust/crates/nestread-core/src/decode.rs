//! Chapter/metadata text decoding.
//!
//! EPUB chapters declare their encoding in the XML declaration or a `<meta>`
//! tag. Everything goes through WHATWG `encoding_rs` (GBK/Big5/Shift-JIS/
//! EUC-JP/EUC-KR/windows-1252/...), replacing the hand-built GBK/Big5 grid
//! tables of the C++ reader. Unmapped sequences degrade to U+FFFD with the
//! encoding_rs resync rules rather than the table decoder's.

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8};

/// Sniff a declared charset from the XML declaration or a `<meta>` tag in the
/// first 1024 bytes (ASCII-compatible region), matching the original reader's
/// precedence: XML declaration, then `<meta charset>`, then
/// `<meta content="...charset=...">`.
fn sniff_declared_encoding(data: &[u8]) -> Option<&'static Encoding> {
    let head = &data[..data.len().min(1024)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();

    let attr_value = |tag: &str, name: &str| -> Option<String> {
        let pos = tag.find(name)?;
        let rest = tag[pos + name.len()..].trim_start();
        let rest = rest.strip_prefix('=')?.trim_start();
        if rest.is_empty() {
            return None;
        }
        let q = rest.chars().next().unwrap();
        if q == '"' || q == '\'' {
            let inner = &rest[q.len_utf8()..];
            inner.find(q).map(|e| inner[..e].trim().to_string())
        } else {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '>' || c == '/' || c == ';')
                .unwrap_or(rest.len());
            let tok = rest[..end].trim();
            (!tok.is_empty()).then(|| tok.to_string())
        }
    };
    let lookup = |label: &str| Encoding::for_label(label.trim().as_bytes());

    // (1) XML declaration encoding.
    let trimmed = text.trim_start();
    if let Some(decl_end) = trimmed.find("?>") {
        if trimmed.starts_with("<?xml") {
            if let Some(label) = attr_value(&trimmed[..decl_end], "encoding") {
                if let Some(enc) = lookup(&label) {
                    return Some(enc);
                }
            }
        }
    }

    // (2)/(3) meta tags: charset attribute wins over content charset.
    let mut from = 0;
    while let Some(rel) = text[from..].find("<meta") {
        let start = from + rel;
        let end = text[start..]
            .find('>')
            .map(|e| start + e)
            .unwrap_or(text.len());
        let tag = &text[start..end];
        if let Some(label) = attr_value(tag, "charset") {
            if let Some(enc) = lookup(&label) {
                return Some(enc);
            }
        }
        if let Some(content) = attr_value(tag, "content") {
            if let Some(cs) = content.find("charset") {
                let after = content[cs + "charset".len()..].trim_start_matches(['=', ' ']);
                let label: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if let Some(enc) = lookup(&label) {
                    return Some(enc);
                }
            }
        }
        from = end.max(start + 5);
        if from >= text.len() {
            break;
        }
    }
    None
}

/// Decode raw chapter/OPF/nav bytes to text: BOM first, then declared
/// encoding, then UTF-8 (if valid) falling back to windows-1252 for mostly
/// ASCII content or GB18030 otherwise.
pub fn decode_chapter_text(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    if let Some((enc, _bom_len)) = Encoding::for_bom(data) {
        return enc.decode(data).0.into_owned();
    }
    if data.starts_with(&[0xFE, 0xFF]) {
        return UTF_16BE.decode(data).0.into_owned();
    }
    if data.starts_with(&[0xFF, 0xFE]) {
        return UTF_16LE.decode(data).0.into_owned();
    }
    if let Some(enc) = sniff_declared_encoding(data) {
        // encoding_rs maps the latin1 labels to windows-1252, which is also
        // what the WHATWG standard mandates for EPUBs.
        return enc.decode(data).0.into_owned();
    }
    match std::str::from_utf8(data) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let ascii = data.iter().filter(|b| **b < 0x80).count();
            if ascii * 2 > data.len() {
                encoding_rs::WINDOWS_1252.decode(data).0.into_owned()
            } else {
                encoding_rs::GB18030.decode(data).0.into_owned()
            }
        }
    }
}

/// Decode bytes that are known (or assumed) to be UTF-8.
pub fn decode_utf8(data: &[u8]) -> String {
    UTF_8.decode(data).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gbk_chapter() {
        let gbk = [0xC4, 0xE3, 0xBA, 0xC3, 0xCA, 0xC0, 0xBD, 0xE7];
        let mut doc = b"<?xml version=\"1.0\" encoding=\"GBK\"?><p>".to_vec();
        doc.extend_from_slice(&gbk);
        doc.extend_from_slice(b"</p>");
        assert!(decode_chapter_text(&doc).contains("你好世界"));
    }

    #[test]
    fn utf8_and_bom() {
        assert_eq!(decode_chapter_text("café".as_bytes()), "café");
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("你好".as_bytes());
        assert!(decode_chapter_text(&bom).contains("你好"));
    }

    #[test]
    fn meta_charset() {
        let s = "<html><head><meta charset=\"Shift_JIS\"></head>";
        assert_eq!(
            sniff_declared_encoding(s.as_bytes()),
            Some(encoding_rs::SHIFT_JIS)
        );
    }
}
