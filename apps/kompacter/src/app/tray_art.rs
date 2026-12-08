//! The tray icon (Windows, Linux) and the Dock icon (macOS) show what Kompacter is doing:
//! the press squashing the blob while a file shrinks (automatic clip jobs too), a check
//! for a few seconds after it worked, a dizzy blob with a red X after it failed (until the
//! panel opens), and the idle blob otherwise. They show the picked mascot: Kompacter's or
//! Discord's pre-drawn blob, or for a tinted color Kompacter's with its body recolored
//! (`recolor`). The macOS Dock keeps the style's blob for a tinted color.
//!
//! The art is drawn by tools/tray_icons.py into frontend/tray/. The only timers run while
//! a job does (frames) or for a few seconds after (back to idle): nothing ticks when idle.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use slint::{ComponentHandle, Image, Timer, TimerMode};
#[cfg(not(target_os = "macos"))]
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::{App, APP};
use crate::frontend::View;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mood {
    Idle,
    Busy,
    Done,
    Error,
}

/// The compressing loop: 16 frames at 10 fps.
const FRAMES: usize = 16;
const FRAME_TIME: Duration = Duration::from_millis(100);
/// Shown when animations are off: the press closed, the blob squished.
const STILL_FRAME: usize = 6;

/// Which blob the icon shows.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Blob {
    #[default]
    Kompacter,
    Discord,
    /// Kompacter's art with the body in this color (0xRRGGBB); `discord` is the style,
    /// for the Dock, which has no tinted art.
    Tinted {
        body: u32,
        discord: bool,
    },
}

impl Blob {
    /// The pre-drawn art to start from: 0 = Kompacter, 1 = Discord.
    fn art(self) -> usize {
        (self == Blob::Discord) as usize
    }

    /// The color to repaint the blob in, if any (the Dock has no tinted art).
    #[cfg(not(target_os = "macos"))]
    fn body(self) -> Option<u32> {
        match self {
            Blob::Tinted { body, .. } => Some(body),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct TrayArt {
    mood: Cell<Option<Mood>>,
    blob: Cell<Blob>,
    frame: Cell<usize>,
    /// The compressing frames for the tray's tint and size; empty unless busy.
    frames: RefCell<Vec<Image>>,
    /// The size (index into `SIZES`) the frames were cut at.
    #[cfg(not(target_os = "macos"))]
    size: Cell<usize>,
    anim: Timer,
}

impl App {
    /// The flow changed screens: compressing, finished or failed show in the icon.
    pub(crate) fn mood_for_view(&self, was: View) {
        let now = self.view();
        match now {
            View::Busy => self.set_mood(Mood::Busy),
            _ if now == was => {}
            View::Done if self.ui().get_done_ok() => self.set_mood(Mood::Done),
            View::Done | View::Error => self.set_mood(Mood::Error),
            // Cancelled (or left the busy screen some other way).
            _ if was == View::Busy => self.settle_mood(),
            _ => {}
        }
    }

    pub(super) fn set_mood(&self, mood: Mood) {
        let art = &self.tray_art;
        // Done and error are news for someone not looking: with the panel open it shows
        // the result itself, so the icon only ever says "compressing" or nothing. Hidden,
        // they stay until the panel is opened (`mood_seen`).
        if matches!(mood, Mood::Done | Mood::Error) && self.ui().window().is_visible() {
            return self.settle_mood();
        }
        if art.mood.get() == Some(mood) {
            return;
        }
        art.mood.set(Some(mood));
        art.frame.set(STILL_FRAME);
        art.anim.stop();
        art.frames.borrow_mut().clear();
        if mood == Mood::Busy && self.rich {
            art.frame.set(0);
            art.anim.start(TimerMode::Repeated, FRAME_TIME, || {
                if let Some(app) = APP.with(|a| a.borrow().upgrade()) {
                    let art = &app.tray_art;
                    art.frame.set((art.frame.get() + 1) % FRAMES);
                    app.show_mood();
                }
            });
        }
        self.show_mood();
    }

    /// Back to compressing if a job still runs, else idle.
    pub(super) fn settle_mood(&self) {
        let busy = self.view() == View::Busy || self.auto_busy.get();
        self.set_mood(if busy { Mood::Busy } else { Mood::Idle });
    }

    /// The panel opened from hidden: it shows the result, so the icon can stop saying it.
    pub(crate) fn mood_seen(&self) {
        if matches!(self.tray_art.mood.get(), Some(Mood::Done | Mood::Error)) {
            self.settle_mood();
        }
    }

    /// The mascot changed (or a tray appeared): redraw with the right blob.
    pub(super) fn tint_mood(&self, blob: Blob) {
        let art = &self.tray_art;
        if art.blob.replace(blob) != blob {
            art.frames.borrow_mut().clear();
            self.show_mood();
        }
    }

    pub(super) fn show_mood(&self) {
        let art = &self.tray_art;
        let mood = art.mood.get().unwrap_or(Mood::Idle);
        let blob = art.blob.get();
        #[cfg(not(target_os = "macos"))]
        if let Some(tray) = self.tray.borrow().as_ref() {
            // Picked every time, so a change of display scale applies without a restart.
            let size = tray_size();
            if art.size.replace(size) != size {
                art.frames.borrow_mut().clear();
            }
            let image = if mood == Mood::Busy {
                let mut frames = art.frames.borrow_mut();
                if frames.is_empty() {
                    *frames = strip(BUSY[blob.art()][size], FRAMES, blob.body());
                }
                frames.get(art.frame.get()).cloned()
            } else {
                // The strip holds idle, done, error.
                let index = match mood {
                    Mood::Done => 1,
                    Mood::Error => 2,
                    _ => 0,
                };
                strip(MOODS[blob.art()][size], 3, blob.body())
                    .into_iter()
                    .nth(index)
            };
            if let Some(image) = image {
                tray.set_art(image);
            }
        }
        #[cfg(target_os = "macos")]
        let tint = match blob {
            Blob::Tinted { discord, .. } => discord as usize,
            _ => blob.art(),
        };
        #[cfg(target_os = "macos")]
        crate::platform::set_dock_icon(match mood {
            // The bundle's own icon is the idle Kompacter blob.
            Mood::Idle if tint == 0 => None,
            Mood::Idle => Some(DOCK_IDLE_DISCORD),
            Mood::Done => Some(DOCK_DONE[tint]),
            Mood::Error => Some(DOCK_ERROR[tint]),
            Mood::Busy => Some(DOCK_BUSY[tint][art.frame.get()]),
        });
    }
}

/// Cuts an embedded strip of `count` square icons into images, the blob's body recolored
/// to `body` if given.
#[cfg(not(target_os = "macos"))]
fn strip(png: &[u8], count: usize, body: Option<u32>) -> Vec<Image> {
    let Some(all) = Image::load_from_data(png, Some("png"))
        .ok()
        .and_then(|i| i.to_rgba8())
    else {
        return Vec::new();
    };
    let n = all.height() as usize;
    let width = all.width() as usize;
    let pixels = all.as_slice();
    (0..count.min(width / n.max(1)))
        .map(|i| {
            let mut one = SharedPixelBuffer::<Rgba8Pixel>::new(n as u32, n as u32);
            let out = one.make_mut_slice();
            for y in 0..n {
                out[y * n..(y + 1) * n].copy_from_slice(&pixels[y * width + i * n..][..n]);
            }
            if let Some(body) = body {
                out.iter_mut().for_each(|p| recolor(p, body));
            }
            Image::from_rgba8(one)
        })
        .collect()
}

/// Kompacter's blob body (`mascot::MASCOTS[CLASSIC].body`), which the art is drawn around.
#[cfg(not(target_os = "macos"))]
const ART_BODY: u32 = 0x9cc4ff;

/// Repaints one pixel of Kompacter's blob in `body`. Only the blob is blue: the press is
/// grey, the check green, the X red, the face near black, so a saturated blue pixel is the
/// blob's. Its shading carries over: pixels darker than the art's body color go as much
/// darker than `body`, lighter ones as much toward white.
#[cfg(not(target_os = "macos"))]
fn recolor(p: &mut Rgba8Pixel, body: u32) {
    if p.a == 0 {
        return;
    }
    let (h, s, l) = hsl(p.r, p.g, p.b);
    if !(195.0..=240.0).contains(&h) || s < 0.35 {
        return;
    }
    let (_, _, art_l) = hsl(
        (ART_BODY >> 16) as u8,
        (ART_BODY >> 8) as u8,
        ART_BODY as u8,
    );
    let (th, ts, tl) = hsl((body >> 16) as u8, (body >> 8) as u8, body as u8);
    let l = if l <= art_l {
        tl * l / art_l
    } else {
        tl + (1.0 - tl) * (l - art_l) / (1.0 - art_l)
    };
    (p.r, p.g, p.b) = rgb(th, ts * s.min(1.0), l.clamp(0.0, 1.0));
}

/// Hue (degrees), saturation and lightness, each 0-1 but the hue.
#[cfg(not(target_os = "macos"))]
fn hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s, l)
}

#[cfg(not(target_os = "macos"))]
fn rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let byte = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (byte(r), byte(g), byte(b))
}

/// Icon sizes drawn for the tray.
#[cfg(not(target_os = "macos"))]
const SIZES: [u32; 5] = [16, 20, 24, 32, 48];

/// Which drawn size to hand the tray (an index into `SIZES`). Slint takes one image and
/// the shell scales it, so Windows gets its small-icon size for the current display scale
/// (16 px at 100 %, 24 at 150 %, 32 at 200 %); Linux tray hosts scale it themselves
/// (22-24 px usually), so they get 32.
#[cfg(not(target_os = "macos"))]
fn tray_size() -> usize {
    #[cfg(windows)]
    let want = crate::platform::tray_icon_px();
    #[cfg(not(windows))]
    let want = 32;
    SIZES
        .iter()
        .position(|&s| s >= want)
        .unwrap_or(SIZES.len() - 1)
}

macro_rules! art {
    ($($file:literal),* $(,)?) => {
        [$(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/frontend/tray/", $file)).as_slice()),*]
    };
}

// [tint][size]: tint 0 = Kompacter, 1 = Discord.
#[cfg(not(target_os = "macos"))]
static MOODS: [[&[u8]; 5]; 2] = [
    art!(
        "kompacter-moods-16.png",
        "kompacter-moods-20.png",
        "kompacter-moods-24.png",
        "kompacter-moods-32.png",
        "kompacter-moods-48.png",
    ),
    art!(
        "discord-moods-16.png",
        "discord-moods-20.png",
        "discord-moods-24.png",
        "discord-moods-32.png",
        "discord-moods-48.png",
    ),
];
#[cfg(not(target_os = "macos"))]
static BUSY: [[&[u8]; 5]; 2] = [
    art!(
        "kompacter-busy-16.png",
        "kompacter-busy-20.png",
        "kompacter-busy-24.png",
        "kompacter-busy-32.png",
        "kompacter-busy-48.png",
    ),
    art!(
        "discord-busy-16.png",
        "discord-busy-20.png",
        "discord-busy-24.png",
        "discord-busy-32.png",
        "discord-busy-48.png",
    ),
];

#[cfg(target_os = "macos")]
static DOCK_IDLE_DISCORD: &[u8] = art!("discord-dock-idle.png")[0];
#[cfg(target_os = "macos")]
static DOCK_DONE: [&[u8]; 2] = art!("kompacter-dock-done.png", "discord-dock-done.png");
#[cfg(target_os = "macos")]
static DOCK_ERROR: [&[u8]; 2] = art!("kompacter-dock-error.png", "discord-dock-error.png");
#[cfg(target_os = "macos")]
static DOCK_BUSY: [[&[u8]; FRAMES]; 2] = [
    art!(
        "kompacter-dock-busy-00.png",
        "kompacter-dock-busy-01.png",
        "kompacter-dock-busy-02.png",
        "kompacter-dock-busy-03.png",
        "kompacter-dock-busy-04.png",
        "kompacter-dock-busy-05.png",
        "kompacter-dock-busy-06.png",
        "kompacter-dock-busy-07.png",
        "kompacter-dock-busy-08.png",
        "kompacter-dock-busy-09.png",
        "kompacter-dock-busy-10.png",
        "kompacter-dock-busy-11.png",
        "kompacter-dock-busy-12.png",
        "kompacter-dock-busy-13.png",
        "kompacter-dock-busy-14.png",
        "kompacter-dock-busy-15.png",
    ),
    art!(
        "discord-dock-busy-00.png",
        "discord-dock-busy-01.png",
        "discord-dock-busy-02.png",
        "discord-dock-busy-03.png",
        "discord-dock-busy-04.png",
        "discord-dock-busy-05.png",
        "discord-dock-busy-06.png",
        "discord-dock-busy-07.png",
        "discord-dock-busy-08.png",
        "discord-dock-busy-09.png",
        "discord-dock-busy-10.png",
        "discord-dock-busy-11.png",
        "discord-dock-busy-12.png",
        "discord-dock-busy-13.png",
        "discord-dock-busy-14.png",
        "discord-dock-busy-15.png",
    ),
];

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn strips_hold_every_icon() {
        for tint in 0..2 {
            for (size, &n) in SIZES.iter().enumerate() {
                let moods = strip(MOODS[tint][size], 3, None);
                let busy = strip(BUSY[tint][size], FRAMES, None);
                assert_eq!((moods.len(), busy.len()), (3, FRAMES));
                for image in moods.iter().chain(&busy) {
                    assert_eq!((image.size().width, image.size().height), (n, n));
                }
            }
        }
    }

    fn px(rgb: u32) -> Rgba8Pixel {
        Rgba8Pixel {
            r: (rgb >> 16) as u8,
            g: (rgb >> 8) as u8,
            b: rgb as u8,
            a: 255,
        }
    }

    #[test]
    fn recolor_paints_only_the_blob() {
        let pink = 0xff8fc6;
        // The art's body color becomes the picked body color.
        let mut body = px(ART_BODY);
        recolor(&mut body, pink);
        let (r, g, b) = (body.r as i32, body.g as i32, body.b as i32);
        assert!((r - 0xff).abs() <= 2 && (g - 0x8f).abs() <= 2 && (b - 0xc6).abs() <= 2);
        // The press (grey), check (green), X (red) and face (near black) stay as drawn.
        for keep in [0xc8ccd2, 0x2fb34a, 0xe5342e, 0x1b2333] {
            let mut p = px(keep);
            recolor(&mut p, pink);
            assert_eq!(p, px(keep));
        }
    }

    #[test]
    fn tinted_strips_change_the_blob() {
        let plain = strip(MOODS[0][4], 3, None);
        let pink = strip(MOODS[0][4], 3, Some(0xff8fc6));
        assert_eq!(pink.len(), 3);
        assert_ne!(
            plain[0].to_rgba8().unwrap().as_slice(),
            pink[0].to_rgba8().unwrap().as_slice()
        );
    }
}
