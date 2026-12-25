# Finishing v1

A handoff for whoever picks this up next, person or Claude session. Written 25 December 2026.
The plan and its reasons are in [ROADMAP.md](ROADMAP.md); this page says what is left, where
to start, and how to tell each part is finished.

**v1 ships when this is true: put in anything, pick a limit, and what comes out is under it,
or Kompacter says plainly why it can't be.** No new features until then.

## Where things stand

- The newest stable release is v0.1.8, and the newest pre-release is v0.1.9-beta.2.
- [Pull request #42](https://github.com/KXZer0/Kompacter/pull/42) holds the latest work: the
  panel fits any Windows shell, several files at once are fixed, and "Make smaller anyway" is
  new. Merge it before starting on anything below.
- The new panel edge has been seen working on Linux only. For Windows and macOS it compiles,
  but nobody has looked at it on a real machine, and that includes WaC OS.

## What only the owner can do

1. **Merge #42, then tag a pre-release** (`v0.1.9-beta.3`, say) so testers can get it. The
   steps are in [RELEASING.md](RELEASING.md).
2. **Go through [TESTING.md](TESTING.md) on real machines**: Windows 10, Windows 11, WaC OS or
   another replacement shell, a Mac, and Linux on both Wayland and X11. Start with "The
   panel's edge" and "Opening files", which cover what changed last. Write down what fails.
3. **Get the signing accounts**, as approval can take a while:
   - Windows: apply to [SignPath Foundation](https://signpath.org), free for open source, or
     pay for Azure Trusted Signing (about $10 a month).
   - macOS: join the Apple Developer Program, then add the five secrets listed in
     RELEASING.md. The release workflow already signs and notarizes once they exist.
4. **Find people with AMD, Intel or older NVIDIA graphics** to try GPU encoding. Only an
   RTX 4070 SUPER has been checked.
5. **Decide the two questions** at the end of this page.

## What a coding session can do

In this order. Each one can be its own pull request.

### 1. Prove every kind of file fits

A first pass was run on Linux with the command-line tool on 25 December: 19 files, each
against 60% of its size, 12% of its size, and 20 KB. That is 57 runs.

| Result | Runs |
|---|---|
| Under the limit, and the file opens | 36 |
| No file made; the tool gave a reason | 19 |
| A file made that is still over the limit, and said to be | 2 |

Nothing was over the limit without saying so, and none of the 36 failed to open. What to look
at:

| File | What happened | Where |
|---|---|---|
| Photo, 3000 × 2250, to 20 KB | Gives up. The smallest try is a quarter of the size at quality 25. A 1600 × 1200 picture does fit. | `SCALES` and `JPEG_LAST_FLOOR` in `crates/kompacter-core/src/jobs/image.rs` |
| PDF and Word file full of photos, to 20 KB | Give up. Pictures inside never go below 800 px. | `STEPS` in `crates/kompacter-core/src/jobs/docs.rs` |
| PDF with only text, to 60% | Can't shrink, as there are no pictures in it. | Fine if the reason is clear |
| MP3, 60 s, to 12% | Stops below 24 kbps. The message says "watchable quality" about a sound. | `plan_audio_kbps` in `plan.rs`, `TooLong` in `error.rs` |
| Folder and zip, to 20 KB | Work for 1.5 to 2.5 minutes, then hand over a 7z that is still far too big. | Say so before starting |

The files were made for the test, so real ones still need a run: phone photos (HEIC too),
screen recordings, scanned PDFs, PowerPoint and Excel files, RAR archives.

**Done when** the table is an automated test next to `crates/kompacter-core/tests/end_to_end.rs`,
and every run ends under the limit, in parts that each are, or with a reason a non-technical
person understands.

### 2. Keep big photos big

Every photo is scaled to 4096 px on its long side first, even when the limit has room: a 50 MP
photo of 6.6 MB comes out at 2 MB under a much larger limit. Start at `MAX_SIDE` in
`jobs/image.rs`. A 50 MP picture is about 150 MB in memory before any encoding, and
compressing one peaks at 200 to 280 MB today, so measure that too.

**Done when** a 50 MP photo keeps its full size whenever it fits that way, and four in a row
don't use more memory than one.

### 3. Memory on macOS

The hidden app keeps growing during the memory test, a little less each round:

| Hidden, average per round | 1 | 2 | 3 | 4 |
|---|---|---|---|---|
| macOS, from 25.8 MB at the start (#42) | 40.8 | 45.3 | 49.5 | 52.0 |
| Windows, CPU drawing, from 6.9 MB (main, 22 December) | 10.9 | 11.8 | 11.8 | 11.7 |

**A place to start:** opening and hiding the panel ten times, with no file at all, takes
Kompacter's own (Rust) memory from 1.3 to about 3.5 MB on macOS. On Linux and Windows it stays
at about 1 MB. So part of it comes from showing the panel, not from compressing. The rest is
mostly system memory (`MALLOC_SMALL`, 22 MB) and graphics memory (`IOAccelerator`, 15 MB). The
test is `apps/kompacter/src/app/selftest.rs`; run it with more rounds on a Mac to see whether
the growth stops.

**Done when** the cause is known, and memory levels off or the leak is fixed.

### 4. Sign the Windows build

Not set up at all yet. Once the owner has an account, add signing to the `windows` job in
`.github/workflows/release.yml`, for both `Kompacter.exe` and the installer, before the
checksum step.

**Done when** the installer from a draft release shows the publisher's name in Windows.

### 5. Fix what the real-machine testing finds

### 6. Dependency update #41

It fails its tests on Linux, Windows and macOS. The Linux log shows
`webp_keeps_transparency_and_stops_when_cancelled` failing with "no alpha chunk", most likely
from `zenwebp` 0.4.6 → 0.5.0. Check whether transparent pictures still come out transparent
before touching the test. The other updates in it can go in without that one.

## Releasing v1

1. Everything above is done or knowingly put off.
2. Add a `"1.0.0"` entry to `apps/kompacter/src/app/news.rs`. The only one there is for 0.0.7,
   so newer versions show no "What's new" screen.
3. In `README.md`, take out "Status: early development", the warning that Linux and macOS are
   untested, and the steps for getting past the macOS block, once each stops being true.
4. The owner tags `v1.0.0`, checks the draft release, and publishes it.
5. After that: winget, then Flathub (see RELEASING.md).

"Convert to…" and anything else new comes after v1. The plan for it is in ROADMAP.md.

## Rules that will trip you up

- **Commits must be authored by the account that opens the pull request, with no
  `Co-authored-by:` line.** The "Commit authors" check fails otherwise. Claude Code adds that
  line and its own name by default.
- **Update Rust first** (`rustup update stable`). CI always uses the newest stable version,
  and a new one can bring new lint errors: 1.101 failed three jobs on #42 over one old line.
- **Run every check before pushing, and push once.** Each push to an open pull request starts
  about two hours of CI:

  ```
  cargo fmt --all --check
  cargo clippy --locked --workspace --all-targets -- -D warnings
  cargo test --locked --workspace
  ```

- **Only the owner tags and publishes releases.**

## Questions for the owner

1. **How small is unreasonable?** Should a large photo always reach something like 20 KB, even
   if it looks bad, or is "can't go that small" the right answer? This decides how far item 1
   goes.
2. **Can v1 ship without Windows signing** if approval is slow? People would see an "unknown
   publisher" warning, as they do today.
