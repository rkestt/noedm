//! Parsers for legendary stdout/stderr, one per command shape (list, info,
//! update progress). Pure functions over `&str`; no I/O and no process spawn.

use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

/// One progress block, as printed every second on stderr.
///
/// Fields that legendary omitted stay `None`. Nothing is averaged or
/// interpolated: a missing speed is never reported as zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressSample {
    pub percent: Option<f32>,
    pub chunks_done: Option<u64>,
    pub chunks_total: Option<u64>,
    pub running: Option<Duration>,
    pub eta: Option<Duration>,
    pub downloaded_mib: Option<f64>,
    pub written_mib: Option<f64>,
    pub cache_mib: Option<f64>,
    pub active_tasks: Option<u32>,
    pub download_raw_mib_s: Option<f64>,
    pub download_decomp_mib_s: Option<f64>,
    pub disk_write_mib_s: Option<f64>,
    pub disk_read_mib_s: Option<f64>,
    /// `<x> MiB` from `Download size:` — the *delta* the engine will fetch for
    /// this run, printed once at startup. Normalised to MiB from KiB/GiB when
    /// the engine chooses another unit. `None` until that line was seen; never
    /// guessed from the manifest, which is the full size, not the delta.
    pub download_size_mib: Option<f64>,
    /// `<x> MiB` from `Install size:` — bytes written to disk after
    /// decompression. Parsed for completeness; the UI does not consume it yet.
    pub install_size_mib: Option<f64>,
}

/// Event produced by [`ProgressParser::feed_line`].
#[derive(Debug, Clone, PartialEq)]
pub enum ProgressEvent {
    /// A full progress block (all five output lines) was assembled.
    Sample(ProgressSample),
}

/// Incremental parser for legendary's five-line progress blocks.
#[derive(Debug, Default)]
pub struct ProgressParser {
    pending: ProgressSample,
    /// Totals are printed once at startup, before any progress block, so they
    /// are remembered here and stamped onto every sample that follows.
    download_size_mib: Option<f64>,
    install_size_mib: Option<f64>,
    header_seen: bool,
    downloaded_seen: bool,
    cache_seen: bool,
    download_speed_seen: bool,
    disk_speed_seen: bool,
}

impl ProgressParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop any partially assembled block.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feed one stderr line and return a sample when the block is complete.
    ///
    /// Input may carry the `[DLManager] INFO:` prefix, ANSI colour codes and
    /// a trailing `\r`. Unrecognized or malformed lines are ignored.
    pub fn feed_line(&mut self, line: &str) -> Option<ProgressEvent> {
        let line = strip_ansi(line);
        let line = line.trim_end_matches(['\r', '\n']);
        let line = match line.find("INFO:") {
            Some(index) => &line[index + "INFO:".len()..],
            None => line,
        };
        let line = line.trim();

        // One-shot totals: no sample is emitted, the values are kept for the
        // samples that follow. A unit other than KiB/MiB/GiB, or a value that
        // is not a number, is ignored instead of guessed.
        if let Some(caps) = DOWNLOAD_SIZE_RE.captures(line) {
            if let Some(size) = parse_size_mib(&caps) {
                self.download_size_mib = Some(size);
            }
            return None;
        }
        if let Some(caps) = INSTALL_SIZE_RE.captures(line) {
            if let Some(size) = parse_size_mib(&caps) {
                self.install_size_mib = Some(size);
            }
            return None;
        }

        if let Some(caps) = PROGRESS_RE.captures(line) {
            self.begin_block();
            self.pending.percent = parse_num(caps.get(1));
            self.pending.chunks_done = parse_num(caps.get(2));
            self.pending.chunks_total = parse_num(caps.get(3));
            self.pending.running = parse_duration(&caps, 4);
            self.pending.eta = parse_duration(&caps, 7);
            self.header_seen = true;
            return None;
        }

        if let Some(caps) = DOWNLOADED_RE.captures(line) {
            self.pending.downloaded_mib = parse_num(caps.get(1));
            self.pending.written_mib = parse_num(caps.get(2));
            self.downloaded_seen = true;
        } else if let Some(caps) = CACHE_RE.captures(line) {
            self.pending.cache_mib = parse_num(caps.get(1));
            self.pending.active_tasks = parse_num(caps.get(2));
            self.cache_seen = true;
        } else if let Some(caps) = DOWNLOAD_SPEED_RE.captures(line) {
            self.pending.download_raw_mib_s = parse_speed(caps.get(1));
            self.pending.download_decomp_mib_s = parse_speed(caps.get(2));
            self.download_speed_seen = true;
        } else {
            let caps = DISK_SPEED_RE.captures(line)?;
            self.pending.disk_write_mib_s = parse_speed(caps.get(1));
            self.pending.disk_read_mib_s = parse_speed(caps.get(2));
            self.disk_speed_seen = true;
        }

        if self.complete() {
            let mut sample = std::mem::take(&mut self.pending);
            sample.download_size_mib = self.download_size_mib;
            sample.install_size_mib = self.install_size_mib;
            *self = Self::default();
            // The totals belong to the job, not to one block: keep them for
            // the next sample of the same invocation.
            self.download_size_mib = sample.download_size_mib;
            self.install_size_mib = sample.install_size_mib;
            return Some(ProgressEvent::Sample(sample));
        }
        None
    }

    fn begin_block(&mut self) {
        self.pending = ProgressSample::default();
        self.header_seen = true;
        self.downloaded_seen = false;
        self.cache_seen = false;
        self.download_speed_seen = false;
        self.disk_speed_seen = false;
    }

    fn complete(&self) -> bool {
        self.header_seen
            && self.downloaded_seen
            && self.cache_seen
            && self.download_speed_seen
            && self.disk_speed_seen
    }
}

static PROGRESS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^=\s*Progress:\s*([0-9.]+)%\s*\((\d+)/(\d+)\),\s*Running for (\d+):(\d+):(\d+),\s*ETA:\s*(\d+):(\d+):(\d+)",
    )
    .expect("progress regex")
});

static DOWNLOAD_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Download size:\s*([0-9.]+)\s*(KiB|MiB|GiB)").expect("download size regex")
});

static INSTALL_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Install size:\s*([0-9.]+)\s*(KiB|MiB|GiB)").expect("install size regex")
});

static DOWNLOADED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^-\s*Downloaded:\s*([0-9.]+)\s+MiB,\s*Written:\s*([0-9.]+)\s+MiB")
        .expect("downloaded regex")
});

static CACHE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^-\s*Cache usage:\s*([0-9.]+)\s+MiB,\s*active tasks:\s*(\d+)")
        .expect("cache regex")
});

static DOWNLOAD_SPEED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\+\s*Download\s+-\s*(.*?)\s*\(raw\)\s*/\s*(.*?)\s*\(decompressed\)")
        .expect("download speed regex")
});

static DISK_SPEED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\+\s*Disk\s+-\s*(.*?)\s*\(write\)\s*/\s*(.*?)\s*\(read\)")
        .expect("disk speed regex")
});

/// Parse a `h:mm:ss` duration from capture groups starting at `first`.
fn parse_duration(caps: &regex::Captures<'_>, first: usize) -> Option<Duration> {
    let hours: u64 = caps.get(first)?.as_str().parse().ok()?;
    let minutes: u64 = caps.get(first + 1)?.as_str().parse().ok()?;
    let seconds: u64 = caps.get(first + 2)?.as_str().parse().ok()?;
    Some(Duration::from_secs(hours * 3600 + minutes * 60 + seconds))
}

/// Parse one value from an optional capture.
fn parse_num<T: std::str::FromStr>(caps: Option<regex::Match<'_>>) -> Option<T> {
    caps?.as_str().parse().ok()
}

/// Parse `<value> <unit>` from a size line, normalised to MiB.
///
/// Ki, Mi and Gi are binary multiples, as legendary prints them.
fn parse_size_mib(caps: &regex::Captures<'_>) -> Option<f64> {
    let value: f64 = caps.get(1)?.as_str().parse().ok()?;
    let factor = match caps.get(2)?.as_str() {
        "KiB" => 1.0 / 1024.0,
        "MiB" => 1.0,
        "GiB" => 1024.0,
        _ => return None,
    };
    let mib = value * factor;
    mib.is_finite().then_some(mib)
}

/// Parse `2.95 MiB/s`. `-`, an empty field or another unit yield `None`.
fn parse_speed(caps: Option<regex::Match<'_>>) -> Option<f64> {
    let text = caps?.as_str().trim();
    if text.is_empty() || text.starts_with('-') {
        return None;
    }
    let mut tokens = text.split_whitespace();
    let value: f64 = tokens.next()?.parse().ok()?;
    if tokens.next() != Some("MiB/s") {
        return None;
    }
    Some(value)
}

/// Remove ANSI CSI escape sequences, leaving other text untouched.
fn strip_ansi(line: &str) -> Cow<'_, str> {
    if !line.contains('\u{1b}') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        // CSI introducer, then parameter bytes up to the final byte.
        if chars.peek() == Some(&'[') {
            chars.next();
        }
        for next in chars.by_ref() {
            if ('@'..='~').contains(&next) {
                break;
            }
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../tests/fixtures/legendary/progress.log");

    fn feed(parser: &mut ProgressParser, lines: &str) -> Option<ProgressSample> {
        let mut last = None;
        for line in lines.lines() {
            if let Some(ProgressEvent::Sample(sample)) = parser.feed_line(line) {
                last = Some(sample);
            }
        }
        last
    }

    /// One complete five-line block, with the printed percent as the only
    /// variation the tests need.
    fn block(percent: &str) -> String {
        format!(
            "[DLManager] INFO: = Progress: {percent}% (5347/126502), Running for 00:20:51, ETA: 07:52:34\n\
             [DLManager] INFO:  - Downloaded: 4004.41 MiB, Written: 4559.87 MiB\n\
             [DLManager] INFO:  - Cache usage: 47.00 MiB, active tasks: 32\n\
             [DLManager] INFO:  + Download\t- 2.95 MiB/s (raw) / 3.00 MiB/s (decompressed)\n\
             [DLManager] INFO:  + Disk\t- 0.00 MiB/s (write) / 0.00 MiB/s (read)\n"
        )
    }

    #[test]
    fn size_lines_precede_the_block_and_are_carried_on_it() {
        let mut parser = ProgressParser::new();
        // The totals lines emit no sample of their own.
        assert_eq!(
            parser.feed_line(
                "[cli] INFO: Download size: 24826.47 MiB (Compression savings: 4.6%)"
            ),
            None
        );
        assert_eq!(
            parser.feed_line("[cli] INFO: Install size: 19583.98 MiB"),
            None
        );

        let first = feed(&mut parser, &block("4.23")).expect("first block");
        assert_eq!(first.download_size_mib, Some(24_826.47));
        assert_eq!(first.install_size_mib, Some(19_583.98));

        // The totals belong to the invocation, not to one block.
        let second = feed(&mut parser, &block("4.30")).expect("second block");
        assert_eq!(second.download_size_mib, Some(24_826.47));
        assert_eq!(second.install_size_mib, Some(19_583.98));
    }

    #[test]
    fn size_units_are_normalised_to_mib() {
        let mut parser = ProgressParser::new();
        parser.feed_line("INFO: Download size: 1.5 GiB");
        parser.feed_line("INFO: Install size: 2048 KiB");
        let sample = feed(&mut parser, &block("1.00")).expect("block");
        assert_eq!(sample.download_size_mib, Some(1_536.0));
        assert_eq!(sample.install_size_mib, Some(2.0));
    }

    #[test]
    fn malformed_or_unrelated_size_lines_are_not_guessed() {
        let mut parser = ProgressParser::new();
        for line in [
            "INFO: Download size: many MiB",
            "INFO: Download size: 12",
            "INFO: Download size: 1.5 TB",
            "INFO: Install size:",
            "INFO: Reusable size: 15845.72 MiB (chunks) / 115468.61 MiB (unchanged / skipped)",
        ] {
            assert_eq!(parser.feed_line(line), None, "{line}");
        }
        let sample = feed(&mut parser, &block("1.00")).expect("block");
        assert_eq!(sample.download_size_mib, None, "absent stays None");
        assert_eq!(sample.install_size_mib, None, "absent stays None");
    }

    #[test]
    fn reset_forgets_remembered_totals() {
        let mut parser = ProgressParser::new();
        parser.feed_line("INFO: Download size: 100.00 MiB");
        parser.reset();
        let sample = feed(&mut parser, &block("1.00")).expect("block");
        assert_eq!(sample.download_size_mib, None);
    }

    #[test]
    fn fixture_last_sample_matches_real_values() {
        let mut parser = ProgressParser::new();
        let sample = feed(&mut parser, FIXTURE).expect("fixture yields at least one sample");

        assert_eq!(sample.chunks_done, Some(5347));
        assert_eq!(sample.chunks_total, Some(126502));
        assert_eq!(sample.downloaded_mib, Some(4004.41));
        assert_eq!(sample.written_mib, Some(4559.87));
        assert_eq!(sample.cache_mib, Some(47.0));
        assert_eq!(sample.active_tasks, Some(32));
        assert_eq!(sample.download_raw_mib_s, Some(2.95));
        assert_eq!(sample.download_decomp_mib_s, Some(3.0));
        assert_eq!(sample.disk_write_mib_s, Some(0.0));
        assert_eq!(sample.disk_read_mib_s, Some(0.0));
        assert_eq!(sample.percent, Some(4.23));
        assert_eq!(sample.eta, Some(Duration::from_secs(7 * 3600 + 52 * 60 + 34)));
        assert_eq!(
            sample.running,
            Some(Duration::from_secs(20 * 60 + 51))
        );
    }

    #[test]
    fn fixture_yields_one_sample_per_complete_block() {
        let lines = FIXTURE.lines().count();
        let mut parser = ProgressParser::new();
        let samples = FIXTURE
            .lines()
            .filter_map(|line| parser.feed_line(line))
            .count();
        assert_eq!(samples, lines / 5);
    }

    #[test]
    fn tolerates_missing_prefix_and_carriage_return() {
        let mut parser = ProgressParser::new();
        let sample = feed(
            &mut parser,
            "= Progress: 4.23% (5347/126502), Running for 00:20:51, ETA: 07:52:34\r\n\
             - Downloaded: 4004.41 MiB, Written: 4559.87 MiB\r\n\
             - Cache usage: 47.00 MiB, active tasks: 32\r\n\
             + Download\t- 2.95 MiB/s (raw) / 3.00 MiB/s (decompressed)\r\n\
             + Disk\t- 0.00 MiB/s (write) / 0.00 MiB/s (read)\r\n",
        )
        .expect("sample");
        assert_eq!(sample.chunks_done, Some(5347));
        assert_eq!(sample.eta, Some(Duration::from_secs(28_354)));
    }

    #[test]
    fn tolerates_ansi_codes() {
        let mut parser = ProgressParser::new();
        let sample = feed(
            &mut parser,
            "[DLManager] INFO: \u{1b}[32m= Progress: 4.23% (5347/126502), Running for 00:20:51, ETA: 07:52:34\u{1b}[0m\n\
             [DLManager] INFO:  - Downloaded: 4004.41 MiB, Written: 4559.87 MiB\n\
             [DLManager] INFO:  - Cache usage: 47.00 MiB, active tasks: 32\n\
             [DLManager] INFO:  + Download\t- 2.95 MiB/s (raw) / 3.00 MiB/s (decompressed)\n\
             [DLManager] INFO:  + Disk\t- 0.00 MiB/s (write) / 0.00 MiB/s (read)\n",
        )
        .expect("sample");
        assert_eq!(sample.percent, Some(4.23));
    }

    #[test]
    fn missing_speed_is_none_not_zero() {
        let mut parser = ProgressParser::new();
        let sample = feed(
            &mut parser,
            "[DLManager] INFO: = Progress: 1.00% (1/100), Running for 00:00:01, ETA: 00:00:09\n\
             [DLManager] INFO:  - Downloaded: 1.00 MiB, Written: 1.00 MiB\n\
             [DLManager] INFO:  - Cache usage: 1.00 MiB, active tasks: 1\n\
             [DLManager] INFO:  + Download\t-  MiB/s (raw) /  MiB/s (decompressed)\n\
             [DLManager] INFO:  + Disk\t-  MiB/s (write) / - (read)\n",
        )
        .expect("sample");
        assert_eq!(sample.download_raw_mib_s, None);
        assert_eq!(sample.download_decomp_mib_s, None);
        assert_eq!(sample.disk_write_mib_s, None);
        assert_eq!(sample.disk_read_mib_s, None);
    }

    #[test]
    fn malformed_lines_do_not_panic_or_emit() {
        let mut parser = ProgressParser::new();
        for line in [
            "",
            "[DLManager] INFO:",
            "= Progress: garbage",
            "= Progress: 4.23%",
            "- Downloaded: x MiB, Written: y MiB",
            "+ Download\t- fast (raw) / slow (decompressed)",
            "+ Disk\t- (write) / (read)",
            "\u{1b}[0m",
            "totally unrelated",
        ] {
            assert_eq!(parser.feed_line(line), None);
        }
    }

    #[test]
    fn incomplete_block_emits_nothing() {
        let mut parser = ProgressParser::new();
        assert_eq!(
            parser.feed_line(
                "[DLManager] INFO: = Progress: 4.23% (5347/126502), Running for 00:20:51, ETA: 07:52:34"
            ),
            None
        );
        assert_eq!(
            parser.feed_line(
                "[DLManager] INFO:  - Downloaded: 4004.41 MiB, Written: 4559.87 MiB"
            ),
            None
        );
    }

    #[test]
    fn new_header_discards_incomplete_block() {
        let mut parser = ProgressParser::new();
        parser.feed_line(
            "[DLManager] INFO: = Progress: 1.00% (1/100), Running for 00:00:01, ETA: 00:00:09",
        );
        let sample = feed(
            &mut parser,
            "[DLManager] INFO: = Progress: 2.00% (2/100), Running for 00:00:02, ETA: 00:00:08\n\
             [DLManager] INFO:  - Downloaded: 2.00 MiB, Written: 2.00 MiB\n\
             [DLManager] INFO:  - Cache usage: 2.00 MiB, active tasks: 2\n\
             [DLManager] INFO:  + Download\t- 1.00 MiB/s (raw) / 1.00 MiB/s (decompressed)\n\
             [DLManager] INFO:  + Disk\t- 1.00 MiB/s (write) / 0.00 MiB/s (read)\n",
        )
        .expect("sample");
        assert_eq!(sample.chunks_done, Some(2));
        assert_eq!(sample.downloaded_mib, Some(2.0));
    }
}
