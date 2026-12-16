//! nestread-core: EPUB container parsing, lazy zip access, legacy decoding,
//! pagination/layout and page rasterisation. No UI dependencies so the same
//! code serves the desktop app, Android/iOS and WebAssembly builds.

pub mod book;
pub mod decode;
pub mod layout;
pub mod library;
pub mod paths;
pub mod preview;
pub mod render;
pub mod settings;
pub mod store;
pub mod text;
