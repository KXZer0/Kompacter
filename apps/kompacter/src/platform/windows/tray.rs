//! Where Kompacter's tray icon is, so the flyout opens beside it on whichever edge the
//! taskbar sits, or under a replacement shell's bar. Asked, in order:
//!
//! 1. the shell, for the icon's bounds (`Shell_NotifyIconGetRect`): centred on the icon;
//! 2. the bounds the shell gave last time;
//! 3. the last click on the icon: in the corner of the bar on the click's side;
//! 4. where the icon was seen in an earlier run (saved in the settings), if the screens
//!    are still the same: so the first open after a start already goes there;
//! 5. the taskbar's edge, at its tray end: from Explorer, or else from the shell's tray
//!    window when that is a bar along an edge (a replacement shell's menu bar);
//! 6. the widest bar the work area leaves out.
//!
//! Opened by the shortcut or a notice with the mouse on another monitor, the flyout opens
//! there instead, at the taskbar's tray end, as it always did.
//!
//! Steps 1 and 5 ask the shell. They're skipped when its tray window is missing or
//! doesn't answer within a quarter second, so a busy shell never holds the flyout up;
//! the taskbar is asked about once per open.

use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{
    SHAppBarMessage, Shell_NotifyIconGetRect, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETSTATE,
    ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA, NOTIFYICONIDENTIFIER,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL,
};

use super::super::placement::{self, Along, Edge, Rect, TraySpot};
use super::super::Anchor;

/// The hidden window Slint's tray icon belongs to, and the icon's id on it (Slint 1.19,
/// `i_slint_core::items::system_tray::windows`). Should Slint rename them, the shell
/// can't be asked and the flyout opens from the click on the icon instead.
const TRAY_CLASS: &str = "SlintSystemTrayWindow";
const TRAY_UID: u32 = 1;

/// How long the shell may take to answer before it's left out (a busy or frozen shell
/// would otherwise hold the flyout up).
const SHELL_WAIT_MS: u32 = 250;

/// A click this recent opened the flyout.
const CLICK_OPENS: Duration = Duration::from_secs(2);

thread_local! {
    /// The icon's bounds the last time the shell gave them.
    static LAST_ICON: Cell<Option<Rect>> = const { Cell::new(None) };
    /// The last click on the icon, and when.
    static LAST_CLICK: Cell<Option<((i32, i32), Instant)>> = const { Cell::new(None) };
    /// Where the icon was seen in an earlier run.
    static REMEMBERED: Cell<Option<TraySpot>> = const { Cell::new(None) };
}

/// Where the icon was seen in an earlier run (from the settings).
pub fn remember_tray(spot: Option<TraySpot>) {
    REMEMBERED.set(spot);
}

/// Where the icon was seen in this run: its bounds from the shell, or else the last
/// click on it, with the monitor it was on.
pub fn tray_spot() -> Option<TraySpot> {
    let (at, exact) = match (LAST_ICON.get(), LAST_CLICK.get()) {
        (Some(icon), _) => (icon, true),
        (None, Some(((x, y), _))) => ((x, y, x + 1, y + 1), false),
        (None, None) => return None,
    };
    let monitor = monitor_of(at).and_then(screen)?.monitor;
    Some(TraySpot { at, exact, monitor })
}

/// The icon was clicked: the mouse is on it.
pub fn note_tray_click() {
    if let Some(point) = super::cursor() {
        LAST_CLICK.set(Some((point, Instant::now())));
    }
}

/// The flyout's anchor beside the tray icon (see the module notes).
pub fn tray_anchor() -> Option<Anchor> {
    let cursor = super::cursor()?;
    let here = screen(unsafe { MonitorFromPoint(point(cursor), MONITOR_DEFAULTTONEAREST) })?;
    let click = LAST_CLICK.get();
    let from_tray = click.is_some_and(|(_, at)| at.elapsed() < CLICK_OPENS);
    // Beside the icon when the icon was clicked, or when it's on the monitor in use.
    let usable = |r: Rect| from_tray || monitor_of(r) == Some(here.handle);

    // The shell answers the icon and taskbar questions through its tray window. Ask it
    // nothing unless that window exists and answers, and ask about the taskbar once.
    let shell = shell_window();
    let bar = shell.and_then(|_| taskbar());
    let band_on = |s: &Screen| bar.and_then(|bar| bar.auto_hidden_on(s));

    let asked = shell.and_then(|_| icon_bounds());
    if asked.is_some() {
        LAST_ICON.set(asked);
    }
    for icon in [asked, LAST_ICON.get()].into_iter().flatten() {
        if !usable(icon) {
            continue;
        }
        if let Some(s) = monitor_of(icon).and_then(screen) {
            let band = band_on(&s);
            if let Some(a) = placement::at_icon(icon, band.as_slice(), s.monitor, s.work, s.scale) {
                return Some(a);
            }
        }
    }
    if let Some((p, _)) = click {
        let near = placement::around(p, 1);
        if usable(near) {
            if let Some(s) = monitor_of(near).and_then(screen) {
                let band = band_on(&s);
                if let Some(a) =
                    placement::near_point(p, band.as_slice(), s.monitor, s.work, s.scale)
                {
                    return Some(a);
                }
            }
        }
    }
    if let Some(spot) = REMEMBERED.get() {
        if usable(spot.at) {
            // Only on the same screen as then.
            if let Some(s) = monitor_of(spot.monitor).and_then(screen) {
                if s.monitor == spot.monitor {
                    let band = band_on(&s);
                    if let Some(a) = spot.anchor(band.as_slice(), s.work, s.scale) {
                        return Some(a);
                    }
                }
            }
        }
    }
    let (edge, band) = match (bar, shell) {
        (Some(bar), _) => (bar.edge, bar.auto_hidden_on(&here)),
        (None, Some(hwnd)) => match shell_bar(hwnd, &here) {
            Some((edge, rect)) => (edge, Some(rect)),
            None => (placement::widest_edge(here.monitor, here.work), None),
        },
        (None, None) => (placement::widest_edge(here.monitor, here.work), None),
    };
    placement::anchor(
        edge,
        Along::End,
        band.as_slice(),
        here.monitor,
        here.work,
        here.scale,
    )
}

/// The shell's tray window (Explorer's taskbar, or a replacement shell's), if it is
/// there and answers within `SHELL_WAIT_MS`.
fn shell_window() -> Option<HWND> {
    let class = super::wide("Shell_TrayWnd");
    unsafe {
        let hwnd = FindWindowW(class.as_ptr(), null());
        if hwnd.is_null() {
            return None;
        }
        let mut result = 0;
        let answered = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            SHELL_WAIT_MS,
            &mut result,
        );
        (answered != 0).then_some(hwnd)
    }
}

/// The icon's bounds on screen, from the shell that shows it.
fn icon_bounds() -> Option<Rect> {
    let hwnd = tray_window()?;
    unsafe {
        let mut id: NOTIFYICONIDENTIFIER = std::mem::zeroed();
        id.cbSize = std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32;
        id.hWnd = hwnd;
        id.uID = TRAY_UID;
        let mut r: RECT = std::mem::zeroed();
        if Shell_NotifyIconGetRect(&id, &mut r) < 0 || r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        Some((r.left, r.top, r.right, r.bottom))
    }
}

/// Slint's tray window in this process.
fn tray_window() -> Option<HWND> {
    let class = super::wide(TRAY_CLASS);
    let me = unsafe { GetCurrentProcessId() };
    let mut after: HWND = null_mut();
    loop {
        let hwnd = unsafe { FindWindowExW(null_mut(), after, class.as_ptr(), null()) };
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == me {
            return Some(hwnd);
        }
        after = hwnd;
    }
}

/// The shell's tray window, when it is a bar along an edge of this monitor. Every shell
/// that shows tray icons has one (it's where they are sent): Explorer's taskbar, or a
/// replacement shell's menu bar, which may not answer the taskbar questions.
fn shell_bar(hwnd: HWND, s: &Screen) -> Option<(Edge, Rect)> {
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            return None;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return None;
        }
        let bar = (r.left, r.top, r.right, r.bottom);
        if monitor_of(bar) != Some(s.handle) {
            return None;
        }
        placement::bar_edge(bar, s.monitor).map(|edge| (edge, bar))
    }
}

struct Screen {
    handle: HMONITOR,
    monitor: Rect,
    work: Rect,
    scale: f64,
}

fn point((x, y): (i32, i32)) -> POINT {
    POINT { x, y }
}

/// The monitor showing most of `r`, if any does.
fn monitor_of(r: Rect) -> Option<HMONITOR> {
    let rect = RECT {
        left: r.0,
        top: r.1,
        right: r.2,
        bottom: r.3,
    };
    let handle = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) };
    (!handle.is_null()).then_some(handle)
}

fn screen(handle: HMONITOR) -> Option<Screen> {
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(handle, &mut info) == 0 {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let rect = |r: RECT| (r.left, r.top, r.right, r.bottom);
        Some(Screen {
            handle,
            monitor: rect(info.rcMonitor),
            work: rect(info.rcWork),
            scale: f64::from(dx) / 96.0,
        })
    }
}

/// Explorer's taskbar: its edge, bounds, and whether it auto-hides. `None` without it.
#[derive(Clone, Copy)]
struct Taskbar {
    edge: Edge,
    rect: Rect,
    auto_hide: bool,
}

fn taskbar() -> Option<Taskbar> {
    unsafe {
        let mut abd: APPBARDATA = std::mem::zeroed();
        abd.cbSize = std::mem::size_of::<APPBARDATA>() as u32;
        let auto_hide = SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE != 0;
        if SHAppBarMessage(ABM_GETTASKBARPOS, &mut abd) == 0 {
            return None;
        }
        let edge = match abd.uEdge {
            ABE_TOP => Edge::Top,
            ABE_LEFT => Edge::Left,
            ABE_RIGHT => Edge::Right,
            _ => Edge::Bottom,
        };
        let rect = (abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
        Some(Taskbar {
            edge,
            rect,
            auto_hide,
        })
    }
}

impl Taskbar {
    /// Its bounds when it auto-hides on this monitor: the work area doesn't leave it out,
    /// but the flyout sits where it would above the visible taskbar.
    fn auto_hidden_on(&self, s: &Screen) -> Option<Rect> {
        let r = self.rect;
        let centre = placement::centre(r);
        let on_this =
            unsafe { MonitorFromPoint(point(centre), MONITOR_DEFAULTTONEAREST) } == s.handle;
        if !(self.auto_hide && on_this) {
            return None;
        }
        // Hidden, it can be reported as a sliver: count it at its usual 48 points.
        let full = (48.0 * s.scale) as i32;
        let thick = |n: i32| if n < 20 { full } else { n };
        let (l, t, rr, b) = s.monitor;
        Some(match self.edge {
            Edge::Bottom => (l, b - thick(r.3 - r.1), rr, b),
            Edge::Top => (l, t, rr, t + thick(r.3 - r.1)),
            Edge::Left => (l, t, l + thick(r.2 - r.0), b),
            Edge::Right => (rr - thick(r.2 - r.0), t, rr, b),
        })
    }
}
