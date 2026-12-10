//! Token bucket enforcing the configured bandwidth limit, shared by every
//! tunnel of a job.
//!
//! One [`SharedBucket`] per job holds the rate in an `AtomicU64` for
//! lock-free reads. Tokens live behind a `std::sync::Mutex` together with a
//! FIFO queue of waiters. A background refill task credits tokens every
//! `interval` (20 ms by default) and serves the queue from the front, so
//! grants are handed out in arrival order and one busy tunnel cannot starve
//! the others. The mutex is never held across an `.await`.
//!
//! Guarantees:
//! - `rate == 0` means unlimited: [`SharedBucket::acquire`] returns `want`
//!   immediately, without touching the lock or sleeping.
//! - `rate > 0`: the request is clamped to `min(deficit, 16 KiB, max(C, 1))`,
//!   `C = rate / 4` (≈250 ms burst, minimum 1), and the refill task wakes the
//!   front waiter as soon as at least one byte is available, so progress is
//!   unconditional at any rate, including 64 KiB/s.
//! - `set_rate` is a live update: the rate and capacity are swapped, tokens
//!   are clamped down when the capacity shrinks, and the queue is served with
//!   the new rate (a switch to unlimited releases every waiter at once).
//!
//! Pause gate: [`SharedBucket::pause`] freezes the limiter. [`acquire`] parks
//! on a [`Notify`] without consuming tokens and the refill task stops
//! crediting, so neither the tunnel nor the counters advance while paused.
//! [`SharedBucket::resume`] wakes every waiter; tokens keep the value they had
//! at the pause (bounded by the capacity, never accumulated beyond it).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{oneshot, Notify};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

/// Largest amount of bytes a single [`SharedBucket::acquire`] may grant.
pub const MAX_GRANT: usize = 16 * 1024;

/// Default refill period: bounds how long a waiter sleeps (≈20 ms).
pub const DEFAULT_REFILL_INTERVAL: Duration = Duration::from_millis(20);

/// One queued request, served in FIFO order by the refill task.
struct Waiter {
    want: usize,
    tx: oneshot::Sender<usize>,
}

#[derive(Default)]
struct State {
    /// Available bytes. Fractional so a slow rate accumulates across ticks.
    tokens: f64,
    capacity: u64,
    queue: VecDeque<Waiter>,
}

/// Shared rate limiter; one per job, cloned into every tunnel.
pub struct SharedBucket {
    rate: AtomicU64,
    capacity: AtomicU64,
    state: Mutex<State>,
    paused: AtomicBool,
    gate: Notify,
}

impl SharedBucket {
    /// New bucket, initially empty (a fresh job starts at zero tokens).
    pub fn new(bytes_per_s: u64) -> Self {
        Self {
            rate: AtomicU64::new(bytes_per_s),
            capacity: AtomicU64::new(capacity_for(bytes_per_s)),
            state: Mutex::new(State::default()),
            paused: AtomicBool::new(false),
            gate: Notify::new(),
        }
    }

    /// Current limit in bytes per second; `0` means unlimited.
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Current burst capacity in bytes; `0` when unlimited.
    pub fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    /// Freeze the limiter. Callers must send `SIGSTOP` after this returns, so
    /// the gate closes before the engine stops and no byte can slip through.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    /// Open the gate again and wake every parked acquirer.
    pub fn resume(&self) {
        if self.paused.swap(false, Ordering::SeqCst) {
            self.gate.notify_waiters();
        }
    }

    /// Is the limiter frozen?
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Park while the gate is closed. Registering the waiter before the second
    /// check avoids a lost wakeup from `notify_waiters`.
    pub async fn wait_until_open(&self) {
        loop {
            if !self.is_paused() {
                return;
            }
            let notified = self.gate.notified();
            if !self.is_paused() {
                return;
            }
            notified.await;
        }
    }

    /// Whole tokens currently in the pool; a test and diagnostics accessor.
    pub fn tokens_available(&self) -> u64 {
        lock(&self.state).tokens.floor().max(0.0) as u64
    }

    /// Live rate update. Clamps the token pool down when the capacity shrinks
    /// and immediately serves queued waiters with the new rate.
    pub fn set_rate(&self, bytes_per_s: u64) {
        let capacity = capacity_for(bytes_per_s);
        self.rate.store(bytes_per_s, Ordering::Relaxed);
        self.capacity.store(capacity, Ordering::Relaxed);
        let mut state = lock(&self.state);
        state.capacity = capacity;
        if state.tokens > capacity as f64 {
            state.tokens = capacity as f64;
        }
        serve(&mut state, bytes_per_s);
    }

    /// Ask for at most `want` bytes and resolve to the granted count.
    ///
    /// In unlimited mode the grant is exactly `want` and no wait happens. A
    /// limited grant is always ≥ 1, so callers make progress at any rate.
    /// A cancelled future leaves its queue slot behind; the next refill drops
    /// it and returns the bytes to the pool.
    ///
    /// While paused no token is consumed: the call parks on the gate and
    /// resolves only after [`SharedBucket::resume`].
    pub async fn acquire(&self, want: usize) -> usize {
        if want == 0 {
            return 0;
        }
        self.wait_until_open().await;
        if self.rate.load(Ordering::Relaxed) == 0 {
            return want;
        }
        let capacity = self.capacity.load(Ordering::Relaxed).max(1);
        let want = want.min(MAX_GRANT).min(capacity as usize);

        let rx = {
            let mut state = lock(&self.state);
            if state.queue.is_empty() {
                let available = state.tokens.floor().max(0.0) as u64;
                if available >= want as u64 {
                    state.tokens -= want as f64;
                    return want;
                }
            }
            let (tx, rx) = oneshot::channel();
            state.queue.push_back(Waiter { want, tx });
            rx
        };
        rx.await.unwrap_or(0)
    }

    /// Credit `elapsed` worth of tokens and wake waiters in FIFO order.
    fn refill(&self, elapsed: Duration) {
        if self.is_paused() {
            // Frozen: keep the token pool exactly as it was, capped by the
            // capacity if a live rate change shrank it.
            let capacity = self.capacity.load(Ordering::Relaxed) as f64;
            let mut state = lock(&self.state);
            if capacity > 0.0 && state.tokens > capacity {
                state.tokens = capacity;
            }
            return;
        }
        let rate = self.rate.load(Ordering::Relaxed);
        let mut state = lock(&self.state);
        if rate == 0 {
            serve(&mut state, 0);
            return;
        }
        let capacity = self.capacity.load(Ordering::Relaxed) as f64;
        state.tokens = (state.tokens + rate as f64 * elapsed.as_secs_f64()).min(capacity);
        serve(&mut state, rate);
    }

    /// Spawn the refill task. Dropping the returned handle stops it.
    pub fn spawn_refiller(self: &Arc<Self>, interval: Duration) -> RefillHandle {
        let interval = if interval.is_zero() {
            DEFAULT_REFILL_INTERVAL
        } else {
            interval
        };
        let bucket = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            // The first tick of an interval fires immediately; discard it.
            ticker.tick().await;
            let mut last = Instant::now();
            loop {
                ticker.tick().await;
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(last);
                last = now;
                bucket.refill(elapsed);
            }
        });
        RefillHandle { task }
    }
}

/// Owning handle for the refill task; aborts the task on drop.
pub struct RefillHandle {
    task: JoinHandle<()>,
}

impl RefillHandle {
    /// Stop the refill task.
    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for RefillHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn capacity_for(rate: u64) -> u64 {
    if rate == 0 {
        0
    } else {
        (rate / 4).max(1)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Grant available tokens to queued waiters, front first.
fn serve(state: &mut State, rate: u64) {
    if rate == 0 {
        while let Some(waiter) = state.queue.pop_front() {
            let _ = waiter.tx.send(waiter.want);
        }
        state.tokens = 0.0;
        return;
    }
    while let Some(front) = state.queue.front() {
        let available = state.tokens.floor().max(0.0) as u64;
        let grant = front.want.min(available as usize);
        if grant == 0 {
            break;
        }
        let waiter = match state.queue.pop_front() {
            Some(waiter) => waiter,
            None => break,
        };
        state.tokens -= grant as f64;
        if waiter.tx.send(grant).is_err() {
            // Receiver went away: put the bytes back and keep serving.
            state.tokens = (state.tokens + grant as f64).min(state.capacity as f64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_is_a_quarter_second_burst() {
        assert_eq!(capacity_for(0), 0);
        assert_eq!(capacity_for(1), 1);
        assert_eq!(capacity_for(64 * 1024), 16 * 1024);
        assert_eq!(capacity_for(1_000_000), 250_000);
    }

    #[tokio::test]
    async fn unlimited_is_immediate_and_exact() {
        let bucket = SharedBucket::new(0);
        let start = std::time::Instant::now();
        assert_eq!(bucket.acquire(MAX_GRANT).await, MAX_GRANT);
        assert!(start.elapsed() < Duration::from_millis(50));
        let big = 1 << 20;
        assert_eq!(bucket.acquire(big).await, big);
    }

    #[tokio::test]
    async fn rate_limits_over_real_time() {
        let bucket = Arc::new(SharedBucket::new(320 * 1024));
        let _refill = bucket.spawn_refiller(DEFAULT_REFILL_INTERVAL);
        let start = tokio::time::Instant::now();
        let window = Duration::from_millis(200);
        let mut total = 0usize;
        while start.elapsed() < window {
            total += bucket.acquire(MAX_GRANT).await;
        }
        let expected = 320.0 * 1024.0 * 0.2;
        assert!(
            total as f64 >= expected * 0.8 && total as f64 <= expected * 1.2,
            "granted {total} bytes, expected about {expected:.0} (±20%)"
        );
    }

    #[tokio::test]
    async fn two_acquires_both_progress_under_one_limit() {
        let bucket = Arc::new(SharedBucket::new(128 * 1024));
        let _refill = bucket.spawn_refiller(DEFAULT_REFILL_INTERVAL);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let bucket = Arc::clone(&bucket);
            tasks.push(tokio::spawn(async move {
                let mut bytes = 0usize;
                while tokio::time::Instant::now() < deadline {
                    bytes += bucket.acquire(MAX_GRANT).await;
                }
                bytes
            }));
        }
        let first = tasks.remove(0).await.expect("first acquirer");
        let second = tasks.remove(0).await.expect("second acquirer");
        assert!(
            first > 0 && second > 0,
            "both acquirers progress: {first} and {second} bytes"
        );
        let expected = 128.0 * 1024.0 * 0.4;
        assert!(
            (first + second) as f64 <= expected * 1.25,
            "combined {} bytes exceeds the shared rate",
            first + second
        );
    }

    #[tokio::test]
    async fn set_rate_updates_capacity_and_unlimited() {
        let bucket = SharedBucket::new(1_000_000);
        assert_eq!(bucket.capacity(), 250_000);
        bucket.set_rate(64 * 1024);
        assert_eq!(bucket.capacity(), 16 * 1024);
        bucket.set_rate(0);
        let start = std::time::Instant::now();
        assert_eq!(bucket.acquire(MAX_GRANT).await, MAX_GRANT);
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}
