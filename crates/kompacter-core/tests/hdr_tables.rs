//! HDR tone-mapped with the colour tables (`hdr` module) instead of zscale, as on macOS,
//! whose bundled ffmpeg has no libzimg. Its own test binary: which way a process
//! tone-maps is decided once, so this one decides it before anything else asks.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use kompacter_core::size::{KB, MB};
use kompacter_core::{Engine, Ffmpeg, Hdr, Mode, Options};

fn ready() -> bool {
    let ffmpeg = Command::new(Ffmpeg::default().ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output();
    let Ok(out) = ffmpeg else {
        eprintln!("ffmpeg missing, skipping");
        return false;
    };
    if !String::from_utf8_lossy(&out.stdout).contains("libx265") {
        eprintln!("no libx265 to make an HDR clip, skipping");
        return false;
    }
    assert!(
        kompacter_core::use_colour_tables(),
        "the tables were written"
    );
    true
}

/// 10-bit H.265 tagged BT.2020 with `trc`, like a phone (HLG) or console (PQ) clip.
fn clip(dir: &Path, name: &str, trc: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    let vf = format!(
        "noise=alls=30:allf=t,format=yuv420p10le,\
         setparams=color_primaries=bt2020:color_trc={trc}:colorspace=bt2020nc"
    );
    let ok = Command::new(Ffmpeg::default().ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args(["-i", "testsrc2=size=960x540:rate=30:duration=2", "-vf", &vf])
        .args(["-c:v", "libx265", "-x265-params", "log-level=error"])
        .args(["-preset", "ultrafast", "-crf", "12"])
        .args(["-color_primaries", "bt2020", "-color_trc", trc])
        .args(["-colorspace", "bt2020nc"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "failed to make {name}");
    path
}

fn stream_tags(path: &Path) -> serde_json::Value {
    let out = Command::new(Ffmpeg::default().ffprobe)
        .args(["-v", "error", "-select_streams", "v:0", "-show_streams"])
        .args(["-of", "json"])
        .arg(path)
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    json["streams"][0].clone()
}

#[test]
fn phone_and_console_hdr_become_sdr_through_the_tables() {
    if !ready() {
        return;
    }
    let engine = Engine::default();
    assert!(engine.can_tonemap());
    let dir = tempfile::tempdir().unwrap();
    for (name, trc, kind) in [
        ("phone.mp4", "arib-std-b67", Hdr::Hlg),
        ("console.mp4", "smpte2084", Hdr::Pq),
    ] {
        let src = clip(dir.path(), name, trc);
        let info = engine.probe(&src).unwrap();
        assert_eq!(info.video.as_ref().unwrap().hdr, Some(kind));

        // The video: scaled down, then tone-mapped and tagged plain BT.709.
        let target = 150 * KB;
        let mut opts = Options::new(target);
        opts.gpu = false;
        opts.out_dir = Some(dir.path().join("out"));
        let res = engine
            .compress(&src, &opts, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
        assert!(res.fits, "{name}: {} of {target}", res.output_bytes);
        let v = stream_tags(&res.path);
        assert_eq!(v["pix_fmt"], "yuv420p", "{name}: {v}");
        for key in ["color_primaries", "color_transfer", "color_space"] {
            assert_eq!(v[key], "bt709", "{name} {key}: {v}");
        }
        assert_eq!(engine.probe(&res.path).unwrap().video.unwrap().hdr, None);

        // A GIF and the previews go through the same tables.
        let mut gif = Options::new(MB);
        gif.mode = Mode::Gif;
        gif.out_dir = opts.out_dir.clone();
        let res = engine
            .compress(&src, &gif, &mut |_| {}, &AtomicBool::new(false))
            .unwrap();
        assert!(res.fits, "{name} GIF: {} bytes", res.output_bytes);
        engine.frame_at(&info, 0.5, 90).unwrap();
        engine.thumbnails(&info, 3, 60).unwrap();
    }
}
