//! Windows integration. Everything here compiles on every platform; the
//! non-Windows versions are harmless stand-ins so the rest of the crate can be
//! built and tested anywhere.

use rustopy_core::JobKind;
use std::path::{Path, PathBuf};

/// Files waiting on the clipboard and what Explorer intended to do with them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFiles {
    pub paths: Vec<PathBuf>,
    /// `Move` when the files were cut, `Copy` otherwise.
    pub kind: JobKind,
}

/// Files copied or cut in Explorer, if the clipboard holds any.
pub fn clipboard_files() -> Option<ClipboardFiles> {
    imp::clipboard_files()
}

/// Empties the clipboard (Explorer does the same after pasting cut files).
pub fn clear_clipboard() {
    imp::clear_clipboard();
}

/// Tells the Explorer shell extension whether it may take copy/move operations
/// over (`HKCU\Software\Rustopy\ReplaceExplorer`).
pub fn set_replace_flag(enabled: bool) {
    imp::set_replace_flag(enabled);
}

/// Are the "Paste with Rustopy" menu entries installed for this user?
pub fn context_menu_installed() -> bool {
    imp::context_menu_installed()
}

/// Adds or removes the Explorer context-menu entries (no admin rights needed).
pub fn set_context_menu(enabled: bool) -> std::io::Result<()> {
    imp::set_context_menu(enabled)
}

/// Keeps a window's drag-and-drop registration alive.
pub struct DropGuard(#[allow(dead_code)] imp::DropGuardInner);

/// Does Windows currently use the dark app mode?
pub fn system_prefers_dark() -> bool {
    imp::system_prefers_dark()
}

pub fn autostart_enabled() -> bool {
    imp::autostart_enabled()
}

/// Adds or removes the "start with Windows" entry for the current user.
pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
    imp::set_autostart(enabled)
}

/// Registers the app identity so toast notifications show "Rustopy".
pub fn register_app_id() {
    imp::register_app_id();
}

/// Shows a native notification without blocking the caller.
pub fn notify(title: &str, body: &str) {
    imp::notify(title, body);
}

/// Shows a blocking error dialog (the app has no console, so this is how
/// start-up failures become visible).
pub fn error_box(title: &str, text: &str) {
    imp::error_box(title, text);
}

/// Human-readable state of the Explorer integration, for the diagnostics box.
pub fn integration_report() -> String {
    imp::integration_report()
}

/// Opens `path` in Explorer.
pub fn open_folder(path: &Path) {
    imp::open_folder(path);
}

/// Rounded corners and a drop shadow for the frameless window.
pub fn style_window(window: &slint::Window) {
    imp::style_window(window);
}

/// Accepts files dragged from Explorer onto `window`.
///
/// `hover` is told when a drag enters or leaves, `on_drop` receives the files.
pub fn install_drop_target(
    window: &slint::Window,
    hover: impl Fn(bool) + 'static,
    on_drop: impl Fn(Vec<PathBuf>) + 'static,
) -> Option<DropGuard> {
    imp::install_drop_target(window, Box::new(hover), Box::new(on_drop)).map(DropGuard)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::c_void;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    const AUMID: &str = "Rustopy";

    pub fn system_prefers_dark() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(PERSONALIZE_KEY, KEY_READ)
            .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
            .map(|light| light == 0)
            .unwrap_or(true)
    }

    pub fn autostart_enabled() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN_KEY, KEY_READ)
            .and_then(|k| k.get_value::<String, _>("Rustopy"))
            .is_ok()
    }

    pub fn set_autostart(enabled: bool) -> std::io::Result<()> {
        let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_WRITE)?;
        if enabled {
            let exe = std::env::current_exe()?;
            key.set_value("Rustopy", &format!("\"{}\" --background", exe.display()))
        } else {
            match key.delete_value("Rustopy") {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        }
    }

    pub fn register_app_id() {
        let path = format!(r"Software\Classes\AppUserModelId\{AUMID}");
        if let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(path) {
            let _ = key.set_value("DisplayName", &"Rustopy");
        }
    }

    pub fn notify(title: &str, body: &str) {
        let (title, body) = (title.to_string(), body.to_string());
        std::thread::spawn(move || {
            if let Err(e) = notify_rust::Notification::new()
                .summary(&title)
                .body(&body)
                .app_id(AUMID)
                .show()
            {
                tracing::warn!(error = %e, "could not show notification");
            }
        });
    }

    pub fn open_folder(path: &Path) {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }

    pub fn error_box(title: &str, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (title, text) = (wide(title), wide(text));
        // SAFETY: both buffers are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }

    fn hwnd_of(window: &slint::Window) -> Option<isize> {
        let handle = window.window_handle();
        match handle.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        }
    }

    pub fn style_window(window: &slint::Window) {
        use windows_sys::Win32::Graphics::Dwm::{
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE,
            DWMWCP_ROUND,
        };
        use windows_sys::Win32::UI::Controls::MARGINS;
        let Some(hwnd) = hwnd_of(window) else { return };
        let hwnd = hwnd as *mut c_void;
        // SAFETY: plain DWM calls on a window handle we just obtained.
        unsafe {
            let preference: i32 = DWMWCP_ROUND;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &preference as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            // A 1px frame extension makes DWM draw the shadow of a borderless window.
            let margins = MARGINS { cxLeftWidth: 1, cxRightWidth: 1, cyTopHeight: 1, cyBottomHeight: 1 };
            DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }


    // ---------------------------------------------------------------- clipboard

    pub fn clipboard_files() -> Option<ClipboardFiles> {
        use std::time::Duration;
        use windows::core::w;
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        // SAFETY: standard clipboard protocol; the clipboard is closed on every path.
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() {
                return None;
            }
            let mut opened = false;
            for _ in 0..10 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if !opened {
                return None;
            }

            let result = (|| {
                let handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
                let hdrop = HDROP(handle.0);
                let count = DragQueryFileW(hdrop, u32::MAX, None);
                let mut paths = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let n = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..n])));
                }
                if paths.is_empty() {
                    return None;
                }

                let mut kind = JobKind::Copy;
                let format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
                if let Ok(effect) = GetClipboardData(format) {
                    let hglobal = HGLOBAL(effect.0);
                    let ptr = GlobalLock(hglobal) as *const u32;
                    if !ptr.is_null() {
                        let flags = *ptr;
                        if flags & DROPEFFECT_MOVE.0 != 0 && flags & DROPEFFECT_COPY.0 == 0 {
                            kind = JobKind::Move;
                        }
                        let _ = GlobalUnlock(hglobal);
                    }
                }
                Some(ClipboardFiles { paths, kind })
            })();
            let _ = CloseClipboard();
            result
        }
    }

    pub fn clear_clipboard() {
        use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
        // SAFETY: open/empty/close pairing.
        unsafe {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                let _ = CloseClipboard();
            }
        }
    }

    // ---------------------------------------------------------------- context menu

    /// (registry key under HKCU\Software\Classes, menu text, argument placeholder)
    const MENU_ENTRIES: [(&str, &str, &str); 3] = [
        (r"Directory\Background\shell\Rustopy.Paste", "Paste with Rustopy", "%V"),
        (r"Drive\Background\shell\Rustopy.Paste", "Paste with Rustopy", "%V"),
        (r"Directory\shell\Rustopy.PasteInto", "Paste into folder with Rustopy", "%1"),
    ];
    const CLASSES: &str = r"Software\Classes";

    pub fn set_replace_flag(enabled: bool) {
        if let Ok((key, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(r"Software\Rustopy") {
            let _ = key.set_value("ReplaceExplorer", &u32::from(enabled));
        }
    }

    pub fn context_menu_installed() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(format!(r"{CLASSES}\{}", MENU_ENTRIES[0].0), KEY_READ)
            .is_ok()
    }

    pub fn set_context_menu(enabled: bool) -> std::io::Result<()> {
        let classes = RegKey::predef(HKEY_CURRENT_USER);
        for (key, text, arg) in MENU_ENTRIES {
            let path = format!(r"{CLASSES}\{key}");
            if enabled {
                let exe = std::env::current_exe()?;
                let (menu, _) = classes.create_subkey(&path)?;
                menu.set_value("", &text)?;
                menu.set_value("Icon", &format!("\"{}\",0", exe.display()))?;
                let (command, _) = menu.create_subkey("command")?;
                command.set_value("", &format!("\"{}\" paste --to \"{arg}\"", exe.display()))?;
            } else {
                match classes.delete_subkey_all(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            }
        }
        Ok(())
    }


    // ---------------------------------------------------------------- diagnostics

    const SHELL_CLSID: &str = "{7E1D2C94-5B0A-4F63-8A21-9C4B6D3E5F10}";

    fn wide_equals(buf: &[u16], name: &str) -> bool {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).eq_ignore_ascii_case(name)
    }

    /// Is `module` loaded in any running explorer.exe? `None` if that cannot be told.
    fn explorer_has_module(module: &str) -> Option<bool> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
            MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
        };
        // SAFETY: documented ToolHelp enumeration; every handle is closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut pids = Vec::new();
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    if wide_equals(&entry.szExeFile, "explorer.exe") {
                        pids.push(entry.th32ProcessID);
                    }
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
            if pids.is_empty() {
                return None;
            }
            for pid in pids {
                let modules = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
                if modules == INVALID_HANDLE_VALUE {
                    continue;
                }
                let mut m: MODULEENTRY32W = std::mem::zeroed();
                m.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
                let mut found = false;
                if Module32FirstW(modules, &mut m) != 0 {
                    loop {
                        if wide_equals(&m.szModule, module) {
                            found = true;
                            break;
                        }
                        if Module32NextW(modules, &mut m) == 0 {
                            break;
                        }
                    }
                }
                CloseHandle(modules);
                if found {
                    return Some(true);
                }
            }
            Some(false)
        }
    }

    pub fn integration_report() -> String {
        let registered = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(format!(r"Software\Classes\CLSID\{SHELL_CLSID}\InprocServer32"), KEY_READ)
            .is_ok();
        let switch_on = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(r"Software\Rustopy", KEY_READ)
            .and_then(|k| k.get_value::<u32, _>("ReplaceExplorer"))
            .map(|v| v == 1)
            .unwrap_or(false);
        let loaded = match explorer_has_module("rustopy_shell.dll") {
            Some(true) => "yes",
            Some(false) => "no - restart Explorer (or sign out and in)",
            None => "unknown",
        };
        let last = std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("Rustopy").join("logs").join("shell.log"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| t.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string))
            .unwrap_or_else(|| "(no shell.log yet)".to_string());
        format!(
            "Version {}\nShell extension registered: {}\nLoaded in Explorer: {}\nReplace switch: {}\nLast shell log line: {}",
            env!("CARGO_PKG_VERSION"),
            if registered { "yes" } else { "no - install with Setup.exe" },
            loaded,
            if switch_on { "on" } else { "off" },
            last
        )
    }

    pub struct DropGuardInner {
        hwnd: windows::Win32::Foundation::HWND,
    }

    impl Drop for DropGuardInner {
        fn drop(&mut self) {
            // SAFETY: revoking a registration we made (fails harmlessly if the window is gone).
            unsafe {
                let _ = windows::Win32::System::Ole::RevokeDragDrop(self.hwnd);
            }
        }
    }

    pub fn install_drop_target(
        window: &slint::Window,
        hover: Box<dyn Fn(bool)>,
        on_drop: Box<dyn Fn(Vec<PathBuf>)>,
    ) -> Option<DropGuardInner> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Ole::{IDropTarget, OleInitialize, RegisterDragDrop, RevokeDragDrop};

        let hwnd = HWND(hwnd_of(window)? as *mut c_void);
        // SAFETY: COM registration on the UI thread that owns the window.
        unsafe {
            let _ = OleInitialize(None);
            // The windowing layer registers its own handler; replace it with ours.
            let _ = RevokeDragDrop(hwnd);
            let target: IDropTarget = drop_target::Target {
                hover: drop_target::UiThreadOnly(hover),
                on_drop: drop_target::UiThreadOnly(on_drop),
            }
            .into();
            RegisterDragDrop(hwnd, &target).ok()?;
        }
        Some(DropGuardInner { hwnd })
    }

    mod drop_target {
        use std::path::PathBuf;
        use std::ptr::null_mut;
        use windows::core::{implement, Ref};
        use windows::Win32::Foundation::{POINTL, S_OK};
        use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{
            IDropTarget, IDropTarget_Impl, ReleaseStgMedium, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY,
            DROPEFFECT_NONE,
        };
        use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        /// COM requires `Send + Sync`, but OLE only ever calls a drop target on
        /// the thread that registered it (the window's UI thread), so these
        /// single-threaded closures are never touched from another thread.
        pub struct UiThreadOnly<T>(pub T);
        // SAFETY: see the type's documentation.
        unsafe impl<T> Send for UiThreadOnly<T> {}
        // SAFETY: see the type's documentation.
        unsafe impl<T> Sync for UiThreadOnly<T> {}

        #[implement(IDropTarget)]
        pub struct Target {
            pub hover: UiThreadOnly<Box<dyn Fn(bool)>>,
            pub on_drop: UiThreadOnly<Box<dyn Fn(Vec<PathBuf>)>>,
        }

        fn format() -> FORMATETC {
            FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            }
        }

        fn has_files(data: &IDataObject) -> bool {
            // SAFETY: valid data object and format description.
            unsafe { data.QueryGetData(&format()) == S_OK }
        }

        fn read_paths(data: &IDataObject) -> Vec<PathBuf> {
            let mut paths = Vec::new();
            // SAFETY: the HDROP stays valid until the medium is released below.
            unsafe {
                let Ok(mut medium) = data.GetData(&format()) else { return paths };
                let hdrop = HDROP(medium.u.hGlobal.0);
                let count = DragQueryFileW(hdrop, u32::MAX, None);
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let n = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..n])));
                }
                ReleaseStgMedium(&mut medium);
            }
            paths
        }

        impl IDropTarget_Impl for Target_Impl {
            fn DragEnter(
                &self,
                pdataobj: Ref<'_, IDataObject>,
                _key_state: MODIFIERKEYS_FLAGS,
                _pt: &POINTL,
                pdweffect: *mut DROPEFFECT,
            ) -> windows::core::Result<()> {
                let accepts = pdataobj.as_ref().map(|d| has_files(d)).unwrap_or(false);
                // SAFETY: COM guarantees a valid out pointer.
                unsafe { *pdweffect = if accepts { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
                if accepts {
                    (self.hover.0)(true);
                }
                Ok(())
            }

            fn DragOver(
                &self,
                _key_state: MODIFIERKEYS_FLAGS,
                _pt: &POINTL,
                pdweffect: *mut DROPEFFECT,
            ) -> windows::core::Result<()> {
                // SAFETY: COM guarantees a valid out pointer.
                unsafe { *pdweffect = DROPEFFECT_COPY };
                Ok(())
            }

            fn DragLeave(&self) -> windows::core::Result<()> {
                (self.hover.0)(false);
                Ok(())
            }

            fn Drop(
                &self,
                pdataobj: Ref<'_, IDataObject>,
                _key_state: MODIFIERKEYS_FLAGS,
                _pt: &POINTL,
                pdweffect: *mut DROPEFFECT,
            ) -> windows::core::Result<()> {
                (self.hover.0)(false);
                let paths = pdataobj.as_ref().map(|d| read_paths(d)).unwrap_or_default();
                // SAFETY: COM guarantees a valid out pointer.
                unsafe { *pdweffect = if paths.is_empty() { DROPEFFECT_NONE } else { DROPEFFECT_COPY } };
                if !paths.is_empty() {
                    (self.on_drop.0)(paths);
                }
                Ok(())
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct DropGuardInner;

    pub fn clipboard_files() -> Option<ClipboardFiles> {
        None
    }
    pub fn clear_clipboard() {}
    pub fn set_replace_flag(_enabled: bool) {}
    pub fn context_menu_installed() -> bool {
        false
    }
    pub fn set_context_menu(_enabled: bool) -> std::io::Result<()> {
        Ok(())
    }

    pub fn system_prefers_dark() -> bool {
        true
    }
    pub fn autostart_enabled() -> bool {
        false
    }
    pub fn set_autostart(_enabled: bool) -> std::io::Result<()> {
        Ok(())
    }
    pub fn register_app_id() {}
    pub fn notify(title: &str, body: &str) {
        tracing::info!(%title, %body, "notification");
    }
    pub fn open_folder(_path: &Path) {}
    pub fn integration_report() -> String {
        "Explorer integration is only available on Windows.".to_string()
    }
    pub fn error_box(title: &str, text: &str) {
        tracing::error!(%title, %text, "error");
    }
    pub fn style_window(_window: &slint::Window) {}
    pub fn install_drop_target(
        _window: &slint::Window,
        _hover: Box<dyn Fn(bool)>,
        _on_drop: Box<dyn Fn(Vec<PathBuf>)>,
    ) -> Option<DropGuardInner> {
        None
    }
}
