//! Finding, downloading, starting and ending Chrome.

use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::cdp::{self, Connection};
use crate::agent::Cancel;
use crate::agent::gateway;
use crate::platform;

const START_TIMEOUT: Duration = Duration::from_secs(30);
/// Google's own list of Chrome builds for automation.
const VERSIONS: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
const DOWNLOADS: &str = "https://storage.googleapis.com/chrome-for-testing-public/";
const MAX_DOWNLOAD: u64 = 1_000_000_000;

/// Chrome, then Edge, where their installers put them.
pub fn installed() -> Vec<PathBuf> {
    let found: Vec<PathBuf> = if cfg!(windows) {
        let bases: Vec<PathBuf> =
            ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"].into_iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
        let under = |tail: &'static str| bases.iter().map(move |b| b.join(tail)).collect::<Vec<_>>();
        [under(r"Google\Chrome\Application\chrome.exe"), under(r"Microsoft\Edge\Application\msedge.exe")].concat()
    } else if cfg!(target_os = "macos") {
        ["Google Chrome", "Microsoft Edge"]
            .iter()
            .flat_map(|name| {
                let app = format!("Applications/{name}.app/Contents/MacOS/{name}");
                [Path::new("/").join(&app), platform::home().join(app)]
            })
            .collect()
    } else {
        [["google-chrome", "google-chrome-stable"], ["microsoft-edge", "microsoft-edge-stable"]]
            .iter()
            .filter_map(|names| platform::on_path(names))
            .chain(["/opt/google/chrome/chrome", "/opt/microsoft/msedge/msedge"].map(PathBuf::from))
            .collect()
    };
    found.into_iter().filter(|p| p.is_file()).collect()
}

/// The platform's name in the download list, and the program inside the archive.
fn build() -> Result<(&'static str, &'static str), String> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => ("linux64", "chrome-linux64/chrome"),
        ("windows", _) => ("win64", "chrome-win64/chrome.exe"),
        ("macos", "aarch64") => ("mac-arm64", "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
        ("macos", _) => ("mac-x64", "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
        (os, arch) => return Err(format!("There is no Chromium to download for {os} on {arch}. Install Chrome or Edge.")),
    })
}

/// A Chromium downloaded earlier.
pub fn downloaded(cache: &Path) -> Option<PathBuf> {
    let program = cache.join("chromium").join(build().ok()?.1);
    program.is_file().then_some(program)
}

/// Downloads Chromium into `cache` and returns the program.
pub fn download(cache: &Path, cancel: &Cancel, progress: &dyn Fn(&str)) -> Result<PathBuf, String> {
    let (platform_name, program) = build()?;
    let failed = |e: &dyn std::fmt::Display| format!("Downloading Chromium failed: {e}");
    let agent = gateway::agent(Duration::from_secs(30));
    let get = |url: &str| {
        agent
            .get(url)
            .call()
            .map_err(|e| failed(&e))
            .and_then(|r| if r.status().is_success() { Ok(r) } else { Err(failed(&format!("HTTP {}", r.status()))) })
    };
    progress("Downloading Chromium…");
    let list: Value = get(VERSIONS)?.body_mut().read_json().map_err(|e| failed(&e))?;
    let builds = list["channels"]["Stable"]["downloads"]["chrome"].as_array();
    let url = builds.into_iter().flatten().find(|b| b["platform"] == platform_name).and_then(|b| b["url"].as_str());
    let url = url.filter(|u| u.starts_with(DOWNLOADS)).ok_or_else(|| failed(&"no build is listed for this computer"))?;

    platform::create_private_dir(cache).map_err(|e| failed(&e))?;
    let work = cache.join(format!("download-{}", platform::random_id().map_err(|e| failed(&e))?));
    platform::create_private_dir(&work).map_err(|e| failed(&e))?;
    let result = (|| {
        let response = get(url)?;
        let size = response.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(0);
        let mut body = response.into_body().into_reader().take(MAX_DOWNLOAD);
        let mut archive =
            File::options().read(true).write(true).create_new(true).open(work.join("chromium.zip")).map_err(|e| failed(&e))?;
        let (mut buffer, mut done, mut shown) = (vec![0u8; 256 * 1024], 0u64, 0u64);
        loop {
            if cancel.is_cancelled() {
                return Err("Interrupted by the user".into());
            }
            let n = body.read(&mut buffer).map_err(|e| failed(&e))?;
            if n == 0 {
                break;
            }
            archive.write_all(&buffer[..n]).map_err(|e| failed(&e))?;
            done += n as u64;
            if let Some(percent) = (done * 100).checked_div(size).filter(|p| *p > shown) {
                shown = percent;
                progress(&format!("Downloading Chromium: {percent}% of {} MB", size / 1_000_000));
            }
        }
        if size > 0 && done != size {
            return Err(failed(&"the connection ended early"));
        }
        progress("Unpacking Chromium…");
        archive.rewind().map_err(|e| failed(&e))?;
        zip::ZipArchive::new(archive).and_then(|mut z| z.extract(work.join("chromium"))).map_err(|e| failed(&e))?;
        if !work.join("chromium").join(program).is_file() {
            return Err(failed(&"the archive does not hold the program"));
        }
        let target = cache.join("chromium");
        let _ = fs::remove_dir_all(&target);
        fs::rename(work.join("chromium"), &target).map_err(|e| failed(&e))?;
        Ok(target.join(program))
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

/// A running Chrome with a profile of its own, in a folder that goes away with it.
pub struct Chrome {
    child: Mutex<Child>,
    pub connection: Connection,
    dir: PathBuf,
    /// Held while Chrome runs, so that [`sweep`] leaves the folder alone.
    _lock: File,
}

/// Removes what conversations left behind when CodePal crashed.
fn sweep(parent: &Path) {
    for dir in fs::read_dir(parent).into_iter().flatten().flatten().map(|e| e.path()) {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let old = |age| dir.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > age));
        if name.starts_with("download-") && old(Duration::from_secs(24 * 3600)) {
            let _ = fs::remove_dir_all(&dir);
        }
        // One just made may not have its lock yet.
        let ours = name.starts_with("session-") && old(Duration::from_secs(60));
        if ours && File::open(dir.join("lock")).is_ok_and(|f| f.try_lock().is_ok()) {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

pub struct Launch<'a> {
    pub program: &'a Path,
    /// Holds a folder per running browser.
    pub parent: &'a Path,
    pub headed: bool,
    /// Connect over a local port instead of a pipe. Windows needs it.
    pub socket: bool,
}

impl Chrome {
    pub fn start(l: &Launch, cancel: &Cancel) -> Result<Chrome, String> {
        match Chrome::start_with(l, true, cancel) {
            // Ubuntu lets only programs it knows make a sandbox, and a downloaded Chromium is not one.
            // Playwright starts it without the sandbox for the same reason.
            Err(e) if cfg!(target_os = "linux") && e.contains("No usable sandbox") => Chrome::start_with(l, false, cancel),
            r => r,
        }
    }

    fn start_with(l: &Launch, sandbox: bool, cancel: &Cancel) -> Result<Chrome, String> {
        sweep(l.parent);
        let failed = |e: &dyn std::fmt::Display| format!("Could not start the browser: {e}");
        let dir = l.parent.join(format!("session-{}", platform::random_id().map_err(|e| failed(&e))?));
        platform::create_private_dir(&dir).map_err(|e| failed(&e))?;
        let lock = File::create(dir.join("lock")).map_err(|e| failed(&e))?;
        lock.try_lock().map_err(|e| failed(&e))?;
        let profile = dir.join("profile");

        let mut args = vec![format!("--user-data-dir={}", profile.display())];
        args.extend(
            [
                "--no-first-run",
                "--no-default-browser-check",
                "--no-startup-window",
                "--disable-sync",
                "--disable-default-apps",
                "--disable-component-update",
                "--disable-background-networking",
                "--disable-search-engine-choice-screen",
                "--disable-features=Translate,OptimizationHints,MediaRouter",
                // Pages keep working while the window is behind CodePal's.
                "--disable-background-timer-throttling",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
                // The profile is temporary: keep it out of the user's keychain.
                "--password-store=basic",
                "--use-mock-keychain",
            ]
            .map(str::to_owned),
        );
        if !l.headed {
            args.extend(["--headless=new", "--hide-scrollbars", "--mute-audio", "--window-size=1280,800"].map(str::to_owned));
        }
        if !sandbox {
            args.push("--no-sandbox".into());
        }
        let piped = cfg!(unix) && !l.socket;
        args.push(if piped { "--remote-debugging-pipe" } else { "--remote-debugging-port=0" }.into());
        let mut command = if piped {
            // Chrome wants the pipe as files 3 and 4; the shell moves them there. Nobody else can
            // reach a pipe, and Chrome ends when it closes.
            let mut c = Command::new("sh");
            c.args(["-c", r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >&2"#]).arg(l.program).stdin(Stdio::piped()).stdout(Stdio::piped());
            c
        } else {
            let mut c = Command::new(l.program);
            c.stdin(Stdio::null()).stdout(Stdio::null());
            c
        };
        command.args(args).env_remove("CLOUDCODE_TOKEN").stderr(Stdio::piped());
        let mut child = match platform::own_tree(&mut command).spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(failed(&e));
            }
        };
        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let errors = errors.clone();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(n @ 1..) = stderr.read(&mut buffer) {
                    let mut text = errors.lock().unwrap_or_else(|e| e.into_inner());
                    if text.len() < 16_384 {
                        text.push_str(&String::from_utf8_lossy(&buffer[..n]));
                    }
                }
            });
        }
        let transport = match (child.stdin.take(), child.stdout.take()) {
            (Some(to), Some(from)) => Ok(cdp::pipe(to, from)),
            _ => connect(&profile, &mut child, cancel),
        };
        let stop = |child: &mut Child| {
            platform::kill_tree(child.id(), true);
            let _ = child.kill();
            let _ = child.wait();
            std::thread::sleep(Duration::from_millis(50)); // the last of stderr
            let _ = fs::remove_dir_all(&dir);
        };
        let connection = match transport {
            Ok(t) => Connection::new(t),
            Err(e) => {
                stop(&mut child);
                return Err(e);
            }
        };
        let hello = connection.call("", "Browser.getVersion", serde_json::json!({}), START_TIMEOUT, cancel);
        if let Err(e) = hello {
            stop(&mut child);
            let said = errors.lock().unwrap_or_else(|e| e.into_inner());
            let line = said.lines().find(|l| l.contains("FATAL") || l.contains("sandbox")).or(said.lines().last()).unwrap_or("");
            let why = if e == cdp::Error::Closed { "it ended at once".into() } else { e.to_string() };
            return Err(failed(&format!("{why}. {}", line.chars().take(300).collect::<String>())));
        }
        Ok(Chrome { child: Mutex::new(child), connection, dir, _lock: lock })
    }

    /// Where screenshots and PDFs go: only this user can read it, and it goes away with the browser.
    pub fn folder(&self) -> &Path {
        &self.dir
    }

    /// Ends Chrome and removes its profile. Blocks for a few seconds at most.
    pub fn close(&self) {
        let _ = self.connection.call("", "Browser.close", serde_json::json!({}), Duration::from_secs(2), &Cancel::default());
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + Duration::from_secs(3);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Also when it ended by itself: helper processes can outlive it.
        platform::kill_tree(child.id(), true);
        let _ = child.kill();
        let _ = child.wait();
        for _ in 0..20 {
            if fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Chrome writes the port it took and the path into its profile. Unlike a pipe, the port is open to
/// other programs on this computer (not to web pages: Chrome refuses their origins).
fn connect(profile: &Path, child: &mut Child, cancel: &Cancel) -> Result<cdp::Transport, String> {
    let until = Instant::now() + START_TIMEOUT;
    loop {
        let text = fs::read_to_string(profile.join("DevToolsActivePort")).unwrap_or_default();
        if let Some((port, path)) = text.split_once('\n').and_then(|(port, path)| Some((port.trim().parse().ok()?, path.trim()))) {
            return cdp::socket(port, path);
        }
        // On Linux and macOS the launcher can hand over to another process and end well.
        let ended = matches!(child.try_wait(), Ok(Some(status)) if !status.success());
        if ended || cancel.is_cancelled() || Instant::now() > until {
            return Err("Could not start the browser: it did not open its debugging port".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}
