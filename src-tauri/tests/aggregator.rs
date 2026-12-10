//! Aggregator ticks from synthetic counters: deltas, unavailable values and
//! average speed excluding paused time. No real sleeping.

use std::sync::Arc;
use std::time::{Duration, Instant};

use edm::engine::output::parser::ProgressSample;
use edm::metrics::aggregator::{Aggregator, RING_CAPACITY};
use edm::metrics::proc_io::PgidSnapshot;
use edm::proxy::bucket::SharedBucket;
use edm::proxy::tunnel::TunnelCounters;

fn bucket() -> Arc<SharedBucket> {
    Arc::new(SharedBucket::new(0))
}

fn io(members: usize, read_bytes: u64, write_bytes: u64) -> PgidSnapshot {
    PgidSnapshot {
        members,
        read_bytes,
        write_bytes,
    }
}

#[test]
fn two_ticks_produce_correct_proxy_and_disk_deltas() {
    let at = Instant::now();
    let counters = Arc::new(TunnelCounters::new());
    let mut aggregator = Aggregator::new_with_clock(bucket(), Some(counters), at);

    let first = aggregator.tick_at(
        at + Duration::from_secs(1),
        Some((500, 1_000_000)),
        Some(io(4, 1_000, 2_000)),
    );
    // First `/proc` sample is a baseline: no rate is invented.
    assert_eq!(first.disk_read_bytes_s, None);
    assert_eq!(first.disk_write_bytes_s, None);
    assert_eq!(first.up_bytes_s, Some(500));
    assert_eq!(first.down_bytes_s, Some(1_000_000));
    assert_eq!(first.workers, Some(3));

    let second = aggregator.tick_at(
        at + Duration::from_secs(2),
        Some((1_500, 3_000_000)),
        Some(io(3, 5_000, 8_000)),
    );
    assert_eq!(second.up_bytes_s, Some(1_000));
    assert_eq!(second.down_bytes_s, Some(2_000_000));
    assert_eq!(second.disk_read_bytes_s, Some(4_000));
    assert_eq!(second.disk_write_bytes_s, Some(6_000));
    assert_eq!(second.workers, Some(2));
    assert_eq!(aggregator.peak_down_bytes_s(), Some(2_000_000));
    // 3 MB down over 2 active seconds.
    let avg = aggregator.avg_down_bytes_s().expect("average available");
    assert!((avg - 1_500_000.0).abs() < 1.0, "average was {avg}");
    assert_eq!(aggregator.ticks().len(), 2);
}

#[test]
fn missing_worker_scan_is_none_not_zero() {
    let at = Instant::now();
    let mut aggregator = Aggregator::new_with_clock(bucket(), Some(Arc::new(TunnelCounters::new())), at);
    let tick = aggregator.tick_at(at + Duration::from_secs(1), Some((0, 0)), None);
    assert_eq!(tick.workers, None);
    assert_eq!(tick.disk_read_bytes_s, None);
    assert_eq!(tick.disk_write_bytes_s, None);
    assert_eq!(tick.provenance.proc, None);
    assert!(tick.provenance.proxy.is_some());
}

#[test]
fn engine_sample_fields_are_not_interpolated() {
    let at = Instant::now();
    let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
    aggregator.ingest_at(
        at,
        ProgressSample {
            percent: Some(4.23),
            downloaded_mib: Some(4004.41),
            written_mib: Some(4559.87),
            active_tasks: Some(32),
            eta: Some(Duration::from_secs(28_354)),
            // Speeds omitted by the engine: never turned into zero.
            download_raw_mib_s: None,
            disk_write_mib_s: None,
            ..ProgressSample::default()
        },
    );
    let tick = aggregator.tick_at(at + Duration::from_secs(1), None, None);
    assert_eq!(tick.percent, Some(4.23));
    assert_eq!(tick.downloaded_mib, Some(4004.41));
    assert_eq!(tick.written_mib, Some(4559.87));
    assert_eq!(tick.active_tasks, Some(32));
    assert_eq!(tick.eta, Some(Duration::from_secs(28_354)));
    assert_eq!(tick.down_bytes_s, None);
    assert_eq!(tick.disk_write_bytes_s, None);
    assert_eq!(tick.provenance.engine, Some(at));
    assert_eq!(aggregator.avg_down_bytes_s(), None);
}

#[test]
fn average_excludes_paused_time() {
    let at = Instant::now();
    let counters = Arc::new(TunnelCounters::new());
    let mut aggregator = Aggregator::new_with_clock(bucket(), Some(counters), at);

    aggregator.tick_at(at + Duration::from_secs(1), Some((0, 1_000)), None);
    aggregator.pause_at(at + Duration::from_secs(1));
    // A tick during the pause measures the (zero) delta but adds no active
    // time.
    let paused = aggregator.tick_at(at + Duration::from_secs(6), Some((0, 1_000)), None);
    assert_eq!(paused.down_bytes_s, Some(0));
    aggregator.resume_at(at + Duration::from_secs(11));
    aggregator.tick_at(at + Duration::from_secs(12), Some((0, 2_000)), None);

    // 2000 bytes over 2 active seconds, although 12 wall seconds elapsed.
    let avg = aggregator.avg_down_bytes_s().expect("average available");
    assert!((avg - 1_000.0).abs() < 1.0, "average was {avg}");
    assert_eq!(aggregator.peak_down_bytes_s(), Some(1_000));
}

#[test]
fn ring_buffer_keeps_the_last_300_ticks() {
    let at = Instant::now();
    let mut aggregator = Aggregator::new_with_clock(bucket(), None, at);
    for index in 0..(RING_CAPACITY + 10) {
        aggregator.tick_at(at + Duration::from_secs(index as u64), None, None);
    }
    assert_eq!(aggregator.ticks().len(), RING_CAPACITY);
    assert_eq!(
        aggregator.last_tick().map(|tick| tick.provenance.engine),
        Some(None)
    );
}
