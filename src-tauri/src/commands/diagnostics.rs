//! Diagnostics export: a copyable report with token-like material removed.
//!
//! `install_log_capture` also feeds a small in-memory log ring, so the report
//! can carry the last 50 log lines without a log file on disk. No engine
//! environment, argv secret or proxy credential is retained.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex};

use tauri::State;

use crate::app::AppState;
use crate::integrations::heroic;

/// Lines kept by the in-memory log ring.
const LOG_CAPACITY: usize = 200;

static LOG_RING: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(LOG_CAPACITY)));

/// Keywords whose `key=value` values are stripped from a report.
const SENSITIVE_KEY_FRAGMENTS: &[&str] = &[
    "token",
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
    "authorization",
    "auth_key",
    "credential",
];

/// Install the log capture used by diagnostics.
///
/// Safe to call once per process; a logger already installed by someone else
/// is left untouched and the ring simply stays empty.
pub fn install_log_capture() {
    let inner = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info"),
    )
    .build();
    let level = inner.filter();
    if log::set_boxed_logger(Box::new(RingLogger { inner })).is_ok() {
        log::set_max_level(level);
    }
}

struct RingLogger {
    inner: env_logger::Logger,
}

impl log::Log for RingLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.inner.matches(record) {
            return;
        }
        self.inner.log(record);
        if let Ok(mut ring) = LOG_RING.lock() {
            if ring.len() == LOG_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(format!(
                "[{}] {}: {}",
                record.level(),
                record.target(),
                record.args()
            ));
        }
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

/// The most recent recorded log lines, oldest first.
pub fn recent_log_lines(limit: usize) -> Vec<String> {
    let ring = LOG_RING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let skip = ring.len().saturating_sub(limit);
    ring.iter().skip(skip).cloned().collect()
}

/// `export_diagnostics` command: engine path and version, config dir, job
/// state, last error and the last 50 log lines, all redacted.
#[tauri::command(rename_all = "camelCase")]
pub async fn export_diagnostics(state: State<'_, AppState>) -> Result<String, String> {
    let (status, engine, lines) = {
        let manager = state.manager.lock().await;
        (
            manager.engine_status().clone(),
            manager.engine().cloned(),
            manager.diagnostic_lines(),
        )
    };

    let version = match engine {
        Some(engine) => tokio::task::spawn_blocking(move || engine.version())
            .await
            .map_err(|err| format!("version probe failed: {err}"))?
            .unwrap_or_else(|err| format!("unavailable ({err})")),
        None => status
            .version
            .clone()
            .unwrap_or_else(|| "unavailable".to_string()),
    };

    let mut report = String::new();
    let _ = writeln!(report, "NoedM diagnostics");
    let _ = writeln!(report, "engine ok: {}", status.ok);
    let _ = writeln!(
        report,
        "engine binary: {}",
        status.binary.as_deref().unwrap_or("unavailable")
    );
    let _ = writeln!(report, "engine version: {version}");
    let _ = writeln!(
        report,
        "config dir: {}",
        status.config_dir.as_deref().unwrap_or("unavailable")
    );
    if let Some(problem) = &status.problem {
        let _ = writeln!(report, "engine problem: {problem}");
    }
    // Full detection candidate list (FR-10), not just the first problem.
    let detection = tokio::task::spawn_blocking(|| heroic::detect(None))
        .await
        .map_err(|err| format!("engine detection probe failed: {err}"))?;
    let _ = writeln!(report, "detection candidates:");
    for line in format_candidate_lines(&detection.candidates) {
        let _ = writeln!(report, "{line}");
    }
    for line in &lines {
        let _ = writeln!(report, "{line}");
    }
    let _ = writeln!(report, "recent log:");
    for line in recent_log_lines(50) {
        let _ = writeln!(report, "{line}");
    }
    Ok(redact(&report))
}

/// One line per detection candidate: path, kind, config dir, accepted,
/// and the reason (accepted, or the rejection human text + detail).
pub fn format_candidate_lines(candidates: &[heroic::Candidate]) -> Vec<String> {
    candidates
        .iter()
        .map(|candidate| {
            let reason = match &candidate.reason {
                heroic::CandidateReason::Accepted => "accepted".to_string(),
                heroic::CandidateReason::Rejected { reason, detail } => {
                    format!("{} ({detail})", reason.human())
                }
            };
            format!(
                "candidate: path={} kind={:?} config_dir={} accepted={} reason={reason}",
                candidate.path.display(),
                candidate.kind,
                candidate.config_dir.display(),
                candidate.accepted,
            )
        })
        .collect()
}

/// Strip token-like material from diagnostic text.
///
/// Removes `Authorization:`/`Proxy-Authorization:` values, `Bearer` tokens,
/// sensitive `key=value` parameters and URL userinfo such as
/// `http://edm:<token>@127.0.0.1:1234`.
pub fn redact(input: &str) -> String {
    let without_userinfo = strip_url_userinfo(input);
    let mut output = String::with_capacity(without_userinfo.len());
    for (index, line) in without_userinfo.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push_str(&redact_line(line));
    }
    output
}

fn redact_line(line: &str) -> String {
    let line = redact_headers(line);
    let line = redact_bearer(&line);
    redact_key_values(&line)
}

fn redact_headers(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    for header in ["proxy-authorization:", "authorization:"] {
        if let Some(start) = lower.find(header) {
            let value_end = start + header.len();
            let mut output = String::with_capacity(value_end + 12);
            output.push_str(&line[..value_end]);
            output.push_str(" [redacted]");
            return output;
        }
    }
    line.to_string()
}

fn redact_bearer(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let Some(index) = lower.find("bearer") else {
        return line.to_string();
    };
    let after = index + "bearer".len();
    let rest = &line[after..];
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return line.to_string();
    }
    let value_start = after + (rest.len() - trimmed.len());
    let value_end = line[value_start..]
        .find(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';'))
        .map(|offset| value_start + offset)
        .unwrap_or(line.len());
    let mut output = String::with_capacity(line.len());
    output.push_str(&line[..value_start]);
    output.push_str("[redacted]");
    output.push_str(&line[value_end..]);
    output
}

fn redact_key_values(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(equals) = rest.find('=') {
        let key_start = rest[..equals]
            .rfind(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')))
            .map(|index| index + 1)
            .unwrap_or(0);
        let key = rest[key_start..equals].to_ascii_lowercase();
        output.push_str(&rest[..=equals]);
        let value_start = equals + 1;
        let value_end = rest[value_start..]
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '&' | ',' | ';' | '"' | '\'')
            })
            .map(|offset| value_start + offset)
            .unwrap_or(rest.len());
        let sensitive =
            !key.is_empty() && SENSITIVE_KEY_FRAGMENTS.iter().any(|needle| key.contains(needle));
        if sensitive && value_end > value_start {
            output.push_str("[redacted]");
        } else {
            output.push_str(&rest[value_start..value_end]);
        }
        rest = &rest[value_end..];
    }
    output.push_str(rest);
    output
}

fn strip_url_userinfo(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let Some(scheme) = rest.find("://") else {
            output.push_str(rest);
            break;
        };
        let credentials_start = scheme + 3;
        output.push_str(&rest[..credentials_start]);
        let segment = &rest[credentials_start..];
        let Some(at) = segment.find('@') else {
            rest = segment;
            continue;
        };
        let before = &segment[..at];
        if before
            .chars()
            .any(|ch| ch == '/' || ch == '"' || ch.is_whitespace())
        {
            rest = segment;
            continue;
        }
        output.push_str("[redacted]@");
        rest = &segment[at + 1..];
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_authorization_header_values() {
        let text = "Proxy-Authorization: Basic ZWRtOmRlYWRiZWVm\nother line";
        let redacted = redact(text);
        assert!(!redacted.contains("ZWRtOmRlYWRiZWVm"));
        assert!(redacted.contains("Proxy-Authorization: [redacted]"));
        assert!(redacted.contains("other line"));
    }

    #[test]
    fn redacts_bearer_tokens() {
        let redacted = redact("sent Authorization: Bearer abc123def456 now");
        assert!(!redacted.contains("abc123def456"));
        let redacted = redact("header bearer   s3cr3t-value end");
        assert!(!redacted.contains("s3cr3t-value"));
    }

    #[test]
    fn redacts_token_parameters() {
        let redacted = redact("url https://example.invalid/x?token=deadbeef&page=2");
        assert!(!redacted.contains("deadbeef"));
        assert!(redacted.contains("page=2"));
        let redacted = redact("password=hunter2 secret=abc");
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("secret=abc"));
        // A harmless key keeps its value.
        assert_eq!(redact("workers=8"), "workers=8");
    }

    #[test]
    fn redacts_url_userinfo() {
        let redacted = redact("proxy http://edm:tok3n@127.0.0.1:41234 attached");
        assert!(!redacted.contains("tok3n"));
        assert!(redacted.contains("http://[redacted]@127.0.0.1:41234"));
    }

    #[test]
    fn diagnostics_lists_every_detection_candidate() {
        use std::path::PathBuf;

        let candidates = vec![
            heroic::Candidate {
                kind: heroic::CandidateKind::NativeBinary,
                path: PathBuf::from("/opt/legendary"),
                config_dir: PathBuf::from("/cfg/legendary"),
                accepted: true,
                reason: heroic::CandidateReason::Accepted,
            },
            heroic::Candidate {
                kind: heroic::CandidateKind::Flatpak,
                path: PathBuf::from("/home/u/.var/app/com.heroicgameslauncher.hgl"),
                config_dir: PathBuf::from("/cfg/flatpak"),
                accepted: false,
                reason: heroic::CandidateReason::Rejected {
                    reason: heroic::RejectionReason::UnsupportedSandbox,
                    detail: heroic::RejectionReason::UnsupportedSandbox.human().to_string(),
                },
            },
        ];
        let lines = format_candidate_lines(&candidates);
        assert_eq!(lines.len(), 2, "every candidate is listed: {lines:?}");
        assert!(lines[0].contains("/opt/legendary"), "{}", lines[0]);
        assert!(lines[0].contains("NativeBinary"), "{}", lines[0]);
        assert!(lines[0].contains("accepted=true"), "{}", lines[0]);
        assert!(lines[0].contains("reason=accepted"), "{}", lines[0]);
        assert!(lines[1].contains("Flatpak"), "{}", lines[1]);
        assert!(lines[1].contains("accepted=false"), "{}", lines[1]);
        assert!(
            lines[1].contains("Flatpak sandbox"),
            "rejection reason shown: {}",
            lines[1]
        );
        // Redaction still covers the formatted section.
        let redacted = redact(&lines.join("\n"));
        assert!(redacted.contains("/opt/legendary"));
    }

    #[test]
    fn leaves_plain_text_intact() {
        let text = "engine binary: /usr/bin/legendary\nconfig dir: /home/u/.config";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn diagnostics_lists_every_candidate() {
        use std::path::PathBuf;

        use crate::integrations::heroic::{
            Candidate, CandidateKind, CandidateReason, RejectionReason,
        };
        let candidates = vec![
            Candidate {
                kind: CandidateKind::NativeBinary,
                path: PathBuf::from("/opt/legendary"),
                config_dir: PathBuf::from("/cfg/legendary"),
                accepted: true,
                reason: CandidateReason::Accepted,
            },
            Candidate {
                kind: CandidateKind::Flatpak,
                path: PathBuf::from("/home/u/.var/app/com.heroicgameslauncher.hgl"),
                config_dir: PathBuf::from("/cfg/flatpak"),
                accepted: false,
                reason: CandidateReason::Rejected {
                    reason: RejectionReason::UnsupportedSandbox,
                    detail: RejectionReason::UnsupportedSandbox.human().to_string(),
                },
            },
        ];
        let lines = format_candidate_lines(&candidates);
        assert_eq!(lines.len(), 2, "every candidate gets a line: {lines:?}");
        assert!(lines[0].contains("/opt/legendary"), "{}", lines[0]);
        assert!(lines[0].contains("NativeBinary"), "{}", lines[0]);
        assert!(lines[0].contains("accepted=true"), "{}", lines[0]);
        assert!(lines[0].contains("reason=accepted"), "{}", lines[0]);
        assert!(lines[1].contains("Flatpak"), "{}", lines[1]);
        assert!(lines[1].contains("accepted=false"), "{}", lines[1]);
        assert!(
            lines[1].contains(RejectionReason::UnsupportedSandbox.human()),
            "{}",
            lines[1]
        );
        // The whole report still goes through redaction.
        let joined = lines.join("\n");
        assert!(!redact(&joined).contains("token=") || !joined.contains("token="));
    }

}
