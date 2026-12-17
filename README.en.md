[简体中文](README.md) | **English**

# NestRead — EPUB reader (dual-implementation repository)

A lightweight EPUB reader with one UI and behaviour across desktop and mobile: no browser engine for body text, book contents never extracted to disk, and a built-in local browser-preview server. The repository carries **two independent implementations** against a shared behavioural spec ([root shared design](TECH_DESIGN.en.md)):

| Subproject | Stack | Status | Notes |
|---|---|---|---|
| [`qt/`](qt/README.en.md) | C++17 + Qt 6.5+ (QML UI) | Mature 0.2.0, Android/Wasm verified on real targets | QTextDocument-measured pagination + RichText rendering |
| [`rust/`](rust/README.en.md) | Rust + Slint 1.19 | 0.3.0 rewrite; desktop + Android device-verified | cosmic-text line pagination + raster rendering (no `CorePrivate` dependency) |

![Browser preview: TOC sidebar, bottom toolbar and cover](docs/browser-preview.png)

## Shared features (identical in both)

- **EPUB reading**: EPUB 2.0/3.0 (NCX and nav TOCs), footnotes and internal links, images and tables; multi-rendition books switch versions in-app and in the browser sidebar;
- **Pagination**: long chapters are pre-paginated to the real viewport; only the current screen renders; resizing/reflowing keeps position;
- **Browser preview**: loopback server on an ephemeral port — TOC sidebar, prev/next chapter, font scaling, library panel book switching, auto-refresh when the book changes in-app;
- **Lightweight storage**: entry index + on-demand decompression (64 MiB LRU), nothing extracted to disk, no storage permissions;
- **Persistence**: per-book chapter (plus page in the Rust build), font size, theme and rendition choice remembered; declared-encoding decoding (the Rust build additionally covers Shift-JIS/EUC legacy encodings).

Each subproject README documents its own usage, shortcuts and platform notes (Rust known gaps: approximated page flip, iOS unverified, desktop drag-and-drop not wired — see its README). The detailed development log is in [`docs/PROCESS.en.md`](docs/PROCESS.en.md).

## Builds

### Independent builds

```bash
# Qt/C++ (in qt/, or from the root with -S qt)
cmake -S qt -B build/qt -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build/qt -j
./build/qt/appnestread [path/to/book.epub]

# Rust/Slint (workspace root is rust/)
cargo build --release --manifest-path rust/Cargo.toml
./rust/target/release/nestread [path/to/book.epub]
```

### Unified build (root CMake / Make)

```bash
# Root CMake: Qt via subdirectory, Rust via a Cargo custom target; either side optional
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64 \
      -DNESTREAD_BUILD_QT=ON -DNESTREAD_BUILD_RUST=ON
cmake --build build -j
# Single side: -DNESTREAD_BUILD_QT=OFF (no Qt needed) or -DNESTREAD_BUILD_RUST=OFF (no cargo needed)

# Or the convenience wrappers (default Qt prefix ~/Qt/6.12.1/gcc_64, override with QT_PREFIX=)
make all        # both independent builds in sequence
make qt         # Qt only (build/qt)
make rust       # Rust only (rust/target)
make test       # Rust core tests
```

Qt Creator can open the root `CMakeLists.txt` directly ("Open Project"): the `appnestread` run target appears under the `qt/` subdirectory, and the Rust target picks the cargo profile from the build configuration (Debug → `dev`, otherwise → `release`). Processes started from the IDE may not inherit the shell `PATH`, so the root project also looks for cargo in `~/.cargo/bin`; if it is still missing, a warning is issued and only the Rust target is skipped, leaving the Qt side buildable (instead of failing the whole configuration).

Android and WebAssembly build steps for each implementation are in the subproject READMEs (`qt/README.en.md`, `rust/README.en.md`).

## Layout

| Path | What |
|---|---|
| `qt/` | C++/Qt subproject: sources, QML, Android template, fonts, standalone CMake build |
| `rust/` | Rust subproject: Cargo workspace (`crates/nestread-core` core + `crates/nestread-app` Slint UI), Web/Android assets, fonts |
| `CMakeLists.txt` / `Makefile` | Root unified-build entry (`NESTREAD_BUILD_QT` / `NESTREAD_BUILD_RUST` switches) |
| [`TECH_DESIGN.en.md`](TECH_DESIGN.en.md) | Shared design: behavioural spec, data model, preview protocol, acceptance baseline |
| `qt/TECH_DESIGN.en.md` / `rust/TECH_DESIGN.en.md` | Per-implementation internals (bilingual) |
| [`CHANGES.en.md`](CHANGES.en.md) | Shared changelog (entries tagged by implementation) |
| `docs/` | Shared screenshot assets |

## Documents

- Shared spec: [`TECH_DESIGN.en.md`](TECH_DESIGN.en.md)
- Qt implementation: [`qt/README.en.md`](qt/README.en.md) · [`qt/TECH_DESIGN.en.md`](qt/TECH_DESIGN.en.md)
- Rust implementation: [`rust/README.en.md`](rust/README.en.md) · [`rust/TECH_DESIGN.en.md`](rust/TECH_DESIGN.en.md)
- Changelog: [`CHANGES.en.md`](CHANGES.en.md)
- Development log: [`docs/PROCESS.en.md`](docs/PROCESS.en.md) (the 2026-12-16 rewrite and dual-implementation sync, issue by issue)
