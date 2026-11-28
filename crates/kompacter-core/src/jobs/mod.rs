//! One module per kind of input. Each job writes `<out_base>.<ext>` and returns that path.

pub(crate) mod archive;
pub(crate) mod audio;
pub(crate) mod docs;
pub(crate) mod folder;
pub(crate) mod gif;
pub(crate) mod image;
pub(crate) mod model;
pub(crate) mod split;
pub(crate) mod video;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::error::{Error, Result};
use crate::ffmpeg::{Ffmpeg, Progress};
use crate::gpu::Encoder;
use crate::plan::Trim;
use crate::probe::{MediaInfo, MediaKind};
use crate::{ArchiveFormat, AudioFormat, ImageFormat, Speed, VideoCodec};

#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub ff: &'a Ffmpeg,
    pub cancel: &'a AtomicBool,
    pub speed: Speed,
    /// Look up hardware encoders only when a video actually needs encoding.
    pub encoders: &'a dyn Fn() -> &'a [Encoder],
    /// Whether this ffmpeg can tone-map HDR, asked only when an HDR video comes along.
    pub tonemap: &'a dyn Fn() -> bool,
    /// Whether this ffmpeg can write WebP (Homebrew's, bundled on macOS, can't), asked
    /// only when a picture might become one.
    pub webp: &'a dyn Fn() -> bool,
    pub codec: VideoCodec,
    pub audio_format: AudioFormat,
    pub image_format: ImageFormat,
    pub archive: ArchiveFormat,
}

/// Compress one media file to fit `target` bytes.
pub(crate) fn fit_media(
    ctx: &Ctx,
    info: &MediaInfo,
    trim: Option<Trim>,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<PathBuf> {
    match info.kind {
        // Animated GIFs stay GIFs (smaller, fewer colors, lower frame rate); only when no
        // GIF can fit does it become a video.
        MediaKind::Video if is_gif(info) => {
            match gif::fit(ctx, info, trim, target, out_base, &mut *progress) {
                Err(Error::Cancelled) => Err(Error::Cancelled),
                Err(_) => video::fit(ctx, info, trim, target, out_base, progress),
                ok => ok,
            }
        }
        MediaKind::Video => video::fit(ctx, info, trim, target, out_base, progress),
        MediaKind::Audio => audio::fit(ctx, info, trim, target, out_base, progress),
        MediaKind::Image => image::fit(ctx, info, target, out_base, progress),
        MediaKind::Folder => folder::fit(ctx, &info.path, target, out_base, progress),
        MediaKind::Other => match docs::kind(&info.path) {
            // PDFs and Office files: shrink the pictures inside, keep it a document.
            // If that can't reach the limit, pack it like any other file.
            Some(doc) => match docs::fit(ctx, &info.path, doc, target, out_base, progress) {
                Err(Error::Cancelled) => Err(Error::Cancelled),
                Err(_) => folder::zip_single(ctx, &info.path, target, out_base),
                ok => ok,
            },
            None if archive::kind(&info.path).is_some() => {
                // Zip / 7z: shrink the media inside, pack it again.
                match archive::fit(ctx, &info.path, target, out_base, progress) {
                    Err(Error::Cancelled) => Err(Error::Cancelled),
                    Err(_) => folder::zip_single(ctx, &info.path, target, out_base),
                    ok => ok,
                }
            }
            None => match model::kind(&info.path) {
                // glTF models: shrink the textures, keep it a model; else pack it.
                Some(m) => match model::fit(ctx, &info.path, m, target, out_base, progress) {
                    Err(Error::Cancelled) => Err(Error::Cancelled),
                    Err(_) => folder::zip_single(ctx, &info.path, target, out_base),
                    ok => ok,
                },
                None => folder::zip_single(ctx, &info.path, target, out_base),
            },
        },
    }
}

/// An animated GIF (ffprobe reports it as a video).
pub(crate) fn is_gif(info: &MediaInfo) -> bool {
    info.video.as_ref().is_some_and(|v| v.codec == "gif")
}

/// An HDR video that this ffmpeg can tone-map to SDR (see `hdr`).
pub(crate) fn tonemap(ctx: &Ctx, info: &MediaInfo) -> bool {
    info.video.as_ref().is_some_and(|v| v.hdr.is_some()) && (ctx.tonemap)()
}

/// `base` + "." + `ext`, without eating dots already in the name.
pub(crate) fn with_ext(base: &Path, ext: &str) -> PathBuf {
    let mut s: OsString = base.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

/// `-ss` before the input (fast, accurate when re-encoding), `-t` after it.
pub(crate) fn input_args(input: &Path, trim: Option<Trim>) -> Vec<OsString> {
    let mut a = Vec::new();
    if let Some(t) = trim {
        a.extend(["-ss".into(), format!("{:.6}", t.start).into()]);
    }
    a.extend(["-i".into(), input.as_os_str().to_owned()]);
    if let Some(t) = trim {
        a.extend(["-t".into(), format!("{:.6}", t.len()).into()]);
    }
    a
}

pub(crate) fn file_size(p: &Path) -> Result<u64> {
    Ok(std::fs::metadata(p)?.len())
}

pub(crate) fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Keep-quality trim: stream copy, no re-encode. Fast, but cuts snap to keyframes.
pub(crate) fn cut(
    ctx: &Ctx,
    info: &MediaInfo,
    trim: Trim,
    out_base: &Path,
    progress: Progress,
) -> Result<PathBuf> {
    let ext = info
        .path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .ok_or_else(|| Error::Unsupported("file has no extension".into()))?;
    let out = with_ext(out_base, &ext);
    let mut a = input_args(&info.path, Some(trim));
    a.extend(crate::ffmpeg::args([
        "-map",
        "0",
        "-c",
        "copy",
        "-avoid_negative_ts",
        "make_zero",
    ]));
    a.push(out.clone().into());
    ctx.ff.run(&a, trim.len(), progress, ctx.cancel)?;
    Ok(out)
}
