//! Dev builds only: a memory self-test for CI. `KOMPACTER_SELFTEST="a.mp4;b.wav;dir;c.zip"`
//! makes the app compress each file once per round, hiding and reopening the panel
//! between jobs, and measure its own memory along the way, the way a user would notice
//! it in a task manager. An entry `gif:a.mp4` makes a GIF of the clip instead. The
//! rounds go through every compression preference (so every format and archive the app
//! writes), starting and ending on Balanced. It prints one line per measurement and
//! quits with code 1 if the hidden app keeps growing from round to round (the average
//! hidden reading of the last round against the second: the first warms up caches each
//! screen fills once), or ends up more than its warm-up above where it started; 2 if a
//! job fails.
//! Runs the same on Windows, macOS and Linux, with no screen automation.
//!
//! Before the jobs it opens and hides the panel 10 times, the most common thing a user
//! does, and fails if that alone makes it grow. A hidden reading is the lowest one from
//! 5 to 15 s after hiding: what the hidden app settles to (memory that a graphics driver
//! hands back a few seconds late isn't kept).
//!
//! After the jobs it stays hidden for 20 s and checks it used (almost) no CPU: nothing
//! should run while the panel is hidden.
//!
//! `KOMPACTER_SELFTEST_MB` sets the target size (default 5), `KOMPACTER_SELFTEST_SLACK`
//! how much the hidden app may grow over its first hidden reading, in MB (default 30).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use kompacter_core::{CompressionPreference, Mode};
use slint::{Timer, TimerMode};

use super::App;
use crate::frontend::View;

/// One round of jobs per entry, with that preference: every format and archive the app
/// writes, and the first and last rounds alike, so a leak shows as growth between them.
const ROUNDS: [CompressionPreference; 4] = [
    CompressionPreference::Balanced,
    CompressionPreference::Compatibility,
    CompressionPreference::Quality,
    CompressionPreference::Balanced,
];
/// Growth allowed from the second round's average hidden reading to the last round's.
const ROUND_SLACK_MB: f64 = 8.0;
/// The same for what Rust code itself holds (the app, Slint, the engine), counted exactly:
/// a leak in our own code shows here whatever the system's caches do.
const RUST_SLACK_MB: f64 = 2.0;
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
/// Hidden readings: the lowest from `SETTLE_FROM` to `SETTLE_UNTIL` after hiding.
const SETTLE_FROM: Duration = Duration::from_secs(5);
const SETTLE_UNTIL: Duration = Duration::from_secs(15);
/// Show/hide cycles before the jobs, and how much they may add together.
const CYCLES: usize = 10;
const CYCLE_SLACK_MB: f64 = 5.0;
/// How long the hidden app is watched for CPU use at the end, and how much it may use
/// (share of one core).
const IDLE_WATCH: Duration = Duration::from_secs(20);
const IDLE_CPU_LIMIT: f64 = 0.02;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    /// Panel shown at start; settle, then hide for the baseline.
    Start,
    Baseline,
    /// A show/hide cycle with no job: shown, then hidden and settling.
    CycleShown,
    CycleHidden,
    Open,
    WaitBig,
    WaitDone,
    Hide,
    Hidden,
    /// All jobs done: hidden, measuring CPU use.
    Idle,
}

struct Job {
    path: PathBuf,
    gif: bool,
}

struct Test {
    files: Vec<Job>,
    /// Index into files × rounds.
    job: usize,
    step: Step,
    since: Instant,
    baseline: f64,
    /// The lowest reading in the current settling window, and what Rust code held then.
    low: f64,
    low_rust: f64,
    /// What Rust code held at each hidden reading, per file, in rounds.
    hidden_rust: Vec<Vec<f64>>,
    /// Hidden readings after each show/hide cycle.
    cycles: Vec<f64>,
    /// macOS, for the record: the same cycles with the window dropped on every hide (as it
    /// used to be), to show which part of the system kept memory for each new window.
    dropping: bool,
    drop_cycles: Vec<f64>,
    /// Hidden readings per file, in rounds.
    hidden: Vec<Vec<f64>>,
    peak: f64,
    failed: Option<String>,
    /// CPU seconds used when the idle watch started.
    idle_cpu: f64,
    /// Set when the hidden app used too much CPU.
    failed_idle: Option<String>,
}

pub fn start(app: &Rc<App>, list: &str) {
    let files: Vec<Job> = list
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| match s.strip_prefix("gif:") {
            Some(path) => Job {
                path: path.into(),
                gif: true,
            },
            None => Job {
                path: s.into(),
                gif: false,
            },
        })
        .collect();
    let mb = std::env::var("KOMPACTER_SELFTEST_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(5);
    {
        let mut s = app.settings.borrow_mut();
        s.preset = "custom".into();
        s.custom_bytes = mb * 1024 * 1024;
        s.auto_hide = false;
    }
    let test = Rc::new(RefCell::new(Test {
        hidden: vec![Vec::new(); files.len()],
        hidden_rust: vec![Vec::new(); files.len()],
        files,
        job: 0,
        step: Step::Start,
        since: Instant::now(),
        baseline: 0.0,
        low: f64::INFINITY,
        low_rust: 0.0,
        cycles: Vec::new(),
        dropping: false,
        drop_cycles: Vec::new(),
        peak: 0.0,
        failed: None,
        idle_cpu: 0.0,
        failed_idle: None,
    }));
    println!(
        "selftest: {} file(s), target {mb} MB",
        test.borrow().files.len()
    );
    app.show_with(false);
    let timer = Rc::new(Timer::default());
    let weak = Rc::downgrade(app);
    let keep = timer.clone();
    let busy = Rc::new(Cell::new(false));
    timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let _keep = &keep;
        let Some(app) = weak.upgrade() else { return };
        if busy.replace(true) {
            return;
        }
        tick(&app, &test);
        busy.set(false);
    });
}

fn tick(app: &Rc<App>, test: &Rc<RefCell<Test>>) {
    let mut t = test.borrow_mut();
    let waited = t.since.elapsed();
    let mem = memory_mb();
    t.peak = t.peak.max(mem);
    let next = |t: &mut Test, step: Step| {
        t.step = step;
        t.since = Instant::now();
        t.low = f64::INFINITY;
    };
    if matches!(t.step, Step::Baseline | Step::CycleHidden | Step::Hidden)
        && waited > SETTLE_FROM
        && mem < t.low
    {
        t.low = mem;
        t.low_rust = rust_mb();
    }
    let settled = waited > SETTLE_UNTIL;
    match t.step {
        Step::Start if waited > Duration::from_secs(2) => {
            println!("selftest: shown at start: {mem:.1} MB");
            app.close();
            next(&mut t, Step::Baseline);
        }
        Step::Baseline if settled => {
            t.baseline = t.low;
            println!(
                "selftest: hidden at start (baseline): {:.1} MB ({})",
                t.baseline,
                split(t.low, t.low_rust)
            );
            breakdown("at start");
            app.show_with(false);
            next(&mut t, Step::CycleShown);
        }
        Step::CycleShown if waited > Duration::from_millis(1500) => {
            app.close();
            next(&mut t, Step::CycleHidden);
        }
        Step::CycleHidden if settled => {
            let low = t.low;
            if t.dropping {
                t.drop_cycles.push(low);
            } else {
                t.cycles.push(low);
            }
            if !t.dropping && t.cycles.len() < CYCLES || t.dropping && t.drop_cycles.len() < CYCLES
            {
                app.show_with(false);
                next(&mut t, Step::CycleShown);
            } else if !t.dropping {
                println!(
                    "selftest: hidden after {CYCLES} show/hide cycles: {:.1} MB, first {:.1} MB ({})",
                    low,
                    t.cycles[0],
                    split(low, t.low_rust)
                );
                if cfg!(target_os = "macos") {
                    breakdown("before cycles that drop the window (for the record)");
                    // Slint reads this on every hide.
                    std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1");
                    t.dropping = true;
                    app.show_with(false);
                    next(&mut t, Step::CycleShown);
                } else {
                    next(&mut t, Step::Open);
                }
            } else {
                println!(
                    "selftest: hidden after {CYCLES} cycles that drop the window: {:.1} MB, first {:.1} MB ({}; for the record, not judged)",
                    low,
                    t.drop_cycles[0],
                    split(low, t.low_rust)
                );
                breakdown("after them");
                std::env::remove_var("SLINT_DESTROY_WINDOW_ON_HIDE");
                t.dropping = false;
                next(&mut t, Step::Open);
            }
        }
        Step::Open => {
            if t.job >= t.files.len() * ROUNDS.len() {
                t.idle_cpu = cpu_seconds();
                println!(
                    "selftest: all jobs done; watching the hidden app's CPU for {}s",
                    IDLE_WATCH.as_secs()
                );
                next(&mut t, Step::Idle);
                return;
            }
            let round = t.job / t.files.len();
            if t.job.is_multiple_of(t.files.len()) {
                println!("selftest: round {} · {:?}", round + 1, ROUNDS[round]);
                app.settings.borrow_mut().set_preference(ROUNDS[round]);
            }
            let job = &t.files[t.job % t.files.len()];
            let (file, gif) = (job.path.clone(), job.gif);
            let what = if gif { "GIF of " } else { "" };
            println!("selftest: job {} · {what}{}", t.job + 1, file.display());
            app.show_with(false);
            next(&mut t, Step::WaitBig);
            drop(t);
            app.open(file);
        }
        Step::WaitBig => match app.view() {
            View::Big => {
                next(&mut t, Step::WaitDone);
                let gif = t.files[t.job % t.files.len()].gif;
                let batch = !app.batch.borrow().is_empty();
                drop(t);
                if batch {
                    app.compress_batch();
                } else if gif {
                    app.compress(None, Mode::Gif, false);
                } else {
                    app.compress(None, Mode::Fit, false);
                }
            }
            View::Busy => next(&mut t, Step::WaitDone),
            View::Error => {
                t.failed = Some(format!("couldn't open: {}", app.ui().get_error_text()));
                drop(t);
                finish(test);
            }
            _ if waited > Duration::from_secs(60) => {
                t.failed = Some("the file never opened".into());
                drop(t);
                finish(test);
            }
            _ => {}
        },
        Step::WaitDone => match app.view() {
            View::Done | View::Idle if waited > Duration::from_secs(1) => {
                println!(
                    "selftest:   done, panel open: {mem:.1} MB (peak so far {:.1} MB)",
                    t.peak
                );
                next(&mut t, Step::Hide);
            }
            View::Error => {
                t.failed = Some(format!("job failed: {}", app.ui().get_error_text()));
                drop(t);
                finish(test);
            }
            _ if waited > JOB_TIMEOUT => {
                t.failed = Some("job timed out".into());
                drop(t);
                finish(test);
            }
            _ => {}
        },
        Step::Hide if waited > Duration::from_secs(2) => {
            app.close();
            next(&mut t, Step::Hidden);
        }
        Step::Idle if waited > IDLE_WATCH => {
            let used = cpu_seconds() - t.idle_cpu;
            let share = used / waited.as_secs_f64();
            println!(
                "selftest: hidden CPU use: {:.2}% of one core ({used:.2}s)",
                share * 100.0
            );
            if share > IDLE_CPU_LIMIT {
                t.failed_idle = Some(format!(
                    "the hidden app used {:.1}% of a CPU core (limit {:.0}%)",
                    share * 100.0,
                    IDLE_CPU_LIMIT * 100.0
                ));
            }
            drop(t);
            finish(test);
        }
        // Settled: after the hidden app's second clean-up too (3 s after hiding).
        Step::Hidden if settled => {
            let i = t.job % t.files.len();
            let (low, rust) = (t.low, t.low_rust);
            t.hidden[i].push(low);
            t.hidden_rust[i].push(rust);
            println!("selftest:   hidden: {low:.1} MB ({})", split(low, rust));
            t.job += 1;
            next(&mut t, Step::Open);
        }
        _ => {}
    }
}

fn finish(test: &Rc<RefCell<Test>>) {
    let t = test.borrow();
    let mut problems = Vec::new();
    if let Some(f) = &t.failed {
        println!("selftest: FAILED: {f}");
        std::process::exit(2);
    }
    let slack = std::env::var("KOMPACTER_SELFTEST_SLACK")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(30.0);
    if let Some(f) = &t.failed_idle {
        problems.push(f.clone());
    }
    if let (Some(first), Some(last)) = (t.cycles.first(), t.cycles.last()) {
        if last - first > CYCLE_SLACK_MB {
            problems.push(format!(
                "opening and hiding the panel {} times added {:.1} MB ({first:.1} → {last:.1} MB)",
                t.cycles.len(),
                last - first
            ));
        }
    }
    breakdown("at the end");
    // The average hidden reading of each round, over its jobs.
    let averages = |readings: &[Vec<f64>]| -> Vec<f64> {
        (0..ROUNDS.len())
            .filter_map(|r| {
                let all: Vec<f64> = readings.iter().filter_map(|j| j.get(r).copied()).collect();
                (!all.is_empty()).then(|| all.iter().sum::<f64>() / all.len() as f64)
            })
            .collect()
    };
    let rounds = averages(&t.hidden);
    let rust = averages(&t.hidden_rust);
    let shown: Vec<String> = rounds
        .iter()
        .zip(&rust)
        .map(|(m, r)| format!("{m:.1} (Rust {r:.1})"))
        .collect();
    println!(
        "selftest: average hidden per round: {} MB",
        shown.join(", ")
    );
    if let (Some(&second), Some(&last)) = (rounds.get(1), rounds.last()) {
        if rounds.len() > 2 && last - second > ROUND_SLACK_MB {
            problems.push(format!(
                "the hidden app kept growing: {:.1} MB more on average in the last round than in the second ({second:.1} → {last:.1} MB)",
                last - second
            ));
        }
    }
    if let (Some(&second), Some(&last)) = (rust.get(1), rust.last()) {
        if rust.len() > 2 && last - second > RUST_SLACK_MB {
            problems.push(format!(
                "the app's own objects kept growing: {:.1} MB more on average in the last round than in the second ({second:.1} → {last:.1} MB)",
                last - second
            ));
        }
    }
    if let Some(&last) = rounds.last() {
        if last - t.baseline > slack {
            problems.push(format!(
                "the hidden app ended up {:.1} MB over where it started ({:.1} → {last:.1} MB on average in the last round)",
                last - t.baseline,
                t.baseline
            ));
        }
    }
    println!(
        "selftest: baseline {:.1} MB, peak {:.1} MB, last hidden {:.1} MB",
        t.baseline,
        t.peak,
        t.hidden
            .iter()
            .filter_map(|r| r.last())
            .next_back()
            .copied()
            .unwrap_or(0.0)
    );
    if problems.is_empty() {
        println!("selftest: OK");
        std::process::exit(0);
    }
    for p in problems {
        println!("selftest: FAILED: {p}");
    }
    std::process::exit(1);
}

/// Megabytes Rust code (the app, Slint, the engine) holds right now.
fn rust_mb() -> f64 {
    crate::alloc_count::live_bytes() as f64 / (1024.0 * 1024.0)
}

/// A reading split into what Rust code holds and the rest of the process.
fn split(total: f64, rust: f64) -> String {
    format!(
        "Rust objects {rust:.1} MB, the rest {:.1} MB",
        (total - rust).max(0.0)
    )
}

/// Where the process's memory is, by the system's own accounting, so a difference
/// between the start and the end has an owner: printed at both.
fn breakdown(label: &str) {
    let lines = breakdown_lines();
    println!("selftest: memory by owner {label}:");
    if lines.is_empty() {
        println!("selftest:     (not available here)");
    }
    for line in lines {
        println!("selftest:     {line}");
    }
}

/// Linux: anonymous memory (what RssAnon counts) per mapping, grouped by its file or kind.
#[cfg(target_os = "linux")]
fn breakdown_lines() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string("/proc/self/smaps") else {
        return Vec::new();
    };
    let mut groups: Vec<(String, f64)> = Vec::new();
    let mut name = String::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let first = fields.next().unwrap_or("");
        if first.contains('-') && first.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            name = fields
                .nth(4)
                .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned())
                .unwrap_or_else(|| "[anonymous mappings]".into());
            continue;
        }
        if let Some(rest) = line.strip_prefix("Anonymous:") {
            let kb: f64 = rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .unwrap_or(0.0);
            if kb > 0.0 {
                match groups.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, total)) => *total += kb,
                    None => groups.push((name.clone(), kb)),
                }
            }
        }
    }
    groups.sort_by(|a, b| b.1.total_cmp(&a.1));
    groups
        .into_iter()
        .take(10)
        .map(|(n, kb)| format!("{:>7.1} MB  {n}", kb / 1024.0))
        .collect()
}

/// macOS: Apple's `footprint` tool, which counts what Activity Monitor shows, by category.
#[cfg(target_os = "macos")]
fn breakdown_lines() -> Vec<String> {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("/usr/bin/footprint")
        .arg(&pid)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| {
            std::process::Command::new("/usr/bin/vmmap")
                .args(["-summary", &pid])
                .output()
                .ok()
        });
    let Some(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(40)
        .map(str::to_owned)
        .collect()
}

/// Windows: memory committed by each heap (the process heap holds the system's and C++
/// libraries' allocations; graphics drivers keep their own), and the private memory
/// outside heaps (mimalloc, thread stacks, driver buffers).
#[cfg(windows)]
fn breakdown_lines() -> Vec<String> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Memory::{
        GetProcessHeap, GetProcessHeaps, HeapSummary, VirtualQuery, HEAP_SUMMARY,
        MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_PRIVATE,
    };
    let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let mut lines = Vec::new();
    // SAFETY: plain queries into correctly sized buffers this function owns.
    unsafe {
        let count = GetProcessHeaps(0, std::ptr::null_mut());
        let mut heaps: Vec<HANDLE> = vec![std::ptr::null_mut(); count as usize + 8];
        let count = GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) as usize;
        heaps.truncate(count);
        let main = GetProcessHeap();
        let mut in_heaps = 0usize;
        let mut sizes: Vec<(bool, usize)> = Vec::new();
        for &heap in &heaps {
            let mut summary: HEAP_SUMMARY = std::mem::zeroed();
            summary.cb = std::mem::size_of::<HEAP_SUMMARY>() as u32;
            if HeapSummary(heap, 0, &mut summary) != 0 {
                in_heaps += summary.cbCommitted;
                sizes.push((heap == main, summary.cbCommitted));
            }
        }
        sizes.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (is_main, bytes) in sizes.iter().take(6) {
            let what = if *is_main {
                "process heap"
            } else {
                "other heap"
            };
            lines.push(format!("{:>7.1} MB  {what}", mb(*bytes)));
        }
        lines.push(format!(
            "{:>7.1} MB  all {} heaps",
            mb(in_heaps),
            sizes.len()
        ));
        let mut private = 0usize;
        let mut address = 0usize;
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        while VirtualQuery(
            address as *const _,
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
        {
            if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
                private += info.RegionSize;
            }
            let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
            if next <= address {
                break;
            }
            address = next;
        }
        lines.push(format!(
            "{:>7.1} MB  private memory outside heaps (thread stacks, drivers)",
            mb(private.saturating_sub(in_heaps))
        ));
        lines.push(format!(
            "{:>7.1} MB  of it Skia's resource cache, {:.1} MB its glyph cache",
            mb(skia_safe::graphics::resource_cache_total_bytes_used()),
            mb(skia_safe::graphics::font_cache_used())
        ));
    }
    lines
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn breakdown_lines() -> Vec<String> {
    Vec::new()
}

/// CPU time this process has used so far (user + system), in seconds.
#[cfg(target_os = "linux")]
fn cpu_seconds() -> f64 {
    // Fields 14 and 15 of /proc/self/stat, in clock ticks (100 per second on Linux),
    // counted after the ")" that ends the process name.
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1;
            let f: Vec<&str> = rest.split_whitespace().collect();
            Some((f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?) / 100.0)
        })
        .unwrap_or(0.0)
}

#[cfg(windows)]
fn cpu_seconds() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: plain out-parameters for the current process.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return 0.0;
    }
    let ticks =
        |t: FILETIME| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) as f64;
    // 100 ns units.
    (ticks(kernel) + ticks(user)) / 1e7
}

#[cfg(target_os = "macos")]
fn cpu_seconds() -> f64 {
    // `ps -o time=`: "M:SS.cc" of CPU time.
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "time=", "-p", &std::process::id().to_string()])
        .output();
    out.ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| {
            let s = s.trim();
            let (m, sec) = s.rsplit_once(':')?;
            Some(m.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?)
        })
        .unwrap_or(0.0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cpu_seconds() -> f64 {
    0.0
}

/// What a task manager would show as this app's own memory, in MB.
#[cfg(target_os = "linux")]
fn memory_mb() -> f64 {
    // RssAnon: private memory, without shared libraries (like Windows' private working set).
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("RssAnon:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<f64>().ok())
        })
        .map_or(0.0, |kb| kb / 1024.0)
}

#[cfg(windows)]
fn memory_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a plain query into a zeroed, correctly sized struct.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        ) == 0
        {
            return 0.0;
        }
        // Private bytes: what this process itself has committed.
        c.PrivateUsage as f64 / (1024.0 * 1024.0)
    }
}

#[cfg(target_os = "macos")]
fn memory_mb() -> f64 {
    // The physical footprint, which Activity Monitor shows as Memory. The resident size
    // also counts shared frameworks, and freed pages the allocator has marked reusable,
    // which stay resident until the system wants them back.
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: fills a correctly sized rusage_info_v2 for this process.
    let filled = unsafe {
        libc::proc_pid_rusage(
            std::process::id() as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast::<libc::rusage_info_t>(),
        )
    } == 0;
    if !filled {
        return 0.0;
    }
    // SAFETY: zeroed, then filled by the call above.
    let info = unsafe { info.assume_init() };
    info.ri_phys_footprint as f64 / (1024.0 * 1024.0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn memory_mb() -> f64 {
    0.0
}
