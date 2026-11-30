//! Read single-volume RAR 4 and RAR 5 archives with the bundled libarchive.

use std::cell::UnsafeCell;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};

const CHUNK: usize = 64 * 1024;
const MAX_ENTRIES: usize = 100_000;
const ARCHIVE_OK: c_int = 0;
const ARCHIVE_EOF: c_int = 1;

#[repr(C)]
struct Archive {
    _private: [u8; 0],
}

#[repr(C)]
struct Entry {
    _private: [u8; 0],
}

type ReadCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, *mut *const c_void) -> isize;
type OpenCloseCallback = unsafe extern "C" fn(*mut Archive, *mut c_void) -> c_int;

extern "C" {
    fn archive_read_new() -> *mut Archive;
    fn archive_read_support_format_rar(archive: *mut Archive) -> c_int;
    fn archive_read_support_format_rar5(archive: *mut Archive) -> c_int;
    fn archive_read_open(
        archive: *mut Archive,
        data: *mut c_void,
        open: Option<OpenCloseCallback>,
        read: ReadCallback,
        close: Option<OpenCloseCallback>,
    ) -> c_int;
    fn archive_read_next_header(archive: *mut Archive, entry: *mut *mut Entry) -> c_int;
    fn archive_read_data(archive: *mut Archive, buffer: *mut c_void, len: usize) -> isize;
    fn archive_read_has_encrypted_entries(archive: *mut Archive) -> c_int;
    fn archive_error_string(archive: *mut Archive) -> *const c_char;
    fn archive_read_free(archive: *mut Archive) -> c_int;

    fn archive_entry_pathname_utf8(entry: *mut Entry) -> *const c_char;
    fn archive_entry_pathname(entry: *mut Entry) -> *const c_char;
    fn archive_entry_strmode(entry: *mut Entry) -> *const c_char;
    fn archive_entry_hardlink_is_set(entry: *mut Entry) -> c_int;
    fn archive_entry_is_encrypted(entry: *mut Entry) -> c_int;
    fn archive_entry_size_is_set(entry: *mut Entry) -> c_int;
    fn archive_entry_size(entry: *mut Entry) -> i64;
}

struct Input<'a> {
    file: File,
    buffer: [u8; CHUNK],
    cancel: &'a AtomicBool,
    error: Option<io::Error>,
}

// The reader keeps Input at a stable address until after archive_read_free. The next
// callback may reuse the buffer after libarchive has consumed its previous contents.
unsafe extern "C" fn read_input(
    _: *mut Archive,
    data: *mut c_void,
    buffer: *mut *const c_void,
) -> isize {
    let input = data.cast::<Input<'_>>();
    if unsafe { (*input).cancel.load(Ordering::Relaxed) } {
        return -1;
    }
    let mut file = unsafe { &(*input).file };
    let bytes = unsafe { &mut (*input).buffer };
    match file.read(bytes) {
        Ok(n) => {
            unsafe { *buffer = bytes.as_ptr().cast() };
            n as isize
        }
        Err(error) => {
            unsafe { (*input).error = Some(error) };
            -1
        }
    }
}

struct Reader<'a> {
    archive: NonNull<Archive>,
    input: Box<UnsafeCell<Input<'a>>>,
}

impl<'a> Reader<'a> {
    fn open(file: File, cancel: &'a AtomicBool) -> Result<Self> {
        let archive = NonNull::new(unsafe { archive_read_new() })
            .ok_or_else(|| invalid("could not allocate a reader"))?;
        let mut reader = Self {
            archive,
            input: Box::new(UnsafeCell::new(Input {
                file,
                buffer: [0; CHUNK],
                cancel,
                error: None,
            })),
        };
        let archive = archive.as_ptr();
        let input = reader.input.get().cast();
        // The handle owns its internal state. Only this Reader invokes it, and calls are
        // synchronous, so it may use the boxed input through the registered callback.
        for status in [
            unsafe { archive_read_support_format_rar(archive) },
            unsafe { archive_read_support_format_rar5(archive) },
        ] {
            reader.check(status)?;
        }
        reader.check(unsafe { archive_read_open(archive, input, None, read_input, None) })?;
        Ok(reader)
    }

    fn check(&mut self, status: c_int) -> Result<()> {
        let input = self.input.get();
        check_cancel(unsafe { (*input).cancel })?;
        if let Some(error) = unsafe { (*input).error.take() } {
            return Err(error.into());
        }
        if status == ARCHIVE_OK {
            return Ok(());
        }
        let message = unsafe { archive_error_string(self.archive.as_ptr()) };
        Err(if message.is_null() {
            invalid("archive could not be read")
        } else {
            invalid(&unsafe { CStr::from_ptr(message) }.to_string_lossy())
        })
    }

    fn next(&mut self) -> Result<Option<(String, bool, u64)>> {
        let mut entry = ptr::null_mut();
        let archive = self.archive.as_ptr();
        let status = unsafe { archive_read_next_header(archive, &mut entry) };
        if status == ARCHIVE_EOF {
            self.check(ARCHIVE_OK)?;
            if unsafe { archive_read_has_encrypted_entries(archive) } > 0 {
                return Err(invalid("encrypted contents"));
            }
            return Ok(None);
        }
        self.check(status)?;
        if entry.is_null() {
            return Err(invalid("unreadable entry"));
        }
        // This header and its strings are valid until the next call into the reader.
        unsafe {
            if archive_entry_is_encrypted(entry) != 0 {
                return Err(invalid("encrypted entry"));
            }
            if archive_entry_hardlink_is_set(entry) != 0 {
                return Err(invalid("linked entry"));
            }
            let is_dir = match *archive_entry_strmode(entry).cast::<u8>() {
                b'd' => true,
                b'-' => false,
                _ => return Err(invalid("unsupported entry type")),
            };
            if archive_entry_size_is_set(entry) == 0 {
                return Err(invalid("missing entry size"));
            }
            let size = u64::try_from(archive_entry_size(entry))
                .map_err(|_| invalid("invalid entry size"))?;
            let mut name = archive_entry_pathname_utf8(entry);
            if name.is_null() {
                name = archive_entry_pathname(entry);
            }
            if name.is_null() {
                return Err(invalid("unreadable entry name"));
            }
            let name = CStr::from_ptr(name)
                .to_str()
                .map_err(|_| invalid("unreadable entry name"))?;
            Ok(Some((name.to_owned(), is_dir, size)))
        }
    }

    fn copy_entry(&mut self, file: &mut File, size: u64) -> Result<()> {
        let mut buffer = [0; CHUNK];
        let mut remaining = size;
        loop {
            let read = unsafe {
                archive_read_data(
                    self.archive.as_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            self.check(if read < 0 { read as c_int } else { ARCHIVE_OK })?;
            let n = read as usize;
            if n == 0 {
                return if remaining == 0 {
                    Ok(())
                } else {
                    Err(invalid("truncated entry"))
                };
            }
            remaining = remaining
                .checked_sub(n as u64)
                .ok_or_else(|| invalid("entry exceeds its declared size"))?;
            file.write_all(&buffer[..n])?;
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        unsafe { archive_read_free(self.archive.as_ptr()) };
    }
}

pub(super) fn unpack(
    src: &Path,
    dir: &Path,
    max_unpacked: u64,
    cancel: &AtomicBool,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    check_cancel(cancel)?;
    let mut file = File::open(src)?;
    let count = check_structure(&mut file, cancel)?;
    file.rewind()?;
    #[cfg(unix)]
    let _locale = Utf8Locale::new();
    let mut reader = Reader::open(file, cancel)?;
    let mut names = HashSet::new();
    let mut created_dirs = HashSet::new();
    let mut directories = Vec::new();
    let mut left = max_unpacked;
    while let Some((name, is_dir, size)) = reader.next()? {
        check_cancel(cancel)?;
        let relative = relative_path(&name, is_dir)?;
        if names.len() == count || !names.insert(relative.clone()) {
            return Err(invalid("duplicate or unexpected entry"));
        }
        let path = dir.join(&relative);
        let parent = if is_dir {
            &relative
        } else {
            relative.parent().expect("validated relative path")
        };
        let mut prefix = PathBuf::new();
        for part in parent {
            prefix.push(part);
            if created_dirs.insert(prefix.clone()) {
                // Reject path aliases on case-insensitive or normalizing filesystems.
                fs::create_dir(dir.join(&prefix))?;
            }
        }
        if is_dir {
            if size != 0 {
                return Err(invalid("directory contains a data stream"));
            }
            directories.push((relative, path));
        } else {
            left = left
                .checked_sub(size)
                .ok_or_else(|| invalid("too big to open"))?;
            let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
            reader.copy_entry(&mut file, size)?;
        }
    }
    if names.len() != count {
        return Err(invalid("truncated archive"));
    }
    Ok(directories)
}

fn relative_path(name: &str, is_dir: bool) -> Result<PathBuf> {
    let path = if is_dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    let mut relative = PathBuf::new();
    for (depth, part) in path.split('/').enumerate() {
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if depth >= 128
            || part.is_empty()
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
            || device
        {
            return Err(invalid("unsafe entry name"));
        }
        relative.push(part);
    }
    Ok(relative)
}

fn invalid(message: &str) -> Error {
    Error::Unsupported(format!("can't open this RAR: {message}"))
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

// Libarchive also reports EOF for some truncated headers or missing volumes. Walk
// the block sizes without reading packed data, then verify that extraction saw every
// file header. Libarchive performs the CRC checks and decompresses the entries.
fn check_structure(file: &mut File, cancel: &AtomicBool) -> Result<usize> {
    let len = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let mut signature = [0; 7];
    input.read_exact(&mut signature)?;
    let rar5 = match &signature {
        b"Rar!\x1a\x07\x00" => false,
        b"Rar!\x1a\x07\x01" if byte(&mut input)? == 0 => true,
        _ => return Err(invalid("unrecognized signature")),
    };
    let mut position = if rar5 { 8u64 } else { 7u64 };
    let mut first = true;
    let mut entries = 0;
    let mut header = Vec::new();
    loop {
        check_cancel(cancel)?;
        if position == len && !rar5 && !first {
            return Ok(entries); // Some older RARs have no end marker.
        }
        let (kind, packed, header_size) = if rar5 {
            rar5_block(&mut input, &mut header, first)?
        } else {
            rar4_block(&mut input, &mut header, first)?
        };
        position = position
            .checked_add(header_size)
            .and_then(|end| end.checked_add(packed))
            .filter(|end| *end <= len)
            .ok_or_else(|| invalid("truncated block"))?;
        match kind {
            Block::End if position == len => return Ok(entries),
            Block::End => return Err(invalid("data after the end marker")),
            Block::File => {
                entries += 1;
                if entries > MAX_ENTRIES {
                    return Err(invalid("too many entries"));
                }
            }
            Block::Other => {}
        }
        if packed > 0 {
            input.seek(SeekFrom::Start(position))?;
        }
        first = false;
    }
}

enum Block {
    File,
    Other,
    End,
}

fn rar4_block(
    input: &mut impl Read,
    header: &mut Vec<u8>,
    first: bool,
) -> Result<(Block, u64, u64)> {
    let mut common = [0u8; 7];
    input.read_exact(&mut common)?;
    let kind = common[2];
    let flags = u16::from_le_bytes([common[3], common[4]]);
    let size = u16::from_le_bytes([common[5], common[6]]);
    let body_len = size
        .checked_sub(7)
        .ok_or_else(|| invalid("invalid header size"))?;
    header.resize(usize::from(body_len), 0);
    input.read_exact(header)?;

    if first != (kind == 0x73) {
        return Err(invalid("missing or repeated main header"));
    }
    if kind == 0x73 && flags & 0x81 != 0 || kind == 0x7b && flags & 1 != 0 {
        return Err(invalid("encrypted or multi-volume archive"));
    }
    let mut packed = 0;
    if flags & 0x8000 != 0 || matches!(kind, 0x74 | 0x7a) {
        let mut body = header.as_slice();
        packed = u64::from(little_u32(&mut body)?);
        if matches!(kind, 0x74 | 0x7a) && flags & 0x100 != 0 {
            body = header
                .get(25..)
                .ok_or_else(|| invalid("truncated header"))?;
            packed |= u64::from(little_u32(&mut body)?) << 32;
        }
    }
    if kind == 0x74 {
        if flags & 7 != 0 {
            return Err(invalid("encrypted or split entry"));
        }
        let size = header
            .get(19..21)
            .ok_or_else(|| invalid("truncated header"))?;
        let name_len = usize::from(u16::from_le_bytes([size[0], size[1]]));
        let start = if flags & 0x100 == 0 { 25 } else { 33 };
        let name = header
            .get(start..start + name_len)
            .ok_or_else(|| invalid("truncated entry name"))?;
        if name.is_empty()
            || flags & 0x200 == 0 && (name.contains(&0) || std::str::from_utf8(name).is_err())
        {
            return Err(invalid("unreadable entry name"));
        }
    }

    let block = match kind {
        0x74 => Block::File,
        0x7b => Block::End,
        _ => Block::Other,
    };
    Ok((block, packed, u64::from(size)))
}

fn rar5_block(
    input: &mut impl Read,
    header: &mut Vec<u8>,
    first: bool,
) -> Result<(Block, u64, u64)> {
    little_u32(input)?; // Header CRC32, verified by libarchive.
    let (size, encoded_len) = vint(input)?;
    if !(2..=2 * 1024 * 1024).contains(&size) {
        return Err(invalid("invalid header size"));
    }
    header.resize(size as usize, 0);
    input.read_exact(header)?;
    let mut body = header.as_slice();
    let (kind, _) = vint(&mut body)?;
    let (flags, _) = vint(&mut body)?;
    if first != (kind == 1) || flags & 0x18 != 0 {
        return Err(invalid("missing or repeated main header, or split entry"));
    }
    if flags & 1 != 0 {
        vint(&mut body)?; // Extra area length.
    }
    let packed = if flags & 2 != 0 {
        vint(&mut body)?.0
    } else {
        0
    };
    let block = match kind {
        1 if vint(&mut body)?.0 & 3 != 0 => return Err(invalid("multi-volume archive")),
        1 => Block::Other,
        2 | 3 => {
            let (file_flags, _) = vint(&mut body)?;
            let (unpacked, _) = vint(&mut body)?;
            vint(&mut body)?; // File attributes.
            if file_flags & 2 != 0 {
                little_u32(&mut body)?; // Modification time.
            }
            if file_flags & 4 != 0 {
                little_u32(&mut body)?; // Data checksum.
            }
            vint(&mut body)?; // Compression information.
            vint(&mut body)?; // Host OS.
            let (name_len, _) = vint(&mut body)?;
            let name = usize::try_from(name_len)
                .ok()
                .and_then(|n| body.get(..n))
                .ok_or_else(|| invalid("truncated entry name"))?;
            if name.is_empty() || name.contains(&0) || std::str::from_utf8(name).is_err() {
                return Err(invalid("unreadable entry name"));
            }
            if kind == 2 {
                if file_flags & 1 != 0 && (packed != 0 || unpacked != 0) {
                    return Err(invalid("directory contains a data stream"));
                }
                Block::File
            } else if matches!(name, b"CMT" | b"QO" | b"RR") {
                Block::Other
            } else {
                return Err(invalid("unsupported service entry"));
            }
        }
        4 => return Err(invalid("encrypted archive")),
        5 if packed == 0 && vint(&mut body)?.0 & 1 == 0 => Block::End,
        _ => return Err(invalid("unsupported block type")),
    };
    Ok((block, packed, 4 + encoded_len + size))
}

fn byte(input: &mut impl Read) -> Result<u8> {
    let mut byte = [0];
    input.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn little_u32(input: &mut impl Read) -> Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn vint(input: &mut impl Read) -> Result<(u64, u64)> {
    let mut value = 0;
    for index in 0..10 {
        let byte = byte(input)?;
        if index == 9 && byte > 1 {
            break;
        }
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte < 0x80 {
            return Ok((value, index + 1));
        }
    }
    Err(invalid("invalid header integer"))
}

// RAR 4 path conversion uses the caller's locale. Rust programs normally start in the
// C locale, which cannot represent UTF-16 names. Set a UTF-8 locale for this thread.
#[cfg(unix)]
struct Utf8Locale {
    previous: libc::locale_t,
    locale: libc::locale_t,
}

#[cfg(unix)]
impl Utf8Locale {
    fn new() -> Option<Self> {
        for name in [c"C.UTF-8", c"en_US.UTF-8"] {
            unsafe {
                let locale = libc::newlocale(libc::LC_CTYPE_MASK, name.as_ptr(), ptr::null_mut());
                if !locale.is_null() {
                    let previous = libc::uselocale(locale);
                    if !previous.is_null() {
                        return Some(Self { previous, locale });
                    }
                    libc::freelocale(locale);
                }
            }
        }
        None
    }
}

#[cfg(unix)]
impl Drop for Utf8Locale {
    fn drop(&mut self) {
        unsafe {
            libc::uselocale(self.previous);
            libc::freelocale(self.locale);
        }
    }
}
