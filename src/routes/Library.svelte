<script lang="ts">
  import { onMount } from "svelte";
  import { edm, attempt, currentStartOptions } from "../lib/stores.svelte";
  import { startUpdate, startVerify, startRepair, startInstall, enqueueUpdate, checkUpdates, listGames, listOwned, type GameRow, type OwnedRow } from "../lib/api";
  import { formatBytes } from "../lib/format";
  import { operationLabel, updateStateLabel, updateStateTone } from "../lib/view";

  let query = $state("");
  let checking = $state(false);
  let owned = $state<OwnedRow[] | null>(null);
  let laterAt = $state<Record<string, string>>({});
  const filtered = $derived(
    edm.games.filter((g) => (g.title ?? g.appName).toLowerCase().includes(query.toLowerCase())),
  );
  const jobActiveNow = $derived.by(() => {
    const j = edm.job;
    return !!j && !["IDLE", "COMPLETED", "FAILED", "CANCELLED"].includes(j.state);
  });
  const queuedApps = $derived(new Set(edm.queue.map((q) => q.appName)));
  const ownedNotInstalled = $derived.by(() => {
    if (owned === null) return [];
    const installed = new Set(edm.games.map((g) => g.appName));
    return owned.filter((o) => !installed.has(o.appName));
  });
  const filteredOwned = $derived(
    ownedNotInstalled.filter((o) => (o.title ?? o.appName).toLowerCase().includes(query.toLowerCase())),
  );
  function installDisabled(appName: string): boolean {
    return jobActiveNow || queuedApps.has(appName);
  }

  async function doCheck(): Promise<void> {
    checking = true;
    try {
      await attempt(checkUpdates());
      await attempt(
        listGames().then((rows) => {
          edm.games = Array.isArray(rows) ? rows : [];
        }),
      );
      await loadOwned();
    } finally {
      checking = false;
    }
  }
  async function doUpdate(appName: string): Promise<void> {
    if (await attempt(startUpdate(appName, currentStartOptions()))) {
      edm.tab = "Downloads";
    }
  }
  function monogram(g: GameRow): string {
    const name = g.title ?? g.appName;
    return (
      name
        .split(/\s+/)
        .filter(Boolean)
        .slice(0, 2)
        .map((w) => w[0]!.toUpperCase())
        .join("") || "?"
    );
  }
  async function doVerify(appName: string): Promise<void> {
    if (await attempt(startVerify(appName, currentStartOptions()))) {
      edm.tab = "Downloads";
    }
  }
  async function doRepair(appName: string): Promise<void> {
    if (await attempt(startRepair(appName, currentStartOptions()))) {
      edm.tab = "Downloads";
    }
  }
  async function doQueue(appName: string): Promise<void> {
    if (await attempt(enqueueUpdate(appName, currentStartOptions()))) {
      edm.tab = "Downloads";
    }
  }
  async function loadOwned(): Promise<void> {
    await attempt(
      listOwned().then((rows) => {
        owned = Array.isArray(rows) ? rows : [];
      }),
    );
    owned ??= [];
  }
  async function doInstall(appName: string): Promise<void> {
    if (await attempt(startInstall(appName, currentStartOptions()))) {
      edm.tab = "Downloads";
    }
  }
  async function doQueueLater(appName: string): Promise<void> {
    const ms = Date.parse(laterAt[appName] ?? "");
    if (!Number.isFinite(ms)) return;
    if (await attempt(enqueueUpdate(appName, currentStartOptions(ms)))) {
      edm.tab = "Downloads";
    }
  }
  onMount(() => {
    void loadOwned();
  });
</script>

<div class="lib-stack">
<section class="panel">
  <div class="sec-head lib-head">
    <div><span class="sec-title">LIBRARY</span><span class="sec-sub"> · installed games</span></div>
    <div class="lib-tools">
      <div class="search-wrap">
        <input
          class="search"
          type="search"
          placeholder="Filter by name…"
          aria-label="Filter games by name"
          bind:value={query}
        />
        {#if query}
          <button type="button" class="search-x" aria-label="Clear filter" onclick={() => (query = "")}>✕</button>
        {/if}
      </div>
      <button type="button" class="btn" disabled={checking} aria-busy={checking} onclick={doCheck}>{checking ? "Checking…" : "Check for updates"}</button>
    </div>
  </div>

  {#if !edm.ready}
    <div aria-hidden="true">
      <div class="skel" style="height:14px;width:92%"></div>
      <div class="skel" style="height:14px;width:78%;margin-top:12px"></div>
      <div class="skel" style="height:14px;width:85%;margin-top:12px"></div>
    </div>
  {:else if filtered.length}
    <div class="tbl-wrap">
      <table>
        <thead>
          <tr>
            <th>Game</th><th>Installed</th><th>Latest</th><th>Status</th><th>Size</th><th>Tags</th><th>Install path</th><th class="right">Action</th>
          </tr>
        </thead>
        <tbody>
          {#each filtered as g (g.appName)}
            <tr>
              <td class="name">
                <div class="name-cell">
                  <span class="thumb-wrap">
                    <span class="thumb-ph" aria-hidden="true">{monogram(g)}</span>
                    {#if g.artworkUrl}
                      <img
                        class="thumb"
                        src={g.artworkUrl}
                        alt=""
                        loading="lazy"
                        referrerpolicy="no-referrer"
                        onerror={(e: Event) => ((e.currentTarget as HTMLImageElement).style.display = "none")}
                      />
                    {/if}
                  </span>
                  <span>{g.title ?? g.appName}<div class="mono appname">{g.appName}</div></span>
                </div>
              </td>
              <td class="mono ver" title={g.installedVersion ?? undefined}>{g.installedVersion ?? "—"}</td>
              <td class="mono ver" title={g.latestVersion ?? undefined}>{g.latestVersion ?? "—"}</td>
              <td><span class="badge b-{updateStateTone(g.updateState)}"><span class="d"></span>{updateStateLabel(g.updateState)}</span></td>
              <td class="mono">{formatBytes(g.installSizeBytes)}</td>
              <td class="mono">
                {#if g.installTags.length}
                  <span title={g.installTags.join(", ")}>{g.installTags.length}</span>
                {:else}
                  <span class="muted">—</span>
                {/if}
              </td>
              <td class="mono path" title={g.installPath ?? undefined}><span class="path-txt">{g.installPath ?? "—"}</span></td>
              <td class="right">
                {#if g.updateState === "available"}
                  <div class="row-actions">
                    <button type="button" class="btn primary" disabled={jobActiveNow} title={jobActiveNow ? "Finish the current job first" : undefined} onclick={() => doUpdate(g.appName)}>Update</button>
                    <button type="button" class="btn" aria-label={`Queue update for ${g.title ?? g.appName}`} onclick={() => doQueue(g.appName)}>Queue</button>
                  </div>
                  {#if jobActiveNow}<div class="job-note">finish current job first</div>{/if}
                  <div class="sched">
                    <input
                      type="datetime-local"
                      class="sched-input"
                      aria-label={`Schedule update for ${g.title ?? g.appName}`}
                      value={laterAt[g.appName] ?? ""}
                      oninput={(e: Event) => { laterAt[g.appName] = (e.currentTarget as HTMLInputElement).value; }}
                    />
                    <button
                      type="button"
                      class="btn"
                      disabled={!laterAt[g.appName]}
                      aria-label={`Queue update for ${g.title ?? g.appName} later`}
                      onclick={() => doQueueLater(g.appName)}
                    >Queue later</button>
                  </div>
                {:else if g.updateState === "upToDate"}
                  <div class="row-actions">
                    <button type="button" class="btn" disabled={jobActiveNow} title={jobActiveNow ? "Finish the current job first" : undefined} aria-label={`Verify ${g.title ?? g.appName}`} onclick={() => doVerify(g.appName)}>Verify</button>
                    <button type="button" class="btn" disabled={jobActiveNow} title={jobActiveNow ? "Finish the current job first" : undefined} aria-label={`Repair ${g.title ?? g.appName}`} onclick={() => doRepair(g.appName)}>Repair</button>
                  </div>
                  {#if jobActiveNow}<div class="job-note">finish current job first</div>{/if}
                {:else}
                  <span class="muted">—</span>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <p class="empty">
      {edm.games.length ? "No games match this filter." : "No games found. Run a check or verify the engine."}
    </p>
  {/if}
</section>

<section class="panel" aria-label="Owned games not installed">
  <div class="sec-head lib-head">
    <div><span class="sec-title">OWNED — NOT INSTALLED</span><span class="sec-sub">{owned === null ? "" : ` · ${filteredOwned.length}`}</span></div>
  </div>
  {#if owned === null}
    <div aria-hidden="true">
      <div class="skel" style="height:14px;width:70%"></div>
      <div class="skel" style="height:14px;width:55%;margin-top:12px"></div>
    </div>
  {:else if filteredOwned.length}
    <div class="tbl-wrap">
      <table class="owned-table">
        <thead>
          <tr><th>Game</th><th class="right">Action</th></tr>
        </thead>
        <tbody>
          {#each filteredOwned as o (o.appName)}
            <tr>
              <td class="name">{o.title ?? o.appName}<div class="mono appname">{o.appName}</div></td>
              <td class="right">
                <button
                  type="button"
                  class="btn primary"
                  disabled={installDisabled(o.appName)}
                  title={installDisabled(o.appName) ? (queuedApps.has(o.appName) ? "Already queued" : "Finish the current job first") : undefined}
                  aria-label={`Install ${o.title ?? o.appName}`}
                  onclick={() => doInstall(o.appName)}
                >Install</button>
                {#if installDisabled(o.appName)}<div class="job-note">{queuedApps.has(o.appName) ? "already queued" : "finish current job first"}</div>{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <p class="empty">{ownedNotInstalled.length ? "No owned games match this filter." : "No owned games waiting to install."}</p>
  {/if}
</section>
</div>

<style>
  .lib-stack {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .owned-table {
    min-width: 480px;
  }
  .sched {
    display: flex;
    gap: 6px;
    justify-content: flex-end;
    align-items: center;
    flex-wrap: wrap;
    margin-top: 6px;
  }
  .sched-input {
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 11px;
    font-family: inherit;
    padding: 5px 7px;
    width: 172px;
    max-width: 100%;
  }
  .lib-head {
    align-items: center;
  }
  .lib-tools {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .search-wrap {
    position: relative;
    display: inline-flex;
    align-items: center;
  }
  .search {
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 12px;
    padding: 6px 26px 6px 9px;
    width: 200px;
  }
  .search-x {
    position: absolute;
    right: 2px;
    background: transparent;
    border: 0;
    color: var(--text-3);
    font-size: 11px;
    line-height: 1;
    min-width: 26px;
    min-height: 26px;
    padding: 0;
  }
  .search-x:hover {
    color: var(--text);
  }
  .search::placeholder {
    color: var(--text-3);
  }
  .tbl-wrap {
    overflow-x: auto;
  }
  table {
    width: 100%;
    min-width: 980px;
    border-collapse: collapse;
    font-size: 12px;
  }
  .name-cell {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .thumb-wrap {
    position: relative;
    flex: none;
    width: 40px;
    height: 56px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
    background: var(--surface-2);
  }
  .thumb-ph {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    font-family: var(--mono);
    font-size: 13px;
    font-weight: 600;
    color: var(--text-3);
  }
  .thumb {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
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
  }
  td {
    padding: 9px 8px;
    border-bottom: 1px solid var(--border);
    color: var(--text-2);
  }
  tr:last-child td {
    border-bottom: 0;
  }
  tbody tr:hover {
    background: var(--surface-2);
  }
  td.name {
    color: var(--text);
    font-weight: 600;
  }
  .ver {
    white-space: nowrap;
  }
  .job-note {
    margin-top: 4px;
    font-size: 10px;
    color: var(--text-3);
    text-align: right;
  }
  .appname {
    font-size: 10px;
    color: var(--text-3);
    font-weight: 400;
  }
  .path {
    font-size: 11px;
    max-width: 280px;
  }
  .path-txt {
    display: block;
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
