//! Dev builds only: screens with sample data (`KOMPACTER_DEMO`) and snapshots of the window
//! (`KOMPACTER_SNAPSHOT`), for screenshots and CI's review images.

use super::*;

/// Dev builds only: the chat app a demo paste guard is for,
/// `KOMPACTER_GUARD_APP=slack|whatsapp|telegram|signal` (default Discord).
pub fn guard_app() -> &'static str {
    match std::env::var("KOMPACTER_GUARD_APP").as_deref() {
        Ok("slack") => "slack",
        Ok("whatsapp") => "whatsapp",
        Ok("telegram") => "telegram",
        Ok("signal") => "signal",
        _ => "discord",
    }
}

/// Dev builds only: after the opening animation, write the window's contents to `out`
/// as a PNG and quit (exit code 3 if the snapshot or the file fails).
pub fn snapshot_and_quit(app: &Rc<App>, out: PathBuf) {
    app.show_with(false);
    let weak = Rc::downgrade(app);
    slint::Timer::single_shot(Duration::from_millis(2500), move || {
        let Some(app) = weak.upgrade() else { return };
        let result = app
            .ui()
            .window()
            .take_snapshot()
            .map_err(|e| e.to_string())
            .and_then(|shot| {
                let file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
                let mut png =
                    png::Encoder::new(std::io::BufWriter::new(file), shot.width(), shot.height());
                png.set_color(png::ColorType::Rgba);
                png.set_depth(png::BitDepth::Eight);
                let mut writer = png.write_header().map_err(|e| e.to_string())?;
                writer
                    .write_image_data(shot.as_bytes())
                    .map_err(|e| e.to_string())
            });
        match result {
            Ok(()) => {
                println!("snapshot: {}", out.display());
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("snapshot failed: {e}");
                std::process::exit(3);
            }
        }
    });
}

/// Dev builds only: `KOMPACTER_DEMO=big|fits|fits-done|split|trim|busy|done|toobig|parts|error|settings|drag|discord|welcome(-2|-3|-4|-preference)|news|update|update-screen|update-settings|updating|update-failed`
/// shows a screen with sample data, for screenshots. `KOMPACTER_MASCOT=<color id>` shows
/// it in that mascot color (not saved).
pub fn show(app: &Rc<App>, which: &str) {
    use crate::frontend::{DetailRow, DiffRow};

    if let Ok(id) = std::env::var("KOMPACTER_MASCOT") {
        app.settings.borrow_mut().mascot = id;
        app.sync_settings();
    }
    let ui = app.ui();
    ui.set_file_name("Valorant clutch 4K.mp4".into());
    ui.set_file_meta("1:42 · 2560×1440 · 128 MB".into());
    ui.set_file_kind("video".into());
    ui.set_meter_fill(0.92);
    ui.set_meter_limit(0.15);
    ui.set_over_text("108 MB too big".into());
    ui.set_sum_before("128 MB".into());
    ui.set_sum_after("≤ 20 MB".into());
    ui.set_compress_label("Compress to 720p".into());
    ui.set_can_trim(true);
    ui.set_progress(0.42);
    ui.set_squeeze(0.42);
    ui.set_busy_left("About 40 s left".into());
    ui.set_done_ok(true);
    ui.set_done_title("Copied".into());
    ui.set_done_sub("19.4 MB · 720p · 6.6× smaller".into());
    ui.set_error_text("ffprobe couldn't read this file".into());
    ui.set_trim_dur(102.0);
    ui.set_trim_a(12.0);
    ui.set_trim_b(40.0);
    ui.set_trim_range("0:12 – 0:40 · 28 s".into());
    ui.set_trim_big("≈ 14.2 MB".into());
    ui.set_trim_status("Fits 20 MB".into());
    ui.set_trim_grade(2);
    ui.set_trim_big("720p".into());
    ui.set_trim_details(ModelRc::new(VecModel::from(vec![
        DetailRow {
            label: "Resolution".into(),
            value: "2560×1440 → 1280×720".into(),
        },
        DetailRow {
            label: "Frame rate".into(),
            value: "60 → 30 fps".into(),
        },
        DetailRow {
            label: "Bitrate".into(),
            value: "1.9 Mbps video · 96 kbps audio".into(),
        },
    ])));
    match which {
        "big" => ui.set_view(View::Big),
        "details" | "folder" => {
            let r = |depth: i32, icon: &str, label: &str, before: &str, after: &str| DiffRow {
                depth,
                icon: icon.into(),
                label: label.into(),
                before: before.into(),
                after: after.into(),
                changed: before != after,
            };
            let rows = if which == "folder" {
                ui.set_file_name("Memes".into());
                ui.set_file_meta("84.1 MB".into());
                ui.set_file_kind("folder".into());
                vec![
                    r(0, "dir", "Memes", "84.1 MB", "19.6 MB"),
                    r(1, "dir", "clips", "61.2 MB", "13.9 MB"),
                    r(2, "file", "funny cat.mp4", "40.8 MB", "9.3 MB"),
                    r(2, "file", "fail.mp4", "20.4 MB", "4.6 MB"),
                    r(1, "dir", "pics", "22.6 MB", "5.4 MB"),
                    r(2, "file", "dog.png", "12.1 MB", "2.8 MB"),
                    r(2, "file", "meme.jpg", "10.5 MB", "2.6 MB"),
                    r(1, "file", "readme.txt", "3 KB", "3 KB"),
                ]
            } else {
                vec![
                    r(0, "", "Resolution", "2560×1440", "1280×720"),
                    r(0, "", "Frame rate", "60 fps", "30 fps"),
                    r(0, "", "Codec", "H.264", "AV1"),
                    r(0, "", "Bitrate", "10 Mbps", "1.6 Mbps"),
                    r(0, "", "Size", "128 MB", "≤ 20 MB"),
                ]
            };
            ui.set_diff(ModelRc::new(VecModel::from(rows)));
            ui.set_diff_open(true);
            ui.set_compress_label("Compress".into());
            ui.set_view(View::Big);
        }
        // A file that already fits: copy it, or make it smaller anyway. And its result.
        "fits" | "fits-done" => {
            ui.set_file_name("Lake at sunset.jpg".into());
            ui.set_file_meta("8160×6120 · 11.0 MB".into());
            ui.set_file_kind("image".into());
            ui.set_meter_fill(0.51);
            ui.set_meter_limit(0.92);
            ui.set_over_ok(true);
            ui.set_over_text("Fits".into());
            ui.set_sum_before("11.0 MB".into());
            ui.set_sum_after("11.0 MB".into());
            ui.set_compress_label("Copy".into());
            ui.set_copy_only(true);
            ui.set_can_shrink(true);
            ui.set_can_trim(false);
            ui.set_done_sub("11.0 MB · already fits".into());
            ui.set_done_shrink(true);
            ui.set_view(if which == "fits" {
                View::Big
            } else {
                View::Done
            });
        }
        "split" => {
            ui.set_split_count(3);
            ui.set_view(View::Big);
        }
        "toobig" => {
            ui.set_done_ok(false);
            ui.set_done_split(true);
            ui.set_done_title("Still too big".into());
            ui.set_done_sub("48 MB · too big for one file".into());
            ui.set_view(View::Done);
        }
        "parts" => {
            ui.set_done_title("Copied 3 parts".into());
            ui.set_done_sub("3 files · each under 20 MB".into());
            ui.set_view(View::Done);
        }
        "trim" => {
            ui.set_trim_a_text("0:12.000".into());
            ui.set_trim_b_text("0:40.000".into());
            ui.set_trim_pos(20.0);
            ui.set_trim_range("28.0 s".into());
            ui.set_trim_time("0:12.000".into());
            ui.set_win_h(624.0);
            ui.set_view(View::Trim);
        }
        "busy" => ui.set_view(View::Busy),
        "done" => ui.set_view(View::Done),
        "error" => ui.set_view(View::Error),
        "settings" => {
            ui.set_win_h(600.0);
            ui.set_view(View::Settings);
        }
        "drag" => ui.set_dragging(true),
        "news" => app.whats_new(news::NOTES[0].0, news::NOTES[0].1),
        "update" => ui.set_update_version("0.0.8".into()),
        // The "Update available" screen, and Settings with the version and update rows.
        "update-screen" | "update-settings" => {
            if which == "update-settings" {
                ui.set_win_h(600.0);
                ui.set_view(View::Settings);
            } else {
                ui.set_view(View::Update);
            }
            ui.set_update_version("0.2.0".into());
            ui.set_app_version("0.1.2".into());
            let prefs = ui.global::<Prefs>();
            prefs.set_update_version("0.2.0".into());
            prefs.set_app_version("0.1.2".into());
        }
        // The update screen while it downloads, and after the download failed.
        "updating" | "update-failed" => {
            ui.set_update_version("0.2.0".into());
            ui.set_update_progress(0.42);
            ui.set_update_failed(which == "update-failed");
            app.updating.set(true);
            app.set_view(View::Updating);
        }
        "tip" => ui.set_tray_tip(true),
        // Numbered demos open the corresponding available step.
        "welcome" | "welcome-1" | "welcome-2" | "welcome-3" | "welcome-4"
        | "welcome-preference" => {
            app.welcome();
            let step = which
                .strip_prefix("welcome-")
                .and_then(|n| n.parse::<i32>().ok());
            let final_step = ui.get_welcome_features().row_count() as i32;
            ui.set_welcome_step(if which == "welcome-preference" {
                final_step
            } else {
                step.map_or(0, |n| n - 1).clamp(0, final_step)
            });
        }
        "quick" | "quick-busy" | "quick-done" | "guard" | "quick-empty" => {
            app.quick.set(true);
            ui.set_guard(which == "guard");
            app.guard
                .set((which == "guard").then_some(sys::PasteTarget::Window(1)));
            ui.set_sum_after("≤ 20 MB".into());
            if which == "guard" {
                let id = guard_app();
                app.guard_app.set(Some(id));
                ui.set_guard_brand(id.into());
                let limit = bytes(app.chat_limit(id));
                ui.set_sum_after(format!("≤ {limit}").into());
            }
            let real = match which {
                "quick-busy" => View::Busy,
                "quick-done" => View::Done,
                "quick-empty" => View::Quick,
                _ => View::Big,
            };
            if which == "quick-empty" {
                ui.set_quick_state(5);
                app.quick_real.set(View::Idle);
            }
            if which == "quick-done" {
                ui.set_done_sub("19.4 MB · 6.6× smaller".into());
            }
            ui.set_busy_left("About 40 s left".into());
            app.set_view(real);
            // The quick bar opens itself (normally the shortcut or the guard does).
            app.show();
        }
        "trim-gif" => {
            ui.set_trim_a_text("0:12.000".into());
            ui.set_trim_b_text("0:20.000".into());
            ui.set_trim_b(20.0);
            ui.set_trim_pos(15.0);
            ui.set_trim_range("8.0 s".into());
            ui.set_trim_time("0:15.000".into());
            ui.set_trim_mode(2);
            ui.set_trim_big("GIF".into());
            ui.set_trim_grade(0);
            ui.set_trim_status("About 480 px wide · 15 fps".into());
            ui.set_trim_button("Make GIF".into());
            ui.set_win_h(624.0);
            ui.set_view(View::Trim);
        }
        "auto" => {
            let mut s = app.settings.borrow_mut();
            s.paste_guard = true;
            s.watch_folders = true;
            s.clip_folders = vec![
                "C:\\Users\\LS\\Videos\\Medal".into(),
                "C:\\Users\\LS\\Videos\\Captures".into(),
            ];
            drop(s);
            app.sync_settings();
            ui.set_win_h(600.0);
            ui.set_view(View::Settings);
        }
        "discord" => {
            app.settings.borrow_mut().style = "discord".into();
            app.settings.borrow_mut().discord_theme = "ash".into();
            app.sync_settings();
        }
        _ => {}
    }
}
