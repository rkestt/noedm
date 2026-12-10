//! Typed accessors over the `settings` table.
//!
//! Values are JSON text (`true`, `5000000`, `null`), matching §8. A malformed
//! value is logged and treated as unset: a corrupt setting must not stop the
//! application, and a wrong default is better than a crash loop.

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::downloads::queue::{QUEUE_AUTO_START_KEY, QUEUE_PAUSED_KEY};
use crate::persistence::db::{Db, PersistenceError, Result};
use crate::persistence::repo;

/// Settings key for the persisted bandwidth limit (`null` = unlimited).
pub const BANDWIDTH_LIMIT_KEY: &str = "bandwidth.limit_bytes_per_s";

/// Settings key for the persisted download worker count (`null` = default).
pub const MAX_WORKERS_KEY: &str = "download.max_workers";

/// Settings key for the engine download timeout in seconds (`null` = default).
pub const DL_TIMEOUT_KEY: &str = "download.dl_timeout_sec";

/// Settings key for the engine shared-memory cap in MiB (`null` = default).
pub const MAX_SHARED_MEMORY_KEY: &str = "download.max_shared_memory_mib";

/// Settings key for the preferred CDN host (`null` = engine default).
pub const PREFERRED_CDN_KEY: &str = "download.preferred_cdn";

/// Settings key for skipping the SDL prompt by default (default `true`).
pub const SKIP_SDL_KEY: &str = "download.skip_sdl";

/// Settings key for the persisted SDL install tags (JSON array).
pub const INSTALL_TAGS_KEY: &str = "download.install_tags";

/// Settings key for the preferred install base path (`null`/empty = default).
pub const INSTALL_DIR_KEY: &str = "download.install_dir";

/// Settings key for what closing the main window does while a job is active.
pub const CLOSE_BEHAVIOR_KEY: &str = "ui.close_behavior";

/// What closing the window does while a job is active (FR-09).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CloseBehavior {
    /// Ask the frontend (dialog) before closing.
    #[default]
    Ask,
    /// Hide to the tray and keep the job running.
    Tray,
    /// Quit at once; the shutdown ladder interrupts the job resumably.
    Quit,
}

impl CloseBehavior {
    /// The persisted token (`"ask"`, `"tray"` or `"quit"`).
    pub fn as_str(self) -> &'static str {
        match self {
            CloseBehavior::Ask => "ask",
            CloseBehavior::Tray => "tray",
            CloseBehavior::Quit => "quit",
        }
    }

    /// Decode a token from the frontend; anything else is rejected so an
    /// invalid value never reaches the settings table.
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value {
            "ask" => Ok(CloseBehavior::Ask),
            "tray" => Ok(CloseBehavior::Tray),
            "quit" => Ok(CloseBehavior::Quit),
            other => Err(format!(
                "invalid close behavior {other:?}: expected \"ask\", \"tray\" or \"quit\""
            )),
        }
    }
}

fn read<T: DeserializeOwned>(db: &Db, key: &str) -> Result<Option<T>> {
    let Some(text) = repo::get_setting(db, key)? else {
        return Ok(None);
    };
    match serde_json::from_str::<T>(&text) {
        Ok(value) => Ok(Some(value)),
        Err(err) => {
            log::warn!("setting {key} is not valid JSON ({err}); using the default");
            Ok(None)
        }
    }
}

fn write<T: Serialize>(db: &Db, key: &str, value: &T) -> Result<()> {
    let text = serde_json::to_string(value)
        .map_err(|err| PersistenceError::Other(format!("cannot encode {key}: {err}")))?;
    repo::set_setting(db, key, &text)
}

/// Is the whole queue paused by the user?
pub fn queue_paused(db: &Db) -> Result<bool> {
    Ok(read::<bool>(db, QUEUE_PAUSED_KEY)?.unwrap_or(false))
}

/// Pause or resume the whole queue.
pub fn set_queue_paused(db: &Db, paused: bool) -> Result<()> {
    write(db, QUEUE_PAUSED_KEY, &paused)
}

/// Does the queue driver auto-start the next job when the slot frees?
/// Default `true` (FR-03).
pub fn queue_auto_start(db: &Db) -> Result<bool> {
    Ok(read::<bool>(db, QUEUE_AUTO_START_KEY)?.unwrap_or(true))
}

/// Enable or disable driver auto-start; manual starts are unaffected.
pub fn set_queue_auto_start(db: &Db, enabled: bool) -> Result<()> {
    write(db, QUEUE_AUTO_START_KEY, &enabled)
}

/// The persisted bandwidth limit in bytes/s (FR-05). `None` (unset or an
/// explicit `null`) means unlimited.
pub fn bandwidth_limit(db: &Db) -> Result<Option<u64>> {
    Ok(read::<Option<u64>>(db, BANDWIDTH_LIMIT_KEY)?.flatten())
}

/// Persist the bandwidth limit; `None` stores `null` (unlimited).
pub fn set_bandwidth_limit(db: &Db, limit: Option<u64>) -> Result<()> {
    write(db, BANDWIDTH_LIMIT_KEY, &limit)
}

/// The persisted max-workers setting (FR-06). `None` means engine default.
pub fn max_workers(db: &Db) -> Result<Option<u32>> {
    Ok(read::<Option<u32>>(db, MAX_WORKERS_KEY)?.flatten())
}

/// Persist the max-workers setting; `None` stores `null` (engine default).
pub fn set_max_workers(db: &Db, workers: Option<u32>) -> Result<()> {
    write(db, MAX_WORKERS_KEY, &workers)
}

/// The engine download timeout in seconds (FR-06). `None` = engine default.
pub fn dl_timeout_sec(db: &Db) -> Result<Option<u64>> {
    Ok(read::<Option<u64>>(db, DL_TIMEOUT_KEY)?.flatten())
}

/// Persist the download timeout; `None` stores `null` (engine default).
pub fn set_dl_timeout_sec(db: &Db, seconds: Option<u64>) -> Result<()> {
    write(db, DL_TIMEOUT_KEY, &seconds)
}

/// The engine shared-memory cap in MiB (FR-06). `None` = engine default.
pub fn max_shared_memory_mib(db: &Db) -> Result<Option<u32>> {
    Ok(read::<Option<u32>>(db, MAX_SHARED_MEMORY_KEY)?.flatten())
}

/// Persist the shared-memory cap; `None` stores `null` (engine default).
pub fn set_max_shared_memory_mib(db: &Db, mib: Option<u32>) -> Result<()> {
    write(db, MAX_SHARED_MEMORY_KEY, &mib)
}

/// The preferred CDN host (FR-06). `None` = engine default.
pub fn preferred_cdn(db: &Db) -> Result<Option<String>> {
    Ok(read::<Option<String>>(db, PREFERRED_CDN_KEY)?.flatten())
}

/// Persist the preferred CDN; `None` stores `null` (engine default).
pub fn set_preferred_cdn(db: &Db, cdn: Option<String>) -> Result<()> {
    write(db, PREFERRED_CDN_KEY, &cdn)
}

/// Skip the SDL prompt by default (FR-06). Default `true`: with stdin
/// closed, an unanswered SDL prompt would stall a job.
pub fn skip_sdl(db: &Db) -> Result<bool> {
    Ok(read::<bool>(db, SKIP_SDL_KEY)?.unwrap_or(true))
}

/// Persist the skip-SDL default.
pub fn set_skip_sdl(db: &Db, skip: bool) -> Result<()> {
    write(db, SKIP_SDL_KEY, &skip)
}

/// The persisted SDL install tags (FR-06). Default empty: no tags selected.
pub fn install_tags(db: &Db) -> Result<Vec<String>> {
    Ok(read::<Vec<String>>(db, INSTALL_TAGS_KEY)?.unwrap_or_default())
}

/// Persist the SDL install tags.
pub fn set_install_tags(db: &Db, tags: &[String]) -> Result<()> {
    write(db, INSTALL_TAGS_KEY, &tags.to_vec())
}

/// The preferred install base path (FR-06). `None` or empty = engine default.
pub fn install_dir(db: &Db) -> Result<Option<String>> {
    Ok(read::<Option<String>>(db, INSTALL_DIR_KEY)?.flatten())
}

/// Persist the install base path; `None` stores `null` (engine default).
pub fn set_install_dir(db: &Db, dir: Option<String>) -> Result<()> {
    write(db, INSTALL_DIR_KEY, &dir)
}

/// What closing the window does while a job is active (FR-09). Default
/// [`CloseBehavior::Ask`]; a stored token that no longer parses falls back
/// to the default, like every other setting here.
pub fn close_behavior(db: &Db) -> Result<CloseBehavior> {
    let stored = match read::<String>(db, CLOSE_BEHAVIOR_KEY)? {
        Some(text) => text,
        None => return Ok(CloseBehavior::Ask),
    };
    match CloseBehavior::parse(&stored) {
        Ok(behavior) => Ok(behavior),
        Err(err) => {
            log::warn!("setting {CLOSE_BEHAVIOR_KEY}: {err}; using the default");
            Ok(CloseBehavior::Ask)
        }
    }
}

/// Persist the close behavior. Callers validate with
/// [`CloseBehavior::parse`] first, so only known tokens are written.
pub fn set_close_behavior(db: &Db, behavior: CloseBehavior) -> Result<()> {
    write(db, CLOSE_BEHAVIOR_KEY, &behavior.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::migrations::migrate;

    fn temp_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("edm.sqlite3")).expect("open");
        migrate(&db).expect("migrate");
        (dir, db)
    }

    #[test]
    fn queue_pause_defaults_to_false_and_round_trips() {
        let (_dir, db) = temp_db();
        assert!(!queue_paused(&db).expect("default"));
        set_queue_paused(&db, true).expect("set");
        assert!(queue_paused(&db).expect("read"));
        assert_eq!(
            repo::get_setting(&db, QUEUE_PAUSED_KEY).expect("raw"),
            Some("true".to_string())
        );
    }

    #[test]
    fn a_malformed_setting_falls_back_to_the_default() {
        let (_dir, db) = temp_db();
        repo::set_setting(&db, QUEUE_PAUSED_KEY, "not json").expect("corrupt");
        assert!(!queue_paused(&db).expect("default on corrupt value"));
    }

    #[test]
    fn queue_auto_start_defaults_to_true_and_round_trips() {
        let (_dir, db) = temp_db();
        assert!(queue_auto_start(&db).expect("default"));
        set_queue_auto_start(&db, false).expect("set false");
        assert!(!queue_auto_start(&db).expect("read false"));
        assert_eq!(
            repo::get_setting(&db, QUEUE_AUTO_START_KEY).expect("raw"),
            Some("false".to_string())
        );
        set_queue_auto_start(&db, true).expect("set true");
        assert!(queue_auto_start(&db).expect("read true"));
    }

    #[test]
    fn bandwidth_limit_and_max_workers_round_trip_including_null() {
        let (_dir, db) = temp_db();
        assert_eq!(bandwidth_limit(&db).expect("unset limit"), None);
        assert_eq!(max_workers(&db).expect("unset workers"), None);

        set_bandwidth_limit(&db, Some(5_000_000)).expect("set limit");
        assert_eq!(
            bandwidth_limit(&db).expect("read limit"),
            Some(5_000_000)
        );
        assert_eq!(
            repo::get_setting(&db, BANDWIDTH_LIMIT_KEY).expect("raw limit"),
            Some("5000000".to_string())
        );
        // Explicit null = unlimited, and it must overwrite the old value.
        set_bandwidth_limit(&db, None).expect("clear limit");
        assert_eq!(bandwidth_limit(&db).expect("read cleared limit"), None);
        assert_eq!(
            repo::get_setting(&db, BANDWIDTH_LIMIT_KEY).expect("raw null limit"),
            Some("null".to_string())
        );

        set_max_workers(&db, Some(4)).expect("set workers");
        assert_eq!(max_workers(&db).expect("read workers"), Some(4));
        set_max_workers(&db, None).expect("clear workers");
        assert_eq!(max_workers(&db).expect("read cleared workers"), None);
    }

    #[test]
    fn close_behavior_defaults_to_ask_and_round_trips() {
        let (_dir, db) = temp_db();
        assert_eq!(close_behavior(&db).expect("default"), CloseBehavior::Ask);

        for behavior in [CloseBehavior::Tray, CloseBehavior::Quit, CloseBehavior::Ask] {
            set_close_behavior(&db, behavior).expect("set");
            assert_eq!(close_behavior(&db).expect("read"), behavior);
            assert_eq!(
                repo::get_setting(&db, CLOSE_BEHAVIOR_KEY).expect("raw"),
                Some(format!("\"{}\"", behavior.as_str()))
            );
        }
    }

    #[test]
    fn close_behavior_rejects_unknown_values_and_falls_back_on_corrupt_storage() {
        for invalid in ["", "minimize", "ASK", "quit ", "exit"] {
            assert!(
                CloseBehavior::parse(invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
        assert_eq!(CloseBehavior::parse("ask"), Ok(CloseBehavior::Ask));
        assert_eq!(CloseBehavior::parse("tray"), Ok(CloseBehavior::Tray));
        assert_eq!(CloseBehavior::parse("quit"), Ok(CloseBehavior::Quit));

        let (_dir, db) = temp_db();
        // A token written by something else (valid JSON, unknown value):
        // startup must not crash on it, it reads as the default.
        repo::set_setting(&db, CLOSE_BEHAVIOR_KEY, "\"bogus\"").expect("corrupt");
        assert_eq!(close_behavior(&db).expect("fallback"), CloseBehavior::Ask);
        repo::set_setting(&db, CLOSE_BEHAVIOR_KEY, "not json").expect("corrupt");
        assert_eq!(close_behavior(&db).expect("fallback"), CloseBehavior::Ask);
    }

    #[test]
    fn engine_settings_round_trip_including_nulls_and_defaults() {
        let (_dir, db) = temp_db();
        // Defaults: nullable engine settings unset, skip_sdl on, no tags.
        assert_eq!(dl_timeout_sec(&db).expect("default"), None);
        assert_eq!(max_shared_memory_mib(&db).expect("default"), None);
        assert_eq!(preferred_cdn(&db).expect("default"), None);
        assert!(skip_sdl(&db).expect("default"), "skip_sdl defaults to true");
        assert_eq!(install_tags(&db).expect("default"), Vec::<String>::new());
        assert_eq!(install_dir(&db).expect("default"), None);

        set_dl_timeout_sec(&db, Some(30)).expect("set timeout");
        assert_eq!(dl_timeout_sec(&db).expect("read"), Some(30));
        assert_eq!(
            repo::get_setting(&db, DL_TIMEOUT_KEY).expect("raw"),
            Some("30".to_string())
        );
        set_dl_timeout_sec(&db, None).expect("clear timeout");
        assert_eq!(dl_timeout_sec(&db).expect("cleared"), None);
        assert_eq!(
            repo::get_setting(&db, DL_TIMEOUT_KEY).expect("raw null"),
            Some("null".to_string())
        );

        set_max_shared_memory_mib(&db, Some(2048)).expect("set shared mem");
        assert_eq!(max_shared_memory_mib(&db).expect("read"), Some(2048));

        set_preferred_cdn(&db, Some("egdownload.fastly-edge.com".to_string()))
            .expect("set cdn");
        assert_eq!(
            preferred_cdn(&db).expect("read cdn"),
            Some("egdownload.fastly-edge.com".to_string())
        );
        set_preferred_cdn(&db, None).expect("clear cdn");
        assert_eq!(preferred_cdn(&db).expect("cleared cdn"), None);

        set_skip_sdl(&db, false).expect("set skip_sdl");
        assert!(!skip_sdl(&db).expect("read skip_sdl"));

        let tags = vec!["Base Game".to_string(), "Chapter 1".to_string()];
        set_install_tags(&db, &tags).expect("set tags");
        assert_eq!(install_tags(&db).expect("read tags"), tags);
        assert_eq!(
            repo::get_setting(&db, INSTALL_TAGS_KEY).expect("raw tags"),
            Some(r#"["Base Game","Chapter 1"]"#.to_string())
        );

        set_install_dir(&db, Some("/mnt/games".to_string())).expect("set dir");
        assert_eq!(install_dir(&db).expect("read dir"), Some("/mnt/games".to_string()));
        set_install_dir(&db, None).expect("clear dir");
        assert_eq!(install_dir(&db).expect("cleared dir"), None);
    }
}
