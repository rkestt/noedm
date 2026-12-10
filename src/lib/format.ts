/* Formatting helpers. Unit policy:
   - speeds: decimal MB/s (1 MB = 1e6 B). Never bits.
   - sizes: binary GiB/MiB.
   - Mbps (megabits/s) is a SECONDARY equivalent only, shown in the limiter. */

/** Null, undefined, NaN and infinities must never reach the arithmetic below. */
function isMissing(v: number | null | undefined): v is null | undefined {
  return v === null || v === undefined || !Number.isFinite(v);
}

export function formatSpeed(bytesPerSec: number | null | undefined): string {
  if (isMissing(bytesPerSec)) return "—";
  const mb = bytesPerSec / 1e6;
  if (mb >= 1) return `${mb.toFixed(2)} MB/s`;
  const kb = bytesPerSec / 1e3;
  if (kb >= 1) return `${kb.toFixed(1)} kB/s`;
  return `${Math.round(bytesPerSec)} B/s`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (isMissing(bytes) || bytes! < 0) return "—";
  const GiB = 1024 ** 3;
  const MiB = 1024 ** 2;
  if (bytes >= GiB) return `${(bytes / GiB).toFixed(1)} GiB`;
  if (bytes >= MiB) return `${(bytes / MiB).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

export function formatDuration(seconds: number | null | undefined): string {
  if (isMissing(seconds)) return "—";
  const s = Math.max(0, Math.round(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m`;
  return `${sec}s`;
}

/** Numeric string only (no "%" suffix) so the unit can be styled separately. */
export function formatPercent(p: number | null | undefined, digits = 1): string {
  if (isMissing(p)) return "—";
  return p!.toFixed(digits);
}

/** Unix-ms timestamp -> local date+time; nullish/non-finite -> "—". */
export function formatDateTime(ms: number | null | undefined): string {
  if (isMissing(ms)) return "—";
  return new Date(ms!).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** Secondary only: MB/s -> megabits per second. */
export function formatMbps(megabytesPerSec: number): string {
  if (!Number.isFinite(megabytesPerSec)) return "—";
  return `${(megabytesPerSec * 8).toFixed(1)} Mbps`;
}

export const mbToBytes = (mb: number): number => mb * 1e6;
export const bytesToMb = (b: number): number => b / 1e6;

/** Round a byte/s scale up to a 1/2/5/10 x 10^n ceiling (min 1 MB/s). */
export function niceCeilBytes(bytesPerSec: number): number {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return 1e6;
  const v = Math.max(bytesPerSec, 1e6);
  const exp = Math.floor(Math.log10(v));
  const pow = 10 ** exp;
  const n = v / pow;
  const step = n <= 1 ? 1 : n <= 2 ? 2 : n <= 5 ? 5 : 10;
  return step * pow;
}
