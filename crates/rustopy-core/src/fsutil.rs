//! Small filesystem helpers used by the engine.

use crate::types::FileInfo;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Metadata of `path` as a [`FileInfo`].
pub fn file_info(path: &Path) -> io::Result<FileInfo> {
    let md = fs::metadata(path)?;
    Ok(FileInfo {
        path: path.to_path_buf(),
        size: md.len(),
        modified: md.modified().ok(),
    })
}

/// `true` if `path` exists (without following a final symlink).
pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `true` when both paths resolve to the same file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// `true` when `child` is `parent` itself or lives inside it.
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    match (fs::canonicalize(child), fs::canonicalize(parent)) {
        (Ok(c), Ok(p)) => c.starts_with(p),
        _ => false,
    }
}

/// First free sibling of `path`: `name (2).ext`, `name (3).ext`, …
pub fn unique_name(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 2u32.. {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(name);
        if !exists(&candidate) {
            return candidate;
        }
    }
    unreachable!("u32 range exhausted while searching for a free name")
}

/// Removes a file, clearing the read-only attribute first if needed.
pub fn remove_file_force(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut perms = fs::metadata(path)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
            fs::remove_file(path)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_name_numbers_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("photo.jpg");
        fs::write(&p, b"x").unwrap();
        assert_eq!(unique_name(&p), dir.path().join("photo (2).jpg"));
        fs::write(dir.path().join("photo (2).jpg"), b"x").unwrap();
        assert_eq!(unique_name(&p), dir.path().join("photo (3).jpg"));
    }

    #[test]
    fn unique_name_without_extension() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("notes");
        fs::write(&p, b"x").unwrap();
        assert_eq!(unique_name(&p), dir.path().join("notes (2)"));
    }

    #[test]
    fn detects_same_file_and_containment() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a");
        fs::create_dir(&sub).unwrap();
        let f = sub.join("f.txt");
        fs::write(&f, b"x").unwrap();
        assert!(same_file(&f, &sub.join("..").join("a").join("f.txt")));
        assert!(is_inside(&f, dir.path()));
        assert!(!is_inside(dir.path(), &sub));
    }

    #[test]
    fn remove_force_handles_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("ro.txt");
        fs::write(&f, b"x").unwrap();
        let mut perms = fs::metadata(&f).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&f, perms).unwrap();
        remove_file_force(&f).unwrap();
        assert!(!f.exists());
    }
}
