//! legendary CLI driver: version gate, JSON queries and update detection.
//!
//! Every invocation goes through [`LegendaryCli::run_capture`], which builds a
//! `std::process::Command` directly from an argument vector. No shell is
//! involved and no command line string is ever assembled.
//!
//! Ground truth: legendary 0.21.1 ("Lowlife"), as bundled with the Heroic
//! launcher.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::error::{EdmError, Result};

/// Environment variable legendary reads its configuration directory from.
const CONFIG_ENV: &str = "LEGENDARY_CONFIG_PATH";

/// Version number of a legendary release, e.g. `0.21.1`.
static VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+\.\d+\.\d+").expect("hardcoded version regex"));

/// Location of the legendary executable and the config directory it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegendaryCli {
    pub binary: PathBuf,
    pub config_dir: PathBuf,
}

impl LegendaryCli {
    pub fn new(binary: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            config_dir: config_dir.into(),
        }
    }

    /// Run one legendary invocation with `LEGENDARY_CONFIG_PATH` set.
    ///
    /// stdin is `/dev/null`; stdout and stderr are always captured separately.
    /// A non-zero exit status becomes an [`EdmError::Engine`] error that still
    /// carries the captured output in its message.
    pub fn run_capture(&self, args: &[OsString]) -> Result<Output> {
        let output = Command::new(&self.binary)
            .args(args)
            .env(CONFIG_ENV, &self.config_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail = stderr.lines().last().unwrap_or("").trim();
            return Err(EdmError::Engine(format!(
                "legendary {args:?} exited with {}: {tail}",
                output.status
            )));
        }
        Ok(output)
    }

    /// Parse the release version from `--version`.
    ///
    /// Expected line: `legendary version "0.21.1", codename "Lowlife"`.
    pub fn version(&self) -> Result<String> {
        let output = self.run_capture(&[OsString::from("--version")])?;
        let text = String::from_utf8_lossy(&output.stdout);
        VERSION_RE
            .find(&text)
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| EdmError::Engine("legendary --version printed no version".to_string()))
    }

    /// List games installed through legendary.
    ///
    /// Uses `list-installed --json`, which legendary 0.21.1 supports and
    /// prints as a JSON array on stdout. That flag was verified against the
    /// bundled binary; the human-readable `list-installed` output and
    /// `installed.json` are not parsed.
    pub fn list_installed(&self) -> Result<Vec<InstalledGame>> {
        let output = self.run_capture(&[
            OsString::from("list-installed"),
            OsString::from("--json"),
        ])?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_json_document(&stdout)
    }

    /// List games the account owns (catalog entries, installed or not).
    ///
    /// Uses `list --json` (verified against legendary 0.21.1: a JSON array
    /// on stdout with `app_name` and `app_title` per entry). Titles may be
    /// missing or null-adjacent values; those entries are kept with
    /// `title: None` instead of failing the whole list.
    pub fn list_owned(&self) -> Result<Vec<OwnedGame>> {
        let output = self.run_capture(&[
            OsString::from("list"),
            OsString::from("--json"),
        ])?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_owned_games(&stdout)
    }

    /// Fetch catalog and install metadata for one app.
    ///
    /// Runs `info <app> --platform Windows --json`. legendary prefixes stdout
    /// with log lines such as `[Core] INFO: ...`, so the JSON document is
    /// located instead of assuming the output is pure JSON.
    pub fn info(&self, app: &str) -> Result<InfoJson> {
        let output = self.run_capture(&[
            OsString::from("info"),
            OsString::from(app),
            OsString::from("--platform"),
            OsString::from("Windows"),
            OsString::from("--json"),
        ])?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_json_document(&stdout)
    }

    /// Compare the catalog version with the installed version.
    ///
    /// Any failure (engine error, missing versions, unparsable output) yields
    /// [`UpdateState::Unknown`]. It never claims the game is up to date when
    /// the comparison could not be made.
    pub fn check_update(&self, app: &str) -> Result<UpdateInfo> {
        let info = match self.info(app) {
            Ok(info) => info,
            Err(err) => return Ok(UpdateInfo::unknown(app, format!("info failed: {err}"))),
        };

        let latest = non_empty(&info.app_version);
        let installed = info
            .install
            .as_ref()
            .and_then(|install| install.version.as_deref())
            .and_then(non_empty);

        let (installed, latest) = match (installed, latest) {
            (Some(installed), Some(latest)) => (installed, latest),
            (None, _) => {
                return Ok(UpdateInfo::unknown(
                    app,
                    "engine reports no installed version".to_string(),
                ))
            }
            (_, None) => {
                return Ok(UpdateInfo::unknown(
                    app,
                    "engine reports no catalog version".to_string(),
                ))
            }
        };

        let state = if installed == latest {
            UpdateState::UpToDate
        } else {
            UpdateState::Available
        };
        Ok(UpdateInfo {
            app_name: info.app_name,
            installed_version: Some(installed.to_string()),
            latest_version: Some(latest.to_string()),
            state,
        })
    }
}

/// One owned catalog entry, as returned by `list --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnedGame {
    pub app_name: String,
    /// Catalog title (`app_title`); `None` when the engine gave none usable.
    pub title: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct RawOwned {
    #[serde(default)]
    app_name: String,
    /// legendary 0.21.1 calls it `app_title`; `title` accepted defensively.
    #[serde(default, alias = "title")]
    app_title: Option<String>,
}

/// Parse `list --json` output (log prefix tolerated). Entries without an
/// app name are dropped; missing/empty titles become `None`.
pub fn parse_owned_games(text: &str) -> Result<Vec<OwnedGame>> {
    let raw: Vec<RawOwned> = parse_json_document(text)?;
    Ok(raw
        .into_iter()
        .filter_map(|entry| {
            let app_name = entry.app_name.trim().to_string();
            if app_name.is_empty() {
                return None;
            }
            Some(OwnedGame {
                app_name,
                title: entry.app_title.and_then(|title| non_empty(&title).map(str::to_string)),
            })
        })
        .collect())
}

/// One installed game, as returned by `list-installed --json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InstalledGame {
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub install_path: Option<PathBuf>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub install_size: Option<u64>,
    #[serde(default)]
    pub install_tags: Vec<String>,
    #[serde(default)]
    pub base_urls: Vec<String>,
}

/// The subset of `info --json` this crate needs.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(from = "RawInfo")]
pub struct InfoJson {
    pub app_name: String,
    pub app_title: String,
    pub app_version: String,
    pub manifest: ManifestInfo,
    pub install: Option<InstallInfo>,
}

/// Manifest sizes from `info --json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ManifestInfo {
    /// Compressed download size in bytes (`manifest.download_size`).
    #[serde(default)]
    pub download_size: Option<u64>,
    /// On-disk size in bytes; legendary names this `manifest.disk_size`.
    #[serde(default, alias = "disk_size")]
    pub install_size: Option<u64>,
}

/// Current installation, present only when the app is installed.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InstallInfo {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub install_path: Option<PathBuf>,
}

/// Result of comparing catalog and installed versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateState {
    /// A newer catalog version exists.
    Available,
    /// Installed version equals the catalog version.
    UpToDate,
    /// Comparison was impossible; `reason` says why.
    Unknown { reason: String },
}

/// Update check outcome for one app.
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub app_name: String,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub state: UpdateState,
}

impl UpdateInfo {
    fn unknown(app: &str, reason: String) -> Self {
        Self {
            app_name: app.to_string(),
            installed_version: None,
            latest_version: None,
            state: UpdateState::Unknown { reason },
        }
    }
}

/// legendary nests game fields under `game` and manifest sizes at top level.
#[derive(Debug, Default, Deserialize)]
struct RawInfo {
    #[serde(default)]
    game: RawGame,
    #[serde(default)]
    manifest: ManifestInfo,
    #[serde(default)]
    install: Option<InstallInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct RawGame {
    #[serde(default)]
    app_name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    version: String,
}

impl From<RawInfo> for InfoJson {
    fn from(raw: RawInfo) -> Self {
        Self {
            app_name: raw.game.app_name,
            app_title: raw.game.title,
            app_version: raw.game.version,
            manifest: raw.manifest,
            install: raw.install,
        }
    }
}

/// Trim the leading log lines legendary writes to stdout, then deserialize.
fn parse_json_document<T>(text: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    for (index, ch) in text.char_indices() {
        if ch != '{' && ch != '[' {
            continue;
        }
        let mut de = serde_json::Deserializer::from_str(&text[index..]);
        if let Ok(value) = T::deserialize(&mut de) {
            return Ok(value);
        }
    }
    Err(EdmError::Engine(
        "engine output contains no JSON document".to_string(),
    ))
}

fn non_empty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::error::EdmError;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Write `script` to a unique executable file under `dir`.
    ///
    /// The file is written, synced and closed before `chmod`, and its name
    /// carries the test label plus a counter, so parallel tests never share a
    /// path and never exec a file another thread still holds open for writing.
    pub(crate) fn write_script(dir: &Path, label: &str, script: &str) -> PathBuf {
        let name = format!(
            "legendary-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(name);
        let mut file = fs::File::create(&path).expect("create fake binary");
        file.write_all(script.as_bytes())
            .expect("write fake binary");
        file.sync_all().expect("sync fake binary");
        drop(file);

        let mut perms = fs::metadata(&path)
            .expect("stat fake binary")
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod fake binary");
        path
    }

    /// Retry `op` while it fails with `ETXTBSY`, with a short bounded backoff.
    /// Any other error is returned immediately.
    pub(crate) fn retry_on_etxtbsy<T>(
        mut op: impl FnMut() -> Result<T, EdmError>,
    ) -> Result<T, EdmError> {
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
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::test_support::{retry_on_etxtbsy, write_script};
    use super::*;

    /// Write a fake legendary script that ignores its arguments and prints
    /// `script` on stdout.
    fn fake_cli(dir: &Path, label: &str, script: &str) -> LegendaryCli {
        let binary = write_script(dir, label, script);
        LegendaryCli::new(&binary, dir.join("config"))
    }

    /// Exec once with bounded retries, so a freshly written script that the
    /// filesystem still reports as busy cannot fail the test. Any successful
    /// exec counts, so this works for scripts whose stdout is not a version.
    fn exec_ready(cli: &LegendaryCli) {
        use std::ffi::OsString;

        retry_on_etxtbsy(|| cli.run_capture(&[OsString::from("--version")]))
            .expect("fake legendary binary is executable");
    }

    #[test]
    fn version_parses_release_number() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            dir.path(),
            "version_parses_release_number",
            "#!/bin/sh\nprintf '%s\\n' 'legendary version \"0.21.1\", codename \"Lowlife\"'\n",
        );
        assert_eq!(
            retry_on_etxtbsy(|| cli.version()).unwrap(),
            "0.21.1"
        );
    }

    #[test]
    fn version_rejects_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            dir.path(),
            "version_rejects_garbage",
            "#!/bin/sh\nprintf '%s\\n' 'not a version'\n",
        );
        assert!(retry_on_etxtbsy(|| cli.version()).is_err());
    }

    #[test]
    fn info_reads_nested_fields_and_skips_log_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{"game":{"app_name":"Fortnite","title":"Fortnite","version":"v2"},"manifest":{"download_size":159407720287,"disk_size":166246568715},"install":{"version":"v1","install_path":"/games/Fortnite"}}"#;
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' '[Core] INFO: Trying to re-use existing login session...'\nprintf '%s\\n' '{json}'\n"
        );
        let cli = fake_cli(
            dir.path(),
            "info_reads_nested_fields_and_skips_log_prefix",
            &script,
        );
        exec_ready(&cli);

        let info = cli.info("Fortnite").unwrap();
        assert_eq!(info.app_name, "Fortnite");
        assert_eq!(info.app_title, "Fortnite");
        assert_eq!(info.app_version, "v2");
        assert_eq!(info.manifest.download_size, Some(159_407_720_287));
        assert_eq!(info.manifest.install_size, Some(166_246_568_715));
        let install = info.install.unwrap();
        assert_eq!(install.version.as_deref(), Some("v1"));
        assert_eq!(install.install_path.unwrap(), PathBuf::from("/games/Fortnite"));
    }

    #[test]
    fn check_update_reports_available() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{"game":{"app_name":"A","version":"v2"},"install":{"version":"v1"}}"#;
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n");
        let cli = fake_cli(dir.path(), "check_update_reports_available", &script);
        exec_ready(&cli);

        let update = cli.check_update("A").unwrap();
        assert_eq!(update.state, UpdateState::Available);
        assert_eq!(update.installed_version.as_deref(), Some("v1"));
        assert_eq!(update.latest_version.as_deref(), Some("v2"));
    }

    #[test]
    fn check_update_reports_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{"game":{"app_name":"A","version":"v1"},"install":{"version":"v1"}}"#;
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n");
        let cli = fake_cli(dir.path(), "check_update_reports_up_to_date", &script);
        exec_ready(&cli);

        assert_eq!(cli.check_update("A").unwrap().state, UpdateState::UpToDate);
    }

    #[test]
    fn check_update_turns_garbage_into_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fake_cli(
            dir.path(),
            "check_update_turns_garbage_into_unknown",
            "#!/bin/sh\nprintf '%s\\n' 'garbage'\n",
        );
        // This script cannot be warmed through `version()`; a transient exec
        // failure also lands in `Unknown`, which is the asserted outcome.
        let update = cli.check_update("A").unwrap();
        assert!(matches!(update.state, UpdateState::Unknown { .. }));
    }

    #[test]
    fn check_update_turns_missing_install_into_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{"game":{"app_name":"A","version":"v2"}}"#;
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n");
        let cli = fake_cli(
            dir.path(),
            "check_update_turns_missing_install_into_unknown",
            &script,
        );
        exec_ready(&cli);

        assert!(matches!(
            cli.check_update("A").unwrap().state,
            UpdateState::Unknown { .. }
        ));
    }

    #[test]
    fn list_owned_parses_recorded_fixture_tolerating_missing_titles() {
        // Shape recorded from legendary 0.21.1 `list --json` (extra keys the
        // parser ignores included); one entry lacks a usable title.
        let fixture = r#"[{"app_name":"Heron","app_title":"Alan Wake","achievements":{},"base_urls":[]},{"app_name":"Fortnite","app_title":"Fortnite"},{"app_name":"NoTitleApp"},{"app_name":"NullTitle","app_title":null},{"app_title":"orphan without name"}]"#;
        let owned = parse_owned_games(fixture).unwrap();
        assert_eq!(
            owned,
            vec![
                OwnedGame {
                    app_name: "Heron".to_string(),
                    title: Some("Alan Wake".to_string()),
                },
                OwnedGame {
                    app_name: "Fortnite".to_string(),
                    title: Some("Fortnite".to_string()),
                },
                OwnedGame {
                    app_name: "NoTitleApp".to_string(),
                    title: None,
                },
                OwnedGame {
                    app_name: "NullTitle".to_string(),
                    title: None,
                },
            ]
        );
        // Log-prefixed output parses too, like `info --json`.
        let prefixed = format!("[Core] INFO: log line\n{fixture}");
        assert_eq!(parse_owned_games(&prefixed).unwrap().len(), 4);
    }

    #[test]
    fn list_installed_reads_json_array() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"[{"app_name":"Fortnite","install_path":"/games/Fortnite","version":"v1","install_size":123,"install_tags":["A"],"base_urls":["https://cdn.example/"]}]"#;
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n");
        let cli = fake_cli(dir.path(), "list_installed_reads_json_array", &script);
        exec_ready(&cli);

        let games = cli.list_installed().unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].app_name, "Fortnite");
        assert_eq!(games[0].install_path.as_deref(), Some(Path::new("/games/Fortnite")));
        assert_eq!(games[0].install_size, Some(123));
        assert_eq!(games[0].install_tags, vec!["A".to_string()]);
    }
}
