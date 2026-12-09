//! Updates. Once a day Kompacter asks GitHub for its newest published release (drafts are
//! skipped; pre-releases only with "Use pre-release versions" on). Nothing is downloaded
//! or installed until the user presses Update on the "Update available" screen (or in
//! Settings). Then the window shows only the download's progress, and Kompacter takes
//! no files until it restarts. What happens depends on how this copy was installed:
//!
//! - Windows: the installer is downloaded and checked against the SHA-256 the release
//!   publishes for it, then Kompacter quits, the installer runs silently and opens the
//!   new version.
//! - Linux AppImage (`$APPIMAGE` is set): the new `.AppImage` is downloaded and checked the
//!   same way, then swapped in for the running file (same name, atomic rename) as
//!   Kompacter quits, and started again.
//! - macOS, from a folder Kompacter can write to (normally Applications): the new `.dmg`
//!   is downloaded and checked the same way; as Kompacter quits it's mounted out of
//!   sight, its `Kompacter.app` replaces this one in place (so there's never a second
//!   copy), and the new version starts. The file comes from Kompacter itself, not a
//!   browser, so macOS doesn't quarantine it.
//! - Everything else (macOS running from the disk image, Downloads or a folder it can't
//!   write to, and the Linux .deb or tarball): nothing is downloaded; "install" opens the
//!   release page so the user can get the new build for their system (the .deb and
//!   tarball are no longer published, so on Linux that's the AppImage). Only a release
//!   that actually has a build for this system counts as an update.
//!
//! Only release builds know their version (the release workflow stamps
//! `KOMPACTER_VERSION`), so dev builds never update. The only host contacted is GitHub.
//! Downloads use the system's curl (Windows ships curl.exe; no extra libraries in the app).

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// This build's version, including a prerelease suffix, or `None` for development builds.
pub const VERSION: Option<&str> = option_env!("KOMPACTER_VERSION");

const RELEASES: &str = "https://api.github.com/repos/KXZer0/Kompacter/releases?per_page=20";
/// Where release files may come from: GitHub itself and its download host.
const HOSTS: [&str; 2] = [
    "https://github.com/",
    "https://objects.githubusercontent.com/",
];

/// A newer release. Where Kompacter updates itself, its file is downloaded only when the
/// user presses Update (`download`); elsewhere `open_page` shows where to get it.
#[derive(Debug, Clone)]
pub struct Found {
    pub version: String,
    /// This system's file in the release (`None`: Kompacter can't install it itself).
    asset: Option<Asset>,
    how: How,
}

/// A downloaded, checked update, installed as Kompacter quits.
#[derive(Debug, Clone)]
pub struct Ready {
    installer: PathBuf,
    how: How,
}

/// How this copy of Kompacter updates itself.
#[derive(Debug, Clone, PartialEq, Eq)]
enum How {
    /// Run the downloaded Windows installer.
    Installer,
    /// Replace this AppImage file with the downloaded one.
    AppImage(PathBuf),
    /// Replace this macOS app bundle with the one in the downloaded disk image; the page
    /// opens instead if that fails.
    MacApp { bundle: PathBuf, page: String },
    /// Open the release page in the browser.
    Page(String),
}

/// What this copy looks for in a release: the file name's prefix and suffix, and whether
/// Kompacter downloads and installs it itself (then its `.sha256` must be there too).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    prefix: &'static str,
    suffix: &'static str,
    download: bool,
}

/// The release file for an `os`/`arch` (as in `std::env::consts`); `replaceable` when
/// this copy can replace itself (an AppImage, or a macOS app in a folder it can write
/// to). `None`: no builds are published for this system.
fn wanted(os: &str, arch: &str, replaceable: bool) -> Option<Wanted> {
    let (prefix, suffix, download) = match (os, arch) {
        ("windows", _) => ("Kompacter-", "-setup.exe", true),
        ("linux", "x86_64") if replaceable => ("Kompacter-", "-x86_64.AppImage", true),
        // Installed from a .deb or tarball: those aren't published any more, so the
        // AppImage tells it a new version is out (and the release page has it).
        ("linux", "x86_64") => ("Kompacter-", "-x86_64.AppImage", false),
        ("macos", "aarch64") => ("Kompacter-", "-macos-arm64.dmg", replaceable),
        ("macos", "x86_64") => ("Kompacter-", "-macos-x86_64.dmg", false),
        _ => return None,
    };
    Some(Wanted {
        prefix,
        suffix,
        download,
    })
}

/// The running AppImage file, if Kompacter was started from one.
fn running_appimage() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
}

/// This macOS app's bundle (`…/Kompacter.app`), if Kompacter can replace it: not when
/// it runs from the disk image, from App Translocation (macOS runs a quarantined app
/// opened in place, e.g. from Downloads, from a hidden read-only copy) or from a folder
/// this user can't write to. Those keep opening the release page.
fn replaceable_bundle() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let bundle = exe.ancestors().nth(3)?.to_path_buf();
    let path = bundle.to_string_lossy();
    if bundle.extension()? != "app"
        || path.contains("/AppTranslocation/")
        || path.starts_with("/Volumes/")
    {
        return None;
    }
    // Can a sibling be made (and removed) in its folder?
    let probe = bundle.parent()?.join(".Kompacter-update-probe");
    std::fs::create_dir(&probe).ok()?;
    std::fs::remove_dir(&probe).ok()?;
    Some(bundle)
}

/// Old `-Kompacter-App` tags used the GitHub flag to distinguish prereleases and
/// shipped with a numeric version. New tags use SemVer, including their suffixes.
fn parse(v: &str) -> Option<Version> {
    let v = v.trim().trim_start_matches(['v', '.']);
    let v = v.split_once("-Kompacter-App").map_or(v, |(base, _)| base);
    Version::parse(v).ok()
}

/// True when `candidate` is a newer version than `current`.
pub fn newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a.cmp_precedence(&b).is_gt(),
        _ => false,
    }
}

/// curl for one URL: hidden window, HTTPS only, follows GitHub's redirects.
fn curl_cmd(url: &str, out: Option<&Path>) -> Command {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--max-time", "600", "-A", "Kompacter-updater"]);
    if url.starts_with("https://api.github.com/") {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    if let Some(out) = out {
        cmd.arg("-o").arg(out);
    }
    cmd.arg(url);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Fetch a small file (the release list, a checksum) into memory.
fn curl(url: &str) -> Result<Vec<u8>, String> {
    let done = curl_cmd(url, None)
        .output()
        .map_err(|e| format!("couldn't run curl: {e}"))?;
    if !done.status.success() {
        return Err(format!(
            "download failed: {}",
            String::from_utf8_lossy(&done.stderr).trim()
        ));
    }
    Ok(done.stdout)
}

/// Download to `out`, reporting 0..1 by watching the file grow against `size`.
fn download(url: &str, out: &Path, size: u64, progress: &dyn Fn(f32)) -> Result<(), String> {
    let mut child = curl_cmd(url, Some(out))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't run curl: {e}"))?;
    loop {
        let got = std::fs::metadata(out).map_or(0, |m| m.len());
        progress((got as f64 / size.max(1) as f64).min(0.99) as f32);
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => return Err("download failed".into()),
            None => std::thread::sleep(std::time::Duration::from_millis(300)),
        }
    }
}

fn sha256_hex(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// A release's file for this system, its checksum (only when Kompacter downloads it)
/// and the release's page.
#[derive(Debug, Clone)]
struct Asset {
    name: String,
    exe: String,
    /// The `.sha256` file's address, when there's one and GitHub gave no digest.
    sha: String,
    /// The file's SHA-256 as GitHub reports it (the asset's `digest`, lowercase hex).
    digest: Option<String>,
    size: u64,
    page: String,
}

fn on_github(url: &str) -> bool {
    HOSTS.iter().any(|h| url.starts_with(h))
}

fn assets(release: &Value, want: Wanted) -> Option<Asset> {
    let list = release["assets"].as_array()?;
    let find = |name: &str| {
        list.iter()
            .find(|a| a["name"].as_str() == Some(name))
            .filter(|a| a["browser_download_url"].as_str().is_some_and(on_github))
    };
    let name = list
        .iter()
        .filter_map(|a| a["name"].as_str())
        .find(|n| {
            n.len() > want.prefix.len() + want.suffix.len()
                && n.starts_with(want.prefix)
                && n.ends_with(want.suffix)
        })?
        .to_string();
    let exe = find(&name)?;
    // GitHub records every asset's SHA-256 itself, so no `.sha256` file is needed; it is
    // still read where GitHub gives none (releases from before it did).
    let digest = exe["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    let sha = if want.download && digest.is_none() {
        find(&format!("{name}.sha256"))?["browser_download_url"]
            .as_str()?
            .to_string()
    } else {
        String::new()
    };
    // Only ever open a page on GitHub itself.
    let page = match release["html_url"].as_str() {
        Some(url) if url.starts_with("https://github.com/") => url.to_string(),
        _ => format!(
            "https://github.com/KXZer0/Kompacter/releases/tag/{}",
            release["tag_name"].as_str()?
        ),
    };
    Some(Asset {
        exe: exe["browser_download_url"].as_str()?.to_string(),
        sha,
        size: exe["size"].as_u64().unwrap_or(0),
        digest: digest.filter(|_| want.download),
        name,
        page,
    })
}

/// The newest published release that has this system's file (and its checksum).
/// Pre-releases count only when `prereleases` is on.
fn newest(list: &Value, want: Wanted, prereleases: bool) -> Option<(String, Asset)> {
    list.as_array()?
        .iter()
        .filter(|r| r["draft"].as_bool() != Some(true))
        .filter_map(|r| {
            let version = parse(r["tag_name"].as_str()?)?;
            let stable = version.pre.is_empty() && r["prerelease"].as_bool() != Some(true);
            if prereleases || stable {
                Some((version, stable, assets(r, want)?))
            } else {
                None
            }
        })
        // A legacy prerelease and its stable release can carry the same version.
        .max_by(|(a, a_stable, _), (b, b_stable, _)| {
            a.cmp_precedence(b).then_with(|| a_stable.cmp(b_stable))
        })
        .map(|(version, _, asset)| (version.to_string(), asset))
}

/// Check for a newer release. Nothing is downloaded: see `Found::download`.
/// `Ok(None)`: nothing newer (or a dev build, or no builds for this system).
pub fn check(current: &str, prereleases: bool) -> Result<Option<Found>, String> {
    let appimage = running_appimage();
    let bundle = replaceable_bundle();
    let Some(want) = wanted(
        std::env::consts::OS,
        std::env::consts::ARCH,
        appimage.is_some() || bundle.is_some(),
    ) else {
        return Ok(None);
    };
    let body = curl(RELEASES)?;
    let list: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    // A Mac release with no checksum can't be installed, but it is still news: offer
    // its page instead.
    let found = newest(&list, want, prereleases)
        .map(|f| (f, want))
        .or_else(|| {
            let page_only = Wanted {
                download: false,
                ..want
            };
            (bundle.is_some() && want.download)
                .then(|| newest(&list, page_only, prereleases).map(|f| (f, page_only)))
                .flatten()
        });
    let Some(((version, asset), want)) = found else {
        return Ok(None);
    };
    if !newer(&version, current) {
        return Ok(None);
    }
    if !want.download {
        return Ok(Some(Found {
            version,
            asset: None,
            how: How::Page(asset.page),
        }));
    }
    let how = match (appimage, bundle) {
        (Some(path), _) => How::AppImage(path),
        (None, Some(bundle)) => How::MacApp {
            bundle,
            page: asset.page.clone(),
        },
        (None, None) => How::Installer,
    };
    Ok(Some(Found {
        version,
        asset: Some(asset),
        how,
    }))
}

impl Found {
    /// Kompacter downloads and installs this update itself (false: Update opens the
    /// release page).
    pub fn installs_itself(&self) -> bool {
        self.asset.is_some()
    }

    /// Download the update into `dir` and check it against its SHA-256; `progress` gets
    /// 0..1 while the file downloads. A file that doesn't match is deleted, never returned.
    pub fn download(&self, dir: &Path, progress: &dyn Fn(f32)) -> Result<Ready, String> {
        let Some(asset) = &self.asset else {
            return Err("this update isn't downloaded by Kompacter".into());
        };
        Ok(Ready {
            installer: fetch(asset, dir, progress)?,
            how: self.how.clone(),
        })
    }

    /// Where Kompacter can't update itself: open the release page.
    pub fn open_page(&self) -> io::Result<()> {
        match &self.how {
            How::Page(url) => open_url(url),
            _ => Ok(()),
        }
    }
}

/// Download `asset` into `dir` (unless an earlier check already did) and check it against
/// its SHA-256: GitHub's digest, or the release's `.sha256` file. A file that doesn't match
/// is deleted, never returned.
fn fetch(asset: &Asset, dir: &Path, progress: &dyn Fn(f32)) -> Result<PathBuf, String> {
    let want_sha = match &asset.digest {
        Some(digest) => digest.clone(),
        None => String::from_utf8_lossy(&curl(&asset.sha)?)
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase(),
    };
    if want_sha.len() != 64 {
        return Err("the checksum file is broken".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let installer = dir.join(&asset.name);
    if sha256_hex(&installer).ok().as_deref() != Some(want_sha.as_str()) {
        download(&asset.exe, &installer, asset.size, progress)?;
        let got = sha256_hex(&installer).map_err(|e| e.to_string())?;
        if got != want_sha {
            let _ = std::fs::remove_file(&installer);
            return Err("the download didn't match its checksum".into());
        }
    }
    Ok(installer)
}

/// Where downloads wait until they're installed.
pub fn download_dir() -> PathBuf {
    std::env::temp_dir().join("Kompacter-update")
}

/// Remove downloaded installers. Run when Kompacter starts: anything there is either the
/// update that was just installed or one that wasn't (it's fetched again if still newer).
pub fn clear_downloads() {
    let _ = std::fs::remove_dir_all(download_dir());
}

/// Install a checked update, as Kompacter quits. Windows: run the installer silently; it
/// replaces Kompacter and opens the new version. AppImage: swap the file in and start it
/// again. macOS: swap the app bundle in and start it again (or open the release page
/// if that fails).
pub fn install(ready: &Ready) -> io::Result<()> {
    match &ready.how {
        How::Installer => Command::new(&ready.installer).arg("/S").spawn().map(drop),
        How::AppImage(target) => {
            replace_file(&ready.installer, target)?;
            // A moment for this process to exit, so the new one doesn't hand off to it.
            Command::new("/bin/sh")
                .args(["-c", "sleep 1; exec \"$0\""])
                .arg(target)
                .spawn()
                .map(drop)
        }
        How::MacApp { bundle, page } => match replace_bundle(&ready.installer, bundle) {
            Ok(()) => relaunch_after_exit(bundle),
            Err(_) => open_url(page),
        },
        How::Page(url) => open_url(url),
    }
}

/// Mount the disk image `dmg` out of sight and put its `Kompacter.app` where `bundle`
/// is: copied next to it first, then two renames, so a failure leaves the old app as it
/// was. The running process keeps its already-open files until it quits.
fn replace_bundle(dmg: &Path, bundle: &Path) -> io::Result<()> {
    let (Some(dir), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return Err(io::Error::other("not an app bundle"));
    };
    let mount = tempfile::tempdir()?;
    let ok = |status: io::Result<std::process::ExitStatus>, what: &str| match status {
        Ok(s) if s.success() => Ok(()),
        _ => Err(io::Error::other(format!("{what} failed"))),
    };
    ok(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-quiet",
                "-mountpoint",
            ])
            .arg(mount.path())
            .arg(dmg)
            .status(),
        "mounting the update",
    )?;
    let sibling = |suffix: &str| {
        let mut n = std::ffi::OsString::from(".");
        n.push(name);
        n.push(suffix);
        dir.join(n)
    };
    let staged = sibling(".update");
    let old = sibling(".old");
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&old);
    let result = (|| {
        let source = mount.path().join("Kompacter.app");
        if !source.join("Contents/MacOS/Kompacter").is_file() {
            return Err(io::Error::other("the update has no Kompacter.app"));
        }
        // ditto keeps the bundle's signature, permissions and attributes intact.
        ok(
            Command::new("/usr/bin/ditto")
                .arg(&source)
                .arg(&staged)
                .status(),
            "copying the update",
        )?;
        std::fs::rename(bundle, &old)?;
        if let Err(e) = std::fs::rename(&staged, bundle) {
            let _ = std::fs::rename(&old, bundle);
            return Err(e);
        }
        Ok(())
    })();
    let _ = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(mount.path())
        .status();
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&old);
    result
}

/// Start `bundle` again once this process has exited (so the new copy doesn't hand off
/// to the old one, which is still quitting).
fn relaunch_after_exit(bundle: &Path) -> io::Result<()> {
    Command::new("/bin/sh")
        .args([
            "-c",
            "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$0\"",
        ])
        .arg(bundle)
        .arg(std::process::id().to_string())
        .spawn()
        .map(drop)
}

/// Copy `new` next to `target` (same folder, so the final rename is atomic), make it
/// executable and rename it over `target`. A running copy keeps its already-open file.
fn replace_file(new: &Path, target: &Path) -> io::Result<()> {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(io::Error::other("not a file path"));
    };
    let mut temp = std::ffi::OsString::from(".");
    temp.push(name);
    temp.push(".update");
    let temp = dir.join(temp);
    let result = (|| {
        std::fs::copy(new, &temp)?;
        std::fs::File::open(&temp)?.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temp, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Open a web page in the default browser.
fn open_url(url: &str) -> io::Result<()> {
    #[cfg(windows)]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "/usr/bin/open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    Command::new(program).arg(url).spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: Wanted = Wanted {
        prefix: "Kompacter-",
        suffix: "-setup.exe",
        download: true,
    };

    /// A release with every system's files, as the release workflow publishes them: no
    /// version in the names, so the README can link to releases/latest/download/<name>.
    fn full_release(v: &str) -> Value {
        release_with(
            v,
            &[
                "Kompacter-windows-setup.exe",
                "Kompacter-linux-x86_64.AppImage",
                "Kompacter-installer-macos-arm64.dmg",
            ],
        )
    }

    /// A release with these files, each with its `.sha256`.
    fn release_with(v: &str, names: &[&str]) -> Value {
        let base = format!("https://github.com/KXZer0/Kompacter/releases/download/v{v}");
        let assets: Vec<Value> = names
            .iter()
            .flat_map(|n| [n.to_string(), format!("{n}.sha256")])
            .map(|n| {
                serde_json::json!({
                    "name": n, "size": 7, "browser_download_url": format!("{base}/{n}")
                })
            })
            .collect();
        serde_json::json!({
            "tag_name": format!("v{v}"),
            "draft": false,
            "html_url": format!("https://github.com/KXZer0/Kompacter/releases/tag/v{v}"),
            "assets": assets,
        })
    }

    /// The whole update on this system, as the app does it, in a temp folder:
    /// `cargo test -p kompacter -- --ignored update_end_to_end`. CI runs it on Windows,
    /// macOS and Linux (`.github/workflows/update-test.yml`).
    ///
    /// The file is the newest published release's (found, downloaded and checked against
    /// its SHA-256 exactly like the app does), or `KOMPACTER_UPDATE_FILE`, a freshly built
    /// one (the release workflow checks each build this way before publishing). Then it's
    /// installed: Windows runs the installer silently into the temp folder, Linux swaps a
    /// stand-in AppImage for it, macOS mounts the disk image and replaces a stand-in
    /// Kompacter.app.
    #[test]
    #[ignore]
    fn update_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let file = match std::env::var_os("KOMPACTER_UPDATE_FILE") {
            // Relative to the repository root (cargo runs tests in the package folder).
            Some(path) => {
                let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
                let path = root.join(path);
                assert!(path.is_file(), "no file at {}", path.display());
                path
            }
            None => {
                let want = wanted(std::env::consts::OS, std::env::consts::ARCH, true)
                    .expect("no builds are published for this system");
                let list: Value = serde_json::from_slice(&releases_for_test()).unwrap();
                let Some((version, asset)) = newest(&list, want, true) else {
                    // Nothing published for this system yet (drafts don't count): the
                    // freshly built files are still checked in the release workflow.
                    assert!(
                        std::env::var_os("KOMPACTER_REQUIRE_RELEASE").is_none(),
                        "no published release has this system's file and checksum"
                    );
                    println!("skipped: no published release has this system's file yet");
                    return;
                };
                println!("newest release: {version}, file {}", asset.name);
                fetch(&asset, &dir.path().join("download"), &|_| {}).expect("download")
            }
        };
        println!("installing {}", file.display());
        install_for_test(&file, dir.path());
    }

    /// The release list, as an authenticated request when CI provides a token (the
    /// anonymous limit is shared by every job on a runner's address).
    fn releases_for_test() -> Vec<u8> {
        let mut cmd = Command::new("curl");
        cmd.args(["-fsSL", "--proto", "=https", "-A", "Kompacter-updater"])
            .args(["-H", "Accept: application/vnd.github+json"]);
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
        }
        let out = cmd.arg(RELEASES).output().expect("curl");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }

    #[cfg(target_os = "linux")]
    fn install_for_test(file: &Path, dir: &Path) {
        let target = dir.join("Kompacter.AppImage");
        std::fs::write(&target, b"old").unwrap();
        replace_file(file, &target).unwrap();
        assert_eq!(sha256_hex(&target).unwrap(), sha256_hex(file).unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o111,
            0
        );
        // A real AppImage: it unpacks (no FUSE needed) and holds the app.
        let ok = Command::new(&target)
            .arg("--appimage-extract")
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "the AppImage didn't unpack");
        assert!(dir.join("squashfs-root/usr/bin/Kompacter").is_file());
    }

    #[cfg(target_os = "macos")]
    fn install_for_test(file: &Path, dir: &Path) {
        let apps = dir.join("Applications");
        let bundle = apps.join("Kompacter.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/Kompacter"), b"old").unwrap();
        replace_bundle(file, &bundle).unwrap();
        let exe = std::fs::read(bundle.join("Contents/MacOS/Kompacter")).unwrap();
        assert!(exe.len() > 1000 && exe != b"old", "the app wasn't replaced");
        // Only the one app is left: no staged or old copy next to it.
        let names: Vec<_> = std::fs::read_dir(&apps)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("Kompacter.app")]);
        let signed = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&bundle)
            .status()
            .unwrap()
            .success();
        assert!(signed, "the replaced app's signature doesn't verify");
    }

    #[cfg(windows)]
    fn install_for_test(file: &Path, dir: &Path) {
        let target = dir.join("Kompacter");
        // The same silent install the app runs, into the temp folder (/D must be last).
        let mut d = std::ffi::OsString::from("/D=");
        d.push(&target);
        let ok = Command::new(file)
            .arg("/S")
            .arg(d)
            .status()
            .unwrap()
            .success();
        // A silent install opens the new version: close it again.
        let _ = Command::new("taskkill")
            .args(["/IM", "Kompacter.exe", "/F"])
            .status();
        assert!(ok, "the installer failed");
        for f in [
            "Kompacter.exe",
            "ffmpeg.exe",
            "ffprobe.exe",
            "Uninstall.exe",
        ] {
            assert!(target.join(f).is_file(), "{f} wasn't installed");
        }
        let _ = Command::new(target.join("Uninstall.exe"))
            .arg("/S")
            .status();
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn install_for_test(_: &Path, _: &Path) {}

    /// Talks to GitHub: `cargo test -p kompacter -- --ignored live`.
    #[test]
    #[ignore]
    fn live_check_against_github() {
        let got = check("0.0.0", true);
        assert!(got.is_ok(), "{got:?}");
    }

    #[test]
    fn hashes_match_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("abc");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_hex(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn versions_compare() {
        assert!(newer("v0.0.8", "0.0.7"));
        assert!(newer("v0.1.0", "0.0.9"));
        assert!(newer("v1.0.0-test", "0.9.9"));
        assert!(!newer("v0.0.7", "0.0.7"));
        assert!(!newer("v0.0.6", "0.0.7"));
        assert!(!newer("nightly", "0.0.7"));
        assert!(newer("v.0.0.8-Kompacter-App", "0.0.7"));
        assert!(newer("v0.1.8", "0.1.7"));
        assert!(!newer("v0.1.7", "0.1.7"));
        assert!(newer("v0.1.9-beta.10", "0.1.9-beta.2"));
        assert!(newer("v0.1.9", "0.1.9-beta.10"));
        assert!(!newer("v0.1.9-beta.10", "0.1.9"));
        assert!(!newer("v0.1.9+build.2", "0.1.9+build.1"));
    }

    #[test]
    fn picks_the_newest_published_release() {
        let rel = |tag: &str, draft: bool| {
            let base = format!("https://github.com/KXZer0/Kompacter/releases/download/{tag}");
            serde_json::json!({"tag_name": tag, "draft": draft, "prerelease": true, "assets": [
                {"name": "Kompacter-1-setup.exe", "browser_download_url": format!("{base}/a.exe")},
                {"name": "Kompacter-1-setup.exe.sha256", "browser_download_url": format!("{base}/a.sha256")}
            ]})
        };
        let list = serde_json::json!([
            rel("v0.0.9-App", true),
            rel("v0.0.8-App", false),
            rel("v0.0.10-App", true),
            {"tag_name": "v0.1.0", "draft": false, "assets": []},
            rel("v0.0.7-App", false),
        ]);
        assert_eq!(newest(&list, WINDOWS, true).unwrap().0, "0.0.8-App");
        // Stable only: the pre-releases are skipped.
        assert!(newest(&list, WINDOWS, false).is_none());
    }

    #[test]
    fn pre_releases_only_when_asked() {
        let mut beta = full_release("0.3.0-beta.1");
        beta["prerelease"] = true.into();
        // The suffix also protects stable users if the GitHub prerelease flag is missing.
        let newer_beta = full_release("0.3.0-beta.2");
        let mut list = serde_json::json!([beta, full_release("0.2.0"), newer_beta]);
        assert_eq!(newest(&list, WINDOWS, false).unwrap().0, "0.2.0");
        assert_eq!(newest(&list, WINDOWS, true).unwrap().0, "0.3.0-beta.2");

        list.as_array_mut().unwrap().push(full_release("0.3.0"));
        for prereleases in [false, true] {
            assert_eq!(newest(&list, WINDOWS, prereleases).unwrap().0, "0.3.0");
        }
    }

    #[test]
    fn legacy_releases_use_the_github_prerelease_flag() {
        let stable = full_release("0.3.0-Kompacter-App");
        let mut beta = full_release("0.3.0-Kompacter-App-PR1");
        beta["prerelease"] = true.into();
        let list = serde_json::json!([stable, beta.clone()]);
        for prereleases in [false, true] {
            let (version, asset) = newest(&list, WINDOWS, prereleases).unwrap();
            assert_eq!(version, "0.3.0");
            assert!(asset.page.ends_with("v0.3.0-Kompacter-App"));
        }

        let list = serde_json::json!([beta, full_release("0.2.0-Kompacter-App")]);
        assert_eq!(newest(&list, WINDOWS, false).unwrap().0, "0.2.0");
        assert_eq!(newest(&list, WINDOWS, true).unwrap().0, "0.3.0");
    }

    #[test]
    fn finds_the_installer_and_its_checksum() {
        let base = "https://github.com/KXZer0/Kompacter/releases/download/v0.0.8";
        let release = serde_json::json!({"tag_name": "v0.0.8", "assets": [
            {"name": "Kompacter-0.0.8-setup.exe", "size": 41_000_000, "browser_download_url": format!("{base}/Kompacter-0.0.8-setup.exe")},
            {"name": "Kompacter-0.0.8-setup.exe.sha256", "browser_download_url": format!("{base}/Kompacter-0.0.8-setup.exe.sha256")}
        ]});
        let a = assets(&release, WINDOWS).unwrap();
        assert_eq!(a.name, "Kompacter-0.0.8-setup.exe");
        assert!(a.exe.ends_with(".exe") && a.sha.ends_with(".sha256"));
        assert_eq!(a.size, 41_000_000);
        // Files hosted anywhere else are ignored.
        let elsewhere = serde_json::json!({"tag_name": "v0.0.8", "assets": [
            {"name": "Kompacter-0.0.8-setup.exe", "browser_download_url": "https://example.com/x.exe"},
            {"name": "Kompacter-0.0.8-setup.exe.sha256", "browser_download_url": format!("{base}/x.sha256")}
        ]});
        assert!(assets(&elsewhere, WINDOWS).is_none());
    }

    #[test]
    fn each_system_picks_its_own_file() {
        let release = full_release("0.2.0");
        let pick = |os, arch, appimage| {
            let want = wanted(os, arch, appimage)?;
            Some((assets(&release, want)?, want.download))
        };
        let (a, download) = pick("windows", "x86_64", false).unwrap();
        assert_eq!(a.name, "Kompacter-windows-setup.exe");
        assert!(download && a.sha.ends_with("-setup.exe.sha256"));

        let (a, download) = pick("linux", "x86_64", true).unwrap();
        assert_eq!(a.name, "Kompacter-linux-x86_64.AppImage");
        assert!(download && a.sha.ends_with(".AppImage.sha256"));

        // A .deb / tarball install and macOS only point at the release page.
        let (a, download) = pick("linux", "x86_64", false).unwrap();
        assert_eq!(a.name, "Kompacter-linux-x86_64.AppImage");
        assert!(!download && a.sha.is_empty());
        assert_eq!(
            a.page,
            "https://github.com/KXZer0/Kompacter/releases/tag/v0.2.0"
        );
        let (a, download) = pick("macos", "aarch64", false).unwrap();
        assert_eq!(a.name, "Kompacter-installer-macos-arm64.dmg");
        assert!(!download);
        // A Mac app in a folder it can write to downloads and replaces itself.
        let (a, download) = pick("macos", "aarch64", true).unwrap();
        assert_eq!(a.name, "Kompacter-installer-macos-arm64.dmg");
        assert!(download && a.sha.ends_with(".dmg.sha256"));

        // No Intel Mac or ARM Linux build in this release: no update for them.
        assert!(pick("macos", "x86_64", false).is_none());
        assert!(pick("linux", "aarch64", true).is_none());
        assert!(pick("freebsd", "x86_64", false).is_none());
    }

    #[test]
    fn githubs_digest_replaces_the_checksum_file() {
        let base = "https://github.com/KXZer0/Kompacter/releases/download/v0.3.0";
        let hex = "ab".repeat(32);
        let release = serde_json::json!({"tag_name": "v0.3.0", "assets": [
            {"name": "Kompacter-windows-setup.exe", "size": 7, "digest": format!("sha256:{}", hex.to_uppercase()),
             "browser_download_url": format!("{base}/Kompacter-windows-setup.exe")}
        ]});
        let a = assets(&release, WINDOWS).unwrap();
        assert_eq!(a.digest.as_deref(), Some(hex.as_str()));
        assert!(a.sha.is_empty());
        // No digest and no checksum file: not offered.
        let mut bare = release.clone();
        bare["assets"][0].as_object_mut().unwrap().remove("digest");
        assert!(assets(&bare, WINDOWS).is_none());
        // A broken digest falls back to the checksum file.
        let mut odd = full_release("0.3.0");
        odd["assets"][0]["digest"] = "sha256:nothex".into();
        let a = assets(&odd, WINDOWS).unwrap();
        assert!(a.digest.is_none() && a.sha.ends_with(".sha256"));
    }

    #[test]
    fn older_versioned_names_still_match() {
        // Releases up to 0.1.2 put the version in each name.
        let old = release_with(
            "0.1.2",
            &[
                "Kompacter-0.1.2-setup.exe",
                "Kompacter-0.1.2-x86_64.AppImage",
                "Kompacter-0.1.2-macos-arm64.dmg",
            ],
        );
        for (os, arch, appimage, name) in [
            ("windows", "x86_64", false, "Kompacter-0.1.2-setup.exe"),
            ("linux", "x86_64", true, "Kompacter-0.1.2-x86_64.AppImage"),
            ("macos", "aarch64", false, "Kompacter-0.1.2-macos-arm64.dmg"),
        ] {
            let a = assets(&old, wanted(os, arch, appimage).unwrap()).unwrap();
            assert_eq!(a.name, name);
        }
        // And a new release beats it.
        let list = serde_json::json!([old, full_release("0.2.0")]);
        assert_eq!(newest(&list, WINDOWS, true).unwrap().0, "0.2.0");
    }

    #[test]
    fn a_release_without_this_systems_build_is_skipped() {
        let mut windows_only = full_release("0.3.0");
        windows_only["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|a| a["name"].as_str().unwrap().contains("-setup.exe"));
        let list = serde_json::json!([windows_only, full_release("0.2.0")]);
        let mac = wanted("macos", "aarch64", false).unwrap();
        assert_eq!(newest(&list, mac, true).unwrap().0, "0.2.0");
        assert_eq!(newest(&list, WINDOWS, true).unwrap().0, "0.3.0");
    }

    #[test]
    fn an_appimage_without_its_checksum_is_not_offered() {
        let mut release = full_release("0.2.0");
        release["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|a| a["name"].as_str() != Some("Kompacter-linux-x86_64.AppImage.sha256"));
        assert!(assets(&release, wanted("linux", "x86_64", true).unwrap()).is_none());
    }

    #[test]
    fn the_release_page_stays_on_github() {
        let mut release = full_release("0.2.0");
        release["html_url"] = "https://example.com/elsewhere".into();
        let a = assets(&release, wanted("macos", "aarch64", false).unwrap()).unwrap();
        assert_eq!(
            a.page,
            "https://github.com/KXZer0/Kompacter/releases/tag/v0.2.0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn replaces_the_appimage_in_place() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("download");
        let target = dir.path().join("Kompacter.AppImage");
        std::fs::write(&new, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();
        replace_file(&new, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
