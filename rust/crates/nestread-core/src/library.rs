//! Recursive library folder scan (.epub files, depth-limited).
//!
//! Matches the original scan order: within a folder, epub files (sorted by
//! name, case-insensitive) come first, then non-empty subfolders (same sort),
//! recursing down to `max_depth`. Empty folders are pruned.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LibraryEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub children: Vec<LibraryEntry>,
}

impl LibraryEntry {
    fn file(name: String, path: PathBuf) -> Self {
        LibraryEntry {
            name,
            path: path.to_string_lossy().into_owned(),
            is_dir: false,
            children: Vec::new(),
        }
    }
    fn dir(name: String, path: PathBuf, children: Vec<LibraryEntry>) -> Self {
        LibraryEntry {
            name,
            path: path.to_string_lossy().into_owned(),
            is_dir: true,
            children,
        }
    }
}

fn is_epub_name(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((_stem, ext)) => ext.eq_ignore_ascii_case("epub"),
        None => false,
    }
}

/// Scan ` path` (depth 0..=max_depth), returning the root entry whose
/// children are the library rows. The root's name is the folder's file name.
pub fn scan_folder_recursive(path: &str, depth: usize, max_depth: usize) -> LibraryEntry {
    let root = Path::new(path);
    let root_name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string());
    let children = scan_children(root, depth, max_depth);
    LibraryEntry::dir(root_name, root.to_path_buf(), children)
}

fn scan_children(dir: &Path, depth: usize, max_depth: usize) -> Vec<LibraryEntry> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        // Fast path: DirEntry::file_type comes from getdents (no stat
        // syscall). Symlinks are followed via metadata (rare); this keeps
        // the original "symlinked dirs count as dirs" behaviour.
        let ft = match entry.file_type() {
            Ok(f) => f,
            Err(_) => continue,
        };
        let (is_dir, is_file) = if ft.is_symlink() {
            match entry.metadata() {
                Ok(md) => (md.is_dir(), md.is_file()),
                Err(_) => continue,
            }
        } else {
            (ft.is_dir(), ft.is_file())
        };
        if is_dir {
            subdirs.push((name, entry.path()));
        } else if is_file && is_epub_name(&name) {
            files.push((name, entry.path()));
        }
    }
    let by_name = |a: &(String, PathBuf), b: &(String, PathBuf)| {
        a.0.to_lowercase().cmp(&b.0.to_lowercase())
    };
    files.sort_by(by_name);
    subdirs.sort_by(by_name);

    let mut out: Vec<LibraryEntry> =
        files.into_iter().map(|(n, p)| LibraryEntry::file(n, p)).collect();
    if depth < max_depth {
        for (name, p) in subdirs {
            let children = scan_children(&p, depth + 1, max_depth);
            if !children.is_empty() {
                out.push(LibraryEntry::dir(name, p, children));
            }
        }
    }
    out
}

/// Count epub files in a library tree (for the empty-state hint).
pub fn count_files(entries: &[LibraryEntry]) -> usize {
    entries
        .iter()
        .map(|e| {
            if e.is_dir {
                count_files(&e.children)
            } else {
                1
            }
        })
        .sum()
}
