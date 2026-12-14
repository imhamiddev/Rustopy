//! Adaptive transfer tuning.
//!
//! The best copy strategy depends on the hardware on both ends:
//!
//! * **SSD → SSD**: big buffers, pipelined read/write, several files at once.
//! * **HDD**: avoid seek storms. A single stream and very large buffers when
//!   source and destination share a disk; pipelining only across disks.
//! * **USB / network**: moderate buffers, a single stream, no preallocation
//!   on file systems where it is slow.
//!
//! [`detect_drive`] classifies a path and [`choose_profile`] turns two drives
//! plus a workload hint into a concrete [`Profile`].

use crate::copy::CopyParams;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DriveKind {
    Ssd,
    Hdd,
    Usb,
    Network,
    Unknown,
}

/// A storage location as the tuner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub kind: DriveKind,
    /// Stable identity of the volume; equal strings mean the same volume.
    pub volume: String,
    /// Whether preallocating destination files is cheap here (NTFS/ReFS-like).
    pub preallocate_ok: bool,
}

impl Drive {
    pub fn unknown() -> Self {
        Drive { kind: DriveKind::Unknown, volume: String::new(), preallocate_ok: true }
    }

    fn same_volume(&self, other: &Drive) -> bool {
        !self.volume.is_empty() && self.volume.eq_ignore_ascii_case(&other.volume)
    }
}

/// Rough shape of the work, known after the first scan results arrive.
#[derive(Clone, Copy, Debug, Default)]
pub struct Workload {
    pub files: u64,
    pub bytes: u64,
}

impl Workload {
    fn small_files_dominate(&self) -> bool {
        self.files >= 8 && self.bytes / self.files.max(1) < 512 * 1024
    }
}

/// Concrete engine settings for one job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub buffer_size: usize,
    /// Number of files copied concurrently.
    pub workers: usize,
    /// Files at least this large use the reader/writer pipeline.
    pub pipeline_min: u64,
    pub preallocate: bool,
}

impl Profile {
    pub fn copy_params(&self) -> CopyParams {
        CopyParams {
            buffer_size: self.buffer_size,
            pipeline_min: self.pipeline_min,
            preallocate: self.preallocate,
        }
    }
}

const MIB: usize = 1 << 20;

pub fn choose_profile(src: &Drive, dst: &Drive, work: Workload, cpus: usize) -> Profile {
    let small = work.small_files_dominate();
    let cpus = cpus.max(1);
    let same = src.same_volume(dst);
    let preallocate = dst.preallocate_ok && !matches!(dst.kind, DriveKind::Usb | DriveKind::Network);

    use DriveKind::*;
    let (buffer_size, workers, pipeline_min) = match (src.kind, dst.kind) {
        // Same spinning disk: one stream, huge sequential chunks, no read-ahead
        // (it would only make the heads bounce between source and target).
        (Hdd, Hdd) if same => (32 * MIB, 1, u64::MAX),
        (Hdd, _) | (_, Hdd) => (8 * MIB, if small { 2 } else { 1 }, 8 * MIB as u64),
        (_, Usb) | (Usb, _) => (4 * MIB, 1, 8 * MIB as u64),
        (Network, _) | (_, Network) => (4 * MIB, if small { 3 } else { 1 }, 8 * MIB as u64),
        (Ssd, Ssd) => {
            let w = if small {
                (cpus * 2).clamp(4, 8)
            } else if work.files >= 2 {
                2
            } else {
                1
            };
            (8 * MIB, w, 4 * MIB as u64)
        }
        // Unknown hardware: stay conservative but still pipeline big files.
        _ => (4 * MIB, if small { 4 } else { 1 }, 8 * MIB as u64),
    };

    Profile { buffer_size, workers, pipeline_min, preallocate }
}

/// Classifies the storage `path` lives on. Never fails: falls back to
/// [`DriveKind::Unknown`]. Results are cached per volume.
pub fn detect_drive(path: &Path) -> Drive {
    detect_impl(&nearest_existing(path))
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            break;
        }
    }
    if p.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        p
    }
}

#[cfg(not(windows))]
fn detect_impl(path: &Path) -> Drive {
    use std::os::unix::fs::MetadataExt;
    let volume = std::fs::metadata(path).map(|m| m.dev().to_string()).unwrap_or_default();
    Drive { kind: DriveKind::Unknown, volume, preallocate_ok: true }
}

#[cfg(windows)]
fn detect_impl(path: &Path) -> Drive {
    win::detect(path)
}

#[cfg(windows)]
mod win {
    use super::{Drive, DriveKind};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
        GetVolumePathNameW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
        StorageDeviceSeekPenaltyProperty,
    };

    const DRIVE_REMOTE: u32 = 4;
    const BUS_TYPE_USB: i32 = 7;

    fn cache() -> &'static Mutex<HashMap<String, Drive>> {
        static CACHE: OnceLock<Mutex<HashMap<String, Drive>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    pub fn detect(path: &Path) -> Drive {
        let path_w = wide(path.as_os_str());
        let mut root = [0u16; 261];
        // SAFETY: buffers are valid for the lengths passed.
        let ok = unsafe { GetVolumePathNameW(path_w.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if ok == 0 {
            return Drive::unknown();
        }
        let root_str = from_wide(&root);

        // Prefer the volume GUID path: unique per volume and valid for mount points.
        let mut guid = [0u16; 64];
        let guid_ok = unsafe {
            GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
        } != 0;
        let volume = if guid_ok { from_wide(&guid) } else { root_str.clone() };

        if let Some(hit) = cache().lock().ok().and_then(|c| c.get(&volume).cloned()) {
            return hit;
        }

        let remote = unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE
            || (root_str.starts_with(r"\\") && !root_str.starts_with(r"\\?\") && !root_str.starts_with(r"\\.\"));

        let mut fs_name = [0u16; 32];
        let fs_ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        } != 0;
        let fs = if fs_ok { from_wide(&fs_name).to_ascii_uppercase() } else { String::new() };
        let preallocate_ok = matches!(fs.as_str(), "NTFS" | "REFS" | "");

        let kind = if remote {
            DriveKind::Network
        } else {
            let device: &[u16] = if guid_ok { &guid } else { &root };
            probe_device(device).unwrap_or(DriveKind::Unknown)
        };

        let drive = Drive { kind, volume: volume.clone(), preallocate_ok };
        if let Ok(mut c) = cache().lock() {
            c.insert(volume, drive.clone());
        }
        drive
    }

    /// Opens the volume (no access rights needed) and asks the storage stack
    /// whether it is USB-attached and whether it incurs a seek penalty.
    fn probe_device(volume_path: &[u16]) -> Option<DriveKind> {
        let mut dev: Vec<u16> = volume_path.iter().copied().take_while(|&c| c != 0).collect();
        while dev.last() == Some(&(b'\\' as u16)) {
            dev.pop();
        }
        if !(dev.starts_with(&[b'\\' as u16, b'\\' as u16])) {
            let mut prefixed: Vec<u16> = r"\\.\".encode_utf16().collect();
            prefixed.extend_from_slice(&dev);
            dev = prefixed;
        }
        dev.push(0);

        // SAFETY: `dev` is NUL-terminated; the handle is closed below.
        let handle = unsafe {
            CreateFileW(
                dev.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }

        let bus_usb = query_bus_is_usb(handle);
        let seek_penalty = query_seek_penalty(handle);
        unsafe { CloseHandle(handle) };

        if bus_usb == Some(true) {
            return Some(DriveKind::Usb);
        }
        match seek_penalty {
            Some(true) => Some(DriveKind::Hdd),
            Some(false) => Some(DriveKind::Ssd),
            None => None,
        }
    }

    fn query<T>(handle: *mut c_void, property_id: i32, out: &mut T) -> bool {
        let mut query: STORAGE_PROPERTY_QUERY = unsafe { zeroed() };
        query.PropertyId = property_id;
        query.QueryType = PropertyStandardQuery;
        let mut returned = 0u32;
        // SAFETY: in/out buffers are valid for the sizes passed.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &query as *const _ as *const c_void,
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                out as *mut T as *mut c_void,
                size_of::<T>() as u32,
                &mut returned,
                null_mut(),
            )
        };
        ok != 0
    }

    fn query_seek_penalty(handle: *mut c_void) -> Option<bool> {
        let mut desc: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { zeroed() };
        query(handle, StorageDeviceSeekPenaltyProperty, &mut desc).then_some(desc.IncursSeekPenalty != 0)
    }

    fn query_bus_is_usb(handle: *mut c_void) -> Option<bool> {
        #[repr(C, align(8))]
        struct Buf([u8; 1024]);
        let mut buf = Buf([0; 1024]);
        if !query(handle, StorageDeviceProperty, &mut buf) {
            return None;
        }
        // SAFETY: the buffer is large and aligned enough for the fixed-size header.
        let desc = unsafe { &*(buf.0.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
        Some(desc.BusType as i32 == BUS_TYPE_USB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(kind: DriveKind, volume: &str) -> Drive {
        Drive { kind, volume: volume.into(), preallocate_ok: true }
    }

    const BIG: Workload = Workload { files: 3, bytes: 3 << 30 };
    const SMALL: Workload = Workload { files: 5000, bytes: 5000 * 100 * 1024 };

    #[test]
    fn ssd_to_ssd_is_aggressive() {
        let p = choose_profile(&drive(DriveKind::Ssd, "a"), &drive(DriveKind::Ssd, "b"), BIG, 8);
        assert_eq!(p.buffer_size, 8 << 20);
        assert_eq!(p.workers, 2);
        let p = choose_profile(&drive(DriveKind::Ssd, "a"), &drive(DriveKind::Ssd, "b"), SMALL, 8);
        assert_eq!(p.workers, 8);
    }

    #[test]
    fn same_hdd_uses_one_stream_and_huge_buffers() {
        let d = drive(DriveKind::Hdd, "same");
        let p = choose_profile(&d, &d, SMALL, 8);
        assert_eq!(p.workers, 1);
        assert_eq!(p.buffer_size, 32 << 20);
        assert_eq!(p.pipeline_min, u64::MAX);
    }

    #[test]
    fn ssd_to_usb_is_gentle_and_skips_preallocation() {
        let p = choose_profile(&drive(DriveKind::Ssd, "a"), &drive(DriveKind::Usb, "u"), SMALL, 8);
        assert_eq!(p.workers, 1);
        assert_eq!(p.buffer_size, 4 << 20);
        assert!(!p.preallocate);
    }

    #[test]
    fn hdd_to_other_disk_pipelines() {
        let p = choose_profile(&drive(DriveKind::Hdd, "a"), &drive(DriveKind::Ssd, "b"), BIG, 8);
        assert_eq!(p.workers, 1);
        assert!(p.pipeline_min < u64::MAX);
    }

    #[test]
    fn detection_never_fails() {
        let dir = tempfile::tempdir().unwrap();
        let d = detect_drive(&dir.path().join("does").join("not").join("exist"));
        let again = detect_drive(dir.path());
        assert_eq!(d.volume, again.volume);
    }
}
