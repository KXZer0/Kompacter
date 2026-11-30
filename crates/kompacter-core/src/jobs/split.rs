//! Splitting what can't fit in one file into parts that each fit: videos and audio are
//! cut into playable pieces, folders are packed into separate archives, and single files
//! are cut into numbered volumes. Up to 10 parts, the most Discord takes in one message.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::{NamedTempFile, TempPath};

use super::{file_size, fit_media, name_of, with_ext, Ctx};
use crate::error::{Error, Result};
use crate::ffmpeg::{scaled, Progress};
use crate::plan::Trim;
use crate::probe::MediaInfo;

pub const MAX_PARTS: u32 = 10;

/// How many volumes the original would need, before any compression.
pub(crate) fn file_part_count(bytes: u64, target: u64) -> Option<u32> {
    if target == 0 {
        return None;
    }
    let count = bytes.div_ceil(target);
    (2..=u64::from(MAX_PARTS))
        .contains(&count)
        .then_some(count as u32)
}

/// `<name>.kompacter` → `<name> (part 2 of 3).kompacter` (each job adds its extension).
pub(crate) fn part_base(out_base: &Path, i: u32, n: u32) -> PathBuf {
    let s = out_base.to_string_lossy();
    let stem = s.strip_suffix(".kompacter").unwrap_or(&s);
    PathBuf::from(format!("{stem} (part {i} of {n}).kompacter"))
}

/// Cut video/audio into `n` equal parts and fit each one to `target`.
pub(crate) fn media(
    ctx: &Ctx,
    info: &MediaInfo,
    trim: Option<Trim>,
    n: u32,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<Vec<PathBuf>> {
    let (start, len) = trim.map_or((0.0, info.duration), |t| (t.start, t.len()));
    let seg = len / n as f64;
    let mut out = Vec::new();
    for i in 0..n {
        let piece = Trim::new(start + seg * i as f64, start + seg * (i + 1) as f64)
            .map_err(Error::InvalidTrim)?;
        let (a, b) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
        let mut p = scaled(&mut *progress, a, b);
        let base = part_base(out_base, i + 1, n);
        out.push(fit_media(ctx, info, Some(piece), target, &base, &mut p)?);
    }
    Ok(out)
}

/// Try compression up to the combined budget, then write the smaller file as a set of
/// byte volumes. Splitting itself leaves the chosen file's bytes intact.
pub(crate) fn file(
    ctx: &Ctx,
    info: &MediaInfo,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<Vec<PathBuf>> {
    let too_big = |best| Error::DoesNotFit {
        what: format!("{} in {MAX_PARTS} parts", name_of(&info.path)),
        target,
        best,
    };
    if target == 0 {
        return Err(too_big(info.size_bytes));
    }

    let dir = out_base.parent().unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(dir)?;
    let candidate_base = staging.path().join("candidate");
    let budget = target.saturating_mul(u64::from(MAX_PARTS));
    let candidate = fit_media(
        ctx,
        info,
        None,
        budget,
        &candidate_base,
        &mut scaled(&mut *progress, 0.0, 0.7),
    );
    check_cancelled(ctx.cancel)?;
    let mut chosen = info.path.clone();
    let mut size = file_size(&chosen)?;
    match candidate {
        Ok(path) => {
            let compressed = file_size(&path)?;
            if compressed < size {
                chosen = path;
                size = compressed;
            }
        }
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        // Some files can't be decoded or compressed enough. Their original bytes may
        // still fit within the combined budget.
        Err(_) => (),
    }
    if size > budget {
        return Err(too_big(size));
    }
    let mut destination = out_base.as_os_str().to_owned();
    if let Some(ext) = chosen.extension().filter(|ext| !ext.is_empty()) {
        destination.push(".");
        destination.push(ext);
    }
    let destination = PathBuf::from(destination);

    progress(0.7);
    check_cancelled(ctx.cancel)?;
    let parts = if chosen == info.path && size <= target {
        // The source became smaller after probing.
        vec![chosen]
    } else if size <= target {
        publish_parts(
            vec![(TempPath::try_from_path(chosen)?, destination)],
            ctx.cancel,
        )?
    } else {
        volumes(
            &chosen,
            size,
            target,
            &destination,
            &mut scaled(&mut *progress, 0.7, 0.99),
            ctx.cancel,
        )?
    };
    progress(1.0);
    Ok(parts)
}

fn volumes(
    source: &Path,
    size: u64,
    target: u64,
    destination: &Path,
    progress: Progress,
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>> {
    let dir = destination.parent().unwrap_or_else(|| Path::new("."));
    let mut source = File::open(source)?;
    let mut buffer = vec![0; 64 * 1024];
    let mut staged = Vec::new();
    let mut remaining = size;
    while remaining > 0 {
        check_cancelled(cancel)?;
        let mut part = NamedTempFile::new_in(dir)?;
        let mut left = remaining.min(target);
        while left > 0 {
            check_cancelled(cancel)?;
            let count = left.min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..count])?;
            part.write_all(&buffer[..count])?;
            left -= count as u64;
            remaining -= count as u64;
            progress(1.0 - remaining as f32 / size as f32);
        }
        let path = with_ext(destination, &format!("{:03}", staged.len() + 1));
        staged.push((part.into_temp_path(), path));
    }
    if source.read(&mut buffer[..1])? != 0 {
        return Err(io::Error::other("file grew while splitting").into());
    }

    // Readers open consecutive volumes, including a leftover one with the next number.
    let next = with_ext(destination, &format!("{:03}", staged.len() + 1));
    match std::fs::symlink_metadata(&next) {
        Ok(_) => return Err(part_exists(&next).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    publish_parts(staged, cancel)
}

/// Publish files staged on the same filesystem without overwriting any existing result.
/// If anything fails, remove the files published by this call.
pub(crate) fn publish_parts(
    staged: Vec<(TempPath, PathBuf)>,
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>> {
    let mut published = Vec::with_capacity(staged.len());
    let publish = (|| {
        for (temp, path) in staged {
            check_cancelled(cancel)?;
            temp.persist_noclobber(&path).map_err(|error| {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    part_exists(&path)
                } else {
                    error.error
                }
            })?;
            published.push(path);
        }
        check_cancelled(cancel)
    })();
    if let Err(error) = publish {
        for path in published {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    Ok(published)
}

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn part_exists(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("output already exists: {}", path.display()),
    )
}
