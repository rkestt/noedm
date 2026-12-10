//! Capability probing: which long flags the engine accepts.
//!
//! legendary's argparse defines the authoritative flag set, so the flags are
//! read from `install --help` and `update --help` instead of being assumed
//! from a version number.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

/// Long flags accepted by the engine, e.g. `--max-workers`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    flags: HashSet<String>,
}

impl Capabilities {
    /// Whether `flag` (a full token such as `--max-workers`) is accepted.
    pub fn supports(&self, flag: &str) -> bool {
        self.flags.contains(flag)
    }

    /// All long flags found in the probed help output.
    pub fn flags(&self) -> impl Iterator<Item = &str> {
        self.flags.iter().map(String::as_str)
    }

    fn extend_from_help(&mut self, help: &str) {
        for token in help.split_whitespace() {
            let flag = token.trim_end_matches([',', '.', ')', ']', ':']);
            if flag.starts_with("--") && flag.len() > 2 {
                self.flags.insert(flag.to_string());
            }
        }
    }
}

/// Probe `binary install --help` and `binary update --help`.
///
/// A missing binary or a failing help command yields an empty capability set;
/// the caller decides whether that is fatal.
pub fn probe(binary: &Path) -> Capabilities {
    let mut caps = Capabilities::default();
    for subcommand in ["install", "update"] {
        let output = Command::new(binary)
            .args([OsString::from(subcommand), OsString::from("--help")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                caps.extend_from_help(&stdout);
                caps.extend_from_help(&stderr);
            }
            Err(err) => {
                log::debug!("capability probe failed for {subcommand}: {err}");
            }
        }
    }
    caps
}

/// Identity of a probed binary: path, mtime, size and content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityKey {
    pub path: PathBuf,
    pub mtime: Option<SystemTime>,
    pub size: u64,
    pub sha256: String,
}

impl CapabilityKey {
    /// Compute the key from the file on disk. Returns `None` when the file
    /// cannot be read; a missing binary has no capability identity.
    pub fn of(binary: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(binary).ok()?;
        let mut file = File::open(binary).ok()?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let read = file.read(&mut buf).ok()?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        Some(Self {
            path: binary.to_path_buf(),
            mtime: metadata.modified().ok(),
            size: metadata.len(),
            sha256: hex::encode(hasher.finalize()),
        })
    }
}

/// In-memory capability cache. Disk persistence is deliberate future work.
#[derive(Debug, Default)]
pub struct CapabilityCache {
    entry: Option<(CapabilityKey, Capabilities)>,
}

impl CapabilityCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The sha256 of the binary behind the cached entry, for diagnostics.
    /// `None` until the first successful probe.
    pub fn last_sha256(&self) -> Option<&str> {
        self.entry.as_ref().map(|(key, _)| key.sha256.as_str())
    }

    /// Return cached capabilities when `binary` is byte-identical to the last
    /// probe, otherwise probe and replace the entry.
    pub fn get_or_probe(&mut self, binary: &Path) -> Capabilities {
        let Some(key) = CapabilityKey::of(binary) else {
            return Capabilities::default();
        };
        if let Some((cached_key, caps)) = &self.entry {
            if *cached_key == key {
                return caps.clone();
            }
        }
        let caps = probe(binary);
        self.entry = Some((key, caps.clone()));
        caps
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::*;
    use crate::engine::legendary::test_support::write_script;

    fn fake_binary(dir: &Path, label: &str, body: &str) -> PathBuf {
        write_script(dir, label, body)
    }

    /// `probe` reports an empty set when the script cannot be executed, so
    /// give a freshly written script a bounded number of attempts before
    /// believing that result. Assertions below are unchanged.
    fn probe_ready(binary: &Path) -> Capabilities {
        let mut caps = Capabilities::default();
        for attempt in 0..6u64 {
            caps = probe(binary);
            if caps.flags().next().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5 + attempt * 10));
        }
        caps
    }

    #[test]
    fn detects_flags_from_help_text() {
        let dir = tempfile::tempdir().unwrap();
        let binary = fake_binary(
            dir.path(),
            "detects_flags_from_help_text",
            "#!/bin/sh\nprintf '%s\\n' 'options:' '  --max-workers <num>  Maximum amount of download workers' '  --skip-sdl           Skip SDL prompt'\n",
        );

        let caps = probe_ready(&binary);
        assert!(caps.supports("--max-workers"));
        assert!(caps.supports("--skip-sdl"));
        assert!(!caps.supports("--fake-flag"));
    }

    #[test]
    fn cache_reuses_entry_for_unchanged_binary() {
        let dir = tempfile::tempdir().unwrap();
        let binary = fake_binary(
            dir.path(),
            "cache_reuses_entry_for_unchanged_binary",
            "#!/bin/sh\nprintf '%s\\n' '  --max-workers'\n",
        );
        // Fail here, with a clear message, if the script never becomes
        // executable; the cache path below must then succeed immediately.
        assert!(probe_ready(&binary).supports("--max-workers"));

        let mut cache = CapabilityCache::new();
        assert!(cache.get_or_probe(&binary).supports("--max-workers"));
        assert!(cache.get_or_probe(&binary).supports("--max-workers"));
    }
}
