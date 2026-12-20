//! Rustopy shell extension.
//!
//! Explorer copies and moves files through the `IFileOperation` COM class that
//! lives in shell32. This DLL is loaded into `explorer.exe` at sign-in (as a
//! *shell service object*) and patches that class' method table:
//!
//! * `CopyItem(s)` / `MoveItem(s)` are recorded (and still forwarded),
//! * `PerformOperations` sends the recorded copy/move jobs to the running
//!   Rustopy app and returns immediately instead of copying.
//!
//! Anything unusual (renames, deletes, silent operations, virtual folders,
//! same-volume moves, Rustopy not reachable, the switch turned off) falls
//! through to Explorer's own implementation, so a copy is never lost.
#![cfg(windows)]
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::mem::{offset_of, size_of, transmute};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, IUnknown, Ref, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IClassFactory, IClassFactory_Impl, IDataObject, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Memory::{VirtualProtect, PAGE_PROTECTION_FLAGS, PAGE_READWRITE};
use windows::Win32::System::Ole::{IOleCommandTarget, IOleCommandTarget_Impl, OLECMD, OLECMDTEXT};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperation_Vtbl, IShellItem, IShellItemArray,
    SHCreateShellItemArrayFromDataObject, SIGDN_FILESYSPATH,
};

/// CLSID of the shell service object registered by the installer.
const CLSID_RUSTOPY_SHELL: GUID = GUID::from_u128(0x7E1D2C94_5B0A_4F63_8A21_9C4B6D3E5F10);
const FOF_SILENT: u32 = 0x4;
const PIPE: &str = r"\\.\pipe\rustopy-ipc-v1";

// ------------------------------------------------------------------ logging

fn log(message: &str) {
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = PathBuf::from(dir).join("Rustopy").join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("shell.log");
    if std::fs::metadata(&file).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&file, dir.join("shell.log.old"));
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "[{secs}] {message}");
    }
}

// ------------------------------------------------------------------ switch

/// The app writes `HKCU\Software\Rustopy\ReplaceExplorer = 1` while the user
/// wants Explorer's copy/move replaced.
fn replacement_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Rustopy")
        .and_then(|k| k.get_value::<u32, _>("ReplaceExplorer"))
        .map(|v| v == 1)
        .unwrap_or(false)
}

// ------------------------------------------------------------------ recorded operations

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Copy,
    Move,
}

#[derive(Default)]
struct Pending {
    silent: bool,
    /// Something we do not take over (rename, delete, new item, ...).
    other: bool,
    ops: Vec<(Kind, Vec<PathBuf>, PathBuf)>,
}

static STATE: Mutex<Option<HashMap<usize, Pending>>> = Mutex::new(None);

fn with_pending(key: usize, f: impl FnOnce(&mut Pending)) {
    if let Ok(mut guard) = STATE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() > 256 {
            map.clear(); // objects released without PerformOperations
        }
        f(map.entry(key).or_default());
    }
}

unsafe fn item_path(raw: *mut c_void) -> Option<PathBuf> {
    let item = IShellItem::from_raw_borrowed(&raw)?;
    let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let text = name.to_string().ok();
    CoTaskMemFree(Some(name.0 as *const c_void));
    text.map(PathBuf::from)
}

unsafe fn array_paths(array: &IShellItemArray) -> Option<Vec<PathBuf>> {
    let count = array.GetCount().ok()?;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let item = array.GetItemAt(i).ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        out.push(PathBuf::from(text?));
    }
    Some(out)
}

/// Explorer passes the items as an `IShellItemArray` or, for drag-and-drop and
/// paste, as the `IDataObject` it got from the drag source or the clipboard.
unsafe fn items_paths(raw: *mut c_void) -> Option<Vec<PathBuf>> {
    let unknown = IUnknown::from_raw_borrowed(&raw)?;
    if let Ok(array) = unknown.cast::<IShellItemArray>() {
        return array_paths(&array);
    }
    if let Ok(data) = unknown.cast::<IDataObject>() {
        let array: IShellItemArray = SHCreateShellItemArrayFromDataObject(&data).ok()?;
        return array_paths(&array);
    }
    log("items were given in a container type that is not supported");
    None
}

fn mark_other(key: usize) {
    with_pending(key, |p| p.other = true);
}

unsafe fn record_single(key: usize, kind: Kind, item: *mut c_void, dest: *mut c_void, renamed: bool) {
    if renamed {
        return mark_other(key);
    }
    match (item_path(item), item_path(dest)) {
        (Some(src), Some(dst)) => with_pending(key, |p| p.ops.push((kind, vec![src], dst))),
        _ => mark_other(key),
    }
}

unsafe fn record_many(key: usize, kind: Kind, items: *mut c_void, dest: *mut c_void) {
    match (items_paths(items), item_path(dest)) {
        (Some(srcs), Some(dst)) if !srcs.is_empty() => {
            log(&format!("recorded {} item(s) -> {}", srcs.len(), dst.display()));
            with_pending(key, |p| p.ops.push((kind, srcs, dst)))
        }
        _ => {
            log("could not resolve the items or destination to file-system paths");
            mark_other(key)
        }
    }
}

// ------------------------------------------------------------------ hand-over to the app

fn same_volume(a: &Path, b: &Path) -> bool {
    use std::path::Component;
    let prefix = |p: &Path| match p.components().next() {
        Some(Component::Prefix(x)) => Some(x.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    };
    prefix(a).is_some() && prefix(a) == prefix(b)
}

fn dll_dir() -> Option<PathBuf> {
    let mut module = Default::default();
    let mut buf = [0u16; 520];
    // SAFETY: looks up the module that contains this very function.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(dll_dir as *const () as *const u16),
            &mut module,
        )
        .ok()?;
        let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        path.parent().map(Path::to_path_buf)
    }
}

/// Sends one transfer to the running app, starting it if necessary.
fn send_to_app(kind: Kind, sources: &[PathBuf], dest: &Path) -> bool {
    let request = serde_json::json!({
        "cmd": "transfer",
        "kind": if kind == Kind::Copy { "copy" } else { "move" },
        "dest": dest,
        "sources": sources,
    });
    let mut line = request.to_string();
    line.push('\n');

    let try_send = |line: &str| -> bool {
        match std::fs::OpenOptions::new().write(true).open(PIPE) {
            Ok(mut pipe) => pipe.write_all(line.as_bytes()).is_ok(),
            Err(_) => false,
        }
    };
    if try_send(&line) {
        return true;
    }
    // The app is not running: start it quietly and wait for its pipe.
    let Some(exe) = dll_dir().map(|d| d.join("rustopy.exe")).filter(|p| p.exists()) else {
        return false;
    };
    if std::process::Command::new(exe).arg("--background").spawn().is_err() {
        return false;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if try_send(&line) {
            return true;
        }
    }
    false
}

/// `true` when Rustopy took the operation over and Explorer must not run it.
fn try_take_over(key: usize) -> bool {
    let pending = STATE.lock().ok().and_then(|mut g| g.as_mut().and_then(|m| m.remove(&key)));
    let Some(pending) = pending else {
        log("PerformOperations: nothing recorded, leaving it to Explorer");
        return false;
    };
    let reason = if !replacement_enabled() {
        Some("the Replace switch is off")
    } else if pending.silent {
        Some("silent operation")
    } else if pending.other {
        Some("contains an operation Rustopy does not take over (rename, delete, new item, virtual folder, ...)")
    } else if pending.ops.is_empty() {
        Some("no copy or move was recorded")
    } else {
        None
    };
    if let Some(reason) = reason {
        log(&format!("leaving it to Explorer: {reason}"));
        return false;
    }
    // A same-volume move is an instant rename in Explorer already.
    let instant_move = pending
        .ops
        .iter()
        .any(|(kind, srcs, dst)| *kind == Kind::Move && srcs.iter().all(|s| same_volume(s, dst)));
    if instant_move {
        log("leaving it to Explorer: same-drive move is instant");
        return false;
    }

    let mut sent_any = false;
    for (kind, sources, dest) in &pending.ops {
        if send_to_app(*kind, sources, dest) {
            log(&format!("handed {} item(s) to Rustopy -> {}", sources.len(), dest.display()));
            sent_any = true;
        } else if !sent_any {
            log("Rustopy not reachable: leaving the operation to Explorer");
            return false;
        } else {
            log("a later part of the operation could not be handed over");
        }
    }
    sent_any
}

// ------------------------------------------------------------------ the patched methods

#[derive(Default)]
struct Originals {
    set_flags: usize,
    rename_item: usize,
    rename_items: usize,
    move_item: usize,
    move_items: usize,
    copy_item: usize,
    copy_items: usize,
    delete_item: usize,
    delete_items: usize,
    new_item: usize,
    perform: usize,
}

static ORIGINALS: OnceLock<Originals> = OnceLock::new();

fn orig() -> &'static Originals {
    ORIGINALS.get().expect("hooks are installed before they can run")
}

type Raw = *mut c_void;

unsafe extern "system" fn hook_set_flags(this: Raw, flags: u32) -> HRESULT {
    let _ = std::panic::catch_unwind(|| with_pending(this as usize, |p| p.silent = flags & FOF_SILENT != 0));
    transmute::<usize, unsafe extern "system" fn(Raw, u32) -> HRESULT>(orig().set_flags)(this, flags)
}

unsafe extern "system" fn hook_copy_item(this: Raw, item: Raw, dest: Raw, name: PCWSTR, sink: Raw) -> HRESULT {
    let renamed = !name.is_null();
    let _ = std::panic::catch_unwind(|| record_single(this as usize, Kind::Copy, item, dest, renamed));
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, Raw, PCWSTR, Raw) -> HRESULT>(orig().copy_item)(
        this, item, dest, name, sink,
    )
}

unsafe extern "system" fn hook_move_item(this: Raw, item: Raw, dest: Raw, name: PCWSTR, sink: Raw) -> HRESULT {
    let renamed = !name.is_null();
    let _ = std::panic::catch_unwind(|| record_single(this as usize, Kind::Move, item, dest, renamed));
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, Raw, PCWSTR, Raw) -> HRESULT>(orig().move_item)(
        this, item, dest, name, sink,
    )
}

unsafe extern "system" fn hook_copy_items(this: Raw, items: Raw, dest: Raw) -> HRESULT {
    let _ = std::panic::catch_unwind(|| record_many(this as usize, Kind::Copy, items, dest));
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, Raw) -> HRESULT>(orig().copy_items)(this, items, dest)
}

unsafe extern "system" fn hook_move_items(this: Raw, items: Raw, dest: Raw) -> HRESULT {
    let _ = std::panic::catch_unwind(|| record_many(this as usize, Kind::Move, items, dest));
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, Raw) -> HRESULT>(orig().move_items)(this, items, dest)
}

unsafe extern "system" fn hook_rename_item(this: Raw, a: Raw, b: PCWSTR, c: Raw) -> HRESULT {
    mark_other(this as usize);
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, PCWSTR, Raw) -> HRESULT>(orig().rename_item)(this, a, b, c)
}

unsafe extern "system" fn hook_rename_items(this: Raw, a: Raw, b: PCWSTR) -> HRESULT {
    mark_other(this as usize);
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, PCWSTR) -> HRESULT>(orig().rename_items)(this, a, b)
}

unsafe extern "system" fn hook_delete_item(this: Raw, a: Raw, b: Raw) -> HRESULT {
    mark_other(this as usize);
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, Raw) -> HRESULT>(orig().delete_item)(this, a, b)
}

unsafe extern "system" fn hook_delete_items(this: Raw, a: Raw) -> HRESULT {
    mark_other(this as usize);
    transmute::<usize, unsafe extern "system" fn(Raw, Raw) -> HRESULT>(orig().delete_items)(this, a)
}

unsafe extern "system" fn hook_new_item(this: Raw, a: Raw, b: u32, c: PCWSTR, d: PCWSTR, e: Raw) -> HRESULT {
    mark_other(this as usize);
    transmute::<usize, unsafe extern "system" fn(Raw, Raw, u32, PCWSTR, PCWSTR, Raw) -> HRESULT>(orig().new_item)(
        this, a, b, c, d, e,
    )
}

unsafe extern "system" fn hook_perform(this: Raw) -> HRESULT {
    let handled = std::panic::catch_unwind(|| try_take_over(this as usize)).unwrap_or(false);
    if handled {
        return S_OK;
    }
    transmute::<usize, unsafe extern "system" fn(Raw) -> HRESULT>(orig().perform)(this)
}

// ------------------------------------------------------------------ installing the patches

unsafe fn patch_slot(vtable: *mut usize, slot: usize, replacement: usize) -> Option<usize> {
    let address = vtable.add(slot);
    let original = *address;
    let mut previous = PAGE_PROTECTION_FLAGS(0);
    VirtualProtect(address as *const c_void, size_of::<usize>(), PAGE_READWRITE, &mut previous).ok()?;
    *address = replacement;
    let _ = VirtualProtect(address as *const c_void, size_of::<usize>(), previous, &mut previous);
    Some(original)
}

fn slot_of(byte_offset: usize) -> usize {
    byte_offset / size_of::<usize>()
}

fn install_hooks() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: patches the method table of shell32's file-operation class.
        let result = unsafe {
            (|| -> Option<()> {
                let instance: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).ok()?;
                let vtable = *(instance.as_raw() as *const *mut usize);
                let mut originals = Originals::default();
                macro_rules! hook {
                    ($field:ident, $member:ident, $function:expr) => {
                        originals.$field = patch_slot(
                            vtable,
                            slot_of(offset_of!(IFileOperation_Vtbl, $member)),
                            $function as usize,
                        )?;
                    };
                }
                hook!(set_flags, SetOperationFlags, hook_set_flags);
                hook!(rename_item, RenameItem, hook_rename_item);
                hook!(rename_items, RenameItems, hook_rename_items);
                hook!(move_item, MoveItem, hook_move_item);
                hook!(move_items, MoveItems, hook_move_items);
                hook!(copy_item, CopyItem, hook_copy_item);
                hook!(copy_items, CopyItems, hook_copy_items);
                hook!(delete_item, DeleteItem, hook_delete_item);
                hook!(delete_items, DeleteItems, hook_delete_items);
                hook!(new_item, NewItem, hook_new_item);
                hook!(perform, PerformOperations, hook_perform);
                ORIGINALS.set(originals).ok()?;
                Some(())
            })()
        };
        log(if result.is_some() { "Explorer copy/move hooks installed" } else { "could not install the hooks" });
    });
}

// ------------------------------------------------------------------ COM plumbing

/// Explorer instantiates "shell service objects" at sign-in and calls
/// `IOleCommandTarget::Exec` once; that is our cue to be loaded.
#[implement(IOleCommandTarget)]
struct ServiceObject;

impl IOleCommandTarget_Impl for ServiceObject_Impl {
    fn QueryStatus(
        &self,
        _group: *const GUID,
        _count: u32,
        _commands: *mut OLECMD,
        _text: *mut OLECMDTEXT,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn Exec(
        &self,
        _group: *const GUID,
        _id: u32,
        _options: u32,
        _input: *const windows::Win32::System::Variant::VARIANT,
        _output: *mut windows::Win32::System::Variant::VARIANT,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        iid: *const GUID,
        object: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        install_hooks();
        let service: IUnknown = ServiceObject.into();
        // SAFETY: COM passes valid pointers.
        unsafe { service.query(iid, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if *clsid != CLSID_RUSTOPY_SHELL {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    log("DllGetClassObject called: loaded into Explorer");
    install_hooks();
    let factory: IClassFactory = Factory.into();
    factory.query(iid, object)
}

/// The patches live as long as Explorer does, so never allow an unload.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
