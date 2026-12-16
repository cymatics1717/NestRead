//! End-to-end checks on synthetic EPUBs built in memory: container/OPF/nav
//! and NCX parsing, multi-rendition handling, library scanning, pagination
//! (page-fit + anchors + links), rendering, and the HTTP preview logic.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use nestread_core::book::{parse_book, TocEntry};
use nestread_core::layout::{paginate_chapter, PageMetrics};
use nestread_core::library::scan_folder_recursive;
use nestread_core::preview::{build_library_panel_html, serve_path, PreviewAction, PreviewSnapshot};
use nestread_core::render::{render_page, PageColors};
use nestread_core::store::BookStore;
use nestread_core::text::TextEngine;

// 1x1 transparent PNG.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn zip_epub(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf
}

const CONTAINER: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

fn long_chapter() -> String {
    let para = "The quick brown fox jumps over the lazy dog. \
                Pack my box with five dozen liquor jugs. \
                你好世界，这是一个用于测试分页的中文段落。";
    let mut body = String::from("<html><head><title>Ch1</title></head><body><h1 id=\"top\">Chapter One</h1>");
    for i in 0..40 {
        body.push_str(&format!("<p>{para} Paragraph number {i} continues here with more text to fill lines.</p>"));
    }
    body.push_str("<p><a href=\"ch2.xhtml#frag2\">next chapter</a> and <a href=\"#fn1\">footnote</a></p>");
    body.push_str("<p><img src=\"pic.png\" alt=\"\"/></p>");
    body.push_str("<p id=\"fn1\">The footnote text lives here.</p>");
    body.push_str("</body></html>");
    body
}

fn epub3() -> Vec<u8> {
    let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="id" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Test Book</dc:title><dc:language>zh</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="img" href="pic.png" media-type="image/png"/>
  </manifest>
  <spine>
    <itemref idref="c1"/><itemref idref="c2"/>
  </spine>
</package>"#;
    let nav = br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>Contents</title></head>
<body><nav epub:type="toc"><ol>
<li><a href="ch1.xhtml">Chapter 1</a><ol><li><a href="ch1.xhtml#top">Top</a></li></ol></li>
<li><a href="ch2.xhtml">Chapter 2</a></li>
</ol></nav></body></html>"#;
    let ch2 = b"<html><head><title>Ch2</title></head><body><p id=\"frag2\">Second chapter content.</p></body></html>";
    zip_epub(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", opf),
        ("OEBPS/nav.xhtml", nav),
        ("OEBPS/ch1.xhtml", long_chapter().as_bytes()),
        ("OEBPS/ch2.xhtml", ch2),
        ("OEBPS/pic.png", PNG_1X1),
    ])
}

fn epub2_ncx() -> Vec<u8> {
    let container = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/book.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;
    let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="id" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Old Book</dc:title><dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="a.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="c1"/></spine>
</package>"#;
    let ncx = br#"<?xml version="1.0" encoding="UTF-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head></head><docTitle><text>Old Book</text></docTitle>
  <navMap><navPoint id="n1" playOrder="1"><navLabel><text>Start</text></navLabel><content src="a.xhtml#s1"/></navPoint></navMap>
</ncx>"#;
    zip_epub(&[
        ("META-INF/container.xml", container),
        ("OEBPS/book.opf", opf),
        ("OEBPS/toc.ncx", ncx),
        ("OEBPS/a.xhtml", b"<html><body><p id=\"s1\">NCX chapter body text here.</p></body></html>"),
    ])
}

#[test]
fn epub3_parse_paginate_render() {
    let bytes = epub3();
    let store = BookStore::open_bytes(Arc::new(bytes)).unwrap();
    let book = parse_book(&store, "test.epub", None, true).unwrap();
    assert_eq!(book.title, "Test Book");
    assert_eq!(book.spines, vec!["OEBPS/ch1.xhtml", "OEBPS/ch2.xhtml"]);
    assert_eq!(book.toc.len(), 2);
    assert_eq!(book.toc[0].title, "Chapter 1");
    assert_eq!(book.toc[0].children.len(), 1);
    assert_eq!(book.toc[0].children[0].link, "OEBPS/ch1.xhtml#top");

    let mut engine = TextEngine::new();
    let ch1 = store.read_entry("OEBPS/ch1.xhtml").unwrap();
    let metrics = PageMetrics { width: 600.0, height: 800.0, font_px: 20.0 };
    let result = paginate_chapter(&mut engine, &store, "OEBPS/ch1.xhtml", &ch1, &metrics);
    assert!(result.pages.len() >= 3, "pages={}", result.pages.len());
    // Every item must fit vertically (within 1px tolerance).
    for (i, page) in result.pages.iter().enumerate() {
        for item in &page.items {
            let bottom = match item {
                nestread_core::layout::DrawItem::TextLine { y, line_height, .. } => y + line_height,
                nestread_core::layout::DrawItem::Image { y, h, .. } => y + h,
                nestread_core::layout::DrawItem::Rect { y, h, .. } => y + h,
            };
            assert!(bottom <= 801.0, "page {i} item bottom {bottom} > 800");
        }
    }
    assert!(result.anchors.contains_key("top"));
    assert!(result.anchors.contains_key("fn1"));
    let links: Vec<&str> = result
        .pages
        .iter()
        .flat_map(|p| p.links.iter().map(|l| l.href.as_str()))
        .collect();
    assert!(links.iter().any(|h| h.contains("ch2.xhtml")), "links={links:?}");
    assert!(links.iter().any(|h| *h == "#fn1"), "links={links:?}");

    // Render first page at 2x: buffer geometry + some non-background pixels.
    let rendered = render_page(&result.pages[0], &mut engine, &store, 2.0, PageColors::light());
    assert_eq!(rendered.width, 1200);
    assert_eq!(rendered.height, 1600);
    let non_bg = rendered
        .rgba
        .chunks_exact(4)
        .filter(|px| px[0] != 255 || px[1] != 248 || px[2] != 240)
        .count();
    assert!(non_bg > 1000, "non-bg px={non_bg}");
}

#[test]
fn epub2_ncx_parse() {
    let store = BookStore::open_bytes(Arc::new(epub2_ncx())).unwrap();
    let book = parse_book(&store, "old.epub", None, true).unwrap();
    assert_eq!(book.title, "Old Book");
    assert_eq!(book.version, "2.0");
    assert_eq!(book.toc.len(), 1);
    assert_eq!(book.toc[0].link, "OEBPS/a.xhtml#s1");
}

#[test]
fn multi_rendition_and_html_preview() {
    // Two rootfiles with the same title -> disambiguated titles.
    let container = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="A/book.opf" media-type="application/oebps-package+xml"/>
    <rootfile full-path="B/book.opf" media-type="application/oebps-package+xml"/>
  </rootfiles></container>"#;
    let mk_opf = |title: &str, ch: &str| {
        format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0">
            <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title></metadata>
            <manifest><item id="c" href="{ch}" media-type="application/xhtml+xml"/></manifest>
            <spine><itemref idref="c"/></spine></package>"#
        )
    };
    let bytes = zip_epub(&[
        ("META-INF/container.xml", container),
        ("A/book.opf", mk_opf("Same", "a.xhtml").as_bytes()),
        ("B/book.opf", mk_opf("Same", "b.xhtml").as_bytes()),
        ("A/a.xhtml", b"<html><body><p>AAA edition</p></body></html>"),
        ("B/b.xhtml", b"<html><body><p>BBB edition</p></body></html>"),
    ]);
    let store = BookStore::open_bytes(Arc::new(bytes)).unwrap();
    let book = parse_book(&store, "x.epub", None, true).unwrap();
    assert_eq!(book.renditions.len(), 2);
    assert_ne!(book.renditions[0].title, book.renditions[1].title);
    assert!(book.renditions[0].title.contains("A/book"));

    // Preview snapshot + endpoints.
    let mut snap = PreviewSnapshot {
        spines: book.spines.clone(),
        current_chapter: 0,
        html_paths: book.html_paths.clone(),
        spine_index: HashMap::new(),
        applied_books: 7,
        toc_sidebar_html: String::new(),
        library_panel_html: String::new(),
        renditions: book.renditions.clone(),
        rendition_titles: book.renditions.iter().map(|r| r.title.clone()).collect(),
        current_rendition: 0,
    };
    for (i, s) in snap.spines.iter().enumerate() {
        snap.spine_index.insert(s.clone(), i);
    }
    let resp = serve_path(&store, &snap, "", "");
    assert_eq!(resp.status, 200);
    assert!(String::from_utf8_lossy(&resp.body).contains("AAA edition"));
    let resp = serve_path(&store, &snap, "__epub_version", "");
    assert_eq!(String::from_utf8_lossy(&resp.body), "7");
    let resp = serve_path(&store, &snap, "__epub_rendition", "i=1");
    assert_eq!(resp.action, PreviewAction::OpenRendition(1));
    let resp = serve_path(&store, &snap, "nope/missing.xhtml", "");
    assert_eq!(resp.status, 404);
}

#[test]
fn library_scan_and_panel() {
    let base = std::env::temp_dir().join(format!("nestread-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("sub/deep")).unwrap();
    std::fs::write(base.join("b.epub"), b"x").unwrap();
    std::fs::write(base.join("a.EPUB"), b"x").unwrap();
    std::fs::write(base.join("notes.txt"), b"x").unwrap();
    std::fs::write(base.join("sub/c.epub"), b"x").unwrap();
    std::fs::write(base.join("sub/deep/d.epub"), b"x").unwrap();
    std::fs::create_dir_all(base.join("empty")).unwrap();

    let path = base.to_string_lossy().into_owned();
    let root = scan_folder_recursive(&path, 0, 2);
    let names: Vec<&str> = root.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["a.EPUB", "b.epub", "sub"]);
    let sub = &root.children[2];
    assert_eq!(nestread_core::library::count_files(&root.children), 4);
    let _ = sub;

    let panel = build_library_panel_html(&root.children);
    assert!(panel.contains("__epub_open?path="));
    assert!(panel.contains("a.EPUB"));
    assert!(!panel.contains("empty"));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn toc_flatten_helper_shape() {
    // TocEntry is plain data; guard the struct shape used by preview code.
    let toc = vec![TocEntry { title: "T".into(), link: "x.xhtml".into(), children: vec![] }];
    assert_eq!(toc[0].title, "T");
}
