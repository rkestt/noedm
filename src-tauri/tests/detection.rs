//! Engine detection against the real machine and against synthetic roots.
//!
//! The real-machine test is the target machine's verification: it skips
//! gracefully (no panic) when Heroic is not installed.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use edm::integrations::heroic::{
    self, CandidateKind, CandidateReason, EngineOverride, RejectionReason, Roots,
};

const NATIVE_BINARY: &str =
    "/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary";
const VERSION_LINE: &str = "legendary version \"0.21.1\", codename \"Lowlife\"";

fn roots(home: &Path) -> Roots {
    Roots {
        home: home.to_path_buf(),
        xdg_config_home: None,
    }
}

/// Create `~/.config/heroic/legendaryConfig/legendary` with or without
/// `installed.json`.
fn fake_config_dir(home: &Path, with_installed_json: bool) -> PathBuf {
    let config_dir = home.join(".config/heroic/legendaryConfig/legendary");
    fs::create_dir_all(&config_dir).expect("create fake config dir");
    if with_installed_json {
        fs::write(config_dir.join("installed.json"), "{}").expect("write installed.json");
    }
    config_dir
}

/// Write a shell script standing in for the legendary binary.
fn fake_binary(home: &Path, executable: bool) -> PathBuf {
    let bin_dir = home.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let binary = bin_dir.join("legendary");
    fs::write(
        &binary,
        format!("#!/bin/sh\nprintf '%s\\n' '{VERSION_LINE}'\n"),
    )
    .expect("write fake binary");
    let mode = if executable { 0o755 } else { 0o644 };
    let mut perms = fs::metadata(&binary).expect("stat fake binary").permissions();
    perms.set_mode(mode);
    fs::set_permissions(&binary, perms).expect("chmod fake binary");
    binary
}

fn rejection(candidate: &heroic::Candidate) -> (RejectionReason, &str) {
    match &candidate.reason {
        CandidateReason::Rejected { reason, detail } => (*reason, detail),
        CandidateReason::Accepted => panic!("candidate unexpectedly accepted"),
    }
}

#[test]
fn real_machine_detects_verified_native_binary_and_config() {
    let report = heroic::detect(None);

    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("skip: HOME is not set");
        return;
    };
    let native = Path::new(NATIVE_BINARY);
    let config_dir = home.join(".config/heroic/legendaryConfig/legendary");
    if !native.exists() || !config_dir.join("installed.json").exists() {
        // Heroic is not installed on this machine; detection must not panic
        // and must not invent a choice.
        assert!(report.chosen.is_none());
        return;
    }

    let chosen = report
        .chosen
        .as_ref()
        .expect("native Heroic installation yields a choice");
    assert_eq!(chosen.binary, native);
    assert_eq!(chosen.config_dir, config_dir);
    assert_eq!(chosen.kind, CandidateKind::NativeBinary);

    let candidate = report
        .candidates
        .iter()
        .find(|candidate| candidate.path == native)
        .expect("native candidate listed");
    assert!(candidate.accepted);
    assert_eq!(candidate.config_dir, config_dir);
}

#[test]
fn bogus_override_is_rejected_with_a_reason() {
    let report = heroic::detect(Some(EngineOverride {
        binary: PathBuf::from("/nonexistent/legendary-for-test"),
        config_dir: None,
    }));

    let candidate = report
        .candidates
        .first()
        .expect("override candidate is evaluated first");
    assert_eq!(candidate.kind, CandidateKind::SettingsOverride);
    assert!(!candidate.accepted);
    let (reason, detail) = rejection(candidate);
    assert_eq!(reason, RejectionReason::Missing);
    assert!(detail.contains("nonexistent"));
}

#[test]
fn non_executable_override_is_rejected_under_fake_home() {
    let home = tempfile::tempdir().expect("temp home");
    let config_dir = fake_config_dir(home.path(), true);
    let binary = fake_binary(home.path(), false);

    let report = heroic::detect_under(
        &roots(home.path()),
        Some(EngineOverride {
            binary,
            config_dir: Some(config_dir),
        }),
    );

    let candidate = report
        .candidates
        .first()
        .expect("override candidate is evaluated first");
    assert_eq!(candidate.kind, CandidateKind::SettingsOverride);
    let (reason, _) = rejection(candidate);
    assert_eq!(reason, RejectionReason::NotExecutable);
}

#[test]
fn config_dir_without_installed_json_is_rejected_under_fake_home() {
    let home = tempfile::tempdir().expect("temp home");
    let config_dir = fake_config_dir(home.path(), false);
    let binary = fake_binary(home.path(), true);

    let report = heroic::detect_under(
        &roots(home.path()),
        Some(EngineOverride {
            binary,
            config_dir: Some(config_dir),
        }),
    );

    let candidate = report
        .candidates
        .first()
        .expect("override candidate is evaluated first");
    let (reason, _) = rejection(candidate);
    assert_eq!(reason, RejectionReason::InstalledJsonMissing);
}

#[test]
fn valid_override_under_fake_home_is_chosen_first() {
    let home = tempfile::tempdir().expect("temp home");
    let config_dir = fake_config_dir(home.path(), true);
    let binary = fake_binary(home.path(), true);

    let report = heroic::detect_under(
        &roots(home.path()),
        Some(EngineOverride {
            binary: binary.clone(),
            config_dir: Some(config_dir.clone()),
        }),
    );

    let chosen = report.chosen.expect("fake override is accepted");
    assert_eq!(chosen.kind, CandidateKind::SettingsOverride);
    assert_eq!(chosen.binary, binary);
    assert_eq!(chosen.config_dir, config_dir);
}
