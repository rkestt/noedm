<script lang="ts">
  import { onMount } from "svelte";
  import { edm, attempt, currentStartOptions } from "../lib/stores.svelte";
  import { listHistory, deleteHistory, clearHistory, enqueueUpdate, type HistoryRow, type JobState } from "../lib/api";
  import { formatBytes, formatSpeed } from "../lib/format";
  import { stateTone, stateLabel, operationLabel } from "../lib/view";

  let rows = $state<HistoryRow[] | null>(null);
  let confirmingClear = $state(false);

  function gameTitle(appName: string): string {
    return edm.games.find((x) => x.appName === appName)?.title ?? appName;
  }
  function fmtDate(ms: number | null): string {
    if (ms === null) return "—";
    return new Date(ms).toLocaleString(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  }
  function fmtSpeedOrDash(v: number | null | undefined): string {
    return formatSpeed(v ?? null);
  }
  function opLabel(op: string): string {
    return op in operationLabel ? operationLabel[op as keyof typeof operationLabel] : op;
  }

  async function load(): Promise<void> {
    if (await attempt(listHistory().then((r) => { rows = Array.isArray(r) ? r : []; }))) {
      rows ??= [];
    } else {
      rows = [];
    }
  }
  async function doDelete(id: string): Promise<void> {
    await attempt(deleteHistory(id).then((r) => { rows = Array.isArray(r) ? r : []; }));
  }
  async function doClear(): Promise<void> {
    confirmingClear = false;
    await attempt(clearHistory().then((r) => { rows = Array.isArray(r) ? r : []; }));
  }
  async function doRetry(row: HistoryRow): Promise<void> {
    if (await attempt(enqueueUpdate(row.appName, currentStartOptions()))) {
      edm.announcement = `Queued update for ${gameTitle(row.appName)}`;
    }
  }

  onMount(() => {
    void load();
  });
</script>

<svelte:window onkeydown={(e) => { if (e.key === "Escape") confirmingClear = false; }} />

<section class="panel">
  <div class="sec-head hist-head">
    <div>
      <span class="sec-title">HISTORY</span><span class="sec-sub">
        {rows === null ? "" : ` · ${rows.length} ${rows.length === 1 ? "job" : "jobs"}`}
      </span>
    </div>
    {#if rows !== null && rows.length}
      {#if confirmingClear}
        <span class="confirm">
          Clear all history?
          <button type="button" class="btn danger" onclick={doClear}>Confirm</button>
          <button type="button" class="btn" onclick={() => (confirmingClear = false)}>Keep</button>
        </span>
      {:else}
        <button type="button" class="btn danger" onclick={() => (confirmingClear = true)}>Clear all</button>
      {/if}
    {/if}
  </div>

  {#if rows === null}
    <div aria-hidden="true">
      <div class="skel" style="height:14px;width:94%"></div>
      <div class="skel" style="height:14px;width:80%;margin-top:12px"></div>
      <div class="skel" style="height:14px;width:88%;margin-top:12px"></div>
    </div>
  {:else if rows.length}
    <div class="tbl-wrap">
      <table>
        <thead>
          <tr>
            <th>Game</th><th>Operation</th><th>Started</th><th>Finished</th><th>Downloaded</th><th>Avg speed</th><th>Peak</th><th>State</th><th>Error</th><th class="right">Actions</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as r (r.id)}
            <tr>
              <td class="name">{gameTitle(r.appName)}<div class="mono appname">{r.appName}</div></td>
              <td>{opLabel(r.operation)}</td>
              <td class="mono when">{fmtDate(r.startedAt)}</td>
              <td class="mono when">{fmtDate(r.finishedAt)}</td>
              <td class="mono">{formatBytes(r.bytesTotal)}</td>
              <td class="mono">{fmtSpeedOrDash(r.avgBytesPerSec)}</td>
              <td class="mono">{fmtSpeedOrDash(r.peakBytesPerSec)}</td>
              <td><span class="badge b-{stateTone(r.finalState as JobState)}"><span class="d"></span>{stateLabel(r.finalState as JobState)}</span></td>
              <td class="mono errc" title={r.errorClass ?? undefined}>{r.errorClass ?? "—"}</td>
              <td class="right">
                <div class="row-actions">
                  {#if r.finalState === "FAILED"}
                    <button type="button" class="btn" aria-label={`Retry ${gameTitle(r.appName)}`} onclick={() => doRetry(r)}>Retry</button>
                  {/if}
                  <button type="button" class="btn danger" aria-label={`Delete history for ${gameTitle(r.appName)}`} onclick={() => doDelete(r.id)}>Delete</button>
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <p class="empty">No download history yet. Finished downloads will appear here.</p>
  {/if}
</section>

<style>
  .hist-head {
    align-items: center;
  }
  .confirm {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--text-2);
  }
  .tbl-wrap {
    overflow-x: auto;
  }
  table {
    width: 100%;
    min-width: 920px;
    border-collapse: collapse;
    font-size: 12px;
  }
  th {
    text-align: left;
    font-size: 10px;
    letter-spacing: 0.08em;
    color: var(--text-3);
    text-transform: uppercase;
    font-weight: 600;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border);
    white-space: nowrap;
  }
  td {
    padding: 9px 8px;
    border-bottom: 1px solid var(--border);
    color: var(--text-2);
    vertical-align: middle;
  }
  tbody tr:hover {
    background: var(--surface-2);
  }
  tr:last-child td {
    border-bottom: 0;
  }
  td.name {
    color: var(--text);
    font-weight: 600;
    white-space: nowrap;
  }
  .appname {
    font-size: 10px;
    color: var(--text-3);
    font-weight: 400;
  }
  .when {
    font-size: 11px;
    white-space: nowrap;
  }
  .errc {
    font-size: 11px;
    color: var(--err);
    max-width: 180px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .right {
    text-align: right;
  }
  th.right {
    text-align: right;
  }
  .row-actions {
    display: flex;
    gap: 6px;
    justify-content: flex-end;
  }
  .row-actions .btn {
    padding: 5px 9px;
  }
  .empty {
    margin: 0;
    font-size: 12px;
    color: var(--text-3);
  }
</style>
