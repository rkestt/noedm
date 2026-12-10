//! `edm-poc` — Phase 1 headless command surface.
//!
//! Every subcommand is read-only except `update --execute` and
//! `install --execute`, which drive the detected engine through the
//! supervisor, the relay and the metrics aggregator. Exit codes: 0 ok,
//! 2 usage/refused, 3 detection, 4 job failed, 130 interrupted.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};

use edm::downloads::preflight::preflight;
use edm::downloads::supervisor::{SpawnSpec, Supervisor, Termination};
use edm::engine::argv::{build, InstallRequest, Operation};
use edm::engine::legendary::{InfoJson, UpdateInfo, UpdateState};
use edm::engine::output::parser::ProgressEvent;
use edm::integrations::heroic::{self, CandidateKind, CandidateReason};
use edm::metrics::aggregator::{Aggregator, Tick};
use edm::proxy::bucket::SharedBucket;
use edm::proxy::listener::{start, ProxyConfig};

const EXIT_OK: i32 = 0;
const EXIT_USAGE: i32 = 2;
const EXIT_DETECTION: i32 = 3;
const EXIT_JOB_FAILED: i32 = 4;
const EXIT_INTERRUPTED: i32 = 130;

/// Set by the SIGINT handler; checked by the update status loop.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Parser)]
#[command(name = "edm-poc", version, about = "Epic Download Manager headless PoC")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Detect the legendary CLI and its configuration
    Detect,
    /// List the games installed through the engine
    List {
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Show engine metadata for one app
    Info {
        /// Engine app name
        app: String,
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Update one app through the engine
    Update(JobArgs),
    /// Install one app through the engine
    Install(InstallArgs),
}

/// Flags shared by `update` and `install`.
#[derive(Debug, Args)]
struct JobArgs {
    /// Engine app name
    app: String,
    /// Actually spawn the engine; without it the command is a dry run
    #[arg(long)]
    execute: bool,
    /// Download limit in decimal MB/s; 0 means unlimited
    #[arg(long, value_name = "MB")]
    limit_mb: Option<u64>,
    /// Passed to the engine as `--max-workers`
    #[arg(long, value_name = "N")]
    max_workers: Option<u32>,
    /// Pause once after this many seconds, wait `--pause-for`, then resume
    #[arg(long, value_name = "SEC")]
    pause_after: Option<u64>,
    /// How long the single pause lasts (default 3 s)
    #[arg(long, value_name = "SEC")]
    pause_for: Option<u64>,
    /// Stop the job after this many seconds (tests)
    #[arg(long, value_name = "SEC")]
    duration: Option<u64>,
    /// Only run the pre-spawn checks, print the outcome and exit 0/2
    #[arg(long)]
    preflight_only: bool,
    /// Do not start the local relay; accounting falls back to the engine
    #[arg(long)]
    no_proxy: bool,
    /// Suppress the live status line; only the final JSON summary is printed
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct InstallArgs {
    #[command(flatten)]
    job: JobArgs,
    /// Installation base directory passed to the engine as `--base-path`
    #[arg(long, value_name = "DIR")]
    base_path: Option<PathBuf>,
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Detect => detect(),
        Command::List { json } => list(json),
        Command::Info { app, json } => info(&app, json),
        Command::Update(args) => run_job(args, Operation::Update, None),
        Command::Install(args) => run_job(args.job, Operation::Install, args.base_path),
    };
    std::process::exit(code);
}

/// Detect the engine from the process environment.
fn detected_engine() -> Option<edm::engine::legendary::LegendaryCli> {
    heroic::detect(None)
        .chosen
        .map(|chosen| edm::engine::legendary::LegendaryCli::new(chosen.binary, chosen.config_dir))
}

fn candidate_name(kind: CandidateKind) -> &'static str {
    match kind {
        CandidateKind::SettingsOverride => "settings-override",
        CandidateKind::HeroicSetting => "heroic-setting",
        CandidateKind::NativeBinary => "native-binary",
        CandidateKind::Flatpak => "flatpak",
    }
}

fn detect() -> i32 {
    let report = heroic::detect(None);
    println!("{:<18} {:<9} {:<52} PATH", "CANDIDATE", "ACCEPTED", "REASON");
    for candidate in &report.candidates {
        let (accepted, reason) = match &candidate.reason {
            CandidateReason::Accepted => ("yes", "ok".to_string()),
            CandidateReason::Rejected { reason, detail } => ("no", format!("{}: {detail}", reason.human())),
        };
        println!(
            "{:<18} {:<9} {:<52} {}",
            candidate_name(candidate.kind),
            accepted,
            reason,
            candidate.path.display()
        );
    }
    match &report.chosen {
        Some(chosen) => {
            println!();
            println!("chosen engine: {}", chosen.binary.display());
            println!("chosen config: {}", chosen.config_dir.display());
            println!("chosen source: {}", candidate_name(chosen.kind));
            EXIT_OK
        }
        None => {
            println!();
            println!("chosen engine: none");
            EXIT_DETECTION
        }
    }
}

fn update_label(state: &UpdateState) -> String {
    match state {
        UpdateState::UpToDate => "up-to-date".to_string(),
        UpdateState::Available => "update available".to_string(),
        UpdateState::Unknown { reason } => format!("unknown ({reason})"),
    }
}

fn list(json: bool) -> i32 {
    let Some(engine) = detected_engine() else {
        eprintln!("no usable engine detected; run `edm-poc detect`");
        return EXIT_DETECTION;
    };
    let games = match engine.list_installed() {
        Ok(games) => games,
        Err(err) => {
            eprintln!("list-installed failed: {err}");
            return EXIT_JOB_FAILED;
        }
    };
    let mut rows = Vec::with_capacity(games.len());
    for game in &games {
        let update = engine
            .check_update(&game.app_name)
            .unwrap_or_else(|err| UpdateInfo {
                app_name: game.app_name.clone(),
                installed_version: None,
                latest_version: None,
                state: UpdateState::Unknown {
                    reason: err.to_string(),
                },
            });
        rows.push((game, update));
    }

    if json {
        let document: Vec<serde_json::Value> = rows
            .iter()
            .map(|(game, update)| {
                serde_json::json!({
                    "app_name": game.app_name,
                    "title": game.title,
                    "installed_version": update.installed_version,
                    "latest_version": update.latest_version,
                    "update": update_label(&update.state),
                    "install_path": game.install_path,
                    "install_size": game.install_size,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&document).unwrap_or_default());
        return EXIT_OK;
    }

    println!(
        "{:<28} {:<14} {:<14} {:<20} PATH",
        "NAME", "INSTALLED", "LATEST", "UPDATE"
    );
    for (game, update) in &rows {
        println!(
            "{:<28} {:<14} {:<14} {:<20} {}",
            game.app_name,
            update.installed_version.as_deref().unwrap_or("-"),
            update.latest_version.as_deref().unwrap_or("-"),
            update_label(&update.state),
            game.install_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".to_string()),
        );
    }
    EXIT_OK
}

fn info(app: &str, json: bool) -> i32 {
    let Some(engine) = detected_engine() else {
        eprintln!("no usable engine detected; run `edm-poc detect`");
        return EXIT_DETECTION;
    };
    let info: InfoJson = match engine.info(app) {
        Ok(info) => info,
        Err(err) => {
            eprintln!("info {app} failed: {err}");
            return EXIT_JOB_FAILED;
        }
    };
    let installed = info
        .install
        .as_ref()
        .and_then(|install| install.version.clone());
    let latest = Some(info.app_version.clone()).filter(|version| !version.is_empty());
    let state = match (&installed, &latest) {
        (Some(installed), Some(latest)) if installed == latest => UpdateState::UpToDate,
        (Some(_), Some(_)) => UpdateState::Available,
        _ => UpdateState::Unknown {
            reason: "engine reports no installed or catalog version".to_string(),
        },
    };

    if json {
        let document = serde_json::json!({
            "app_name": info.app_name,
            "title": info.app_title,
            "version": info.app_version,
            "installed_version": installed,
            "update": update_label(&state),
            "download_size": info.manifest.download_size,
            "install_size": info.manifest.install_size,
            "install_path": info.install.as_ref().and_then(|install| install.install_path.clone()),
        });
        println!("{}", serde_json::to_string_pretty(&document).unwrap_or_default());
        return EXIT_OK;
    }

    println!("app: {}", info.app_name);
    println!("title: {}", info.app_title);
    println!("version: {}", info.app_version);
    println!(
        "installed: {}",
        installed.as_deref().unwrap_or("not installed")
    );
    println!("update: {}", update_label(&state));
    EXIT_OK
}

fn run_job(args: JobArgs, operation: Operation, base_path: Option<PathBuf>) -> i32 {
    if args.preflight_only {
        let Some(engine) = detected_engine() else {
            eprintln!("no usable engine detected; run `edm-poc detect`");
            return EXIT_DETECTION;
        };
        return match preflight(&engine.config_dir) {
            Ok(()) => {
                println!("preflight ok: {}", engine.config_dir.display());
                EXIT_OK
            }
            Err(err) => {
                eprintln!("preflight refused: {err}");
                EXIT_USAGE
            }
        };
    }
    if !args.execute && (args.pause_after.is_some() || args.duration.is_some()) {
        eprintln!("--pause-after and --duration require --execute");
        return EXIT_USAGE;
    }
    let limit_bytes = match args.limit_mb {
        Some(mb) => match mb.checked_mul(1_000_000) {
            Some(bytes) => Some(bytes),
            None => {
                eprintln!("--limit-mb is too large");
                return EXIT_USAGE;
            }
        },
        None => None,
    };
    // legendary installs an app under `<base-path>/<app>`; this is only the
    // reported target, the engine decides the real layout.
    let install_path = base_path
        .as_ref()
        .filter(|_| operation == Operation::Install)
        .map(|base| base.join(&args.app));
    let request = InstallRequest {
        app_name: args.app.clone(),
        operation,
        base_path: base_path.clone(),
        max_workers: args.max_workers,
        skip_sdl: true,
        skip_dlcs: true,
        ..InstallRequest::default()
    };
    let argv = build(&request);
    let argv_display: Vec<String> = argv
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    if !args.execute {
        if args.json {
            println!(
                "{}",
                serde_json::json!({ "argv": argv_display, "dry_run": true })
            );
        } else {
            println!("argv: {}", serde_json::to_string(&argv_display).unwrap_or_default());
            println!("dry run: pass --execute to spawn");
        }
        return EXIT_OK;
    }

    let Some(engine) = detected_engine() else {
        eprintln!("no usable engine detected; run `edm-poc detect`");
        return EXIT_DETECTION;
    };
    if let Err(err) = preflight(&engine.config_dir) {
        eprintln!("preflight refused: {err}");
        return EXIT_USAGE;
    }

    if !args.json {
        println!("argv: {}", serde_json::to_string(&argv_display).unwrap_or_default());
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("cannot start async runtime: {err}");
            return EXIT_USAGE;
        }
    };

    let limit = limit_bytes.unwrap_or(0);
    let bucket = Arc::new(SharedBucket::new(limit));
    let proxy = if args.no_proxy {
        None
    } else {
        let config = ProxyConfig::from_env(&inherited_proxy_env());
        match runtime.block_on(start(Arc::clone(&bucket), config)) {
            Ok(proxy) => Some(proxy),
            Err(err) => {
                eprintln!("cannot start the local relay: {err}");
                return EXIT_USAGE;
            }
        }
    };

    let mut extra_env: Vec<(OsString, OsString)> = Vec::new();
    if let Some(proxy) = &proxy {
        let url = OsString::from(&proxy.url_with_credentials);
        for key in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            extra_env.push((OsString::from(key), url.clone()));
        }
        // Empty, not inherited: a child request must not bypass the relay.
        extra_env.push((OsString::from("NO_PROXY"), OsString::new()));
        extra_env.push((OsString::from("no_proxy"), OsString::new()));
    }

    install_sigint_handler();
    INTERRUPTED.store(false, Ordering::SeqCst);

    let spec = SpawnSpec {
        engine,
        argv: argv.clone(),
        extra_env,
        limit_bytes_per_s: limit_bytes,
        install_dir: install_path.clone(),
    };
    let mut handle = match Supervisor::spawn(spec) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("cannot spawn the engine: {err}");
            return EXIT_JOB_FAILED;
        }
    };

    let mut aggregator = match proxy.as_ref() {
        Some(proxy) => Aggregator::with_counters(Arc::clone(&bucket), proxy.counters()),
        None => Aggregator::new(Arc::clone(&bucket)),
    };
    aggregator.set_pgid(Some(handle.pgid()));

    let started = Instant::now();
    let pause_after = args.pause_after.map(Duration::from_secs);
    let pause_for = Duration::from_secs(args.pause_for.unwrap_or(3));
    let duration = args.duration.map(Duration::from_secs);
    let status_interval = Duration::from_millis(500);
    let mut last_status = Instant::now() - status_interval;
    let mut paused_once = false;
    let mut interrupted = false;
    let mut stopped_by_duration = false;
    let mut cancelled: Option<Termination> = None;
    let mut pause_ok: Option<bool> = None;
    let mut paused_seconds: Option<f64> = None;
    let mut bytes_advanced_while_paused: Option<bool> = None;

    loop {
        while let Some(ProgressEvent::Sample(sample)) = handle.try_recv_progress() {
            aggregator.ingest(sample);
        }
        if INTERRUPTED.load(Ordering::SeqCst) {
            interrupted = true;
            // The ladder must be able to signal a paused engine, and parked
            // tunnels must not keep the relay waiting.
            bucket.resume();
            cancelled = match handle.cancel() {
                Ok(termination) => Some(termination),
                Err(err) => {
                    eprintln!("cancel failed: {err}");
                    None
                }
            };
            break;
        }
        match handle.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(err) => {
                eprintln!("cannot poll the engine: {err}");
                break;
            }
        }

        let elapsed = started.elapsed();
        if let Some(after) = pause_after {
            if !paused_once && elapsed >= after {
                paused_once = true;
                aggregator.pause();
                // Gate first, SIGSTOP second: no byte may cross between the
                // two. The counters below therefore stay frozen.
                bucket.pause();
                let counters = proxy.as_ref().map(|proxy| proxy.counters());
                match handle.pause() {
                    Ok(()) => {
                        // Bytes are read only once the group is confirmed
                        // stopped, then again just before resuming: any
                        // increase means traffic bypassed the freeze.
                        let before = counters
                            .as_ref()
                            .map(|counters| counters.bytes_up() + counters.bytes_down());
                        let pause_started = Instant::now();
                        std::thread::sleep(pause_for);
                        let after_bytes = counters
                            .as_ref()
                            .map(|counters| counters.bytes_up() + counters.bytes_down());
                        // SIGCONT first, gate second.
                        let resumed = handle.resume();
                        bucket.resume();
                        pause_ok = Some(resumed.is_ok());
                        paused_seconds = Some(pause_started.elapsed().as_secs_f64());
                        bytes_advanced_while_paused = match (before, after_bytes) {
                            (Some(before), Some(after)) => Some(after > before),
                            _ => None,
                        };
                        if let Err(err) = resumed {
                            eprintln!("resume failed: {err}");
                        }
                    }
                    Err(err) => {
                        pause_ok = Some(false);
                        paused_seconds = Some(0.0);
                        bucket.resume();
                        eprintln!("{err}");
                    }
                }
                aggregator.resume();
                continue;
            }
        }
        if let Some(limit) = duration {
            if elapsed >= limit {
                stopped_by_duration = true;
                bucket.resume();
                cancelled = match handle.cancel() {
                    Ok(termination) => Some(termination),
                    Err(err) => {
                        eprintln!("cancel failed: {err}");
                        None
                    }
                };
                break;
            }
        }

        let tick = aggregator.tick();
        if !args.json && last_status.elapsed() >= status_interval {
            print_status(&args.app, &tick);
            last_status = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    if !args.json && std::io::stderr().is_terminal() {
        eprintln!();
    }
    let final_tick = aggregator.tick();
    let termination = match cancelled {
        Some(termination) => termination,
        None => match handle.try_wait() {
            Ok(Some(termination)) => termination,
            _ => match handle.wait() {
                Ok(termination) => termination,
                Err(err) => {
                    eprintln!("cannot reap the engine: {err}");
                    Termination::default()
                }
            },
        },
    };
    if let Some(proxy) = &proxy {
        proxy.shutdown();
    }

    // A cancel or duration stop is an interruption even when the engine
    // answered SIGINT with exit 0; the recorded exit stays untouched.
    let cancelled_path = interrupted || stopped_by_duration;
    let success = !cancelled_path && termination.success();
    let mut summary = serde_json::json!({
        "app": args.app,
        "operation": operation.as_str(),
        "argv": argv_display,
        "exit": { "code": termination.code, "signal": termination.signal },
        "success": success,
        "interrupted": cancelled_path,
        "stopped_by_duration": stopped_by_duration,
        "percent": final_tick.percent,
        "downloaded_mib": final_tick.downloaded_mib,
        "written_mib": final_tick.written_mib,
        "active_tasks": final_tick.active_tasks,
        "workers": final_tick.workers,
        "peak_down_bytes_s": aggregator.peak_down_bytes_s(),
        "avg_down_bytes_s": aggregator.avg_down_bytes_s(),
        "limit_bytes_per_s": limit_bytes,
        "proxy_addr": proxy.as_ref().map(|proxy| proxy.addr.to_string()),
        "pause_ok": pause_ok,
        "paused_seconds": paused_seconds,
        "bytes_advanced_while_paused": bytes_advanced_while_paused,
    });
    if operation == Operation::Install {
        if let Some(map) = summary.as_object_mut() {
            map.insert(
                "install_path".to_string(),
                serde_json::json!(install_path),
            );
        }
    }
    println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());

    if cancelled_path {
        EXIT_INTERRUPTED
    } else if termination.success() {
        EXIT_OK
    } else {
        EXIT_JOB_FAILED
    }
}

/// Proxy variables are read before the child inherits anything, so the relay
/// can chain through a corporate proxy.
fn inherited_proxy_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.to_string(), value.to_string_lossy().into_owned());
        }
    }
    env
}

extern "C" fn on_sigint(_signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// The handler only stores into an atomic, which is async-signal-safe.
fn install_sigint_handler() {
    // SAFETY: `on_sigint` has the signal handler signature and touches no
    // memory beyond a static atomic.
    unsafe { libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t) };
}

fn print_status(app: &str, tick: &Tick) {
    let percent = match tick.percent {
        Some(percent) => format!("{percent:6.2}%"),
        None => "    --".to_string(),
    };
    let down = match tick.down_bytes_s {
        Some(bytes) => format!("{:9.3} MiB/s", bytes as f64 / 1_048_576.0),
        None => "       --      ".to_string(),
    };
    let eta = match tick.eta {
        Some(eta) => format_duration(eta),
        None => "--:--:--".to_string(),
    };
    let disk = match tick.disk_write_bytes_s {
        Some(bytes) => format!("{:9.3} MiB/s", bytes as f64 / 1_048_576.0),
        None => "       --      ".to_string(),
    };
    let workers = match tick.workers {
        Some(workers) => workers.to_string(),
        None => "?".to_string(),
    };
    eprint!("\r{app} {percent} down {down} eta {eta} disk {disk} workers {workers}\x1b[K");
    let _ = std::io::stderr().flush();
}

fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}
