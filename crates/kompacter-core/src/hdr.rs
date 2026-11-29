//! HDR to SDR. Phone and console HDR clips (PQ or HLG) look grey and washed out once they
//! become ordinary video, so their colours are tone-mapped to plain BT.709 first, with
//! ffmpeg's `zscale` (libzimg) and `tonemap` filters. A build without libzimg (Homebrew's,
//! bundled on macOS) gets the same curve from a 3D colour table worked out here and
//! applied by ffmpeg's built-in `lut3d`, so every platform's results look alike.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use crate::ffmpeg::{args, command, Ffmpeg};
use crate::probe::Hdr;

/// How this process tone-maps, decided by the first `detect`.
enum Method {
    Zimg,
    /// The folder holding the colour tables.
    Lut(PathBuf),
    /// Neither: HDR is encoded as it is.
    None,
}

static METHOD: OnceLock<Method> = OnceLock::new();

/// The filters turning `kind` (PQ when the source doesn't say) into 8-bit BT.709, after
/// `detect` found a way.
pub(crate) fn tonemap(kind: Option<Hdr>) -> String {
    match METHOD.get() {
        Some(Method::Lut(dir)) => lut_chain(&dir.join(lut_name(kind.unwrap_or(Hdr::Pq)))),
        _ => TONEMAP.to_owned(),
    }
}

/// To linear light, squeeze the highlights with the Hable curve, back to BT.709 at 8-bit
/// 4:2:0, and say so on the frames (newer ffmpeg tags the output from them). The input's curve, primaries and matrix come from the decoded frames; a file
/// that tags only some of them makes zscale refuse, and the jobs then encode as before.
pub(crate) const TONEMAP: &str = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
     tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv,format=yuv420p,\
     setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

/// Output flags that tag the result as plain SDR BT.709, so players don't treat it as HDR.
pub(crate) fn sdr_tags() -> Vec<OsString> {
    args([
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
    ])
}

/// True when HDR can be tone-mapped: with zscale when this ffmpeg has it, else with the
/// colour tables (written on first use). Asks ffmpeg once (~50 ms); `Engine` caches it.
pub(crate) fn detect(ff: &Ffmpeg) -> bool {
    let method = METHOD.get_or_init(|| {
        let zimg = command(&ff.ffmpeg)
            .args(["-hide_banner", "-filters"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && has_filters(&String::from_utf8_lossy(&o.stdout)));
        if zimg {
            Method::Zimg
        } else {
            write_luts().map_or(Method::None, Method::Lut)
        }
    });
    !matches!(method, Method::None)
}

/// Tests: tone-map with the colour tables even when ffmpeg has zscale. Only works before
/// anything in the process asked how to tone-map.
#[doc(hidden)]
pub fn use_colour_tables() -> bool {
    let method = METHOD.get_or_init(|| write_luts().map_or(Method::None, Method::Lut));
    matches!(method, Method::Lut(_))
}

/// Points per side of the colour tables. The input is still PQ/HLG coded, which spreads
/// the points evenly by eye, so 33 (the usual size) is plenty with tetrahedral steps.
const LUT_SIZE: usize = 33;
/// Peak brightness assumed for the curve, in units of 100 nits: most HDR video is mastered
/// for 1000 nits, and an HLG display's nominal peak is 1000 nits too. zscale + tonemap
/// read it from the frames and usually get this.
const PEAK: f64 = 10.0;

fn lut_name(kind: Hdr) -> &'static str {
    match kind {
        Hdr::Pq => "pq.cube",
        Hdr::Hlg => "hlg.cube",
    }
}

/// Writes both tables to a folder of their own in the temp folder (once per version of
/// this code: the name changes with it), and returns that folder.
fn write_luts() -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(concat!("kompacter-hdr-", env!("CARGO_PKG_VERSION")));
    std::fs::create_dir_all(&dir).ok()?;
    for kind in [Hdr::Pq, Hdr::Hlg] {
        let path = dir.join(lut_name(kind));
        let table = lut(kind);
        if std::fs::read(&path).is_ok_and(|old| old == table.as_bytes()) {
            continue;
        }
        // Written beside it, then moved into place: another Kompacter may be reading it.
        let tmp = tempfile::NamedTempFile::new_in(&dir).ok()?;
        std::fs::write(tmp.path(), &table).ok()?;
        tmp.persist(&path).ok()?;
    }
    Some(dir)
}

/// The filters around a colour table: BT.2020 YUV to 16-bit RGB, the table (still coded
/// PQ/HLG in, BT.709 out), then 8-bit BT.709 YUV, tagged like zscale's.
fn lut_chain(table: &Path) -> String {
    format!(
        "scale=in_color_matrix=bt2020,format=gbrp16le,\
         lut3d=file={}:interp=tetrahedral,\
         scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,\
         setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
        filter_path(table)
    )
}

/// `path` as a filter option value: forward slashes on Windows (ffmpeg takes them), then
/// escaped for the option (`\`, `:`, `'`) and again for the filter graph (`\`, `'`, `[`,
/// `]`, `,`, `;`), since the graph is unescaped first.
fn filter_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        text = text.replace('\\', "/");
    }
    let escape = |text: &str, special: &[char]| {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            if special.contains(&c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    let option = escape(&text, &['\\', ':', '\'']);
    escape(&option, &['\\', '\'', '[', ']', ',', ';'])
}

/// One colour table in the .cube format (red changes fastest): PQ or HLG coded BT.2020 in,
/// the same steps as the zscale chain out: to linear light (100 nits = 1), BT.709
/// primaries, the Hable curve on the brightest channel (no desaturation), then coded for
/// a BT.709 display (zimg's default for `t=bt709`).
fn lut(kind: Hdr) -> String {
    let mut out = String::with_capacity(LUT_SIZE.pow(3) * 24 + 64);
    let _ = writeln!(out, "LUT_3D_SIZE {LUT_SIZE}");
    let step = 1.0 / (LUT_SIZE - 1) as f64;
    for b in 0..LUT_SIZE {
        for g in 0..LUT_SIZE {
            for r in 0..LUT_SIZE {
                let coded = [r as f64 * step, g as f64 * step, b as f64 * step];
                let [r, g, b] = to_sdr(kind, coded);
                let _ = writeln!(out, "{r:.5} {g:.5} {b:.5}");
            }
        }
    }
    out
}

/// One colour: coded BT.2020 (0..1) to BT.709-coded SDR (0..1).
fn to_sdr(kind: Hdr, coded: [f64; 3]) -> [f64; 3] {
    let linear = match kind {
        Hdr::Pq => coded.map(pq_to_linear),
        Hdr::Hlg => hlg_to_linear(coded),
    };
    // BT.2020 to BT.709 primaries, in linear light.
    const M: [[f64; 3]; 3] = [
        [1.660_491, -0.587_641, -0.072_850],
        [-0.124_550, 1.132_900, -0.008_349],
        [-0.018_151, -0.100_579, 1.118_730],
    ];
    let rgb = M.map(|row| row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]);
    // ffmpeg's tonemap=hable: scale all three by the curve of the brightest, so hues hold.
    let peak = rgb[0].max(rgb[1]).max(rgb[2]).max(1e-6);
    let scale = hable(peak) / hable(PEAK) / peak;
    // Colours outside BT.709 are clipped per channel, as current zimg does (older zimg
    // let them through into YUV, where they were clipped differently).
    rgb.map(|c| bt1886_inverse((c * scale).clamp(0.0, 1.0)))
}

/// SMPTE ST 2084, to linear light with 100 nits as 1.
fn pq_to_linear(e: f64) -> f64 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 4096.0 * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 4096.0 * 32.0;
    const C3: f64 = 2392.0 / 4096.0 * 32.0;
    let p = e.max(0.0).powf(1.0 / M2);
    ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 100.0
}

/// ARIB STD-B67 (BT.2100 HLG) to display light on a 1000-nit display, with 100 nits as
/// 1: the inverse camera curve, then the system gamma of 1.2 on each channel, as zimg
/// does it (matched on greys exactly and on colours within 2 of 255).
fn hlg_to_linear(coded: [f64; 3]) -> [f64; 3] {
    const A: f64 = 0.178_832_77;
    const B: f64 = 1.0 - 4.0 * A;
    let c = 0.5 - A * (4.0 * A).ln();
    coded.map(|e| {
        let scene = if e <= 0.5 {
            e * e / 3.0
        } else {
            (((e - c) / A).exp() + B) / 12.0
        };
        scene.max(0.0).powf(1.2) * PEAK
    })
}

/// ffmpeg's Hable (Uncharted 2) curve.
fn hable(x: f64) -> f64 {
    let (a, b, c, d, e, f) = (0.15, 0.50, 0.10, 0.20, 0.02, 0.30);
    (x * (x * a + b * c) + d * e) / (x * (x * a + b) + d * f) - e / f
}

/// Display light to a BT.709 signal: the inverse of BT.1886's 2.4 gamma, which is what
/// zimg (display-referred by default) does for `t=bt709`. Measured against it on a grey
/// ramp: within half a percent at every step.
fn bt1886_inverse(l: f64) -> f64 {
    l.powf(1.0 / 2.4)
}

/// Reads `ffmpeg -filters` (lines like ` .SC zscale  V->V  Apply resizing, ...`).
fn has_filters(list: &str) -> bool {
    let names: Vec<&str> = list
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    ["zscale", "tonemap"].iter().all(|f| names.contains(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_filters_in_the_list() {
        let full = "Filters:\n  T.. = Timeline support\n ... = Source or sink filter\n \
                    TS. colorspace        V->V       Convert between colorspaces.\n \
                    .S. tonemap           V->V       Conversion to/from different dynamic ranges.\n \
                    ... tonemap_opencl    V->V       Perform HDR to SDR conversion with tonemapping.\n \
                    .SC zscale            V->V       Apply resizing, colorspace and bit depth conversion.\n";
        assert!(has_filters(full));
        // No libzimg: only the OpenCL tonemap and no zscale.
        let no_zimg = "Filters:\n .S. tonemap  V->V  x\n ... tonemap_opencl  V->V  x\n";
        assert!(!has_filters(no_zimg));
        assert!(!has_filters(""));
    }

    #[test]
    fn tables_map_black_white_and_grey_like_the_curve() {
        for kind in [Hdr::Pq, Hdr::Hlg] {
            assert_eq!(to_sdr(kind, [0.0; 3]), [0.0; 3]);
            // Brightest coded white is at or beyond the assumed peak: (nearly) full white.
            let white = to_sdr(kind, [1.0; 3]);
            assert!(white.iter().all(|&c| c > 0.97), "{kind:?}: {white:?}");
            // Greys stay grey, and brighter in is brighter out.
            let mut last = 0.0;
            for i in 1..=10 {
                let v = to_sdr(kind, [f64::from(i) / 10.0; 3]);
                assert!(
                    (v[0] - v[1]).abs() < 1e-4 && (v[1] - v[2]).abs() < 1e-4,
                    "{v:?}"
                );
                assert!(v[0] >= last, "{kind:?} at {i}: {v:?}");
                last = v[0];
            }
        }
        // PQ 0.58 is about 200 nits: a bright but ordinary white, mid-to-high SDR.
        let paper = to_sdr(Hdr::Pq, [0.58; 3])[0];
        assert!((0.4..0.8).contains(&paper), "{paper}");
        // A saturated BT.2020 green is out of BT.709's range: clipped, not wrapped.
        let green = to_sdr(Hdr::Pq, [0.0, 0.6, 0.0]);
        assert!(
            green[1] > 0.3 && green[0] < 0.01 && green[2] < 0.01,
            "{green:?}"
        );
    }

    #[test]
    fn table_file_has_every_point() {
        let table = lut(Hdr::Pq);
        let mut lines = table.lines();
        assert_eq!(lines.next(), Some("LUT_3D_SIZE 33"));
        assert_eq!(lines.count(), 33 * 33 * 33);
    }

    #[test]
    fn paths_are_escaped_for_the_filter_graph() {
        let p = Path::new("/tmp/a b/it's [x],y;z:w.cube");
        assert_eq!(filter_path(p), r"/tmp/a b/it\\\'s \[x\]\,y\;z\\:w.cube");
    }

    /// The table against zscale on the same HDR frame, through the real ffmpeg (Linux CI has
    /// both; elsewhere the table alone has to run).
    #[test]
    fn table_matches_zscale_on_a_real_frame() {
        let ff = Ffmpeg::default();
        if command(&ff.ffmpeg).arg("-version").output().is_err() {
            return eprintln!("ffmpeg missing, skipping");
        }
        let dir = tempfile::tempdir().unwrap();
        // A tricky folder name, to prove the escaping on the way.
        let tables = dir.path().join("it's, [hdr]");
        std::fs::create_dir_all(&tables).unwrap();
        for (kind, trc) in [(Hdr::Pq, "smpte2084"), (Hdr::Hlg, "arib-std-b67")] {
            let table = tables.join(lut_name(kind));
            std::fs::write(&table, lut(kind)).unwrap();
            let frame = |chain: &str| -> Option<Vec<u8>> {
                // The test picture's colours taken as coded BT.2020 RGB, made YUV with
                // BT.2020's matrix: colours a camera could record, many far outside
                // BT.709. (Its YUV tagged as BT.2020 instead would be colours no RGB has.)
                let source = format!(
                    "testsrc2=size=320x180,format=gbrp16le,\
                     scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le,\
                     setparams=color_primaries=bt2020:color_trc={trc}:colorspace=bt2020nc:range=tv,\
                     {chain},format=rgb24"
                );
                let out = command(&ff.ffmpeg)
                    .args(["-v", "error", "-f", "lavfi", "-i", &source])
                    .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
                    .stdin(Stdio::null())
                    .output()
                    .ok()?;
                out.status.success().then_some(out.stdout)
            };
            let ours = frame(&lut_chain(&table)).expect("the colour table chain runs");
            // Older zimg (ffmpeg 6) treats colours outside BT.709 differently (see
            // `to_sdr`); against it only the rest can be compared closely.
            let limit = if zimg_clips_in_rgb(&ff) { 4.5 } else { 10.0 };
            assert_eq!(ours.len(), 320 * 180 * 3);
            let Some(theirs) = frame(TONEMAP) else {
                eprintln!("no zscale here, only checked that the table runs");
                continue;
            };
            let diff = ours
                .iter()
                .zip(&theirs)
                .map(|(&a, &b)| f64::from(a.abs_diff(b)))
                .sum::<f64>()
                / ours.len() as f64;
            // Measured with current zimg: 2.1 (PQ) and 2.2 (HLG), mostly the 4:2:0 round
            // trip; with ffmpeg 6's: 7.0 and 8.5.
            assert!(
                diff < limit,
                "{kind:?}: off by {diff:.2} per channel on average"
            );
            eprintln!("{kind:?}: {diff:.2} (limit {limit})");
        }
    }

    /// Whether this ffmpeg's zscale clips a colour outside BT.709 per channel, like the
    /// tables (current zimg). A strong BT.2020 green keeps its brightness then.
    fn zimg_clips_in_rgb(ff: &Ffmpeg) -> bool {
        let source = format!(
            "color=c=0x40a060:s=16x16,format=gbrp16le,\
             setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=gbr:range=pc,\
             {TONEMAP},format=rgb24"
        );
        command(&ff.ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", &source])
            .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
            .stdin(Stdio::null())
            .output()
            .is_ok_and(|o| o.stdout.get(1).is_some_and(|&g| g > 210))
    }

    #[test]
    fn chain_ends_in_8bit_bt709() {
        assert!(TONEMAP.starts_with("zscale=t=linear"));
        assert!(TONEMAP.contains("zscale=t=bt709:m=bt709:r=tv,format=yuv420p,"));
        // The frames say BT.709 too, which newer ffmpeg uses to tag the output.
        assert!(TONEMAP.ends_with(
            "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv"
        ));
        assert!(
            !TONEMAP.contains(' '),
            "a filter chain has no spaces: {TONEMAP}"
        );
    }
}
