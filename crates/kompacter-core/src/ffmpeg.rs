//! Runs ffmpeg/ffprobe as child processes, with progress and cancel support.
//! ffmpeg only runs while a job is active, so the app idles at near-zero CPU.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};

const MAX_STDERR_BYTES: u64 = 64 * 1024;
/// How often a running ffmpeg is checked for having exited or being cancelled.
const POLL: Duration = Duration::from_millis(50);

/// The start of what ffmpeg logged, and whether more was cut off.
type Log = (Vec<u8>, bool);

#[derive(Debug, Clone)]
pub struct Ffmpeg {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Default for Ffmpeg {
    /// Uses `KOMPACTER_FFMPEG` / `KOMPACTER_FFPROBE` if set, otherwise whatever is on PATH.
    /// The desktop app will point these at its bundled sidecar binaries.
    fn default() -> Self {
        let pick = |var: &str, fallback: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .unwrap_or_else(|| fallback.into())
        };
        Ffmpeg {
            ffmpeg: pick("KOMPACTER_FFMPEG", "ffmpeg"),
            ffprobe: pick("KOMPACTER_FFPROBE", "ffprobe"),
        }
    }
}

/// A quiet child process: on Windows no console window pops up, and it runs at
/// below-normal priority so games and the rest of the PC stay smooth while it works.
pub(crate) fn command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    cmd
}

/// Progress callback: receives 0.0..=1.0.
pub type Progress<'a> = &'a mut dyn FnMut(f32);

impl Ffmpeg {
    /// ffprobe as JSON. `Ok(None)` means ffprobe ran but couldn't read the file (not media).
    pub fn probe_json(&self, path: &Path) -> Result<Option<Value>> {
        let out = command(&self.ffprobe)
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .map_err(|_| Error::FfmpegMissing(self.ffprobe.display().to_string()))?;
        if !out.status.success() {
            return Ok(None);
        }
        serde_json::from_slice(&out.stdout)
            .map(Some)
            .map_err(|e| Error::Probe {
                path: path.into(),
                reason: e.to_string(),
            })
    }

    /// Run ffmpeg with `args`. `duration` (seconds of output) turns ffmpeg's progress
    /// output into a 0..1 fraction. Cancellation also works while ffmpeg is silent.
    pub fn run(
        &self,
        args: &[OsString],
        duration: f64,
        progress: Progress,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let (mut child, log) = self.spawn(&["-progress", "pipe:1"], args)?;
        let stdout = child.stdout.take().expect("stdout piped");
        // Keep control of the child while the caller blocks reading progress.
        let status = std::thread::scope(|scope| {
            let monitor = scope.spawn(move || loop {
                let error = if cancel.load(Ordering::Relaxed) {
                    Error::Cancelled
                } else {
                    match child.try_wait() {
                        Ok(Some(status)) => return Ok(status),
                        Ok(None) => {
                            std::thread::park_timeout(POLL);
                            continue;
                        }
                        Err(error) => error.into(),
                    }
                };
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            });

            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(us) = line.strip_prefix("out_time_us=") {
                    if let (Ok(us), true) = (us.trim().parse::<f64>(), duration > 0.0) {
                        progress((us / 1e6 / duration).clamp(0.0, 1.0) as f32);
                    }
                } else if line == "progress=end" {
                    progress(1.0);
                }
            }
            monitor.thread().unpark();
            monitor.join().expect("ffmpeg monitor panicked")
        });

        let log = log.join().unwrap_or_default();
        let status = status?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if !status.success() {
            return Err(failure(status, log));
        }
        Ok(())
    }

    /// Run ffmpeg with `args` and hand its standard output to `read` on this thread (raw
    /// frames, say). ffmpeg is killed when `cancel` is set or when `read` returns before
    /// the output has ended, and it is always reaped. When ffmpeg fails by itself, its log
    /// is the error, whatever `read` made of the cut-short output.
    pub(crate) fn stream<T>(
        &self,
        args: &[OsString],
        cancel: &AtomicBool,
        read: impl FnOnce(&mut Output) -> Result<T>,
    ) -> Result<T> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let (mut child, log) = self.spawn(&[], args)?;
        let output = Output {
            pipe: child.stdout.take().expect("stdout piped"),
            ended: false,
        };
        let abandoned = AtomicBool::new(false);
        let (result, exit) = std::thread::scope(|scope| {
            // Owns the child, so cancelling also interrupts a read blocked on the pipe.
            // Says whether it had to kill ffmpeg.
            let monitor = scope.spawn(|| loop {
                if cancel.load(Ordering::Relaxed) || abandoned.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    return child.wait().map(|status| (status, true));
                }
                match child.try_wait() {
                    Ok(Some(status)) => return Ok((status, false)),
                    Ok(None) => std::thread::park_timeout(POLL),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(error);
                    }
                }
            });
            // Owned here, so the pipe closes even if `read` panics and ffmpeg can't block.
            let mut output = output;
            let result = read(&mut output);
            abandoned.store(!output.ended, Ordering::Relaxed);
            drop(output);
            monitor.thread().unpark();
            (result, monitor.join().expect("ffmpeg monitor panicked"))
        });

        let log = log.join().unwrap_or_default();
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let (status, killed) = exit?;
        if !killed && !status.success() {
            return Err(failure(status, log));
        }
        result
    }

    /// ffmpeg with the usual quiet flags, `extra` and `args`, its stdout piped. Its stderr is
    /// drained on a thread so a full pipe can't block it; broken inputs can log an error
    /// for every frame, so only the first part of the diagnostics is kept.
    fn spawn(&self, extra: &[&str], args: &[OsString]) -> Result<(Child, JoinHandle<Log>)> {
        let mut child = command(&self.ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-y",
                "-loglevel",
                "error",
                "-nostats",
            ])
            .args(extra)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Error::FfmpegMissing(self.ffmpeg.display().to_string()))?;
        let mut stderr = child.stderr.take().expect("stderr piped");
        let log = std::thread::spawn(move || {
            let mut prefix = Vec::new();
            let _ = stderr
                .by_ref()
                .take(MAX_STDERR_BYTES)
                .read_to_end(&mut prefix);
            let truncated = io::copy(&mut stderr, &mut io::sink()).is_ok_and(|n| n > 0);
            (prefix, truncated)
        });
        Ok((child, log))
    }
}

/// A failed ffmpeg's error: what it logged, or its exit status when it logged nothing.
fn failure(status: ExitStatus, (log, truncated): Log) -> Error {
    let log = String::from_utf8_lossy(&log);
    let mut msg = if log.trim().is_empty() {
        status.to_string()
    } else {
        log.trim().to_owned()
    };
    if truncated {
        msg.push_str("\n[FFmpeg log truncated]");
    }
    Error::Ffmpeg(msg)
}

/// ffmpeg's standard output while `Ffmpeg::stream` reads it. Notes when it has ended.
pub(crate) struct Output {
    pipe: ChildStdout,
    ended: bool,
}

impl Read for Output {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.pipe.read(buf)?;
        self.ended |= n == 0 && !buf.is_empty();
        Ok(n)
    }
}

/// Small helper to build argument lists without `.into()` noise.
/// Whether `ffmpeg -encoders` lists `name` (lines like ` V....D libwebp   libwebp WebP`).
pub(crate) fn has_encoder(ff: &Ffmpeg, name: &str) -> bool {
    command(&ff.ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| {
            o.status.success() && lists_encoder(&String::from_utf8_lossy(&o.stdout), name)
        })
}

fn lists_encoder(list: &str, name: &str) -> bool {
    list.lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .any(|n| n == name)
}

pub(crate) fn args<I, S>(items: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    items.into_iter().map(Into::into).collect()
}

/// Maps a sub-step's 0..1 progress into a slice of the overall bar.
pub(crate) fn scaled(progress: Progress<'_>, from: f32, to: f32) -> impl FnMut(f32) + '_ {
    move |p| progress(from + (to - from) * p)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn ffmpeg() -> Option<Ffmpeg> {
        let ff = Ffmpeg::default();
        command(&ff.ffmpeg)
            .arg("-version")
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
            .then_some(ff)
    }

    /// 64×64 RGBA test frames at 10 per second, `seconds` of them; `-re` makes them in
    /// real time, so ten seconds never end by themselves during a test.
    fn frames(seconds: u32, realtime: bool) -> Vec<OsString> {
        let mut a = if realtime { args(["-re"]) } else { Vec::new() };
        a.extend(args(["-f", "lavfi", "-i"]));
        a.push(format!("testsrc2=size=64x64:rate=10:duration={seconds}").into());
        a.extend(args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]));
        a
    }

    #[test]
    fn stream_reads_to_the_end() {
        let Some(ff) = ffmpeg() else { return };
        let bytes = ff
            .stream(&frames(1, false), &AtomicBool::new(false), |out| {
                let mut all = Vec::new();
                out.read_to_end(&mut all)?;
                Ok(all.len())
            })
            .unwrap();
        assert_eq!(bytes, 10 * 64 * 64 * 4);
    }

    #[test]
    fn stream_stops_ffmpeg_when_the_reader_gives_up() {
        let Some(ff) = ffmpeg() else { return };
        let started = Instant::now();
        let result: Result<()> = ff.stream(&frames(10, true), &AtomicBool::new(false), |out| {
            out.read_exact(&mut [0; 64 * 64 * 4])?;
            Err(Error::Unsupported("enough".into()))
        });
        // The reader's error, not ffmpeg dying from the kill, and no waiting for the end.
        assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn stream_cancel_interrupts_a_blocked_read() {
        let Some(ff) = ffmpeg() else { return };
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(500));
                cancel.store(true, Ordering::Relaxed);
            });
            let started = Instant::now();
            // Blocks on the pipe until ffmpeg is killed.
            let result = ff.stream(&frames(10, true), &cancel, |out| {
                Ok(out.read_to_end(&mut Vec::new())?)
            });
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
            assert!(started.elapsed() < Duration::from_secs(5));
        });
    }

    #[test]
    fn stream_reports_ffmpeg_failing_over_what_the_reader_made_of_it() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let mut a = args(["-i"]);
        a.push(dir.path().join("missing.mp4").into());
        a.extend(args(["-f", "rawvideo", "pipe:1"]));
        let result: Result<()> = ff.stream(&a, &AtomicBool::new(false), |out| {
            out.read_to_end(&mut Vec::new())?;
            Err(Error::Unsupported("no frames".into()))
        });
        assert!(matches!(result, Err(Error::Ffmpeg(_))), "{result:?}");
    }

    #[test]
    fn finds_an_encoder_in_the_list() {
        let list = "Encoders:\n V..... = Video\n ------\n V....D libwebp   libwebp WebP image\n V....D mjpeg  MJPEG\n";
        assert!(super::lists_encoder(list, "libwebp"));
        assert!(super::lists_encoder(list, "mjpeg"));
        assert!(!super::lists_encoder(
            "Encoders:\n V....D mjpeg  MJPEG\n",
            "libwebp"
        ));
    }
}
