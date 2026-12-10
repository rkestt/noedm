//! Process supervision: spawn, signals, reaping and process-group bookkeeping.
//!
//! One [`SupervisorHandle`] owns exactly one engine process group. The child
//! is spawned from an argv array into its own process group
//! ([`CommandExt::process_group`]), so a terminal SIGINT reaches the parent
//! only. Every signal is sent to `-pgid`; a group that already disappeared
//! (`ESRCH`) is a success, never an error.
//!
//! No shell is involved and nothing here writes engine state files.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;

use crate::engine::legendary::LegendaryCli;
use crate::engine::output::parser::{ProgressEvent, ProgressParser};
use crate::error::{EdmError, Result};

/// Longest the SIGSTOP stability loop runs before it reverts with
/// [`EdmError::Other`].
const PAUSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval while scanning `/proc` and waiting for reaping.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Field index of `starttime` (field 22) once `state`, `ppid` and `pgrp`
/// (fields 3, 4, 5) are consumed; token 0 is `session` (field 6).
const STARTTIME_INDEX_AFTER_PGRP: usize = 16;

/// Environment variable legendary reads its config directory from.
const CONFIG_ENV: &str = "LEGENDARY_CONFIG_PATH";

/// Stderr lines kept for failure classification (memory only).
pub const STDERR_TAIL_LINES: usize = 200;

/// Cancellation ladder grace periods (ARCHITECTURE.md §3), shared by the
/// cancel command, the stall watchdog and application quit.
pub const CANCEL_INT_GRACE: Duration = Duration::from_secs(5);
pub const CANCEL_TERM_GRACE: Duration = Duration::from_secs(2);
pub const CANCEL_KILL_GRACE: Duration = Duration::from_secs(2);

/// Everything the supervisor needs to start one engine invocation.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub engine: LegendaryCli,
    /// argv array, built by [`crate::engine::argv`]; never a shell string.
    pub argv: Vec<OsString>,
    /// Environment overrides applied after the inherited environment.
    pub extra_env: Vec<(OsString, OsString)>,
    /// Bandwidth limit recorded with the job; `Some(0)` means unlimited.
    pub limit_bytes_per_s: Option<u64>,
    /// Install destination, recorded for bookkeeping and summarised by the CLI.
    pub install_dir: Option<PathBuf>,
}

/// Conservative failure classification from recorded engine output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// Worth one more attempt: network, CDN 5xx, timeout.
    Transient,
    /// Never retried automatically: auth, disk, config/lock, permission.
    Permanent,
}

/// Tokens that always mean "do not retry automatically".
const PERMANENT_TOKENS: &[&str] = &[
    "auth",
    "unauthorized",
    "forbidden",
    "permission",
    "denied",
    "no space",
    "disk full",
    "config",
    "lock",
    "read-only",
    "readonly",
    "invalid argument",
    "invalid argv",
    "unexpected argument",
    "unrecognized argument",
    "not found",
];

/// Tokens that mark a retryable network or CDN condition.
const TRANSIENT_TOKENS: &[&str] = &[
    "network",
    "timeout",
    "timed out",
    "temporarily",
    "connection",
    "reset by peer",
    "broken pipe",
    "dns",
    "http 500",
    "http 502",
    "http 503",
    "http 504",
    " 500 ",
    " 502 ",
    " 503 ",
    " 504 ",
    "rate limit",
    "too many requests",
    "econnreset",
    "etimedout",
    "tls handshake",
    "service unavailable",
    "could not resolve",
    "name resolution",
    "failed to resolve",
    "temporary failure in name resolution",
    "network is unreachable",
    "host unreachable",
    "unexpected eof",
];

/// Map engine output to a retry decision. Unknown text is `Permanent`, so a
/// failure is never retried on a guess.
pub fn classify_failure(output: &str) -> FailureClass {
    let text = output.to_ascii_lowercase();
    if PERMANENT_TOKENS.iter().any(|token| text.contains(token)) {
        return FailureClass::Permanent;
    }
    if TRANSIENT_TOKENS.iter().any(|token| text.contains(token)) {
        return FailureClass::Transient;
    }
    FailureClass::Permanent
}

/// True when `output` carries an explicit permanent-class token. Unlike
/// [`classify_failure`], unknown text is `false`: the stall watchdog uses
/// this so a merely silent engine (no error text at all) is transient,
/// while an engine that named an auth/disk/config cause stays permanent.
pub fn has_permanent_token(output: &str) -> bool {
    let text = output.to_ascii_lowercase();
    PERMANENT_TOKENS.iter().any(|token| text.contains(token))
}

/// Classify a terminated child from its exit status plus the stderr tail.
/// Success is not a failure (`Permanent`); any non-zero/signal outcome is
/// classified from the tail, and unknown text stays `Permanent`.
pub fn classify_termination(termination: Termination, tail: &str) -> FailureClass {
    if termination.success() {
        return FailureClass::Permanent;
    }
    classify_failure(tail)
}

/// How a supervised child ended: an exit code, a signal, or neither when the
/// process could not be observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Termination {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl Termination {
    /// Exit status 0 with no signal.
    pub fn success(self) -> bool {
        self.code == Some(0) && self.signal.is_none()
    }

    fn from_status(status: ExitStatus) -> Self {
        Self {
            code: status.code(),
            signal: status.signal(),
        }
    }
}

/// One `/proc/<pid>/stat` record, limited to the fields supervision needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcStat {
    state: char,
    pgrp: i32,
    start_ticks: u64,
}

impl ProcStat {
    /// Stopped by job control (`T`) or by a debugger (`t`).
    fn is_stopped(self) -> bool {
        matches!(self.state, 'T' | 't')
    }
}

/// Parse the fields of `/proc/<pid>/stat` that matter here.
///
/// `comm` (field 2) may contain spaces and parentheses, so parsing resumes
/// after the last `)`.
fn parse_proc_stat(text: &str) -> Option<ProcStat> {
    let close = text.rfind(')')?;
    let rest = text.get(close + 1..)?;
    let mut tokens = rest.split_whitespace();
    let state = tokens.next()?.chars().next()?;
    let _ppid = tokens.next()?;
    let pgrp: i32 = tokens.next()?.parse().ok()?;
    let mut start_ticks = 0u64;
    for (index, token) in tokens.enumerate() {
        if index == STARTTIME_INDEX_AFTER_PGRP {
            start_ticks = token.parse().ok()?;
            break;
        }
    }
    Some(ProcStat {
        state,
        pgrp,
        start_ticks,
    })
}

fn read_proc_stat(pid: i32) -> Option<ProcStat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(&text)
}

/// `(pgrp, start_ticks)` of `pid` right now, for pid-reuse verification.
pub fn group_and_start_ticks(pid: i32) -> Option<(i32, u64)> {
    let stat = read_proc_stat(pid)?;
    Some((stat.pgrp, stat.start_ticks))
}

/// Start ticks of the group leader `pgid` when `/proc/<pgid>/stat` still
/// reports itself as leader of `pgid`; otherwise `None`.
pub fn group_leader_start_ticks(pgid: i32) -> Option<u64> {
    let stat = read_proc_stat(pgid)?;
    (stat.pgrp == pgid).then_some(stat.start_ticks)
}

/// Re-verify immediately before signalling: the leader of `pgid` must still
/// carry the recorded start ticks.
fn leader_matches(pgid: i32, expected_start_ticks: u64) -> bool {
    group_leader_start_ticks(pgid) == Some(expected_start_ticks)
}

/// Live (non-zombie) members of `pgid` with their stat records.
///
/// Zombies are excluded: a reaped-later child is already dead and must not
/// keep a stability loop or a cancellation ladder waiting. An unreadable
/// `/proc` yields an empty list; callers treat that as "unavailable", never as
/// "everything stopped".
fn live_members(pgid: i32) -> Vec<(i32, ProcStat)> {
    let mut members = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return members;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let Some(stat) = read_proc_stat(pid) else {
            continue;
        };
        if stat.pgrp != pgid || matches!(stat.state, 'Z' | 'X' | 'x') {
            continue;
        }
        members.push((pid, stat));
    }
    members
}

/// Send `signal` to the whole group; `false` when the group is gone.
fn signal_group(pgid: i32, signal: Signal) -> bool {
    if pgid <= 0 {
        return false;
    }
    match killpg(Pid::from_raw(pgid), signal) {
        Ok(()) => true,
        Err(Errno::ESRCH) => false,
        Err(err) => {
            log::warn!("supervisor: signal {signal:?} to group {pgid} failed: {err}");
            false
        }
    }
}

/// Terminate a group left over from a previous run (startup reconciliation).
///
/// The caller must have matched the recorded pgid *and* start time before
/// calling: this function only knows the group id it is given. `SIGCONT`
/// first, because a paused group would not react to `SIGTERM`; then `SIGTERM`,
/// two seconds of grace, then `SIGKILL`. A vanished group is success.
pub fn cleanup_group(pgid: i32) {
    if pgid <= 0 || live_members(pgid).is_empty() {
        return;
    }
    signal_group(pgid, Signal::SIGCONT);
    signal_group(pgid, Signal::SIGTERM);
    let deadline = Instant::now() + CANCEL_TERM_GRACE;
    while !live_members(pgid).is_empty() && Instant::now() < deadline {
        std::thread::sleep(POLL_INTERVAL);
    }
    if !live_members(pgid).is_empty() {
        signal_group(pgid, Signal::SIGKILL);
    }
}

/// Like [`cleanup_group`], but re-verifies the leader's start ticks from
/// `/proc/<pgid>/stat` immediately before the first signal: a recycled pgid
/// (different start time) is never signalled.
pub fn cleanup_group_verified(pgid: i32, expected_start_ticks: u64) {
    if pgid <= 0 || live_members(pgid).is_empty() {
        return;
    }
    if !leader_matches(pgid, expected_start_ticks) {
        log::warn!(
            "supervisor: refusing to signal group {pgid}: leader start ticks \
             no longer match the recorded value (pid reuse?)"
        );
        return;
    }
    signal_group(pgid, Signal::SIGCONT);
    signal_group(pgid, Signal::SIGTERM);
    let deadline = Instant::now() + CANCEL_TERM_GRACE;
    while !live_members(pgid).is_empty() && Instant::now() < deadline {
        std::thread::sleep(POLL_INTERVAL);
    }
    if !live_members(pgid).is_empty() {
        signal_group(pgid, Signal::SIGKILL);
    }
}

/// Fire `SIGKILL` directly at a group; last resort when a ladder times out.
pub fn force_kill_group(pgid: i32) {
    signal_group(pgid, Signal::SIGKILL);
}

/// Spawns supervised engine processes. Stateless: every spawn returns its own
/// [`SupervisorHandle`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Supervisor;

impl Supervisor {
    /// Start `spec` in its own session with piped stdio.
    ///
    /// The actual fork runs on a dedicated long-lived spawn thread
    /// (ARCHITECTURE.md §3): `PR_SET_PDEATHSIG` fires when the *spawning
    /// thread* dies, so a short-lived caller thread would orphan the child
    /// the moment it returned.
    pub fn spawn(spec: SpawnSpec) -> Result<SupervisorHandle> {
        let (reply_tx, reply_rx) = mpsc::channel();
        spawn_sender()
            .send(SpawnRequest {
                spec,
                reply: reply_tx,
            })
            .map_err(|err| EdmError::Other(format!("supervisor: spawn thread is gone: {err}")))?;
        reply_rx
            .recv()
            .map_err(|err| EdmError::Other(format!("supervisor: spawn thread dropped: {err}")))?
    }
}

struct SpawnRequest {
    spec: SpawnSpec,
    reply: mpsc::Sender<Result<SupervisorHandle>>,
}

static SPAWN_SENDER: OnceLock<mpsc::Sender<SpawnRequest>> = OnceLock::new();

fn spawn_sender() -> mpsc::Sender<SpawnRequest> {
    SPAWN_SENDER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<SpawnRequest>();
            std::thread::Builder::new()
                .name("edm-spawn".to_string())
                .spawn(move || spawn_loop(rx))
                .expect("supervisor: cannot start the spawn thread");
            tx
        })
        .clone()
}

fn spawn_loop(rx: Receiver<SpawnRequest>) {
    while let Ok(request) = rx.recv() {
        let _ = request.reply.send(spawn_inner(request.spec));
    }
}

fn spawn_inner(spec: SpawnSpec) -> Result<SupervisorHandle> {
    let expected_parent = unsafe { libc::getpid() };
    let mut command = Command::new(&spec.engine.binary);
    command
        .args(&spec.argv)
        .env(CONFIG_ENV, &spec.engine.config_dir)
        .envs(spec.extra_env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // `setsid` must run before any `setpgid` would make this process a group
    // leader (a leader cannot setsid), so `process_group(0)` is not used:
    // setsid itself creates the new session with pgid == pid.
    //
    // SAFETY: the closure runs in the forked child before exec and only calls
    // async-signal-safe libc functions (setsid, prctl, getppid, _exit).
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT as usize, 0, 0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != expected_parent {
                libc::_exit(0);
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    let pgid = pid as i32;
    let start_ticks = read_proc_stat(pgid).map(|stat| stat.start_ticks);

    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(EdmError::Other(
            "supervisor: child pipes are unavailable".to_string(),
        ));
    };

    let tail: std::sync::Arc<Mutex<VecDeque<String>>> =
        std::sync::Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
    let stderr_done = std::sync::Arc::new(AtomicBool::new(false));
    let (progress_tx, progress_rx) = mpsc::channel();
    let stderr_thread = std::thread::Builder::new()
        .name("edm-stderr".to_string())
        .spawn({
            let tail = std::sync::Arc::clone(&tail);
            let done = std::sync::Arc::clone(&stderr_done);
            move || read_stderr(stderr, progress_tx, tail, done)
        });
    let stdout_thread = std::thread::Builder::new()
        .name("edm-stdout".to_string())
        .spawn(move || drain_stdout(stdout));
    if let Err(err) = stderr_thread.and_then(|first| stdout_thread.map(|second| (first, second))) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(EdmError::Other(format!(
            "supervisor: cannot start reader threads: {err}"
        )));
    }

    Ok(SupervisorHandle {
        pid,
        pgid,
        child: Mutex::new(Some(child)),
        termination: Mutex::new(None),
        progress_rx,
        paused: AtomicBool::new(false),
        limit_bytes_per_s: spec.limit_bytes_per_s,
        install_dir: spec.install_dir,
        start_ticks_at_spawn: start_ticks,
        stderr_tail: tail,
        stderr_done,
    })
}

/// Read stderr line by line, feed the progress parser and forward events.
/// Every line also enters the bounded tail ring used to classify a failure.
fn read_stderr(
    stderr: std::process::ChildStderr,
    sender: mpsc::Sender<ProgressEvent>,
    tail: std::sync::Arc<Mutex<VecDeque<String>>>,
    done: std::sync::Arc<AtomicBool>,
) {
    let mut parser = ProgressParser::new();
    for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else { break };
        {
            let mut ring = lock(&tail);
            if ring.len() == STDERR_TAIL_LINES {
                ring.pop_front();
            }
            ring.push_back(line.clone());
        }
        log::debug!("engine stderr: {}", strip_ansi(&line));
        if let Some(event) = parser.feed_line(&line) {
            if sender.send(event).is_err() {
                // The aggregator went away; keep draining so the child does
                // not block on a full pipe.
                continue;
            }
        }
    }
    done.store(true, Ordering::SeqCst);
}

/// Drain stdout so the child never blocks on a full pipe. Only `--json`
/// commands have useful stdout, and those run through `LegendaryCli`.
fn drain_stdout(stdout: std::process::ChildStdout) {
    for line in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
        log::debug!("engine stdout: {}", strip_ansi(&line));
    }
}

/// Remove ANSI CSI escape sequences for logs.
fn strip_ansi(line: &str) -> String {
    if !line.contains('\u{1b}') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
        }
        for next in chars.by_ref() {
            if ('@'..='~').contains(&next) {
                break;
            }
        }
    }
    out
}

/// Handle to one spawned engine process group.
pub struct SupervisorHandle {
    pid: u32,
    pgid: i32,
    child: Mutex<Option<Child>>,
    termination: Mutex<Option<Termination>>,
    progress_rx: Receiver<ProgressEvent>,
    paused: AtomicBool,
    limit_bytes_per_s: Option<u64>,
    install_dir: Option<PathBuf>,
    start_ticks_at_spawn: Option<u64>,
    stderr_tail: std::sync::Arc<Mutex<VecDeque<String>>>,
    stderr_done: std::sync::Arc<AtomicBool>,
}

impl SupervisorHandle {
    /// Process group id; equals [`Self::pid`] because the child leads its own
    /// group.
    pub fn pgid(&self) -> i32 {
        self.pgid
    }

    /// Direct child pid.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// `/proc/<pid>/stat` field 22 recorded immediately after spawn: the
    /// pid-reuse guard the job row persists.
    pub fn start_ticks(&self) -> Result<u64> {
        self.start_ticks_at_spawn.ok_or_else(|| {
            EdmError::Other(format!(
                "supervisor: start time of pid {} is unavailable",
                self.pid
            ))
        })
    }

    /// Parsed progress events from stderr. Single consumer.
    pub fn progress_rx(&mut self) -> &Receiver<ProgressEvent> {
        &self.progress_rx
    }

    /// Non-blocking progress read for a status loop.
    pub fn try_recv_progress(&mut self) -> Option<ProgressEvent> {
        self.progress_rx.try_recv().ok()
    }

    /// Last [`STDERR_TAIL_LINES`] stderr lines (oldest first), memory only.
    pub fn stderr_tail(&self) -> Vec<String> {
        lock(&self.stderr_tail).iter().cloned().collect()
    }

    /// The tail as one text block, for [`classify_failure`].
    pub fn stderr_tail_text(&self) -> String {
        self.stderr_tail().join("\n")
    }

    /// Wait (bounded) for the stderr reader to reach EOF, then return the
    /// tail. A just-exited child can beat its reader thread to the exit
    /// observation, and classifying from a not-yet-drained tail would miss
    /// the final error lines.
    pub fn wait_stderr_tail_text(&self, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        while !self.stderr_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stderr_tail_text()
    }

    /// Failure class of this handle's child from its status plus tail.
    pub fn classify_termination(&self, termination: Termination) -> FailureClass {
        classify_termination(termination, &self.stderr_tail_text())
    }

    /// Bandwidth limit recorded for the job.
    pub fn limit_bytes_per_s(&self) -> Option<u64> {
        self.limit_bytes_per_s
    }

    /// Install directory recorded for the job.
    pub fn install_dir(&self) -> Option<&PathBuf> {
        self.install_dir.as_ref()
    }

    /// Is the group currently stopped by [`Self::pause`]?
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Freeze the whole group (`SIGSTOP` to `-pgid`).
    ///
    /// Rescans members for up to [`PAUSE_TIMEOUT`] and succeeds only when
    /// every live member is `T`/`t`. On timeout the group is resumed with
    /// `SIGCONT` and `PauseFailed` is returned, so a job never stays frozen
    /// without a `PAUSED` confirmation.
    pub fn pause(&self) -> Result<()> {
        if !signal_group(self.pgid, Signal::SIGSTOP) {
            return Err(EdmError::Other(format!(
                "PauseFailed: process group {} has no members",
                self.pgid
            )));
        }
        let deadline = Instant::now() + PAUSE_TIMEOUT;
        loop {
            let members = live_members(self.pgid);
            if members.is_empty() {
                return Err(EdmError::Other(format!(
                    "PauseFailed: process group {} vanished before it stopped",
                    self.pgid
                )));
            }
            if members.iter().all(|(_, stat)| stat.is_stopped()) {
                self.paused.store(true, Ordering::Relaxed);
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        signal_group(self.pgid, Signal::SIGCONT);
        Err(EdmError::Other(format!(
            "PauseFailed: not every member of group {} stopped within {} s",
            self.pgid,
            PAUSE_TIMEOUT.as_secs()
        )))
    }

    /// Resume the group (`SIGCONT`).
    ///
    /// Returns once a rescan shows at least one non-stopped member, or after
    /// 500 ms. A group that already disappeared is success.
    pub fn resume(&self) -> Result<()> {
        self.paused.store(false, Ordering::Relaxed);
        if !signal_group(self.pgid, Signal::SIGCONT) {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            let members = live_members(self.pgid);
            if members.is_empty() || members.iter().any(|(_, stat)| !stat.is_stopped()) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Run the cancellation ladder and reap the direct child.
    ///
    /// `SIGCONT` first when paused or pausing, then `SIGINT`, 5 s, `SIGTERM`,
    /// 2 s, `SIGKILL`. A missing group is success.
    pub fn cancel(&self) -> Result<Termination> {
        if let Some(termination) = *lock(&self.termination) {
            return Ok(termination);
        }
        if self.paused.swap(false, Ordering::Relaxed) {
            signal_group(self.pgid, Signal::SIGCONT);
        }
        signal_group(self.pgid, Signal::SIGINT);
        if !self.wait_gone(CANCEL_INT_GRACE) {
            signal_group(self.pgid, Signal::SIGTERM);
            if !self.wait_gone(CANCEL_TERM_GRACE) {
                signal_group(self.pgid, Signal::SIGKILL);
                self.wait_gone(CANCEL_KILL_GRACE);
            }
        }
        self.wait()
    }

    /// Non-blocking reap. `Some` once the direct child has been reaped.
    pub fn try_wait(&self) -> Result<Option<Termination>> {
        if let Some(termination) = *lock(&self.termination) {
            return Ok(Some(termination));
        }
        let mut guard = lock(&self.child);
        let Some(child) = guard.as_mut() else {
            return Ok(*lock(&self.termination));
        };
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        let termination = Termination::from_status(status);
        *guard = None;
        drop(guard);
        *lock(&self.termination) = Some(termination);
        Ok(Some(termination))
    }

    /// Block until the direct child exits and return its classification.
    pub fn wait(&self) -> Result<Termination> {
        if let Some(termination) = *lock(&self.termination) {
            return Ok(termination);
        }
        let mut guard = lock(&self.child);
        let Some(child) = guard.as_mut() else {
            return lock(&self.termination).ok_or_else(|| {
                EdmError::Other("supervisor: child was reaped without a status".to_string())
            });
        };
        let status = child.wait()?;
        let termination = Termination::from_status(status);
        *guard = None;
        drop(guard);
        *lock(&self.termination) = Some(termination);
        Ok(termination)
    }

    /// Try to reap a zombie so it stops counting as a member.
    fn reap_nonblocking(&self) {
        if lock(&self.termination).is_some() {
            return;
        }
        let mut guard = lock(&self.child);
        let Some(child) = guard.as_mut() else { return };
        if let Ok(Some(status)) = child.try_wait() {
            *guard = None;
            *lock(&self.termination) = Some(Termination::from_status(status));
        }
    }

    /// Poll until no live member remains; `true` when the group is gone.
    fn wait_gone(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            self.reap_nonblocking();
            if live_members(self.pgid).is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

impl Drop for SupervisorHandle {
    /// Never block for more than about 3 s, and never leave the group alive.
    fn drop(&mut self) {
        if lock(&self.termination).is_some() && live_members(self.pgid).is_empty() {
            return;
        }
        if self.paused.swap(false, Ordering::Relaxed) {
            signal_group(self.pgid, Signal::SIGCONT);
        }
        signal_group(self.pgid, Signal::SIGINT);
        if !self.wait_gone(Duration::from_secs(1)) {
            signal_group(self.pgid, Signal::SIGTERM);
            if !self.wait_gone(Duration::from_secs(1)) {
                signal_group(self.pgid, Signal::SIGKILL);
                self.wait_gone(Duration::from_millis(500));
            }
        }
        self.reap_nonblocking();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_state_pgrp_and_start_time() {
        let stat = "4242 (proc (with) parens) T 1 4242 4242 0 -1 4194560 100 0 0 0 3 4 0 0 20 0 1 0 987654 5678 910";
        let parsed = parse_proc_stat(stat).expect("stat parses");
        assert_eq!(parsed.state, 'T');
        assert_eq!(parsed.pgrp, 4242);
        assert_eq!(parsed.start_ticks, 987_654);
    }

    #[test]
    fn rejects_truncated_stat() {
        assert_eq!(parse_proc_stat(""), None);
        assert_eq!(parse_proc_stat("42 (short)"), None);
        assert_eq!(parse_proc_stat("42 no comm S 1 2 3"), None);
    }

    #[test]
    fn classifies_network_as_transient() {
        assert_eq!(
            classify_failure("HTTP 503 Service Unavailable from CDN"),
            FailureClass::Transient
        );
        assert_eq!(
            classify_failure("Connection reset by peer"),
            FailureClass::Transient
        );
        assert_eq!(
            classify_failure("request timed out after 30 s"),
            FailureClass::Transient
        );
    }

    #[test]
    fn classifies_auth_disk_config_and_permission_as_permanent() {
        for text in [
            "Authentication failed: no valid session",
            "No space left on device",
            "Cannot lock installed.json",
            "Permission denied: /games",
            "invalid config file",
        ] {
            assert_eq!(classify_failure(text), FailureClass::Permanent, "{text}");
        }
    }

    #[test]
    fn classifies_dns_and_5xx_tails_as_transient() {
        for text in [
            "Failed to resolve host cdn.example",
            "Temporary failure in name resolution",
            "HTTP 502 Bad Gateway",
            "503 Service Unavailable",
            "Network is unreachable",
        ] {
            assert_eq!(classify_failure(text), FailureClass::Transient, "{text}");
        }
    }

    #[test]
    fn classifies_invalid_argv_as_permanent() {
        for text in [
            "error: invalid argument '--bogus'",
            "error: unexpected argument '--bogus'",
        ] {
            assert_eq!(classify_failure(text), FailureClass::Permanent, "{text}");
        }
    }

    #[test]
    fn termination_classification_uses_status_and_tail() {
        let failed = Termination {
            code: Some(1),
            signal: None,
        };
        assert_eq!(
            classify_termination(failed, "Connection reset by peer"),
            FailureClass::Transient
        );
        assert_eq!(
            classify_termination(failed, "Permission denied"),
            FailureClass::Permanent
        );
        assert_eq!(
            classify_termination(failed, ""),
            FailureClass::Permanent,
            "unknown tail stays permanent"
        );
        let ok = Termination {
            code: Some(0),
            signal: None,
        };
        assert_eq!(
            classify_termination(ok, "Connection reset by peer"),
            FailureClass::Permanent,
            "success is not a retryable failure"
        );
        assert!(
            !has_permanent_token("Connection reset by peer"),
            "silent/transient tails carry no permanent token"
        );
        assert!(has_permanent_token("Authentication failed"));
    }

    #[test]
    fn unknown_failure_is_permanent() {
        assert_eq!(
            classify_failure("something odd happened"),
            FailureClass::Permanent
        );
        assert_eq!(classify_failure(""), FailureClass::Permanent);
    }

    #[test]
    fn termination_reports_success_and_signals() {
        assert!(Termination {
            code: Some(0),
            signal: None
        }
        .success());
        assert!(!Termination {
            code: None,
            signal: Some(9)
        }
        .success());
    }
}
