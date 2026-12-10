import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type { UnlistenFn };

/* ===== Contract types (mirror the backend lane) ===== */
export type EngineStatus = {
  ok: boolean;
  binary: string | null;
  version: string | null;
  configDir: string | null;
  problem: string | null;
};

export type GameRow = {
  appName: string;
  title: string | null;
  installedVersion: string | null;
  latestVersion: string | null;
  updateState: "available" | "upToDate" | "unknown";
  installPath: string | null;
  artworkUrl: string | null;
  installSizeBytes: number | null;
  installTags: string[];
};

export type HistoryRow = {
  id: string;
  appName: string;
  operation: string;
  startedAt: number;
  finishedAt: number | null;
  bytesTotal: number | null;
  avgBytesPerSec: number | null;
  peakBytesPerSec: number | null;
  finalState: string;
  errorClass: string | null;
};

/** What happens when the window closes during an active download. */
export type CloseBehavior = "ask" | "tray" | "quit";

export type Prefs = {
  limitBytesPerSec: number | null;
  maxWorkers: number | null;
  dlTimeoutSec: number | null;
  maxSharedMemoryMib: number | null;
  preferredCdn: string | null;
  skipSdl: boolean;
  installTags: string[];
  installDir: string | null;
};

/** Partial prefs update: absent key = unchanged, explicit null clears. */
export type PrefsUpdate = {
  limitBytesPerSec?: number | null;
  maxWorkers?: number | null;
  dlTimeoutSec?: number | null;
  maxSharedMemoryMib?: number | null;
  preferredCdn?: string | null;
  skipSdl?: boolean;
  installTags?: string[];
  installDir?: string | null;
};

export type OwnedRow = {
  appName: string;
  title: string | null;
};

export type EngineCapabilities = {
  version: string | null;
  flags: string[];
};

export type JobState =
  | "IDLE" | "QUEUED" | "PREPARING" | "ANALYZING" | "DOWNLOADING"
  | "PATCHING" | "VERIFYING" | "PAUSING" | "PAUSED" | "COMPLETED"
  | "FAILED" | "CANCELLED" | "RECOVERING";

export type Provenance = "measured" | "engineReported" | "approximate" | "unavailable";

export type JobSnapshot = {
  id: string;
  appName: string;
  operation: "update" | "verify" | "install";
  state: JobState;
  percent: number | null;
  downloadedBytes: number | null;
  totalBytes: number | null;
  downBytesPerSec: number | null;
  diskWriteBytesPerSec: number | null;
  etaSeconds: number | null;
  activeTasks: number | null;
  workers: number | null;
  paused: boolean;
  interrupted: boolean;
  success: boolean | null;
  priority: number;
  limitBytesPerSec: number | null;
  error: string | null;
  speedProvenance: Provenance;
  diskProvenance: Provenance;
  notBefore: number | null;
};

export type StartOptions = {
  limitBytesPerSec: number | null;
  maxWorkers: number | null;
  skipDlcs?: boolean | null;
  dlTimeoutSec?: number | null;
  maxSharedMemoryMib?: number | null;
  preferredCdn?: string | null;
  skipSdl?: boolean | null;
  installTags?: string[];
  basePath?: string | null;
  notBefore?: number | null;
};

/* ===== Command + event names: one place ===== */
export const CMD = {
  detectEngine: "detect_engine",
  listGames: "list_games",
  checkUpdates: "check_updates",
  startUpdate: "start_update",
  startVerify: "start_verify",
  startRepair: "start_repair",
  startInstall: "start_install",
  listOwned: "list_owned",
  engineCapabilities: "engine_capabilities",
  listCdns: "list_cdns",
  listHistory: "list_history",
  deleteHistory: "delete_history",
  clearHistory: "clear_history",
  getPrefs: "get_prefs",
  setPrefs: "set_prefs",
  jobStatus: "job_status",
  pauseJob: "pause_job",
  resumeJob: "resume_job",
  cancelJob: "cancel_job",
  setBandwidth: "set_bandwidth",
  exportDiagnostics: "export_diagnostics",
  enqueueUpdate: "enqueue_update",
  listQueue: "list_queue",
  removeQueued: "remove_queued",
  setQueuePaused: "set_queue_paused",
  queuePaused: "queue_paused",
  reorderQueue: "reorder_queue",
  queueAutoStart: "queue_auto_start",
  setQueueAutoStart: "set_queue_auto_start",
  getCloseBehavior: "get_close_behavior",
  setCloseBehavior: "set_close_behavior",
  closeHideToTray: "close_hide_to_tray",
  closeQuitInterrupt: "close_quit_interrupt",
  closeQuitCancel: "close_quit_cancel",
} as const;

export const EVT = {
  state: "edm://state",
  metrics: "edm://metrics",
  queue: "edm://queue",
  closeRequested: "edm://close-requested",
} as const;

/* ===== Command wrappers =====
   Return shapes come from the backend lane. Where the contract did not spell
   out a return type, the assumption is documented inline. */
export const detectEngine = () => invoke<EngineStatus>(CMD.detectEngine);

export const listGames = () => invoke<GameRow[]>(CMD.listGames);

// Assumption: check_updates refreshes version state. Its return value is not
// relied upon (Library re-lists afterwards), so it may return rows or nothing.
export const checkUpdates = () => invoke<GameRow[] | void>(CMD.checkUpdates);

export const startUpdate = (appName: string, options: StartOptions) =>
  invoke<void>(CMD.startUpdate, { appName, options });

export const startVerify = (appName: string, options: StartOptions) =>
  invoke<JobSnapshot>(CMD.startVerify, { appName, options });

export const startRepair = (appName: string, options: StartOptions) =>
  invoke<JobSnapshot>(CMD.startRepair, { appName, options });

export const startInstall = (appName: string, options: StartOptions) =>
  invoke<JobSnapshot>(CMD.startInstall, { appName, options });

export const listOwned = () => invoke<OwnedRow[]>(CMD.listOwned);

export const engineCapabilities = () =>
  invoke<EngineCapabilities>(CMD.engineCapabilities);

export const listCdns = () => invoke<string[]>(CMD.listCdns);

/**
 * Wire shape for history rows. Serde's camelCase turns the backend fields
 * `avg_bytes_per_s`/`peak_bytes_per_s` into `avgBytesPerS`/`peakBytesPerS`
 * (not `...PerSec`), so normalize both spellings here — reading the wrong
 * key yielded `undefined` and rendered as "NaN B/s".
 */
type RawHistoryRow = Omit<HistoryRow, "avgBytesPerSec" | "peakBytesPerSec"> & {
  avgBytesPerSec?: number | null;
  avgBytesPerS?: number | null;
  peakBytesPerSec?: number | null;
  peakBytesPerS?: number | null;
};

export function mapHistoryRow(r: RawHistoryRow): HistoryRow {
  return {
    id: r.id,
    appName: r.appName,
    operation: r.operation,
    startedAt: r.startedAt,
    finishedAt: r.finishedAt,
    bytesTotal: r.bytesTotal,
    avgBytesPerSec: r.avgBytesPerSec ?? r.avgBytesPerS ?? null,
    peakBytesPerSec: r.peakBytesPerSec ?? r.peakBytesPerS ?? null,
    finalState: r.finalState,
    errorClass: r.errorClass,
  };
}

export const listHistory = () =>
  invoke<RawHistoryRow[]>(CMD.listHistory).then((rows) => rows.map(mapHistoryRow));

export const deleteHistory = (id: string) =>
  invoke<RawHistoryRow[]>(CMD.deleteHistory, { id }).then((rows) => rows.map(mapHistoryRow));

export const clearHistory = () =>
  invoke<RawHistoryRow[]>(CMD.clearHistory).then((rows) => rows.map(mapHistoryRow));

export const getPrefs = () => invoke<Prefs>(CMD.getPrefs);

/** Single `prefs` object; omit a key to leave it unchanged, null clears it. */
export const setPrefs = (prefs: PrefsUpdate) =>
  invoke<Prefs>(CMD.setPrefs, { prefs });

// Assumption: job_status returns the current snapshot, or null when IDLE.
export const jobStatus = () => invoke<JobSnapshot | null>(CMD.jobStatus);

export const pauseJob = () => invoke<void>(CMD.pauseJob);
export const resumeJob = () => invoke<void>(CMD.resumeJob);
export const cancelJob = () => invoke<void>(CMD.cancelJob);

// Public name stays `bytesPerSec`, but the Rust command declares
// `limit_bytes_per_sec` with `rename_all = "camelCase"`, so the wire arg is
// `limitBytesPerSec`. Sending `bytesPerSec` would silently mean "unlimited".
export const setBandwidth = (bytesPerSec: number | null) =>
  invoke<void>(CMD.setBandwidth, { limitBytesPerSec: bytesPerSec });

// Assumption: export_diagnostics returns the diagnostics text to copy.
export const exportDiagnostics = () => invoke<string>(CMD.exportDiagnostics);

/* ===== Download queue =====
   All queue commands take camelCase args (Rust `rename_all = "camelCase"`).
   Queue rows are the same `JobSnapshot` DTO with null metrics and
   `unavailable` provenance, ordered priority DESC then created_at ASC.
   `priority` is the real DB value (0 for IDLE), not a display rank.
   remove/reorder only accept rows in state QUEUED. */
export const enqueueUpdate = (appName: string, options: StartOptions) =>
  invoke<JobSnapshot>(CMD.enqueueUpdate, { appName, options });

export const listQueue = () => invoke<JobSnapshot[]>(CMD.listQueue);

export const removeQueued = (jobId: string) =>
  invoke<JobSnapshot[]>(CMD.removeQueued, { jobId });

export const setQueuePaused = (paused: boolean) =>
  invoke<boolean>(CMD.setQueuePaused, { paused });

// Read the persisted queue pause (e.g. after a restart). No args.
export const getQueuePaused = () => invoke<boolean>(CMD.queuePaused);

/** Atomic reorder of QUEUED jobs; `ids` order is run order (first = next). */
export const reorderQueue = (ids: string[]) =>
  invoke<JobSnapshot[]>(CMD.reorderQueue, { ids });

export const getQueueAutoStart = () => invoke<boolean>(CMD.queueAutoStart);

export const setQueueAutoStart = (enabled: boolean) =>
  invoke<boolean>(CMD.setQueueAutoStart, { enabled });

/* ===== Close behavior (FR-09) ===== */
export const getCloseBehavior = () => invoke<CloseBehavior>(CMD.getCloseBehavior);

/** Persists and returns the stored behavior token; invalid token errors. */
export const setCloseBehavior = (behavior: CloseBehavior) =>
  invoke<string>(CMD.setCloseBehavior, { behavior });

export const closeHideToTray = () => invoke<void>(CMD.closeHideToTray);

/** Interrupt resumably, then the app exits. */
export const closeQuitInterrupt = () => invoke<void>(CMD.closeQuitInterrupt);

/** Cancel the download, then the app exits. */
export const closeQuitCancel = () => invoke<void>(CMD.closeQuitCancel);

/* ===== Event listeners ===== */
export const onJobState = (cb: (s: JobSnapshot) => void): Promise<UnlistenFn> =>
  listen<JobSnapshot>(EVT.state, (e) => cb(e.payload));

export const onJobMetrics = (cb: (s: JobSnapshot) => void): Promise<UnlistenFn> =>
  listen<JobSnapshot>(EVT.metrics, (e) => cb(e.payload));

export const onQueue = (cb: (q: JobSnapshot[]) => void): Promise<UnlistenFn> =>
  listen<JobSnapshot[]>(EVT.queue, (e) => cb(e.payload));

export const onCloseRequested = (cb: (s: JobSnapshot) => void): Promise<UnlistenFn> =>
  listen<JobSnapshot>(EVT.closeRequested, (e) => cb(e.payload));
