//! Single-file copy primitive.
//!
//! Large files use a two-stage pipeline: a reader thread fills buffers while
//! the calling thread writes the previous ones, so source reads and
//! destination writes overlap. Small files use a plain loop on a reusable
//! scratch buffer to avoid thread and allocation overhead.

use crate::control::{Cancelled, Control};
use crossbeam_channel::bounded;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Number of buffers in flight between reader and writer.
const PIPELINE_DEPTH: usize = 4;
/// Files below this size are never preallocated.
const PREALLOC_MIN: u64 = 1 << 20;

#[derive(Debug)]
pub enum CopyError {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for CopyError {
    fn from(e: io::Error) -> Self {
        CopyError::Io(e)
    }
}

impl From<Cancelled> for CopyError {
    fn from(_: Cancelled) -> Self {
        CopyError::Cancelled
    }
}

impl CopyError {
    /// Whether trying again could plausibly succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            CopyError::Cancelled => false,
            CopyError::Io(e) => !matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::StorageFull
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::InvalidData
                    | io::ErrorKind::QuotaExceeded
            ),
        }
    }
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CopyError::Cancelled => f.write_str("cancelled"),
            CopyError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// How one file should be copied.
#[derive(Clone, Copy, Debug)]
pub struct CopyParams {
    pub buffer_size: usize,
    /// Use the reader/writer pipeline for files at least this large.
    pub pipeline_min: u64,
    pub preallocate: bool,
}

impl Default for CopyParams {
    fn default() -> Self {
        Self { buffer_size: 4 << 20, pipeline_min: 8 << 20, preallocate: true }
    }
}

fn open_source(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }
    opts.open(path)
}

fn create_dest(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
        opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    }
    opts.open(path)
}

/// Reads until `buf` is full or EOF; returns the number of bytes read.
fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Copies `src` to `dst` (overwriting `dst`), reporting every written chunk
/// through `on_bytes`. The modification time of `src` is preserved.
///
/// `scratch` is a reusable buffer owned by the calling worker.
pub fn copy_file(
    src: &Path,
    dst: &Path,
    params: &CopyParams,
    ctl: &Control,
    scratch: &mut Vec<u8>,
    on_bytes: &dyn Fn(u64),
) -> Result<u64, CopyError> {
    ctl.checkpoint()?;
    let mut input = open_source(src)?;
    let meta = input.metadata()?;
    let size = meta.len();
    let mut output = create_dest(dst)?;
    if params.preallocate && size >= PREALLOC_MIN {
        // Best effort: reduces fragmentation and lets the FS fail early on a full disk.
        output.set_len(size)?;
    }

    let copied = if params.pipeline_min <= size && size > params.buffer_size as u64 {
        copy_pipelined(&mut input, &mut output, params.buffer_size, ctl, on_bytes)?
    } else {
        copy_simple(&mut input, &mut output, size, params.buffer_size, ctl, scratch, on_bytes)?
    };

    output.flush()?;
    if let Ok(modified) = meta.modified() {
        let _ = output.set_times(std::fs::FileTimes::new().set_modified(modified));
    }
    Ok(copied)
}

fn copy_simple(
    input: &mut File,
    output: &mut File,
    size: u64,
    buffer_size: usize,
    ctl: &Control,
    scratch: &mut Vec<u8>,
    on_bytes: &dyn Fn(u64),
) -> Result<u64, CopyError> {
    let want = (size as usize).clamp(4096, buffer_size.max(4096));
    if scratch.len() < want {
        scratch.resize(want, 0);
    }
    let buf = &mut scratch[..want];
    let mut total = 0u64;
    loop {
        ctl.checkpoint()?;
        let n = read_full(input, buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        total += n as u64;
        on_bytes(n as u64);
    }
    Ok(total)
}

fn copy_pipelined(
    input: &mut File,
    output: &mut File,
    buffer_size: usize,
    ctl: &Control,
    on_bytes: &dyn Fn(u64),
) -> Result<u64, CopyError> {
    let (filled_tx, filled_rx) = bounded::<(Vec<u8>, usize)>(PIPELINE_DEPTH);
    let (free_tx, free_rx) = bounded::<Vec<u8>>(PIPELINE_DEPTH + 1);
    for _ in 0..=PIPELINE_DEPTH {
        free_tx.send(vec![0u8; buffer_size]).expect("channel has capacity");
    }

    std::thread::scope(|s| {
        let reader = s.spawn(move || -> Result<(), CopyError> {
            loop {
                if ctl.is_cancelled() {
                    return Err(CopyError::Cancelled);
                }
                // The writer hung up (error or cancel): nothing left to do.
                let Ok(mut buf) = free_rx.recv() else { return Ok(()) };
                let n = read_full(input, &mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                if filled_tx.send((buf, n)).is_err() {
                    return Ok(());
                }
            }
        });

        let write_result = (|| -> Result<u64, CopyError> {
            let mut total = 0u64;
            while let Ok((buf, n)) = filled_rx.recv() {
                ctl.checkpoint()?;
                output.write_all(&buf[..n])?;
                total += n as u64;
                on_bytes(n as u64);
                let _ = free_tx.send(buf);
            }
            Ok(total)
        })();

        // Unblock the reader whatever happened, then collect its verdict.
        drop(filled_rx);
        drop(free_tx);
        let read_result = reader.join().expect("reader thread panicked");

        match (write_result, read_result) {
            (Ok(total), Ok(())) => Ok(total),
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31) % 251) as u8).collect()
    }

    fn run(len: usize, params: CopyParams) -> (Vec<u8>, Vec<u8>, u64) {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src.bin"), dir.path().join("dst.bin"));
        let data = pattern(len);
        fs::write(&src, &data).unwrap();
        let seen = AtomicU64::new(0);
        let n = copy_file(&src, &dst, &params, &Control::new(), &mut Vec::new(), &|b| {
            seen.fetch_add(b, Ordering::Relaxed);
        })
        .unwrap();
        assert_eq!(n, seen.load(Ordering::Relaxed));
        (data, fs::read(&dst).unwrap(), n)
    }

    #[test]
    fn simple_path_copies_exactly() {
        for len in [0usize, 1, 4095, 4096, 100_000] {
            let (a, b, n) = run(len, CopyParams::default());
            assert_eq!(a, b, "len {len}");
            assert_eq!(n as usize, len);
        }
    }

    #[test]
    fn pipelined_path_copies_exactly() {
        let params = CopyParams { buffer_size: 64 * 1024, pipeline_min: 0, preallocate: true };
        for len in [64 * 1024 + 1, 1_500_000, 3 * 1024 * 1024 + 17] {
            let (a, b, n) = run(len, params);
            assert_eq!(a, b, "len {len}");
            assert_eq!(n as usize, len);
        }
    }

    #[test]
    fn modification_time_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("s"), dir.path().join("d"));
        fs::write(&src, b"hello").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400 * 30);
        fs::File::options().write(true).open(&src).unwrap()
            .set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        copy_file(&src, &dst, &CopyParams::default(), &Control::new(), &mut Vec::new(), &|_| {}).unwrap();
        let got = fs::metadata(&dst).unwrap().modified().unwrap();
        let diff = got.duration_since(old).unwrap_or_else(|e| e.duration());
        assert!(diff < std::time::Duration::from_secs(2));
    }

    #[test]
    fn cancel_stops_a_pipelined_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("s"), dir.path().join("d"));
        fs::write(&src, pattern(8 * 1024 * 1024)).unwrap();
        let ctl = Control::new();
        let params = CopyParams { buffer_size: 64 * 1024, pipeline_min: 0, preallocate: false };
        let mut seen = 0u64;
        let cell = std::cell::Cell::new(0u64);
        let res = copy_file(&src, &dst, &params, &ctl, &mut Vec::new(), &|b| {
            cell.set(cell.get() + b);
            if cell.get() > 256 * 1024 {
                ctl.cancel();
            }
        });
        seen += cell.get();
        assert!(matches!(res, Err(CopyError::Cancelled)));
        assert!(seen < 8 * 1024 * 1024);
    }

    #[test]
    fn missing_source_is_not_retryable() {
        let dir = tempfile::tempdir().unwrap();
        let err = copy_file(
            &dir.path().join("nope"),
            &dir.path().join("out"),
            &CopyParams::default(),
            &Control::new(),
            &mut Vec::new(),
            &|_| {},
        )
        .unwrap_err();
        assert!(!err.is_retryable());
    }
}
