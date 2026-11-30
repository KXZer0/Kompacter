//! Refilter and recompress PNG textures while preserving their samples and metadata.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const BUFFER_SIZE: usize = 64 * 1024;
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ROW_BYTES: u64 = 1024 * 1024;

pub(super) fn has_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
}

/// Writes a strictly smaller copy in the caller's staging directory, when possible.
pub(super) fn shrink(input: &Path, out: &Path, cancel: &AtomicBool) -> Result<Option<PathBuf>> {
    let result = make_smaller(input, out, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    result.or_else(|error| match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Ok(None),
        _ => Err(error.into()),
    })
}

fn make_smaller(input: &Path, out: &Path, cancel: &AtomicBool) -> io::Result<Option<PathBuf>> {
    let mut source = BufReader::with_capacity(BUFFER_SIZE, File::open(input)?);
    let size = source.get_ref().metadata()?.len();
    if size > MAX_FILE_BYTES {
        return Ok(None);
    }
    let image_data = scan(&mut source, size, cancel)?;
    let parent = out.parent().unwrap_or_else(|| Path::new("."));
    let mut encoded = tempfile::tempfile_in(parent)?;
    source.rewind()?;
    encode(&mut source, &mut encoded, cancel)?;
    let size_encoded = encoded.metadata()?.len();
    encoded.rewind()?;
    let mut encoded = BufReader::with_capacity(BUFFER_SIZE, encoded);
    let new_data = scan(&mut encoded, size_encoded, cancel)?;
    if new_data.end - new_data.start >= image_data.end - image_data.start {
        return Ok(None);
    }

    // Keep every non-IDAT chunk, in its original position relative to the image data.
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::with_capacity(BUFFER_SIZE, staged.as_file_mut());
    copy(&mut source, &mut writer, 0..image_data.start, cancel)?;
    copy(&mut encoded, &mut writer, new_data, cancel)?;
    copy(&mut source, &mut writer, image_data.end..size, cancel)?;
    writer.flush()?;
    drop(writer);
    check_cancel(cancel)?;
    staged.persist(out).map_err(|e| e.error)?;
    Ok(Some(out.to_path_buf()))
}

/// Validate chunk framing and find the single contiguous run of IDAT chunks.
fn scan(source: &mut BufReader<File>, size: u64, cancel: &AtomicBool) -> io::Result<Range<u64>> {
    let mut signature = [0; 8];
    source.read_exact(&mut signature)?;
    if &signature != SIGNATURE {
        return Err(invalid());
    }
    let mut pos = 8;
    let mut image_data = 0..0;
    let mut buffer = [0; BUFFER_SIZE];
    loop {
        check_cancel(cancel)?;
        let mut header = [0; 8];
        source.read_exact(&mut header)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap());
        let name: [u8; 4] = header[4..].try_into().unwrap();
        let end = pos + 12 + u64::from(len);
        if end > size
            || len > i32::MAX as u32
            || (pos == 8) != (&name == b"IHDR")
            || !name.iter().all(u8::is_ascii_alphabetic)
            || !name[2].is_ascii_uppercase()
            || !safe_to_copy(&name)
        {
            return Err(invalid());
        }
        match &name {
            b"IHDR" if len != 13 => return Err(invalid()),
            b"IDAT" => {
                if image_data.is_empty() {
                    image_data.start = pos;
                } else if image_data.end != pos {
                    return Err(invalid());
                }
                image_data.end = end;
            }
            b"IEND" if len != 0 || end != size || image_data.is_empty() => return Err(invalid()),
            _ => {}
        }

        let mut crc = crc32fast::Hasher::new();
        crc.update(&name);
        let mut left = len as usize;
        while left > 0 {
            check_cancel(cancel)?;
            let count = left.min(buffer.len());
            let data = &mut buffer[..count];
            source.read_exact(data)?;
            if &name == b"IHDR" && !header_fits(data) {
                return Err(invalid());
            }
            crc.update(data);
            left -= count;
        }
        let mut stored_crc = [0; 4];
        source.read_exact(&mut stored_crc)?;
        if u32::from_be_bytes(stored_crc) != crc.finalize() {
            return Err(invalid());
        }
        if &name == b"IEND" {
            return Ok(image_data);
        }
        pos = end;
    }
}

fn safe_to_copy(name: &[u8; 4]) -> bool {
    match name {
        // Animated PNGs and any chunk that signs the source bytes stay verbatim.
        b"acTL" | b"fcTL" | b"fdAT" | b"dSIG" => false,
        // These known chunks remain valid: the image header and decoded samples are unchanged.
        b"IHDR" | b"PLTE" | b"IDAT" | b"IEND" | b"bKGD" | b"cHRM" | b"gAMA" | b"hIST" | b"iCCP"
        | b"sBIT" | b"sRGB" | b"tRNS" | b"cICP" | b"mDCV" | b"cLLI" | b"sPLT" | b"tIME" => true,
        // Unknown ancillary chunks can only be copied when declared safe to copy.
        _ => name[0].is_ascii_lowercase() && name[3].is_ascii_lowercase(),
    }
}

fn header_fits(header: &[u8]) -> bool {
    let width = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
    let height = u64::from(u32::from_be_bytes(header[4..8].try_into().unwrap()));
    let depth = u64::from(header[8]);
    let channels = match header[9] {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return false,
    };
    let row = (width * depth * channels).div_ceil(8) + 1;
    // The encoder writes non-interlaced scanlines, so preserve Adam7 sources verbatim.
    header[12] == 0
        && width > 0
        && height > 0
        && row <= MAX_ROW_BYTES
        && row * height <= MAX_IMAGE_BYTES
}

fn encode(source: &mut BufReader<File>, out: &mut File, cancel: &AtomicBool) -> io::Result<()> {
    let mut decoder = png::Decoder::new(CancelRead { source, cancel });
    decoder.set_transformations(png::Transformations::IDENTITY);
    // These chunks are already copied as bytes; avoid decompressing embedded metadata.
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let mut reader = decoder.read_info().map_err(|_| invalid())?;
    let info = reader.info();
    let mut encoder = png::Encoder::new(
        BufWriter::with_capacity(BUFFER_SIZE, out),
        info.width,
        info.height,
    );
    encoder.set_color(info.color_type);
    encoder.set_depth(info.bit_depth);
    if let Some(palette) = &info.palette {
        encoder.set_palette(palette.to_vec());
    }
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header().map_err(encode_error)?;
    let mut stream = writer
        .stream_writer_with_size(BUFFER_SIZE)
        .map_err(encode_error)?;
    while let Some(row) = reader.next_row().map_err(|_| invalid())? {
        check_cancel(cancel)?;
        stream.write_all(row.data())?;
    }
    reader.finish().map_err(|_| invalid())?;
    stream.finish().map_err(encode_error)?;
    writer.finish().map_err(encode_error)
}

fn copy(
    source: &mut BufReader<File>,
    writer: &mut impl Write,
    range: Range<u64>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let len = range.end - range.start;
    source.seek(SeekFrom::Start(range.start))?;
    let mut reader = CancelRead { source, cancel }.take(len);
    if io::copy(&mut reader, writer)? != len {
        return Err(invalid());
    }
    Ok(())
}

/// Checks cancellation even when the decoder or copier processes data between scanlines.
struct CancelRead<'a> {
    source: &'a mut BufReader<File>,
    cancel: &'a AtomicBool,
}

impl Read for CancelRead<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        check_cancel(self.cancel)?;
        self.source.read(buffer)
    }
}

impl BufRead for CancelRead<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        check_cancel(self.cancel)?;
        self.source.fill_buf()
    }

    fn consume(&mut self, count: usize) {
        self.source.consume(count);
    }
}

impl Seek for CancelRead<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.source.seek(pos)
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::other("cancelled"));
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "PNG cannot be optimized safely")
}

fn encode_error(error: png::EncodingError) -> io::Error {
    match error {
        png::EncodingError::IoError(error) => error,
        _ => invalid(),
    }
}

#[cfg(test)]
#[path = "png_tests.rs"]
mod tests;
