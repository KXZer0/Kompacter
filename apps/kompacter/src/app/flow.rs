//! The main flow: a file arrives → read it → compress (now, or after the "too big" screen
//! or the trimmer) → copied to the clipboard.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kompacter_core::{MediaKind, Mode, Outcome, Trim};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::frontend::{AppWindow, DiffRow, View};
use crate::platform as sys;

use super::format::{bytes, file_name};
use super::{format, kind_name, output, run, App, Current};

/// How long the press's finale plays before the result shows (`Squeeze` in stage.slint:
/// flat at 110 ms, lets go at 410 ms, the blob about round again by 960 ms).
pub(super) const FINALE: Duration = Duration::from_millis(960);
/// Without the finale: the press finishes closing.
pub(super) const CLOSE: Duration = Duration::from_millis(420);

/// Files smaller than this aren't offered to be made smaller still.
const WORTH_SHRINKING: u64 = 100 * 1024;

/// How a file is brought under the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// As one file, left alone if it already fits.
    OneFile,
    /// As parts that each fit.
    Parts,
    /// As one file, smaller than it is even if it already fits.
    Smaller,
}

impl App {
    /// Whether to offer "Make smaller" for something of this size that already fits. (Not
    /// from the paste guard, which is about pasting.)
    pub(super) fn can_shrink(&self, size: u64) -> bool {
        size >= WORTH_SHRINKING && self.guard.get().is_none()
    }

    /// Read an incoming file and show its size and compression options.
    pub fn open(self: &Rc<Self>, path: PathBuf) {
        let ui = self.ui();
        if self.updating.get()
            || self.started.get().is_some()
            || matches!(self.view(), View::Busy | View::Reading)
        {
            return;
        }
        *self.current.borrow_mut() = None;
        self.batch.borrow_mut().clear();
        self.last_range.set(None);
        ui.set_file_name(file_name(&path).into());
        ui.set_file_icon(slint::Image::default());
        ui.set_chomp(ui.get_chomp() + 1);
        self.set_view(View::Reading);

        let engine = self.engine.clone();
        let target = self.limit_for(&path);
        let opts = self.options(target);
        let weak = Rc::downgrade(self);
        let p = path.clone();
        run(
            move || {
                let info = engine.probe(&p).map_err(|e| e.to_string())?;
                let estimate = engine.estimate(&info, &opts).map_err(|e| e.to_string())?;
                let mut folder_rows = if info.kind == MediaKind::Folder {
                    engine.folder_preview(&p, target).unwrap_or_default()
                } else {
                    Vec::new()
                };
                folder_rows.truncate(400);
                folder_rows.shrink_to_fit();
                Ok::<_, String>((info, estimate, folder_rows, sys::file_icon(&p)))
            },
            move |r| {
                let Some(app) = weak.upgrade() else { return };
                if !app.pending_files.borrow().is_empty() {
                    let mut files = vec![path];
                    files.extend(app.take_pending_files());
                    app.another();
                    app.open_many(files);
                    return;
                }
                match r {
                    Err(e) => app.fail(&e),
                    Ok((info, estimate, folder_rows, icon)) => {
                        let kind = info.kind;
                        // The Windows quick bar keeps its single-step clipboard shortcuts.
                        let direct = app.quick.get()
                            && !matches!(kind, MediaKind::Folder)
                            && (estimate.fits_as_is || !matches!(kind, MediaKind::Video))
                            && app.guard.get().is_none();
                        *app.current.borrow_mut() = Some(Current {
                            path,
                            info,
                            estimate,
                            folder_rows,
                        });
                        app.ui().set_file_icon(file_image(icon));
                        if direct {
                            app.compress(None, Mode::Fit, Fit::OneFile);
                        } else {
                            app.show_big();
                        }
                    }
                }
            },
        );
    }

    /// One file opens normally; several get the list screen ("Compress all").
    pub fn open_many(self: &Rc<Self>, files: Vec<PathBuf>) {
        self.open_files(files, false);
    }

    pub fn replace_selection(self: &Rc<Self>, files: Vec<PathBuf>) {
        self.open_files(files, true);
    }

    fn open_files(self: &Rc<Self>, files: Vec<PathBuf>, replace: bool) {
        // (While an update downloads, files wait for the new version.)
        if self.updating.get()
            || self.started.get().is_some()
            || matches!(self.view(), View::Busy | View::Reading)
        {
            return;
        }
        let mut files: Vec<PathBuf> = files.into_iter().filter(|p| p.exists()).collect();
        if replace && !files.is_empty() && (self.quick.get() || self.view() != View::Idle) {
            self.another();
        }
        match files.len() {
            0 => {}
            1 => self.open(files.remove(0)),
            _ => {
                let ui = self.ui();
                *self.current.borrow_mut() = None;
                ui.set_chomp(ui.get_chomp() + 1);
                *self.batch.borrow_mut() = files;
                self.show_batch();
            }
        }
    }

    /// "Too big" screen: what the file is, how far over, and what Compress will do.
    pub fn show_big(&self) {
        let ui = self.ui();
        let cur = self.current.borrow();
        let Some(c) = cur.as_ref() else { return };
        let target = self.limit_for(&c.path);
        let size = c.info.size_bytes;
        let folder = matches!(c.info.kind, MediaKind::Folder);

        let mut meta = Vec::new();
        if c.info.duration > 0.0 {
            meta.push(format::clock(c.info.duration));
        }
        if let Some(v) = &c.info.video {
            meta.push(format!("{}×{}", v.width, v.height));
        }
        meta.push(bytes(size));
        ui.set_file_name(file_name(&c.path).into());
        ui.set_file_meta(meta.join(" · ").into());
        ui.set_file_kind(kind_name(c.info.kind).into());

        let max = size.max(target) as f64 * 1.08;
        ui.set_meter_fill((size as f64 / max) as f32);
        ui.set_meter_limit((target as f64 / max) as f32);
        let over = size > target;
        ui.set_over_ok(!over);
        ui.set_over_text(
            if over {
                format!("{} too big", bytes(size - target))
            } else if c.info.kind == MediaKind::Video && !c.estimate.fits_as_is {
                "Fits · Convert for playback".into()
            } else {
                "Fits".into()
            }
            .into(),
        );

        // The button just says Compress; "Show more" has the before → after details. A file
        // that fits as it is only gets copied, and says so.
        let plan = c.estimate.video.as_ref();
        let label = if self.guard.get().is_some() {
            "Compress & paste".into()
        } else if c.estimate.fits_as_is {
            "Copy".into()
        } else if folder {
            format!("Compress & {}", self.options(target).archive.ext())
        } else {
            "Compress".into()
        };
        let rows = self.diff_rows(c, target);
        // Big summary: the folder's own row when there's a tree, else the size cap.
        let after = match (folder, rows.first()) {
            (true, Some(r)) => r.after.to_string(),
            _ if !c.estimate.fits_as_is => format!("≤ {}", bytes(target)),
            _ => bytes(size),
        };
        ui.set_sum_before(bytes(size).into());
        ui.set_sum_after(after.into());
        ui.set_diff(ModelRc::new(VecModel::from(rows)));
        ui.set_diff_open(false);
        let too_long = plan.is_some_and(|v| !v.fits);
        let can_trim =
            matches!(c.info.kind, MediaKind::Video | MediaKind::Audio) && c.info.duration > 1.0;
        ui.set_compress_label(label.into());
        ui.set_copy_only(c.estimate.fits_as_is);
        ui.set_can_shrink(!over && !too_long && self.can_shrink(size));
        ui.set_can_trim(can_trim);
        ui.set_trim_first(can_trim && too_long);
        let file_volumes = matches!(c.info.kind, MediaKind::Image | MediaKind::Other);
        ui.set_split_count(if file_volumes {
            0
        } else {
            c.estimate.parts.unwrap_or(0) as i32
        });
        ui.set_split_file(file_volumes && over);
        ui.set_foot_text(
            if too_long {
                "Too long for good quality"
            } else {
                ""
            }
            .into(),
        );
        drop(cur);
        self.set_view(View::Big);
    }

    /// Before → after lines for "Show more": a folder's whole tree, or a video's stats.
    fn diff_rows(&self, c: &Current, target: u64) -> Vec<DiffRow> {
        let row = |depth: i32, icon: &str, label: String, before: String, after: String| DiffRow {
            changed: before != after,
            depth,
            icon: icon.into(),
            label: label.into(),
            before: before.into(),
            after: after.into(),
        };
        match c.info.kind {
            MediaKind::Folder => c
                .folder_rows
                .iter()
                .map(|r| {
                    let icon = if r.is_dir { "dir" } else { "file" };
                    row(
                        r.depth as i32,
                        icon,
                        r.name.clone(),
                        bytes(r.before),
                        bytes(r.after),
                    )
                })
                .collect(),
            MediaKind::Video | MediaKind::Audio => {
                let mut rows = Vec::new();
                let codec = self.options(target).video_codec;
                if let (Some(v), Some(p)) = (&c.info.video, &c.estimate.video) {
                    rows.push(row(
                        0,
                        "",
                        "Resolution".into(),
                        format!("{}×{}", v.width, v.height),
                        format!("{}×{}", p.width, p.height),
                    ));
                    rows.push(row(
                        0,
                        "",
                        "Frame rate".into(),
                        format!("{} fps", v.fps.round()),
                        format!("{} fps", p.fps.round()),
                    ));
                    rows.push(row(
                        0,
                        "",
                        "Codec".into(),
                        v.codec
                            .to_uppercase()
                            .replace("HEVC", "H.265")
                            .replace("H264", "H.264"),
                        codec.label().into(),
                    ));
                    let kbps = if c.info.duration > 0.0 {
                        (c.info.size_bytes as f64 * 8.0 / c.info.duration / 1000.0) as u32
                    } else {
                        0
                    };
                    rows.push(row(
                        0,
                        "",
                        "Bitrate".into(),
                        format::rate(kbps),
                        format::rate(p.video_kbps + p.audio_kbps),
                    ));
                } else if let Some(k) = c.estimate.audio_kbps {
                    rows.push(row(
                        0,
                        "",
                        "Bitrate".into(),
                        "Original".into(),
                        format!("{k} kbps"),
                    ));
                }
                let after = c.info.size_bytes.min(target);
                rows.push(row(
                    0,
                    "",
                    "Size".into(),
                    bytes(c.info.size_bytes),
                    format!("≤ {}", bytes(after)),
                ));
                rows
            }
            _ => Vec::new(),
        }
    }

    /// Compress the current file. `range` trims it; `mode` is Fit, KeepQuality (a cut
    /// without re-encoding) or Gif.
    pub fn compress(self: &Rc<Self>, range: Option<(f64, f64)>, mode: Mode, fit: Fit) {
        if self.started.get().is_some() {
            return;
        }
        let keep = mode == Mode::KeepQuality;
        let ui = self.ui();
        let cur = self.current.borrow();
        let Some(c) = cur.as_ref() else { return };
        let path = c.path.clone();
        let smaller = fit == Fit::Smaller;
        let quick = c.estimate.fits_as_is
            && !smaller
            && range.is_none()
            && mode != Mode::Gif
            && !(mode == Mode::Fit && c.info.kind == MediaKind::Video);
        // (The estimate is for the limit, not for making it smaller than that.)
        let height = if keep || smaller || mode == Mode::Gif {
            None
        } else {
            c.estimate.video.as_ref().map(|v| v.height)
        };
        drop(cur);

        let prefs = self.settings.borrow().clone();
        let target = self.limit_for(&path);
        let mut opts = self.options(target);
        opts.mode = mode;
        opts.split = fit == Fit::Parts;
        opts.smaller = smaller;
        self.last_range.set(range);
        if let Some((a, b)) = range {
            opts.trim = Trim::new(a, b).ok();
        }

        self.cancel.store(false, Ordering::Relaxed);
        self.started.set(Some(Instant::now()));
        ui.set_progress(0.0);
        ui.set_busy_left(Default::default());
        if !quick {
            self.set_view(View::Busy);
            self.start_eta();
        }

        let engine = self.engine.clone();
        let cancel = self.cancel.clone();
        let ui_weak = self.ui.clone();
        let weak = Rc::downgrade(self);
        let from_trim = range.is_some();
        run(
            move || {
                opts.out_dir = Some(output::dir(&prefs, &path)?);
                let mut on_progress = publish_progress(ui_weak);
                let mut out = engine
                    .compress(&path, &opts, &mut on_progress, &cancel)
                    .map_err(|e| e.to_string())?;
                if out.fits && !out.untouched && out.parts.is_empty() && prefs.output == "replace" {
                    out.path = output::replace_original(&out.path, &path)?;
                }
                // All parts go on the clipboard together: one paste attaches them all.
                let files = if out.parts.is_empty() {
                    vec![out.path.clone()]
                } else {
                    out.parts.clone()
                };
                let copied = out.fits && sys::copy_files(&files).is_ok();
                output::clean(Some(&out.path));
                Ok::<_, String>((out, copied))
            },
            move |r| {
                // The job's buffers are free now, however it ended.
                sys::release_memory();
                let Some(app) = weak.upgrade() else { return };
                app.stop_eta();
                match r {
                    Ok((out, copied)) => {
                        let ui = app.ui();
                        ui.set_progress(1.0);
                        ui.set_squeeze(1.0);
                        // Let the press finish before the result appears: when it worked,
                        // it flattens the blob and lets go.
                        let finale = !quick && out.fits && app.rich;
                        ui.set_finish(finale);
                        let weak = Rc::downgrade(&app);
                        let delay = match (quick, finale) {
                            (true, _) => Duration::ZERO,
                            (false, true) => FINALE,
                            (false, false) => CLOSE,
                        };
                        slint::Timer::single_shot(delay, move || {
                            if let Some(app) = weak.upgrade() {
                                app.done(out, copied, height, mode, smaller);
                            }
                        });
                    }
                    Err(_) if app.cancel.load(Ordering::Relaxed) => {
                        app.started.set(None);
                        if from_trim {
                            app.set_view(View::Trim);
                            app.trim_activate();
                        } else if !smaller
                            && app.current.borrow().as_ref().is_some_and(|c| {
                                !matches!(c.info.kind, MediaKind::Video | MediaKind::Folder)
                            })
                        {
                            app.another();
                        } else {
                            app.show_big();
                        }
                    }
                    Err(e) => app.fail(&e),
                }
            },
        );
    }

    /// "About 40 s left": counts down smoothly instead of jumping with every estimate.
    /// The raw estimate is noisy, so the shown value ticks down with the clock and only
    /// drifts toward the estimate.
    pub(super) fn start_eta(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let timer = slint::Timer::default();
        let shown = std::cell::Cell::new(None::<f64>);
        let step = 0.25;
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let ui = app.ui();
                if app.view() != View::Busy || !ui.window().is_visible() {
                    return;
                }
                let Some(t) = app.started.get() else { return };
                let (elapsed, p) = (t.elapsed().as_secs_f64(), ui.get_progress() as f64);
                let text = if !(0.03..0.99).contains(&p) || elapsed < 1.0 {
                    String::new()
                } else {
                    let estimate = elapsed * (1.0 - p) / p;
                    let next = match shown.get() {
                        None => estimate,
                        Some(s) => {
                            let ticked = (s - step).max(0.0);
                            ticked + (estimate - ticked) * 0.15
                        }
                    };
                    shown.set(Some(next));
                    format::seconds_left(next)
                };
                ui.set_busy_left(text.into());
            },
        );
        // Keep the timer alive for this run; it ends itself when the view changes.
        ETA.with(|e| *e.borrow_mut() = Some(timer));
    }

    pub(super) fn stop_eta(&self) {
        ETA.with(|e| *e.borrow_mut() = None);
    }

    fn done(
        self: &Rc<Self>,
        out: Outcome,
        copied: bool,
        height: Option<u32>,
        mode: Mode,
        smaller: bool,
    ) {
        self.started.set(None);
        let ui = self.ui();
        let parts = out.parts.len();
        let title = match (out.fits, copied, parts) {
            (false, _, _) => "Still too big".to_string(),
            (true, true, 0) => "Copied".into(),
            (true, true, n) => format!("Copied {n} parts"),
            (true, false, 0) => "Saved".into(),
            (true, false, n) => format!("Saved {n} parts"),
        };
        let can_split = !out.fits && parts == 0;
        ui.set_done_split(can_split);
        ui.set_done_shrink(
            out.untouched && out.fits && copied && !smaller && self.can_shrink(out.original_bytes),
        );
        let ratio = out.original_bytes as f64 / out.output_bytes.max(1) as f64;
        let mut details = vec![bytes(out.output_bytes)];
        if mode == Mode::Gif {
            details.push("GIF".into());
        } else if mode == Mode::KeepQuality {
            details.push("original quality".into());
        } else if let Some(h) = height.filter(|_| !out.untouched) {
            details.push(format!("{h}p"));
        }
        if out.untouched {
            let why = if smaller {
                "couldn't make it smaller"
            } else {
                "already fits"
            };
            details.push(why.into());
        } else if ratio >= 1.1 {
            details.push(format!("{ratio:.1}× smaller"));
        }
        let target = self.limit_for(&out.path);
        let sub = if !out.fits && can_split {
            format!("{} · too big for one file", bytes(out.output_bytes))
        } else if !out.fits && out.untouched {
            // Nothing Kompacter made was smaller than the file itself (an archive of
            // things already compressed, a RAR it can't open): it's given back as it is.
            format!(
                "{} · couldn't make it smaller, pick a bigger target",
                bytes(out.output_bytes)
            )
        } else if !out.fits && matches!(out.kind, MediaKind::Video | MediaKind::Audio) {
            format!(
                "{} · trim it or pick a bigger target",
                bytes(out.output_bytes)
            )
        } else if !out.fits {
            // The smallest it could make, still over the limit, shown so it isn't lost.
            format!(
                "{} · {:.1}× smaller, still over the limit",
                bytes(out.output_bytes),
                ratio
            )
        } else if parts > 0 && matches!(out.kind, MediaKind::Image | MediaKind::Other) {
            format!("{parts} parts · Open .001 with 7-Zip")
        } else if !copied {
            if parts > 0 {
                "Couldn't copy files. Open the output folder.".into()
            } else {
                format!("{} · Couldn't copy to clipboard", bytes(out.output_bytes))
            }
        } else if parts > 0 {
            format!("{parts} files · each under {}", bytes(target))
        } else {
            details.join(" · ")
        };
        ui.set_done_ok(out.fits);
        ui.set_done_title(title.into());
        ui.set_done_sub(sub.into());
        *self.result.borrow_mut() = Some(out.path);
        self.set_view(View::Done);
        if out.fits {
            ui.set_hop(ui.get_hop() + 1);
        }
        if !self.guard_done(out.fits && copied) && copied {
            self.auto_hide_result();
        }
    }

    pub fn fail(&self, e: &str) {
        self.started.set(None);
        self.stop_eta();
        let ui = self.ui();
        ui.set_error_text(e.into());
        self.set_view(View::Error);
    }
}

pub(super) fn publish_progress(ui: slint::Weak<AppWindow>) -> impl FnMut(f32) {
    let latest = Arc::new(Mutex::new(None));
    let mut last_step = -1;
    let mut last_sent = None::<Instant>;
    move |progress| {
        let step = (progress * 200.0) as i32;
        if step == last_step
            || (progress < 1.0
                && last_sent.is_some_and(|t| t.elapsed() < Duration::from_millis(80)))
        {
            return;
        }
        last_step = step;
        last_sent = Some(Instant::now());
        let notify = latest.lock().unwrap().replace(progress).is_none();
        if notify {
            let latest = latest.clone();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let progress = latest.lock().unwrap().take();
                if let (Some(ui), Some(p)) = (ui.upgrade(), progress) {
                    ui.set_progress(p);
                    ui.set_squeeze(p);
                }
            });
        }
    }
}

/// The file's own Windows icon (empty elsewhere: the UI draws a line icon).
fn file_image(icon: Option<(u32, u32, Vec<u8>)>) -> slint::Image {
    icon.map(|(w, h, px)| {
        slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&px, w, h))
    })
    .unwrap_or_default()
}

thread_local! {
    static ETA: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}
