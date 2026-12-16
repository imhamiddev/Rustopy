//! Experimental: take over Ctrl+V in Explorer and on the desktop.
//!
//! A low-level keyboard hook watches for Ctrl+V. When the foreground window is
//! an Explorer file list (or the desktop), the clipboard holds files and the
//! target folder is a real file-system folder, the keystroke is swallowed and
//! the paste is handed to Rustopy. In every other situation, and whenever
//! anything goes wrong, the key passes through so Explorer pastes as usual.

use crate::platform::ClipboardFiles;
use std::path::PathBuf;

/// A paste Rustopy should perform instead of Explorer.
#[derive(Clone, Debug)]
pub struct PasteRequest {
    pub dest: PathBuf,
    pub files: ClipboardFiles,
}

pub use imp::ExplorerHook;

/// Installs the hook. `handler` runs on the hook's own thread.
pub fn start(handler: impl Fn(PasteRequest) + Send + Sync + 'static) -> Option<ExplorerHook> {
    imp::start(Box::new(handler))
}

#[cfg(windows)]
mod imp {
    use super::PasteRequest;
    use crate::platform;
    use std::sync::mpsc;
    use std::sync::Mutex;
    use std::time::Duration;
    use std::mem::ManuallyDrop;
    use windows::core::Interface;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, IWebBrowserApp,
        SHGetKnownFolderPath, SHGetPathFromIDListW, ShellWindows, KF_FLAG_DEFAULT, SID_STopLevelBrowser,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetAncestor, GetClassNameW, GetForegroundWindow,
        GetGUIThreadInfo, GetMessageW, GetWindowThreadProcessId, IsChild, PostThreadMessageW,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, GA_ROOT, GUITHREADINFO, HC_ACTION,
        KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT,
    };

    type Handler = Box<dyn Fn(PasteRequest) + Send + Sync>;
    static HANDLER: Mutex<Option<Handler>> = Mutex::new(None);

    pub struct ExplorerHook {
        thread_id: u32,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for ExplorerHook {
        fn drop(&mut self) {
            // SAFETY: asks the hook thread to leave its message loop.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
            if let Ok(mut h) = HANDLER.lock() {
                *h = None;
            }
        }
    }

    pub fn start(handler: Handler) -> Option<ExplorerHook> {
        *HANDLER.lock().ok()? = Some(handler);
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("rustopy-explorer-hook".into())
            .spawn(move || run_hook_thread(tx))
            .ok()?;
        let thread_id = rx.recv_timeout(Duration::from_secs(3)).ok().filter(|id| *id != 0)?;
        Some(ExplorerHook { thread_id, join: Some(join) })
    }

    fn run_hook_thread(tx: mpsc::Sender<u32>) {
        // SAFETY: the hook is installed, pumped and removed on this one thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let module = GetModuleHandleW(None).ok().map(|m| m.into());
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) {
                Ok(hook) => {
                    let _ = tx.send(GetCurrentThreadId());
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = UnhookWindowsHookEx(hook);
                }
                Err(e) => {
                    tracing::error!(error = %e, "could not install the keyboard hook");
                    let _ = tx.send(0);
                }
            }
            CoUninitialize();
        }
    }

    fn pressed(vk: u16) -> bool {
        // SAFETY: plain state query.
        unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 && wparam.0 as u32 == WM_KEYDOWN {
            // A panic must never unwind into the OS.
            let swallow = std::panic::catch_unwind(|| {
                // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
                let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
                key.vkCode == VK_V.0 as u32
                    && key.flags.0 & LLKHF_INJECTED.0 == 0
                    && pressed(VK_CONTROL.0)
                    && !pressed(VK_SHIFT.0)
                    && !pressed(VK_MENU.0)
                    && !pressed(VK_LWIN.0)
                    && !pressed(VK_RWIN.0)
                    && intercept()
            })
            .unwrap_or(false);
            if swallow {
                return LRESULT(1);
            }
        }
        // SAFETY: forwards to the next hook in the chain.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Decides whether this Ctrl+V is ours; if so dispatches it.
    fn intercept() -> bool {
        let Some(dest) = target_folder() else { return false };
        let Some(files) = platform::clipboard_files() else { return false };
        let kind = files.kind;
        let handled = match HANDLER.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(handler) => {
                    handler(PasteRequest { dest, files });
                    true
                }
                None => false,
            },
            Err(_) => false,
        };
        if handled && kind == rustopy_core::JobKind::Move {
            platform::clear_clipboard(); // like Explorer after pasting cut files
        }
        handled
    }

    fn class_name(hwnd: HWND) -> String {
        let mut buf = [0u16; 128];
        // SAFETY: buffer is valid for its length.
        let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// The folder a paste would go to, if it is a real folder we may take over.
    fn target_folder() -> Option<std::path::PathBuf> {
        // SAFETY: Win32 queries on the foreground window.
        unsafe {
            let foreground = GetForegroundWindow();
            if foreground.0.is_null() {
                return None;
            }
            let thread = GetWindowThreadProcessId(foreground, None);
            let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            GetGUIThreadInfo(thread, &mut info).ok()?;
            let focus = info.hwndFocus;
            if focus.0.is_null() {
                return None;
            }
            // Only the file list: never text boxes such as rename or the address bar.
            if !matches!(
                class_name(focus).as_str(),
                "DirectUIHWND" | "SysListView32" | "SHELLDLL_DefView" | "FolderView"
            ) {
                return None;
            }
            match class_name(foreground).as_str() {
                "CabinetWClass" => explorer_folder(GetAncestor(foreground, GA_ROOT), focus),
                "Progman" | "WorkerW" => desktop_folder(),
                _ => None,
            }
        }
    }

    /// A `VT_I4` VARIANT, as `IShellWindows::Item` wants its index.
    fn variant_i4(value: i32) -> VARIANT {
        let mut variant = VARIANT::default();
        variant.Anonymous.Anonymous = ManuallyDrop::new(VARIANT_0_0 {
            vt: VT_I4,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 { lVal: value },
        });
        variant
    }

    unsafe fn desktop_folder() -> Option<std::path::PathBuf> {
        let path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        text.map(std::path::PathBuf::from)
    }

    /// Asks Explorer which folder the tab that owns `focus` is showing.
    unsafe fn explorer_folder(top: HWND, focus: HWND) -> Option<std::path::PathBuf> {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let count = windows.Count().ok()?;
        for i in 0..count {
            let Ok(dispatch) = windows.Item(&variant_i4(i)) else { continue };
            let Ok(app) = dispatch.cast::<IWebBrowserApp>() else { continue };
            let Ok(hwnd) = app.HWND() else { continue };
            if hwnd.0 as isize != top.0 as isize {
                continue;
            }
            let Ok(provider) = app.cast::<IServiceProvider>() else { continue };
            let Ok(browser) = provider.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else { continue };
            let Ok(view) = browser.QueryActiveShellView() else { continue };
            // With tabs, several entries share one top-level window: pick the
            // one whose file view contains the focused control.
            let Ok(view_hwnd) = view.GetWindow() else { continue };
            if view_hwnd != focus && !IsChild(view_hwnd, focus).as_bool() {
                continue;
            }
            let folder_view: IFolderView = view.cast().ok()?;
            let persist: IPersistFolder2 = folder_view.GetFolder().ok()?;
            let pidl = persist.GetCurFolder().ok()?;
            let mut buf = [0u16; 260];
            let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
            CoTaskMemFree(Some(pidl as *const _));
            if !ok {
                return None; // virtual folder (This PC, Recycle Bin, search, ...)
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        None
    }
}

#[cfg(not(windows))]
mod imp {
    use super::PasteRequest;

    pub struct ExplorerHook;

    pub fn start(_handler: Box<dyn Fn(PasteRequest) + Send + Sync>) -> Option<ExplorerHook> {
        None
    }
}
