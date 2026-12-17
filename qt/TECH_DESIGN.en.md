[简体中文](TECH_DESIGN.md) | **English**

# NestRead — EPUB Reader Technical Design

Version: 0.2.0
Applicable code: `main.cpp`, `epubreader.hpp/.cpp`, `qml/*.qml`, `CMakeLists.txt`
Development/verification environment: Qt 6.12.1, Linux x86_64; minimum declared dependency Qt 6.5


> **Subproject note**: this document describes the internals of the `qt/` subproject (C++/Qt 6). The behavioural spec shared by both implementations lives in the root [`TECH_DESIGN.md`](../TECH_DESIGN.md); the Rust implementation is designed in [`../rust/TECH_DESIGN.md`](../rust/TECH_DESIGN.md).

## Contents

- [1. Background and Goals](#1-background-and-goals)
- [2. Overall Architecture](#2-overall-architecture)
- [3. Core Data Model](#3-core-data-model)
- [4. Book Opening Flow](#4-book-opening-flow)
- [5. Lazy-Decompression Virtual Layer](#5-lazy-decompression-virtual-layer)
- [6. Chapter Loading and Link Resolution](#6-chapter-loading-and-link-resolution)
- [7. Overlong-Chapter Pagination](#7-overlong-chapter-pagination)
- [8. Dual-Channel Image Resources](#8-dual-channel-image-resources)
- [9. Local HTTP Preview](#9-local-http-preview)
- [10. QML Interaction and Persistence](#10-qml-interaction-and-persistence)
- [11. Threads, Generations and Lifecycle](#11-threads-generations-and-lifecycle)
- [12. Build and Platform Dependencies](#12-build-and-platform-dependencies)
- [13. Error Handling](#13-error-handling)
- [14. Performance and Memory Budgets](#14-performance-and-memory-budgets)
- [15. Known Limitations and Future Work](#15-known-limitations-and-future-work)
- [16. Verification Record](#16-verification-record)
- [Appendix: Interfaces to QML](#appendix-interfaces-to-qml)

## 1. Background and Goals

NestRead is a lightweight EPUB reader based on Qt Quick, with one codebase targeting desktop and mobile.

Design goals:

- Support EPUB 2.0 and EPUB 3.0 body text, TOCs and in-book links;
- No browser engine; body text is rendered by Qt `Text.RichText`;
- Avoid turning a whole chapter into one giant GPU texture; overlong chapters must paginate stably;
- ZIP entries are never decompressed to disk, so first open and mobile runs do not depend on a writable cache directory;
- Parsing, pagination measurement and library scans do not run on the UI thread;
- Desktop keeps keyboard, wheel and drag-and-drop; narrow screens get touch paging and adequately large touch targets.

Non-goals:

- No full HTML5/CSS layout engine, JavaScript, or interactive fixed-layout EPUB execution environment;
- No PDF, MOBI or AZW3 parsing;
- Multi-rendition books are selectable: the first `rootfile` is the default, switchable from an in-app dialog and the browser sidebar (see Sections 4 and 9);
- The desktop entry requires a local file path; Android `content://` sources (picker / Open-with) are first copied to a private cache and then treated as local files (see Section 12), with no resident byte-source abstraction. `file://` VIEW intents cannot be read directly under scoped storage and are out of scope.

### Key design decisions (summary)

| Topic | Choice | Rejected alternative | Rationale |
|---|---|---|---|
| Body rendering | Qt RichText (HTML4 subset) | WebEngine/WebView | Size, mobile performance and positioning; most EPUB body content is within the subset, and missing advanced layout matters little for plain-text reading |
| Book storage | Entry index + lazy decompression + LRU | On-disk extraction cache / whole book resident in memory | No disk-write permission or flash wear; a resident book risks mobile memory limits |
| Long-chapter pagination | C++ block measurement and slicing, QML renders one screen | Whole-chapter single texture + `y` offset paging | Exceeds GPU texture limits (blank pages) and wastes VRAM |
| Image serving | Dual channel: resource provider (measurement) + network interception (QML) | Extract images to a temp directory | The two document kinds load images via different paths; both channels can stay fully in memory |
| Browser preview | Server-injected lightweight UI (sidebar/toolbar/polling) | Standalone frontend SPA | Matches the single-binary, zero-frontend-build positioning; polling cost is controllable |

## 2. Overall Architecture

```text
┌──────────────────────────────────────────────────────────────┐
│ QML UI                                                       │
│ Main.qml / EPage.qml / ETreeView.qml / ChromeButton.qml …     │
│ Drawer, Dialog, Keys, Tap/Wheel, Settings                    │
└──────────────────────────────┬───────────────────────────────┘
                               │ properties / slots / signals
┌──────────────────────────────▼───────────────────────────────┐
│ EpubReader (QObject, GUI thread)                             │
│ - tocModel / epubModel                                       │
│ - openBook, loadPage*, forward/backward                      │
│ - startSlicing, setViewportMetrics                           │
│ - readEntry / hasEntry / imageResource                       │
│ - QHttpServer local preview                                  │
└───────────────┬───────────────────────────────┬──────────────┘
                │ QtConcurrent                  │ on-demand decompression
┌───────────────▼───────────────┐   ┌───────────▼──────────────┐
│ Worker threads                │   │ Virtual ZIP entry layer  │
│ parseBookFiles                │   │ entry index + on-demand  │
│ sliceChapterPages             │   │ decompression            │
│ scanFolderRecursive           │   │ QZipReader(fileData)     │
│                               │   │ LRU byte cache + images  │
└───────────────────────────────┘   └───────────┬──────────────┘
                                                │
                                        original .epub file

Image resources:
  QML Text ──► QQmlNetworkAccessManagerFactory intercepts epub:// ──► entry bytes
  C++ Text ──► QTextDocument ResourceProvider    intercepts epub:// ──► QImage
```

Main file responsibilities:

| File | Responsibility |
|---|---|
| `main.cpp` | App initialization, QML engine, context objects, command-line initial book, QML network access manager factory |
| `epubreader.hpp` | Properties/slots/signals exposed to QML, internal state and data structures |
| `epubreader.cpp` | ZIP indexing, EPUB metadata and TOC parsing, chapter loading, pagination slicing, library scan, HTTP service, image resource serving |
| `qml/Main.qml` | Window and page stack |
| `qml/EPage.qml` | Reading page, paging gestures, TOC/library drawers, dialogs, settings and reading position |
| `qml/ETreeView.qml` | Tree-list delegate and selection signal over `QStandardItemModel` |
| `qml/ChromeButton.qml` | Shared flat header/footer button style |
| `qml/ProgressSlider.qml` | Draggable whole-book progress slider for the footer |
| `res.qrc` | Packaging of QML and resource files; no `qt_add_qml_module` re-registration of the same QML |

## 3. Core Data Model

### 3.1 Book parsing result `ParsedBook`

Worker threads return plain data only and never touch QML models directly:

- `sourcePath`: original `.epub` path;
- `entries`: normalized virtual path → actual ZIP entry name;
- `title`, `version`;
- `spines`: list of spine virtual paths;
- `toc`: recursive `TocEntry{title, link, children}` tree;
- `tocRelDir`: directory of the nav/NCX file, used only for legacy relative-link compatibility.

The GUI thread commits all of this at once in `applyBook()`: rebuild `m_lookupIndex`, convert the TOC tree to a `QStandardItemModel`, set the current-book state and load the starting chapter. Entry-byte and decoded-image caches are cleared on book switch.

### 3.2 Virtual path normalization

Paths inside the ZIP and URL paths are unified as “virtual paths”:

- `/` separators;
- `.` and `..` collapsed with `QDir::cleanPath`;
- leading `/` stripped;
- EPUB references are percent-decoded first, then resolved relative to the OPF, NCX, nav or current chapter directory;
- in-chapter jumps first split off `#fragment`: only the file part locates the chapter, the fragment is handled separately by the pagination anchor map.

Internal convention: tree-node `Qt::ToolTipRole` holds the target link (role 3), display text lives in `Qt::DisplayRole`. This is the contract between `ETreeView` and the C++ models.

### 3.3 Slicing result

```text
SliceResult
├── pages:   QStringList        one screen-tall HTML fragment per page
└── anchors: QHash<id, pageIdx> fragment id/name → page index (0-based)
```

`SliceContext` is a read-only snapshot for a slicing task: source ZIP path, copy of the entry index, `epub://` base, virtual chapter directory, page width/height, font and a task-scoped image cache. Worker threads never read mutable `EpubReader` members.

## 4. Book Opening Flow

1. QML or the command line supplies a path; `openBook()` converts `file:` URLs to local paths via `localPath()` and first checks that a regular file exists.
2. `openBook()` increments the book generation counter on the GUI thread and calls `QtConcurrent::run(parseBookFiles)`.
3. `parseBookFiles()` opens the source ZIP and builds the entry index (skipping symlinks; empty normalized paths are not indexed).
4. `META-INF/container.xml` is read from memory, all `rootfile/@full-path` values are collected and each one's OPF `dc:title` is read as the rendition list; the first is the default (`openRendition(i)` re-parses a specific OPF by index), and full parsing runs only on the selected OPF.
5. From the OPF:
   - `dc:title` as the book title, falling back to the file name;
   - the manifest `id/href/properties`;
   - spine `itemref` order becomes `m_spines`; `linear="no"` entries are kept so TOC targets stay reachable;
   - EPUB3 locates the navigation document via the manifest entry whose `properties` contain `nav`;
   - EPUB2 locates the NCX via the manifest entry pointed to by `spine/@toc`; EPUB3 may also fall back to NCX when no usable nav exists.
6. The GUI thread checks the generation when the result arrives; stale results are discarded. Valid results go through `applyBook()`, rebuild the TOC model, set title and current chapter, emit `fileLoaded`, then load the requested chapter.

ZIP directory entries do not guarantee reliable type flags (some tools write `0755` instead of the Unix directory type bits). The in-memory virtual layer has no extracted-file conflicts; a directory with real children is judged by the existence of full virtual paths.

## 5. Lazy-Decompression Virtual Layer

### 5.1 Principles

- Only the central-directory index is built at parse time;
- Each on-demand read constructs a fresh `QZipReader(sourcePath)` and decompresses only the target entry, avoiding a shared mutable `QIODevice` across threads;
- No cache directory writes, no temporary images, no hundreds of small files;
- The original `.epub` remains the single copy on disk.

`readEntry(rel)` looks up the member LRU under `m_storeMutex`; on a miss it decompresses by entry name. Entries larger than the budget are returned directly and never cached. Byte and image caches are both cleared on book switch or clear-all.

### 5.2 Cache composition

| Cache | Location | Separate budget | Contents |
|---|---|---:|---|
| Member byte cache | GUI/HTTP/provider | 64 MiB | Decompressed entry bytes |
| Member image cache | `imageResource()` | 64 MiB | Decoded `QImage` |
| Slice byte cache | Single slicing task | 64 MiB | Entries reused during measurement |
| Slice image cache | Single slicing task | 64 MiB | Images reused during measurement |

Each is an independent budget, so the theoretical peak is not a strict global cap; the actual peak depends on the current chapter and image sizes. The design prioritizes current-chapter measurement and display speed; a shared global budget pool can replace it later if strict memory control is needed. Task-scoped caches live via `shared_ptr` with the task and are released by the worker object when the task finishes.

Images must cache decoded results, not just compressed bytes: pagination measurement repeatedly creates `QTextDocument`s for units, whole pages and repair passes. On a measured 151-image chapter, caching decoded images alone cut single-chapter slicing from ~10.1s to ~1.6s.

### 5.3 Security boundary

The virtual layer writes no files, so the classic zip-slip on-disk path problem does not arise. All external paths are still normalized first:

- spine, TOC and chapter links can only hit through the entry index;
- HTTP paths must exist in the index after normalization;
- missing paths return 404 and never read anything outside the ZIP.

### 5.4 Platform trade-offs

The virtual layer uses only Qt APIs (ZIP, images, network replies, HTTP service), with no platform-specific mounts or temp-file schemes:

- Linux could use tmpfs, but Android without root cannot mount;
- Windows RAM disks usually depend on drivers;
- macOS ramdisks need dedicated system tools;
- On iOS/Android the main risk is not disk permission but the app memory limit and flash writes.

Hence “index + lazy decompression + LRU” instead of a true in-memory filesystem or a fully resident book. A resident illustrated book can reach hundreds of MiB and risks being killed by the OS on mobile.

## 6. Chapter Loading and Link Resolution

`loadPage(rel)` proceeds in this order:

1. Normalize the virtual path and check with `hasEntry()`;
2. Update the current relative directory and chapter index;
3. Set `baseUrl = epub:///<chapter directory>/`;
4. Read the chapter's raw bytes from the virtual layer as the chapter HTML (no external styles are injected anymore; in-app RichText does not execute external CSS);
5. Emit the compatibility signal `pageLoaded(html, baseUrl, rel)`;
6. With viewport metrics known, start background slicing; otherwise first emit a single-page fallback result and re-slice once metrics arrive.

Browser preview and the in-app view use the same raw chapter bytes; only for HTTP HTML responses does `previewHtml()` inline a minimal style (`img{max-width:100%;height:auto}`) to prevent image overflow — the book's own stylesheets remain the primary layout source. Byte-level insertion (before `</head>`, after `<head...>`, before `<body`) avoids DOM round-trips corrupting namespaces, SVG and doctype raw bytes.

`loadPageByLink()` supports:

| Input form | Resolution |
|---|---|
| `epub:///...`, `file:///...`, HTTP(S) URL | Take the URL path and normalize |
| Relative `href` | Try book root, then the TOC document directory, then the current chapter directory, in order |
| With `#fragment` | The file part locates the chapter; the fragment goes to QML's pending anchor |
| Fragment only `#id` | Same-chapter jump: QML first checks the existing anchor map and flips in place; without a mapping, C++ reloads the current chapter and consumes the pending anchor in `pagesReady` |

Chapter switches clamp at both ends instead of wrapping. QML requests the previous/next chapter only when the visual page reaches the first/last page; after the previous chapter loads, `jumpToLast` lands on its last page.

## 7. Overlong-Chapter Pagination

### 7.1 Problem

The early approach put the whole chapter into one `Text` as tall as `contentHeight` and showed the current page via a negative `y` offset. Texture height grows without bound with chapter length, hits GPU maximum texture size limits, and can consume huge VRAM on mobile.

The current QML assigns exactly one page fragment to a `Text` as tall as the container. However long the chapter, the in-app text texture being rendered is about one screen tall.

### 7.2 Slicing algorithm

Entry point: `sliceChapterPages(htmlBytes, ctx)`:

1. Parse the chapter with DOM and locate `body`;
2. Collect pagination units from top-level nodes: container elements are flattened recursively, block elements each form a unit, inline nodes merge, invisible elements such as script/style are skipped;
3. Record every `id/name` inside each unit as the anchor list (block units collect descendant anchors; inline units collect inline-node anchors; a container's own `id`, e.g. `<aside epub:type="footnote" id="...">`, propagates to its first child unit);
4. Measure each unit's height with a temporary `QTextDocument` at the same page width and font as the body text;
5. Greedily pack pages in unit order with a limit of `pageH - 2`;
6. Units exceeding one page are handled separately:
   - ordinary long paragraphs/quotes: split by text-line ranges, measured with temporary documents piece by piece;
   - tables: grouped by `<tr>`, then re-wrapped in `<table>`;
   - ordered/unordered/definition lists: grouped by list item;
   - images: scaled by page width/height in the final page HTML first;
7. Re-measure each assembled page against its final HTML; if still over the limit and the page holds more than one unit, move the last unit to the next page and repeat until within limits; for single-unit pages (typically tall cover images, whose line-box height exceeds the image itself) iteratively shrink the image height budget by the measured overflow until within limits;
8. Produce image-scaling results for all pages, then write the anchor map from the final unit ownership.

When DOM parsing fails or no usable units exist, fall back to whole-chapter line splitting with `QTextDocument`; if that still fails, fall back to a single whole-chapter page.

### 7.3 Viewport metrics and re-pagination

QML calls `setViewportMetrics(width-2*pad, height, fontPx)` debounced by 250 ms after container size or font changes. Unchanged C++ metrics return immediately; changed metrics increment the slice generation and re-slice the current chapter. Stale results are discarded by generation check.

When QML receives a new page list, position is restored by priority:

1. Pending `#fragment`: look up the anchor map;
2. `jumpToLast`: returning from the previous chapter lands on the last page;
3. Same chapter re-sliced: map by old page-number fraction;
4. New chapter: start at page 1.

Font measurement assumes QML and the slicer use the same family at different pixel sizes. The measurement font is `QGuiApplication::font()` with pixel size set; if a custom body font is ever introduced, the same font must be passed into the slicing task.

### 7.4 Known edges

- Unit-height sums vs. merged layout can drift by a few pixels to a line; the repair loop in 7.2 step 7 converges it;
- The line-splitting cursor must clamp to `characterCount() - 1`: the last block's `position + length` equals `characterCount()` itself, and passing that to `QTextCursor::setPosition` warns and empties the selection (losing the trailing line group);
- Extreme units such as a single row of a huge table or a single huge inline image may still slightly exceed one screen; a small amount of bottom clipping on that page is currently accepted;
- External CSS does not execute in RichText, so page height follows RichText's actual layout;
- HTML5 content such as SVG, MathML and `<ruby>` remains subject to RichText subset limits.

## 8. Dual-Channel Image Resources

The same chapter may be consumed by three kinds of documents: QML `Text`, pagination-measuring `QTextDocument`s, and browser pages. Their resource paths differ and must be handled separately.

### 8.1 C++ document channel

The default resource provider of `QTextDocument` is installed once in the constructor:

- Non-`epub` schemes delegate to the provider saved before installation;
- The `epub` scheme forwards to the active `EpubReader::imageResource()`;
- The active pointer is set at construction and cleared at destruction; the app currently has exactly one long-lived reader;
- Slicing measurement documents use a document-level provider and a task snapshot, avoiding reads of the new book's entries during a book switch.

`imageResource()` checks the decoded-image LRU first and only decompresses/decodes via the member byte cache on a miss.

### 8.2 QML Text channel

`QQuickText` inline images do not go through ordinary `QTextDocument` file paths; they create `QQuickPixmap` tasks through the QQmlEngine's `QNetworkAccessManager`. `main.cpp` therefore installs `EpubNetworkFactory`:

- `epub://` requests take bytes from the virtual layer via `EpubReader::dataForUrl()`;
- Successful replies are in-memory `QNetworkReply`s;
- Missing or undecodable content must also “succeed” with a 1×1 transparent PNG.

The last constraint comes from a real Qt 6.12 defect: QML also routes stylesheet `<link>` resources through the pixmap loader, and once a pixmap task ends with a decode error, the re-entrant path in `QQuickText::resourceRequestFinished()` accesses the deleted task and crashes. Turning every `epub://` request into a successful image reply on the app side avoids that broken completion path. Do not change this “successful reply” into a network-error return without regressing it on the target Qt version first.

## 9. Local HTTP Preview

- `QTcpServer` binds only `LocalHost` on a random port; `QHttpServer::bind()` takes over and forms `serverUrl`;
- `/` is handled by an explicit route, all other paths at any depth fall through `setMissingHandler` — no route enumeration by directory depth;
- The empty path returns the current spine page;
- XHTML/HTML gets a minimal image-constraint style inlined by `previewHtml()` before returning; no synthetic CSS file is served anymore;
- The root path `/` aliases the current spine page, but browsers would resolve its relative links against the server root, so that page additionally gets `<base href="/<chapter directory>/">` injected; pages served at their real ZIP path get no base injection, and native relative resolution plus fragment jumps (including same-page footnote anchors) are then correct;
- Every page gets a TOC sidebar injected (`buildTocSidebarHtmlForBook()` builds it on the parse thread from the parsed data and caches it in `ParsedBook` — stub detection reads spine entries and no longer runs on the GUI thread): an `<input type=checkbox>` + label button + `<aside>` sibling structure drives pure-CSS expand/collapse with no JavaScript while keeping XHTML well-formed; links are absolute service paths (encoded per segment) straight to chapters/fragments. Some books split every chapter into a title-only spine page plus a body page; sidebar links then automatically skip title-only pages (body text ≤ 80 characters and no images) to the first following body page (discarding the original fragment when skipped);
- Switching books does not rebind the port; the root URL stays valid for the whole process lifetime; every response carries `Cache-Control: no-store` so the browser never caches one book's content at another book's paths. An inline script polls `/__epub_version` every second (a counter incremented on each successful book apply) and `location.replace("/")`s to the new book's current chapter on change; the script deliberately contains no `<` or `&` to stay XHTML-well-formed without CDATA. It is seeded with the server-rendered current counter to avoid the race where a switch completes before the first poll and overwrites the baseline;
- With multiple renditions, the sidebar top shows the version switcher (current version bold, others linking to `/__epub_rendition?i=N` with the same “opening” page + polling refresh as the library-open endpoint), and the bottom toolbar has a “Version” button opening the version panel (sharing the same endpoint); identical titles are distinguished by OPF path suffix (e.g. `EPUB/package` / `EPUB/package-braille`). The in-app “remember last version” auto-apply runs only once per book opening and never overrides a browser-initiated switch;
- Every page's bottom toolbar has previous/next chapter (absolute links computed from the current page's spine position, disabled at the ends), plus library and font buttons. The library is a right-side floating panel (list from the in-app library model); clicking an entry opens it via `/__epub_open?path=...` and the polling refresh follows; the font panel scales the root font size (50%–200%, persisted in `localStorage`, em-based layouts follow, fixed-pt sizes do not);
- HTML pages are explicitly served as `text/html; charset=utf-8` with the leading XML declaration stripped (`application/xhtml+xml` makes some browsers download instead of render); page detection does not rely on the suffix alone: it also combines the manifest media-type set (`application/xhtml+xml`/`text/html` — chapter entries may lack a `.xhtml` extension) with content sniffing (a leading `<html`), and non-page entries with unknown MIME fall back to magic-number sniffing of common image formats; the no-cache headers are applied uniformly inside `servePath()` because responses from the missing handler bypass after-request handlers;
- Preview is forced horizontal to match in-app RichText: an inline `html{-epub-writing-mode:horizontal-tb !important;writing-mode:horizontal-tb !important}` overrides vertical-writing declarations in book styles (e.g. Japanese books importing both horizontal.css and vertical.css would otherwise render vertically in `-epub-`-prefix-aware browsers);
- Other entries get their MIME from `QMimeDatabase` by extension;
- Request paths are normalized and looked up in the index; misses uniformly return 404.

Security boundary: listening is loopback-only, but a random port is not authentication. Other local processes on the same host can also reach it while the service runs; a per-launch random session token should be added if stronger isolation is ever needed.

## 10. QML Interaction and Persistence

### 10.1 Page structure

- `Main.qml` hosts a single reading page in a `StackView`; the former window status strip is gone and the book title, busy indicator, clock and server entry point now live in the `EPage.qml` footer;
- `EPage.qml` contains the body area, TOC drawer, library drawer, file/folder pickers, About and error dialogs, and the busy overlay;
- `ETreeView.qml` handles expand indicators, whole-row selection and desktop hover signals; row clicks toggle expansion only in the indicator area and select + emit `itemSelected(display, path)` elsewhere; rows are flat with a rounded hover/selection fill instead of zebra stripes and borders;
- `ChromeButton.qml` is the shared flat header/footer button (rounded hover/pressed fill, no pill).
- Header and footer can be hidden: a centre-band tap toggles them, and on desktop a 1 s idle poll hides them after 5 s without activity; pointer movement over the page or the reserved bands restores them. Both live in fixed-height `Item`s, so hiding only changes their background/content and never the reading viewport (no re-pagination). Body text is capped at a 920 px measure and centred (padding 14 compact / 40 desktop). The layout follows Foliate: TOC on the header's left, the book title centred, a busy slot / day-night / menu on the right; the footer is just `‹`, a draggable progress slider (chapter/page location above it; while dragging it chases the finger every 150 ms — page flips inside a chapter, `loadPageByIndex` plus a slide-in across chapters, with the busy overlay hidden — and releasing lands on `floor(progress × chapters)`) and `›`. The menu holds library, browser preview, fullscreen, rendition, font size and about; the old footer buttons, clock and the `Main.qml` status strip are gone.

### 10.2 Responsive strategy

- Compact mode threshold: window width `<= 640`;
- Compact mode uses smaller page margins, taller touch rows (44px) and 48px buttons;
- Desktop shows full header/footer bars; in compact mode a center tap toggles the toolbars;
- Left/right 28% tap zones turn pages; the wheel is throttled at 180 ms to avoid crossing multiple pages per scroll;
- In-chapter paging has a 3D leaf-flip animation: the outgoing page rotates in `flipLayer` around its content-side edge with `Rotation(axis=(0,1,0))` (next page flips from the right edge leftward, previous page from the left edge rightward), while the target page underneath switches immediately; in the second half of the rotation the mirrored back face sits outside the container and is clipped away, plus an angle-driven shade overlay. The flip is interruptible: another page-turn request finishes it instantly and starts the next one (fast repeated paging works), 300 ms `InOutQuad`; cross-chapter switches have no flip animation. Re-pagination (`pagesReady`) ends any in-flight flip immediately;
- Early infinite color/opacity animations were removed to avoid constant redraws on mobile.

### 10.3 `QSettings`

Settings category `reader`, storing:

| Key | Meaning |
|---|---|
| `lastBook` | Path of the last opened book |
| `lastFolder` | Last library folder |
| `positions` | JSON string: book path → chapter index, at most 100 books |
| `fontSize` | 14–32 px |
| `dark` | Dark background toggle |
| `renditionChoices` | JSON string: book path → rendition index (at most 100 books); with no record, opening a multi-rendition book pops the version picker |

Startup order: command-line initial book first, otherwise the last book if it still exists locally; the library folder is restored at the same time, falling back to scanning the system Downloads directory when absent. Chapter position is saved on `currentChapterChanged`. (On Android there is no default folder to scan; see below.)

## 11. Threads, Generations and Lifecycle

| Work | Thread | Invalidation control |
|---|---|---|
| Book parsing | `QtConcurrent` | `m_bookGeneration` |
| Chapter slicing | `QtConcurrent` | `m_sliceGeneration` |
| Library scan | `QtConcurrent` | `m_folderGeneration` |
| Model building, chapter reading | GUI | One-shot result commit |
| HTTP requests | GUI event loop | Index and cache mutex protection |
| Image provider | GUI and slicing worker threads | Virtual-layer mutex, snapshot index |

The three generation counters are independent. On rapid consecutive book switches or viewport-metric changes, old tasks may finish computing, but their results never overwrite new state.

`busy` is derived from three in-flight flags (`m_parseBusy`/`m_sliceBusy`/`m_folderBusy`) via `refreshBusy()`; each job clears only its own flag on current-generation completion. The old single-flag scheme (with its “only clear when no book was ever parsed” rule in the folder-completion path) could leave the busy overlay stuck forever after changing the library folder with a book open — fixed (the Rust implementation uses the same three-flag model).

The global default resource provider reaches the current book through the active-reader pointer. The slicing path does not depend on the active reader but uses a task snapshot, so stale slicing cannot misread a new book's entries at the data level; its result is still discarded by the generation check.

## 12. Build and Platform Dependencies

CMake dependencies: `Core`, `CorePrivate`, `Quick`, `Xml`, `Network`, `HttpServer`, `Concurrent`.

- `CorePrivate` is included only because the public API has no ZIP reader; `<QtCore/private/qzipreader_p.h>` is required — currently the largest Qt-version coupling point;
- QML loads from `res.qrc` as `qrc:/qml/...` with no extra QML module generation;
- Windows/macOS set GUI/Bundle properties;
- Android (deployment settings are generated only under `ANDROID`; package name, SDK versions, permissions and icon are pinned by `QT_ANDROID_*` target properties in `CMakeLists.txt` so they do not drift with locally installed SDK platforms; the manifest and icons live in the `android/` package template directory, including the EPUB VIEW “Open with” filters; verified on a real Android 16 arm64 device — details in the Android bullets below):
- iOS is unverified; confirm the target Qt kit provides CorePrivate headers and libraries before use;
- WebAssembly (`CMAKE_SYSTEM_NAME=Emscripten`) adaptations and limits:
  - **Fonts**: the Wasm font database contains only Qt's bundled DejaVu Sans/Mono (the local font API is Chromium-only and permission-gated), so Chinese rendered entirely as tofu boxes. For that target only, the build embeds `fonts/fonts.qrc` (Droid Sans Fallback, Apache-2.0; see `fonts/DroidSansFallbackFull-NOTICE.txt`), and `main.cpp` registers it via `QFontDatabase::addApplicationFont` on that platform and appends it to the application font families;
  - **File sources**: `weblocalfile:` blobs handed out by the file dialog/drag-and-drop cannot be reopened by path from worker threads (`QWasmFileEngine` construction hits an emval assertion `invalid handle: N` in `qstdweb::File::size()` and exits the whole app). On Wasm, `startParse()` reads the whole book once on the GUI thread, after which parsing, lazy decompression and image serving all use an in-memory ZIP (`ParsedBook::sourceData`); `QFileInfo` no longer touches that path either;
  - **Threads**: on Wasm, parsing, slicing and library scans all run synchronously on the GUI thread (no QtConcurrent) to keep worker threads away from blobs/GUI fonts, at the cost of brief UI stalls while slicing huge chapters; desktop/Android still use worker threads;
  - **Asyncify**: reading a blob needs the calling thread to block on a JS promise (JSPI or Asyncify 1). The common `wasm_multithread` kit ships with `wasm-jspi` disabled, so `CMakeLists.txt` explicitly adds `-s ASYNCIFY -Os` link options for Emscripten targets;
  - **Preview service**: browsers cannot listen on TCP/WebSocket ports, so `QHttpServer` is never constructed on Wasm (`m_httpServer` stays null) and `QTcpServer::listen()` is never attempted;
  - **Encodings**: chapters and OPF/nav/NCX are decoded by XML declaration/meta charset (`decodeChapterText()`) before DOM parsing, because `QDomDocument`'s byte-stream reader honors only UTF-8/16 and no-ICU Qt builds have no GB18030/Big5 converter; GBK/Big5 use the generated mapping tables in `legacycodec_tables.h`; Shift-JIS/EUC-JP/EUC-KR are not implemented yet;
  - **Deployment**: the multithread kit runtime needs `SharedArrayBuffer` before any app code runs, so static servers must send COOP/COEP headers or the page hangs at Loading (a kit-level requirement, unrelated to app code); the singlethread kit has no such requirement.
- Android adaptations and limits:
  - **Build (CLI)**: JDK 17 is mandatory (this machine's system Java is 8, which fails Gradle); the Qt toolchain locates the NDK toolchain via `ANDROID_NDK_ROOT` (passing `ANDROID_NDK` instead falls back to the host compiler, producing the wrong target type and failing deployment-settings generation with “not a valid android executable target”); `QT_HOST_PATH` (desktop kit), `QT_ANDROID_ABIS` and `QT_USE_TARGET_ANDROID_BUILD_DIR=ON` are also required. Full commands: see README;
  - **Window and insets**: `Main.qml` uses full-screen size on mobile platforms (the old 80%×85% size was honored as a freeform window on Android 16, leaving ~283dp logical width and overflowing the compact footer); `SafeArea.margins` keeps header/footer clear of the status and gesture bars; `main.cpp` pins the light `ColorScheme` on Android so Qt applies the dark status-icon appearance hint (the in-app dark mode only restyles the reading page) and the Material control colors stay consistent. The system-bar theme is additionally declared in `android/res/values/styles.xml` (`windowLightStatusBar`);
  - **Compact layout**: footer buttons are all `flat` with capped widths (non-flat Material buttons inside a ToolBar drew a light pill with white foreground text — nearly unreadable); header dark-mode/fullscreen buttons use text labels “夜间/日间”/“全屏” (`☾/⛶` have no glyphs in Android's default font and rendered as tofu), and the fullscreen button is hidden on mobile; mobile default font size is 17px;
  - **Bar heights**: mobile header 46dp, footer 48dp (plus safe-area insets), desktop header 46dp, footer 44dp; the former `Main.qml` 32dp status strip is removed. All below Material's default toolbar heights;
  - **Swipe paging**: a `DragHandler` (`CanTakeOverFromAnything`, taking over from the TapHandler past the style drag threshold) on the body text accumulates `translation` deltas — note `translation` is already reset to zero by the time the release-side `activeChanged(false)` handler runs, so the accumulated deltas must be used (verified): horizontal displacement ≥ max(48dp, 12% of page width) with horizontal dominance flips next (swipe left) / previous (swipe right); vertical swipes do not flip;
  - **Back key**: Android Back arrives at `Page.Keys` as Escape/Backspace and closes layers in order — dialogs → drawers → flip animation → hidden chrome — passing through to exit only at the top level (previously it closed the window immediately, even with a drawer open);
  - **File sources (SAF)**: under scoped storage there is no permission to scan `/sdcard/Download` by path, so the library goes through system-picker grants: folder selection takes the tree URI from `selectedFolder` (earlier code used `currentFolder`, which on Android always stayed at the initial app-private directory, so selecting Download still scanned nothing), and `QDir` enumerates the tree URI through Qt's content engine to document URIs; single files and folder entries alike are used via `content://`;
  - **Content copy cache**: `content://` books are copied once on the parse worker thread into the private `files/books/` cache (fingerprint: URI + size + mtime; most recent 3 kept) and then lazy-decompressed as local files, avoiding reopening the provider stream per entry, concurrent-open stalls and grant expiry. Qt's file engine only understands DocumentsProvider-form URIs; OEM file managers' own providers (e.g. ColorOS `content://com.coloros.filemanager/root/...`) require the JNI `ContentResolver.openInputStream` copy fallback (`copyContentUriViaResolver`);
  - **Open with (VIEW)**: the manifest registers both `application/epub+zip` and octet-stream-with-`.epub`-suffix filters; on cold start `main.cpp` reads the Activity's VIEW intent data URI via JNI as the initial book. QtActivity does not forward `onNewIntent`, so re-invoking via Open-with while the app is already running does not switch books (known limitation, unhandled);
  - **Permissions**: only INTERNET is declared by the app (Qt modules still add `WRITE_EXTERNAL_STORAGE` by default, a no-op on Android 10+); no storage permission is requested — everything relies on per-file/per-tree SAF grants;
  - **Local preview**: same loopback-only service as desktop; the phone's browser can open it, and the status-bar tap works on mobile too.

Recommended desktop build:

```bash
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build -j
./build/appnestread [path/to/book.epub]
```

## 13. Error Handling

| Situation | Behavior |
|---|---|
| Source file missing | `errorOccurred`, no parsing started |
| Unreadable ZIP | Worker returns an error, GUI shows a dialog |
| Missing `container.xml`, `rootfile` or OPF | Returns the specific missing-item error |
| Empty spine | Refuses to open and reports an error |
| Chapter entry missing | `errorOccurred`, no page result emitted |
| Malformed XHTML | Slicing falls back to whole-chapter line splitting |
| Missing/undecodable image | C++ document gets an empty resource; QML channel gets a 1×1 transparent image, the task does not fail |
| HTTP path not in index | 404 |
| Rapid book switch / window change | Stale-generation results are discarded |

All user-facing failure paths try to avoid leaving half-applied current-book state; a failed parse never calls `applyBook()`.

## 14. Performance and Memory Budgets

- Opening a book reads only the central directory and a few metadata files; cost tracks entry count, not total decompressed size;
- Opening a chapter decompresses only that chapter and the images gradually used;
- After pagination measurement produces the page list, QML no longer lays out the whole chapter;
- The decoded-image cache is the key optimization, avoiding repeated decoding per measurement document;
- Cache budgets: member bytes 64 MiB, member images 64 MiB, per-slice bytes 64 MiB, per-slice images 64 MiB. Images are accounted by `QImage::sizeInBytes()`, entries by decompressed bytes;
- Oversized single entries skip the member byte cache but can still be read and returned individually.

The caches are not a unified budget pool: the same image may live in both the member and slice caches, and reopening/rotating/font changes can briefly duplicate memory. Normal reading renders one screen, and chapter HTML no longer forms a whole-chapter texture either.

## 15. Known Limitations and Future Work

1. **RichText subset**: the current Qt `QTextDocument` parser has no `<svg>`, MathML, CSS selectors, flex/grid/float, etc. To extend it, translate before feeding RichText: downgrade semantic tags, rasterize SVG, inline a limited CSS subset; full fidelity would need WebEngine, a different product trade-off.
2. **Local-path sources**: the virtual layer reopens the ZIP by source path repeatedly. Android `content://` books are copied whole into a private cache on open (see Section 12) with bounded memory complexity (most recent 3 kept); other byte sources (e.g. iOS) likewise need landing on disk at open time or a “path or read-only bytes” abstraction for `SliceContext`/book sources, to avoid holding whole books in memory.
3. **Global memory budget**: member and slice caches could become a shared budget pool to avoid duplicate occupancy across levels.
4. **CorePrivate**: consider a vendored ZIP reader or a home-grown central-directory parser to reduce private-API coupling; must handle directory entries, symlinks, UTF-8 file names and corrupt ZIPs.
5. **Mobile builds**: Android build/run is verified on a real device, but signed Release APK/AAB and multi-ABI builds (currently arm64-v8a only) are unverified; physical-rotation landscape was not triggered via adb (ColorOS ignores `user_rotation`), landscape uses the same resize→re-pagination path as font-size changes (verified); iOS still needs CorePrivate and sandbox file-picker verification;
6. **Wasm leftovers**: the folder picker has no directory-selection implementation on Wasm (the library can only be fed via single-file opens); chapter slicing runs synchronously on the main thread, so large books can visibly stall; Shift-JIS/EUC-JP/EUC-KR chapters are not decoded yet (unaffected when Japanese/Korean EPUBs are UTF-8, as is common); the fullscreen button glyph (⛶) is missing from the bundled font and only renders with desktop system fonts.
7. **Prefetching**: prefetch only adjacent chapters' page lists or images; never pre-decompress whole books.
8. **HTTP authentication**: exposing the local preview beyond the trusted LAN requires a token and a re-evaluation of the listen address; loopback-only by default.

## 16. Verification Record

Builds and static checks:

- Fresh Release build and the repo's Qt Creator Debug build both pass on Qt 6.12.1;
- `qmllint` reports no errors; contextual property `backEnd` and TreeView delegate static types have known hints.

Pagination and links (600×800, 20px viewport; every page of every sliced chapter measured):

| Book | Result |
|---|---|
| EPUB3 Chinese book (16 chapters) | Cover measured at full height 1448 via the image channel, 792 after per-page scaling; still within page height after re-pagination to 360×640/24px |
| EPUB2 large book (74 chapters) | All chapters sliced, max 164 pages, every page measured ≤797px; total scan ~4.3s |
| EPUB3 technical book (22 chapters) | All chapters sliced, max 22 pages, anchor mapping normal |
| EPUB2 book with extensionless chapters (46 chapters) | Normal in browser and in-app (see browser item below); the 151-image single chapter dropped from ~10.1s to ~1.6s after the decoded-image cache optimization |
| Title-page-split book (36 chapters) | Max page height 798px after fixing single-unit cover-image line-box overflow; footnote `<aside id>` enters the anchor map |

Browser preview (real Chrome rendering + HTTP request checks):

- Root path and XHTML/CSS/images at arbitrary depth all return 200 with correct MIME; HTML served as `text/html` (fixed `application/xhtml+xml` making some browsers download the page); traversal and missing paths 404;
- The TOC sidebar expands, followed links all return 200; this book class's “title-only pages” auto-skip straight to body pages in the sidebar (see Section 9);
- Previous/next-chapter navigation, the font panel zoom (50%–200%, persisted), and library-panel book switching with auto-refresh all pass by clicking in real Chrome;
- Same-port book switching: version endpoint increments, root content updates, old-book-only paths 404, new-book paths 200, responses carry `no-store`;
- Multi-rendition synthetic book (two rootfiles, EPUB3 edition A + EPUB2 edition B): the in-app auto picker appears, `openRendition(1)` switches title/body markers correctly; the browser sidebar version links switch the root page content via the endpoint; single-rendition books show no version area and no regression;
- All spine entries of the extensionless-chapter book return `text/html` with the sidebar when requested in the browser;
- The `epub://` image-error task regression that crashed Qt is re-verified fixed, with no crash.

Storage and startup:

- After clearing the cache directory, running produces only QML bytecode cache under `~/.cache/nestwhile`, no extracted-book directory;
- Multiple books start GUI-offscreen and survive, with no QML image errors or out-of-bounds cursor warnings in the log.

WebAssembly (Qt 6.12.1 `wasm_multithread` kit, headless Chrome, static server with COOP/COEP headers):

- Pre-fix reproduction: UI and body Chinese all tofu boxes (DejaVu only); opening a book via the file picker reliably exited with `Qt for WebAssembly: appnestread Application exit (Assertion failed: invalid handle: 226)`, stack: worker thread → `QWasmFileEngine` constructor → `qstdweb::File::size()`;
- Post-fix: UI and body Chinese render correctly; synthetic UTF-8, GBK and Big5 books all display correctly; a 3.9 MiB real EPUB's cover image, paging to the last page (4/4) and TOC-drawer navigation all work, no crash;
- Without COOP/COEP headers the app hangs at Loading before any app code runs because `SharedArrayBuffer` is unavailable (a kit-level requirement, noted in README);
- Desktop Debug build and offscreen runs show no regression, and the desktop preview server still works (no `QHttpServer` is constructed on Wasm).

Android (Qt 6.12.1 `android_arm64_v8a` kit + NDK 29 + JDK 17, PHK110/Android 16 real device, arm64):

- A from-scratch CLI configure+build succeeds (five pitfalls located along the way: `ANDROID_NDK_ROOT`, `QT_HOST_PATH`, `QT_ANDROID_ABIS`, `QT_USE_TARGET_ANDROID_BUILD_DIR`, JDK 17 — see Section 12); the old package name `org.qtproject.example.appnestread` is replaced by `com.nestwhile.nestread` (data does not migrate);
- Pre-fix reproduction: 990×2355 non-fullscreen window, footer overflow (A+ off-screen; ‹/› white text on a light pill invisible), tofu dark-toggle glyph, Back exiting the app with a drawer open, permanently empty library (default scan of the app-private Download dir plus the `currentFolder` folder-picker bug);
- Post-fix: fullscreen launch with readable dark status icons; selecting the Download folder (tree URI) lists all 30+ real books; tapping a book opens it through the copy cache (cache file visible under `files/books/`, `lastBook` is the cache path, restored on relaunch); single-file opening via the system picker works;
- Selecting the GBK test book in the file manager and “Open with” cold-starts NestRead and displays it correctly (the ColorOS provider URI goes through the JNI copy fallback; adb shell cannot grant that URI, so this was verified through the file manager's real flow);
- Edge-tap paging, center-tap chrome hide/show, A−/A+ font resizing with position-preserving re-pagination, and the night-mode toggle all work; Back first closes the drawer, a second press exits;
- Not covered: physical-rotation landscape (cannot be triggered via adb; ColorOS ignores `user_rotation`), signed Release packages, multi-ABI builds.

Swipe paging and bar heights (measured in Wasm headless Chrome and on an Android 16 real device in portrait and landscape): swipe left → next page, swipe right → previous, vertical swipes never flip, tap zones still work; mobile bar heights slimmed (desktop/Wasm non-mobile unchanged). `DragHandler` must accumulate `translation` deltas — `translation` is already reset to zero at release, and the first version reading it directly never flipped; fixed and verified.

About dialog (one shared QML across all three platforms; verified by screenshot on desktop offscreen at 640×510, Wasm at 1100×800 / 500×700 / 800×360, and an Android 16 real device in portrait and landscape):

- The old `ScrollView + TextEdit(width: parent.width)` bound the editor width to the scroll area's content item (the longest unwrapped line), clipping horizontally on all platforms; under Android Material in landscape the dialog was sized from `Page` height (~200dp after header/footer), leaving zero content height after title/footer/padding — a blank dialog;
- Now `Flickable + Text`: text width = viewport width − 12dp (scrollbar gutter), wrapping correctly; dialog size is computed from the window dimensions (read via the Page's `winW/winH` — a Popup's own `Window.window` is the popup's window and must not size the popup), 94% of height on short windows, capped at 620dp on desktop; `onOpened` resets the scroll position so the changelog always opens at the top;
- Content gains a “**NestRead** + version” header and blurb, an explicitly readable link color `#1976d2` (Material's default was near-white), and a custom “确定” footer button (replacing the style-dependent standard OK button; 48dp tall on mobile);
- Desktop text selection is no longer supported since switching from TextEdit to Text (`Text` has no `selectByMouse`); link clicks still work via `Qt.openUrlExternally`; body color follows the dialog palette (readable under dark system themes).

### Synced fixes (0.3.0, 2026-12-16)

Fixes synced back from the Rust development round (regression-verified on a real PHK110 / Android 16 device):

- **Library-switch freeze**: the single `busy` bool plus the folder-completion “only clear when no book was ever parsed” rule could leave the busy overlay stuck forever after changing the library folder with a book open. Busy is now derived from three in-flight flags (parse/slice/folder, `refreshBusy()`), each cleared only by its own job.
- **Sidebar build moved to the parse thread**: `buildTocSidebarHtmlForBook()` builds it inside `parseBookFiles` and returns it in `ParsedBook::tocSidebarHtml`; `applyBook` only assigns it — stub-page detection no longer blocks the GUI thread.

See [`../docs/PROCESS.en.md`](../docs/PROCESS.en.md) for the full log.

## Appendix: Interfaces to QML

Properties: `tocModel`, `epubModel`, `bookTitle`, `bookPath`, `currentChapter`, `chapterCount`, `busy`, `serverUrl`, `baseUrl`, `libraryCount`.

Main slots: `openBook(path, chapter)`, `openRendition(index)`, `parse_epub(path)`, `loadFolder(dir, depth)`, `loadPageByToc(link)`, `loadPageByLink(link)`, `loadPageByIndex(index)`, `forward()`, `backward()`, `setViewportMetrics(w, h, fontPx)`, `clearAll()`, `aboutInfo()`. Additional properties: `renditionTitles`, `currentRendition`.

Main signals: `pagesReady(pages, anchors, name)`, `pageLoaded(data, baseUrl, name)`, `fileLoaded(title)`, `folderLoaded()`, `errorOccurred(message)`, `about(info)`, and each property's `*Changed`.

Other public methods (for embedders/tests, not normal QML entry points): `fileExists(path)`, `imageResource(url)`, `dataForUrl(url)`.
