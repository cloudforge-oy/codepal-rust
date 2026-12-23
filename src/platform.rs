//! What differs between Linux, macOS and Windows: private files, process trees, finding programs.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;

/// Opens a file only this user can read. On Windows the folders CodePal writes to (the user's
/// profile and temp folder) already are private.
pub fn open_private(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options.open(path)
}

/// Creates a folder only this user can enter.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// A new private file in the temp folder; `create_new` refuses a planted path.
pub fn temp_file(prefix: &str, extension: &str) -> io::Result<(File, PathBuf)> {
    let path = std::env::temp_dir().join(format!("{prefix}-{}.{extension}", random_id()?));
    let file = open_private(OpenOptions::new().write(true).create_new(true), &path)?;
    Ok((file, path))
}

pub fn random_id() -> io::Result<String> {
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(id.iter().map(|b| format!("{b:02x}")).collect())
}

/// Makes the child, and what it starts, something [`kill_tree`] can end. Without a console window
/// on Windows.
pub fn own_tree(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(target_os = "macos")]
    if let Some(path) = search_path() {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// Ends a process started with [`own_tree`] and everything it started. `force` false asks politely
/// (on Windows there is no polite way for a program without a window).
pub fn kill_tree(pid: u32, force: bool) {
    // `kill` is POSIX, and the crate forbids unsafe code.
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args([if force { "-KILL" } else { "-TERM" }, "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(windows)]
    if force {
        let _ = own_tree(&mut Command::new("taskkill")).args(["/F", "/T", "/PID", &pid.to_string()]).output();
    }
}

/// The exit code, or 128 + the signal that ended the process.
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0);
    #[cfg(windows)]
    let signal = 0;
    status.code().unwrap_or(128 + signal)
}

/// `std::fs::canonicalize`, without the `\\?\` form Windows gives and many programs reject.
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    let plain = real.to_str().and_then(|p| p.strip_prefix(r"\\?\")).filter(|p| p.as_bytes().get(1) == Some(&b':')).map(PathBuf::from);
    Ok(plain.unwrap_or(real))
}

/// A program as the shell would find it. Windows starts only .exe files by bare name, but `npx`
/// and many others are .cmd files.
pub fn program(name: &str) -> PathBuf {
    if !cfg!(windows) || Path::new(name).components().count() > 1 || Path::new(name).extension().is_some() {
        return name.into();
    }
    on_path(&["exe", "cmd", "bat"].map(|ext| format!("{name}.{ext}"))).unwrap_or_else(|| name.into())
}

/// PATH. An app started from the Finder has a bare one without Homebrew or Node, so on macOS the
/// user's login shell is asked, once.
fn search_path() -> Option<std::ffi::OsString> {
    let own = std::env::var_os("PATH");
    // Started from a terminal, CodePal has the terminal's.
    if !cfg!(target_os = "macos") || std::env::var_os("TERM").is_some() {
        return own;
    }
    static PATH: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| login_path("-ilc").map(Into::into).or(own)).clone()
}

fn login_path(flags: &str) -> Option<String> {
    const MARK: &str = "CODEPAL-PATH:";
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let mut child = Command::new(shell)
        .args([flags, &format!("printf '\\n{MARK}%s\\n' \"$PATH\"")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Start-up files can wait for something; do without them then.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut out = child.stdout.take()?;
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = io::Read::read_to_end(&mut out, &mut text);
        let _ = tx.send(String::from_utf8_lossy(&text).into_owned());
    });
    let text = rx.recv_timeout(std::time::Duration::from_secs(5));
    let _ = child.kill();
    let _ = child.wait();
    text.ok()?.lines().find_map(|l| l.strip_prefix(MARK)).filter(|p| !p.is_empty()).map(str::to_owned)
}

/// The first of these file names found on PATH.
pub fn on_path(names: &[impl AsRef<Path>]) -> Option<PathBuf> {
    let path = search_path()?;
    std::env::split_paths(&path).flat_map(|dir| names.iter().map(move |n| dir.join(n))).find(|p| p.is_file())
}

/// Bash: Git Bash on Windows, in pi's search order.
pub fn bash() -> Result<PathBuf, String> {
    if !cfg!(windows) {
        return Ok("bash".into());
    }
    let git = ["ProgramFiles", "ProgramFiles(x86)"].into_iter().filter_map(std::env::var_os);
    git.map(|dir| Path::new(&dir).join(r"Git\bin\bash.exe"))
        .find(|p| p.is_file())
        .or_else(|| on_path(&["bash.exe"]))
        .ok_or_else(|| "Bash was not found. Install Git for Windows (https://git-scm.com/download/win).".into())
}

/// Today's date (UTC) as 2026-01-31.
pub fn today() -> String {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    date((seconds / 86_400) as i64)
}

/// The date a number of days after 1970-01-01.
fn date(days: i64) -> String {
    // Years that begin in March, so that the leap day comes last.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{:02}", doy - (153 * mp + 2) / 5 + 1)
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Where programs keep their settings for this user.
pub fn config_dir() -> PathBuf {
    let absolute = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(windows) {
        absolute("APPDATA").unwrap_or_else(|| home().join(r"AppData\Roaming"))
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        absolute("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn the_login_shell_knows_the_path() {
        assert!(super::login_path("-lc").unwrap().contains("/bin"));
    }

    #[test]
    fn dates() {
        for (days, date) in [(0, "1970-01-01"), (59, "1970-03-01"), (11_016, "2000-02-29"), (20_454, "2026-01-01"), (20_810, "2026-12-23")]
        {
            assert_eq!(super::date(days), date);
        }
    }
}
