# Architecture

```
 ┌──────────────── tray app (apps/kompacter) ─────────────────────┐
 │  UI: Slint (frontend/*.slint)                                   │
 │        ▲ properties (progress, estimates)  │ callbacks          │
 │        │                                   ▼                    │
 │  Rust: src/app (state, jobs, settings)                          │
 │        src/frontend (Slint bindings, motion) · src/platform    │
 └────────────────────────────┬────────────────────────────────────┘
                              │ calls (worker threads)
                     ┌────────▼─────────┐        ┌──────────────┐
                     │  kompacter-core  │──runs──▶ ffmpeg/ffprobe│
                     └────────▲─────────┘        └──────────────┘
                              │ calls
                     ┌────────┴─────────┐
                     │  kompacter-cli   │
                     └──────────────────┘
```

## apps/kompacter

- One tray process and one flyout, with FFmpeg as a child process for media jobs.
- The Windows UI uses Skia raster and keeps its translucent fold and shadow.
  Linux and macOS use FemtoVG/OpenGL. The macOS app uses an opaque frame.
- The blob body, its gloss and the press heads use pre-drawn images
  (`tools/art.py` makes `frontend/*.png`).
- Mascot colors (`src/app/mascot.rs`): Kompacter's blue and Discord's blurple blobs are
  pre-drawn, and each style shows its own unless another is picked. The other colors share
  one mask and one tone image, loaded only while a tinted blob shows. The accents and the
  press's effects follow the mascot; with the style's own, the style keeps its own accents.
  The tray icon follows it too: a tinted color recolors the blob in Kompacter's tray art
  (`src/app/tray_art.rs`); the macOS Dock keeps the style's blob.
- UI files: `frontend/app.slint` (window, screens), `frontend/settings.slint` (Settings screen and the
  `Prefs` global it reads and calls), `frontend/stage.slint` (blob, press, and `Squeeze`, the
  compressing stage), `frontend/theme.slint`
  (colors, buttons, dropdown, switch), `frontend/demo.slint` (the small looping scenes that show
  the three automatic features, in the first-run steps and Settings' hover previews).
- `frontend/icons.slint` stores the chat app logos as SVG paths. `AppLogo` in
  `frontend/theme.slint` applies their colours.
- `src/app/mod.rs` coordinates startup, application state, and event routing.
  `src/app/flow.rs` handles file ingestion and compression, `src/app/batch.rs` several files
  at once, `src/app/demo.rs` the dev builds' sample screens, `src/app/trim.rs` handles the
  trimmer and live estimates, and `src/app/quick.rs` and `src/app/watch.rs` handle the quick bar
  and background watches. `src/frontend/motion.rs` owns flyout and stage animation.
- Compressing: the press closes with the progress (a spring carries it between updates,
  with a push every 1.5 s), stepping on a 30 Hz timer only while the panel is open. When the
  job worked, Rust sets `finish`: the press drives on and flattens the blob, lets go, and the
  blob pops back to round; the result shows after it (`FINALE` in `flow.rs`). Without full
  effects the press just follows the progress.
- Quick bar: a 136 px view on top of the normal flow. While it shows, `set_view` turns
  Reading / Big / Busy / Done / Error into its states, so the flow code is the same.
- Paste guard: a low-level keyboard hook (only while the setting is on) sees Ctrl+V in a
  chat app: Discord, Slack, WhatsApp, Telegram or Signal, found by the program in front
  or, in a browser, by the tab's title (`platform::chat_app`). If a copied file is over *that
  app's* limit (Discord follows the user's Discord tier), it holds the paste back and opens
  the quick bar with the app's logo; while the bar is open, `App::target_bytes` is that
  app's limit. After Compress & paste, Kompacter brings the chat back and presses Ctrl+V,
  only if it really is in front.
- Updates: `src/app/update.rs` checks GitHub's release list once a day (release builds
  only; the release workflow stamps `KOMPACTER_VERSION`). Nothing is downloaded until the
  user presses Update: then the update screen takes the window (`App::updating`: no files
  come in, the view stays put, the paste guard and watchers rest) while curl downloads the
  file and it's checked against the release's SHA-256. Kompacter then quits and installs it
  (Windows: the installer, silently, `/S`, which reopens the app). Settings → General →
  "Install updates" turns the checks off.
- What's new: `src/app/news.rs` holds a few lines per version, shown once on the first start
  of a new version (`seen_version` in settings). A version with no entry shows nothing.
- `src/platform/` provides OS integration. `src/platform/windows/` holds the native Windows
  shell and audio code, with the panel's window in `flyout.rs` and the global shortcut and
  paste guard in `input.rs`. Linux has resident
  activation, StatusNotifierItem, desktop file clipboard and file-manager reveal.
  macOS uses AppKit for Finder and Dock activation and the file pasteboard.
- ffmpeg runs as a hidden child process at below-normal priority, so games stay smooth.
- Dev builds: `KOMPACTER_DEMO=big|details|trim|trim-gif|busy|done|error|settings|auto|drag|discord|quick|quick-busy|quick-done|quick-empty|guard`
  shows a screen with sample data. `KOMPACTER_OPEN=<file>` opens a file at start;
  `KOMPACTER_QUICK=<file>` opens it in the quick bar (add `KOMPACTER_GUARD=1` for the
  paste guard's bar). `KOMPACTER_DROP=<file>@<seconds>` acts out a drop at that time, and
  `KOMPACTER_DEMO_COPY=1` reports a successful copy in the isolated Linux README recorder.
  Release builds use the desktop file clipboard. `KOMPACTER_DEMO_WINDOWS=1` gives Settings
  the rows and wording Windows has and hides the panel's Linux-only Hide and Quit buttons, so
  the Linux recording matches the Windows-like desktop.
- README media: `tools/media/banner.py` draws the banner from the app's art (the same
  squash the compressing tray icon plays); `tools/media/record.py` drives an optimized dev
  build on a virtual display (Xvfb) with real clicks and saves each frame with its alpha;
  `tools/media/compose.py` puts the frames on a made-up desktop with a cursor and writes
  `docs/media/*.gif`.

### The panel's window

Something always draws the panel's corners, outline and shadow. `platform::Frame` says who,
and it's asked each time the panel opens:

| | `Floating` | `Window` |
|---|---|---|
| Who draws the edge | Kompacter: a see-through card and its shadow, on a clear window a little larger than the card | The system or shell; the window is opaque and exactly the panel |
| Windows | Explorer is the shell | Any other shell, or none |
| Linux | Wayland, or X11 with a compositor | X11 without one (clear pixels would be black) |
| macOS | Always | |

Shells, tiling managers and border tools decorate a window by its rectangle and its styles,
so both are true to what's on screen: no margin for them to trace in `Window`, and on Windows
the panel is a popup tool window in both (`flyout.rs` keeps it one, as winit sets the styles of
an application window again whenever it changes a flag). Where nothing draws an edge
(Windows 10, plain X11), `Fx.outline` gives the panel a hairline.

`KOMPACTER_FRAME=window` or `floating` overrides the choice, in release builds too.

### Several files at once

Each file gets the limit to itself, as upload limits are per file; for a limit on the whole
message (`Preset::shared`, email) the files divide it, and what a small one leaves goes to the
rest (`size::Budget`). Results with the same name are numbered, and a file that can't be read
is counted, not the end of the others.

### Files that already fit

They're copied as they are, and the main button says Copy. "Make smaller anyway"
(`Options::smaller`) fits a file under half its own size, or four fifths when half isn't
possible, and never over the limit. If neither works, the file comes back untouched.

### Keeping it light

- Hidden in the tray, nothing redraws and no timer runs (the clipboard check for "copied
  files" is the only wake-up, twice a second, and only when that setting is on).
- Whatever is on screen stays alive: the blob breathes whenever the window is open (its
  timer moves it by the real time passed, so it's the same speed on every screen), and
  stops only when the window is hidden.
- The feature demos run on `animation-tick()`, the real clock, at the display's full
  refresh rate: same speed everywhere, smoother on faster screens. They're only on screen
  briefly (first run, a hover in Settings).
- The press while compressing steps at 30 Hz: it follows the progress, moving far less
  than a pixel a step, so it looks the same, and a long compress doesn't redraw at
  144–240 Hz the whole time (that CPU goes to the encode instead).
- Blob art is drawn at 2× (sharp up to 200% scaling); the trimmer drops its preview frame
  when you leave it, updates its detail rows in place, and lets a frame finish decoding
  while a handle is dragged (instead of restarting ffmpeg on every move).

## kompacter-core

| Module | Job |
|---|---|
| `size` | Presets (Discord 20/50/500 MB, Slack 1 GB, WhatsApp 16 MB for media and 2 GB for documents, Telegram 2 GB, Signal 100 MB, email 25 MB), parsing `"20mb"`, display |
| `probe` | ffprobe → `MediaInfo` (kind, duration, streams, alpha). Skips album art. Video: pixel format, HDR (PQ / HLG transfer), rotation, and its own bitrate (the stream's, or the file's minus the audio for MKV/WebM). |
| `plan` | **Pure math**, no ffmpeg: target bitrate, resolution ladder, quality badge, trim estimates, mono under 64 kbps, audio bitrate next to a copied video. Safe to call on every UI frame. |
| `ffmpeg` | Spawns ffmpeg with `-progress pipe:1`, turns it into 0..1 progress, supports cancel. |
| `gpu` | Finds hardware encoders (H.264, H.265, AV1 on NVENC, AMF, Quick Sync, VideoToolbox) that really work, with a tiny test encode. Cached per codec. NVENC also gets spatial AQ + 20-frame lookahead (+ temporal AQ on H.264/H.265); the test encode leaves them out, and an encode that's refused with them retries once without, so older cards stay on the GPU. NVENC jobs decode on the GPU too (CUDA, frames back to system memory, so the filters and the result are unchanged), falling back to CPU decoding if the GPU refuses. |
| `hdr` | HDR → SDR: `zscale` + `tonemap` (Hable) to BT.709, run after scaling, output tagged BT.709. Whether ffmpeg has the filters is asked once (`-filters`) and cached; without them, or when a file's tags make zscale refuse, the picture is encoded as before. |
| `formats` | User-chosen output formats: video codec (H.264 most compatible, H.265 smaller, AV1 smallest), audio (Auto/MP3/Opus), images (Auto lossless-first/JPEG/WebP), archives (Zip/7z). The planner judges quality per codec. |
| `jobs::video` | Keeps compatible MP4 within the cap, then tries remuxing or copying compatible streams before encoding. Decodes and measures candidates before publication. Uses two-pass x264, x265 or SVT-AV1 for software encoding, with measured size retries and same-codec fallback when hardware encoding fails. |
| `jobs::audio` | MP3 (≥ 64 kbps) or Opus (below), mono under 64 kbps, retry on overshoot. |
| `jobs::image` | Tries the best fitting quality at each resolution, highest resolution first and capped at 4096 px. Keeps alpha in WebP and preserves supported orientation and color metadata. |
| Archives everywhere | When a zip doesn't fit but there's text or documents in it, a 7z (LZMA2) is tried before giving up. |
| `jobs::folder` | Shares the size budget across media files (and documents, models) by original size, shrinks them, zips (media stored, others deflated). If it can't fit in one zip, packs it into several zips that each fit. |
| `jobs::split` | Too long for one good file: cuts video/audio into equal parts that each fit (up to 10). |
| `jobs::archive` | Zip and 7z files: opens them (zip-slip safe, 32 GB unpack cap), shrinks what's inside like a folder, packs it again with the same layout and format. RAR and password-protected archives are packed as-is. |
| `jobs::model` | 3D models (glTF binary `.glb`, `.gltf` with embedded data): shrinks the textures (opaque → JPEG, transparent → smaller PNG), rebuilds the binary buffer, meshes untouched. Other model formats (OBJ, STL, FBX) are packed into an archive. |
| `jobs::docs` | PDFs, Office files (docx, pptx, xlsx, OpenDocument), EPUB and CBZ: shrinks the JPEGs inside, resizes PNGs (256 colors past the first step), keeps names and formats so it stays a normal document; falls back to an archive. |
| `jobs::cut` | Keep-quality trim: stream copy, no re-encode (snaps to keyframes). |
| `jobs::image` (phone formats) | HEIC/HEIF/AVIF are decoded to a lossless PNG first (ffmpeg ≥ 7.1 assembles HEIC tiles; the installer bundles a current build), then go the JPEG way. |
| `jobs::gif` | Animated GIFs that are too big stay GIFs (MP4 only if no GIF fits). Short clips (up to 30 s) as GIFs: one test encode predicts the width and frame rate that fit, then at most a few more encodes walk down until it does. HDR clips are tone-mapped (after the scale). |

Public API: `Engine::probe`, `Engine::estimate` (live numbers), `Engine::compress` (does the work).

### Key rules

- ffmpeg runs only during a job, so idle cost is close to zero.
- Results go to `<name>.kompacter.<ext>`. The Windows portable build tries a
  `Kompacted` folder next to the executable first. Other installs use the user's
  Videos or data folder. Kompacter's managed output is cleaned after seven days.
- Everything is local. The engine never touches the network.

## Known gaps

- NVENC is tested on one real card (RTX 4070 SUPER): H.264, H.265 and AV1 with AQ and lookahead, and CUDA
  decoding with its CPU fallback. AMD (AMF), Intel (Quick Sync) and the retry without AQ/lookahead on older
  NVIDIA cards are still untested on real hardware (CI has no GPU); the CPU fallback is tested.
- HDR files that tag only the transfer curve (no primaries / matrix) aren't tone-mapped: zscale refuses them, so they're encoded as before.
- A single non-media file bigger than the limit (a huge installer) can't be split into parts that open on their own.
- Keep-quality trim size is a linear estimate; exact packet-sum estimate planned.
