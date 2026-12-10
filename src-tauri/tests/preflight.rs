//! Preflight helpers against synthetic temp dirs only: no real game config,
//! no engine invocation.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use edm::downloads::preflight::{foreign_engine_pid, preflight, probe_lock, writable_dir};

fn hold_exclusive_lock(path: &Path) -> fs::File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .expect("open lock file");
    // SAFETY: `file` owns a valid descriptor for the lock's lifetime.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    assert_eq!(rc, 0, "take flock: {}", std::io::Error::last_os_error());
    file
}

fn release_lock(file: &fs::File) {
    // SAFETY: same valid descriptor.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    assert_eq!(rc, 0, "release flock: {}", std::io::Error::last_os_error());
}

#[test]
fn held_lock_is_reported_and_release_clears_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lock_path = dir.path().join("installed.json.lock");
    let guard = hold_exclusive_lock(&lock_path);

    let error = probe_lock(dir.path()).expect_err("a held lock must be refused");
    assert!(
        error.contains("locked"),
        "refusal must name the lock: {error}"
    );

    release_lock(&guard);
    probe_lock(dir.path()).expect("released lock passes");
}

#[test]
fn lock_probe_creates_but_never_writes_the_lock_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    probe_lock(dir.path()).expect("free config dir passes");
    let lock_path = dir.path().join("installed.json.lock");
    assert!(lock_path.is_file(), "probe must leave the lock file");
    assert_eq!(
        fs::metadata(&lock_path).expect("stat lock file").len(),
        0,
        "probe must not write engine state"
    );
    assert!(
        !dir.path().join("installed.json").exists(),
        "probe must never create installed.json"
    );
}

#[test]
fn read_only_dir_is_not_writable() {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skip: root can write to a read-only directory");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))
        .expect("chmod read-only");
    assert!(!writable_dir(dir.path()), "0o555 must not be writable");
    let error = preflight(dir.path()).expect_err("read-only dir must be refused");
    assert!(
        error.contains("not writable"),
        "refusal must say why: {error}"
    );
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755))
        .expect("restore permissions for cleanup");
}

/// Kills and reaps the fake engine even when an assertion panics.
struct FakeEngine(Child);

impl Drop for FakeEngine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn foreign_engine_with_the_same_config_is_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    let symlink_path = dir.path().join("legendary-sleeper");
    symlink("/bin/sleep", &symlink_path).expect("symlink fake engine");

    let child = Command::new(&symlink_path)
        .arg("5")
        .env("LEGENDARY_CONFIG_PATH", dir.path())
        .spawn()
        .expect("spawn fake engine");
    let pid = child.id();
    let fake = FakeEngine(child);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if foreign_engine_pid(dir.path()) == Some(pid) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fake engine pid {pid} with {} was not detected",
            dir.path().display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let error = preflight(dir.path()).expect_err("a foreign engine must be refused");
    assert!(
        error.contains(&pid.to_string()),
        "refusal must name the foreign pid: {error}"
    );
    drop(fake);
    assert_eq!(
        foreign_engine_pid(dir.path()),
        None,
        "killed fake engine must stop matching"
    );
}

#[test]
fn unrelated_process_without_the_config_is_not_matched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let child = Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .expect("spawn unrelated process");
    let fake = FakeEngine(child);
    assert_eq!(
        foreign_engine_pid(dir.path()),
        None,
        "a process without LEGENDARY_CONFIG_PATH must not match"
    );
    drop(fake);
}
