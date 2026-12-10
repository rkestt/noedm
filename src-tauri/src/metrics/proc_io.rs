//! Reading `read_bytes`/`write_bytes` from `/proc/<pid>/io` for the engine
//! process tree.
//!
//! `sample_pgid` walks `/proc`, keeps every process whose fifth `stat` field
//! (`pgrp`) matches, and sums the block-layer byte counters of each readable
//! `/proc/<pid>/io`. Processes that vanish or deny access are skipped: metrics
//! are measured, never fabricated.

use std::fs;

/// One process-group sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PgidSnapshot {
    /// Processes in the group that were readable when scanning.
    pub members: usize,
    /// Sum of `read_bytes` across readable members.
    pub read_bytes: u64,
    /// Sum of `write_bytes` across readable members.
    pub write_bytes: u64,
}

/// Sample `pgid` from `/proc`. Never fails: an unreadable `/proc` yields an
/// empty snapshot. The caller subtracts the group leader if it needs to.
pub fn sample_pgid(pgid: i32) -> PgidSnapshot {
    let mut snapshot = PgidSnapshot::default();
    let entries = match fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!("metrics: cannot scan /proc: {err}");
            return snapshot;
        }
    };
    for entry in entries.flatten() {
        let pid: i32 = match entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        {
            Some(pid) => pid,
            None => continue, // /proc has non-numeric entries too
        };
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(_) => continue,
        };
        match parse_state_pgrp(&stat) {
            Some((state, pgrp)) if pgrp == pgid && state_counted(state) => {}
            _ => continue,
        }
        snapshot.members += 1;
        let io = match fs::read_to_string(format!("/proc/{pid}/io")) {
            Ok(io) => io,
            Err(_) => continue, // group member without permission: count it, no bytes
        };
        if let Some((read, write)) = parse_io(&io) {
            snapshot.read_bytes += read;
            snapshot.write_bytes += write;
        }
    }
    snapshot
}

/// Zombies (`Z`) and dead processes (`X`/`x`) are not counted: their byte
/// counters are meaningless and a zombie must not inflate the member count
/// of a group that already exited.
fn state_counted(state: char) -> bool {
    !matches!(state, 'Z' | 'X' | 'x')
}

/// Fifth field of `/proc/<pid>/stat`: `pgrp`.
///
/// `comm` (field 2) may contain spaces and parentheses, so parsing starts
/// after the *last* `)`. The following tokens are state, ppid, pgrp.
#[cfg(test)]
fn parse_pgrp(stat: &str) -> Option<i32> {
    parse_state_pgrp(stat).map(|(_, pgrp)| pgrp)
}

/// `(state, pgrp)` fields 3 and 5 of `/proc/<pid>/stat`.
fn parse_state_pgrp(stat: &str) -> Option<(char, i32)> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse().ok()?;
    Some((state, pgrp))
}

/// `read_bytes` and `write_bytes` from `/proc/<pid>/io`; both must be present.
fn parse_io(io: &str) -> Option<(u64, u64)> {
    let mut read_bytes = None;
    let mut write_bytes = None;
    for line in io.lines() {
        if let Some(value) = line.strip_prefix("read_bytes:") {
            read_bytes = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("write_bytes:") {
            write_bytes = value.trim().parse().ok();
        }
    }
    Some((read_bytes?, write_bytes?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Realistic layout: field 2 contains spaces and parentheses.
    const STAT: &str = "4242 (proc (with) parens) S 1 4242 4242 0 -1 4194560 100 0 0 0 3 4 0 0 20 0 1 0 1234 5678 910";

    #[test]
    fn parses_pgrp_after_last_parenthesis() {
        assert_eq!(parse_pgrp(STAT), Some(4242));
        assert_eq!(parse_pgrp("42 (x) S 1 7"), Some(7));
    }

    #[test]
    fn rejects_truncated_stat() {
        assert_eq!(parse_pgrp("42 (short)"), None);
        assert_eq!(parse_pgrp("42 no comm here S 1 2"), None);
        assert_eq!(parse_pgrp(""), None);
    }

    #[test]
    fn parses_byte_counters() {
        let io = "rchar: 100\nwchar: 200\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n";
        assert_eq!(parse_io(io), Some((4096, 8192)));
        assert_eq!(parse_io("rchar: 1\n"), None);
        assert_eq!(parse_io("read_bytes: x\nwrite_bytes: 2\n"), None);
    }

    #[test]
    fn zombie_and_dead_states_are_not_counted() {
        assert!(!state_counted('Z'));
        assert!(!state_counted('X'));
        assert!(!state_counted('x'));
        assert!(state_counted('S'));
        assert!(state_counted('T'), "stopped (paused) members still count");
        assert!(state_counted('R'));
        let zombie = "4242 (proc) Z 1 4242";
        assert_eq!(parse_state_pgrp(zombie), Some(('Z', 4242)));
    }

    #[test]
    fn samples_current_process_group() {
        let pgid = unsafe { libc::getpgrp() };
        let snapshot = sample_pgid(pgid);
        assert!(
            snapshot.members >= 1,
            "current process group must contain at least this process"
        );
    }
}
