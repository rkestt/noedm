//! P1 reliability behaviour against fake shell engines: stderr-tail
//! classification wired into the job pump, the stall watchdog, the bounded
//! tail ring, setsid spawning and verified group cleanup. No real
//! legendary command runs.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edm::downloads::job::{JobManager, JobSpawn, NoopSink, StartOptions};
use edm::downloads::queue::{EnqueueSpec, Queue};
use edm::downloads::supervisor::{
    classify_failure, cleanup_group_verified, FailureClass, SpawnSpec, Supervisor,
};
use edm::engine::legendary::LegendaryCli;
use edm::persistence::db::Db;
use edm::persistence::migrations::migrate;
use edm::persistence::repo::{self, JobRow};
use edm::proxy::bucket::SharedBucket;
use edm::proxy::listener::{start as start_proxy, ProxyConfig};

const PROGRESS_BLOCK: &str = r#"printf '= Progress: 1.00% (1/100), Running for 00:00:01, ETA: 00:00:09\n' >&2
printf ' - Downloaded: 1.00 MiB, Written: 1.00 MiB\n' >&2
printf ' - Cache usage: 1.00 MiB, active tasks: 4\n' >&2
printf ' + Download\t- 1.00 MiB/s (raw) / 1.00 MiB/s (decompressed)\n' >&2
printf ' + Disk\t- 1.00 MiB/s (write) / 0.00 MiB/s (read)\n' >&2
"#;

static SCRIPT_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn write_script(dir: &Path, label: &str, script: &str) -> PathBuf {
    let path = dir.join(format!(
        "legendary-{label}-{}-{}",
        std::process::id(),
        SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = File::create(&path).expect("create fake engine");
    file.write_all(script.as_bytes()).expect("write fake engine");
    file.sync_all().expect("sync fake engine");
    drop(file);
    let mut permissions = fs::metadata(&path).expect("stat fake engine").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("chmod fake engine");
    path
}

fn fake_engine(dir: &Path, label: &str, body: &str) -> LegendaryCli {
    let binary = write_script(dir, label, body);
    LegendaryCli::new(&binary, dir.join("config"))
}

fn spawn_spec(engine: LegendaryCli) -> SpawnSpec {
    SpawnSpec {
        engine,
        argv: Vec::new(),
        extra_env: Vec::new(),
        limit_bytes_per_s: None,
        install_dir: None,
    }
}

/// Live (non-zombie) member pids of `pgid`.
fn live_members(pgid: i32) -> Vec<i32> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return found;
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
        let Some(close) = stat.rfind(')') else { continue };
        let mut fields = stat[close + 1..].split_whitespace();
        let Some(state) = fields.next().and_then(|value| value.chars().next()) else {
            continue;
        };
        let _ppid = fields.next();
        let Ok(pgrp) = fields.next().and_then(|value| value.parse::<i32>().ok()).ok_or(()) else {
            continue;
        };
        if pgrp == pgid && !matches!(state, 'Z' | 'X' | 'x') {
            found.push(pid);
        }
    }
    found
}

struct Fixture {
    _dir: tempfile::TempDir,
    db: Arc<Db>,
    manager: JobManager,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open(dir.path().join("edm.sqlite3")).expect("open"));
    migrate(&db).expect("migrate");
    let manager = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
    Fixture {
        _dir: dir,
        db,
        manager,
    }
}

/// Enqueue, claim, spawn the fake engine and complete the start, mirroring
/// the command layer's launch path.
async fn launch(fixture: &mut Fixture, engine: LegendaryCli) -> String {
    let spec = EnqueueSpec::new(
        "Fortnite",
        engine.binary.clone(),
        engine.config_dir.clone(),
        vec![OsString::from("update"), OsString::from("Fortnite")],
    );
    let job_id = fixture.manager.enqueue(&spec).expect("enqueue");
    fixture
        .manager
        .start_next()
        .expect("start_next")
        .expect("claimed");
    let bucket = Arc::new(SharedBucket::new(0));
    fixture
        .manager
        .begin_start_with_id(
            job_id.clone(),
            "Fortnite".to_string(),
            StartOptions::default(),
            None,
            vec![OsString::from("update")],
            Arc::clone(&bucket),
        )
        .expect("begin");
    let proxy = start_proxy(bucket, ProxyConfig::default())
        .await
        .expect("proxy");
    let supervisor = Supervisor::spawn(spawn_spec(engine)).expect("spawn");
    if let Ok(ticks) = supervisor.start_ticks() {
        fixture
            .manager
            .record_spawn_pgid(&job_id, supervisor.pgid(), ticks);
    }
    fixture
        .manager
        .complete_start(JobSpawn { proxy, supervisor });
    job_id
}

fn row(fixture: &Fixture, job_id: &str) -> JobRow {
    Queue::new(Arc::clone(&fixture.db))
        .get(job_id)
        .expect("get")
        .expect("present")
}

/// Pump until `done` holds for the persisted row (bounded).
fn pump_until(
    fixture: &mut Fixture,
    job_id: &str,
    done: impl Fn(&JobRow) -> bool,
) -> JobRow {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        fixture.manager.pump(job_id);
        let current = row(fixture, job_id);
        if done(&current) {
            return current;
        }
        assert!(Instant::now() < deadline, "job never settled: {current:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn pump_classifies_a_transient_tail_into_recovering_with_backoff_and_exit() {
    let mut fixture = fixture();
    let dir = fixture._dir.path().to_path_buf();
    let body = format!(
        "#!/bin/sh\n{PROGRESS_BLOCK}printf 'Connection reset by peer\\n' >&2\nexit 3\n"
    );
    let engine = fake_engine(&dir, "transient", &body);
    let job_id = launch(&mut fixture, engine).await;

    let before = repo::now_ms();
    let settled = pump_until(&mut fixture, &job_id, |row| row.state == "RECOVERING");
    assert_eq!(settled.exit_code, Some(3), "exit code persisted at termination");
    assert_eq!(settled.attempt, 0);
    let due = settled.next_attempt_at.expect("backoff scheduled");
    assert!(
        due >= before + 14_000 && due <= before + 20_000,
        "next_attempt_at {due} should be about 15 s after the failure (before={before})"
    );
    assert_eq!(settled.error_class.as_deref(), Some("transient"));
    assert_eq!(
        fixture.manager.job_status().state,
        "IDLE",
        "the in-memory job is released so the driver can promote the row"
    );
}

#[tokio::test]
async fn pump_classifies_a_permanent_tail_into_failed_with_exit() {
    let mut fixture = fixture();
    let dir = fixture._dir.path().to_path_buf();
    let engine = fake_engine(
        &dir,
        "permanent",
        "#!/bin/sh\nprintf 'Permission denied: /games\\n' >&2\nexit 1\n",
    );
    let job_id = launch(&mut fixture, engine).await;

    let settled = pump_until(&mut fixture, &job_id, |row| row.state == "FAILED");
    assert_eq!(settled.exit_code, Some(1));
    assert_eq!(settled.error_class.as_deref(), Some("engine_failed"));
    assert_eq!(settled.next_attempt_at, None);
    assert_eq!(settled.attempt, 0, "permanent failures never retry");
}

#[tokio::test]
async fn stall_watchdog_cancels_a_silent_engine_and_schedules_a_transient_retry() {
    let mut fixture = fixture();
    fixture
        .manager
        .set_stall_threshold_for_test(Duration::from_millis(300));
    let dir = fixture._dir.path().to_path_buf();
    let body = format!("#!/bin/sh\n{PROGRESS_BLOCK}while :; do sleep 1; done\n");
    let engine = fake_engine(&dir, "stall", &body);
    let job_id = launch(&mut fixture, engine).await;
    let pgid = row(&fixture, &job_id).pgid.expect("pgid recorded");

    let before = repo::now_ms();
    let settled = pump_until(&mut fixture, &job_id, |row| row.state == "RECOVERING");
    assert!(
        settled.exit_code.is_some() || settled.exit_signal.is_some(),
        "stall termination persisted: {settled:?}"
    );
    let due = settled.next_attempt_at.expect("backoff scheduled");
    assert!(
        due >= before + 14_000 && due <= before + 25_000,
        "stall retry due in about 15 s, got offset {} ms",
        due - before
    );
    assert!(
        live_members(pgid).is_empty(),
        "stall ladder left group {pgid} alive"
    );
}

#[test]
fn stderr_tail_ring_is_bounded_and_classifies_the_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "#!/bin/sh\ni=1\nwhile [ \"$i\" -le 250 ]; do printf 'line %s\\n' \"$i\" >&2; i=$((i+1)); done\nprintf 'Connection reset by peer\\n' >&2\nexit 3\n";
    let engine = fake_engine(dir.path(), "tail", body);
    let handle = Supervisor::spawn(spawn_spec(engine)).expect("spawn");
    let termination = handle.wait().expect("wait");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let tail = handle.stderr_tail();
        if tail.len() == 200 {
            assert_eq!(tail[0], "line 52", "ring keeps only the last 200 lines");
            assert_eq!(tail[199], "Connection reset by peer");
            break;
        }
        assert!(Instant::now() < deadline, "tail never filled: {} lines", tail.len());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        handle.classify_termination(termination),
        FailureClass::Transient
    );
    assert_eq!(classify_failure("Authentication failed"), FailureClass::Permanent);
}

#[test]
fn spawn_is_a_session_leader_and_verified_cleanup_checks_start_ticks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let engine = fake_engine(dir.path(), "session", "#!/bin/sh\nwhile :; do sleep 1; done\n");
    let handle = Supervisor::spawn(spawn_spec(engine)).expect("spawn");
    let pid = handle.pid() as i32;
    assert_eq!(edm::downloads::supervisor::group_and_start_ticks(pid), {
        let ticks = handle.start_ticks().expect("ticks");
        Some((pid, ticks))
    });

    // Wrong start ticks: the group must not be signalled.
    cleanup_group_verified(handle.pgid(), 42);
    assert!(
        !live_members(handle.pgid()).is_empty(),
        "unverified cleanup signalled a mismatched group"
    );

    // Correct ticks: the group is terminated.
    cleanup_group_verified(handle.pgid(), handle.start_ticks().expect("ticks"));
    assert!(
        live_members(handle.pgid()).is_empty(),
        "verified cleanup left the group alive"
    );
    let _ = handle.wait();
}
