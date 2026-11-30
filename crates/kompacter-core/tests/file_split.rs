use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use kompacter_core::{ArchiveFormat, Engine, Error, Ffmpeg, Options, Outcome, MAX_PARTS};

fn have_ffprobe() -> bool {
    Command::new(Ffmpeg::default().ffprobe)
        .arg("-version")
        .output()
        .is_ok_and(|result| result.status.success())
}

fn data(len: usize) -> Vec<u8> {
    let mut state = 0x17735f18_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

fn options(root: &Path, target: u64) -> Options {
    let mut opts = Options::new(target);
    opts.out_dir = Some(root.join("output"));
    opts.split = true;
    opts
}

fn split(path: &Path, opts: &Options) -> Outcome {
    Engine::default()
        .compress(path, opts, &mut |_| {}, &AtomicBool::new(false))
        .unwrap()
}

fn join_parts(out: &Outcome, target: u64, name: &str) -> Vec<u8> {
    assert!(out.fits && !out.untouched, "{out:?}");
    assert!((2..=MAX_PARTS as usize).contains(&out.parts.len()));
    assert_eq!(out.path, out.parts[0]);
    let mut joined = Vec::new();
    for (i, path) in out.parts.iter().enumerate() {
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("{name}.{:03}", i + 1)
        );
        let bytes = fs::read(path).unwrap();
        assert!(!bytes.is_empty() && bytes.len() as u64 <= target);
        joined.extend(bytes);
    }
    assert_eq!(out.output_bytes, joined.len() as u64);
    joined
}

#[test]
fn splits_incompressible_file_and_reassembles_exactly() {
    if !have_ffprobe() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("installer.bin");
    let original = data(173_503);
    fs::write(&input, &original).unwrap();
    let target = 65_536;
    let opts = options(dir.path(), target);
    let engine = Engine::default();
    let est = engine
        .estimate(&engine.probe(&input).unwrap(), &opts)
        .unwrap();
    assert_eq!(est.parts, Some(3));

    let out = split(&input, &opts);
    assert_eq!(
        join_parts(&out, target, "installer.kompacter.bin"),
        original
    );
    assert_eq!(fs::read(&input).unwrap(), original);
}

#[test]
fn splits_smaller_archive_in_the_same_format() {
    if !have_ffprobe() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("backup.zip");
    let mut bytes = data(72_000);
    bytes.resize(186_000, 0);
    let mut zip = zip::ZipWriter::new(File::create(&input).unwrap());
    zip.start_file(
        "tree/.backing-data",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(&bytes).unwrap();
    zip.finish().unwrap();
    let original = fs::read(&input).unwrap();

    let target = 32_000;
    let opts = options(dir.path(), target);
    let out = split(&input, &opts);
    let joined = join_parts(&out, target, "backup.kompacter.zip");
    assert!(joined.len() < original.len());
    assert_eq!(fs::read(&input).unwrap(), original);
    let mut archive = zip::ZipArchive::new(Cursor::new(joined)).unwrap();
    let mut unpacked = Vec::new();
    archive
        .by_name("tree/.backing-data")
        .unwrap()
        .read_to_end(&mut unpacked)
        .unwrap();
    assert_eq!(unpacked, bytes);
}

#[test]
fn keeps_a_single_result_when_compression_fits() {
    if !have_ffprobe() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("text.txt");
    let bytes = b"component\n".repeat(1_000);
    fs::write(&input, &bytes).unwrap();
    let out = split(&input, &options(dir.path(), 1_000));
    assert!(
        out.fits && !out.untouched && out.parts.is_empty(),
        "{out:?}"
    );
    assert_eq!(out.path.file_name().unwrap(), "text.kompacter.zip");
    assert_eq!(fs::read(&input).unwrap(), bytes);
}

#[test]
fn small_volumes_and_part_limit() {
    if !have_ffprobe() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("no-extension");
    let original = data(MAX_PARTS as usize);
    fs::write(&input, &original).unwrap();
    let mut opts = options(dir.path(), 1);
    opts.archive = ArchiveFormat::SevenZ;
    let out = split(&input, &opts);
    assert_eq!(out.parts.len(), MAX_PARTS as usize);
    assert_eq!(join_parts(&out, 1, "no-extension.kompacter"), original);

    opts.out_dir = Some(dir.path().join("too-large"));
    fs::write(&input, data(MAX_PARTS as usize + 1)).unwrap();
    let error = Engine::default()
        .compress(&input, &opts, &mut |_| {}, &AtomicBool::new(false))
        .unwrap_err();
    assert!(matches!(error, Error::DoesNotFit { .. }));
    assert_eq!(fs::read_dir(opts.out_dir.unwrap()).unwrap().count(), 0);
}

#[test]
fn cancellation_and_collisions_leave_no_partial_set() {
    if !have_ffprobe() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("payload.bin");
    let original = data(52_000);
    fs::write(&input, &original).unwrap();
    let opts = options(dir.path(), 30_000);
    let engine = Engine::default();
    let cancel = AtomicBool::new(false);
    let out_dir = opts.out_dir.as_ref().unwrap();
    let error = engine
        .compress(
            &input,
            &opts,
            &mut |p| {
                if p > 0.7 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(error, Error::Cancelled));
    assert_eq!(fs::read_dir(out_dir).unwrap().count(), 0);

    cancel.store(false, Ordering::Relaxed);
    for suffix in ["002", "003"] {
        let existing = out_dir.join(format!("payload.kompacter.bin.{suffix}"));
        fs::write(&existing, b"previous file").unwrap();
        let error = engine
            .compress(&input, &opts, &mut |_| {}, &cancel)
            .unwrap_err();
        assert!(matches!(error, Error::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists));
        assert_eq!(fs::read_dir(out_dir).unwrap().count(), 1);
        assert_eq!(fs::read(&existing).unwrap(), b"previous file");
        fs::remove_file(existing).unwrap();
    }
    assert_eq!(fs::read(&input).unwrap(), original);
}
