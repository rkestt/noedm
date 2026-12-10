//! Pre-spawn checks for an engine invocation: config writability, the engine
//! lock file and foreign engine processes sharing the same config.
//!
//! Everything here is read-only: `flock` is taken with `LOCK_NB` and released
//! immediately, and the lock file is created only if the engine has not done so
//! yet. Its content is never read or written, and `installed.json` is never
//! touched.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// Engine detected, config writable, lock free, no foreign engine on it.
pub fn preflight(config_dir: &Path) -> Result<(), String> {
    if !writable_dir(config_dir) {
        return Err(format!("{} is not writable", config_dir.display()));
    }
    probe_lock(config_dir)?;
    if let Some(pid) = foreign_engine_pid(config_dir) {
        return Err(format!(
            "legendary pid {pid} already uses {}",
            config_dir.display()
        ));
    }
    Ok(())
}

/// `access(2)` with `W_OK`; no file is created or modified.
pub fn writable_dir(path: &Path) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string for the call, and
    // `access` retains nothing.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

/// `flock(LOCK_EX|LOCK_NB)` on `<config>/installed.json.lock`, released at
/// once. The file is created if the engine has not created it yet; its content
/// is never read or written.
pub fn probe_lock(config_dir: &Path) -> Result<(), String> {
    let path = config_dir.join("installed.json.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    // SAFETY: `file` owns a valid descriptor for the duration of both calls.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "{} is locked by another engine ({err})",
            path.display()
        ));
    }
    // SAFETY: same valid descriptor; releases the probe lock immediately.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    Ok(())
}

/// A running `legendary` process whose config is `config_dir`, if any.
///
/// `argv[0]`'s basename must start with `legendary` and the process
/// environment must carry a matching `LEGENDARY_CONFIG_PATH`. Processes whose
/// `/proc` entries are unreadable are skipped.
pub fn foreign_engine_pid(config_dir: &Path) -> Option<u32> {
    let own = std::process::id();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        let matches_config = environ.split(|byte| *byte == 0).any(|variable| {
            variable
                .strip_prefix(b"LEGENDARY_CONFIG_PATH=")
                .is_some_and(|value| Path::new(OsStr::from_bytes(value)) == config_dir)
        });
        if !matches_config {
            continue;
        }
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let is_engine = cmdline.split(|byte| *byte == 0).any(|argument| {
            String::from_utf8_lossy(argument)
                .rsplit('/')
                .next()
                .is_some_and(|name| name.starts_with("legendary"))
        });
        if is_engine {
            return Some(pid);
        }
    }
    None
}
