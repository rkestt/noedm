//! One-second tick that merges byte counters from every source and tags each
//! sample with its provenance (engine output vs. /proc I/O).
//!
//! Three sources, never averaged together:
//! - engine stderr: percent, downloaded/written MiB, active tasks, ETA;
//! - proxy counters: exact tunneled bytes, sampled as a monotonic total and
//!   turned into a per-second rate from the delta;
//! - `/proc` by pgrp: `read_bytes`/`write_bytes` and the member count.
//!
//! A value that could not be measured stays `None`; a previous speed is never
//! carried forward as if it were current.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::output::parser::ProgressSample;
use crate::metrics::proc_io::{sample_pgid, PgidSnapshot};
use crate::proxy::bucket::SharedBucket;
use crate::proxy::tunnel::TunnelCounters;

/// Samples kept in the ring buffer: 300 × 1 s = 5 minutes.
pub const RING_CAPACITY: usize = 300;

/// Shortest window a rate may be computed over. Anything below this is a
/// sampling artifact (two ticks in the same millisecond), not a real speed.
pub const MIN_RATE_WINDOW: Duration = Duration::from_millis(50);

/// Upper sanity bound: 100 Gbit/s. A larger derived rate can only come from a
/// counter reset or a zero-length window, and is discarded as a sample error.
pub const MAX_RATE_BYTES_S: f64 = 1.25e10;

/// One MiB in bytes; engine output is printed in MiB.
const MIB: f64 = 1_048_576.0;

/// When each source was last observed. `None` means "not available in this
/// tick", which the UI renders as unavailable rather than zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timestamps {
    /// Last engine stderr sample merged into a tick.
    pub engine: Option<Instant>,
    /// Last proxy counter read.
    pub proxy: Option<Instant>,
    /// Last `/proc` scan.
    pub proc: Option<Instant>,
}

/// One aggregated 1 s tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tick {
    pub percent: Option<f32>,
    pub downloaded_mib: Option<f64>,
    pub written_mib: Option<f64>,
    /// Bytes/s measured at the proxy during the tick.
    pub down_bytes_s: Option<u64>,
    pub up_bytes_s: Option<u64>,
    /// Bytes/s measured from `/proc/<pid>/io` during the tick.
    pub disk_write_bytes_s: Option<u64>,
    pub disk_read_bytes_s: Option<u64>,
    /// legendary's `active tasks: N`; never called a worker count.
    pub active_tasks: Option<u32>,
    /// Process-group members minus the leader; `None` when unavailable.
    pub workers: Option<usize>,
    pub eta: Option<Duration>,
    pub provenance: Timestamps,
}

/// Merges engine, proxy and `/proc` sources at a 1 s cadence.
pub struct Aggregator {
    bucket: Arc<SharedBucket>,
    counters: Option<Arc<TunnelCounters>>,
    pgid: Option<i32>,
    last_at: Instant,
    paused: bool,
    active_elapsed: Duration,
    last_sample: Option<ProgressSample>,
    engine_at: Option<Instant>,
    last_proxy: Option<(u64, u64)>,
    last_io: Option<PgidSnapshot>,
    down_total: u64,
    down_measured: bool,
    /// Last worker count that the scan actually reported. Carried into later
    /// ticks so a scan that briefly sees nobody does not erase a known
    /// value; cleared for good by [`Self::on_engine_exit`].
    workers_seen: Option<usize>,
    /// Set by the termination hook: after the engine exits every tick
    /// reports `workers: None` instead of the last-seen count.
    engine_gone: bool,
    /// Delta size for this run, from legendary's `Download size:` line. The
    /// manifest size is *not* this: it includes every byte of the full
    /// install, so an update would report a total it will never fetch.
    total_bytes: Option<u64>,
    /// Engine downloaded counter when the delta total became known, i.e. the
    /// run's starting offset. Zero in practice: the totals line is printed
    /// before downloading starts, so the counter is still empty.
    baseline_bytes: Option<u64>,
    ticks: VecDeque<Tick>,
    peak_down: Option<u64>,
}

impl Aggregator {
    /// Aggregator without proxy counters: network speed stays unavailable.
    pub fn new(bucket: Arc<SharedBucket>) -> Self {
        Self::new_with_clock(bucket, None, Instant::now())
    }

    /// Aggregator attached to a relay's exact counters.
    pub fn with_counters(bucket: Arc<SharedBucket>, counters: Arc<TunnelCounters>) -> Self {
        Self::new_with_clock(bucket, Some(counters), Instant::now())
    }

    /// Aggregator with an explicit clock, for tests and replays. Proxy totals
    /// are baselined here so the first tick already has a real delta.
    pub fn new_with_clock(
        bucket: Arc<SharedBucket>,
        counters: Option<Arc<TunnelCounters>>,
        at: Instant,
    ) -> Self {
        let last_proxy = counters
            .as_ref()
            .map(|counters| (counters.bytes_up(), counters.bytes_down()));
        Self {
            bucket,
            counters,
            pgid: None,
            last_at: at,
            paused: false,
            active_elapsed: Duration::ZERO,
            last_sample: None,
            engine_at: None,
            last_proxy,
            last_io: None,
            down_total: 0,
            down_measured: false,
            workers_seen: None,
            engine_gone: false,
            total_bytes: None,
            baseline_bytes: None,
            ticks: VecDeque::with_capacity(RING_CAPACITY),
            peak_down: None,
        }
    }

    /// The shared bucket this aggregator reports on.
    pub fn bucket(&self) -> &Arc<SharedBucket> {
        &self.bucket
    }

    /// Track one process group. Baselines `/proc` so the next tick has a real
    /// disk delta; `None` detaches and makes `/proc` fields unavailable.
    pub fn set_pgid(&mut self, pgid: Option<i32>) {
        self.pgid = pgid;
        self.last_io = pgid.map(sample_pgid);
    }

    /// The engine process is gone (termination observed by the job manager):
    /// clear the last-seen worker count so post-exit ticks report
    /// `workers: None` instead of resurrecting a stale count. Live ticks
    /// before this call keep the last-seen behaviour.
    pub fn on_engine_exit(&mut self) {
        self.engine_gone = true;
        self.workers_seen = None;
    }

    /// Measured proxy bytes accumulated by this aggregator, when any.
    pub fn down_bytes_total(&self) -> Option<u64> {
        self.down_measured.then_some(self.down_total)
    }

    /// Merge a parsed engine sample.
    pub fn ingest(&mut self, sample: ProgressSample) {
        self.ingest_at(Instant::now(), sample);
    }

    /// Merge a parsed engine sample with an explicit observation time.
    ///
    /// A sample that carries the `Download size:` totals replaces the delta
    /// total for the job; the manifest size passed at start stays only as the
    /// pre-totals fallback on the snapshot.
    pub fn ingest_at(&mut self, at: Instant, sample: ProgressSample) {
        self.engine_at = Some(at);
        if let Some(size) = sample.download_size_mib {
            self.set_total_bytes(Some(mib_to_bytes(size)));
        }
        self.last_sample = Some(sample);
    }

    /// Set the delta total for this run, keeping the run-start offset.
    ///
    /// Used by the ingest path and when an aggregator is rebuilt for the same
    /// job, so the total learnt from the totals line survives the swap.
    pub fn set_total_bytes(&mut self, total: Option<u64>) {
        if self.total_bytes.is_none() {
            self.baseline_bytes = Some(self.downloaded_bytes().unwrap_or(0));
        }
        self.total_bytes = total;
    }

    /// Delta total for this run, once known.
    pub fn total_bytes(&self) -> Option<u64> {
        self.total_bytes
    }

    /// Engine's cumulative `Downloaded:` counter as bytes, for this run.
    fn downloaded_bytes(&self) -> Option<u64> {
        self.last_sample
            .as_ref()
            .and_then(|sample| sample.downloaded_mib)
            .map(mib_to_bytes)
    }

    /// ETA from the bytes still to fetch and the current network speed.
    ///
    /// The engine's own ETA is computed against the full manifest, so for an
    /// update it is wrong by a factor of the install size (seen live: seven
    /// hours for a twenty-minute update). This uses the delta total from the
    /// totals line and the run-relative downloaded counter instead.
    fn eta_from_remaining(&self, speed_bytes_s: Option<u64>) -> Option<Duration> {
        let total = self.total_bytes?;
        let speed = speed_bytes_s.filter(|speed| *speed > 0)?;
        let downloaded = self.downloaded_bytes()?;
        let run_progress = downloaded.saturating_sub(self.baseline_bytes.unwrap_or(0));
        let remaining = total.saturating_sub(run_progress);
        Some(Duration::from_secs(remaining.div_ceil(speed)))
    }

    /// Mark the start of a pause: elapsed time from the last tick to the pause
    /// counts as active, everything after it does not.
    pub fn pause(&mut self) {
        self.pause_at(Instant::now());
    }

    /// Mark the end of a pause.
    pub fn resume(&mut self) {
        self.resume_at(Instant::now());
    }

    /// Pause accounting with an explicit clock, for tests and replays.
    pub fn pause_at(&mut self, at: Instant) {
        if self.paused {
            return;
        }
        self.active_elapsed += at.saturating_duration_since(self.last_at);
        self.last_at = at;
        self.paused = true;
    }

    /// Resume accounting with an explicit clock, for tests and replays.
    pub fn resume_at(&mut self, at: Instant) {
        if !self.paused {
            return;
        }
        self.last_at = at;
        self.paused = false;
    }

    /// Read every live source and produce one tick.
    pub fn tick(&mut self) -> Tick {
        let now = Instant::now();
        let proxy = self
            .counters
            .as_ref()
            .map(|counters| (counters.bytes_up(), counters.bytes_down()));
        let io = self.pgid.map(sample_pgid);
        self.tick_at(now, proxy, io)
    }

    /// Produce a tick from explicit sources; the primitive every other entry
    /// point uses, and what tests drive.
    pub fn tick_at(
        &mut self,
        now: Instant,
        proxy_totals: Option<(u64, u64)>,
        io: Option<PgidSnapshot>,
    ) -> Tick {
        let elapsed = now.saturating_duration_since(self.last_at);
        let seconds = elapsed.as_secs_f64();
        if !self.paused {
            self.active_elapsed += elapsed;
        }

        let mut tick = Tick {
            percent: self.last_sample.as_ref().and_then(|sample| sample.percent),
            downloaded_mib: self.last_sample.as_ref().and_then(|s| s.downloaded_mib),
            written_mib: self.last_sample.as_ref().and_then(|s| s.written_mib),
            active_tasks: self.last_sample.as_ref().and_then(|s| s.active_tasks),
            eta: None,
            provenance: Timestamps {
                engine: self.engine_at,
                proxy: proxy_totals.map(|_| now),
                proc: io.map(|_| now),
            },
            ..Tick::default()
        };

        if let Some(totals) = proxy_totals {
            if let Some(previous) = self.last_proxy {
                let up_delta = totals.0.saturating_sub(previous.0);
                let down_delta = totals.1.saturating_sub(previous.1);
                // Each direction is guarded independently: a rejected up
                // rate (counter jump) must not discard a measured down
                // delta, and vice versa.
                tick.up_bytes_s = rate(up_delta, seconds);
                tick.down_bytes_s = rate(down_delta, seconds);
                if tick.down_bytes_s.is_some() {
                    // Only bytes measured over real elapsed time enter the
                    // average; a zero-length tick cannot dilute it.
                    self.down_total = self.down_total.saturating_add(down_delta);
                    self.down_measured = true;
                }
            }
            self.last_proxy = Some(totals);
        }

        if let Some(snapshot) = io {
            if let Some(previous) = self.last_io {
                if let (Some(write), Some(read)) = (
                    rate(
                        snapshot.write_bytes.saturating_sub(previous.write_bytes),
                        seconds,
                    ),
                    rate(
                        snapshot.read_bytes.saturating_sub(previous.read_bytes),
                        seconds,
                    ),
                ) {
                    tick.disk_write_bytes_s = Some(write);
                    tick.disk_read_bytes_s = Some(read);
                }
            }
            // Member count minus the leader; unavailable only while the scan
            // has never succeeded. A later scan that sees the group gone
            // repeats the last known count instead of clearing it — until
            // the termination hook says the engine is gone for good.
            if self.engine_gone {
                self.workers_seen = None;
                tick.workers = None;
            } else {
                if snapshot.members > 0 {
                    self.workers_seen = Some(snapshot.members - 1);
                }
                tick.workers = self.workers_seen;
            }
            self.last_io = Some(snapshot);
        } else {
            tick.workers = if self.engine_gone {
                None
            } else {
                self.workers_seen
            };
        }

        if let Some(down) = tick.down_bytes_s {
            self.peak_down = Some(self.peak_down.map_or(down, |peak| peak.max(down)));
        }

        // ETA policy: the delta total and a speed give a real remaining time.
        // While the delta is unknown the engine's ETA is the only source and
        // is forwarded as engine-reported; once the delta is known it is
        // demonstrably computed on the wrong size, so it is never forwarded —
        // no speed means no ETA, not a wrong one.
        let engine_speed = self
            .last_sample
            .as_ref()
            .and_then(|sample| sample.download_raw_mib_s)
            .map(mib_to_bytes);
        let speed = tick.down_bytes_s.or(engine_speed);
        tick.eta = self.eta_from_remaining(speed).or_else(|| {
            if self.total_bytes.is_none() {
                self.last_sample.as_ref().and_then(|sample| sample.eta)
            } else {
                None
            }
        });

        self.last_at = now;
        if self.ticks.len() == RING_CAPACITY {
            self.ticks.pop_front();
        }
        self.ticks.push_back(tick.clone());
        tick
    }

    /// Ring buffer, oldest first.
    pub fn ticks(&self) -> &VecDeque<Tick> {
        &self.ticks
    }

    /// Most recent tick, if any.
    pub fn last_tick(&self) -> Option<&Tick> {
        self.ticks.back()
    }

    /// Largest measured 1 s download rate; `None` until one exists.
    pub fn peak_down_bytes_s(&self) -> Option<u64> {
        self.peak_down
    }

    /// `bytes_total / active_elapsed`, paused time excluded. `None` while no
    /// proxy total has been measured or no active time has accrued.
    pub fn avg_down_bytes_s(&self) -> Option<f64> {
        if !self.down_measured || self.active_elapsed.is_zero() {
            return None;
        }
        Some(self.down_total as f64 / self.active_elapsed.as_secs_f64())
    }
}

/// Engine MiB to whole bytes, rounding to nearest.
fn mib_to_bytes(mib: f64) -> u64 {
    if !mib.is_finite() || mib <= 0.0 {
        return 0;
    }
    (mib * MIB).round() as u64
}

/// Per-second rate from a counter delta.
///
/// `None` when the window is shorter than [`MIN_RATE_WINDOW`] or the result
/// exceeds [`MAX_RATE_BYTES_S`]: both are sample errors, never a real speed,
/// and must not reach the peak or the average.
fn rate(delta: u64, seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < MIN_RATE_WINDOW.as_secs_f64() {
        return None;
    }
    let rate = delta as f64 / seconds;
    if rate > MAX_RATE_BYTES_S {
        return None;
    }
    Some(rate.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bucket() -> Arc<SharedBucket> {
        Arc::new(SharedBucket::new(0))
    }

    #[test]
    fn rate_rejects_zero_time() {
        assert_eq!(rate(1000, 0.0), None);
        assert_eq!(rate(1000, -1.0), None);
        assert_eq!(rate(1000, f64::NAN), None);
        assert_eq!(rate(1000, 0.049), None, "window below 50 ms");
        assert_eq!(rate(1000, 0.05), Some(20_000));
        assert_eq!(rate(1000, 1.0), Some(1000));
        assert_eq!(rate(1500, 2.0), Some(750));
    }

    #[test]
    fn rate_rejects_absurd_values() {
        // One interval tick with a counter jump must not become a peak.
        assert_eq!(rate(847_158_223_684, 1.0), None);
        assert_eq!(
            rate((MAX_RATE_BYTES_S as u64) + 1, 1.0),
            None,
            "anything above 100 Gbit/s is a sample error"
        );
        assert_eq!(rate((MAX_RATE_BYTES_S as u64) - 1, 1.0), Some(12_499_999_999));
    }

    #[test]
    fn first_tick_has_baselines_but_no_disk_delta() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        let io = PgidSnapshot {
            members: 3,
            read_bytes: 100,
            write_bytes: 200,
        };
        let tick = aggregator.tick_at(at, None, Some(io));
        assert_eq!(tick.workers, Some(2));
        assert_eq!(tick.disk_read_bytes_s, None);
        assert_eq!(tick.disk_write_bytes_s, None);
        assert_eq!(tick.down_bytes_s, None);
    }

    #[test]
    fn zero_dt_and_absurd_ticks_do_not_become_peak() {
        let at = Instant::now();
        let mut aggregator =
            Aggregator::new_with_clock(bucket(), Some(Arc::new(TunnelCounters::new())), at);

        // Zero-length window: a delta exists but must not produce a rate.
        let zero = aggregator.tick_at(at, Some((0, 1_000)), None);
        assert_eq!(zero.down_bytes_s, None);
        assert_eq!(aggregator.peak_down_bytes_s(), None);

        // Absurd jump over a normal window: discarded as a sample error.
        let absurd = aggregator.tick_at(
            at + Duration::from_secs(1),
            Some((0, 847_158_223_684)),
            None,
        );
        assert_eq!(absurd.down_bytes_s, None);
        assert_eq!(aggregator.peak_down_bytes_s(), None);

        // A subsequent sane tick is measured normally.
        let normal = aggregator.tick_at(
            at + Duration::from_secs(2),
            Some((0, 847_159_223_684)),
            None,
        );
        assert_eq!(normal.down_bytes_s, Some(1_000_000));
        assert_eq!(aggregator.peak_down_bytes_s(), Some(1_000_000));
    }

    #[test]
    fn worker_count_survives_the_final_scan_after_exit() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        let io = |members: usize| PgidSnapshot {
            members,
            read_bytes: 0,
            write_bytes: 0,
        };
        let seen = aggregator.tick_at(at + Duration::from_secs(1), None, Some(io(6)));
        assert_eq!(seen.workers, Some(5));
        let gone = aggregator.tick_at(at + Duration::from_secs(2), None, Some(io(0)));
        assert_eq!(gone.workers, Some(5), "last known count must survive");
        let never = Aggregator::new_with_clock(bucket(), None, at)
            .tick_at(at + Duration::from_secs(1), None, Some(io(0)));
        assert_eq!(never.workers, None, "no scan ever succeeded");
    }

    #[test]
    fn engine_exit_hook_clears_workers_but_live_ticks_keep_last_seen() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        let io = |members: usize| PgidSnapshot {
            members,
            read_bytes: 0,
            write_bytes: 0,
        };
        let live = aggregator.tick_at(at + Duration::from_secs(1), None, Some(io(6)));
        assert_eq!(live.workers, Some(5));
        // A live tick whose scan sees nobody yet keeps the last-seen count.
        let flicker = aggregator.tick_at(at + Duration::from_secs(2), None, Some(io(0)));
        assert_eq!(flicker.workers, Some(5));

        aggregator.on_engine_exit();
        let gone = aggregator.tick_at(at + Duration::from_secs(3), None, Some(io(6)));
        assert_eq!(gone.workers, None, "post-exit ticks must not resurrect workers");
        let gone_no_scan = aggregator.tick_at(at + Duration::from_secs(4), None, None);
        assert_eq!(gone_no_scan.workers, None);
    }

    #[test]
    fn down_accumulation_survives_an_up_rate_guard_failure() {
        let at = Instant::now();
        let mut aggregator =
            Aggregator::new_with_clock(bucket(), Some(Arc::new(TunnelCounters::new())), at);
        // Absurd up jump (sample error) with a sane down delta in one tick.
        let tick = aggregator.tick_at(
            at + Duration::from_secs(1),
            Some((847_158_223_684, 1_000_000)),
            None,
        );
        assert_eq!(tick.up_bytes_s, None, "absurd up rate is discarded");
        assert_eq!(tick.down_bytes_s, Some(1_000_000));
        let avg = aggregator.avg_down_bytes_s().expect("down bytes counted");
        assert!((avg - 1_000_000.0).abs() < 1.0, "average was {avg}");
        assert_eq!(aggregator.down_bytes_total(), Some(1_000_000));
    }

    /// Sample with only the fields the totals/ETA logic reads.
    fn sample(
        downloaded_mib: Option<f64>,
        size_mib: Option<f64>,
        engine_eta_secs: Option<u64>,
        raw_mib_s: Option<f64>,
    ) -> ProgressSample {
        ProgressSample {
            downloaded_mib,
            download_size_mib: size_mib,
            eta: engine_eta_secs.map(Duration::from_secs),
            download_raw_mib_s: raw_mib_s,
            ..ProgressSample::default()
        }
    }

    #[test]
    fn delta_total_from_the_totals_line_replaces_the_manifest_fallback() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        assert_eq!(aggregator.total_bytes(), None, "unknown before the line");

        aggregator.ingest_at(at, sample(Some(100.0), Some(1000.0), None, Some(1.0)));
        assert_eq!(aggregator.total_bytes(), Some(1000 * 1024 * 1024));

        let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
        assert_eq!(tick.downloaded_mib, Some(100.0));
        assert_eq!(
            tick.eta,
            Some(Duration::from_secs(900)),
            "900 MiB left at 1 MiB/s"
        );
    }

    #[test]
    fn the_engine_eta_is_never_forwarded_once_the_delta_is_known() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        // 07:52:34, computed by the engine on the full manifest for an update.
        let engine_eta = 7 * 3600 + 52 * 60 + 34;
        aggregator.ingest_at(at, sample(Some(237.0), Some(24_826.0), Some(engine_eta), Some(2.0)));
        let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
        let remaining: u64 = (24_826 - 237) * 1024 * 1024;
        let expected = remaining.div_ceil(2 * 1024 * 1024);
        assert_eq!(tick.eta.map(|eta| eta.as_secs()), Some(expected));
        assert_ne!(tick.eta, Some(Duration::from_secs(engine_eta)));
    }

    #[test]
    fn engine_eta_is_forwarded_only_while_the_delta_total_is_unknown() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        aggregator.ingest_at(at, sample(Some(10.0), None, Some(28_354), Some(1.0)));
        let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
        assert_eq!(tick.eta, Some(Duration::from_secs(28_354)));
    }

    #[test]
    fn a_known_delta_without_a_speed_yields_no_eta() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        aggregator.ingest_at(at, sample(Some(10.0), Some(100.0), Some(28_354), None));
        let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
        assert_eq!(tick.eta, None, "a wrong engine ETA is worse than none");
    }

    #[test]
    fn eta_clamps_to_zero_when_the_counter_passes_the_total() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        aggregator.ingest_at(at, sample(Some(120.0), Some(100.0), None, Some(1.0)));
        let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
        assert_eq!(tick.eta, Some(Duration::ZERO));
    }

    #[test]
    fn a_rebuilt_aggregator_keeps_the_delta_total() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        aggregator.ingest_at(at, sample(Some(1.0), Some(1000.0), None, None));
        let mut rebuilt = Aggregator::new_with_clock(bucket(), None, at);
        rebuilt.set_total_bytes(aggregator.total_bytes());
        assert_eq!(rebuilt.total_bytes(), Some(1000 * 1024 * 1024));
    }

    #[test]
    fn ring_buffer_is_bounded() {
        let at = Instant::now();
        let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
        for index in 0..(RING_CAPACITY + 5) {
            aggregator.tick_at(at + Duration::from_secs(index as u64), None, None);
        }
        assert_eq!(aggregator.ticks().len(), RING_CAPACITY);
    }
}
