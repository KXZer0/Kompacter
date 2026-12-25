//! Upload limits and size parsing. Sizes use binary units (1 MB = 1024 * 1024 bytes),
//! which is how chat apps such as Discord measure their limits.

use std::path::Path;

use serde::Serialize;

use crate::error::{Error, Result};

pub const KB: u64 = 1024;
pub const MB: u64 = 1024 * KB;
pub const GB: u64 = 1024 * MB;

/// A named upload limit the user can pick in settings.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    /// The limit for files sent as documents (and for anything not listed below).
    pub bytes: u64,
    /// A lower limit for videos, pictures and audio, where the app sends them inline
    /// (WhatsApp). `None`: same as `bytes`.
    pub media_bytes: Option<u64>,
    /// The limit is for everything sent together (an email with all its attachments), not
    /// for each file. Several files then divide it between them (see [`Budget`]).
    pub shared: bool,
}

/// Divides one limit between several files. Give out the shares smallest file first: what
/// a file doesn't use goes to the bigger ones after it, which need it most.
#[derive(Debug, Clone)]
pub struct Budget {
    left: u64,
    files: u64,
}

impl Budget {
    pub fn new(total: u64, files: usize) -> Self {
        Budget {
            left: total,
            files: files as u64,
        }
    }

    /// The most the next file may take.
    pub fn share(&self) -> u64 {
        self.left / self.files.max(1)
    }

    /// The next file took `bytes` (0 when it was left out).
    pub fn take(&mut self, bytes: u64) {
        self.left = self.left.saturating_sub(bytes);
        self.files = self.files.saturating_sub(1);
    }
}

impl Preset {
    /// The limit for this file: `media_bytes` for a video, picture or audio file.
    pub fn limit_for(&self, path: &Path) -> u64 {
        match self.media_bytes {
            Some(media) if is_inline_media(path) => media,
            _ => self.bytes,
        }
    }
}

/// Videos, pictures and audio by file extension: what chat apps send inline instead of
/// as a document. (No probing: the paste guard asks this on every Ctrl+V.)
pub fn is_inline_media(path: &Path) -> bool {
    const EXTENSIONS: &[&str] = &[
        "mp4", "mov", "m4v", "mkv", "webm", "avi", "wmv", "3gp", "mpg", "mpeg", "jpg", "jpeg",
        "png", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "mp3", "m4a", "aac", "wav",
        "ogg", "oga", "opus", "flac",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Built-in limits. Keep these in sync with each service's help pages.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "discord",
        label: "Discord (free)",
        bytes: 20 * MB,
        media_bytes: None,
        shared: false,
    },
    Preset {
        id: "discord-nitro-basic",
        label: "Discord Nitro Basic",
        bytes: 50 * MB,
        media_bytes: None,
        shared: false,
    },
    Preset {
        id: "discord-nitro",
        label: "Discord Nitro",
        bytes: 500 * MB,
        media_bytes: None,
        shared: false,
    },
    // Slack: 1 GB per file. WhatsApp: 2 GB as a document, 16 MB as a video, picture or audio. Telegram: 2 GB without
    // Premium. Signal: 100 MB per attachment. Email: 25 MB (Gmail and most providers),
    // for all attachments of a message together.
    Preset {
        id: "slack",
        label: "Slack",
        bytes: GB,
        media_bytes: None,
        shared: false,
    },
    Preset {
        id: "whatsapp",
        label: "WhatsApp",
        bytes: 2 * GB,
        media_bytes: Some(16 * MB),
        shared: false,
    },
    Preset {
        id: "telegram",
        label: "Telegram",
        bytes: 2 * GB,
        media_bytes: None,
        shared: false,
    },
    Preset {
        id: "signal",
        label: "Signal",
        bytes: 100 * MB,
        media_bytes: None,
        shared: false,
    },
    Preset {
        id: "email",
        label: "Email attachment",
        bytes: 25 * MB,
        media_bytes: None,
        shared: true,
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id.eq_ignore_ascii_case(id))
}

/// Parse "20mb", "20 MB", "500k", "1.5gb", a preset id ("discord"), or plain bytes ("1048576").
pub fn parse_size(input: &str) -> Result<u64> {
    let s = input.trim().to_ascii_lowercase();
    if let Some(p) = preset(&s) {
        return Ok(p.bytes);
    }
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value: f64 = num.parse().map_err(|_| Error::InvalidSize(input.into()))?;
    let mult = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => KB,
        "m" | "mb" | "mib" => MB,
        "g" | "gb" | "gib" => GB,
        _ => return Err(Error::InvalidSize(input.into())),
    };
    let bytes = value * mult as f64;
    if !bytes.is_finite() || bytes < 1.0 {
        return Err(Error::InvalidSize(input.into()));
    }
    Ok(bytes as u64)
}

/// "48.2 MB"-style display.
pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes >= GB {
        format!("{:.2} GB", b / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", b / MB as f64)
    } else if bytes >= KB {
        format!("{:.0} KB", b / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_units_and_presets() {
        assert_eq!(parse_size("20mb").unwrap(), 20 * MB);
        assert_eq!(parse_size(" 20 MB ").unwrap(), 20 * MB);
        assert_eq!(parse_size("500k").unwrap(), 500 * KB);
        assert_eq!(parse_size("1.5gb").unwrap(), (1.5 * GB as f64) as u64);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("discord").unwrap(), 20 * MB);
        assert!(parse_size("twenty").is_err());
        assert!(parse_size("20tb").is_err());
        assert!(parse_size("0").is_err());
    }

    #[test]
    fn whatsapp_media_is_smaller_than_documents() {
        let w = preset("whatsapp").unwrap();
        assert_eq!(w.limit_for(Path::new("clip.MP4")), 16 * MB);
        assert_eq!(w.limit_for(Path::new("photo.jpg")), 16 * MB);
        assert_eq!(w.limit_for(Path::new("notes.pdf")), 2 * GB);
        assert_eq!(w.limit_for(Path::new("folder")), 2 * GB);
        let d = preset("discord").unwrap();
        assert_eq!(d.limit_for(Path::new("clip.mp4")), 20 * MB);
    }

    #[test]
    fn human_readable() {
        assert_eq!(human(48 * MB + MB / 5), "48.2 MB");
        assert_eq!(human(512), "512 B");
    }

    #[test]
    fn a_budget_passes_on_what_a_file_leaves() {
        let mut budget = Budget::new(100, 4);
        assert_eq!(budget.share(), 25);
        budget.take(10);
        assert_eq!(budget.share(), 30);
        budget.take(0);
        assert_eq!(budget.share(), 45);
        budget.take(45);
        budget.take(200);
        assert_eq!(budget.share(), 0);
        // Only email counts a message's files together.
        let shared: Vec<_> = PRESETS.iter().filter(|p| p.shared).map(|p| p.id).collect();
        assert_eq!(shared, ["email"]);
    }
}
