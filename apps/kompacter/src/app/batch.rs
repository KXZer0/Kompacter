//! Several files at once: the list screen ("Compress all") and the job behind it. Each file
//! is compressed on its own, to its own limit; where the limit is for the whole message
//! (email), the files divide it between them. The results are copied together.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kompacter_core::probe::video_extension;
use kompacter_core::size::Budget;
use kompacter_core::{Engine, Error, Options};
use slint::{ModelRc, VecModel};

use crate::frontend::{DiffRow, View};
use crate::platform as sys;

use super::flow::{publish_progress, CLOSE, FINALE};
use super::format::{bytes, file_name};
use super::settings::Settings;
use super::{output, run, App};

/// Entries counted for a folder's size on the list screen; a huge folder shows at least
/// this much of its size instead of holding up the window.
const MAX_COUNTED: usize = 20_000;

/// What a batch made.
#[derive(Debug, Default)]
struct Made {
    /// The results, in the order the files came.
    files: Vec<PathBuf>,
    /// Files that couldn't fit or be read.
    failed: usize,
    /// "Replace the original" was on, but these stayed beside their results.
    not_replaced: usize,
    /// Files copied as they are.
    untouched: usize,
    /// Sizes of the files that worked, before and after.
    before: u64,
    after: u64,
    /// The last file error, shown when nothing worked.
    error: Option<String>,
}

impl App {
    /// The list screen for the files in the batch, against the limit as it is now.
    pub fn show_batch(&self) {
        let ui = self.ui();
        let files: Vec<(PathBuf, u64, bool)> = self
            .batch
            .borrow()
            .iter()
            .map(|p| (p.clone(), size_of(p), p.is_dir()))
            .collect();
        let n = files.len();
        let sizes: Vec<u64> = files.iter().map(|f| f.1).collect();
        let shared = self.limit_is_shared();
        // Each file has its own limit (WhatsApp: smaller for videos and pictures).
        let own: Vec<u64> = files.iter().map(|f| self.limit_for(&f.0)).collect();
        let limits = if shared {
            divide(own.iter().copied().max().unwrap_or(0), &sizes)
        } else {
            own.clone()
        };
        let target = own.iter().copied().max().unwrap_or(0);
        let total: u64 = sizes.iter().sum();
        let over = sizes.iter().zip(&limits).filter(|(s, l)| s > l).count();

        ui.set_file_name(format!("{n} files").into());
        ui.set_file_meta(bytes(total).into());
        ui.set_file_kind("file".into());
        ui.set_file_icon(slint::Image::default());
        ui.set_over_ok(over == 0);
        ui.set_over_text(
            if over == 0 {
                "All fit".to_string()
            } else if shared {
                format!("{} too big together", bytes(total.saturating_sub(target)))
            } else {
                format!("{over} of {n} too big")
            }
            .into(),
        );
        // The meter shows what is held against the limit: everything, or the largest file.
        let measured = if shared {
            total
        } else {
            sizes.iter().copied().max().unwrap_or(0)
        };
        let max = measured.max(target).max(1) as f64 * 1.08;
        ui.set_meter_fill((measured as f64 / max) as f32);
        ui.set_meter_limit((target as f64 / max) as f32);
        let rows: Vec<DiffRow> = files
            .iter()
            .zip(&limits)
            .map(|((path, size, dir), &limit)| DiffRow {
                depth: 0,
                icon: if *dir { "dir" } else { "file" }.into(),
                label: file_name(path).into(),
                before: bytes(*size).into(),
                changed: *size > limit,
                after: if *size > limit {
                    format!("≤ {}", bytes(limit))
                } else {
                    bytes(*size)
                }
                .into(),
            })
            .collect();
        let after: u64 = sizes.iter().zip(&limits).map(|(s, l)| s.min(l)).sum();
        ui.set_sum_before(bytes(total).into());
        ui.set_sum_after(format!("≤ {}", bytes(after)).into());
        ui.set_diff(ModelRc::new(VecModel::from(rows)));
        ui.set_diff_open(true);
        // Files that fit as they are only get copied, and the button says so. (A video that
        // fits may still be converted to play everywhere, and a folder is packed.)
        let copy_only = over == 0
            && !files
                .iter()
                .any(|(path, _, dir)| *dir || video_extension(path));
        let verb = if copy_only { "Copy" } else { "Compress" };
        ui.set_compress_label(format!("{verb} all {n}").into());
        ui.set_copy_only(copy_only);
        ui.set_can_shrink(over == 0 && self.can_shrink(total));
        ui.set_can_trim(false);
        ui.set_trim_first(false);
        ui.set_split_count(0);
        ui.set_split_file(false);
        ui.set_foot_text(slint::SharedString::new());
        self.set_view(View::Big);
    }

    /// Compress every file in the batch, one after another, then copy them all together.
    /// A file that can't fit or be read is skipped and counted. `smaller` shrinks files that
    /// already fit too.
    pub fn compress_batch(self: &Rc<Self>, smaller: bool) {
        let files = self.batch.borrow().clone();
        if files.is_empty() || self.started.get().is_some() {
            return;
        }
        let ui = self.ui();
        let prefs = self.settings.borrow().clone();
        let limits: Vec<u64> = files.iter().map(|p| self.limit_for(p)).collect();
        let target = limits.iter().copied().max().unwrap_or(0);
        let shared = self.limit_is_shared();
        let options: Vec<Options> = limits
            .iter()
            .map(|&target| Options {
                smaller,
                ..self.options(target)
            })
            .collect();
        // Only copying: nothing for the press to do.
        let quick = ui.get_copy_only() && !smaller;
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
        let mut progress = publish_progress(self.ui.clone());
        let weak = Rc::downgrade(self);
        run(
            move || {
                let budget = shared.then_some(target);
                let made = shrink_all(
                    &engine,
                    &files,
                    options,
                    budget,
                    &prefs,
                    &mut progress,
                    &cancel,
                )?;
                let copied = !made.files.is_empty() && sys::copy_files(&made.files).is_ok();
                if let Some(last) = made.files.last() {
                    output::clean(Some(last));
                }
                Ok::<_, String>((made, copied))
            },
            move |r| {
                // The job's buffers are free now, however it ended.
                sys::release_memory();
                let Some(app) = weak.upgrade() else { return };
                app.stop_eta();
                match r {
                    Ok((made, copied)) => {
                        app.batch_done(made, copied, target, shared, smaller, quick)
                    }
                    Err(_) if app.cancel.load(Ordering::Relaxed) => {
                        app.started.set(None);
                        app.show_batch();
                    }
                    Err(error) => app.fail(&error),
                }
            },
        );
    }

    fn batch_done(
        self: &Rc<Self>,
        made: Made,
        copied: bool,
        target: u64,
        shared: bool,
        smaller: bool,
        quick: bool,
    ) {
        let ui = self.ui();
        ui.set_progress(1.0);
        ui.set_squeeze(1.0);
        let ok = !made.files.is_empty();
        // It worked: the press flattens the blob and lets go before the result.
        let finale = ok && !quick && self.rich;
        ui.set_finish(finale);
        let title = match (ok, copied) {
            (false, _) => "Still too big".to_string(),
            (true, true) => format!("Copied {} files", made.files.len()),
            (true, false) => format!("Saved {} files", made.files.len()),
        };
        let sub = summary(&made, copied, target, shared, smaller);
        let shrink = made.all_untouched() && copied && !smaller && self.can_shrink(made.before);
        let weak = Rc::downgrade(self);
        let delay = match (quick, finale) {
            (true, _) => Duration::ZERO,
            (false, true) => FINALE,
            (false, false) => CLOSE,
        };
        slint::Timer::single_shot(delay, move || {
            let Some(app) = weak.upgrade() else { return };
            app.started.set(None);
            let ui = app.ui();
            ui.set_done_ok(ok);
            ui.set_done_split(false);
            ui.set_done_shrink(shrink);
            ui.set_done_title(title.into());
            ui.set_done_sub(sub.into());
            *app.result.borrow_mut() = made.files.first().cloned();
            if !shrink {
                app.batch.borrow_mut().clear();
            }
            app.set_view(View::Done);
            if ok {
                ui.set_hop(ui.get_hop() + 1);
            }
            if !app.guard_done(ok && copied) && copied {
                app.auto_hide_result();
            }
        });
    }
}

impl Made {
    /// Every file came through as it was.
    fn all_untouched(&self) -> bool {
        self.failed == 0 && !self.files.is_empty() && self.untouched == self.files.len()
    }
}

/// The line under the result's title.
fn summary(made: &Made, copied: bool, target: u64, shared: bool, smaller: bool) -> String {
    let n = made.files.len() + made.failed;
    if !made.files.is_empty() && !copied {
        "Couldn't copy files. Open the output folder.".into()
    } else if made.failed > 0 {
        format!("{} of {n} couldn't fit", made.failed)
    } else if made.not_replaced > 0 {
        format!("{} originals couldn't be replaced", made.not_replaced)
    } else if made.all_untouched() {
        if smaller {
            format!("{} · couldn't make them smaller", bytes(made.after))
        } else {
            format!("{} · already under {}", bytes(made.after), bytes(target))
        }
    } else {
        format!(
            "{} → {} · {} under {}",
            bytes(made.before),
            bytes(made.after),
            if shared { "together" } else { "each" },
            bytes(target)
        )
    }
}

/// Compress `files`, each with its own `options`; with a `budget`, they divide it between
/// them instead. `Err` when cancelled (empty) or when files failed and nothing was made.
fn shrink_all(
    engine: &Engine,
    files: &[PathBuf],
    options: Vec<Options>,
    budget: Option<u64>,
    prefs: &Settings,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<Made, String> {
    let n = files.len();
    let mut order: Vec<usize> = (0..n).collect();
    let mut budget = budget.map(|total| Budget::new(total, n));
    if budget.is_some() {
        order.sort_by_key(|&i| size_of(&files[i]));
    }
    let mut names = Names::default();
    let mut made = Made::default();
    let mut results: Vec<Option<PathBuf>> = vec![None; n];
    for (step, &i) in order.iter().enumerate() {
        let path = &files[i];
        let mut opts = options[i].clone();
        if let Some(budget) = &budget {
            opts.target_bytes = budget.share();
        }
        let dir = output::dir(prefs, path)?;
        opts.out_name = Some(names.unique(&dir, kompacter_core::result_name(path)));
        opts.out_dir = Some(dir);
        let mut on_progress = |p: f32| progress((step as f32 + p) / n as f32);
        let mut used = 0;
        match engine.compress(path, &opts, &mut on_progress, cancel) {
            Ok(mut out) if out.fits => {
                used = out.output_bytes;
                made.before += out.original_bytes;
                made.after += out.output_bytes;
                made.untouched += usize::from(out.untouched);
                if prefs.output == "replace" && !out.untouched && out.parts.is_empty() {
                    match output::replace_original(&out.path, path) {
                        Ok(replaced) => out.path = replaced,
                        // The result is still good, just not in the original's place.
                        Err(_) if out.path.exists() => made.not_replaced += 1,
                        Err(error) => return Err(error),
                    }
                }
                results[i] = Some(out.path);
            }
            Ok(_) => made.failed += 1,
            Err(Error::Cancelled) => return Err(String::new()),
            Err(error) => {
                made.failed += 1;
                if !matches!(error, Error::DoesNotFit { .. }) {
                    made.error = Some(error.to_string());
                }
            }
        }
        if let Some(budget) = &mut budget {
            budget.take(used);
        }
    }
    made.files = results.into_iter().flatten().collect();
    match made.error.take() {
        Some(error) if made.files.is_empty() => Err(error),
        _ => Ok(made),
    }
}

/// Result names given out in this batch, per folder: two `image.png` from different
/// folders (or `a.png` and `a.jpg`) don't overwrite each other's result.
#[derive(Default)]
struct Names(HashSet<(PathBuf, String)>);

impl Names {
    fn unique(&mut self, dir: &Path, name: String) -> String {
        let mut candidate = name.clone();
        let mut n = 2;
        // Compared without case, as Windows and macOS file systems do.
        while !self.0.insert((dir.into(), candidate.to_lowercase())) {
            candidate = format!("{name} ({n})");
            n += 1;
        }
        candidate
    }
}

/// Each file's share of `total`, as `shrink_all` would give it out if every file that has
/// to shrink used all of its share.
fn divide(total: u64, sizes: &[u64]) -> Vec<u64> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|&i| sizes[i]);
    let mut budget = Budget::new(total, sizes.len());
    let mut limits = vec![0; sizes.len()];
    for i in order {
        limits[i] = budget.share();
        budget.take(sizes[i].min(limits[i]));
    }
    limits
}

/// A file's size, or a folder's contents added up (at most `MAX_COUNTED` entries).
fn size_of(path: &Path) -> u64 {
    let mut total = 0;
    let mut left = MAX_COUNTED;
    let mut todo = vec![path.to_path_buf()];
    while let Some(path) = todo.pop() {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            total += meta.len();
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            // (Links aren't followed, so a loop of them can't be walked forever.)
            if left == 0 || entry.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            left -= 1;
            todo.push(entry.path());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_limit_leaves_small_files_alone_and_divides_the_rest() {
        // The 1 MB file fits its share; what it doesn't use goes to the two big ones.
        assert_eq!(divide(25, &[11, 1, 40]), [12, 8, 13]);
        // Four 11 MB photos in one 25 MB email each have to get to about 6 MB.
        assert_eq!(divide(25_000, &[11_000; 4]), [6250; 4]);
        assert!(divide(100, &[]).is_empty());
    }

    #[test]
    fn results_with_the_same_name_get_their_own() {
        let mut names = Names::default();
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert_eq!(names.unique(a, "image".into()), "image");
        assert_eq!(names.unique(a, "Image".into()), "Image (2)");
        assert_eq!(names.unique(a, "image".into()), "image (3)");
        assert_eq!(names.unique(b, "image".into()), "image");
    }

    /// A noisy PNG (which compresses badly) of about 3 bytes per pixel.
    fn photo(path: &Path, side: u32) {
        let mut state = 0x2545_f491u32;
        let pixels: Vec<u8> = (0..side * side * 3)
            .map(|i| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state % 64) as u8 + (i / side % 128) as u8
            })
            .collect();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        let mut png = png::Encoder::new(file, side, side);
        png.set_color(png::ColorType::Rgb);
        png.write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }

    fn shrink(dir: &Path, files: &[PathBuf], limit: u64, budget: Option<u64>) -> Made {
        let prefs = Settings {
            output: "custom".into(),
            output_dir: dir.join("out").display().to_string(),
            ..Settings::default()
        };
        let options = files.iter().map(|_| Options::new(limit)).collect();
        shrink_all(
            &Engine::new(sys::ffmpeg()),
            files,
            options,
            budget,
            &prefs,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    fn have_ffmpeg() -> bool {
        std::process::Command::new(sys::ffmpeg().ffmpeg)
            .arg("-version")
            .output()
            .is_ok()
    }

    #[test]
    fn pictures_with_one_name_all_come_out_and_a_bad_file_is_only_counted() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut files: Vec<PathBuf> = ["one", "two", "three"]
            .iter()
            .map(|d| dir.path().join(d).join("image.png"))
            .collect();
        for file in &files {
            photo(file, 300);
        }
        files.insert(1, dir.path().join("missing.png"));
        let made = shrink(dir.path(), &files, 40_000, None);
        assert_eq!((made.files.len(), made.failed), (3, 1), "{made:?}");
        let different: HashSet<_> = made.files.iter().collect();
        assert_eq!(different.len(), 3, "{made:?}");
        for file in &made.files {
            assert!(std::fs::metadata(file).unwrap().len() <= 40_000);
        }
    }

    #[test]
    fn files_for_one_email_fit_it_together() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..4)
            .map(|i| dir.path().join(format!("photo{i}.png")))
            .collect();
        for file in &files {
            photo(file, 300);
        }
        // Every file is under the limit by itself, but not all four in one message.
        let size = size_of(&files[0]);
        let limit = size * 2;
        let made = shrink(dir.path(), &files, limit, Some(limit));
        assert_eq!(made.files.len(), 4);
        let together: u64 = made.files.iter().map(|f| size_of(f)).sum();
        assert!(together <= limit, "{together} of {limit}");
        assert_eq!((made.before, made.after), (size * 4, together));
        // Without a shared limit there's nothing to do.
        let made = shrink(dir.path(), &files, limit, None);
        assert_eq!(made.files, files);
        assert!(made.all_untouched());
        assert!(summary(&made, true, limit, false, false).contains("already under"));
    }

    #[test]
    fn a_folder_counts_with_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("in")).unwrap();
        std::fs::write(dir.path().join("a"), [0; 10]).unwrap();
        std::fs::write(dir.path().join("in/b"), [0; 32]).unwrap();
        assert_eq!(size_of(dir.path()), 42);
        assert_eq!(size_of(&dir.path().join("in/b")), 32);
        assert_eq!(size_of(&dir.path().join("gone")), 0);
    }
}
