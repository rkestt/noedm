<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { writeText } from "@tauri-apps/plugin-clipboard-manager";
  import { edm, attempt } from "../lib/stores.svelte";
  import { detectEngine, setBandwidth, setPrefs, setCloseBehavior, engineCapabilities, listCdns, exportDiagnostics, type CloseBehavior, type EngineCapabilities, type PrefsUpdate } from "../lib/api";
  import BandwidthControl from "../lib/BandwidthControl.svelte";

  let copied = $state(false);
  let workersText = $state(edm.maxWorkers === null ? "" : String(edm.maxWorkers));
  const jobActiveNow = $derived.by(() => {
    const j = edm.job;
    return !!j && !["IDLE", "COMPLETED", "FAILED", "CANCELLED"].includes(j.state);
  });

  async function reDetect(): Promise<void> {
    await attempt(detectEngine().then((s) => { edm.engine = s; }));
  }
  async function commitDefault(bytesPerSec: number | null): Promise<boolean> {
    // BandwidthControl already persisted the value via set_prefs; here we
    // only push it live to the engine when no job is running.
    if (!jobActiveNow) return attempt(setBandwidth(bytesPerSec));
    return true;
  }
  let workersTimer: ReturnType<typeof setTimeout> | null = null;
  function onWorkers(e: Event): void {
    workersText = (e.currentTarget as HTMLInputElement).value;
    const n = Number(workersText);
    edm.maxWorkers = workersText === "" || Number.isNaN(n) ? null : Math.max(1, Math.round(n));
    if (workersTimer) clearTimeout(workersTimer);
    workersTimer = setTimeout(() => {
      void attempt(setPrefs({ maxWorkers: edm.maxWorkers }));
    }, 300);
  }
  onDestroy(() => {
    if (workersTimer) clearTimeout(workersTimer);
    if (prefsTimer) clearTimeout(prefsTimer);
  });

  /* ===== Engine options (capability-gated prefs) ===== */
  let caps = $state<EngineCapabilities | null>(null);
  let cdns = $state<string[]>([]);
  let timeoutText = $state(edm.dlTimeoutSec === null ? "" : String(edm.dlTimeoutSec));
  let sharedText = $state(edm.maxSharedMemoryMib === null ? "" : String(edm.maxSharedMemoryMib));
  let tagsText = $state(edm.installTags.join("\n"));
  let installDirText = $state(edm.installDir ?? "");

  function supports(flag: string): boolean {
    return caps?.flags.includes(flag) ?? false;
  }
  function flagHint(flag: string): string {
    if (caps === null) return "Probing engine…";
    return supports(flag) ? "" : "Not supported by this engine version.";
  }

  let prefsTimer: ReturnType<typeof setTimeout> | null = null;
  let pendingPrefs: PrefsUpdate = {};
  function schedulePrefs(update: PrefsUpdate): void {
    // Coalesce rapid edits to different fields into one partial update.
    pendingPrefs = { ...pendingPrefs, ...update };
    if (prefsTimer) clearTimeout(prefsTimer);
    prefsTimer = setTimeout(() => {
      const merged = pendingPrefs;
      pendingPrefs = {};
      void attempt(setPrefs(merged).then((p) => edm.applyPrefs(p)));
    }, 300);
  }
  function parsePositiveInt(text: string): number | null {
    if (text.trim() === "") return null;
    const n = Number(text);
    return Number.isFinite(n) ? Math.max(1, Math.round(n)) : null;
  }
  function onCdn(e: Event): void {
    const v = (e.currentTarget as HTMLSelectElement).value;
    edm.preferredCdn = v === "" ? null : v;
    schedulePrefs({ preferredCdn: edm.preferredCdn });
  }
  function onTimeout(e: Event): void {
    timeoutText = (e.currentTarget as HTMLInputElement).value;
    edm.dlTimeoutSec = parsePositiveInt(timeoutText);
    schedulePrefs({ dlTimeoutSec: edm.dlTimeoutSec });
  }
  function onShared(e: Event): void {
    sharedText = (e.currentTarget as HTMLInputElement).value;
    edm.maxSharedMemoryMib = parsePositiveInt(sharedText);
    schedulePrefs({ maxSharedMemoryMib: edm.maxSharedMemoryMib });
  }
  function onSkipSdl(e: Event): void {
    edm.skipSdl = (e.currentTarget as HTMLInputElement).checked;
    schedulePrefs({ skipSdl: edm.skipSdl });
  }
  function onTags(e: Event): void {
    tagsText = (e.currentTarget as HTMLTextAreaElement).value;
    edm.installTags = tagsText
      .split(/[\n,]+/)
      .map((t) => t.trim())
      .filter(Boolean);
    schedulePrefs({ installTags: [...edm.installTags] });
  }
  function onInstallDir(e: Event): void {
    installDirText = (e.currentTarget as HTMLInputElement).value;
    const v = installDirText.trim();
    edm.installDir = v === "" ? null : v;
    schedulePrefs({ installDir: edm.installDir });
  }

  onMount(() => {
    void attempt(engineCapabilities().then((c) => { caps = c; }));
    void attempt(listCdns().then((list) => { cdns = Array.isArray(list) ? list : []; }));
  });
  async function onCloseBehavior(e: Event): Promise<void> {
    const sel = e.currentTarget as HTMLSelectElement;
    const prev = edm.closeBehavior;
    const next = sel.value as CloseBehavior;
    edm.closeBehavior = next;
    const ok = await attempt(
      setCloseBehavior(next).then((token) => {
        edm.closeBehavior = token as CloseBehavior;
      }),
    );
    if (!ok) {
      edm.closeBehavior = prev;
      sel.value = prev;
    }
  }
  // `export_diagnostics` already returns a redacted report (token-like values
  // stripped in the backend). Keep it off the DOM and out of the console —
  // only ever hand it to the clipboard.
  async function copyDiagnostics(): Promise<void> {
    const ok = await attempt(
      exportDiagnostics().then((text) => writeText(text)),
    );
    copied = ok;
    if (ok) setTimeout(() => (copied = false), 2000);
  }
</script>

<div class="settings-grid">
  <section class="panel">
    <div class="sec-head"><span class="sec-title">ENGINE</span><span class="sec-sub">read-only from detection</span></div>
    <dl class="kv mono">
      <div><dt>Binary</dt><dd>{edm.engine?.binary ?? "—"}</dd></div>
      <div><dt>Version</dt><dd>{edm.engine?.version ?? "—"}</dd></div>
      <div><dt>Config dir</dt><dd>{edm.engine?.configDir ?? "—"}</dd></div>
      <div><dt>Status</dt><dd>{edm.engine?.ok ? "OK" : (edm.engine?.problem ?? "Unavailable")}</dd></div>
    </dl>
    <button type="button" class="btn" onclick={reDetect}>Re-detect engine</button>
  </section>

  <section class="panel">
    <div class="sec-head">
      <span class="sec-title">ENGINE OPTIONS</span><span class="sec-sub">{caps === null ? "probing engine…" : caps.version ? `engine ${caps.version}` : "version unknown"}</span>
    </div>

    <div class="setting-block">
      <label class="setting-label" for="prefCdn">Preferred CDN</label>
      <select
        id="prefCdn"
        class="sel-input"
        value={edm.preferredCdn ?? ""}
        disabled={!supports("--preferred-cdn")}
        onchange={onCdn}
      >
        <option value="">Automatic</option>
        {#if edm.preferredCdn !== null && !cdns.includes(edm.preferredCdn)}
          <option value={edm.preferredCdn}>{edm.preferredCdn}</option>
        {/if}
        {#each cdns as c (c)}
          <option value={c}>{c}</option>
        {/each}
      </select>
      <p class="setting-help">{supports("--preferred-cdn") ? (cdns.length ? "Leave on Automatic for the engine default." : "No CDN hosts detected in the engine config.") : flagHint("--preferred-cdn")}</p>
    </div>

    <div class="setting-block">
      <label class="setting-label" for="dlTimeout">Download timeout</label>
      <input
        id="dlTimeout"
        class="num-input mono"
        type="number"
        min="1"
        step="1"
        inputmode="numeric"
        placeholder="default"
        value={timeoutText}
        disabled={!supports("--dl-timeout")}
        oninput={onTimeout}
      />
      <p class="setting-help">{supports("--dl-timeout") ? "Seconds. Blank = engine default." : flagHint("--dl-timeout")}</p>
    </div>

    <div class="setting-block">
      <label class="setting-label" for="sharedMem">Max shared memory</label>
      <input
        id="sharedMem"
        class="num-input mono"
        type="number"
        min="1"
        step="1"
        inputmode="numeric"
        placeholder="default"
        value={sharedText}
        disabled={!supports("--max-shared-memory")}
        oninput={onShared}
      />
      <p class="setting-help">{supports("--max-shared-memory") ? "MiB. Blank = engine default." : flagHint("--max-shared-memory")}</p>
    </div>

    <div class="setting-block">
      <label class="field toggle-lab" for="skipSdl">
        <input
          id="skipSdl"
          type="checkbox"
          checked={edm.skipSdl}
          disabled={!supports("--skip-sdl")}
          onchange={onSkipSdl}
        />
        Skip SDL (selective download)
      </label>
      <p class="setting-help">{supports("--skip-sdl") ? "When off, the engine asks which optional content to install; the tags below select it." : flagHint("--skip-sdl")}</p>
      {#if !edm.skipSdl}
        <label class="setting-label tags-label" for="installTags">Install tags</label>
        <textarea
          id="installTags"
          class="tags-input mono"
          rows="3"
          placeholder={"One tag per line, or comma separated"}
          value={tagsText}
          disabled={!supports("--install-tag")}
          oninput={onTags}
        ></textarea>
        <p class="setting-help">{supports("--install-tag") ? "At least one tag is required when SDL is not skipped." : flagHint("--install-tag")}</p>
      {/if}
    </div>

    <div class="setting-block">
      <label class="setting-label" for="installDir">Install directory</label>
      <input
        id="installDir"
        class="text-input mono"
        type="text"
        placeholder="Legendary default"
        value={installDirText}
        disabled={!supports("--base-path")}
        oninput={onInstallDir}
      />
      <p class="setting-help">{supports("--base-path") ? "Base path for new installs. Blank = Legendary default." : flagHint("--base-path")}</p>
    </div>
  </section>

  <section class="panel">
    <div class="sec-head"><span class="sec-title">DEFAULTS</span></div>
    <div class="setting-block">
      <p class="setting-label">Default bandwidth</p>
      <p class="setting-help">Global limit, saved locally. Pushed to the engine only when no job is running.</p>
      <BandwidthControl
        onCommit={commitDefault}
        disabled={!edm.engine?.ok}
        appliedText="Default saved"
        noteText="Saved locally as the default for new jobs. Pushed to the engine only when no job is running; change the running job's limit from Downloads."
        idPrefix="set"
      />
    </div>
    <div class="setting-block">
      <label class="field" for="workers">Max workers</label>
      <input
        id="workers"
        class="num-input mono"
        type="number"
        min="1"
        step="1"
        inputmode="numeric"
        value={workersText}
        oninput={onWorkers}
      />
      <p class="setting-help">Blank = engine default. Minimum 1. Used when starting updates.</p>
    </div>
    <div class="setting-block">
      <label class="setting-label" for="closeBehavior">When closing with an active download</label>
      <select
        id="closeBehavior"
        class="sel-input"
        value={edm.closeBehavior}
        onchange={onCloseBehavior}
      >
        <option value="ask">Ask every time</option>
        <option value="tray">Minimize to tray</option>
        <option value="quit">Quit and interrupt</option>
      </select>
      <p class="setting-help">Quitting interrupts resumably unless cancelled. Minimizing to tray keeps the download running in the background.</p>
    </div>
  </section>

  <section class="panel">
    <div class="sec-head"><span class="sec-title">DIAGNOSTICS</span></div>
    <p class="setting-help">Copy a redacted diagnostics bundle for bug reports.</p>
    <button type="button" class="btn" onclick={copyDiagnostics}>{copied ? "Copied" : "Copy diagnostics"}</button>
    {#if copied}<span class="ok-note">Copied to clipboard.</span>{/if}
  </section>
</div>

<style>
  .settings-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(320px, 1fr));
    gap: 10px;
    align-items: start;
  }
  .kv {
    margin: 0 0 14px;
    display: grid;
    gap: 8px;
  }
  .kv > div {
    display: flex;
    gap: 12px;
    font-size: 11px;
  }
  .kv dt {
    width: 76px;
    flex: none;
    color: var(--text-3);
    text-transform: uppercase;
    letter-spacing: 0.08em;
    font-family: var(--sans);
  }
  .kv dd {
    margin: 0;
    color: var(--text-2);
    word-break: break-all;
  }
  .setting-block {
    padding: 12px 0;
    border-top: 1px solid var(--border);
  }
  .setting-label {
    margin: 0 0 2px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text);
  }
  .setting-help {
    margin: 0 0 4px;
    font-size: 11px;
    color: var(--text-3);
  }
  .num-input {
    margin-top: 6px;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 13px;
    padding: 6px 9px;
    width: 100px;
  }
  .sel-input {
    margin-top: 6px;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 13px;
    font-family: inherit;
    padding: 6px 9px;
    width: 220px;
    max-width: 100%;
  }
  .text-input {
    margin-top: 6px;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 13px;
    padding: 6px 9px;
    width: 280px;
    max-width: 100%;
  }
  .text-input::placeholder {
    color: var(--text-3);
  }
  .toggle-lab {
    gap: 8px;
    font-size: 12px;
    color: var(--text);
    cursor: pointer;
  }
  .toggle-lab input {
    accent-color: var(--accent);
    width: 15px;
    height: 15px;
    margin: 0;
  }
  .tags-label {
    margin-top: 10px;
  }
  .tags-input {
    margin-top: 6px;
    background: var(--surface-2);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-sm);
    color: var(--text);
    font-size: 12px;
    padding: 6px 9px;
    width: 100%;
    box-sizing: border-box;
    resize: vertical;
  }
  .tags-input::placeholder {
    color: var(--text-3);
  }
  .ok-note {
    margin-left: 10px;
    font-size: 11px;
    color: var(--ok);
  }
</style>
