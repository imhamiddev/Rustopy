//! Expands a source (file or folder tree) into individual transfer entries.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// One thing to transfer: a file, or a directory to (re)create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanEntry {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug)]
pub enum ScanEvent {
    Entry(ScanEntry),
    /// Something could not be read; reported so the user can see it failed.
    Error { path: PathBuf, error: io::Error },
}

/// Walks `src`, mapping it onto `dst` (`dst` is the final path of `src`
/// itself, not its parent). Directory entries precede their children.
///
/// Symlinked files are copied by content, symlinked and junctioned folders
/// are skipped to avoid loops and surprise duplication.
pub fn scan_tree(src: &Path, dst: &Path, cancelled: &dyn Fn() -> bool, emit: &mut dyn FnMut(ScanEvent)) {
    let md = match fs::symlink_metadata(src) {
        Ok(md) => md,
        Err(error) => {
            emit(ScanEvent::Error { path: src.to_path_buf(), error });
            return;
        }
    };

    if md.file_type().is_symlink() {
        emit_symlink(src, dst, emit);
        return;
    }
    if md.is_file() {
        emit(ScanEvent::Entry(ScanEntry { src: src.to_path_buf(), dst: dst.to_path_buf(), is_dir: false, size: md.len() }));
        return;
    }
    if !md.is_dir() {
        return;
    }

    emit(ScanEvent::Entry(ScanEntry { src: src.to_path_buf(), dst: dst.to_path_buf(), is_dir: true, size: 0 }));
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((dir_src, dir_dst)) = stack.pop() {
        if cancelled() {
            return;
        }
        let read = match fs::read_dir(&dir_src) {
            Ok(r) => r,
            Err(error) => {
                emit(ScanEvent::Error { path: dir_src, error });
                continue;
            }
        };
        let mut entries: Vec<_> = read.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());

        let mut subdirs = Vec::new();
        for entry in entries {
            let path = entry.path();
            let target = dir_dst.join(entry.file_name());
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(error) => {
                    emit(ScanEvent::Error { path, error });
                    continue;
                }
            };
            if file_type.is_symlink() {
                emit_symlink(&path, &target, emit);
            } else if file_type.is_dir() {
                emit(ScanEvent::Entry(ScanEntry { src: path.clone(), dst: target.clone(), is_dir: true, size: 0 }));
                subdirs.push((path, target));
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                emit(ScanEvent::Entry(ScanEntry { src: path, dst: target, is_dir: false, size }));
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
}

fn emit_symlink(src: &Path, dst: &Path, emit: &mut dyn FnMut(ScanEvent)) {
    match fs::metadata(src) {
        Ok(target) if target.is_file() => emit(ScanEvent::Entry(ScanEntry {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            is_dir: false,
            size: target.len(),
        })),
        Ok(_) => {} // folder links are skipped
        Err(error) => emit(ScanEvent::Error { path: src.to_path_buf(), error }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(src: &Path, dst: &Path) -> (Vec<ScanEntry>, usize) {
        let mut entries = Vec::new();
        let mut errors = 0;
        scan_tree(src, dst, &|| false, &mut |ev| match ev {
            ScanEvent::Entry(e) => entries.push(e),
            ScanEvent::Error { .. } => errors += 1,
        });
        (entries, errors)
    }

    #[test]
    fn single_file_maps_to_destination() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        fs::write(&f, b"12345").unwrap();
        let (entries, errors) = collect(&f, &dir.path().join("out").join("a.txt"));
        assert_eq!(errors, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].size, 5);
        assert!(!entries[0].is_dir);
    }

    #[test]
    fn tree_is_expanded_with_directories_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("photos");
        fs::create_dir_all(root.join("2024/trip")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("b.jpg"), b"bb").unwrap();
        fs::write(root.join("A.jpg"), b"a").unwrap();
        fs::write(root.join("2024/trip/x.png"), b"xxx").unwrap();

        let out = dir.path().join("dest").join("photos");
        let (entries, errors) = collect(&root, &out);
        assert_eq!(errors, 0);

        let dirs = entries.iter().filter(|e| e.is_dir).count();
        let files: Vec<_> = entries.iter().filter(|e| !e.is_dir).collect();
        assert_eq!(dirs, 4); // photos, 2024, trip, empty
        assert_eq!(files.len(), 3);
        assert_eq!(entries[0].src, root);
        assert!(entries[0].is_dir);
        // Case-insensitive name order inside a folder: A.jpg before b.jpg.
        let names: Vec<_> = files.iter().map(|e| e.src.file_name().unwrap().to_string_lossy().into_owned()).collect();
        let a = names.iter().position(|n| n == "A.jpg").unwrap();
        let b = names.iter().position(|n| n == "b.jpg").unwrap();
        assert!(a < b);
        let x = files.iter().find(|e| e.src.ends_with("x.png")).unwrap();
        assert_eq!(x.dst, out.join("2024").join("trip").join("x.png"));
    }

    #[test]
    fn missing_source_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (entries, errors) = collect(&dir.path().join("ghost"), &dir.path().join("out"));
        assert!(entries.is_empty());
        assert_eq!(errors, 1);
    }

    #[test]
    fn cancellation_stops_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a/f"), b"x").unwrap();
        let mut n = 0;
        scan_tree(&root, &dir.path().join("o"), &|| true, &mut |_| n += 1);
        assert_eq!(n, 1); // only the root directory entry
    }
}
