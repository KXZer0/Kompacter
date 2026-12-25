/// Who draws the panel's edge: its corners, outline and shadow. Asked again each time the
/// panel opens, since a shell or a compositor can start or stop while Kompacter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Kompacter does: a see-through card and its shadow on a clear window that is a little
    /// larger than the card. Needs a compositor, and nothing else that decorates windows.
    Floating,
    /// Whoever decorates windows here does (the system, a replacement shell, a window
    /// manager), or nobody: the window is opaque and exactly as large as the panel, so an
    /// outline or shadow around the window is one around the panel.
    Window,
}

/// The frame to use here and now. `KOMPACTER_FRAME=window` or `floating` overrides it, for
/// a setup this guesses wrong and for trying both.
pub fn frame() -> Frame {
    match std::env::var("KOMPACTER_FRAME").as_deref() {
        Ok("window") => return Frame::Window,
        Ok("floating") => return Frame::Floating,
        _ => {}
    }
    #[cfg(windows)]
    return super::windows::frame();
    #[cfg(target_os = "linux")]
    return super::linux::frame();
    // macOS always composites, and draws nothing around a borderless window.
    #[cfg(not(any(windows, target_os = "linux")))]
    return Frame::Floating;
}
