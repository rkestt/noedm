//! Supervisor behaviour against fake shell engines: spawn, progress, pause,
//! resume, the cancel ladder and exit classification.
//!
//! Fake engines are shell scripts in a tempdir; no real game command runs.

use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use edm::downloads::supervisor::{SpawnSpec, Supervisor, SupervisorHandle};
use edm::engine::legendary::LegendaryCli;
use edm::engine::output::parser::ProgressEvent;
use edm::error::EdmError;

/// A progress block in legendary's exact stderr shape.
const PROGRESS_BLOCK: &str = r#"printf '= Progress: 1.00% (1/100), Running for 00:00:01, ETA: 00:00:09\n' >&2
printf ' - Downloaded: 1.00 MiB, Written: 1.00 MiB\n' >&2
printf ' - Cache usage: 1.00 MiB, active tasks: 4\n' >&2
printf ' + Download\t- 1.00 MiB/s (raw) / 1.00 MiB/s (decompressed)\n' >&2
printf ' + Disk\t- 1.00 MiB/s (write) / 0.00 MiB/s (read)\n' >&2
"#;

/// Distinguishes scripts written by parallel tests inside one process.
static SCRIPT_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Write `script` to a unique executable file under `dir`.
///
/// The file is written, synced and closed before `chmod`, and its name carries
/// the test label plus a counter, so parallel tests never share a path and
/// never exec a file another thread still holds open for writing. Mirrors
/// `engine::legendary::test_support::write_script`.
fn write_script(dir: &Path, label: &str, script: &str) -> PathBuf {
    let path = dir.join(format!(
        "legendary-{label}-{}-{}",
        std::process::id(),
        SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = File::create(&path).expect("create fake engine");
    file.write_all(script.as_bytes())
        .expect("write fake engine");
    file.sync_all().expect("sync fake engine");
    drop(file);

    let mut permissions = fs::metadata(&path)
        .expect("stat fake engine")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("chmod fake engine");
    path
}

fn fake_engine(dir: &Path, label: &str, body: &str) -> LegendaryCli {
    let binary = write_script(dir, label, body);
    LegendaryCli::new(&binary, dir.join("config"))
}

/// Retry `op` while it fails with `ETXTBSY`, with a short bounded backoff.
/// Any other error is returned immediately.
fn retry_on_etxtbsy<T>(mut op: impl FnMut() -> Result<T, EdmError>) -> Result<T, EdmError> {
    let mut last = None;
    for attempt in 0..6u64 {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) if is_etxtbsy(&err) => {
                last = Some(err);
                std::thread::sleep(Duration::from_millis(5 + attempt * 10));
            }
            Err(err) => return Err(err),
        }
    }
    Err(last.expect("retry loop runs at least once"))
}

fn is_etxtbsy(err: &EdmError) -> bool {
    matches!(err, EdmError::Io(io) if io.raw_os_error() == Some(libc::ETXTBSY))
}

fn spec(engine: LegendaryCli) -> SpawnSpec {
    SpawnSpec {
        engine,
        argv: Vec::new(),
        extra_env: Vec::new(),
        limit_bytes_per_s: None,
        install_dir: None,
    }
}

/// Spawn with bounded ETXTBSY retries; every other error fails the test.
fn spawn_engine(engine: LegendaryCli) -> SupervisorHandle {
    retry_on_etxtbsy(|| Supervisor::spawn(spec(engine.clone()))).expect("spawn fake engine")
}

/// Live (non-zombie) members of `pgid` and their `/proc` state character.
fn members(pgid: i32) -> Vec<(i32, char)> {
    let mut found = Vec::new();
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return found,
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let Some(rest) = stat.get(close + 1..) else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let Some(state) = fields.next().and_then(|value| value.chars().next()) else {
            continue;
        };
        let _ppid = fields.next();
        let pgrp: i32 = match fields.next().and_then(|value| value.parse().ok()) {
            Some(pgrp) => pgrp,
            None => continue,
        };
        if pgrp == pgid && !matches!(state, 'Z' | 'X' | 'x') {
            found.push((pid, state));
        }
    }
    found
}

fn wait_for_members(handle: &SupervisorHandle, minimum: usize) -> Vec<(i32, char)> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let found = members(handle.pgid());
        if found.len() >= minimum {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "process group {} never reached {minimum} live members",
            handle.pgid()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn progress_engine(dir: &Path) -> LegendaryCli {
    let body = format!(
        "#!/bin/sh\ni=0\nwhile [ \"$i\" -lt 5 ]; do\n{PROGRESS_BLOCK}sleep 0.1\ni=$((i+1))\ndone\nexit 0\n"
    );
    fake_engine(dir, "progress", &body)
}

fn long_running_engine(dir: &Path) -> LegendaryCli {
    let body = format!(
        "#!/bin/sh\ni=0\nwhile [ \"$i\" -lt 200 ]; do\n{PROGRESS_BLOCK}sleep 0.1\ni=$((i+1))\ndone\nexit 0\n"
    );
    fake_engine(dir, "long-running", &body)
}

fn stubborn_engine(dir: &Path) -> LegendaryCli {
    fake_engine(
        dir,
        "stubborn",
        "#!/bin/sh\ntrap '' INT TERM\nwhile :; do\nsleep 1\ndone\n",
    )
}

#[test]
fn spawns_in_own_group_and_reports_exit_code_zero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut handle = spawn_engine(progress_engine(dir.path()));

    assert_eq!(handle.pgid(), handle.pid() as i32);
    assert!(handle.start_ticks().expect("start time") > 0);
    assert!(handle.limit_bytes_per_s().is_none());
    assert!(handle.install_dir().is_none());

    let event = {
        let receiver = handle.progress_rx();
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("first parsed progress sample")
    };
    match event {
        ProgressEvent::Sample(sample) => {
            assert_eq!(sample.percent, Some(1.0));
            assert_eq!(sample.downloaded_mib, Some(1.0));
            assert_eq!(sample.active_tasks, Some(4));
        }
    }

    let termination = handle.wait().expect("wait for the fake engine");
    assert_eq!(termination.code, Some(0));
    assert_eq!(termination.signal, None);
    assert!(termination.success());
    assert!(members(handle.pgid()).is_empty());
}

#[test]
fn pause_stops_every_member_and_resume_revives_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = spawn_engine(long_running_engine(dir.path()));
    wait_for_members(&handle, 1);

    handle.pause().expect("pause must stop every member");
    assert!(handle.is_paused());
    let stopped = members(handle.pgid());
    assert!(!stopped.is_empty(), "paused group has no members");
    for (pid, state) in &stopped {
        assert!(
            matches!(state, 'T' | 't'),
            "pid {pid} is {state}, expected stopped"
        );
    }

    handle.resume().expect("resume");
    assert!(!handle.is_paused());
    let running = members(handle.pgid());
    assert!(
        running.iter().all(|(_, state)| !matches!(state, 'T' | 't')),
        "members still stopped after resume: {running:?}"
    );

    handle.cancel().expect("cancel");
    assert!(members(handle.pgid()).is_empty(), "group survived cancel");
}

#[test]
fn cancel_ladder_never_leaves_a_member_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = spawn_engine(long_running_engine(dir.path()));
    wait_for_members(&handle, 1);

    let termination = handle.cancel().expect("cancel ladder");
    assert!(
        members(handle.pgid()).is_empty(),
        "cancel left members of group {} alive",
        handle.pgid()
    );
    assert!(
        termination.code.is_some() || termination.signal.is_some(),
        "cancelled child has no classification: {termination:?}"
    );
}

#[test]
fn stubborn_engine_ignoring_int_and_term_is_killed_within_the_ladder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = spawn_engine(stubborn_engine(dir.path()));
    wait_for_members(&handle, 1);

    let started = Instant::now();
    let termination = handle.cancel().expect("cancel ladder");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(9),
        "ladder took {elapsed:?}, expected about 7 s"
    );
    assert!(members(handle.pgid()).is_empty(), "SIGKILL left members");
    assert_eq!(
        termination.signal,
        Some(libc::SIGKILL),
        "expected a signal classification, got {termination:?}"
    );
    assert!(!termination.success());
}

#[test]
fn dropping_the_handle_leaves_no_group_behind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pgid = {
        let handle = spawn_engine(stubborn_engine(dir.path()));
        wait_for_members(&handle, 1);
        handle.pgid()
    };
    assert!(
        members(pgid).is_empty(),
        "drop left members of group {pgid} alive"
    );
}
