//! Native Windows shell, input, and window integration.

pub mod clipboard_watch;
mod flyout;
mod input;
pub(super) mod preview_audio;
mod tray;

pub(super) use flyout::frame;
pub use flyout::{apply_frame, clip_flyout_input, flyout_owner, resize_flyout};
pub use input::{
    focus_window, foreground_window, send_paste, set_guard, set_shortcut, start_input,
};
pub use tray::{note_tray_click, remember_tray, tray_anchor, tray_spot};

use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, POINT, RECT,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, SHFileOperationW, DROPFILES, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FO_DELETE, HDROP, SHFILEOPSTRUCTW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

const CF_HDROP: u32 = 15;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The clipboard can be briefly held by another app; retry a few times.
fn open_clipboard() -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}

/// Files copied in Explorer (empty if the clipboard holds no files).
pub fn clipboard_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) == 0 || !open_clipboard() {
            return out;
        }
        let h = GetClipboardData(CF_HDROP) as HDROP;
        if !h.is_null() {
            let n = DragQueryFileW(h, u32::MAX, null_mut(), 0);
            for i in 0..n {
                let len = DragQueryFileW(h, i, null_mut(), 0) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32);
                buf.truncate(len);
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
        }
        CloseClipboard();
    }
    out
}

/// Put files on the clipboard the way Explorer does, so Ctrl+V pastes the file itself
/// (in Discord, a chat, or a folder).
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    let header = std::mem::size_of::<DROPFILES>();
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, header + list.len() * 2);
        if h.is_null() {
            return Err("out of memory".into());
        }
        let p = GlobalLock(h) as *mut u8;
        let df = p as *mut DROPFILES;
        (*df).pFiles = header as u32;
        (*df).fWide = 1;
        std::ptr::copy_nonoverlapping(list.as_ptr(), p.add(header) as *mut u16, list.len());
        GlobalUnlock(h);

        // "Copy, not move", for apps that paste files.
        let effect = GlobalAlloc(GMEM_MOVEABLE, 4);
        if !effect.is_null() {
            *(GlobalLock(effect) as *mut u32) = 1; // DROPEFFECT_COPY
            GlobalUnlock(effect);
        }

        if !open_clipboard() {
            GlobalFree(h);
            return Err("the clipboard is busy".into());
        }
        EmptyClipboard();
        let ok = !SetClipboardData(CF_HDROP, h).is_null();
        if !ok {
            GlobalFree(h);
        }
        let fmt = RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr());
        if !effect.is_null() && (fmt == 0 || SetClipboardData(fmt, effect).is_null()) {
            GlobalFree(effect);
        }
        CloseClipboard();
        if ok {
            Ok(())
        } else {
            Err("couldn't put the file on the clipboard".into())
        }
    }
}

/// Mouse position on screen, in physical pixels.
pub fn cursor() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut pt) } != 0).then_some((pt.x, pt.y))
}

/// The notification area's icon size in pixels for the primary screen's current scale
/// (16 at 100 % scaling, 24 at 150 %, 32 at 200 %). The shell scales whatever the tray
/// gets to this size. The system DPI stays what it was when Kompacter started, so the
/// screen's own is asked each time the icon is drawn: a new scale applies right away.
pub fn tray_icon_px() -> u32 {
    use windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    let px = unsafe {
        // The tray lives on the primary screen's taskbar, whose corner is (0, 0).
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut dpi, mut dpi_y) = (0u32, 0u32);
        if primary.is_null()
            || GetDpiForMonitor(primary, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) != 0
            || dpi == 0
        {
            dpi = GetDpiForSystem();
        }
        GetSystemMetricsForDpi(SM_CXSMICON, dpi)
    };
    u32::try_from(px).ok().filter(|&px| px > 0).unwrap_or(16)
}

/// False when "Animation effects" is turned off in Windows settings.
pub fn animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut on: i32 = 1;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut on as *mut i32 as *mut _,
            0,
        );
    }
    on != 0
}

/// The icon Windows shows for this file or folder in Explorer (48 px), as straight RGBA.
pub fn file_icon(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
    };

    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 && hr != RPC_E_CHANGED_MODE {
        return None;
    }
    let result = shell_icon(path);
    if hr >= 0 {
        unsafe { CoUninitialize() };
    }
    result
}

fn shell_icon(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::core::{IUnknown_Vtbl, GUID};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows_sys::Win32::UI::Controls::{ImageList_GetIcon, ILD_TRANSPARENT};
    use windows_sys::Win32::UI::Shell::{
        SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_SYSICONINDEX, SHIL_EXTRALARGE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    // IImageList
    const IID: GUID = GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);
    unsafe {
        let mut fi: SHFILEINFOW = std::mem::zeroed();
        let w = wide(path);
        if SHGetFileInfoW(
            w.as_ptr(),
            0,
            &mut fi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        ) == 0
        {
            return None;
        }
        let mut list: *mut std::ffi::c_void = null_mut();
        if SHGetImageList(SHIL_EXTRALARGE as i32, &IID, &mut list) != 0 || list.is_null() {
            return None;
        }
        let icon = ImageList_GetIcon(list as _, fi.iIcon, ILD_TRANSPARENT);
        let vtable = *list.cast::<*const IUnknown_Vtbl>();
        ((*vtable).Release)(list);
        if icon.is_null() {
            return None;
        }
        let mut ii: ICONINFO = std::mem::zeroed();
        let ok = GetIconInfo(icon, &mut ii) != 0;
        let out = if ok && !ii.hbmColor.is_null() {
            let mut bm: BITMAP = std::mem::zeroed();
            GetObjectW(
                ii.hbmColor,
                std::mem::size_of::<BITMAP>() as i32,
                &mut bm as *mut _ as *mut _,
            );
            let (iw, ih) = (bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1));
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: iw as i32,
                biHeight: -(ih as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                ..std::mem::zeroed()
            };
            let mut px = vec![0u8; (iw * ih * 4) as usize];
            let dc = CreateCompatibleDC(null_mut());
            let got = GetDIBits(
                dc,
                ii.hbmColor,
                0,
                ih,
                px.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            DeleteDC(dc);
            // BGRA → RGBA. Old-style icons have no alpha: then everything is opaque.
            let has_alpha = px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                if !has_alpha {
                    p[3] = 255;
                }
            }
            (got != 0).then_some((iw, ih, px))
        } else {
            None
        };
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask);
        }
        DestroyIcon(icon);
        out
    }
}

/// The file name of the program that owns window `h` ("Discord.exe").
fn window_executable(h: windows_sys::Win32::Foundation::HWND) -> Option<String> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(p);
        if ok == 0 {
            return None;
        }
        Path::new(&String::from_utf16_lossy(&buf[..len as usize]))
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
    }
}

/// Exclude the shell and file dialogs from fullscreen detection.
pub fn browsing_files() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetClassNameW, GetForegroundWindow, GA_ROOTOWNER,
    };
    unsafe {
        let h = GetForegroundWindow();
        if h.is_null() {
            return true; // Focus is between windows.
        }
        let owner = GetAncestor(h, GA_ROOTOWNER);
        [h, owner].into_iter().filter(|w| !w.is_null()).any(|w| {
            let mut buf = [0u16; 64];
            let n = GetClassNameW(w, buf.as_mut_ptr(), buf.len() as i32);
            matches!(
                String::from_utf16_lossy(&buf[..n.max(0) as usize]).as_str(),
                "CabinetWClass"
                    | "ExploreWClass"
                    | "#32770"
                    | "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
            )
        }) || window_executable(h).is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
            || shell_window(h)
    }
}

/// `h` belongs to the program that is the shell, whichever that is: the one that registered
/// the shell window, or that has the taskbar other programs send their tray icons to. A
/// replacement shell's desktop covers the screen without being a full-screen app.
fn shell_window(h: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetShellWindow, GetWindowThreadProcessId,
    };
    let process = |w: windows_sys::Win32::Foundation::HWND| {
        let mut pid = 0;
        if !w.is_null() {
            unsafe { GetWindowThreadProcessId(w, &mut pid) };
        }
        (pid != 0).then_some(pid)
    };
    let shells = unsafe {
        [
            GetShellWindow(),
            FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()),
        ]
    };
    process(h).is_some_and(|pid| shells.into_iter().any(|shell| process(shell) == Some(pid)))
}

/// Open a folder in whatever this user's file manager is.
pub fn open(path: &Path) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let path = wide(path);
    unsafe {
        ShellExecuteW(
            null_mut(),
            null(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// A popup or picker owned by this process can take focus from the main window.
pub fn app_is_foreground() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

pub fn left_mouse_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    (unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) }) < 0
}

/// Move a file or folder to the Recycle Bin.
pub fn recycle(path: &Path) -> Result<(), String> {
    let mut from = wide(path);
    from.push(0); // the API takes a double-terminated list
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;
    match unsafe { SHFileOperationW(&mut op) } {
        0 if op.fAnyOperationsAborted == 0 => Ok(()),
        code => Err(format!("error {code}")),
    }
}

/// Start Kompacter (quietly, in the tray) when Windows starts.
pub fn set_start_with_windows(on: bool) {
    let key = wide(RUN_KEY);
    let name = wide("Kompacter");
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let cmd = wide(format!("\"{}\" --tray", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                cmd.as_ptr() as *const _,
                (cmd.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

/// Whether the start-with-Windows entry exists (it can be removed in Task Manager).
pub fn starts_with_windows() -> bool {
    let key = wide(RUN_KEY);
    let name = wide("Kompacter");
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        ) == 0
    }
}

/// "Kompact" in Explorer's right-click menu, for files and for folders. Per user, no
/// admin. (Windows 11 lists it under "Show more options".)
const MENU_KEYS: [&str; 2] = [
    r"Software\Classes\*\shell\Kompacter",
    r"Software\Classes\Directory\shell\Kompacter",
];

fn set_string(key: &str, name: Option<&str>, value: &str) {
    let (key, value) = (wide(key), wide(value));
    let name = name.map(wide);
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ref().map_or(null(), |n| n.as_ptr()),
            REG_SZ,
            value.as_ptr() as *const _,
            (value.len() * 2) as u32,
        );
    }
}

/// Add or remove the right-click entry. Adding again refreshes the exe's path.
pub fn set_explorer_menu(on: bool) {
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.display().to_string();
    for key in MENU_KEYS {
        if on {
            set_string(key, None, "Kompact");
            set_string(key, Some("Icon"), &exe);
            set_string(
                &format!("{key}\\command"),
                None,
                &format!("\"{exe}\" \"%1\""),
            );
        } else {
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) };
        }
    }
}

/// Where Windows 11 remembers, per tray icon, whether it sits next to the clock or in
/// the hidden "^" overflow. Settings → Taskbar → "Other system tray icons" edits this.
const TRAY_ICONS: &str = r"Control Panel\NotifyIconSettings";

/// Registry paths of Kompacter's own entries in that list (an old install folder can
/// leave a second one). Empty on Windows 10, or before the icon was ever shown.
fn tray_entries() -> Vec<Vec<u16>> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, KEY_READ,
    };
    let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let value = wide("ExecutablePath");
    unsafe {
        let mut root: HKEY = null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(TRAY_ICONS).as_ptr(),
            0,
            KEY_READ,
            &mut root,
        ) != 0
        {
            return out;
        }
        for index in 0.. {
            let mut id = [0u16; 64];
            let mut id_len = id.len() as u32;
            if RegEnumKeyExW(
                root,
                index,
                id.as_mut_ptr(),
                &mut id_len,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            ) != 0
            {
                break;
            }
            let mut path = [0u16; 1024];
            let mut bytes = (path.len() * 2) as u32;
            if RegGetValueW(
                root,
                id.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                path.as_mut_ptr() as *mut _,
                &mut bytes,
            ) != 0
            {
                continue;
            }
            let chars = (bytes as usize / 2).saturating_sub(1).min(path.len());
            let path = String::from_utf16_lossy(&path[..chars]);
            // The folder part can be written as a known-folder id, so match the name.
            let ours = path
                .rsplit('\\')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(&exe));
            if ours {
                let id = String::from_utf16_lossy(&id[..id_len as usize]);
                out.push(wide(format!("{TRAY_ICONS}\\{id}")));
            }
        }
        RegCloseKey(root);
    }
    out
}

/// Is the tray icon next to the clock (`true`) or tucked into the "^" overflow
/// (`false`)? `None` when Windows doesn't say.
pub fn tray_pinned() -> Option<bool> {
    let entries = tray_entries();
    if entries.is_empty() {
        return None;
    }
    let name = wide("IsPromoted");
    Some(entries.iter().any(|key| {
        let mut value: u32 = 0;
        let mut size = 4u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                0x0000_0010, // RRF_RT_REG_DWORD
                null_mut(),
                &mut value as *mut u32 as *mut _,
                &mut size,
            );
        }
        value == 1
    }))
}

/// Move the tray icon next to the clock, or back into the overflow. Windows gives apps
/// no official call for this, so it flips the same per-user switch its Settings page
/// does. False when that switch isn't there (the caller then opens that page).
pub fn set_tray_pinned(on: bool) -> bool {
    use windows_sys::Win32::System::Registry::REG_DWORD;
    let entries = tray_entries();
    let name = wide("IsPromoted");
    let value = u32::from(on);
    !entries.is_empty()
        && entries.iter().all(|key| unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_DWORD,
                &value as *const u32 as *const _,
                4,
            ) == 0
        })
}

/// Settings → Personalisation → Taskbar, where "Other system tray icons" lives.
pub fn open_taskbar_settings() {
    let _ = std::process::Command::new("explorer")
        .arg("ms-settings:taskbar")
        .spawn();
}

/// Windows app theme: true when apps are set to dark.
pub fn system_dark() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut value: u32 = 1;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            0x0000_0010, // RRF_RT_REG_DWORD
            null_mut(),
            &mut value as *mut u32 as *mut _,
            &mut size,
        );
    }
    value == 0
}

/// Videos folder (follows OneDrive or other redirection).
pub fn videos_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Videos, SHGetKnownFolderPath};
    unsafe {
        let mut p: *mut u16 = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Videos, 0, null_mut(), &mut p) != 0 || p.is_null() {
            return None;
        }
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let path = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
            p, len,
        )));
        CoTaskMemFree(p as *const _);
        Some(path)
    }
}

const SHOW_EVENT: &str = "Local\\KompacterShow";

/// The "Kompacter is running" mutex this copy holds, until `release_instance`.
static INSTANCE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// True if this is the only Kompacter running. If another one is already running,
/// asks it to open its window and returns false.
pub fn first_instance() -> bool {
    unsafe {
        let m = CreateMutexW(null(), 0, wide("Local\\KompacterRunning").as_ptr());
        if !m.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let e = OpenEventW(EVENT_MODIFY_STATE, 0, wide(SHOW_EVENT).as_ptr());
            if !e.is_null() {
                SetEvent(e);
                CloseHandle(e);
            }
            return false;
        }
        // Held until this copy quits (`release_instance`).
        INSTANCE.store(m as isize, std::sync::atomic::Ordering::Relaxed);
        true
    }
}

/// Lets the next Kompacter start: called as this one quits, before anything that could
/// keep the process around. A copy that lingered while still holding the mutex would
/// take every later launch's "open your window" request and show nothing.
pub fn release_instance() {
    let m = INSTANCE.swap(0, std::sync::atomic::Ordering::Relaxed);
    if m != 0 {
        unsafe { CloseHandle(m as _) };
    }
}

/// Like `first_instance`, for a copy started by "Restart": the old copy is closing, so
/// wait up to ten seconds for it instead of asking it to show. False if it never closed.
pub fn wait_first_instance() -> bool {
    for _ in 0..100 {
        unsafe {
            let m = CreateMutexW(null(), 0, wide("Local\\KompacterRunning").as_ptr());
            if m.is_null() {
                return false;
            }
            if GetLastError() != ERROR_ALREADY_EXISTS {
                // Ours now, until this copy quits (`release_instance`).
                INSTANCE.store(m as isize, std::sync::atomic::Ordering::Relaxed);
                return true;
            }
            CloseHandle(m);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Calls `on_show` whenever a second launch asks this one to open its window.
pub fn listen_for_show(on_show: impl Fn() + Send + 'static) {
    let e = unsafe { CreateEventW(null(), 0, 0, wide(SHOW_EVENT).as_ptr()) };
    if e.is_null() {
        return;
    }
    let e = e as usize;
    std::thread::spawn(move || loop {
        if unsafe { WaitForSingleObject(e as _, INFINITE) } != 0 {
            return;
        }
        on_show();
    });
}

/// Whether `path` is on a network share (a UNC path or a mapped drive), where
/// file-change events may miss what other computers write.
pub fn network_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = wide(format!("{}:\\", letter as char));
                unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
            }
            _ => false,
        },
        _ => false,
    }
}

/// Changes whenever anything is copied.
pub fn clipboard_seq() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// A full-screen app (usually a game) is in front: don't pop up over it.
pub fn fullscreen_in_front() -> bool {
    use windows_sys::Win32::Graphics::Gdi::MonitorFromWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    unsafe {
        let h = GetForegroundWindow();
        if h.is_null() || browsing_files() {
            return false;
        }
        let mut r: RECT = std::mem::zeroed();
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetWindowRect(h, &mut r) == 0 || GetMonitorInfoW(mon, &mut info) == 0 {
            return false;
        }
        let m = info.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}
