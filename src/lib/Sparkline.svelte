<script lang="ts">
  import type { Provenance } from "./api";
  import { formatSpeed, niceCeilBytes } from "./format";
  import ProvenanceTag from "./ProvenanceTag.svelte";

  let {
    values,
    label,
    provenance,
    id,
    dim = false,
    limit = null,
    scaleKey = "",
  }: {
    values: (number | null)[];
    label: string;
    provenance: Provenance;
    id: string;
    dim?: boolean;
    /** Current bandwidth cap in B/s; drawn as a dashed line when set. */
    limit?: number | null;
    /** Identity owning the locked scale (job id); scale resets when it changes. */
    scaleKey?: string;
  } = $props();

  const W = 600;
  const H = 96;
  const padT = 8;
  const padB = 14;

  const peak = $derived(Math.max(0, ...values.map((v) => v ?? 0)));
  const need = $derived(niceCeilBytes(Math.max(peak, limit ?? 0)));

  // Locked scale: only steps up within one scaleKey, so a spike leaving the
  // 60 s window does not rescale (morph) the visible history.
  let lockedMax = $state(0);
  let lockedKey = $state("");
  $effect(() => {
    if (scaleKey !== lockedKey) {
      lockedKey = scaleKey;
      lockedMax = 0;
    }
    if (need > lockedMax) lockedMax = need;
  });
  const max = $derived(lockedMax > 0 ? lockedMax : need);

  type Seg = { line: string; area: string };
  function build(vals: (number | null)[], scaleMax: number) {
    const plotH = H - padT - padB;
    const x = (i: number) => (vals.length > 1 ? (i * W) / (vals.length - 1) : W / 2);
    const y = (v: number) => H - padB - (v / scaleMax) * plotH;
    // Contiguous non-null runs; nulls break the path instead of dipping to 0.
    const segs: Seg[] = [];
    let run: number[] = [];
    const flush = () => {
      if (run.length < 2) {
        run = [];
        return;
      }
      let line = `M ${x(run[0]).toFixed(1)} ${y(vals[run[0]]!).toFixed(1)}`;
      for (let k = 1; k < run.length; k++) {
        line += ` L ${x(run[k]).toFixed(1)} ${y(vals[run[k]]!).toFixed(1)}`;
      }
      segs.push({
        line,
        area: `${line} L ${x(run[run.length - 1]).toFixed(1)} ${H - padB} L ${x(run[0]).toFixed(1)} ${H - padB} Z`,
      });
      run = [];
    };
    vals.forEach((v, i) => {
      if (v === null) flush();
      else run.push(i);
    });
    flush();
    const last = vals.length - 1;
    const lastVal = last >= 0 ? vals[last] : null;
    return {
      segs,
      has: vals.some((v) => v !== null),
      live: lastVal !== null ? { cx: x(last).toFixed(1), cy: y(lastVal).toFixed(1) } : null,
      capY: limit !== null && limit <= scaleMax ? y(limit).toFixed(1) : null,
      gridY: [0, 0.5, 1].map((f) => padT + f * plotH),
      gridX: [0.25, 0.5, 0.75].map((f) => f * W),
    };
  }

  const chart = $derived(build(values, max));
  const current = $derived(values.length ? values[values.length - 1] : null);
  const ariaLabel = $derived(
    `${label} over the last 60 seconds. Current ${formatSpeed(current)}.${limit !== null ? ` Limit ${formatSpeed(limit)}.` : ""} ${chart.has ? "" : "No telemetry yet."}`,
  );
</script>

<section class="panel chart" aria-label={label}>
  <div class="chart-head">
    <span class="lab">
      {label}
      <ProvenanceTag prov={provenance} {id} compact />
    </span>
    <span class="cv mono"
      >{formatSpeed(current)}{#if limit !== null}<span class="cap-read"> / {formatSpeed(limit)} cap</span>{/if}</span
    >
  </div>
  <div class="plot">
    <svg viewBox="0 0 600 96" preserveAspectRatio="none" role="img" aria-label={ariaLabel}>
      {#each chart.gridY as gy}
        <line class="grid" x1="0" y1={gy} x2={W} y2={gy} vector-effect="non-scaling-stroke" />
      {/each}
      {#each chart.gridX as gx}
        <line class="grid v" x1={gx} y1="0" x2={gx} y2={H - padB} vector-effect="non-scaling-stroke" />
      {/each}
      {#if !chart.has}
        <line class="baseline" x1="0" y1={H - padB} x2={W} y2={H - padB} vector-effect="non-scaling-stroke" />
      {:else}
        {#each chart.segs as s (s.line)}
          <path class="area" class:dim d={s.area} />
          <path class="line" d={s.line} vector-effect="non-scaling-stroke" />
        {/each}
        {#if chart.capY !== null}
          <line class="capline" x1="0" y1={chart.capY} x2={W} y2={chart.capY} vector-effect="non-scaling-stroke" />
        {/if}
        {#if chart.live}
          <circle class="live-dot" cx={chart.live.cx} cy={chart.live.cy} r="2.6" />
        {/if}
      {/if}
    </svg>
    {#if !chart.has}
      <span class="plot-empty mono">no telemetry yet</span>
    {/if}
  </div>
  <span class="sr-only">{ariaLabel}</span>
  <div class="chart-foot mono">
    <span>−60 s → now</span>
    <span
      >scale 0–{formatSpeed(max)} · 2 Hz · 60 s window{#if limit !== null} · dashed = limit{/if}</span
    >
  </div>
</section>

<style>
  .chart {
    display: flex;
    flex-direction: column;
  }
  .chart-head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
    margin-bottom: 6px;
  }
  .lab {
    font-size: 11px;
    letter-spacing: 0.1em;
    color: var(--text-2);
    font-weight: 600;
  }
  .cv {
    font-size: 15px;
  }
  .cap-read {
    font-size: 11px;
    color: var(--text-3);
  }
  .plot {
    position: relative;
  }
  .plot svg {
    width: 100%;
    height: 96px;
    display: block;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
  }
  .plot-empty {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: var(--text-3);
    font-size: 10px;
    pointer-events: none;
  }
  .chart-foot {
    display: flex;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 10px;
    color: var(--text-3);
    margin-top: 5px;
  }
  .grid {
    stroke: var(--grid);
    stroke-width: 1;
  }
  .grid.v {
    stroke-dasharray: 2 4;
  }
  .baseline {
    stroke: var(--border-strong);
    stroke-width: 1;
    stroke-dasharray: 3 4;
  }
  .capline {
    stroke: var(--text-2);
    stroke-width: 1.2;
    stroke-dasharray: 5 4;
  }
  .area {
    fill: var(--accent-soft);
  }
  .area.dim {
    fill: var(--accent-soft-2);
  }
  .line {
    fill: none;
    stroke: var(--accent);
    stroke-width: 1.6;
    stroke-linejoin: round;
  }
  .live-dot {
    fill: var(--accent);
  }
</style>
