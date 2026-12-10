<script lang="ts">
  import { edm, attempt, currentStartOptions } from "../lib/stores.svelte";
  import {
    startUpdate, pauseJob, resumeJob, cancelJob, setBandwidth, jobStatus,
    removeQueued, reorderQueue, setQueuePaused, setQueueAutoStart,
    type JobSnapshot, type GameRow,
  } from "../lib/api";
  import { formatBytes, formatSpeed, formatDuration, formatPercent, formatDateTime } from "../lib/format";
  import {
    stateTone, stateLabel, isIndeterminate, isTerminal,
    canPause, canResume, canCancel, operationLabel, provenanceValue,
  } from "../lib/view";
  import BandwidthControl from "../lib/BandwidthControl.svelte";
  import Sparkline from "../lib/Sparkline.svelte";
  import ProvenanceTag from "../lib/ProvenanceTag.svelte";

  let confirming = $state(false);
  const engineOk = $derived(edm.engine?.ok === true);
  // IDLE is the absence of a job, not a displayable one. The backend may
  // report it as either a null status or an IDLE snapshot — treat both as empty.
  const heroJob = $derived(edm.job && edm.job.state !== "IDLE" ? edm.job : null);
  const firstAvailable = $derived(edm.games.find((g) => g.updateState === "available"));
  const downValues = $derived(edm.samples.map((s) => s.down));
  const diskValues = $derived(edm.samples.map((s) => s.disk));
  const netProv = $derived(edm.job?.speedProvenance ?? "unavailable");
  const diskProv = $derived(edm.job?.diskProvenance ?? "unavailable");
  const paused = $derived.by(() => {
    const j = edm.job;
    return !!j && (j.paused || j.state === "PAUSED" || j.state === "PAUSING");
  });
  const pausedNote = $derived(
    paused ? "No traffic while paused — new limit takes effect on resume; no restart needed." : "",
  );

  function gameTitle(appName: string): string {
    return edm.games.find((x) => x.appName === appName)?.title ?? appName;
  }
  function versionMeta(g: GameRow | undefined): string {
    if (!g) return "";
    if (g.latestVersion && g.latestVersion !== g.installedVersion) {
      return `${g.installedVersion ?? "—"} → ${g.latestVersion}`;
    }
    return g.installedVersion ?? "";
  }
  function barWidth(j: JobSnapshot): string {
    if (isIndeterminate(j.state)) return "35%";
    if (j.state === "COMPLETED") return "100%";
    return `${Math.min(100, Math.max(0, j.percent ?? 0))}%`;
  }
  function barColor(j: JobSnapshot): string {
    const t = stateTone(j.state);
    if (t === "ok") return "var(--ok)";
    if (t === "err") return "var(--err)";
    if (t === "info") return "var(--info)";
    return "var(--accent)";
  }
  async function refreshJob(): Promise<void> {
    await attempt(jobStatus().then((s) => { edm.job = s ?? null; }));
  }
  async function doStart(appName: string): Promise<void> {
    if (await attempt(startUpdate(appName, currentStartOptions()))) {
      await refreshJob();
      edm.tab = "Downloads";
    }
  }
  async function doPause(): Promise<void> {
    if (await attempt(pauseJob())) await refreshJob();
  }
  async function doResume(): Promise<void> {
    if (await attempt(resumeJob())) await refreshJob();
  }
  async function doCancel(): Promise<void> {
    confirming = false;
    if (await attempt(cancelJob())) await refreshJob();
  }
  function commitLive(bytesPerSec: number | null): Promise<boolean> {
    return attempt(setBandwidth(bytesPerSec));
  }

  function applyQueue(rows: JobSnapshot[]): void {
    edm.applyQueue(rows);
  }
  async function doRemove(jobId: string): Promise<void> {
    await attempt(removeQueued(jobId).then(applyQueue));
  }
  // Atomic reorder: the backend accepts QUEUED ids only, each once; the
  // array order is the run order. Everything sent is the full QUEUED order.
  const queuedIdList = $derived(edm.queue.filter((r) => r.state === "QUEUED").map((r) => r.id));
  async function applyReorder(ids: string[]): Promise<void> {
    await attempt(reorderQueue(ids).then(applyQueue));
  }
  async function doTop(jobId: string): Promise<void> {
    const rest = queuedIdList.filter((id) => id !== jobId);
    await applyReorder([jobId, ...rest]);
  }
  async function doToggleQueueAutoStart(): Promise<void> {
    const next = !edm.queueAutoStart;
    await attempt(
      setQueueAutoStart(next).then((v) => {
        edm.queueAutoStart = v;
        edm.announcement = v ? "Queue auto-start on" : "Queue auto-start off";
      }),
    );
  }
  async function doToggleQueuePaused(): Promise<void> {
    const next = !edm.queuePaused;
    await attempt(
      setQueuePaused(next).then((v) => {
        edm.queuePaused = v;
        edm.announcement = v ? "Queue paused" : "Queue resumed";
      }),
    );
  }
  // Up/Down swap within the QUEUED-only order sent to reorder_queue.
  async function moveRow(index: number, dir: -1 | 1): Promise<void> {
    const row = edm.queue[index];
    if (!row || row.state !== "QUEUED") return;
    const ids = queuedIdList.slice();
    const qi = ids.indexOf(row.id);
    const ti = qi + dir;
    if (qi < 0 || ti < 0 || ti >= ids.length) return;
    [ids[qi], ids[ti]] = [ids[ti], ids[qi]];
    await applyReorder(ids);
  }
</script>

<svelte:window onkeydown={(e) => { if (e.key === "Escape") confirming = false; }} />

{#if !edm.ready}
  <section class="panel" aria-label="Loading">
    <div class="skel" style="height:16px;width:38%"></div>
    <div class="skel" style="height:30px;width:62%;margin-top:16px"></div>
    <div class="skel" style="height:12px;width:84%;margin-top:14px"></div>
  </section>
  <div class="mid skeleton-mid" aria-hidden="true">
    <section class="panel">
      <div class="skel" style="height:12px;width:44%"></div>
      <div class="skel" style="height:22px;width:58%;margin-top:14px"></div>
      <div class="skel" style="height:20px;width:100%;margin-top:18px"></div>
    </section>
    <div class="charts">
      <section class="panel"><div class="skel" style="height:96px;width:100%"></div></section>
      <section class="panel"><div class="skel" style="height:96px;width:100%"></div></section>
    </div>
  </div>
  <section class="panel queue-panel" aria-hidden="true">
    <div class="skel" style="height:12px;width:26%"></div>
    <div class="skel" style="height:14px;width:100%;margin-top:14px"></div>
  </section>
{:else if !engineOk}
  <section class="panel unavailable">
    <div class="sec-head"><span class="sec-title">ENGINE UNAVAILABLE</span></div>
    <p class="ua-problem">{edm.engine?.problem ?? "No verified engine found."}</p>
    <dl class="ua-paths mono">
      <div><dt>Binary</dt><dd>{edm.engine?.binary ?? "—"}</dd></div>
      <div><dt>Config dir</dt><dd>{edm.engine?.configDir ?? "—"}</dd></div>
      <div><dt>Version</dt><dd>{edm.engine?.version ?? "—"}</dd></div>
    </dl>
    <p class="ua-hint">
      No download data is shown until the engine is available. Open
      <button type="button" class="linkbtn" onclick={() => (edm.tab = "Settings")}>Settings</button>
      to re-detect or copy diagnostics.
    </p>
  </section>
{:else}
  <section class="panel hero" aria-label="Active download">
    {#if heroJob}
      {@const j = heroJob}
      {@const g = edm.games.find((x) => x.appName === j.appName)}
      <div class="rowA">
        <span class="job-title">{gameTitle(j.appName)}</span>
        <span class="job-meta">{operationLabel[j.operation]}</span>
        <span class="badge b-{stateTone(j.state)}"><span class="d"></span>{stateLabel(j.state)}</span>
        {#if j.interrupted && isTerminal(j.state)}<small class="muted"> · interrupted</small>{/if}
        <div class="hero-actions">
          {#if canPause(j.state, j.paused)}
            <button type="button" class="btn" onclick={doPause}>Pause</button>
          {:else if canResume(j.state, j.paused)}
            <button type="button" class="btn primary" onclick={doResume}>Resume</button>
          {/if}
          {#if isTerminal(j.state) && firstAvailable}
            {@const a = firstAvailable}
            <button type="button" class="btn primary" onclick={() => doStart(a.appName)}>Start update — {gameTitle(a.appName)}</button>
          {/if}
          {#if canCancel(j.state)}
            {#if confirming}
              <span class="confirm">Cancel job?
                <button type="button" class="btn danger" onclick={doCancel}>Confirm</button>
                <button type="button" class="btn" onclick={() => (confirming = false)}>Keep</button>
              </span>
            {:else}
              <button type="button" class="btn danger" onclick={() => (confirming = true)}>Cancel</button>
            {/if}
          {/if}
        </div>
      </div>

      {#if versionMeta(g)}
        <div class="hero-meta mono" title={versionMeta(g)}>{versionMeta(g)}</div>
      {/if}
      {#if j.error}
        <div class="job-error" role="alert">{j.error}</div>
      {/if}

      <div class="rowB">
        <div class="pct mono">
          {#if isIndeterminate(j.state)}
            <span class="pct-label">{stateLabel(j.state)}…</span>
          {:else if j.percent !== null}
            {formatPercent(j.percent, 2)}<span class="pct-unit">%</span>
          {:else}
            <span class="pct-label">—</span>
          {/if}
        </div>
        <div
          class="bar"
          role="progressbar"
          aria-label="Job progress"
          aria-valuemin="0"
          aria-valuemax="100"
          aria-valuenow={isIndeterminate(j.state) ? undefined : (j.percent ?? undefined)}
          aria-valuetext={isIndeterminate(j.state) ? `${stateLabel(j.state)} in progress` : `${formatPercent(j.percent)} percent, ${formatBytes(j.downloadedBytes)} of ${formatBytes(j.totalBytes)}`}
          aria-busy={isIndeterminate(j.state)}
        >
          <i
            class:indet={isIndeterminate(j.state)}
            class:frozen={j.state === "PAUSED"}
            style:width={barWidth(j)}
            style:background={barColor(j)}
          ></i>
        </div>
        <div class="bytes mono">{formatBytes(j.downloadedBytes)} of {formatBytes(j.totalBytes)}</div>
      </div>

      <div class="tiles">
        <div class="tile">
          <div class="lab">Current speed</div>
          <div class="val">{isTerminal(j.state) ? "—" : provenanceValue(j.downBytesPerSec, j.speedProvenance, formatSpeed)}</div>
          <div class="tile-cap">{#if isTerminal(j.state)}<span class="muted cap-note">finished</span>{:else}<ProvenanceTag prov={j.speedProvenance} id="tt-speed" />{/if}</div>
        </div>
        <div class="tile">
          <div class="lab">Disk write</div>
          <div class="val">{isTerminal(j.state) ? "—" : provenanceValue(j.diskWriteBytesPerSec, j.diskProvenance, formatSpeed)}</div>
          <div class="tile-cap">{#if isTerminal(j.state)}<span class="muted cap-note">finished</span>{:else}<ProvenanceTag prov={j.diskProvenance} id="tt-diskw" />{/if}</div>
        </div>
        <div class="tile">
          <div class="lab">ETA remaining</div>
          <div class="val sm">{isTerminal(j.state) || j.etaSeconds === null ? "—" : `~${formatDuration(j.etaSeconds)}`}</div>
          <div class="tile-cap"><span class="muted cap-note">{isTerminal(j.state) ? "finished" : j.etaSeconds === null ? "unavailable · engine" : "engine · stderr"}</span></div>
        </div>
        <div class="tile">
          <div class="lab">Active tasks</div>
          <div class="val sm">{j.activeTasks ?? "—"}</div>
          <div class="tile-cap"><span class="muted cap-note">tasks</span></div>
        </div>
        <div class="tile">
          <div class="lab">Workers</div>
          <div class="val sm">{j.workers ?? "—"}</div>
          <div class="tile-cap"><span class="muted cap-note">workers</span></div>
        </div>
      </div>
    {:else}
      <div class="idle-line">
        <span class="muted">No active download.</span>
        {#if firstAvailable}
          {@const a = firstAvailable}
          <button type="button" class="btn primary" onclick={() => doStart(a.appName)}>Start update — {gameTitle(a.appName)}</button>
        {:else}
          <button type="button" class="btn" onclick={() => (edm.tab = "Library")}>Open Library</button>
        {/if}
      </div>
    {/if}
  </section>

  <div class="mid">
    <section class="panel" aria-label="Bandwidth limit">
      <div class="sec-head"><span class="sec-title">BANDWIDTH LIMIT</span><span class="sec-sub">global</span></div>
      <BandwidthControl onCommit={commitLive} disabled={!engineOk} extraNote={pausedNote} idPrefix="dl" />
    </section>
    <div class="charts">
      <Sparkline
        label="NETWORK"
        values={downValues}
        provenance={netProv}
        id="tt-net"
        limit={heroJob?.limitBytesPerSec ?? edm.limitBytesPerSec ?? null}
        scaleKey={heroJob?.id ?? "idle"}
      />
      <Sparkline label="DISK WRITE" values={diskValues} provenance={diskProv} id="tt-disk" dim scaleKey={heroJob?.id ?? "idle"} />
    </div>
  </div>

  <section class="panel queue-panel" aria-label="Download queue">
    <div class="sec-head">
      <span class="sec-title">QUEUE</span>
      <div class="queue-head-right">
        <span class="sec-sub">{edm.queue.length} {edm.queue.length === 1 ? "job" : "jobs"} · single active slot</span>
        <button
          type="button"
          class="btn"
          class:toggle-on={edm.queueAutoStart}
          aria-pressed={edm.queueAutoStart}
          title="Start the next queued job automatically"
          onclick={doToggleQueueAutoStart}
        >Auto-start</button>
        <button
          type="button"
          class="btn"
          aria-pressed={edm.queuePaused}
          onclick={doToggleQueuePaused}
        >{edm.queuePaused ? "Resume queue" : "Pause queue"}</button>
      </div>
    </div>

    {#if edm.queue.length}
      <div class="queue-list-wrap">
        <div class="queue-head" aria-hidden="true">
          <span>#</span>
          <span>Game</span>
          <span>Operation</span>
          <span>Size</span>
          <span>State</span>
          <span>Progress</span>
          <span class="q-right">Actions</span>
        </div>
        <ol class="queue-list">
          {#each edm.queue as row, i (row.id)}
            {@const queued = row.state === "QUEUED"}
            {@const isActiveJob = heroJob != null && row.id === heroJob.id}
            {@const qPos = queuedIdList.indexOf(row.id)}
            {@const canUp = queued && qPos > 0}
            {@const canDown = queued && qPos >= 0 && qPos < queuedIdList.length - 1}
            <li
              class="queue-row"
              class:active-row={isActiveJob}
              aria-label={`${i + 1}. ${gameTitle(row.appName)}, ${operationLabel[row.operation]}, ${stateLabel(row.state)}`}
            >
              <span class="q-pos mono">{i + 1}</span>
              <span class="q-name">
                {gameTitle(row.appName)}
                {#if isActiveJob}<span class="active-tag">active</span>{/if}
                {#if row.notBefore !== null && row.notBefore > Date.now()}<span class="sched-tag">Scheduled {formatDateTime(row.notBefore)}</span>{/if}
              </span>
              <span class="q-op">{operationLabel[row.operation]}</span>
              <span class="q-size mono">{formatBytes(row.totalBytes)}</span>
              <span class="q-state"><span class="badge b-{stateTone(row.state)}"><span class="d"></span>{stateLabel(row.state)}</span></span>
              <span class="q-progress">
                {#if row.percent !== null}
                  <span class="mini"><i style:width={`${Math.min(100, Math.max(0, row.percent))}%`}></i></span>
                  <span class="mono muted">{formatPercent(row.percent)}%</span>
                {:else}
                  <span class="muted">—</span>
                {/if}
              </span>
              <span class="q-actions">
                <div class="row-actions">
                  <button type="button" class="iconbtn" disabled={!canUp} aria-label={`Move ${gameTitle(row.appName)} up`} onclick={() => moveRow(i, -1)}>↑</button>
                  <button type="button" class="iconbtn" disabled={!canDown} aria-label={`Move ${gameTitle(row.appName)} down`} onclick={() => moveRow(i, 1)}>↓</button>
                  <button type="button" class="btn" disabled={!queued} aria-label={`Prioritize ${gameTitle(row.appName)}`} title="Run first" onclick={() => doTop(row.id)}>Top</button>
                  <button type="button" class="btn danger" disabled={!queued} aria-label={`Remove ${gameTitle(row.appName)} from queue`} onclick={() => doRemove(row.id)}>Remove</button>
                </div>
              </span>
            </li>
          {/each}
        </ol>
      </div>
      {#if edm.queuePaused}
        <p class="queue-note">Queue paused — waiting jobs will not start until resumed.</p>
      {/if}
    {:else}
      <div class="queue-empty">
        <span>Queue empty — add updates from the Library.</span>
        <button type="button" class="btn" onclick={() => (edm.tab = "Library")}>Open Library</button>
      </div>
    {/if}
  </section>
{/if}

<style>
  .unavailable .ua-problem {
    margin: 0 0 12px;
    color: var(--text);
    font-size: 13px;
  }
  .ua-paths {
    margin: 0;
    display: grid;
    gap: 6px;
  }
  .ua-paths > div {
    display: flex;
    gap: 12px;
    font-size: 11px;
  }
  .ua-paths dt {
    width: 80px;
    flex: none;
    color: var(--text-3);
    text-transform: uppercase;
    letter-spacing: 0.08em;
  }
  .ua-paths dd {
    margin: 0;
    color: var(--text-2);
    word-break: break-all;
  }
  .ua-hint {
    margin: 14px 0 0;
    font-size: 11px;
    color: var(--text-3);
  }
  .linkbtn {
    background: transparent;
    border: 0;
    padding: 0;
    color: var(--accent);
    text-decoration: underline;
  }

  .hero .rowA {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .job-title {
    font-size: 15px;
    font-weight: 600;
  }
  .job-meta {
    font-size: 11px;
    color: var(--text-3);
  }
  .hero-meta {
    margin-top: 6px;
    font-size: 11px;
    color: var(--text-3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .job-error {
    margin-top: 10px;
    padding: 8px 10px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-left: 2px solid var(--err);
    border-radius: var(--r-sm);
    font-size: 12px;
    color: var(--text);
    overflow-wrap: anywhere;
  }
  .pct-label {
    font-family: var(--sans);
    font-size: 13px;
    font-weight: 600;
    letter-spacing: 0.06em;
    color: var(--text-2);
  }
  .hero-actions {
    margin-left: auto;
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
  }
  .confirm {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--text-2);
  }

  .hero .rowB {
    display: flex;
    align-items: center;
    gap: 16px;
    margin-top: 12px;
  }
  .pct {
    font-size: 30px;
    line-height: 1;
    min-width: 120px;
  }
  .pct-unit {
    font-size: 16px;
    color: var(--text-3);
  }
  .bar {
    position: relative;
    flex: 1;
    height: 9px;
    background: var(--surface-3);
    border: 1px solid var(--border);
    border-radius: 2px;
    overflow: hidden;
  }
  .bar > i {
    display: block;
    height: 100%;
    transition: width 0.3s linear;
  }
  .bar > i.frozen {
    opacity: 0.7;
  }
  .bar > i.indet {
    animation: indet-slide 1.6s ease-in-out infinite alternate;
  }
  @keyframes indet-slide {
    from {
      transform: translateX(-100%);
    }
    to {
      transform: translateX(186%);
    }
  }
  .bytes {
    font-size: 12px;
    color: var(--text-2);
    white-space: nowrap;
  }

  .tiles {
    display: grid;
    grid-template-columns: repeat(5, 1fr);
    gap: 0;
    margin-top: 14px;
    border-top: 1px solid var(--border);
    padding-top: 12px;
  }
  .tile {
    padding: 0 12px;
    border-left: 1px solid var(--border);
  }
  .tile:first-child {
    padding-left: 0;
    border-left: 0;
  }
  .tile .lab {
    font-size: 10px;
    letter-spacing: 0.1em;
    color: var(--text-3);
    text-transform: uppercase;
  }
  .tile .val {
    font-family: var(--mono);
    font-variant-numeric: tabular-nums;
    font-size: 19px;
    margin-top: 3px;
  }
  .tile .val.sm {
    font-size: 15px;
  }
  .tile-cap {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 5px;
    min-height: 14px;
  }
  .cap-note {
    font-family: var(--mono);
    font-size: 9px;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  .idle-line {
    display: flex;
    align-items: center;
    gap: 16px;
    min-height: 24px;
    font-size: 12px;
  }

  .mid {
    display: grid;
    grid-template-columns: minmax(320px, 360px) 1fr;
    gap: 10px;
    align-items: stretch;
    margin-top: 10px;
  }
  .charts {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .queue-head-right {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .toggle-on {
    background: var(--accent);
    color: var(--accent-fg);
    border-color: var(--accent);
    font-weight: 600;
  }
  .toggle-on:hover:not(:disabled) {
    background: var(--accent);
  }
  .queue-list-wrap {
    overflow-x: auto;
  }
  .queue-panel {
    margin-top: 10px;
  }
  .queue-head,
  .queue-row {
    display: grid;
    grid-template-columns: 30px minmax(130px, 1fr) 84px 74px 132px 124px 232px;
    align-items: center;
    gap: 8px;
    min-width: 840px;
  }
  .queue-head {
    padding: 6px 8px;
    font-size: 10px;
    letter-spacing: 0.08em;
    color: var(--text-3);
    text-transform: uppercase;
    font-weight: 600;
    border-bottom: 1px solid var(--border);
  }
  .queue-list {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .queue-row {
    padding: 9px 8px;
    border-bottom: 1px solid var(--border);
    color: var(--text-2);
    font-size: 12px;
  }
  .queue-row:last-child {
    border-bottom: 0;
  }
  .queue-row:hover {
    background: var(--surface-2);
  }
  .queue-row.active-row {
    background: var(--surface-2);
  }
  .q-pos {
    color: var(--text-3);
    font-size: 11px;
  }
  .q-size {
    font-size: 11px;
    white-space: nowrap;
  }
  .q-progress {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 11px;
    white-space: nowrap;
  }
  .q-progress .mini {
    height: 5px;
    background: var(--surface-3);
    border-radius: 2px;
    width: 64px;
    overflow: hidden;
    flex: none;
  }
  .q-progress .mini i {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .q-name {
    color: var(--text);
    font-weight: 600;
  }
  .q-right {
    text-align: right;
  }
  .active-tag {
    margin-left: 8px;
    font-family: var(--mono);
    font-size: 9px;
    letter-spacing: 0.04em;
    color: var(--accent);
    text-transform: uppercase;
    font-weight: 400;
  }
  .sched-tag {
    margin-left: 8px;
    font-family: var(--mono);
    font-size: 10px;
    color: var(--info);
    white-space: nowrap;
    font-weight: 400;
  }
  .row-actions {
    display: flex;
    gap: 6px;
    justify-content: flex-end;
    flex-wrap: wrap;
  }
  .q-actions .btn {
    padding: 4px 8px;
    font-size: 11px;
  }
  .iconbtn {
    background: transparent;
    border: 1px solid var(--border);
    color: var(--text-2);
    border-radius: var(--r-sm);
    width: 24px;
    height: 22px;
    font-size: 11px;
    line-height: 1;
  }
  .iconbtn:hover:not(:disabled) {
    border-color: var(--border-strong);
    color: var(--text);
  }
  .iconbtn:disabled {
    opacity: 0.35;
    cursor: not-allowed;
  }
  .queue-note {
    margin: 12px 0 0;
    font-size: 11px;
    color: var(--info);
  }
  .queue-empty {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
    font-size: 12px;
    color: var(--text-3);
  }

  @media (max-width: 900px) {
    .mid {
      grid-template-columns: 1fr;
    }
    .tiles {
      grid-template-columns: repeat(3, 1fr);
      row-gap: 12px;
    }
    .tile:nth-child(4) {
      padding-left: 0;
      border-left: 0;
    }
  }
</style>
