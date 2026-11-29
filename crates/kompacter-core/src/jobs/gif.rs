//! Short clips as GIFs that fit the limit. ffmpeg decodes, paces and scales the frames and
//! gifski makes the GIF: a libimagequant palette for every frame, with its dithering,
//! denoising and lossy LZW tuned together. Frames stream from one to the other, so only
//! a few are in memory at a time.
//!
//! GIF size grows with width² × frame rate, so one test encode in the middle of the
//! ladder predicts which step fits; then at most a few more encodes walk down until it
//! does, each one correcting the prediction. Every width and frame rate is tried at a
//! lower gifski quality before the next smaller one. HDR clips are tone-mapped to SDR
//! when ffmpeg can.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use gifski::progress::ProgressReporter;
use imgref::ImgVec;
use rgb::RGBA8;

use super::{file_size, input_args, name_of, with_ext, Ctx};
use crate::error::{Error, Result};
use crate::ffmpeg::{args, scaled, Progress};
use crate::hdr;
use crate::plan::Trim;
use crate::probe::MediaInfo;
use crate::Speed;

/// Longer clips make huge GIFs that look bad: offer video instead.
pub const MAX_GIF_SECONDS: f64 = 30.0;

/// Width and frame rate, best first.
const LADDER: [(u32, f64); 13] = [
    (800, 20.0),
    (720, 15.0),
    (640, 15.0),
    (540, 15.0),
    (480, 15.0),
    (400, 15.0),
    (360, 12.0),
    (320, 12.0),
    (270, 10.0),
    (240, 10.0),
    (200, 10.0),
    (160, 8.0),
    (120, 8.0),
];
/// The test encode: the middle of the ladder, at the first quality.
const PROBE: usize = 5;

/// gifski quality at each width and frame rate, best first. 90 is gifski's own sweet
/// spot. 80 (lossier LZW, lighter dithering) is about 15% smaller, a gentler step than
/// most moves down the ladder, so it comes before the picture shrinks. Below 80, noise
/// and banding show and a smaller picture looks better.
const QUALITIES: [u8; 2] = [90, 80];
/// About how big a GIF is at each quality, next to the first (until an encode measures it).
const QUALITY_SIZE: [f64; 2] = [1.0, 0.85];

/// Rough bytes per pixel per frame of a dithered GIF of everyday footage, at the first
/// quality. (gifski's come out a little smaller than ffmpeg's palettegen ones did on
/// camera footage, a little bigger on screen recordings.)
const BYTES_PER_PIXEL_FRAME: f64 = 0.3;

/// How often the bar moves while gifski finishes the last frames.
const TICK: Duration = Duration::from_millis(50);

/// One encode's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Step {
    width: u32,
    fps: f64,
    /// Into `QUALITIES`.
    quality: usize,
}

impl Step {
    /// Relative size: width² × frame rate, scaled for the quality.
    fn cost(self) -> f64 {
        let width = f64::from(self.width);
        width * width * self.fps * QUALITY_SIZE[self.quality]
    }
}

/// The ladder for this clip, never wider than the source or faster than its frame rate:
/// each width and frame rate at every quality.
fn ladder(info: &MediaInfo) -> Vec<Step> {
    let (sw, sfps) = info
        .video
        .as_ref()
        .map(|v| (v.width, if v.fps > 0.0 { v.fps } else { 30.0 }))
        .unwrap_or((640, 30.0));
    let mut sizes: Vec<(u32, f64)> = LADDER
        .iter()
        .map(|&(w, f)| (w.min(sw) & !1, f.min(sfps)))
        .collect();
    sizes.dedup();
    sizes
        .into_iter()
        .flat_map(|(width, fps)| {
            (0..QUALITIES.len()).map(move |quality| Step {
                width,
                fps,
                quality,
            })
        })
        .collect()
}

/// A quick guess for the trimmer: the width and frame rate a GIF of `seconds` would get.
pub fn guess(info: &MediaInfo, seconds: f64, target: u64) -> Option<(u32, f64)> {
    let v = info.video.as_ref()?;
    let aspect = v.height as f64 / v.width.max(1) as f64;
    ladder(info)
        .into_iter()
        .find(|s| s.cost() * aspect * seconds * BYTES_PER_PIXEL_FRAME <= target as f64)
        .map(|s| (s.width, s.fps))
}

/// The frame size at `width`: the video's shape, with an even height (like ffmpeg's `-2`).
fn frame_size(info: &MediaInfo, width: u32) -> Result<(u32, u32)> {
    match &info.video {
        Some(v) if v.width > 0 && v.height > 0 => {
            let height = f64::from(width) * f64::from(v.height) / f64::from(v.width);
            Ok((width.max(2), ((height / 2.0).round() as u32 * 2).max(2)))
        }
        // ffprobe can't tell (animated WebP before ffmpeg 8): ffmpeg can't decode it either.
        _ => Err(Error::Ffmpeg("unknown picture size".into())),
    }
}

/// One GIF at `step`. `tonemap`: HDR colours to SDR first (see `hdr`).
fn encode(
    ctx: &Ctx,
    info: &MediaInfo,
    trim: Option<Trim>,
    step: Step,
    tonemap: bool,
    out: &Path,
    progress: Progress,
) -> Result<u64> {
    let (width, height) = frame_size(info, step.width)?;
    let fps = step.fps;
    // ffmpeg cuts, paces, scales and converts, so gifski gets exactly the frames it encodes.
    let limit = trim.map_or_else(String::new, |t| format!("trim=end={:.6},", t.len()));
    // After the frame rate and the scale: far fewer pixels to tone-map at GIF sizes.
    let tone = if tonemap {
        format!("{},", hdr::tonemap(info.video.as_ref().and_then(|v| v.hdr)))
    } else {
        String::new()
    };
    let filter = format!(
        "[0:v:0]{limit}fps={fps},scale={width}:{height}:flags=lanczos,{tone}format=rgba[g]"
    );
    let mut a = input_args(&info.path, trim);
    a.extend(args(["-filter_complex"]));
    a.push(filter.into());
    a.extend(args(["-map", "[g]", "-an"]));
    a.extend(args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]));

    let secs = trim.map_or(info.duration, |t| t.len());
    let expected = (secs * fps).round().max(1.0);
    let settings = gifski::Settings {
        // The frames are already this size: gifski mustn't shrink big ones on its own.
        width: Some(width),
        height: Some(height),
        quality: QUALITIES[step.quality],
        fast: ctx.speed == Speed::Fast,
        repeat: gifski::Repeat::Infinite,
    };
    let mut file = BufWriter::new(File::create(out)?);
    ctx.ff.stream(&a, ctx.cancel, |stdout| {
        crate::THREAD_POOL_USED.store(true, std::sync::atomic::Ordering::Relaxed);
        let (collector, writer) = gifski::new(settings).map_err(gif_error)?;
        let written = AtomicUsize::new(0);
        let mut report = || {
            let done = written.load(Ordering::Relaxed) as f64 / expected;
            progress(done.min(1.0) as f32);
        };
        std::thread::scope(|scope| {
            let file = &mut file;
            let mut counter = Written {
                frames: &written,
                cancel: ctx.cancel,
            };
            let gif = scope.spawn(move || writer.write(file, &mut counter));
            let fed = feed(
                stdout,
                collector,
                (width, height),
                fps,
                ctx.cancel,
                &mut report,
            );
            // gifski still has the last few frames to finish.
            while !gif.is_finished() {
                report();
                std::thread::sleep(TICK);
            }
            let wrote = gif.join().unwrap_or(Err(gifski::Error::ThreadSend));
            match (fed, wrote) {
                (Ok(()), wrote) => wrote.map_err(gif_error),
                // Reading failed or the job was cancelled; gifski only stopped after it.
                (Err(e), Ok(()) | Err(gifski::Error::ThreadSend | gifski::Error::Aborted)) => {
                    Err(e)
                }
                // gifski failed first (say, the disk is full); feeding it only noticed.
                (Err(_), Err(e)) => Err(gif_error(e)),
            }
        })
    })?;
    file.flush()?;
    drop(file);
    file_size(out)
}

/// ffmpeg's frames to gifski as they arrive, so only one is held here (gifski holds a few
/// more in its pipeline). Returns at the end of ffmpeg's output.
fn feed(
    stdout: &mut impl Read,
    collector: gifski::Collector,
    (width, height): (u32, u32),
    fps: f64,
    cancel: &AtomicBool,
    fed: &mut dyn FnMut(),
) -> Result<()> {
    let (width, height) = (width as usize, height as usize);
    let mut index = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let mut pixels = vec![RGBA8::default(); width * height];
        match stdout.read_exact(rgb::bytemuck::cast_slice_mut(&mut pixels)) {
            Ok(()) => {}
            // The end (a cut-off last frame is dropped).
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        let pixels = ImgVec::new(pixels, width, height);
        collector
            .add_frame_rgba(index, pixels, index as f64 / fps)
            .map_err(gif_error)?;
        index += 1;
        fed();
    }
}

/// Counts the frames gifski has written, and stops it when the job is cancelled.
struct Written<'a> {
    frames: &'a AtomicUsize,
    cancel: &'a AtomicBool,
}

impl ProgressReporter for Written<'_> {
    fn increase(&mut self) -> bool {
        self.frames.fetch_add(1, Ordering::Relaxed);
        !self.cancel.load(Ordering::Relaxed)
    }
}

/// gifski's errors as ours. Its I/O errors are from writing the GIF.
fn gif_error(e: gifski::Error) -> Error {
    match e {
        gifski::Error::Io(e) => Error::Io(e),
        gifski::Error::NoFrames => Error::Unsupported("no frames to make a GIF of".into()),
        e => Error::Unsupported(format!("can't make this GIF: {e}")),
    }
}

pub(crate) fn fit(
    ctx: &Ctx,
    info: &MediaInfo,
    trim: Option<Trim>,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<PathBuf> {
    if info.video.is_none() {
        return Err(Error::Unsupported("a GIF needs a video".into()));
    }
    let secs = trim.map(|t| t.len()).unwrap_or(info.duration);
    if secs > MAX_GIF_SECONDS + 0.05 {
        return Err(Error::TooLong { seconds: secs });
    }
    let steps = ladder(info);
    let out = with_ext(out_base, "gif");
    let staging = tempfile::tempdir_in(out.parent().unwrap_or_else(|| Path::new(".")))?;
    let probe_out = staging.path().join("probe.gif");
    let candidate_out = staging.path().join("candidate.gif");

    // Test encode in the middle, at the first quality.
    let probe = PROBE.min(steps.len() / QUALITIES.len() - 1) * QUALITIES.len();
    let mut tonemap = super::tonemap(ctx, info);
    let mut probe_encode = |tone| {
        let mut p = scaled(&mut *progress, 0.0, 0.4);
        encode(ctx, info, trim, steps[probe], tone, &probe_out, &mut p)
    };
    let size = match probe_encode(tonemap) {
        // The tone-map filters can still refuse an oddly tagged file: make it as before.
        Err(Error::Ffmpeg(_)) if tonemap => {
            tonemap = false;
            probe_encode(false)?
        }
        size => size?,
    };
    // Bytes per unit of cost, as the latest encode measured it.
    let mut per_cost = size as f64 / steps[probe].cost();
    let mut best = size;
    // The untried steps that could be worth it: better than the best one that fits, and
    // smaller than the last one that didn't.
    let (mut fitting, mut untried) = if size <= target {
        (Some(probe_out.as_path()), 0..probe)
    } else {
        (None, probe + 1..steps.len())
    };
    // At most four more encodes: the best step predicted to fit, and after a miss the
    // best smaller one predicted from that miss. With nothing predicted to fit, the
    // smallest step is the last try.
    for attempt in 0..4 {
        let predicted = untried
            .clone()
            .find(|&i| per_cost * steps[i].cost() <= target as f64 * 0.92);
        let i = match predicted {
            Some(i) => i,
            None if fitting.is_none() && !untried.is_empty() => untried.end - 1,
            None => break,
        };
        let from = 0.4 + 0.15 * attempt as f32;
        let size = encode(
            ctx,
            info,
            trim,
            steps[i],
            tonemap,
            &candidate_out,
            &mut scaled(&mut *progress, from, (from + 0.15).min(1.0)),
        )?;
        best = best.min(size);
        if size <= target {
            fitting = Some(&candidate_out);
            break;
        }
        per_cost = size as f64 / steps[i].cost();
        untried.start = i + 1;
    }
    if let Some(path) = fitting {
        std::fs::rename(path, &out)?;
        progress(1.0);
        return Ok(out);
    }
    Err(Error::DoesNotFit {
        what: name_of(&info.path),
        target,
        best,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{MediaKind, PlaybackInfo, VideoStream};

    fn clip(width: u32, height: u32, fps: f64) -> MediaInfo {
        MediaInfo {
            path: "clip.mp4".into(),
            size_bytes: 0,
            kind: MediaKind::Video,
            duration: 6.0,
            video: Some(VideoStream {
                width,
                height,
                fps,
                codec: "h264".into(),
                pix_fmt: "yuv420p".into(),
                bitrate_kbps: None,
                hdr: None,
                rotated: false,
            }),
            audio: None,
            has_alpha: false,
            playback: PlaybackInfo::default(),
        }
    }

    #[test]
    fn each_size_is_tried_at_a_lower_quality_before_the_next_smaller_one() {
        let steps = ladder(&clip(1280, 720, 30.0));
        assert_eq!(steps.len(), LADDER.len() * QUALITIES.len());
        for pair in steps.chunks(2) {
            assert_eq!((pair[0].width, pair[0].fps), (pair[1].width, pair[1].fps));
            assert_eq!((pair[0].quality, pair[1].quality), (0, 1));
        }
        // Every step is predicted smaller than the one before.
        assert!(steps.windows(2).all(|w| w[1].cost() < w[0].cost()));
        let probe = PROBE * QUALITIES.len();
        assert_eq!((steps[probe].width, steps[probe].quality), (400, 0));

        // Never wider than the source or faster than its frame rate.
        let small = ladder(&clip(500, 300, 10.0));
        assert_eq!((small[0].width, small[0].fps), (500, 10.0));
        assert!(small.iter().all(|s| s.width <= 500 && s.fps <= 10.0));
        assert_eq!(small.len() % QUALITIES.len(), 0);
    }

    #[test]
    fn frames_keep_the_shape_with_an_even_height() {
        assert_eq!(frame_size(&clip(1280, 720, 30.0), 400).unwrap(), (400, 226));
        assert_eq!(frame_size(&clip(720, 1280, 30.0), 400).unwrap(), (400, 712));
        assert_eq!(frame_size(&clip(1000, 1, 30.0), 400).unwrap(), (400, 2));
        assert!(matches!(
            frame_size(&clip(0, 0, 30.0), 400),
            Err(Error::Ffmpeg(_))
        ));
    }

    #[test]
    fn guess_shrinks_with_the_target() {
        let info = clip(1280, 720, 30.0);
        let big = guess(&info, 4.0, 20 << 20).unwrap();
        let small = guess(&info, 4.0, 1 << 20).unwrap();
        assert_eq!(big, (800, 20.0));
        assert!(small.0 < big.0, "{small:?}");
        assert_eq!(guess(&info, 30.0, 1_000), None);
    }
}
