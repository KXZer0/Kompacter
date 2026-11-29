//! Native file clipboard and Launch Services events for the winit application.

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{ffi, sel, AnyThread, ClassType, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationDelegateReply, NSImage, NSPasteboard};
use objc2_foundation::{NSArray, NSData, NSFileManager, NSObjectProtocol, NSString, NSURL};
use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

fn local_path(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    if let Some(host) = url.host() {
        let host = host.to_string();
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
    }
    // Darwin's PATH_MAX includes the terminating NUL. The checked API also
    // handles file URLs with an empty or otherwise unrepresentable path.
    let mut buffer = [0_u8; 1024];
    let bytes = NonNull::from(&mut buffer).cast();
    // SAFETY: The buffer is writable for the supplied length.
    if !unsafe { url.getFileSystemRepresentation_maxLength(bytes, buffer.len()) } {
        return None;
    }
    CStr::from_bytes_until_nul(&buffer)
        .ok()
        .and_then(filesystem_path)
}

fn filesystem_path(bytes: &CStr) -> Option<PathBuf> {
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes.to_bytes().to_vec()));
    path.is_absolute().then_some(path)
}

pub fn clipboard_files() -> Vec<PathBuf> {
    autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let classes = NSArray::from_slice(&[NSURL::class()]);
        // SAFETY: NSURL conforms to NSPasteboardReading and no options are supplied.
        unsafe { board.readObjectsForClasses_options(&classes, None) }
            .into_iter()
            .flat_map(|urls| {
                urls.to_vec().into_iter().filter_map(|url| {
                    url.downcast::<NSURL>()
                        .ok()
                        .and_then(|url| local_path(&url))
                })
            })
            .collect()
    })
}

pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("there are no files to copy".into());
    }
    autoreleasepool(|_| {
        let urls = paths
            .iter()
            .map(|path| file_url(path).map(ProtocolObject::from_retained))
            .collect::<Result<Vec<_>, String>>()?;
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        if board.writeObjects(&NSArray::from_retained_slice(&urls)) {
            Ok(())
        } else {
            Err("couldn't put the files on the clipboard".into())
        }
    })
}

fn file_url(path: &Path) -> Result<Retained<NSURL>, String> {
    let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
    let bytes = CString::new(absolute.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: The initializer takes a valid, terminated path string.
    Ok(unsafe {
        NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
            NonNull::from(bytes.as_c_str()).cast(),
            absolute.is_dir(),
            None,
        )
    })
}

/// Move a file to the Trash (Finder's "Put Back" works), never delete it outright.
pub fn recycle(path: &Path) -> Result<(), String> {
    autoreleasepool(|_| {
        let url = file_url(path)?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| e.localizedDescription().to_string())
    })
}

pub fn clipboard_seq() -> u32 {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u32)
}

pub fn show_in_folder(file: &Path) {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(file)
        .spawn();
}

type Activation = Box<dyn Fn(Vec<PathBuf>)>;

thread_local! {
    static ON_ACTIVATION: RefCell<Option<Activation>> = const { RefCell::new(None) };
}

fn emit_activation(files: Vec<PathBuf>) {
    ON_ACTIVATION.with(|callback| {
        if let Some(callback) = callback.borrow().as_ref() {
            callback(files);
        }
    });
}

extern "C-unwind" fn reopen(_: &AnyObject, _: Sel, _: &NSApplication, _: Bool) -> Bool {
    emit_activation(Vec::new());
    Bool::NO // Kompacter handles reopening its own window.
}

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    let files: Vec<_> = urls
        .to_vec()
        .iter()
        .filter_map(|url| local_path(url))
        .collect();
    if !files.is_empty() {
        emit_activation(files);
    }
}

extern "C-unwind" fn open_files(
    _: &AnyObject,
    _: Sel,
    app: &NSApplication,
    names: &NSArray<NSString>,
) {
    let files: Vec<_> = names
        .to_vec()
        .iter()
        .filter_map(|name| {
            // SAFETY: Foundation owns this terminated path string for the
            // lifetime of the NSString and the enclosing AppKit autorelease pool.
            let path = unsafe { CStr::from_ptr(name.fileSystemRepresentation().as_ptr()) };
            filesystem_path(path)
        })
        .collect();
    let reply = if files.is_empty() {
        NSApplicationDelegateReply::Failure
    } else {
        emit_activation(files);
        NSApplicationDelegateReply::Success
    };
    app.replyToOpenOrPrint(reply);
}

/// Extend the winit delegate before AppKit handles its first Launch Services event.
/// Winit still owns the delegate and handles its lifecycle and event loop methods.
/// Call from the main thread once Slint has created the winit event loop.
pub fn install_activation(callback: impl Fn(Vec<PathBuf>) + 'static) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(delegate) = app.delegate() else {
        return false;
    };
    let object: &AnyObject = (*delegate).as_ref();
    let class = std::ptr::from_ref::<AnyClass>(object.class()).cast_mut();
    let reopen_types = if cfg!(target_arch = "aarch64") {
        c"B@:@B"
    } else {
        c"c@:@c"
    };
    // SAFETY: These are the documented delegate signatures. class_addMethod
    // leaves existing delegate methods in place when a selector is present.
    let installed = unsafe {
        [
            ffi::class_addMethod(
                class,
                sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                std::mem::transmute::<*const (), Imp>(reopen as *const ()),
                reopen_types.as_ptr(),
            ),
            ffi::class_addMethod(
                class,
                sel!(application:openURLs:),
                std::mem::transmute::<*const (), Imp>(open_urls as *const ()),
                c"v@:@@".as_ptr(),
            ),
            ffi::class_addMethod(
                class,
                sel!(application:openFiles:),
                std::mem::transmute::<*const (), Imp>(open_files as *const ()),
                c"v@:@@".as_ptr(),
            ),
        ]
    };
    ON_ACTIVATION.with(|slot| *slot.borrow_mut() = Some(Box::new(callback)));
    // AppKit caches delegate capabilities when the delegate is assigned.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
    installed.iter().all(|result| result.as_bool())
}

/// Right above Kompacter's Dock icon, like the Windows flyout above the tray. macOS
/// doesn't say where an icon sits in the Dock, but the panel opens from a click on it
/// or a drop onto it, so the mouse is on the icon. The Dock's edge is the side of the
/// screen the free area (`visibleFrame`) leaves out; a hidden Dock counts as bottom.
pub fn anchor() -> Option<super::Anchor> {
    use objc2_app_kit::{NSEvent, NSScreen};
    let mtm = MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    // Window coordinates count down from the top of the screen with the menu bar.
    let main = screens.firstObject()?;
    let mouse = NSEvent::mouseLocation();
    let screen = screens
        .iter()
        .find(|s| {
            let f = s.frame();
            (f.origin.x..f.origin.x + f.size.width).contains(&mouse.x)
                && (f.origin.y..f.origin.y + f.size.height).contains(&mouse.y)
        })
        .unwrap_or_else(|| main.clone());
    let free = screen.visibleFrame();
    let scale = screen.backingScaleFactor();
    if free.size.width <= 0.0 || free.size.height <= 0.0 || scale <= 0.0 {
        return None;
    }
    // Window coordinates: physical pixels down from the top of the main screen.
    let height = main.frame().size.height;
    let px = |points: f64| (points * scale).round() as i32;
    let (x, y) = (px(mouse.x), px(height - mouse.y));
    let rect = (
        px(free.origin.x),
        px(height - (free.origin.y + free.size.height)),
        px(free.origin.x + free.size.width),
        px(height - free.origin.y),
    );
    let whole = screen.frame();
    let dock_left = free.origin.x - whole.origin.x;
    let dock_right = (whole.origin.x + whole.size.width) - (free.origin.x + free.size.width);
    let dock_bottom = free.origin.y - whole.origin.y;
    let at = if dock_left > dock_bottom.max(dock_right) {
        super::At::RightOf(y)
    } else if dock_right > dock_bottom.max(dock_left) {
        super::At::LeftOf(y)
    } else {
        super::At::Above(x)
    };
    Some(super::Anchor {
        free: rect,
        scale,
        at,
    })
}

/// Give the frameless panel rounded corners and the system shadow: a titled window
/// whose content fills it, with the title bar and its buttons hidden. Its OpenGL
/// content would still paint square corners over the window's own, so the content
/// view's layer clips it to the same radius over a clear window background.
pub fn style_panel(view: NonNull<std::ffi::c_void>) {
    use objc2::msg_send;
    use objc2_app_kit::{
        NSColor, NSView, NSWindowButton, NSWindowStyleMask, NSWindowTitleVisibility,
    };
    const RADIUS: f64 = 12.0;
    // SAFETY: winit hands out the panel's live NSView, used here on the main thread.
    let view: &NSView = unsafe { view.cast().as_ref() };
    let Some(window) = view.window() else { return };
    let mask = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView;
    if !window.styleMask().contains(mask) {
        window.setStyleMask(window.styleMask() | mask);
    }
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    for button in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(button) {
            button.setHidden(true);
        }
    }
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    view.setWantsLayer(true);
    // SAFETY: `layer` is an NSView method returning its CALayer (or nil); the setters
    // are CALayer's documented `cornerRadius` (CGFloat) and `masksToBounds` (BOOL).
    unsafe {
        let layer: *mut AnyObject = msg_send![view, layer];
        if let Some(layer) = layer.as_ref() {
            let _: () = msg_send![layer, setCornerRadius: RADIUS];
            let _: () = msg_send![layer, setMasksToBounds: true];
        }
    }
    window.setHasShadow(true);
    window.invalidateShadow();
}

thread_local! {
    /// Each Dock icon made once (they're small): not a new image for every change of mood.
    static DOCK_ICONS: RefCell<Vec<(usize, Retained<NSImage>)>> = const { RefCell::new(Vec::new()) };
}

/// Shows `png` as the Dock icon, or the app bundle's own icon for `None`.
pub fn set_dock_icon(png: Option<&'static [u8]>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let image = match png {
        None => None,
        Some(png) => {
            let key = png.as_ptr() as usize;
            let cached = DOCK_ICONS.with_borrow(|icons| {
                icons
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, i)| i.clone())
            });
            let image = cached.or_else(|| {
                let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png))?;
                DOCK_ICONS.with_borrow_mut(|icons| icons.push((key, image.clone())));
                Some(image)
            });
            match image {
                Some(image) => Some(image),
                None => return,
            }
        }
    };
    // SAFETY: `nil` is documented to restore the bundle's icon.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(image.as_deref()) };
}

pub fn focus_application() {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        if app.respondsToSelector(sel!(activate)) {
            app.activate();
        } else {
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_local_encoded_file_urls() {
        autoreleasepool(|_| {
            for input in [
                "file:///tmp/Finder%20file%20%231.mov",
                "file://localhost/tmp/Finder%20file%20%231.mov",
            ] {
                let url = NSURL::URLWithString(&NSString::from_str(input)).unwrap();
                assert_eq!(
                    local_path(&url),
                    Some(PathBuf::from("/tmp/Finder file #1.mov"))
                );
            }
            for input in [
                "https://example.com/file.mov",
                "file://remote.example.com/tmp/file.mov",
            ] {
                let url = NSURL::URLWithString(&NSString::from_str(input)).unwrap();
                assert_eq!(local_path(&url), None);
            }
        });
    }
}
