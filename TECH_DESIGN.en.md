[简体中文](TECH_DESIGN.md) | **English**

# NestRead — EPUB Reader Shared Technical Design

Version: 0.3.0 (dual implementation: `qt/` C++/Qt and `rust/` Rust + Slint)
Scope: behaviour spec, data model and acceptance baseline shared by both implementations; mechanics live in the subproject documents.

## Contents

- [1. Background and Goals](#1-background-and-goals)
- [2. Repository Layout and Build Matrix](#2-repository-layout-and-build-matrix)
- [3. Core Data Model](#3-core-data-model)
- [4. Book Opening Flow](#4-book-opening-flow)
- [5. Lazy Virtual Layer](#5-lazy-virtual-layer)
- [6. Text Encodings](#6-text-encodings)
- [7. Chapter Loading and Link Resolution](#7-chapter-loading-and-link-resolution)
- [8. Overlong-Chapter Pagination (Behavioural Requirements)](#8-overlong-chapter-pagination-behavioural-requirements)
- [9. Local HTTP Preview (Behavioural Spec)](#9-local-http-preview-behavioural-spec)
- [10. Settings and Persistence (Behavioural Spec)](#10-settings-and-persistence-behavioural-spec)
- [11. Acceptance Baseline (Shared)](#11-acceptance-baseline-shared)
- Appendix: Subproject Document Map

## 1. Background and Goals

NestRead is a lightweight EPUB reader with the same UI and behaviour on desktop and mobile, implemented twice (`qt/` and `rust/`) against this shared spec:

Goals: EPUB 2.0/3.0 body, TOC and internal links; no browser engine (native rich-text/layout rendering); no whole-chapter GPU textures (pagination, one screen at a time); no on-disk extraction (no cache-directory permissions on first open or mobile); parsing/measuring/scanning off the UI thread (except Wasm, where it runs inline); desktop keyboard/wheel (and drag-and-drop on Qt), large touch targets on narrow screens; a loopback-only HTTP preview service with identical endpoints and injected UI in both implementations.

Non-goals: a full HTML5/CSS layout engine, JavaScript, PDF/MOBI/AZW3 parsing.

Shared decisions: entry index + on-demand decompression + LRU storage; measured pagination rendering one screen; in-memory image channels; server-injected lightweight preview UI with 1s polling.

## 2. Repository Layout and Build Matrix

```text
.
├── qt/                    # C++/Qt 6 implementation (independent CMake subproject)
│   ├── CMakeLists.txt  main.cpp  epubreader.{hpp,cpp}  qml/
│   ├── android/        res.qrc   fonts/
│   ├── README.md       TECH_DESIGN.md (Qt mechanics)
├── rust/                  # Rust + Slint implementation (independent Cargo workspace)
│   ├── Cargo.toml      crates/nestread-core/  crates/nestread-app/
│   ├── web/            android/ (manifest + icons)  fonts/
│   ├── README.md       TECH_DESIGN.md (Rust mechanics)
├── CMakeLists.txt         # unified build entry: Qt subdirectory + Rust Cargo target
├── Makefile               # convenience wrappers (all / qt / rust / test)
├── docs/                  # shared screenshot assets
├── README.md              # repository overview (dual-implementation build matrix)
└── CHANGES.md             # shared changelog for both implementations
```

The Droid Sans Fallback font is copied into both `qt/fonts/` and `rust/fonts/` so each subproject builds independently even when extracted from the tree; there is no root `fonts/` anymore.

| Build mode | Command | Notes |
|---|---|---|
| Qt standalone | `cmake -S qt -B build/qt -DCMAKE_PREFIX_PATH=<Qt> && cmake --build build/qt` | Qt 6.5+ with `CorePrivate`, `Quick`, `Xml`, `Network`, `HttpServer`, `Concurrent` |
| Rust standalone | `cargo build --manifest-path rust/Cargo.toml` | Rust + system graphics libs; workspace root is `rust/`, artifacts under `rust/target/` |
| Unified (root CMake) | `cmake -S . -B build -DNESTREAD_BUILD_QT=ON -DNESTREAD_BUILD_RUST=ON && cmake --build build` | `-DNESTREAD_BUILD_QT=OFF` needs no Qt; `-DNESTREAD_BUILD_RUST=OFF` needs no cargo |
| Unified (Make) | `make all` (default Qt prefix `~/Qt/6.12.1/gcc_64`, override with `QT_PREFIX=`) | Runs both independent builds |

Platform matrix (current status in each subproject README):

| Platform | `qt/` | `rust/` |
|---|---|---|
| Linux / Windows / macOS | ✅ | ✅ |
| Android (arm64) | ✅ verified on a real device (Android 16) | ✅ verified on a real device (PHK110): launch, VIEW open, SAF file/folder pickers, turns, drawers, dark mode |
| WebAssembly | ✅ verified in headless Chrome | ⚠️ build/package/start verified; in-browser interaction pending a real-browser pass |
| iOS | unverified | unverified (structure only) |

## 3. Core Data Model

Parse results are plain data produced off the UI thread: `source` (path or in-memory bytes), `entries` (virtual path → zip entry), `title`, `version`, `spines` (keeping `linear="no"` for TOC reachability), recursive `toc` (`title/link/children`, links may carry `#fragment`), `tocRelDir`, `renditions` (+ selected index; duplicate titles disambiguated by OPF-path suffix), `htmlPaths` (XHTML/HTML manifest entries for preview MIME decisions). Applying a book rebuilds the spine index (last duplicate wins), the TOC model and chapter state atomically; byte/image caches clear on book switch.

Virtual paths are canonicalised everywhere (`/` separators, `.`/`..` folded with Qt `cleanPath` semantics for leading `../`, no leading `/`); hrefs are percent-decoded against the OPF/NCX/nav/chapter directory; `#fragment` splits off for anchor mapping.

Pagination results: one screen-high page content per page plus an anchor map (`id/name` → 0-based page, first placement wins). Neither implementation ever forms a whole-chapter texture.

## 4. Book Opening Flow

1. Existence check for plain paths (`content://` excepted); a failed parse never leaves half-applied book state.
2. Worker thread builds the zip entry index (skip symlinks; empty canonical paths excluded; duplicate canonical keys: last wins; directory placeholders indexed but read as empty).
3. `META-INF/container.xml` → all `rootfile`s (deduped, order preserved); every OPF's `dc:title` is read for the rendition list; the selected rendition's OPF is fully parsed (the only mandatory one).
4. OPF: first non-empty `dc:title` of `metadata` (fallback: file stem), manifest `id/href/properties/media-type` (id required, duplicate ids last-wins), spine order as written. Empty spine → refuse to open.
5. TOC: EPUB3 `nav` (preferring `epub:type` containing `toc`) first; NCX via `spine/@toc` as fallback (including when nav parses empty, which also overwrites `tocRelDir`). Missing TOC still opens the book successfully.

## 5. Lazy Virtual Layer

Index-only at parse time; decompress exactly the requested entry on demand; never write extracted files; lookups only through the canonical index (no zip-slip surface, no reads outside the container).

Cache budgets are independent per channel (not one global pool): member bytes 64 MiB, decoded images 64 MiB, plus task-scoped caches for measurement (Qt) / shared-engine caches (Rust). Oversize byte entries are served but not cached; decoded images are cached regardless. Caching decoded images (not just compressed bytes) is the big win for measurement-heavy chapters (151-image chapter: ~10.1s → ~1.6s on the Qt measurer).

## 6. Text Encodings

Decode by declaration before parsing: BOM > XML declaration > `<meta charset>` > `<meta content="…charset=…">` (first 1024 bytes only) > valid UTF-8 > windows-1252/GB18030 heuristic.

- Qt: UTF-8/16 plus GBK/Big5 via generated tables (per-byte resync on bad sequences); Shift-JIS/EUC-JP/EUC-KR declarations not decoded.
- Rust: full WHATWG decoding via `encoding_rs` (including Shift-JIS/EUC-JP/EUC-KR and GB18030); bad-byte resync follows encoding_rs and may differ from the old tables.

## 7. Chapter Loading and Link Resolution

Loading: canonicalise + index check → update chapter dir/index → read raw bytes → emit page → paginate in the background when viewport metrics are known (single-page fallback on Qt, wait-for-metrics on Rust).

Link candidates, in order: the path as-is; relative to the TOC document directory; relative to the current chapter directory (scheme URLs contribute only their decoded path). `#fragment` is tracked by the UI for anchor mapping; fragment-only links jump within the chapter via the existing anchor map, or reload the chapter when no map entry exists. No match is a silent no-op. Chapter switches clamp at both ends; crossing backwards lands on the new chapter's last page.

## 8. Overlong-Chapter Pagination (Behavioural Requirements)

- Render exactly one screen-height page at a time, whatever the chapter length.
- Greedy packing by real measurement at the viewport size; oversize units (long paragraphs, tables, lists, images) are re-split; images scale to the page; every page must measure ≤ page height after repair (single-line/single-image extremes may clip slightly — accepted in both implementations).
- Containers flatten recursively; block elements become units; footnote `<aside id>` anchors propagate to the first inner unit.
- Viewport changes (250 ms debounce) re-paginate; position restore priority: pending `#fragment` > jump-to-last > same-chapter proportional remap > first page.
- Known edges: external CSS is not executed by the native views (Qt RichText subset / Rust CSS subset); SVG/MathML/ruby limited; the browser preview renders with the browser engine and has none of these limits.

## 9. Local HTTP Preview (Behavioural Spec)

Loopback-only on an ephemeral port (disabled on WebAssembly); the port survives book switches; every response carries `Cache-Control: no-store`. `/` aliases the current spine page (with an injected `<base>`); other paths resolve through the canonical index (404 for missing/traversal). HTML detection: xhtml/html/htm suffix, manifest media type, or `<html` sniffing in the first 2048 bytes; HTML is served as `text/html; charset=utf-8` with the XML declaration stripped and injected style (image constraint, forced horizontal writing mode), a pure-CSS TOC sidebar (title-only stub spines are skipped straight to body content, dropping the fragment), a bottom toolbar (prev/next chapter, library panel, rendition panel, font scaling 50–200% persisted per origin), and a 1-second poll of `/__epub_version` that auto-refreshes on book switches. Special endpoints: `/__epub_version`, `/__epub_open?path=`, `/__epub_rendition?i=` (the latter two return an interstitial page seeded with the pre-action counter). Non-HTML entries use extension MIME with magic sniffing (JPEG/PNG/GIF/WebP) and an octet-stream fallback; zero-byte entries 404. The listener is loopback-only and the ephemeral port is not authentication — exposing it to a LAN would require a session token (not done).

## 10. Settings and Persistence (Behavioural Spec)

Mostly the same keys in both implementations (storage differs: Qt `QSettings` category `reader`; Rust JSON — see `rust/TECH_DESIGN.md`): `lastBook`, `lastFolder`, `positions` (path → chapter, ≤100 books), `pages` (path → page inside the chapter, Rust only, written together with `positions`, ≤100 books), `fontSize` (14–32, defaults 20 desktop / 17 mobile, step 2), `dark`, `renditionChoices` (path → rendition index, ≤100; absence prompts the picker for multi-rendition books). Startup order: CLI/open-with initial book > existing last book; library folder restored, with a desktop Downloads scan fallback (mobile never auto-scans). The Rust build also restores the saved page, applied after pagination and clamped to the actual page count.

## 11. Acceptance Baseline (Shared)

Corpus and expectations originate from the Qt implementation's test record (`qt/TECH_DESIGN.md` §16); the Rust implementation is re-verified against the same corpus:

| Scenario | Expectation |
|---|---|
| EPUB3 Chinese book | cover scales to page, every page ≤ page height after re-pagination |
| Large EPUB2 book (dozens of chapters) | all chapters paginate; longest chapter 100+ pages without stalling |
| Extension-less chapter book | fine in-app and in browser preview; 151-image chapters paginate in seconds with decoded-image caching |
| Title-stub split book | sidebar lands on body pages; footnote `<aside id>` in the anchor map |
| Synthetic multi-rendition book | picker by default, remembered choice auto-applies, browser switching works |
| Synthetic GBK/Big5 books | correct Chinese (Rust adds Shift-JIS/EUC corpus) |
| Browser preview | 200 + correct MIME at any depth, 404 for traversal/missing, same-port refresh on switch, `no-store` throughout |
| Storage | nothing extracted to disk besides tiny settings/font files |

## Appendix: Subproject Document Map

| Document | Contents |
|---|---|
| [`qt/TECH_DESIGN.md`](qt/TECH_DESIGN.md) | Qt mechanics: QTextDocument slicer, dual image channels, QML interaction, QtConcurrent generations, platform adaptations, full verification record |
| [`rust/TECH_DESIGN.md`](rust/TECH_DESIGN.md) | Rust mechanics: cosmic-text line packer + rasteriser, Slint state machine and gestures, tiny_http preview, platform matrix, this round's verification |
| [`qt/README.md`](qt/README.md) / [`rust/README.md`](rust/README.md) | Per-subproject build and platform notes (bilingual) |
| [`CHANGES.md`](CHANGES.md) | Shared changelog (entries tagged by implementation) |
| [`docs/PROCESS.en.md`](docs/PROCESS.en.md) | Development log: the 2026-12-16 rewrite and dual-implementation sync, issue by issue |
