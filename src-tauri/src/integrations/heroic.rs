//! Heroic Games Launcher detection and the reasons it may be rejected as a
//! companion host.
//!
//! The launcher ships a bundled legendary binary and keeps a private legendary
//! config directory next to its own `config.json`. Detection probes every
//! candidate in a fixed order and accepts only a binary and config directory
//! that are actually usable: regular file, executable, not world-writable,
//! `--version` parses, config dir contains `installed.json` and is writable.
//!
//! No user name or home directory is hardcoded; `$HOME` and
//! `$XDG_CONFIG_HOME` are expanded at runtime.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::engine::LegendaryCli;

/// Flatpak app id of Heroic.
const FLATPAK_APP_ID: &str = "com.heroicgameslauncher.hgl";

/// Heroic's bundled native legendary, distribution package location.
const NATIVE_BINARY_SYSTEM: &str =
    "/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary";

/// Heroic's bundled native legendary, upstream tarball location.
const NATIVE_BINARY_OPT: &str =
    "/opt/Heroic/resources/app.asar.unpacked/build/bin/x64/linux/legendary";

/// User-provided engine override, taking precedence over every detected path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOverride {
    pub binary: PathBuf,
    /// Config directory override; `None` uses Heroic's native legendary config
    /// directory.
    pub config_dir: Option<PathBuf>,
}

/// Runtime roots used to expand paths. Injected so tests never mutate the
/// process environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roots {
    pub home: PathBuf,
    pub xdg_config_home: Option<PathBuf>,
}

impl Roots {
    /// Read `$HOME` and `$XDG_CONFIG_HOME`. A missing `HOME` yields empty
    /// paths, so every candidate is reported as missing instead of panicking.
    pub fn from_env() -> Self {
        Self {
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default(),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
        }
    }

    fn config_home(&self) -> PathBuf {
        self.xdg_config_home
            .clone()
            .unwrap_or_else(|| self.home.join(".config"))
    }

    /// `$XDG_CONFIG_HOME/heroic` or `~/.config/heroic`.
    pub fn heroic_config_dir(&self) -> PathBuf {
        self.config_home().join("heroic")
    }

    /// Heroic's private legendary config directory.
    pub fn legendary_config_dir(&self) -> PathBuf {
        self.heroic_config_dir()
            .join("legendaryConfig")
            .join("legendary")
    }
}

/// Where a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// Explicit engine override passed by the caller.
    SettingsOverride,
    /// `altLegendaryBin` from Heroic's `config.json`.
    HeroicSetting,
    /// Binary bundled with a native Heroic installation.
    NativeBinary,
    /// Binary inside the Flatpak sandbox, reported but never probed.
    Flatpak,
}

/// Machine-readable reason a candidate was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    /// Path does not exist or cannot be inspected.
    Missing,
    /// Path exists but is not a regular file.
    NotRegularFile,
    /// No execute bit is set.
    NotExecutable,
    /// File is writable by any user.
    WorldWritable,
    /// `--version` failed or printed no parsable version.
    VersionUnparsable,
    /// Config directory is missing or not a directory.
    ConfigDirMissing,
    /// Config directory does not contain `installed.json`.
    InstalledJsonMissing,
    /// Config directory is not writable by the current user.
    ConfigDirNotWritable,
    /// Flatpak sandbox keeps the engine and config out of reach.
    UnsupportedSandbox,
}

impl RejectionReason {
    /// Short human-readable explanation for logs and UI.
    pub fn human(self) -> &'static str {
        match self {
            RejectionReason::Missing => "path does not exist",
            RejectionReason::NotRegularFile => "not a regular file",
            RejectionReason::NotExecutable => "not executable",
            RejectionReason::WorldWritable => "file is world-writable",
            RejectionReason::VersionUnparsable => "`--version` did not report a version",
            RejectionReason::ConfigDirMissing => "config directory is missing",
            RejectionReason::InstalledJsonMissing => "config directory has no installed.json",
            RejectionReason::ConfigDirNotWritable => "config directory is not writable",
            RejectionReason::UnsupportedSandbox => {
                "Flatpak sandbox: engine and config are reachable only from inside the app"
            }
        }
    }
}

/// Outcome for one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateReason {
    Accepted,
    Rejected {
        reason: RejectionReason,
        detail: String,
    },
}

/// One probed engine location.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub path: PathBuf,
    pub config_dir: PathBuf,
    pub accepted: bool,
    pub reason: CandidateReason,
}

/// The accepted engine location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub kind: CandidateKind,
    pub binary: PathBuf,
    pub config_dir: PathBuf,
}

/// Result of a detection run.
#[derive(Debug, Clone, Default)]
pub struct DetectionReport {
    pub candidates: Vec<Candidate>,
    pub chosen: Option<Chosen>,
}

/// Detect the engine using the process environment.
pub fn detect(engine_override: Option<EngineOverride>) -> DetectionReport {
    detect_under(&Roots::from_env(), engine_override)
}

/// Detect the engine against injected roots.
pub fn detect_under(roots: &Roots, engine_override: Option<EngineOverride>) -> DetectionReport {
    let native_config = roots.legendary_config_dir();
    let mut candidates = Vec::new();

    if let Some(engine_override) = engine_override {
        candidates.push(evaluate(
            CandidateKind::SettingsOverride,
            engine_override.binary,
            engine_override
                .config_dir
                .unwrap_or_else(|| native_config.clone()),
        ));
    }

    if let Some(binary) = heroic_setting_binary(roots) {
        candidates.push(evaluate(
            CandidateKind::HeroicSetting,
            binary,
            native_config.clone(),
        ));
    }

    for binary in [NATIVE_BINARY_SYSTEM, NATIVE_BINARY_OPT] {
        candidates.push(evaluate(
            CandidateKind::NativeBinary,
            PathBuf::from(binary),
            native_config.clone(),
        ));
    }

    let flatpak_root = roots.home.join(".var/app").join(FLATPAK_APP_ID);
    if flatpak_root.is_dir() {
        candidates.push(Candidate {
            kind: CandidateKind::Flatpak,
            path: flatpak_root,
            config_dir: roots
                .home
                .join(".var/app")
                .join(FLATPAK_APP_ID)
                .join("config/heroic/legendaryConfig/legendary"),
            accepted: false,
            reason: CandidateReason::Rejected {
                reason: RejectionReason::UnsupportedSandbox,
                detail: RejectionReason::UnsupportedSandbox.human().to_string(),
            },
        });
    }

    let chosen = candidates
        .iter()
        .find(|candidate| candidate.accepted)
        .map(|candidate| Chosen {
            kind: candidate.kind,
            binary: candidate.path.clone(),
            config_dir: candidate.config_dir.clone(),
        });

    DetectionReport { candidates, chosen }
}

/// Read `altLegendaryBin` from Heroic's settings.
///
/// The field sits inside `defaultSettings` in current Heroic releases, but is
/// also checked at top level and under `settings` because the shape has
/// changed between versions. An absent or malformed file is not an error.
fn heroic_setting_binary(roots: &Roots) -> Option<PathBuf> {
    let text = std::fs::read_to_string(roots.heroic_config_dir().join("config.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    for pointer in [
        "/altLegendaryBin",
        "/defaultSettings/altLegendaryBin",
        "/settings/altLegendaryBin",
    ] {
        if let Some(raw) = value.pointer(pointer).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

/// Probe one candidate and turn the outcome into a [`Candidate`].
fn evaluate(kind: CandidateKind, binary: PathBuf, config_dir: PathBuf) -> Candidate {
    match check(&binary, &config_dir) {
        Ok(()) => Candidate {
            kind,
            path: binary,
            config_dir,
            accepted: true,
            reason: CandidateReason::Accepted,
        },
        Err((reason, detail)) => Candidate {
            kind,
            path: binary,
            config_dir,
            accepted: false,
            reason: CandidateReason::Rejected { reason, detail },
        },
    }
}

type CheckError = (RejectionReason, String);

fn check(binary: &Path, config_dir: &Path) -> Result<(), CheckError> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::metadata(binary).map_err(|err| {
        (
            RejectionReason::Missing,
            format!("{}: {err}", binary.display()),
        )
    })?;
    if !metadata.is_file() {
        return Err((
            RejectionReason::NotRegularFile,
            binary.display().to_string(),
        ));
    }

    let mode = metadata.permissions().mode();
    if mode & 0o111 == 0 {
        return Err((RejectionReason::NotExecutable, binary.display().to_string()));
    }
    if mode & 0o002 != 0 {
        return Err((RejectionReason::WorldWritable, binary.display().to_string()));
    }

    LegendaryCli::new(binary, config_dir)
        .version()
        .map_err(|err| (RejectionReason::VersionUnparsable, err.to_string()))?;

    let config_metadata = std::fs::metadata(config_dir).map_err(|err| {
        (
            RejectionReason::ConfigDirMissing,
            format!("{}: {err}", config_dir.display()),
        )
    })?;
    if !config_metadata.is_dir() {
        return Err((
            RejectionReason::ConfigDirMissing,
            config_dir.display().to_string(),
        ));
    }

    let installed_json = config_dir.join("installed.json");
    if !installed_json.is_file() {
        return Err((
            RejectionReason::InstalledJsonMissing,
            installed_json.display().to_string(),
        ));
    }

    if !is_writable(config_dir) {
        return Err((
            RejectionReason::ConfigDirNotWritable,
            config_dir.display().to_string(),
        ));
    }

    Ok(())
}

/// `access(2)` with `W_OK`; no file is created or modified.
fn is_writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string for the duration of the
    // call and `access` does not retain it.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}
