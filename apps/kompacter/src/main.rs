// No console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Kompacter: a tray app that shrinks any file to fit an upload limit and puts the result
//! on the clipboard. The window is drawn by Slint (frontend/*.slint).
//! Heavy work (probing, compressing, filmstrips) runs on worker threads; results come
//! back to the UI thread with `slint::invoke_from_event_loop`. Nothing runs while the
//! window is hidden.

#[cfg(debug_assertions)]
mod alloc_count;
mod app;
mod frontend;
mod platform;

/// mimalloc on macOS (see its dependencies in Cargo.toml), the system's allocator
/// elsewhere.
#[cfg(target_os = "macos")]
type Allocator = mimalloc::MiMalloc;
#[cfg(target_os = "macos")]
const ALLOCATOR_BASE: Allocator = mimalloc::MiMalloc;
#[cfg(not(target_os = "macos"))]
type Allocator = std::alloc::System;
#[cfg(not(target_os = "macos"))]
const ALLOCATOR_BASE: Allocator = std::alloc::System;

/// Dev builds count what Rust code holds, for the memory self-test.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOCATOR: alloc_count::Counting<Allocator> = alloc_count::Counting(ALLOCATOR_BASE);
#[cfg(not(debug_assertions))]
#[global_allocator]
static ALLOCATOR: Allocator = ALLOCATOR_BASE;

fn main() -> Result<(), slint::PlatformError> {
    app::start()
}
