//! Content hashing (BLAKE3) for duplicate detection and verification.

use crate::control::{Cancelled, Control};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

const HASH_BUF: usize = 1 << 20;

#[derive(Debug)]
pub enum HashError {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for HashError {
    fn from(e: io::Error) -> Self {
        HashError::Io(e)
    }
}

impl From<Cancelled> for HashError {
    fn from(_: Cancelled) -> Self {
        HashError::Cancelled
    }
}

/// Hashes a file with BLAKE3. Honours pause/cancel when a [`Control`] is given.
pub fn hash_file(path: &Path, ctl: Option<&Control>) -> Result<[u8; 32], HashError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; HASH_BUF];
    loop {
        if let Some(ctl) = ctl {
            ctl.checkpoint()?;
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Outcome of comparing two files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub size_a: u64,
    pub size_b: u64,
    /// `Some(true)` when the contents are byte-identical.
    pub identical: bool,
}

/// Compares two files: sizes first (cheap), hashes only when sizes match.
pub fn compare_files(a: &Path, b: &Path, ctl: Option<&Control>) -> Result<Comparison, HashError> {
    let size_a = std::fs::metadata(a)?.len();
    let size_b = std::fs::metadata(b)?.len();
    if size_a != size_b {
        return Ok(Comparison { size_a, size_b, identical: false });
    }
    let (ha, hb) = std::thread::scope(|s| {
        let t = s.spawn(|| hash_file(a, ctl));
        let hb = hash_file(b, ctl);
        (t.join().expect("hash thread panicked"), hb)
    });
    Ok(Comparison { size_a, size_b, identical: ha? == hb? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn identical_files_match_and_different_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("c"));
        fs::write(&a, vec![7u8; 3_000_000]).unwrap();
        fs::write(&b, vec![7u8; 3_000_000]).unwrap();
        let mut other = vec![7u8; 3_000_000];
        other[2_999_999] = 8;
        fs::write(&c, other).unwrap();
        assert!(compare_files(&a, &b, None).unwrap().identical);
        assert!(!compare_files(&a, &c, None).unwrap().identical);
    }

    #[test]
    fn different_sizes_short_circuit() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, b"123").unwrap();
        fs::write(&b, b"1234").unwrap();
        let cmp = compare_files(&a, &b, None).unwrap();
        assert!(!cmp.identical);
        assert_eq!((cmp.size_a, cmp.size_b), (3, 4));
    }
}
