//! The flyout's native window: what kind of window it tells Windows it is, who draws its
//! edge, and its bounds.
//!
//! Everything that decorates, tiles or lists windows (Windows itself, a replacement shell,
//! a tiling window manager, a border or shadow tool) goes by a window's styles and its
//! rectangle. So both have to be true: the flyout is styled as the popup it is, not as an
//! application window with a hidden title bar, and wherever something other than Explorer
//! is the shell the window is exactly the panel, with no see-through margin around it for
//! an outline or a shadow to trace.

use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use super::{wide, window_executable};
use crate::platform::Frame;

/// Identifies `flyout_proc` among the window's subclasses.
const SUBCLASS: usize = 0x4b4f4d50;

/// Who draws the flyout's edge right now. Under Explorer, Kompacter: nothing else touches a
/// popup there. Under any other shell, or none, that can't be known, so the window is
/// left as plain as a window can be and fits whatever is drawn around it.
pub fn frame() -> Frame {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetShellWindow;
    let shell = unsafe { GetShellWindow() };
    let explorer = !shell.is_null()
        && window_executable(shell).is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"));
    if explorer {
        Frame::Floating
    } else {
        Frame::Window
    }
}

/// Makes the native window match `frame`. Returns whether Windows draws the edge of a
/// `Frame::Window` (rounded, outlined and shadowed, from Windows 11 on). Safe to repeat.
pub fn apply_frame(hwnd: isize, frame: Frame) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE,
        DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        DWMWCP_ROUND,
    };
    use windows_sys::Win32::Graphics::Gdi::SetWindowRgn;
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
    let window = hwnd as HWND;
    let floating = frame == Frame::Floating;
    let set = |attribute: i32, value: u32| unsafe {
        DwmSetWindowAttribute(
            window,
            attribute as u32,
            &value as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        ) >= 0
    };
    unsafe {
        SetWindowSubclass(window, Some(flyout_proc), SUBCLASS, usize::from(floating));
        restyle(window);
        see_through(window, floating);
        if !floating {
            // Windows doesn't round or shadow a window that has a region.
            SetWindowRgn(window, null_mut(), 1);
        }
    }
    // No show and hide animation on top of ours.
    set(DWMWA_TRANSITIONS_FORCEDISABLED, 1);
    let (corners, border) = if floating {
        (DWMWCP_DONOTROUND, DWMWA_COLOR_NONE)
    } else {
        (DWMWCP_ROUND, DWMWA_COLOR_DEFAULT)
    };
    set(DWMWA_BORDER_COLOR, border);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, corners as u32) && !floating
}

/// Whether the window's alpha channel is used (an empty blur region asks for that).
unsafe fn see_through(window: HWND, on: bool) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmEnableBlurBehindWindow, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND,
    };
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
    unsafe {
        let region = CreateRectRgn(0, 0, -1, -1);
        let blur = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: i32::from(on),
            hRgnBlur: region,
            fTransitionOnMaximized: 0,
        };
        DwmEnableBlurBehindWindow(window, &blur);
        DeleteObject(region);
    }
}

/// The styles of a popup panel, from the ones winit gives every window: it keeps the title
/// bar, sizing border and buttons of an application window even when it draws none, and
/// that is what other programs take the flyout for.
fn panel_style(style: u32) -> u32 {
    let application = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
    style & !application | WS_POPUP
}

fn panel_ex_style(style: u32) -> u32 {
    style & !(WS_EX_APPWINDOW | WS_EX_WINDOWEDGE) | WS_EX_TOOLWINDOW
}

/// Gives the window the styles above now; `flyout_proc` keeps them when winit sets its own.
unsafe fn restyle(window: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER,
    };
    unsafe {
        let (style, ex) = (
            GetWindowLongW(window, GWL_STYLE) as u32,
            GetWindowLongW(window, GWL_EXSTYLE) as u32,
        );
        let (panel, panel_ex) = (panel_style(style), panel_ex_style(ex));
        if (style, ex) == (panel, panel_ex) {
            return;
        }
        SetWindowLongW(window, GWL_STYLE, panel as i32);
        SetWindowLongW(window, GWL_EXSTYLE, panel_ex as i32);
        SetWindowPos(
            window,
            null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

/// `floating`: whether the window is a `Frame::Floating` one.
unsafe extern "system" fn flyout_proc(
    hwnd: HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    floating: usize,
) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        STYLESTRUCT, WM_DWMCOMPOSITIONCHANGED, WM_NCACTIVATE, WM_NCDESTROY, WM_NCPAINT,
        WM_STYLECHANGING,
    };
    match message {
        // Forward activation to winit, but tell DefWindowProc to skip the native frame:
        // with a window region it would paint a classic one on focus loss.
        WM_NCACTIVATE => unsafe { DefSubclassProc(hwnd, message, wparam, -1) },
        WM_NCPAINT if floating != 0 => 0,
        WM_STYLECHANGING => unsafe {
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            // SAFETY: this message's lparam is a STYLESTRUCT the receiver may change.
            let change = &mut *(lparam as *mut STYLESTRUCT);
            match wparam as i32 {
                GWL_STYLE => change.styleNew = panel_style(change.styleNew),
                GWL_EXSTYLE => change.styleNew = panel_ex_style(change.styleNew),
                _ => {}
            }
            result
        },
        // The compositor started again and forgot the window's alpha channel.
        WM_DWMCOMPOSITIONCHANGED => unsafe {
            see_through(hwnd, floating != 0);
            DefSubclassProc(hwnd, message, wparam, lparam)
        },
        WM_NCDESTROY => unsafe {
            RemoveWindowSubclass(hwnd, Some(flyout_proc), id);
            DefSubclassProc(hwnd, message, wparam, lparam)
        },
        _ => unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
    }
}

/// A hidden window of Kompacter's own that owns the flyout (made once, never shown).
/// Windows that have an owner aren't app windows, so taskbars, docks and Alt+Tab leave
/// the flyout out under Explorer and replacement shells alike. It's in the same
/// process and thread as the flyout, so nothing is tied to another program.
pub fn flyout_owner() -> Option<isize> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
    static OWNER: OnceLock<isize> = OnceLock::new();
    let owner = *OWNER.get_or_init(|| {
        let class = wide("STATIC");
        let title = wide("Kompacter");
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            ) as isize
        }
    });
    (owner != 0).then_some(owner)
}

/// Resize and re-anchor the flyout in one Windows operation.
pub fn resize_flyout(hwnd: isize, x: i32, y: i32, width: i32, height: i32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };
    unsafe {
        let hwnd = hwnd as _;
        let mut outer: RECT = std::mem::zeroed();
        let mut client: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut outer) == 0 || GetClientRect(hwnd, &mut client) == 0 {
            return false;
        }
        if outer.left == x && outer.top == y && client.right == width && client.bottom == height {
            return true;
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            x,
            y,
            width + (outer.right - outer.left) - (client.right - client.left),
            height + (outer.bottom - outer.top) - (client.bottom - client.top),
            SWP_NOACTIVATE | SWP_NOZORDER,
        ) != 0
    }
}

/// Keep the transparent area beyond the visible card out of hit testing: above it, or
/// below it when the card hangs from a bar at the top.
pub fn clip_flyout_input(hwnd: isize, height: f32, scale: f32, from_top: bool) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd as _, &mut rect) == 0 {
            return false;
        }
        let width = rect.right - rect.left;
        let full = rect.bottom - rect.top;
        let card = ((height * scale).ceil() as i32).min(full);
        let (top, bottom) = if from_top {
            (0, card)
        } else {
            (full - card, full)
        };
        let region = CreateRectRgn(0, top, width, bottom);
        if region.is_null() {
            return false;
        }
        if SetWindowRgn(hwnd as _, region, 1) == 0 {
            DeleteObject(region);
            return false;
        }
        // Windows owns the region after a successful SetWindowRgn.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WS_CLIPSIBLINGS, WS_EX_ACCEPTFILES, WS_EX_TOPMOST, WS_VISIBLE,
    };

    #[test]
    fn the_flyout_is_a_popup_and_not_an_application_window() {
        // What winit sets, and sets again whenever one of its own flags changes.
        let winit = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPSIBLINGS | WS_VISIBLE;
        let style = panel_style(winit);
        assert_eq!(style, WS_POPUP | WS_CLIPSIBLINGS | WS_VISIBLE);
        assert_eq!(panel_style(style), style);

        let ex = panel_ex_style(WS_EX_WINDOWEDGE | WS_EX_ACCEPTFILES | WS_EX_TOPMOST);
        assert_eq!(ex, WS_EX_TOOLWINDOW | WS_EX_ACCEPTFILES | WS_EX_TOPMOST);
        assert_eq!(panel_ex_style(ex), ex);
    }
}
