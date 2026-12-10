//! Pure, unit-tested construction of engine argument vectors.
//!
//! Every engine invocation is built here as `Vec<OsString>`: no shell string
//! is ever assembled, so no quoting or injection concern can arise.

use std::ffi::OsString;
use std::path::PathBuf;

/// Operation performed on one app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Operation {
    #[default]
    Install,
    Update,
    Verify,
    Repair,
}

impl Operation {
    /// legendary subcommand token. `update`, `repair` and `install` all map to
    /// the same install command internally; the token is kept explicit so the
    /// argv matches what the user asked for.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Install => "install",
            Operation::Update => "update",
            Operation::Verify => "verify",
            Operation::Repair => "repair",
        }
    }
}

/// Everything needed to build one engine invocation.
#[derive(Debug, Clone, Default)]
pub struct InstallRequest {
    pub app_name: String,
    pub operation: Operation,
    pub base_path: Option<PathBuf>,
    pub max_workers: Option<u32>,
    pub max_shared_memory_mib: Option<u32>,
    pub dl_timeout: Option<u64>,
    pub skip_sdl: bool,
    /// Skip DLC prompts/installs (`--skip-dlcs`). Set by update/verify callers:
    /// an auto-confirmed `-y` otherwise installs every DLC the catalog lists.
    pub skip_dlcs: bool,
    pub install_tags: Vec<String>,
    pub preferred_cdn: Option<String>,
    pub no_https: bool,
}

/// Build the argv for `req`, in the fixed order legendary documents.
///
/// Only flags verified against legendary 0.21.1 are emitted:
/// `-y`, `--skip-sdl`, `--skip-dlcs`, `--install-tag`, `--max-workers`,
/// `--max-shared-memory`, `--dl-timeout`, `--preferred-cdn`, `--no-https`,
/// `--base-path`.
pub fn build(req: &InstallRequest) -> Vec<OsString> {
    let mut args = Vec::new();
    args.push(OsString::from(req.operation.as_str()));
    args.push(OsString::from(&req.app_name));
    args.push(OsString::from("-y"));

    if req.skip_sdl {
        args.push(OsString::from("--skip-sdl"));
    }

    if req.skip_dlcs {
        args.push(OsString::from("--skip-dlcs"));
    }

    for tag in &req.install_tags {
        args.push(OsString::from("--install-tag"));
        args.push(OsString::from(tag));
    }

    if let Some(workers) = req.max_workers {
        args.push(OsString::from("--max-workers"));
        args.push(OsString::from(workers.to_string()));
    }

    if let Some(mib) = req.max_shared_memory_mib {
        args.push(OsString::from("--max-shared-memory"));
        args.push(OsString::from(mib.to_string()));
    }

    if let Some(secs) = req.dl_timeout {
        args.push(OsString::from("--dl-timeout"));
        args.push(OsString::from(secs.to_string()));
    }

    if let Some(cdn) = &req.preferred_cdn {
        args.push(OsString::from("--preferred-cdn"));
        args.push(OsString::from(cdn));
    }

    if req.no_https {
        args.push(OsString::from("--no-https"));
    }

    if let Some(path) = &req.base_path {
        args.push(OsString::from("--base-path"));
        args.push(path.as_os_str().to_os_string());
    }

    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn full(operation: Operation) -> InstallRequest {
        InstallRequest {
            app_name: "Fortnite".to_string(),
            operation,
            base_path: Some(PathBuf::from("/games dir")),
            max_workers: Some(16),
            max_shared_memory_mib: Some(1024),
            dl_timeout: Some(10),
            skip_sdl: true,
            skip_dlcs: true,
            install_tags: vec!["A".to_string(), "B".to_string()],
            preferred_cdn: Some("egdownload.fastly-edge.com".to_string()),
            no_https: true,
        }
    }

    #[test]
    fn update_snapshot() {
        let args = build(&full(Operation::Update));
        assert_eq!(
            strings(&args),
            vec![
                "update",
                "Fortnite",
                "-y",
                "--skip-sdl",
                "--skip-dlcs",
                "--install-tag",
                "A",
                "--install-tag",
                "B",
                "--max-workers",
                "16",
                "--max-shared-memory",
                "1024",
                "--dl-timeout",
                "10",
                "--preferred-cdn",
                "egdownload.fastly-edge.com",
                "--no-https",
                "--base-path",
                "/games dir",
            ]
        );
    }

    #[test]
    fn update_emits_skip_dlcs_after_skip_sdl() {
        let args = strings(&build(&full(Operation::Update)));
        let skip_sdl = args.iter().position(|arg| arg == "--skip-sdl");
        let skip_dlcs = args.iter().position(|arg| arg == "--skip-dlcs");
        assert_eq!(skip_sdl, Some(3));
        assert_eq!(skip_dlcs, Some(4));
    }

    #[test]
    fn install_omits_skip_dlcs_when_disabled() {
        let req = InstallRequest {
            app_name: "Fortnite".to_string(),
            operation: Operation::Install,
            skip_sdl: false,
            skip_dlcs: false,
            ..InstallRequest::default()
        };
        assert_eq!(strings(&build(&req)), vec!["install", "Fortnite", "-y"]);
    }

    #[test]
    fn install_emits_skip_dlcs_when_requested() {
        let req = InstallRequest {
            app_name: "Fortnite".to_string(),
            operation: Operation::Install,
            skip_dlcs: true,
            ..InstallRequest::default()
        };
        assert_eq!(
            strings(&build(&req)),
            vec!["install", "Fortnite", "-y", "--skip-dlcs"]
        );
    }

    #[test]
    fn install_snapshot_is_minimal() {
        let req = InstallRequest {
            app_name: "Fortnite".to_string(),
            operation: Operation::Install,
            ..InstallRequest::default()
        };
        assert_eq!(strings(&build(&req)), vec!["install", "Fortnite", "-y"]);
    }

    #[test]
    fn verify_snapshot_has_no_extra_flags() {
        let req = InstallRequest {
            app_name: "Fortnite".to_string(),
            operation: Operation::Verify,
            // Flags set on a verify request are still emitted in the same
            // order; the caller decides which are meaningful.
            base_path: Some(PathBuf::from("/games")),
            ..InstallRequest::default()
        };
        assert_eq!(
            strings(&build(&req)),
            vec!["verify", "Fortnite", "-y", "--base-path", "/games"]
        );
    }

    #[test]
    fn paths_with_spaces_stay_single_tokens() {
        let req = InstallRequest {
            app_name: "Fortnite".to_string(),
            base_path: Some(PathBuf::from("/mnt/games with spaces/Fortnite")),
            ..InstallRequest::default()
        };
        let args = build(&req);
        assert_eq!(
            args.last().unwrap().to_str().unwrap(),
            "/mnt/games with spaces/Fortnite"
        );
        assert_eq!(args.len(), 5);
    }

    #[test]
    fn empty_tags_emit_no_flag() {
        let req = InstallRequest {
            app_name: "A".to_string(),
            install_tags: Vec::new(),
            ..InstallRequest::default()
        };
        assert!(!strings(&build(&req)).iter().any(|arg| arg == "--install-tag"));
    }

    #[test]
    fn no_duplicate_flags() {
        use std::collections::BTreeMap;

        let args = strings(&build(&full(Operation::Install)));
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for arg in args.iter().filter(|arg| arg.starts_with("--")) {
            *counts.entry(arg.as_str()).or_default() += 1;
        }
        for (flag, count) in counts {
            // `--install-tag` repeats once per tag by design.
            if flag == "--install-tag" {
                assert_eq!(count, 2);
            } else {
                assert_eq!(count, 1, "duplicate flag {flag}");
            }
        }
    }
}
