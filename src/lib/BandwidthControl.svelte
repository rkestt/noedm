<script lang="ts">
  import { onDestroy } from "svelte";
  import { edm, attempt } from "./stores.svelte";
  import { setPrefs } from "./api";
  import { bytesToMb, formatMbps, mbToBytes } from "./format";

  let {
    onCommit,
    disabled = false,
    extraNote = "",
    appliedText = "Applied to all workers · live, no restart",
    noteText = "Global limit shared by every download worker. Reducing the worker count is not the same as limiting bandwidth. Changes apply live to the running job — no restart.",
    idPrefix = "rate",
  }: {
    onCommit: (bytesPerSec: number | null) => boolean | Promise<boolean>;
    disabled?: boolean;
    extraNote?: string;
    appliedText?: string;
    noteText?: string;
    idPrefix?: string;
  } = $props();

  const MIN = 0.05;
  const MAX = 1000;
  const RATIO = MAX / MIN;
  const PRESETS: (number | null)[] = [null, 1, 5, 10, 25, 50];
  // Scale ticks at their true log positions (% across the slider track).
  const SCALE_TICKS = [0.05, 1, 5, 10, 25, 50, 1000].map((v) => ({
    label: String(v),
    pos: (100 * Math.log(v / MIN)) / Math.log(RATIO),
  }));
  const PAGE_PRESETS: number[] = [MIN, 1, 5, 10, 25, 50];
  const MBPS_TIP =
    "MB/s is megabytes per second (decimal bytes). Mbps is megabits per second (bits) and is only a secondary equivalent; the limit is always set in MB/s.";

  function fmt(v: number): string {
    return v.toFixed(v < 1 ? 2 : 1);
  }
  function posFromValue(v: number): number {
    return (1000 * Math.log(v / MIN)) / Math.log(RATIO);
  }
  function valueFromPos(p: number): number {
    return MIN * Math.pow(RATIO, p / 1000);
  }
  function roundNice(v: number): number {
    if (v < 1) return Math.round(v * 100) / 100;
    if (v < 10) return Math.round(v * 10) / 10;
    if (v < 100) return Math.round(v * 2) / 2;
    return Math.round(v);
  }
  function stepFor(v: number): number {
    if (v < 1) return 0.05;
    if (v < 10) return 0.5;
    if (v < 50) return 1;
    if (v < 200) return 5;
    return 25;
  }
  function clamp(v: number): number {
    return Math.min(MAX, Math.max(MIN, v));
  }

  const initial = edm.limitBytesPerSec;
  let draft = $state(initial === null ? "" : fmt(bytesToMb(initial)));
  let hint = $state("");
  let status = $state("");
  let statusTone = $state<"pending" | "applied" | "err" | "">("");
  let timer: ReturnType<typeof setTimeout> | null = null;
  let fadeTimer: ReturnType<typeof setTimeout> | null = null;

  const mbS = $derived(edm.limitBytesPerSec === null ? null : bytesToMb(edm.limitBytesPerSec));
  const unlimited = $derived(edm.limitBytesPerSec === null);
  const sliderPos = $derived(mbS === null ? 0 : posFromValue(clamp(mbS)));
  const bigText = $derived(unlimited ? "Unlimited" : `${fmt(mbS!)} MB/s`);
  const mbpsText = $derived(mbS === null ? "" : formatMbps(mbS));
  const sliderAria = $derived(unlimited ? "Unlimited" : `${fmt(mbS!)} MB/s, ${formatMbps(mbS!)}`);

  function scheduleCommit(): void {
    status = "Applying…";
    statusTone = "pending";
    if (timer) clearTimeout(timer);
    if (fadeTimer) clearTimeout(fadeTimer);
    timer = setTimeout(async () => {
      const value = edm.limitBytesPerSec;
      // Persist first (null = Unlimited); live engine apply is onCommit's job.
      const persisted = await attempt(setPrefs({ limitBytesPerSec: value }));
      const ok = persisted && (await onCommit(value));
      status = ok ? appliedText : "Apply failed";
      statusTone = ok ? "applied" : "err";
      // Success is transient feedback, not a permanent state line.
      if (ok) {
        fadeTimer = setTimeout(() => {
          if (statusTone === "applied") {
            status = "";
            statusTone = "";
          }
        }, 4000);
      }
    }, 300);
  }

  function setLimit(v: number | null, syncDraft = true): void {
    if (v === null) {
      edm.limitBytesPerSec = null;
    } else {
      edm.limitBytesPerSec = mbToBytes(clamp(v));
    }
    if (syncDraft) draft = v === null ? "" : fmt(clamp(v));
    hint = "";
    scheduleCommit();
  }

  function onSlider(e: Event): void {
    if (disabled || unlimited) return;
    const p = Number((e.currentTarget as HTMLInputElement).value);
    setLimit(roundNice(valueFromPos(p)));
  }

  function onNumberInput(e: Event): void {
    const raw = (e.currentTarget as HTMLInputElement).value;
    draft = raw;
    const parsed = Number(raw);
    if (raw === "" || Number.isNaN(parsed)) {
      hint = "Enter a number in MB/s";
      return;
    }
    if (parsed < MIN) {
      hint = "Minimum 0.05 MB/s";
      return;
    }
    if (parsed > MAX) {
      hint = "Maximum 1000 MB/s";
      return;
    }
    hint = "";
    edm.limitBytesPerSec = mbToBytes(parsed);
    scheduleCommit();
  }

  function onNumberChange(e: Event): void {
    const raw = (e.currentTarget as HTMLInputElement).value;
    const parsed = Number(raw);
    if (raw === "" || Number.isNaN(parsed)) {
      draft = mbS === null ? "" : fmt(mbS);
      hint = "";
      return;
    }
    const clamped = clamp(parsed);
    setLimit(clamped);
    hint =
      clamped !== parsed
        ? `${clamped === MIN ? "Minimum 0.05 MB/s" : "Maximum 1000 MB/s"} — clamped`
        : "";
  }

  function onKeydown(e: KeyboardEvent): void {
    if (disabled) return;
    const k = e.key;
    let dir = 0;
    let jump: number | null = null;
    if (k === "ArrowUp" || k === "ArrowRight") dir = 1;
    else if (k === "ArrowDown" || k === "ArrowLeft") dir = -1;
    else if (k === "Home") jump = MIN;
    else if (k === "End") jump = MAX;
    else if (k === "PageUp" || k === "PageDown") {
      const base = mbS ?? 4;
      if (k === "PageUp") {
        for (const p of PAGE_PRESETS) {
          if (p > base) {
            jump = p;
            break;
          }
        }
        if (jump === null) jump = MAX;
      } else {
        for (let i = PAGE_PRESETS.length - 1; i >= 0; i--) {
          if (PAGE_PRESETS[i] < base) {
            jump = PAGE_PRESETS[i];
            break;
          }
        }
        if (jump === null) jump = MIN;
      }
    } else return;
    e.preventDefault();
    if (jump !== null) {
      setLimit(jump);
      return;
    }
    if (mbS === null) {
      setLimit(4);
      return;
    }
    const step = stepFor(mbS) * (e.shiftKey ? 0.1 : 1);
    setLimit(roundNice(clamp(mbS + dir * step)));
  }

  function onPreset(p: number | null): void {
    if (disabled) return;
    setLimit(p);
  }

  onDestroy(() => {
    if (timer) clearTimeout(timer);
    if (fadeTimer) clearTimeout(fadeTimer);
  });
</script>

<div class="rate">
  <div class="rate-now">
    <span class="big mono">{bigText}</span>
    <span class="rate-cap">current cap</span>
  </div>

  {#if !unlimited}
    <div class="mbps" id={`${idPrefix}-mbps`} title={MBPS_TIP}>
      ≈ <b>{mbpsText}</b> · megabits per second
      <span class="sr-only">{MBPS_TIP}</span>
    </div>
  {:else}
    <div class="mbps" id={`${idPrefix}-mbps`}>no cap · <b>fast path</b> <span class="inf-inline" aria-hidden="true">∞</span></div>
  {/if}

  <div class="slider-wrap">
    <input
      type="range"
      id={`${idPrefix}-slider`}
      min="0"
      max="1000"
      step="1"
      value={sliderPos}
      disabled={disabled || unlimited}
      aria-label="Bandwidth limit (logarithmic), MB per second"
      aria-valuetext={sliderAria}
      oninput={onSlider}
      onkeydown={onKeydown}
    />
    {#if unlimited}
      <span class="inf-stop mono" aria-hidden="true" title="Unlimited — no cap">∞</span>
    {/if}
    <div class="scale mono" aria-hidden="true">
      {#each SCALE_TICKS as t (t.label)}
        <span
          style:left={`${t.pos}%`}
          class:edge-l={t.pos <= 0.01}
          class:edge-r={t.pos >= 99.99}
        >{t.label}</span>
      {/each}
    </div>
  </div>

  <div class="num-row">
    <label class="field" for={`${idPrefix}-num`}>
      Limit
      <span class="num-box">
        <input
          id={`${idPrefix}-num`}
          type="number"
          min="0.05"
          max="1000"
          step="0.1"
          value={draft}
          inputmode="decimal"
          disabled={disabled || unlimited}
          aria-describedby={`${idPrefix}-mbps`}
          oninput={onNumberInput}
          onchange={onNumberChange}
          onkeydown={onKeydown}
        />
        <span>MB/s</span>
      </span>
    </label>
    <span class="muted range-hint">min 0.05 · max 1000</span>
  </div>

  <div class="presets" role="group" aria-label="Bandwidth presets">
    {#each PRESETS as p}
      <button
        type="button"
        class="preset mono"
        disabled={disabled}
        aria-pressed={p === null ? unlimited : (!unlimited && mbS !== null && Math.abs(mbS - p) < 1e-6)}
        onclick={() => onPreset(p)}
      >{p === null ? "Unlimited" : p}</button>
    {/each}
  </div>

  <div
    class="rate-status mono"
    class:pending={statusTone === "pending"}
    class:applied={statusTone === "applied"}
    class:err={statusTone === "err"}
    role="status"
    aria-live="polite"
  >{status}</div>
  <div class="rate-hint" aria-live="polite">{hint}</div>

  {#if disabled}
    <div class="note soft">Engine unavailable — limiter disabled.</div>
  {/if}

  <div class="note">
    <b>Applies to all workers.</b> {noteText}
  </div>
  {#if extraNote}
    <div class="note soft">{extraNote}</div>
  {/if}
</div>

<style>
  .rate-now {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  .big {
    font-size: 22px;
  }
  .rate-cap {
    font-size: 10px;
    letter-spacing: 0.08em;
    color: var(--text-3);
    text-transform: uppercase;
  }
  .mbps {
    margin-top: 2px;
    font-family: var(--mono);
    font-size: 11px;
    color: var(--text-3);
  }
  .mbps b {
    color: var(--text-2);
    font-weight: 600;
  }
  .slider-wrap {
    margin-top: 14px;
    position: relative;
  }
  .inf-inline {
    color: var(--accent);
  }
  .inf-stop {
    position: absolute;
    right: 3px;
    top: 0;
    height: 20px;
    display: grid;
    place-items: center;
    font-size: 13px;
    color: var(--accent);
    pointer-events: none;
  }
  input[type="range"] {
    width: 100%;
    accent-color: var(--accent);
    height: 20px;
    margin: 0;
    cursor: pointer;
  }
  input[type="range"]:disabled {
    opacity: 0.35;
    cursor: not-allowed;
  }
  .scale {
    position: relative;
    height: 14px;
    font-size: 10px;
    color: var(--text-3);
    margin-top: 2px;
  }
  .scale span {
    position: absolute;
    transform: translateX(-50%);
    white-space: nowrap;
  }
  .scale span.edge-l {
    transform: none;
  }
  .scale span.edge-r {
    transform: translateX(-100%);
  }
  .num-row {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 12px;
  }
  .num-box {
    display: inline-flex;
    align-items: center;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    padding: 0 8px;
  }
  .num-box:focus-within {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .num-box input {
    width: 82px;
    background: transparent;
    border: 0;
    color: var(--text);
    font-family: var(--mono);
    font-size: 15px;
    font-variant-numeric: tabular-nums;
    padding: 6px 0;
    outline: none;
  }
  .num-box input:disabled {
    color: var(--text-3);
  }
  .num-box span {
    font-family: var(--mono);
    font-size: 11px;
    color: var(--text-3);
  }
  .range-hint {
    font-size: 10px;
  }
  .presets {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    margin-top: 12px;
  }
  .preset {
    background: var(--surface-2);
    border: 1px solid var(--border);
    color: var(--text-2);
    border-radius: var(--r-sm);
    padding: 5px 9px;
    font-size: 11px;
  }
  .preset:hover:not(:disabled) {
    border-color: var(--border-strong);
    color: var(--text);
  }
  .preset[aria-pressed="true"] {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
    font-weight: 600;
  }
  .preset:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }
  .rate-status {
    margin-top: 12px;
    font-size: 10px;
    color: var(--text-3);
    min-height: 14px;
  }
  .rate-status.pending {
    color: var(--info);
  }
  .rate-status.applied {
    color: var(--ok);
  }
  .rate-status.err {
    color: var(--err);
  }
  .rate-hint {
    min-height: 13px;
    font-size: 10px;
    color: var(--err);
    margin-top: 2px;
  }
</style>
