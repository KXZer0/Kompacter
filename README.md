<p align="center"><img src="docs/media/banner.gif" alt="Kompacter: the press squeezes the blob" width="100%"></p>

<h1 align="center">Kompacter</h1>

<p align="center"><b>Compress any file, any time. With better quality and more for those apps. All local.</b></p>

<p align="center">
  <a href="https://github.com/KXZer0/Kompacter/releases"><img alt="Latest version" src="https://img.shields.io/github/v/release/KXZer0/Kompacter?include_prereleases&sort=date&label=version&color=blue"></a>
  <a href="https://github.com/KXZer0/Kompacter/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/KXZer0/Kompacter/total?label=downloads&color=brightgreen"></a>
  <a href="https://github.com/KXZer0/Kompacter/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/KXZer0/Kompacter?label=stars&logo=github&color=yellow"></a>
  <a href="https://github.com/KXZer0/Kompacter/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/KXZer0/Kompacter/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="License: AGPL-3.0" src="https://img.shields.io/github/license/KXZer0/Kompacter?color=orange"></a>
  <img alt="Windows, Linux and macOS" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey">
</p>

<p align="center">
  <a href="https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-windows-setup.exe"><img alt="Download for Windows 11" src="https://img.shields.io/badge/Download_for_Windows_11-0078D4?style=for-the-badge&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCI%2BPHBhdGggZmlsbD0iI2ZmZiIgZD0iTTAgMGgxMS40djExLjRIMHptMTIuNiAwSDI0djExLjRIMTIuNnpNMCAxMi42aDExLjRWMjRIMHptMTIuNiAwSDI0VjI0SDEyLjZ6Ii8%2BPC9zdmc%2B"></a>
  <a href="https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-installer-macos-arm64.dmg"><img alt="Download for macOS" src="https://img.shields.io/badge/Download_for_macOS-000000?style=for-the-badge&logo=apple&logoColor=white"></a>
  <a href="https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-linux-x86_64.AppImage"><img alt="Download for Linux" src="https://img.shields.io/badge/Download_for_Linux-FCC624?style=for-the-badge&logo=linux&logoColor=black"></a>
  <br>
  <a href="https://github.com/KXZer0/Kompacter/releases"><img alt="All downloads and older versions" src="https://img.shields.io/badge/All_downloads-24292F?style=for-the-badge&logo=github&logoColor=white"></a>
</p>

<p align="center">
  <a href="#download">Download</a> ·
  <a href="#see-it">See it</a> ·
  <a href="#features">Features</a> ·
  <a href="#try-the-engine">Command line</a> ·
  <a href="#run-the-app-from-source">Build from source</a> ·
  <a href="https://github.com/KXZer0/Kompacter/issues">Report a problem</a>
</p>

Copy a file that's too big for Discord (or email, or any app with an upload limit), and Kompacter shrinks it to fit, puts it back on your clipboard, and you paste. Videos, audio, images, documents, 3D models, whole folders. Nothing is uploaded anywhere: every byte stays on your computer. Runs on Windows, Linux and macOS.

> Status: early development. One app and one compression engine on Windows, Linux and macOS. Windows draws with Skia on the CPU by default, or on the GPU (Direct3D 12) with the GPU drawing setting; Linux and macOS draw with FemtoVG (OpenGL) or the software renderer. Media jobs run in FFmpeg, with hardware encoding on supported GPUs. The automatic features work on all three, within what each system allows (see the table under Features).

> [!WARNING]
> **Linux and macOS are untested on real machines.** Both versions build and pass the automated tests on every change (CI on Ubuntu and macOS), but nobody has used them day to day yet: expect rough edges, especially in the automatic features. Windows is the tested version. Please [report what you find](https://github.com/KXZer0/Kompacter/issues), and if you use Linux or a Mac and would like to help maintain those versions, say so in an issue.

## Download

| System | Download | Notes |
|---|---|---|
| Windows 10/11 | **[Download for Windows](https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-windows-setup.exe)** | No admin rights needed; ffmpeg is included. Updates itself (asks first). |
| macOS 26 or later (Apple silicon) | **[Download for Mac](https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-installer-macos-arm64.dmg)** | Open it and drag Kompacter to Applications; ffmpeg is included. No Intel build. |
| Linux (x86-64) | **[Download for Linux](https://github.com/KXZer0/Kompacter/releases/latest/download/Kompacter-linux-x86_64.AppImage)** (AppImage) | ffmpeg is included. `chmod +x` it and run it. Updates itself (asks first). Needs glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36 or newer) and the usual desktop OpenGL/Wayland/X11 libraries. |

Each link always gets the newest version. Older versions, and each file's SHA-256 checksum, are on [Releases](https://github.com/KXZer0/Kompacter/releases).

Until the macOS builds are notarized, macOS blocks the first start: right-click Kompacter in Applications → **Open** → **Open** (or run `xattr -dr com.apple.quarantine /Applications/Kompacter.app`).

## See it

**Drop a file, press Compress, paste.** It picks the resolution and bitrate that fit, and the result is already on your clipboard.

<p align="center"><img src="docs/media/compress.gif" alt="Dragging a 61 MB video onto Kompacter and compressing it under Discord's 20 MB limit" width="720"></p>

**Trim first.** Drag the handles and the size and quality update as you go; keep quality, fit the limit, or make a GIF.

<p align="center"><img src="docs/media/trim.gif" alt="Trimming a clip in Kompacter's trimmer, then compressing the selection" width="720"></p>

**Whole folders.** Every video, photo and document inside is shrunk on its own (the limit is shared out by size), then it's zipped. You see before → after for each file first.

<p align="center"><img src="docs/media/folder.gif" alt="Dropping a folder of clips and photos: each file shows its before and after size, then it's compressed and zipped" width="720"></p>

**Settings.** Pick the limit (Discord, Nitro, email, custom), the look, where results go, a compression preference (Compatibility, Balanced or Quality) with optional per-format overrides, and what Kompacter may do on its own. Hover a feature to see it in action.

<p align="center"><img src="docs/media/settings.gif" alt="Kompacter's Settings: choosing a target size and hovering the automatic features to preview them" width="720"></p>

**Where it lives.** On Windows it sits in the tray above the clock. On Linux it opens right beside the tray icon. On macOS it opens right above its Dock icon, and you can drop files on that icon.

<p align="center"><img src="docs/media/linux.gif" alt="Linux: clicking Kompacter's tray icon in the top bar opens the panel right below it" width="720"></p>

<p align="center"><img src="docs/media/macos.gif" alt="macOS: clicking Kompacter's Dock icon opens the panel right above it" width="720"></p>

## Why

- **Web compressors** upload your files to someone else's server, and you still have to download and re-attach the result.
- **Existing desktop tools** handle one file type (usually video) or one OS.
- **Kompacter** handles everything, runs locally with your GPU on Windows, Linux and macOS, and is built for "share this clip right now".

## Features

- Fits files under a target size: Discord 20 / 50 / 500 MB, Slack 1 GB, WhatsApp 2 GB, Telegram 2 GB, Signal 100 MB, email 25 MB, or custom.
- **Compression preference:** Compatibility (H.264, MP3, JPEG, Zip: plays everywhere, fastest), Balanced (the default: the most detail that still plays almost everywhere, H.264 with MP3 or Opus and pictures in their best fitting format), or Quality (AV1, Opus, WebP and 7z with slower encoder settings: the most detail per MB, for newer devices). GPU encoding and GPU drawing are separate switches. Any output format can be pinned instead of left on Automatic.
- **Trim + compress** with live size and quality estimates while you drag the handles.
- Videos are checked after encoding, so a result always plays and is always under the limit. A video that already fits is left untouched; one in a container chat apps dislike (MOV, MKV, WebM) is repackaged to MP4 without re-encoding.
- Pictures keep their colour profile (Display P3 screenshots, phone photos), their orientation and their transparency. HDR pictures and videos (phone HLG, HDR10) are tone-mapped to ordinary colours on every platform, with zimg where ffmpeg has it and the same curve from a colour table where it doesn't (Homebrew's ffmpeg on macOS). iPhone HEIC and AVIF photos become JPEGs (or WebP with the Quality preference) that fit.
- Animated GIFs stay GIFs, and animated PNG and WebP become GIFs, so they autoplay in every chat app.
- Folders: shrinks every video, picture, document and model inside, then zips (several zips that each fit, if one can't).
- Documents (PDF, Word, PowerPoint, Excel, EPUB, CBZ) and 3D models (glTF/GLB) stay documents and models: only the pictures and textures inside are shrunk.
- ZIP, 7z and RAR files are opened up to three levels deep. RAR contents are repacked as ZIP or 7z. PNG textures in projects keep their names, pixel data and format.
- Archives and other single files that still exceed the limit can be split into up to ten numbered volumes. Keep all volumes together and extract starting with `.001` in 7-Zip.
- Logs, CSVs and other text: a 7z when a zip isn't small enough.
- Short clips as **GIFs** that fit.
- Results go to Kompacter's folder, next to the original, a folder you pick, or replace the original (which goes to the Recycle Bin or Trash).
- Lives in the tray (Windows, Linux) or the Dock (macOS: click the icon to open the panel above it, drop files on it). Open it by dropping a file, choosing one, pasting, or from the file manager.
- Works on its own if you want: a hotkey quick bar, a paste guard for chat apps, a notice when you copy a file that's too big, shrinking new clips in your clip folders, and starting with the system (per-system details in the table below).
- Updates itself, after asking: an "Update available" screen (✕ to skip) or the Update button in Settings. Each download is checked against GitHub's SHA-256 first, and a short "What's new" follows. Pre-releases only if you opt in. Checking can be switched off.
- No admin rights needed. No account. No network access except update checks.

| | Windows | Linux | macOS |
|---|---|---|---|
| Drop, choose or paste files; compress; copy the result to the clipboard | ✓ | ✓ | ✓ |
| Tray or Dock app, single instance | ✓ Tray | ✓ Tray (when the desktop has one) | ✓ Dock icon |
| Open files from the file manager | Right-click **Kompact** in Explorer | "Open with" / launcher | Finder "Open with" / Dock |
| Shrink new clips in watched clip folders (Medal, Game Bar, ShadowPlay, OBS…) | ✓ | ✓ | ✓ |
| Replace the original (to the Recycle Bin / Trash) | ✓ | ✓ | ✓ |
| Hotkey quick bar (Ctrl+Alt+K; ⌃⌥K on macOS) for what you copied | ✓ | ✓ on desktops with the global-shortcuts portal (GNOME 48+, KDE) | ✓ |
| Paste guard: a too-big paste into Discord, Slack, WhatsApp, Telegram or Signal is shrunk to that app's limit | ✓ | — (not allowed on Wayland) | ✓ (needs Accessibility permission) |
| Notice when a too-big file is copied | ✓ | ✓ (Wayland on KDE, Sway and other wlroots desktops; not GNOME) | ✓ |
| Start with the system | ✓ | ✓ (XDG autostart) | ✓ (Open at login) |
| Updates | Asks, then installs and restarts | Asks, then replaces itself | Asks, then replaces itself (from Applications) |

## Repository layout

```
crates/
  kompacter-core/   compression engine (Rust library): probe, plan, video/audio/image/folder jobs
    tests/          engine tests (run by `cargo test`, not part of the app)
  kompacter-cli/    `kompacter` command-line tool on top of the engine
apps/
  kompacter/        desktop app: Slint UI (frontend/*.slint) + Rust logic
                    src/app/       flow, settings, trimmer, updates (shared by every OS)
                    src/platform/  windows/, linux/, macos.rs: clipboard, tray, trash, activation
packaging/
  windows/          NSIS installer
  linux/            AppImage, .deb and portable tarball
  macos/            .app bundle, DMG, signing and notarization
docs/
  ARCHITECTURE.md   how the pieces fit together
  ROADMAP.md        phases, hooks/triggers plan, open decisions
  RELEASING.md      how releases are built, signed and published
  TESTING.md        what is tested and how
tools/media/        scripts that record the README demos from the real app
```

## Try the engine

Needs Rust and ffmpeg on your PATH (or set `KOMPACTER_FFMPEG` / `KOMPACTER_FFPROBE`).

```bash
cargo build --release
./target/release/kompacter compress clip.mp4 --target discord
./target/release/kompacter compress clip.mp4 --target 20mb --start 12 --end 40
./target/release/kompacter compress clip.mp4 --start 12 --end 40 --keep-quality
./target/release/kompacter estimate clip.mp4 --target 20mb --start 0 --end 30
./target/release/kompacter compress ./photos --target 25mb
```

`estimate` prints the resolution, bitrate and quality badge the trimmer UI will show, without encoding anything.

## Run the app from source

```bash
cargo run -p kompacter
```

Building from source requires CMake 3.17+ for the bundled RAR reader. Linux also needs the fontconfig headers (`sudo apt install cmake libfontconfig-dev` on Debian/Ubuntu). At runtime the app needs ffmpeg plus the usual desktop libraries (OpenGL/EGL, libxkbcommon and libxkbcommon-x11, Wayland client). macOS needs the Xcode command-line tools and `brew install cmake ffmpeg`.

## License

Copyright (C) 2026 LS. Kompacter is free software under the [GNU Affero General Public License, version 3](LICENSE) (AGPL-3.0). Kompacter calls ffmpeg as a separate program; ffmpeg has its own LGPL/GPL license.

GIFs are made with [gifski](https://gif.ski) (AGPL-3.0-or-later) and its libimagequant (GPL-3.0-or-later), built into Kompacter. JPEGs and WebPs are encoded in Kompacter with [zenjpeg](https://github.com/imazen/zenjpeg) and [zenwebp](https://github.com/imazen/zenwebp) (AGPL-3.0-only, or a commercial license), so every platform makes the same pictures whatever its ffmpeg was built with. On macOS the app uses the [mimalloc](https://github.com/microsoft/mimalloc) allocator (MIT).

The window is drawn with [Slint](https://slint.dev), used under its royalty-free license.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg)](https://slint.dev)
