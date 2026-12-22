//! The global shortcut and the paste guard.
//!
//! One background thread owns both: the shortcut is a registered hotkey and the guard
//! a low-level keyboard hook (installed only while the guard is on). Both need a
//! message loop, which that thread runs. The UI thread talks to it with thread messages.

use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{clipboard_files, clipboard_seq, window_executable};
use crate::platform::{chat_app, InputEvent, PasteTarget};

static ON_INPUT: OnceLock<Box<dyn Fn(InputEvent) + Send + Sync>> = OnceLock::new();
static INPUT_THREAD: AtomicU32 = AtomicU32::new(0);
static GUARD_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);
/// Clipboard change count, the limits it was checked against, and the too-big files on it
/// (empty: none), so repeated Ctrl+V doesn't read the clipboard each time.
type Seen = (u32, (u64, Option<u64>), Vec<PathBuf>);
static GUARD_SEEN: Mutex<Option<Seen>> = Mutex::new(None);

const WM_APP: u32 = 0x8000;
const MSG_SHORTCUT: u32 = WM_APP + 1;
const MSG_GUARD: u32 = WM_APP + 2;

fn emit(e: InputEvent) {
    if let Some(f) = ON_INPUT.get() {
        f(e);
    }
}

/// Start the input thread. `on_event` runs on that thread; keep it quick.
pub fn start_input(on_event: impl Fn(InputEvent) + Send + Sync + 'static) {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMessageW, PeekMessageW, SetWindowsHookExW, UnhookWindowsHookEx, MSG, PM_NOREMOVE,
        WH_KEYBOARD_LL, WM_HOTKEY, WM_USER,
    };
    if ON_INPUT.set(Box::new(on_event)).is_err() {
        return;
    }
    let (ready, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let mut msg: MSG = std::mem::zeroed();
        // Makes this thread's message queue, so posts to it work from now on.
        PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
        INPUT_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let _ = ready.send(());
        let mut hook: windows_sys::Win32::UI::WindowsAndMessaging::HHOOK = null_mut();
        let mut have_key = false;
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            match msg.message {
                WM_HOTKEY => emit(InputEvent::Shortcut),
                MSG_SHORTCUT => {
                    if have_key {
                        UnregisterHotKey(null_mut(), 1);
                        have_key = false;
                    }
                    if msg.lParam != 0 {
                        have_key = RegisterHotKey(
                            null_mut(),
                            1,
                            msg.wParam as u32 | MOD_NOREPEAT,
                            msg.lParam as u32,
                        ) != 0;
                        emit(InputEvent::ShortcutTaken(!have_key));
                    } else {
                        emit(InputEvent::ShortcutTaken(false));
                    }
                }
                MSG_GUARD => {
                    let on = msg.wParam != 0;
                    if on && hook.is_null() {
                        hook = SetWindowsHookExW(
                            WH_KEYBOARD_LL,
                            Some(guard_proc),
                            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null()),
                            0,
                        );
                    } else if !on && !hook.is_null() {
                        UnhookWindowsHookEx(hook);
                        hook = null_mut();
                    }
                }
                _ => {}
            }
        }
    });
    let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
}

fn post(msg: u32, w: usize, l: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
    let t = INPUT_THREAD.load(Ordering::SeqCst);
    if t != 0 {
        unsafe { PostThreadMessageW(t, msg, w, l) };
    }
}

/// Register the global shortcut: (modifiers, virtual key), or None for no shortcut.
/// The answer comes back as `InputEvent::ShortcutTaken`.
pub fn set_shortcut(key: Option<(u32, u32)>) {
    let (mods, vk) = key.unwrap_or((0, 0));
    post(MSG_SHORTCUT, mods as usize, vk as isize);
}

/// Turn the paste guard on or off; `discord_limit` is the Discord limit in bytes (the
/// user's Discord tier). Other chat apps use their own preset's limit.
pub fn set_guard(on: bool, discord_limit: u64) {
    GUARD_LIMIT.store(discord_limit, Ordering::SeqCst);
    post(MSG_GUARD, on as usize, 0);
}

/// The chat app in front, and its limit in bytes.
fn chat_in_front(
    h: windows_sys::Win32::Foundation::HWND,
) -> Option<(&'static str, kompacter_core::size::Preset)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let mut title = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, title.as_mut_ptr(), title.len() as i32) };
    let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
    let app = chat_app(&window_executable(h).unwrap_or_default(), &title)?;
    let limit = match app {
        "discord" => kompacter_core::size::Preset {
            bytes: GUARD_LIMIT.load(Ordering::SeqCst),
            media_bytes: None,
            ..*kompacter_core::size::preset("discord")?
        },
        id => *kompacter_core::size::preset(id)?,
    };
    Some((app, limit))
}

/// The files on the clipboard if any of them is over `limit` (else empty).
fn too_big_on_clipboard(limit: kompacter_core::size::Preset) -> Vec<PathBuf> {
    let seq = clipboard_seq();
    let key = (limit.bytes, limit.media_bytes);
    let mut seen = GUARD_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, l, files)) = seen.as_ref() {
        if *s == seq && *l == key {
            return files.clone();
        }
    }
    let files = clipboard_files();
    let over = files
        .iter()
        .any(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > limit.limit_for(p)));
    let files = if over { files } else { Vec::new() };
    *seen = Some((seq, key, files.clone()));
    files
}

unsafe extern "system" fn guard_proc(code: i32, wp: usize, lp: isize) -> isize {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_V,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        WM_KEYDOWN, WM_SYSKEYDOWN,
    };
    unsafe {
        if code == HC_ACTION as i32 && (wp == WM_KEYDOWN as usize || wp == WM_SYSKEYDOWN as usize) {
            let kb = &*(lp as *const KBDLLHOOKSTRUCT);
            let down = |vk: u16| GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0;
            if kb.vkCode == VK_V as u32
                && kb.flags & LLKHF_INJECTED == 0
                && down(VK_CONTROL)
                && !down(VK_MENU)
            {
                let front = GetForegroundWindow();
                let chat = if front.is_null() {
                    None
                } else {
                    chat_in_front(front)
                };
                if let Some((app, limit)) = chat {
                    let files = too_big_on_clipboard(limit);
                    if !files.is_empty() {
                        emit(InputEvent::Guard {
                            files,
                            target: PasteTarget::Window(front as isize),
                            app,
                        });
                        return 1; // The chat app never sees this paste.
                    }
                }
            }
        }
        CallNextHookEx(null_mut(), code, wp, lp)
    }
}

/// Bring a window to the front (Kompacter is in front, so Windows allows it).
pub fn focus_window(window: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    unsafe { SetForegroundWindow(window as _) };
}

/// The window in front.
pub fn foreground_window() -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe { GetForegroundWindow() as isize }
}

/// Press Ctrl+V for the window in front (marked as injected, so the guard lets it by).
pub fn send_paste() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_V,
    };
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let keys = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    unsafe {
        SendInput(
            keys.len() as u32,
            keys.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}
