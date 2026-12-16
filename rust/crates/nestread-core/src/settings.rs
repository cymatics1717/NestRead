//! Persisted reader settings (JSON file; same keys/semantics as the old
//! `QSettings` "reader" category).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MAX_REMEMBERED_BOOKS: usize = 100;
pub const FONT_MIN: i32 = 14;
pub const FONT_MAX: i32 = 32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub last_book: String,
    #[serde(default)]
    pub last_folder: String,
    /// book path -> chapter index, written on chapter change only.
    #[serde(default)]
    pub positions: BTreeMap<String, usize>,
    #[serde(default = "default_font_size")]
    pub font_size: i32,
    #[serde(default)]
    pub dark: bool,
    /// book path -> chosen rendition index (multi-rendition books).
    #[serde(default)]
    pub rendition_choices: BTreeMap<String, usize>,
}

fn default_font_size() -> i32 {
    20
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            last_book: String::new(),
            last_folder: String::new(),
            positions: BTreeMap::new(),
            font_size: default_font_size(),
            dark: false,
            rendition_choices: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn saved_chapter(&self, path: &str) -> usize {
        self.positions.get(path).copied().unwrap_or(0)
    }

    pub fn saved_rendition(&self, path: &str) -> Option<usize> {
        self.rendition_choices.get(path).copied()
    }

    /// Remember reading position (called on chapter change, mirroring the
    /// QML `onCurrentChapterChanged` handler). Caps the map at 100 entries.
    pub fn remember_chapter(&mut self, book_path: &str, chapter: usize) {
        if book_path.is_empty() {
            return;
        }
        if self.positions.len() > MAX_REMEMBERED_BOOKS && !self.positions.contains_key(book_path) {
            if let Some(first) = self.positions.keys().next().cloned() {
                self.positions.remove(&first);
            }
        }
        self.positions.insert(book_path.to_string(), chapter);
        self.last_book = book_path.to_string();
    }

    pub fn remember_rendition(&mut self, book_path: &str, index: usize) {
        if book_path.is_empty() {
            return;
        }
        if self.rendition_choices.len() > MAX_REMEMBERED_BOOKS
            && !self.rendition_choices.contains_key(book_path)
        {
            if let Some(first) = self.rendition_choices.keys().next().cloned() {
                self.rendition_choices.remove(&first);
            }
        }
        self.rendition_choices
            .insert(book_path.to_string(), index);
    }

    pub fn adjust_font(&mut self, delta: i32) -> i32 {
        self.font_size = (self.font_size + delta).clamp(FONT_MIN, FONT_MAX);
        self.font_size
    }
}

/// Default settings file location under the platform config dir.
pub fn default_settings_path() -> PathBuf {
    settings_path_in(None)
}

pub fn settings_path_in(config_dir: Option<PathBuf>) -> PathBuf {
    let base = config_dir.unwrap_or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| {
                home_dir()
                    .map(|h| h.join(".config"))
                    .unwrap_or_else(|| PathBuf::from("."))
            })
    });
    base.join("nestread").join("settings.json")
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remember_caps() {
        let mut s = Settings::default();
        for i in 0..150 {
            s.remember_chapter(&format!("book{i}.epub"), i);
        }
        assert!(s.positions.len() <= MAX_REMEMBERED_BOOKS + 1);
        assert_eq!(s.last_book, "book149.epub");
        assert_eq!(s.saved_chapter("book149.epub"), 149);
    }
}
