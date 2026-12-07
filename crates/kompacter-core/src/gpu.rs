//! Hardware video encoders (H.264, H.265, AV1). ffmpeg builds often *list* NVENC/QSV/AMF even when the PC has
//! no such GPU, so each candidate is checked with a tiny real encode before it's trusted.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use crate::ffmpeg::{args, Ffmpeg};
use crate::VideoCodec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoder {
    /// NVIDIA
    Nvenc,
    /// Intel Quick Sync
    Qsv,
    /// AMD
    Amf,
    /// macOS
    VideoToolbox,
}

impl Encoder {
    /// ffmpeg's name for this GPU's encoder of `codec` (`None`: this GPU family has none).
    pub fn ffmpeg_name(self, codec: VideoCodec) -> Option<&'static str> {
        use VideoCodec::*;
        Some(match (self, codec) {
            (Encoder::Nvenc, H264) => "h264_nvenc",
            (Encoder::Nvenc, H265) => "hevc_nvenc",
            (Encoder::Nvenc, Av1) => "av1_nvenc",
            (Encoder::Qsv, H264) => "h264_qsv",
            (Encoder::Qsv, H265) => "hevc_qsv",
            (Encoder::Qsv, Av1) => "av1_qsv",
            (Encoder::Amf, H264) => "h264_amf",
            (Encoder::Amf, H265) => "hevc_amf",
            (Encoder::Amf, Av1) => "av1_amf",
            (Encoder::VideoToolbox, H264) => "h264_videotoolbox",
            (Encoder::VideoToolbox, H265) => "hevc_videotoolbox",
            (Encoder::VideoToolbox, Av1) => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Encoder::Nvenc => "NVIDIA NVENC",
            Encoder::Qsv => "Intel Quick Sync",
            Encoder::Amf => "AMD AMF",
            Encoder::VideoToolbox => "Apple VideoToolbox",
        }
    }

    /// Pixel format the encoder is happiest with.
    pub(crate) fn pix_fmt(self) -> &'static str {
        match self {
            Encoder::Qsv => "nv12",
            _ => "yuv420p",
        }
    }

    /// Rate-control args for a single-pass encode aimed at `kbps`.
    pub(crate) fn rate_args(self, kbps: u32) -> Vec<String> {
        let kbps = u64::from(kbps);
        let (b, max, buf) = (
            format!("{kbps}k"),
            format!("{}k", kbps * 3 / 2),
            format!("{}k", kbps * 2),
        );
        let mut a: Vec<String> = match self {
            // Two-pass-like quality inside one run.
            Encoder::Nvenc => [
                "-preset",
                "p5",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-multipass",
                "fullres",
            ]
            .map(String::from)
            .to_vec(),
            Encoder::Qsv => ["-preset", "medium"].map(String::from).to_vec(),
            Encoder::Amf => ["-quality", "balanced", "-rc", "vbr_peak"]
                .map(String::from)
                .to_vec(),
            Encoder::VideoToolbox => vec![],
        };
        a.extend([
            "-b:v".into(),
            b,
            "-maxrate".into(),
            max,
            "-bufsize".into(),
            buf,
        ]);
        a
    }

    /// Input options that decode the source on this GPU, ahead of the encoder. Frames come
    /// back to system memory, so every filter (and so the picture) is unchanged; hardware
    /// decoders give the same pixels as ffmpeg's own. When ffmpeg has no GPU decoder for a
    /// codec it decodes on the CPU by itself; when the GPU refuses outright, the video job
    /// retries without these.
    ///
    /// NVIDIA only (CUDA/NVDEC), measured on an RTX 4070 SUPER: a 4K60 10-bit HEVC clip to
    /// 720p took 5.1 s instead of 10.2 s, a 1080p60 H.264 one 4.3 s instead of 5.3 s. The
    /// generic D3D11 decoder AMD and Intel would use was slower than the CPU at 4K on that
    /// card (12.6 s, copying frames back), so it stays off until it's measured on theirs.
    pub(crate) fn decode_args(self) -> &'static [&'static str] {
        match self {
            Encoder::Nvenc => &["-hwaccel", "cuda"],
            _ => &[],
        }
    }

    /// Extra quality options for `codec`, on top of `rate_args`. NVENC: spatial AQ (more
    /// bits for flat areas, where blocks show first) and a 20-frame lookahead (bits go
    /// where they're needed, scene cuts get a keyframe), plus temporal AQ on H.264/H.265
    /// (AV1 support for it is newer, so it's left out there). Not every card or driver
    /// takes all of these, so the video job tries once without them before giving up on
    /// the GPU (see `works` for why detection doesn't test them).
    pub(crate) fn quality_args(self, codec: VideoCodec) -> &'static [&'static str] {
        match (self, codec) {
            (Encoder::Nvenc, VideoCodec::Av1) => &["-spatial-aq", "1", "-rc-lookahead", "20"],
            (Encoder::Nvenc, _) => &[
                "-spatial-aq",
                "1",
                "-temporal-aq",
                "1",
                "-rc-lookahead",
                "20",
            ],
            _ => &[],
        }
    }
}

/// Candidates worth trying on this OS, best first.
fn candidates() -> &'static [Encoder] {
    if cfg!(target_os = "macos") {
        &[Encoder::VideoToolbox]
    } else if cfg!(target_os = "windows") {
        &[Encoder::Nvenc, Encoder::Amf, Encoder::Qsv]
    } else {
        &[Encoder::Nvenc, Encoder::Qsv]
    }
}

/// Hardware encoders for `codec` that actually work on this machine, best first. Takes
/// ~0.5 s per candidate, so callers should cache it (`Engine` does). Older GPUs often have
/// H.264 but no AV1; the test encode finds out.
pub fn detect(ff: &Ffmpeg, codec: VideoCodec) -> Vec<Encoder> {
    detect_cancellable(ff, codec, &AtomicBool::new(false)).unwrap_or_default()
}

pub(crate) fn detect_cancellable(
    ff: &Ffmpeg,
    codec: VideoCodec,
    cancel: &AtomicBool,
) -> Option<Vec<Encoder>> {
    let encoders = candidates()
        .iter()
        .copied()
        .filter(|e| {
            e.ffmpeg_name(codec)
                .is_some_and(|name| works(ff, *e, name, cancel))
        })
        .collect();
    (!cancel.load(Ordering::Relaxed)).then_some(encoders)
}

/// The test encode uses only the plain settings, never `quality_args`: an older card that
/// refuses AQ or lookahead can still encode fine without them. Testing them here would
/// drop such a GPU to the much slower CPU path for every video; instead the real encode
/// retries once without them, which costs one quick failed start.
fn works(ff: &Ffmpeg, enc: Encoder, name: &str, cancel: &AtomicBool) -> bool {
    let a = args([
        "-f",
        "lavfi",
        "-i",
        "color=black:s=256x256:r=30:d=0.2",
        "-c:v",
        name,
        "-pix_fmt",
        enc.pix_fmt(),
        "-f",
        "null",
        "-",
    ]);
    ff.run(&a, 0.2, &mut |_| {}, cancel).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_args_scale_with_bitrate() {
        let a = Encoder::Nvenc.rate_args(2000);
        let i = a.iter().position(|x| x == "-maxrate").unwrap();
        assert_eq!(a[i + 1], "3000k");
        assert!(a.contains(&"2000k".to_string()));
    }

    #[test]
    fn gpu_decoding_only_where_measured() {
        assert_eq!(Encoder::Nvenc.decode_args(), ["-hwaccel", "cuda"]);
        for other in [Encoder::Qsv, Encoder::Amf, Encoder::VideoToolbox] {
            assert!(other.decode_args().is_empty(), "{other:?}");
        }
    }

    #[test]
    fn aq_and_lookahead_only_on_nvenc() {
        for codec in [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1] {
            let nv = Encoder::Nvenc.quality_args(codec);
            assert!(
                nv.windows(2).any(|w| w == ["-spatial-aq", "1"]),
                "{codec:?}"
            );
            assert!(
                nv.windows(2).any(|w| w == ["-rc-lookahead", "20"]),
                "{codec:?}"
            );
            assert_eq!(nv.contains(&"-temporal-aq"), codec != VideoCodec::Av1);
            for other in [Encoder::Qsv, Encoder::Amf, Encoder::VideoToolbox] {
                assert!(other.quality_args(codec).is_empty());
            }
        }
    }
}
