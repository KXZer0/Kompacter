//! Folders: zipping alone barely helps (media is already compressed), so each media file is
//! shrunk first, with the size budget shared out by original size, then everything is zipped.
//! If it still can't fit in one zip, `fit_parts` packs it into several zips that each fit.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::{fit_media, name_of, with_ext, Ctx};
use crate::error::{Error, Result};
use crate::ffmpeg::{scaled, Progress};
use crate::probe::{probe, MediaInfo, MediaKind};
use crate::ArchiveFormat;

/// A file in the folder: (path relative to the folder, absolute path).
type RelAbs = (PathBuf, PathBuf);

/// One file in a zip: (name inside the zip, file on disk, stored without compressing).
type Entry = (String, PathBuf, bool);

/// Headroom for zip headers and rounding.
const ZIP_SLACK: f64 = 0.95;
const PER_ENTRY_OVERHEAD: u64 = 512;
const COPY_BUFFER: usize = 64 * 1024;

pub(crate) fn fit(
    ctx: &Ctx,
    dir: &Path,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<PathBuf> {
    fit_dir(
        ctx,
        dir,
        &[],
        Some(&name_of(dir)),
        target,
        out_base,
        progress,
    )?
    .publish(ctx.cancel)
}

/// `fit` for any folder: `root` is the folder name inside the archive (`None`: files at
/// the top, as they were in an archive that was opened, including hidden files).
pub(crate) fn fit_dir(
    ctx: &Ctx,
    dir: &Path,
    dirs: &[RelAbs],
    root: Option<&str>,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<PackCandidate> {
    let (files, infos) = list(ctx, dir, root.is_none())?;

    let usable = (target as f64 * ZIP_SLACK) as u64;
    // What the files that aren't shrunk (documents, text, code...) will take in the zip:
    // their size after a quick Deflate, not their raw size, so a folder of documents that
    // zips under the limit isn't refused and media gets the room text doesn't need. (The
    // real archive compresses harder, so this errs on the safe side.)
    let fixed: u64 = infos
        .iter()
        .filter(|i| !shrinkable(i))
        .map(|i| zipped_estimate(&i.path, ctx.cancel).unwrap_or(i.size_bytes))
        .sum::<u64>()
        + PER_ENTRY_OVERHEAD * (infos.len() + dirs.len()) as u64;
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let media_total: u64 = infos
        .iter()
        .filter(|i| shrinkable(i))
        .map(|i| i.size_bytes)
        .sum();
    // A 3D scene, game or web project finds its textures and other files by name.
    let keep_names = files.iter().any(|(rel, _)| refers_to_files(rel));
    // Even by the estimate the other files (a RAR, a .blend...) take all the room, so it
    // can't fit however much the media shrinks. Packing comes first, as it compresses
    // harder than the estimate and has the last word (Zopfli, then 7z); if that's still
    // too big, the media is shrunk to about half at good quality anyway, so what comes
    // back is as small as it reasonably gets (the caller sees it doesn't fit).
    let can_fit = fixed < usable;
    let needs_shrink = fixed + media_total > usable && can_fit;
    let best_effort = !can_fit && media_total > 0;
    let first = if best_effort { 0.1 } else { 1.0 };
    let mut best = shrink_and_pack(
        ctx,
        (&files, &infos),
        dirs,
        root,
        needs_shrink.then(|| usable.saturating_sub(fixed)),
        keep_names,
        target,
        out_base,
        &mut scaled(&mut *progress, 0.0, first),
    )?;
    if best.size > target && best_effort {
        let candidate = shrink_and_pack(
            ctx,
            (&files, &infos),
            dirs,
            root,
            Some(media_total / 2),
            keep_names,
            target,
            out_base,
            &mut scaled(&mut *progress, first, 1.0),
        )?;
        if candidate.size < best.size {
            best = candidate;
        }
    }
    progress(1.0);
    Ok(best)
}

/// Shrinks the media among `files` to share `budget` out by original size (`None`: keeps
/// them as they are), then packs everything. Returns the archive and its size, which may
/// be over `target`.
#[allow(clippy::too_many_arguments)]
fn shrink_and_pack(
    ctx: &Ctx,
    (files, infos): (&[RelAbs], &[MediaInfo]),
    dirs: &[RelAbs],
    root: Option<&str>,
    budget: Option<u64>,
    keep_names: bool,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<PackCandidate> {
    let media_total: u64 = infos
        .iter()
        .filter(|i| shrinkable(i))
        .map(|i| i.size_bytes)
        .sum();
    let staging = tempfile::tempdir()?;
    let mut names = entry_names(files.iter().chain(dirs));
    // Pictures and documents first, videos last: whatever a file doesn't use of its share
    // goes to the files still to come, so the videos (which gain the most) get the rest.
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| (shrink_order(infos[i].kind), infos[i].size_bytes));
    let (mut left_budget, mut left_total) = (budget.unwrap_or(0), media_total);
    let mut made: Vec<Option<Entry>> = vec![None; files.len()];
    let n = infos.len().max(1) as f32;
    for (step, &i) in order.iter().enumerate() {
        let ((rel, abs), info) = (&files[i], &infos[i]);
        let slice = |k: f32| 0.95 * k / n;
        let share = if left_total == 0 {
            0
        } else {
            (info.size_bytes as f64 * left_budget as f64 / left_total as f64) as u64
        };
        let mut chosen = abs.clone();
        let mut zip_name = rel.clone();
        if budget.is_some() && shrinkable(info) && info.size_bytes > share {
            let out_base = staging.path().join(format!("{i}"));
            let mut p = scaled(&mut *progress, slice(step as f32), slice(step as f32 + 1.0));
            // If one file can't be shrunk, keep the original; the final size check decides.
            // Only a smaller copy is any use (a nested archive can come back over its share).
            let smaller =
                |o: &PathBuf| std::fs::metadata(o).is_ok_and(|m| m.len() < info.size_bytes);
            if let Some(out) = shrink_entry(ctx, info, keep_names, share, &out_base, &mut p)
                .ok()
                .flatten()
                .filter(smaller)
            {
                if let Some(name) = replacement_name(rel, &out, keep_names, &mut names) {
                    zip_name = name;
                    chosen = out;
                }
            }
        }
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if shrinkable(info) {
            let used = std::fs::metadata(&chosen).map_or(info.size_bytes, |m| m.len());
            left_budget = left_budget.saturating_sub(used);
            left_total = left_total.saturating_sub(info.size_bytes);
        }
        progress(slice(step as f32 + 1.0));
        let name = archive_name(root, &zip_name);
        made[i] = Some((name, chosen, is_media(info.kind)));
    }
    // The archive keeps the folder's own order.
    let mut entries: Vec<Entry> = dirs
        .iter()
        .map(|(rel, abs)| (archive_name(root, rel), abs.clone(), true))
        .collect();
    entries.extend(made.into_iter().flatten());
    let packed = pack(ctx, out_base, &entries, target)?;
    progress(1.0);
    Ok(packed)
}

fn archive_name(root: Option<&str>, rel: &Path) -> String {
    let name = root.map_or_else(|| rel.to_path_buf(), |r| Path::new(r).join(rel));
    name.to_string_lossy().replace('\\', "/")
}

fn entry_names<'a>(entries: impl Iterator<Item = &'a RelAbs>) -> HashSet<String> {
    let mut names = HashSet::new();
    for (path, _) in entries {
        // An implicit directory also occupies a name in the archive.
        for name in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
            names.insert(archive_name(None, name).to_lowercase());
        }
    }
    names
}

fn replacement_name(
    original: &Path,
    replacement: &Path,
    keep_names: bool,
    names: &mut HashSet<String>,
) -> Option<PathBuf> {
    if keep_names || same_format(original, replacement) {
        return Some(original.to_path_buf());
    }
    let name = original.with_extension(replacement.extension()?);
    names
        .insert(archive_name(None, &name).to_lowercase())
        .then_some(name)
}

fn shrink_entry(
    ctx: &Ctx,
    info: &MediaInfo,
    keep_names: bool,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<Option<PathBuf>> {
    if keep_names && super::png::has_extension(&info.path) {
        return super::png::shrink(&info.path, &with_ext(out_base, "png"), ctx.cancel);
    }
    let out = fit_media(ctx, info, None, target, out_base, progress)?;
    Ok((!keep_names || same_format(&info.path, &out)).then_some(out))
}

/// Files that point at other files by name: 3D scenes, game and web projects. In a folder
/// or archive holding one, a shrunk file keeps its name and format, or the scene would
/// lose its textures.
fn refers_to_files(rel: &Path) -> bool {
    let ext = rel
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "blend"
                | "blend1"
                | "fbx"
                | "obj"
                | "mtl"
                | "dae"
                | "gltf"
                | "usd"
                | "usda"
                | "usdc"
                | "max"
                | "ma"
                | "mb"
                | "c4d"
                | "3ds"
                | "lwo"
                | "x3d"
                | "unity"
                | "prefab"
                | "mat"
                | "uproject"
                | "uasset"
                | "umap"
                | "tscn"
                | "tres"
                | "html"
                | "htm"
                | "css"
        )
    )
}

/// The same format, by extension (jpg and jpeg, tif and tiff alike).
fn same_format(a: &Path, b: &Path) -> bool {
    let format = |p: &Path| {
        p.extension().map(
            |e| match e.to_string_lossy().to_ascii_lowercase().as_str() {
                "jpeg" => "jpg".to_string(),
                "tif" => "tiff".to_string(),
                other => other.to_string(),
            },
        )
    };
    format(a).is_some() && format(a) == format(b)
}

/// A folder too big for one zip, as several zips that each fit `target`. Media bigger than
/// a part is shrunk to fit one part (so quality stays as high as possible); then files are
/// packed into as few zips as possible, biggest first. Each zip keeps the folder name and
/// structure, so unzipping all parts gives back the whole folder.
pub(crate) fn fit_parts(
    ctx: &Ctx,
    dir: &Path,
    target: u64,
    out_base: &Path,
    progress: Progress,
) -> Result<Vec<PathBuf>> {
    let root = name_of(dir);
    let (files, infos) = list(ctx, dir, false)?;
    let keep_names = files.iter().any(|(rel, _)| refers_to_files(rel));
    let mut names = entry_names(files.iter());
    let usable = (target as f64 * ZIP_SLACK) as u64;

    let staging = tempfile::tempdir()?;
    // (name in zip, file, stored, size)
    let mut entries: Vec<(String, PathBuf, bool, u64)> = Vec::new();
    let n = infos.len().max(1) as f32;
    for (i, ((rel, abs), info)) in files.iter().zip(&infos).enumerate() {
        let slice = |k: f32| 0.9 * k / n;
        let mut chosen = abs.clone();
        let mut zip_name = rel.clone();
        let mut size = info.size_bytes;
        if size.saturating_add(PER_ENTRY_OVERHEAD) > usable {
            let does_not_fit = |best| Error::DoesNotFit {
                what: name_of(abs),
                target,
                best,
            };
            if !shrinkable(info) {
                return Err(does_not_fit(size));
            }
            let out_base = staging.path().join(format!("{i}"));
            let mut p = scaled(&mut *progress, slice(i as f32), slice(i as f32 + 1.0));
            let part_budget = usable.saturating_sub(PER_ENTRY_OVERHEAD);
            if let Some(out) = shrink_entry(ctx, info, keep_names, part_budget, &out_base, &mut p)?
            {
                let resized = std::fs::metadata(&out)?.len();
                if resized < size {
                    if let Some(name) = replacement_name(rel, &out, keep_names, &mut names) {
                        zip_name = name;
                        size = resized;
                        chosen = out;
                    }
                }
            }
            if size > target {
                return Err(does_not_fit(size));
            }
        }
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        progress(slice(i as f32 + 1.0));
        let name = archive_name(Some(&root), &zip_name);
        entries.push((name, chosen, is_media(info.kind), size + PER_ENTRY_OVERHEAD));
    }

    // First-fit, biggest first.
    entries.sort_by_key(|e| std::cmp::Reverse(e.3));
    let mut bins: Vec<(u64, Vec<Entry>)> = Vec::new();
    for (name, file, stored, size) in entries {
        match bins.iter_mut().find(|(used, _)| used + size <= usable) {
            Some((used, items)) => {
                *used += size;
                items.push((name, file, stored));
            }
            None => bins.push((size, vec![(name, file, stored)])),
        }
    }
    if bins.is_empty() {
        bins.push((0, Vec::new()));
    }
    let parts = bins.len() as u32;
    if parts > super::split::MAX_PARTS {
        return Err(Error::DoesNotFit {
            what: root,
            target,
            best: bins.iter().map(|b| b.0).sum(),
        });
    }
    let mut out = Vec::new();
    for (i, (_, items)) in bins.iter().enumerate() {
        let ext = ctx.archive.ext();
        let path = if parts == 1 {
            with_ext(out_base, ext)
        } else {
            with_ext(&super::split::part_base(out_base, i as u32 + 1, parts), ext)
        };
        let (mut size, mut staged) = write_staged(ctx, ctx.archive, &path, items, false)?;
        if size > target && ctx.archive == ArchiveFormat::Zip && items.iter().any(|e| !e.2) {
            (size, staged) = write_staged(ctx, ctx.archive, &path, items, true)?;
        }
        if size > target {
            return Err(Error::DoesNotFit {
                what: root,
                target,
                best: size,
            });
        }
        progress(0.9 + 0.1 * (i + 1) as f32 / parts as f32);
        out.push((staged.into_temp_path(), path));
    }
    super::split::publish_parts(out, ctx.cancel)
}

/// Non-media files (documents, programs, ...): pack them into an archive and hope it fits.
pub(crate) fn zip_single(ctx: &Ctx, path: &Path, target: u64, out_base: &Path) -> Result<PathBuf> {
    let candidate = pack(
        ctx,
        out_base,
        &[(name_of(path), path.to_path_buf(), false)],
        target,
    )?;
    if candidate.size > target {
        return Err(Error::DoesNotFit {
            what: name_of(path),
            target,
            best: candidate.size,
        });
    }
    candidate.publish(ctx.cancel)
}

pub(crate) struct PackCandidate {
    path: PathBuf,
    pub size: u64,
    file: tempfile::NamedTempFile,
}

impl PackCandidate {
    pub(crate) fn publish(self, cancel: &AtomicBool) -> Result<PathBuf> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        self.file.persist(&self.path).map_err(|e| e.error)?;
        Ok(self.path)
    }
}

/// Pack `entries` in the chosen format. If a zip doesn't fit and there's something to
/// squeeze (documents, text: not already-compressed media), it's packed again with
/// Zopfli (the same zip format, 3-17% smaller on text depending on it, but far
/// slower, so only when needed); if that still doesn't fit, tries 7z. Keep the smallest
/// candidate so the caller can decide whether to publish it.
fn pack(ctx: &Ctx, out_base: &Path, entries: &[Entry], target: u64) -> Result<PackCandidate> {
    let out = with_ext(out_base, ctx.archive.ext());
    let (size, staged) = write_staged(ctx, ctx.archive, &out, entries, false)?;
    let mut best = PackCandidate {
        path: out.clone(),
        size,
        file: staged,
    };
    if size > target && ctx.archive == ArchiveFormat::Zip && entries.iter().any(|e| !e.2) {
        let (size, staged) = write_staged(ctx, ArchiveFormat::Zip, &out, entries, true)?;
        if size < best.size {
            best = PackCandidate {
                path: out,
                size,
                file: staged,
            };
        }
        if best.size > target {
            let alt = with_ext(out_base, ArchiveFormat::SevenZ.ext());
            let (size, staged) = write_staged(ctx, ArchiveFormat::SevenZ, &alt, entries, false)?;
            if size < best.size {
                best = PackCandidate {
                    path: alt,
                    size,
                    file: staged,
                };
            }
        }
    }
    Ok(best)
}

/// Writes a complete archive to a temporary file next to `out` (deleted unless the caller
/// publishes it) and returns its size. `zopfli`: for a zip, the slow Zopfli Deflate (see
/// `pack`).
fn write_staged(
    ctx: &Ctx,
    format: ArchiveFormat,
    out: &Path,
    entries: &[Entry],
    zopfli: bool,
) -> Result<(u64, tempfile::NamedTempFile)> {
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let dir = out.parent().unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    let result = match format {
        ArchiveFormat::Zip => write_zip(staged.as_file_mut(), entries, zopfli, ctx.cancel),
        ArchiveFormat::SevenZ => write_7z(staged.as_file_mut(), entries, ctx.cancel),
    };
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    result?;
    let size = staged.as_file().metadata()?.len();
    Ok((size, staged))
}

struct ArchiveReader<'a> {
    file: BufReader<File>,
    cancel: &'a AtomicBool,
}

impl<'a> ArchiveReader<'a> {
    fn open(path: &Path, cancel: &'a AtomicBool) -> io::Result<Self> {
        Ok(Self {
            file: BufReader::with_capacity(COPY_BUFFER, File::open(path)?),
            cancel,
        })
    }
}

impl Read for ArchiveReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("archive cancelled"));
        }
        self.file.read(buffer)
    }
}

/// 7z: LZMA2 (level 6: much smaller than zip for documents and programs, up to ~100 MB of
/// RAM while working); media is stored as-is, since it's already compressed.
fn write_7z(out: &mut File, entries: &[Entry], cancel: &AtomicBool) -> Result<()> {
    use sevenz_rust2::encoder_options::{EncoderOptions, Lzma2Options};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod};
    let err = |e: sevenz_rust2::Error| io::Error::other(e.to_string());
    let mut w = ArchiveWriter::new(BufWriter::with_capacity(COPY_BUFFER, out)).map_err(err)?;
    for (name, file, stored) in entries {
        let entry = ArchiveEntry::from_path(file, name.clone());
        if entry.is_directory() {
            w.push_archive_entry::<ArchiveReader<'_>>(entry, None)
                .map_err(err)?;
            continue;
        }
        let method = if *stored {
            EncoderConfiguration::new(EncoderMethod::COPY)
        } else {
            // LZMA2 never looks back further than the start of the file, so a file smaller than
            // level 6's 8 MiB dictionary gets one just big enough: the same compression, with an
            // encoder that needs far less memory.
            let size = std::fs::metadata(file)?.len();
            let mut lzma2 = Lzma2Options::from_level(6);
            lzma2.set_dictionary_size(size.clamp(64 << 10, 8 << 20).next_power_of_two() as u32);
            EncoderConfiguration::new(EncoderMethod::LZMA2)
                .with_options(EncoderOptions::Lzma2(lzma2))
        };
        w.set_content_methods(vec![method]);
        w.push_archive_entry(entry, Some(ArchiveReader::open(file, cancel)?))
            .map_err(err)?;
    }
    w.finish()?.flush()?;
    Ok(())
}

/// About how many bytes `path` takes deflated: a fast streaming pass (level 1, no copy
/// kept), never more than the file itself (a zip stores what doesn't shrink).
fn zipped_estimate(path: &Path, cancel: &AtomicBool) -> io::Result<u64> {
    struct Count(u64);
    impl Write for Count {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0 += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let raw = std::fs::metadata(path)?.len();
    let mut enc = flate2::write::DeflateEncoder::new(Count(0), flate2::Compression::fast());
    io::copy(&mut ArchiveReader::open(path, cancel)?, &mut enc)?;
    Ok(enc.finish()?.0.min(raw))
}

/// Deflate levels above 9 are Zopfli with (level - 9) iterations: plain Deflate that
/// every unzip tool opens, searched much harder (measured smaller than level 9 by about
/// 4% on source code and 17% on JSON/CSV data, at about 3 s per MB per core). 5 iterations get nearly all of what 15
/// would, in a third of the time.
const ZOPFLI_LEVEL: i64 = 9 + 5;

fn write_zip(out: &mut File, entries: &[Entry], zopfli: bool, cancel: &AtomicBool) -> Result<()> {
    let level = if zopfli { ZOPFLI_LEVEL } else { 9 };
    let options = |file: &Path, stored: bool| -> Result<SimpleFileOptions> {
        // Media is already compressed: storing it is faster and no bigger.
        let method = if stored {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        Ok(SimpleFileOptions::default()
            .compression_method(method)
            // Best Deflate, or Zopfli when that didn't fit: both open everywhere.
            .compression_level((!stored).then_some(level))
            .large_file(std::fs::metadata(file)?.len() >= u32::MAX as u64))
    };
    // Zopfli uses one core per file, so the files are deflated side by side, each into a
    // one-entry zip, and then copied over as they are (no second compression).
    let deflated = if zopfli {
        Some(deflate_in_parallel(entries, &options, cancel)?)
    } else {
        None
    };
    let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(COPY_BUFFER, out));
    for (i, (name, file, stored)) in entries.iter().enumerate() {
        if file.is_dir() {
            zip.add_directory(name.as_str(), SimpleFileOptions::default())?;
            continue;
        }
        match deflated.as_ref().and_then(|d| d.get(&i)) {
            Some(single) => {
                let mut one = zip::ZipArchive::new(File::open(single)?)?;
                zip.raw_copy_file(one.by_index_raw(0)?)?;
            }
            None => {
                zip.start_file(name.as_str(), options(file, *stored)?)?;
                io::copy(&mut ArchiveReader::open(file, cancel)?, &mut zip)?;
            }
        }
    }
    zip.finish()?.flush()?;
    Ok(())
}

/// The squeezable entries of `entries`, each deflated into its own one-entry zip in a
/// temporary folder, using every core.
fn deflate_in_parallel(
    entries: &[Entry],
    options: &(dyn Fn(&Path, bool) -> Result<SimpleFileOptions> + Sync),
    cancel: &AtomicBool,
) -> Result<SingleZips> {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    let dir = tempfile::tempdir()?;
    let todo: Vec<usize> = (0..entries.len()).filter(|&i| !entries[i].2).collect();
    let next = AtomicUsize::new(0);
    let done = Mutex::new(std::collections::HashMap::new());
    let failed = Mutex::new(None);
    let threads = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(todo.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::Relaxed);
                let Some(&i) = todo.get(k) else { break };
                if cancel.load(Ordering::Relaxed) || failed.lock().unwrap().is_some() {
                    break;
                }
                let (name, file, _) = &entries[i];
                let single = dir.path().join(format!("{i}.zip"));
                let result = (|| -> Result<()> {
                    let mut zip = zip::ZipWriter::new(BufWriter::new(File::create(&single)?));
                    zip.start_file(name.as_str(), options(file, false)?)?;
                    io::copy(&mut ArchiveReader::open(file, cancel)?, &mut zip)?;
                    zip.finish()?.flush()?;
                    Ok(())
                })();
                match result {
                    Ok(()) => {
                        done.lock().unwrap().insert(i, single);
                    }
                    Err(e) => *failed.lock().unwrap() = Some(e),
                }
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    Ok(SingleZips {
        paths: done.into_inner().unwrap(),
        _dir: dir,
    })
}

/// One-entry zips by entry index, removed with their folder when this is dropped.
struct SingleZips {
    paths: std::collections::HashMap<usize, PathBuf>,
    _dir: tempfile::TempDir,
}

impl SingleZips {
    fn get(&self, i: &usize) -> Option<&PathBuf> {
        self.paths.get(i)
    }
}

/// Which files a folder shrinks first (see `fit`): the ones that usually come in under
/// their share, so the leftover goes to video.
fn shrink_order(k: MediaKind) -> u8 {
    match k {
        MediaKind::Image => 0,
        MediaKind::Other | MediaKind::Folder => 1,
        MediaKind::Audio => 2,
        MediaKind::Video => 3,
    }
}

/// Already-compressed media: stored in archives as-is.
fn is_media(k: MediaKind) -> bool {
    matches!(k, MediaKind::Video | MediaKind::Audio | MediaKind::Image)
}

/// Media, documents (PDF, Office), glTF models and ZIP, 7z and RAR archives (opened, their
/// contents shrunk) can be shrunk; everything else is packed as-is.
fn shrinkable(i: &MediaInfo) -> bool {
    is_media(i.kind) || shrinkable_file(&i.path)
}

fn shrinkable_file(p: &Path) -> bool {
    super::docs::kind(p).is_some()
        || super::model::kind(p).is_some()
        || super::archive::kind(p).is_some()
}

/// Every file in the folder (relative and absolute path) with its probe.
fn list(ctx: &Ctx, dir: &Path, hidden: bool) -> Result<(Vec<RelAbs>, Vec<MediaInfo>)> {
    let mut files = Vec::new();
    walk(dir, Path::new(""), hidden, &mut files)?;
    let infos = files
        .iter()
        .map(|(_, abs)| {
            if ctx.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            probe(ctx.ff, abs)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((files, infos))
}

/// Recursively list files as (relative path, absolute path), skipping hidden files
/// unless `hidden`.
fn walk(dir: &Path, rel: &Path, hidden: bool, out: &mut Vec<RelAbs>) -> Result<()> {
    let mut items: Vec<_> = std::fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    items.sort_by_key(|e| e.file_name());
    for e in items {
        let name = e.file_name();
        if !hidden && name.to_string_lossy().starts_with('.') {
            continue;
        }
        let (abs, rel) = (e.path(), rel.join(&name));
        if e.file_type()?.is_dir() {
            walk(&abs, &rel, hidden, out)?;
        } else {
            out.push((rel, abs));
        }
    }
    Ok(())
}

/// Guess the kind from the extension (no probing, so a preview of a big folder is instant).
fn guess_kind(p: &Path) -> MediaKind {
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "wmv" | "flv" | "ts" | "mts" | "m2ts"
        | "3gp" => MediaKind::Video,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wma" | "aiff" => {
            MediaKind::Audio
        }
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif" | "tif" | "tiff" | "heic" | "heif"
        | "hif" | "avif" => MediaKind::Image,
        _ => MediaKind::Other,
    }
}

/// Before → after for every file and subfolder, using the same budget sharing as `fit`
/// (each shrinkable file gets its share of the limit; everything else stays the same).
pub(crate) fn preview(dir: &Path, target: u64) -> Result<Vec<crate::TreeRow>> {
    let mut files = Vec::new();
    walk(dir, Path::new(""), false, &mut files)?;
    let sized: Vec<(PathBuf, u64, bool)> = files
        .into_iter()
        .map(|(rel, abs)| {
            let size = std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0);
            let shrink = is_media(guess_kind(&abs)) || shrinkable_file(&abs);
            (rel, size, shrink)
        })
        .collect();
    let usable = (target as f64 * ZIP_SLACK) as u64;
    let total: u64 = sized.iter().map(|f| f.1).sum();
    let overhead = PER_ENTRY_OVERHEAD * sized.len() as u64;
    let fixed: u64 = sized.iter().filter(|f| !f.2).map(|f| f.1).sum::<u64>() + overhead;
    let shrink_total: u64 = sized.iter().filter(|f| f.2).map(|f| f.1).sum();
    let needs = total + overhead > usable;
    let budget = usable.saturating_sub(fixed);
    let after = |size: u64, shrink: bool| {
        if !needs || !shrink || shrink_total == 0 {
            return size;
        }
        let share = (size as f64 * budget as f64 / shrink_total as f64) as u64;
        size.min(share)
    };

    // Build the tree: folders first in walk order, each with the sum of what's inside.
    let mut rows = vec![crate::TreeRow {
        depth: 0,
        name: name_of(dir),
        is_dir: true,
        before: 0,
        after: 0,
    }];
    let mut open: Vec<PathBuf> = Vec::new(); // folders currently shown, as relative paths
    for (rel, size, shrink) in &sized {
        let parent = rel.parent().unwrap_or(Path::new("")).to_path_buf();
        // Close folders we've left, open the ones we entered.
        while open.last().is_some_and(|o| !parent.starts_with(o)) {
            open.pop();
        }
        let mut walked = open.last().cloned().unwrap_or_default();
        for part in parent.strip_prefix(&walked).unwrap_or(&parent).components() {
            walked = walked.join(part);
            rows.push(crate::TreeRow {
                depth: open.len() as u32 + 1,
                name: part.as_os_str().to_string_lossy().into_owned(),
                is_dir: true,
                before: 0,
                after: 0,
            });
            open.push(walked.clone());
        }
        let a = after(*size, *shrink);
        rows.push(crate::TreeRow {
            depth: open.len() as u32 + 1,
            name: rel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_dir: false,
            before: *size,
            after: a,
        });
    }
    // Fill in folder sums: each folder row adds up the rows below it that are deeper.
    for i in (0..rows.len()).rev() {
        if rows[i].is_dir {
            let depth = rows[i].depth;
            let (mut b, mut a) = (0, 0);
            for r in rows[i + 1..].iter().take_while(|r| r.depth > depth) {
                if !r.is_dir {
                    b += r.before;
                    a += r.after;
                }
            }
            rows[i].before = b;
            rows[i].after = a;
        }
    }
    Ok(rows)
}
