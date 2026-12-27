//! Kompacter's engine: fit any file under an upload limit, fully on this machine.
//!
//! - [`Engine::probe`] reads what a file is (video, audio, image, folder, other).
//! - [`Engine::estimate`] is pure math for live UI readouts (no encoding).
//! - [`Engine::compress`] does the work with ffmpeg, reporting progress and honouring cancel.

pub mod error;
pub mod ffmpeg;
pub mod formats;
pub mod gpu;
mod hdr;
mod jobs;
pub mod plan;
pub mod probe;
pub mod size;
mod thumbs;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub use error::{Error, Result};
pub use ffmpeg::Ffmpeg;
pub use formats::{ArchiveFormat, AudioFormat, CompressionPreference, ImageFormat, VideoCodec};
pub use gpu::Encoder;
#[doc(hidden)]
pub use hdr::use_colour_tables;
pub use jobs::split::MAX_PARTS;
pub use plan::{Quality, Trim, VideoPlan};
pub use probe::{Hdr, MediaInfo, MediaKind};
pub use thumbs::scrub::TimedFrame;
pub use thumbs::Frames;
pub use thumbs::PCM_RATE as PREVIEW_PCM_RATE;

/// What to do with a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Re-encode so it lands under the limit (quality adapts).
    #[default]
    Fit,
    /// Only cut the selected range, no re-encode (size adapts).
    KeepQuality,
    /// A GIF of a short clip (up to `MAX_GIF_SECONDS`), sized to fit.
    Gif,
}

pub use jobs::gif::MAX_GIF_SECONDS;

/// Set once gifski has run: its quantizer works on rayon's global thread pool, which then
/// stays for the life of the process.
pub(crate) static THREAD_POOL_USED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether rayon's global thread pool may exist (a GIF was made). Its idle threads keep
/// what they freed in their own allocator caches until they run again, so an app that
/// gives memory back has to ask them too (see the app's `release_memory`).
pub fn thread_pool_used() -> bool {
    THREAD_POOL_USED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Encoder speed vs. efficiency.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    Fast,
    #[default]
    Balanced,
    Quality,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub target_bytes: u64,
    pub mode: Mode,
    pub trim: Option<Trim>,
    /// Where results go. Defaults to the input's folder.
    pub out_dir: Option<PathBuf>,
    /// The result's name, without `.kompacter` and the extension. Defaults to the input's.
    /// Files with the same name going to one folder need different ones.
    pub out_name: Option<String>,
    pub speed: Speed,
    /// Use a hardware encoder when one works (falls back to CPU on any failure).
    pub gpu: bool,
    /// When one file can't fit well: video/audio are cut into playable parts, folders
    /// are packed into separate archives, and other files become numbered volumes.
    pub split: bool,
    /// Make the file smaller even when it already fits: aim for `SMALLER` of its size,
    /// still under the limit. It comes back untouched when it can't get there. For whole
    /// files in `Mode::Fit`; a trim or a split already changes the size.
    pub smaller: bool,
    pub video_codec: VideoCodec,
    pub audio_format: AudioFormat,
    pub image_format: ImageFormat,
    pub archive: ArchiveFormat,
}

impl Options {
    pub fn new(target_bytes: u64) -> Self {
        Options {
            target_bytes,
            mode: Mode::Fit,
            trim: None,
            out_dir: None,
            out_name: None,
            speed: Speed::Balanced,
            gpu: true,
            split: false,
            smaller: false,
            video_codec: VideoCodec::H264,
            audio_format: AudioFormat::Auto,
            image_format: ImageFormat::Auto,
            archive: ArchiveFormat::Zip,
        }
    }
}

/// What `Options::smaller` aims for, as parts of the file's size: half, which anyone
/// notices, or else a fifth off, for documents and archives that are mostly text.
const SMALLER: [(u64, u64); 2] = [(1, 2), (4, 5)];

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub fits: bool,
    /// True when the file already fit and nothing was written.
    pub untouched: bool,
    /// Every file made, in order, when it was split into parts (`path` is the first).
    /// Empty for a single file. `output_bytes` is then the total.
    pub parts: Vec<PathBuf>,
}

/// One line of a folder's before → after view.
#[derive(Debug, Clone, Serialize)]
pub struct TreeRow {
    /// 0 is the folder itself.
    pub depth: u32,
    pub name: String,
    pub is_dir: bool,
    pub before: u64,
    /// Estimated (media and documents shrink to their share of the limit).
    pub after: u64,
}

/// Live numbers for the UI. Cheap enough to recompute on every trim-handle drag.
#[derive(Debug, Clone, Serialize)]
pub struct Estimate {
    pub kind: MediaKind,
    pub original_bytes: u64,
    pub target_bytes: u64,
    /// Length of the selection (or whole file), in seconds.
    pub seconds: f64,
    pub fits_as_is: bool,
    /// Keep-quality mode: expected size of the cut.
    pub keep_quality_bytes: Option<u64>,
    /// Fit mode, video: resolution/bitrate/quality we'd use.
    pub video: Option<VideoPlan>,
    /// Fit mode, audio: bitrate we'd use (`None` = too long to fit).
    pub audio_kbps: Option<u32>,
    /// Suggested number of parts for video/audio, or how many volumes a single image
    /// or other file would need before compression (at most `MAX_PARTS`).
    pub parts: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Engine {
    ff: Ffmpeg,
    /// Working hardware encoders per video codec (H.264, H.265, AV1), found on first use.
    encoders: [OnceLock<Vec<Encoder>>; 3],
    /// Whether ffmpeg has the HDR tone-mapping filters, found on first use.
    tonemap: OnceLock<bool>,
}

impl Engine {
    pub fn new(ff: Ffmpeg) -> Self {
        Engine {
            ff,
            encoders: Default::default(),
            tonemap: OnceLock::new(),
        }
    }

    /// True when HDR videos get tone-mapped to SDR (ffmpeg has `zscale` and `tonemap`).
    /// Checked once, then cached.
    pub fn can_tonemap(&self) -> bool {
        *self.tonemap.get_or_init(|| hdr::detect(&self.ff))
    }

    /// Hardware encoders that work on this PC, best first. Detected once, then cached.
    pub fn hw_encoders(&self) -> &[Encoder] {
        self.hw_encoders_for(VideoCodec::H264)
    }

    /// Hardware encoders for this codec that work on this PC, best first (cached).
    pub fn hw_encoders_for(&self, codec: VideoCodec) -> &[Encoder] {
        self.encoder_cache(codec)
            .get_or_init(|| gpu::detect(&self.ff, codec))
    }

    fn encoder_cache(&self, codec: VideoCodec) -> &OnceLock<Vec<Encoder>> {
        &self.encoders[match codec {
            VideoCodec::H264 => 0,
            VideoCodec::H265 => 1,
            VideoCodec::Av1 => 2,
        }]
    }

    fn hw_encoders_for_job(&self, codec: VideoCodec, cancel: &AtomicBool) -> &[Encoder] {
        let cache = self.encoder_cache(codec);
        if let Some(encoders) = cache.get() {
            return encoders;
        }
        match gpu::detect_cancellable(&self.ff, codec, cancel) {
            Some(encoders) => cache.get_or_init(|| encoders),
            None => &[],
        }
    }

    /// The exact frame at `t` seconds (raw RGB), for the trimmer's preview.
    pub fn frame_at(&self, info: &MediaInfo, t: f64, height: u32) -> Result<thumbs::Frames> {
        self.frame_at_cancellable(info, t, height, &AtomicBool::new(false))
    }

    pub fn frame_at_cancellable(
        &self,
        info: &MediaInfo,
        t: f64,
        height: u32,
        stop: &AtomicBool,
    ) -> Result<thumbs::Frames> {
        let size = info.video.as_ref().map_or((0, 0), |v| (v.width, v.height));
        self.with_preview_tonemap(info, |tone| {
            thumbs::frame_at(&self.ff, &info.path, size, t, height, tone, stop)
        })
    }

    /// Previews of an HDR video are tone-mapped like the result will be (when this ffmpeg
    /// can). If ffmpeg refuses a file that way (some tag only part of their colours), the
    /// preview is made again as before, just paler.
    fn with_preview_tonemap<T>(
        &self,
        info: &MediaInfo,
        mut make: impl FnMut(Option<Hdr>) -> Result<T>,
    ) -> Result<T> {
        let hdr = info.video.as_ref().and_then(|v| v.hdr);
        if hdr.is_none() || !self.can_tonemap() {
            return make(None);
        }
        match make(hdr) {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => make(None),
            ok => ok,
        }
    }

    /// Like `with_preview_tonemap` for previews that stream frames: it only tries again
    /// when nothing was delivered yet, so no frame is shown twice.
    fn stream_preview_tonemap(
        &self,
        info: &MediaInfo,
        mut run: impl FnMut(Option<Hdr>, &mut bool) -> Result<()>,
    ) -> Result<()> {
        let hdr = info.video.as_ref().and_then(|v| v.hdr);
        if hdr.is_none() || !self.can_tonemap() {
            return run(None, &mut false);
        }
        let mut delivered = false;
        match run(hdr, &mut delivered) {
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) if !delivered => run(None, &mut false),
            other => other,
        }
    }

    /// Decode a small window of source frames for repeated nearby scrubs.
    pub fn decode_scrub_window(
        &self,
        info: &MediaInfo,
        range: std::ops::Range<f64>,
        height: u32,
        stop: &AtomicBool,
        on_frame: &mut dyn FnMut(TimedFrame) -> bool,
    ) -> Result<()> {
        let size = info.video.as_ref().map_or((0, 0), |v| (v.width, v.height));
        self.stream_preview_tonemap(info, |tone, delivered| {
            thumbs::scrub::decode(
                &self.ff,
                &info.path,
                size,
                range.start,
                range.end,
                height,
                tone,
                stop,
                &mut |frame| {
                    *delivered = true;
                    on_frame(frame)
                },
            )
        })
    }

    /// Play `start..end` silently in real time as small RGB frames (see `thumbs::play`).
    #[allow(clippy::too_many_arguments)]
    pub fn play(
        &self,
        info: &MediaInfo,
        start: f64,
        end: f64,
        height: u32,
        fps: f64,
        stop: &AtomicBool,
        on_frame: &mut dyn FnMut(u32, u32, Vec<u8>) -> bool,
    ) -> Result<()> {
        let mut began = None;
        self.play_preview(
            info,
            start,
            end,
            height,
            fps,
            stop,
            &mut || {
                Some(
                    began
                        .get_or_insert_with(std::time::Instant::now)
                        .elapsed()
                        .as_secs_f64(),
                )
            },
            &mut |_, w, h, rgb| on_frame(w, h, rgb),
        )
    }

    /// Deliver preview frames against a session clock in seconds relative to `start`.
    /// A clock returning `None` is still starting. Frames carry absolute media time.
    #[allow(clippy::too_many_arguments)]
    pub fn play_preview(
        &self,
        info: &MediaInfo,
        start: f64,
        end: f64,
        height: u32,
        fps: f64,
        stop: &AtomicBool,
        elapsed: &mut dyn FnMut() -> Option<f64>,
        on_frame: &mut dyn FnMut(f64, u32, u32, Vec<u8>) -> bool,
    ) -> Result<()> {
        let video = info
            .video
            .as_ref()
            .ok_or_else(|| Error::Unsupported("not a video".into()))?;
        self.stream_preview_tonemap(info, |tone, delivered| {
            thumbs::play(
                &self.ff,
                &info.path,
                video,
                start,
                end,
                height,
                fps,
                tone,
                stop,
                &mut *elapsed,
                &mut |t, w, h, rgb| {
                    *delivered = true;
                    on_frame(t, w, h, rgb)
                },
            )
        })
    }

    /// Stream 48 kHz stereo signed 16-bit PCM for a preview selection.
    pub fn audio_pcm(
        &self,
        info: &MediaInfo,
        start: f64,
        end: f64,
        stop: &AtomicBool,
        on_samples: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<()> {
        thumbs::audio_pcm(&self.ff, &info.path, start, end, stop, on_samples)
    }

    /// The audio of `start..end` as a WAV file, to play along with `play`.
    pub fn audio_wav(&self, info: &MediaInfo, start: f64, end: f64, out: &Path) -> Result<()> {
        self.audio_wav_cancellable(info, start, end, out, &AtomicBool::new(false))
    }

    /// Extract preview audio, stopping early if the playback session ends.
    pub fn audio_wav_cancellable(
        &self,
        info: &MediaInfo,
        start: f64,
        end: f64,
        out: &Path,
        stop: &AtomicBool,
    ) -> Result<()> {
        thumbs::wav(&self.ff, &info.path, start, end, out, stop)
    }

    /// What a folder would become: every file and subfolder with its size now and its
    /// estimated size after (fast: no file is opened). For the before → after view.
    pub fn folder_preview(&self, dir: &Path, target: u64) -> Result<Vec<TreeRow>> {
        jobs::folder::preview(dir, target)
    }

    /// Filmstrip frames for the trimmer (raw RGB).
    pub fn thumbnails(&self, info: &MediaInfo, count: u32, height: u32) -> Result<thumbs::Frames> {
        self.thumbnails_cancellable(info, count, height, &AtomicBool::new(false))
    }

    pub fn thumbnails_cancellable(
        &self,
        info: &MediaInfo,
        count: u32,
        height: u32,
        stop: &AtomicBool,
    ) -> Result<thumbs::Frames> {
        let size = info.video.as_ref().map_or((0, 0), |v| (v.width, v.height));
        self.with_preview_tonemap(info, |tone| {
            thumbs::thumbnails(
                &self.ff,
                &info.path,
                info.duration,
                size,
                count,
                height,
                tone,
                stop,
            )
        })
    }

    /// Width and frame rate a GIF of `seconds` of this video would likely get (a guess;
    /// the real encode measures). `None` when it isn't a video or nothing would fit.
    pub fn gif_guess(&self, info: &MediaInfo, seconds: f64, target: u64) -> Option<(u32, f64)> {
        jobs::gif::guess(info, seconds, target)
    }

    pub fn probe(&self, path: &Path) -> Result<MediaInfo> {
        probe::probe(&self.ff, path)
    }

    pub fn estimate(&self, info: &MediaInfo, opts: &Options) -> Result<Estimate> {
        let trim = resolve_trim(info, opts.trim)?;
        let seconds = trim.map(|t| t.len()).unwrap_or(info.duration);
        let target = opts.target_bytes;
        let keep_quality_bytes =
            trim.map(|t| plan::estimate_trim_bytes(info.size_bytes, info.duration, t));
        let video = match (&info.video, info.kind) {
            (Some(v), MediaKind::Video) => Some(plan::plan_video(
                target,
                seconds,
                v.width,
                v.height,
                v.fps,
                info.audio.is_some(),
                opts.video_codec.efficiency(),
            )),
            _ => None,
        };
        let audio_kbps = (info.kind == MediaKind::Audio)
            .then(|| plan::plan_audio_kbps(target, seconds))
            .flatten();
        let parts = match info.kind {
            MediaKind::Image | MediaKind::Other => {
                jobs::split::file_part_count(info.size_bytes, target)
            }
            _ => split_count(info, seconds, target, opts.video_codec.efficiency()),
        };
        Ok(Estimate {
            kind: info.kind,
            original_bytes: info.size_bytes,
            target_bytes: target,
            seconds,
            // A folder can't be sent as-is: it always gets packed into one file.
            fits_as_is: fits_as_is(info, opts, trim),
            keep_quality_bytes,
            video,
            audio_kbps,
            parts,
        })
    }

    /// Compress `path` per `opts`. `progress` gets 0..=1; set `cancel` to stop early.
    pub fn compress(
        &self,
        path: &Path,
        opts: &Options,
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<Outcome> {
        if opts.smaller && opts.mode == Mode::Fit && opts.trim.is_none() && !opts.split {
            self.make_smaller(path, opts, progress, cancel)
        } else {
            self.fit(path, opts, progress, cancel)
        }
    }

    /// `Options::smaller`: fit the file under a part of its own size.
    fn make_smaller(
        &self,
        path: &Path,
        opts: &Options,
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<Outcome> {
        let info = self.probe(path)?;
        let limit = opts.target_bytes;
        // A second try starts over; what it reports doesn't go back.
        let mut reached = 0.0f32;
        let mut last_goal = None;
        for (part, whole) in SMALLER {
            let goal = (info.size_bytes / whole * part).min(limit);
            if last_goal.replace(goal) == Some(goal) {
                continue;
            }
            let opts = Options {
                target_bytes: goal,
                smaller: false,
                ..opts.clone()
            };
            let mut on_progress = |p: f32| {
                reached = reached.max(p);
                progress(reached);
            };
            match self.fit(path, &opts, &mut on_progress, cancel) {
                Ok(out) if out.fits => return Ok(out),
                // Smaller than it was, but hardly: a document zipped to 97% of its size
                // is worse to receive than the document.
                Ok(out) if !out.untouched => {
                    let _ = std::fs::remove_file(&out.path);
                }
                Ok(_) | Err(Error::DoesNotFit { .. } | Error::TooLong { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        if info.kind == MediaKind::Folder {
            // A folder can't be sent as it is: pack it as usual.
            let opts = Options {
                smaller: false,
                ..opts.clone()
            };
            return self.fit(path, &opts, progress, cancel);
        }
        progress(1.0);
        Ok(outcome(
            &info,
            path.to_path_buf(),
            info.size_bytes,
            limit,
            true,
        ))
    }

    fn fit(
        &self,
        path: &Path,
        opts: &Options,
        progress: &mut dyn FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<Outcome> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let info = self.probe(path)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let trim = resolve_trim(&info, opts.trim)?;
        let target = opts.target_bytes;

        if fits_as_is(&info, opts, trim) {
            // A cheap check that the file is whole (not a full decode), so a big video
            // that already fits comes back almost at once.
            let verified = if info.kind == MediaKind::Video && opts.mode == Mode::Fit {
                jobs::video::quick_verify(
                    &self.ff,
                    path,
                    info.duration,
                    info.audio.is_some(),
                    &mut ffmpeg::scaled(&mut *progress, 0.0, 0.9),
                    cancel,
                )
            } else {
                Ok(())
            };
            match verified {
                Ok(()) => {
                    let size = jobs::file_size(path)?;
                    if size <= target {
                        progress(1.0);
                        return Ok(outcome(&info, path.to_path_buf(), size, target, true));
                    }
                }
                Err(err) if jobs::video::can_retry(&err) => (),
                Err(err) => return Err(err),
            }
        }

        let out_base = out_base(path, opts.out_dir.as_deref(), opts.out_name.as_deref())?;
        let encoders = || {
            if opts.gpu {
                self.hw_encoders_for_job(opts.video_codec, cancel)
            } else {
                &[]
            }
        };
        let tonemap = || self.can_tonemap();
        let ctx = jobs::Ctx {
            ff: &self.ff,
            cancel,
            speed: opts.speed,
            encoders: &encoders,
            tonemap: &tonemap,
            codec: opts.video_codec,
            audio_format: opts.audio_format,
            image_format: opts.image_format,
            archive: opts.archive,
            depth: 0,
        };
        if opts.split && opts.mode == Mode::Fit {
            let parts = match info.kind {
                MediaKind::Video | MediaKind::Audio => {
                    let secs = trim.map_or(info.duration, |t| t.len());
                    split_count(&info, secs, target, opts.video_codec.efficiency()).map(|n| {
                        jobs::split::media(&ctx, &info, trim, n, target, &out_base, progress)
                    })
                }
                MediaKind::Folder => Some(jobs::folder::fit_parts(
                    &ctx, path, target, &out_base, progress,
                )),
                MediaKind::Image | MediaKind::Other => {
                    Some(jobs::split::file(&ctx, &info, target, &out_base, progress))
                }
            };
            if let Some(parts) = parts {
                let parts = parts?;
                let sizes = parts
                    .iter()
                    .map(|p| jobs::file_size(p))
                    .collect::<Result<Vec<_>>>()?;
                return Ok(Outcome {
                    path: parts[0].clone(),
                    kind: info.kind,
                    original_bytes: info.size_bytes,
                    output_bytes: sizes.iter().sum(),
                    fits: sizes.iter().all(|&s| s <= target),
                    untouched: parts.len() == 1 && parts[0] == path,
                    parts: if parts.len() > 1 { parts } else { Vec::new() },
                });
            }
        }
        let out = match (opts.mode, trim) {
            (Mode::KeepQuality, Some(t)) => jobs::cut(&ctx, &info, t, &out_base, progress)?,
            (Mode::KeepQuality, None) => {
                return Err(Error::DoesNotFit {
                    what: jobs::name_of(path),
                    target,
                    best: info.size_bytes,
                })
            }
            (Mode::Fit, trim) => {
                match jobs::fit_media(&ctx, &info, trim, target, &out_base, progress) {
                    // A single still image, archive or document that couldn't reach the
                    // limit comes back as it is, so it can be split or given a larger target.
                    Err(Error::DoesNotFit { .. })
                        if matches!(info.kind, MediaKind::Image | MediaKind::Other) =>
                    {
                        return Ok(outcome(
                            &info,
                            path.to_path_buf(),
                            info.size_bytes,
                            target,
                            true,
                        ));
                    }
                    result => result?,
                }
            }
            (Mode::Gif, trim) if info.kind == MediaKind::Video => {
                jobs::gif::fit(&ctx, &info, trim, target, &out_base, progress)?
            }
            (Mode::Gif, _) => return Err(Error::Unsupported("only videos become GIFs".into())),
        };
        let size = jobs::file_size(&out)?;
        // Over the limit and no smaller than the file itself (an archive of things already
        // compressed): the original is the better result.
        if size > target && size >= info.size_bytes && info.kind == MediaKind::Other {
            let _ = std::fs::remove_file(&out);
            return Ok(outcome(
                &info,
                path.to_path_buf(),
                info.size_bytes,
                target,
                true,
            ));
        }
        Ok(outcome(&info, out, size, target, false))
    }
}

fn fits_as_is(info: &MediaInfo, opts: &Options, trim: Option<Trim>) -> bool {
    trim.is_none()
        && opts.mode != Mode::Gif
        && info.size_bytes <= opts.target_bytes
        && info.kind != MediaKind::Folder
        && (info.kind != MediaKind::Video
            || opts.mode != Mode::Fit
            || jobs::video::can_keep_original(info, opts.video_codec))
}

fn outcome(info: &MediaInfo, path: PathBuf, size: u64, target: u64, untouched: bool) -> Outcome {
    Outcome {
        path,
        kind: info.kind,
        original_bytes: info.size_bytes,
        output_bytes: size,
        fits: size <= target,
        untouched,
        parts: Vec::new(),
    }
}

/// How many equal parts a video/audio needs so each fits at a decent quality: `None` when
/// one file is already fine, otherwise 2…`MAX_PARTS` (`MAX_PARTS` if even that isn't great).
fn split_count(info: &MediaInfo, seconds: f64, target: u64, efficiency: f64) -> Option<u32> {
    let good = |secs: f64| match (info.kind, &info.video) {
        (MediaKind::Video, Some(v)) => {
            let p = plan::plan_video(
                target,
                secs,
                v.width,
                v.height,
                v.fps,
                info.audio.is_some(),
                efficiency,
            );
            p.fits && p.quality != Quality::Low
        }
        (MediaKind::Audio, _) => plan::plan_audio_kbps(target, secs).is_some_and(|k| k >= 64),
        _ => true,
    };
    if seconds <= 0.0 || info.size_bytes <= target || good(seconds) {
        return None;
    }
    let max = jobs::split::MAX_PARTS;
    Some((2..=max).find(|&n| good(seconds / n as f64)).unwrap_or(max))
}

/// Trims only make sense for video/audio; clamp them to the real duration.
fn resolve_trim(info: &MediaInfo, trim: Option<Trim>) -> Result<Option<Trim>> {
    match trim {
        None => Ok(None),
        Some(_) if !matches!(info.kind, MediaKind::Video | MediaKind::Audio) => Err(
            Error::InvalidTrim("only video and audio can be trimmed".into()),
        ),
        Some(t) => t.clamp(info.duration).map(Some).map_err(Error::InvalidTrim),
    }
}

/// The name a result gets from its input: without the extension, or a folder's full name.
pub fn result_name(input: &Path) -> String {
    if input.is_dir() {
        jobs::name_of(input)
    } else {
        input
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// `<out_dir or input folder>/<name>.kompacter` (each job adds its own extension).
fn out_base(input: &Path, out_dir: Option<&Path>, name: Option<&str>) -> Result<PathBuf> {
    let dir = match out_dir {
        Some(d) => d.to_path_buf(),
        None => input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    std::fs::create_dir_all(&dir)?;
    let name = name.map_or_else(|| result_name(input), str::to_owned);
    Ok(dir.join(format!("{name}.kompacter")))
}
