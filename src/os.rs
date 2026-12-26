//! Everything that works differently on macOS, Windows and Linux.

use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// What people call this kind of computer's file manager.
pub const SHOW_FILE: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else if cfg!(windows) {
    "Show in Explorer"
} else {
    "Show in Files"
};
pub const RECORD_KEY: &str = if cfg!(target_os = "macos") { "⌘R" } else { "Ctrl+R" };

/// Where to look for a program besides the PATH. Apps opened from Finder don't get Homebrew's.
fn places() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    // Next to Camkeep, so that a build can bring its own ffmpeg.
    v.extend(std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())));
    if cfg!(windows) {
        v.extend(dirs::data_local_dir().map(|d| d.join(r"Microsoft\WinGet\Links")));
        v.push(r"C:\ffmpeg\bin".into());
    } else {
        v.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    }
    v
}

pub fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path).chain(places()).map(|d| d.join(&file)).find(|p| p.is_file())
}

/// ffprobe comes with ffmpeg everywhere.
pub fn how_to_install() -> &'static str {
    if cfg!(target_os = "macos") {
        "Run: brew install ffmpeg"
    } else if cfg!(windows) {
        "Run: winget install ffmpeg"
    } else {
        "Install it with your package manager, for example: sudo apt install ffmpeg"
    }
}

/// With an external drive unplugged, creating the folder would quietly fill
/// the computer's own disk instead.
pub fn check_storage(path: &Path) -> Result<()> {
    if let Some(drive) = drive_of(path) {
        if !connected(&drive) {
            bail!("the drive \"{}\" isn't connected", drive.file_name().map_or(drive.display().to_string(), |n| n.to_string_lossy().into()));
        }
    }
    Ok(())
}

/// The folder where an external drive appears, if `path` is on one.
#[cfg(unix)]
fn drive_of(path: &Path) -> Option<PathBuf> {
    // How many names follow: on Linux the user's name comes before the drive's.
    let places: &[(&str, usize)] =
        if cfg!(target_os = "macos") { &[("/Volumes", 1)] } else { &[("/media", 2), ("/run/media", 2)] };
    let (root, rest, names) = places.iter().find_map(|(root, n)| Some((root, path.strip_prefix(root).ok()?, n)))?;
    Some(Path::new(root).join(rest.components().take(*names).collect::<PathBuf>()))
}

#[cfg(unix)]
fn connected(drive: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(parent) = drive.parent() else { return false };
    drive.is_symlink() || matches!((drive.metadata(), parent.metadata()), (Ok(d), Ok(p)) if d.dev() != p.dev())
}

#[cfg(windows)]
fn drive_of(path: &Path) -> Option<PathBuf> {
    path.ancestors().last().filter(|p| p.is_absolute()).map(Path::to_path_buf)
}

#[cfg(windows)]
fn connected(drive: &Path) -> bool {
    drive.exists()
}

#[cfg(unix)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` ends with a zero byte, and `s` is only read after the call filled it.
    let s = unsafe { (libc::statvfs(path.as_ptr(), s.as_mut_ptr()) == 0).then(|| s.assume_init())? };
    #[allow(clippy::unnecessary_cast)] // the types differ between systems
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(windows)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: `path` ends with a zero, and the two results we don't want may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Writes a file only this user can read. On Windows the settings folder already belongs to the user alone.
pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("tmp");
    // The permissions only count for a new file.
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    Ok(std::fs::rename(&tmp, path)?)
}

/// Settings every program we start needs.
pub fn quiet(c: &mut Command) {
    #[cfg(windows)]
    {
        // Otherwise a black window opens for each one.
        std::os::windows::process::CommandExt::creation_flags(c, windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = c;
}

/// Asks a program we started to finish. Rust's own `kill` stops it at once,
/// which would cut the recording short, so this asks the system directly.
///
/// Windows has no such request, so there it is stopped. Recordings are written in pieces, so
/// only the last moment is lost. Recordings of CP Plus cameras end by closing the pipe instead.
pub fn interrupt(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        #[cfg(unix)]
        // SAFETY: a plain system call. The program hasn't been waited for yet,
        // so its number can't have been given to another one.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        #[cfg(windows)]
        let _ = child.kill();
    }
}

pub use guard::Guard;

/// Stops a program if Camkeep crashes or is force-quit, when no `Drop` code runs.
/// Otherwise a recorder nobody can see would go on filling the disk.
/// While it lives, the computer doesn't fall asleep.
#[cfg(unix)]
mod guard {
    use anyhow::{Context, Result};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    /// A tiny shell that waits on a pipe only we hold open. The system closes
    /// that pipe when Camkeep ends for any reason, and then the shell asks the program to stop.
    pub struct Guard(pub(super) Child);

    impl Guard {
        pub fn watch(child: &Child) -> Result<Self> {
            let guard = Command::new("/bin/sh")
                .args(["-c", "read -r _; kill -TERM \"$1\"", "camkeep-guard", &child.id().to_string()])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0) // so Ctrl-C in a terminal doesn't stop the guard first
                .spawn()
                .context("can't start the guard")?;
            keep_awake(child);
            Ok(Self(guard))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            // Stop the shell before its pipe closes: its program is already gone.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn keep_awake(child: &Child) {
        let id = child.id().to_string();
        let mut c;
        if cfg!(target_os = "macos") {
            c = Command::new("/usr/bin/caffeinate");
            c.args(["-i", "-w", &id]);
        } else {
            c = Command::new("systemd-inhibit");
            c.args(["--what=idle:sleep", "--who=Camkeep", "--why=Recording a camera", "tail", "-f", "/dev/null", "--pid", &id]);
        }
        // Not every Linux has it. Recording works without.
        if let Ok(mut c) = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            std::thread::spawn(move || c.wait());
        }
    }
}

#[cfg(windows)]
mod guard {
    use anyhow::{bail, Result};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::sync::mpsc;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};

    /// A "job" that Windows ends, together with its programs, when nobody holds it any more.
    pub struct Guard {
        _job: OwnedHandle,
        _awake: mpsc::Sender<()>,
    }

    impl Guard {
        pub fn watch(child: &Child) -> Result<Self> {
            // SAFETY: the handles are valid for the calls, and `limits` is what this kind of information needs.
            let job = unsafe {
                let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if raw.is_null() {
                    bail!("can't start the guard");
                }
                let job = OwnedHandle::from_raw_handle(raw as _);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = std::mem::size_of_val(&limits) as u32;
                let set = SetInformationJobObject(raw, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
                if set == 0 || AssignProcessToJobObject(raw, child.as_raw_handle() as _) == 0 {
                    bail!("can't start the guard");
                }
                job
            };
            // Windows ties this wish to a thread, so one waits here until the guard is dropped.
            let (awake, dropped) = mpsc::channel::<()>();
            std::thread::spawn(move || {
                // SAFETY: a plain system call.
                unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                let _ = dropped.recv();
            });
            Ok(Self { _job: job, _awake: awake })
        }
    }
}

/// While it lives, the computer doesn't fall asleep. Keep it on the thread that made it.
#[cfg(unix)]
pub struct Awake(Option<Child>);

#[cfg(unix)]
impl Awake {
    pub fn start(why: &str) -> Self {
        use std::process::Stdio;
        // `cat` ends when Camkeep closes its pipe or is gone, and the wish ends with it.
        let mut c;
        if cfg!(target_os = "macos") {
            c = Command::new("/usr/bin/caffeinate");
            c.args(["-i", "/bin/cat"]);
        } else {
            c = Command::new("systemd-inhibit");
            c.args(["--what=idle:sleep", "--who=Camkeep", &format!("--why={why}"), "cat"]);
        }
        // Not every Linux has it. Everything works without.
        Self(c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok())
    }
}

#[cfg(unix)]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            drop(c.stdin.take());
            let _ = c.wait();
        }
    }
}

#[cfg(windows)]
pub struct Awake;

#[cfg(windows)]
impl Awake {
    pub fn start(_why: &str) -> Self {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
        // SAFETY: a plain system call.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        Self
    }
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
        // SAFETY: a plain system call.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// macOS slows down apps that nobody sees. Downloads and recordings go on then, so ask it not to.
/// The computer may still fall asleep, see [`Awake`].
pub fn full_speed_when_hidden() {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        let why = NSString::from_str("Recording and downloading in the background");
        let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep;
        // It holds until the returned object is dropped, so never drop it.
        std::mem::forget(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &why));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unplugged_drive_is_refused() {
        let gone = if cfg!(target_os = "macos") {
            "/Volumes/no such drive/Camkeep"
        } else if cfg!(windows) {
            r"B:\Camkeep"
        } else {
            "/media/me/no such drive/Camkeep"
        };
        assert!(check_storage(Path::new(gone)).is_err());
        assert!(check_storage(&std::env::temp_dir().join("Camkeep")).is_ok());
    }

    #[test]
    fn knows_the_free_space() {
        assert!(free_space(&std::env::temp_dir()).is_some_and(|n| n > 0));
        assert!(free_space(Path::new("/no/such/folder")).is_none());
    }

    #[test]
    fn private_files_are_private() {
        let file = std::env::temp_dir().join(format!("camkeep-private-{}", std::process::id())).join("x");
        write_private(&file, b"one").unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&file.metadata().unwrap().permissions()) & 0o777, 0o600);
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keeps_the_computer_awake_only_while_needed() {
        let awake = Awake::start("test");
        let id = awake.0.as_ref().unwrap().id().to_string();
        let held = || {
            let out = Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains(&format!("on behalf of '/bin/cat' (pid {id})"))
        };
        let soon = |wanted: bool| (0..50).any(|_| held() == wanted || { std::thread::sleep(std::time::Duration::from_millis(50)); false });
        assert!(soon(true));
        drop(awake);
        assert!(soon(false));
    }

    #[cfg(unix)]
    #[test]
    fn guard_stops_the_program_when_its_pipe_closes() {
        use std::time::{Duration, Instant};
        let mut program = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let mut guard = Guard::watch(&program).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(program.try_wait(), Ok(None)));
        drop(guard.0.stdin.take()); // what the system does when Camkeep dies
        let start = Instant::now();
        program.wait().unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn guard_stops_the_program_when_it_is_gone() {
        let mut program = Command::new("ping").args(["-n", "30", "127.0.0.1"]).spawn().unwrap();
        let guard = Guard::watch(&program).unwrap();
        assert!(matches!(program.try_wait(), Ok(None)));
        let start = std::time::Instant::now();
        drop(guard); // Windows does the same when Camkeep dies
        program.wait().unwrap();
        assert!(start.elapsed().as_secs() < 5);
    }
}
