<script lang="ts">
  import { onMount, tick } from "svelte";
  import { edm, init, attempt, type Tab } from "./lib/stores.svelte";
  import {
    onJobState,
    onJobMetrics,
    onQueue,
    onCloseRequested,
    closeHideToTray,
    closeQuitInterrupt,
    closeQuitCancel,
    type UnlistenFn,
  } from "./lib/api";
  import { operationLabel, stateLabel, stateTone } from "./lib/view";
  import Downloads from "./routes/Downloads.svelte";
  import Library from "./routes/Library.svelte";
  import History from "./routes/History.svelte";
  import Settings from "./routes/Settings.svelte";

  const tabs: Tab[] = ["Downloads", "Library", "History", "Settings"];
  const engineVersion = $derived(
    edm.engineLoading
      ? "detecting…"
      : (edm.engine?.version ?? (edm.engine?.ok ? "Engine ready" : "Engine unavailable")),
  );
  const engineOk = $derived(edm.engine?.ok === true);

  type CloseAction = "tray" | "interrupt" | "cancel";
  let closeBusy = $state<CloseAction | null>(null);
  let firstCloseBtn = $state<HTMLButtonElement | null>(null);
  let lastFocus: HTMLElement | null = null;
  let dialogWasOpen = false;

  const busyLabel = $derived(
    closeBusy === "tray"
      ? "Moving to tray…"
      : closeBusy === "interrupt"
        ? "Interrupting…"
        : closeBusy === "cancel"
          ? "Cancelling…"
          : "",
  );

  function closeGameTitle(appName: string): string {
    return edm.games.find((x) => x.appName === appName)?.title ?? appName;
  }
  function stayOpen(): void {
    if (closeBusy !== null) return;
    edm.dismissCloseRequest();
  }
  async function closeAct(kind: CloseAction): Promise<void> {
    if (closeBusy !== null) return;
    closeBusy = kind;
    const cmd =
      kind === "tray" ? closeHideToTray : kind === "interrupt" ? closeQuitInterrupt : closeQuitCancel;
    const ok = await attempt(cmd());
    closeBusy = null;
    // On success the window hides/exits via the backend; on failure the
    // dialog stays open and the banner explains why.
    if (ok) edm.dismissCloseRequest();
  }
  function trapTab(e: KeyboardEvent): void {
    if (e.key !== "Tab") return;
    const root = e.currentTarget as HTMLElement;
    const btns = [...root.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
    if (!btns.length) return;
    const first = btns[0];
    const last = btns[btns.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  }

  // Focus the first dialog button on open; return focus to the previously
  // focused element when it closes.
  $effect(() => {
    const open = edm.closeRequested !== null;
    if (open && !dialogWasOpen) {
      dialogWasOpen = true;
      lastFocus =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      void tick().then(() => firstCloseBtn?.focus());
    } else if (!open && dialogWasOpen) {
      dialogWasOpen = false;
      lastFocus?.focus();
      lastFocus = null;
    }
  });

  onMount(() => {
    const unsubs: UnlistenFn[] = [];
    void (async () => {
      const a = await onJobState((s) => edm.applyState(s));
      const b = await onJobMetrics((s) => edm.applyMetrics(s));
      const c = await onQueue((q) => edm.applyQueue(q));
      const d = await onCloseRequested((s) => edm.applyCloseRequested(s));
      unsubs.push(a, b, c, d);
      await init();
    })();
    return () => {
      for (const u of unsubs) u();
    };
  });
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key !== "Escape") return;
    if (edm.closeRequested !== null) stayOpen();
    else edm.dismiss();
  }}
/>

<div class="window">
  <header class="hdr">
    <div class="wordmark mono">NoedM<small>Not the original Epic download manager</small></div>
    <nav aria-label="Primary">
      {#each tabs as t (t)}
        <button
          type="button"
          class="nav-item"
          class:active={edm.tab === t}
          aria-current={edm.tab === t ? "page" : undefined}
          onclick={() => (edm.tab = t)}
        >{t}</button>
      {/each}
    </nav>
    <div class="hdr-right">
      <span class="chip" class:warn={!engineOk && !edm.engineLoading}>
        <i class="dot"></i>{engineVersion}
      </span>
    </div>
  </header>

  {#if edm.banner}
    <div class="banner" role="alert">
      <b class="banner-lab">Error</b><span>{edm.banner}</span>
      <button type="button" class="banner-x" aria-label="Dismiss error" onclick={() => edm.dismiss()}>✕</button>
    </div>
  {/if}

  <main class="content">
    {#if edm.tab === "Downloads"}
      <Downloads />
    {:else if edm.tab === "Library"}
      <Library />
    {:else if edm.tab === "History"}
      <History />
    {:else}
      <Settings />
    {/if}
  </main>

  <footer class="statusbar mono">
    <span><b>engine</b> {edm.engine?.ok ? "ok" : "unavailable"}</span>
    <span><b>cadence</b> 2 Hz · 60 s window</span>
    <span class="plegend" aria-label="Metric provenance legend">
      <span><i class="pd pd-measured"></i>measured</span>
      <span><i class="pd pd-engine"></i>engine reported</span>
      <span><i class="pd pd-approx"></i>approximate</span>
      <span><i class="pd pd-unavail"></i>unavailable + reason</span>
    </span>
    <span class="sr-only" role="status" aria-live="polite">{edm.announcement}</span>
  </footer>

  {#if edm.closeRequested}
    {@const j = edm.closeRequested}
    <div class="close-backdrop">
      <div
        class="close-dialog panel"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="close-title"
        aria-describedby="close-desc"
        tabindex="-1"
        onkeydown={trapTab}
      >
        <h2 id="close-title" class="close-title">Close while a download is active?</h2>
        <p id="close-desc" class="close-desc">
          <b>{closeGameTitle(j.appName)}</b> · {operationLabel[j.operation]} ·
          <span class="badge b-{stateTone(j.state)}"><span class="d"></span>{stateLabel(j.state)}</span>
        </p>
        <p class="close-note">
          Keeping the download in the tray continues in the background. Quitting interrupts it
          resumably, unless you cancel it — cancelled downloads do not resume.
        </p>
        <div class="close-actions">
          <button
            type="button"
            class="btn primary"
            bind:this={firstCloseBtn}
            disabled={closeBusy !== null}
            onclick={() => closeAct("tray")}
          >Keep downloading in tray</button>
          <button type="button" class="btn" disabled={closeBusy !== null} onclick={() => closeAct("interrupt")}>Interrupt &amp; quit</button>
          <button type="button" class="btn danger" disabled={closeBusy !== null} onclick={() => closeAct("cancel")}>Cancel &amp; quit</button>
          <button type="button" class="btn" disabled={closeBusy !== null} onclick={stayOpen}>Stay open</button>
        </div>
        {#if closeBusy !== null}
          <p class="close-busy mono" role="status">{busyLabel}</p>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .window {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg);
  }
  .hdr {
    display: flex;
    align-items: center;
    gap: 20px;
    flex: none;
    height: 46px;
    padding: 0 20px;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }
  .wordmark {
    font-weight: 700;
    font-size: 14px;
    letter-spacing: 0.14em;
    color: var(--text);
  }
  .wordmark small {
    display: block;
    font-family: var(--sans);
    font-size: 10px;
    font-weight: 400;
    letter-spacing: 0;
    color: var(--text-3);
  }
  nav {
    display: flex;
    gap: 2px;
    height: 100%;
  }
  .nav-item {
    padding: 0 12px;
    background: none;
    border: 0;
    border-bottom: 2px solid transparent;
    color: var(--text-2);
    font-size: 12px;
  }
  .nav-item {
    transition: color 0.12s ease, border-color 0.12s ease;
  }
  .nav-item:hover {
    color: var(--text);
  }
  .nav-item.active {
    color: var(--text);
    border-bottom-color: var(--accent);
    font-weight: 600;
  }
  .hdr-right {
    margin-left: auto;
    display: flex;
    gap: 10px;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 9px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    font-size: 11px;
    color: var(--text-2);
    white-space: nowrap;
  }
  .chip .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--ok);
  }
  .chip.warn .dot {
    background: var(--err);
  }
  .banner {
    display: flex;
    align-items: center;
    gap: 12px;
    flex: none;
    max-height: 120px;
    overflow-y: auto;
    padding: 8px 20px;
    background: var(--surface-2);
    border-bottom: 1px solid var(--err);
    color: var(--text);
    font-size: 12px;
  }
  .banner-lab {
    color: var(--err);
    font-weight: 600;
    flex: none;
  }
  .banner span {
    flex: 1;
  }
  .banner-x {
    background: transparent;
    border: 0;
    color: var(--text-2);
    font-size: 12px;
    line-height: 1;
    padding: 2px 6px;
    min-width: 28px;
    min-height: 28px;
    flex: none;
  }
  .banner-x:hover {
    color: var(--text);
  }
  .content {
    flex: 1;
    min-height: 0;
    overflow: auto;
    width: 100%;
    max-width: 1360px;
    margin-inline: auto;
    padding: 14px 20px 20px;
  }
  .statusbar {
    display: flex;
    align-items: center;
    gap: 18px;
    flex: none;
    margin-top: auto;
    height: 34px;
    padding: 0 20px;
    background: var(--surface);
    border-top: 1px solid var(--border);
    font-size: 10px;
    color: var(--text-3);
  }
  .statusbar b {
    color: var(--text-2);
    font-weight: 600;
  }
  .plegend {
    margin-left: auto;
    display: flex;
    gap: 12px;
    flex-wrap: wrap;
  }
  .plegend > span {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .pd {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    display: inline-block;
    flex: none;
  }
  .pd-measured {
    background: var(--accent);
  }
  .pd-engine {
    background: var(--info);
  }
  .pd-approx {
    background: transparent;
    border: 1.5px solid var(--text-2);
  }
  .pd-unavail {
    background: transparent;
    border: 1.5px solid var(--err);
  }
  .close-backdrop {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: grid;
    place-items: center;
    padding: 20px;
    background: rgba(10, 12, 15, 0.62);
  }
  :root[data-theme="light"] .close-backdrop {
    background: rgba(27, 32, 38, 0.45);
  }
  .close-dialog {
    width: min(460px, 100%);
    background: var(--surface);
    border: 1px solid var(--border-strong);
  }
  .close-dialog:focus {
    outline: none;
  }
  .close-title {
    margin: 0 0 8px;
    font-size: 15px;
    font-weight: 600;
    color: var(--text);
  }
  .close-desc {
    margin: 0 0 8px;
    font-size: 13px;
    color: var(--text-2);
  }
  .close-desc b {
    color: var(--text);
  }
  .close-note {
    margin: 0 0 14px;
    font-size: 12px;
    line-height: 1.5;
    color: var(--text-3);
  }
  .close-actions {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .close-actions .btn {
    width: 100%;
    padding: 8px 12px;
  }
  .close-busy {
    margin: 10px 0 0;
    font-size: 11px;
    color: var(--info);
  }
</style>
