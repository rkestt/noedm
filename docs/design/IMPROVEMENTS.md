# UI/Graphics improvements — audit vs UI.md + mockup (2026-12-10)

Scope: static read of `UI.md`, `downloads-mockup.html`, `PRODUCT.md §9/§13`, all `src/**/*.svelte`, `tokens.css`, `tauri.conf.json`, icon files; plus pre-existing screenshots in `/tmp/opencode/edm-*.png` (same day, Fortnite update run). App not launched for this audit (no process running at audit time; no new screenshot taken). `pnpm check` not run. Efforts: S ≈ hours, M ≈ 1–2 days, L ≈ multi-day / needs backend.

## 1. Audit — current vs spec/mockup

### Layout, hierarchy, spacing
- Faithful overall: header 46px, hero, limiter+charts mid-grid, queue, footer; tokens mirror mockup (`tokens.css:5–22`). Panels/borders/no-shadow per spec.
- **0px gap mid→queue**: `.mid{margin-top:10px}` (`Downloads.svelte:479`) but queue panel has no margin and `.content` is not flex (`App.svelte:182–189`); mockup `gap:10px` between all sections. Two bordered panels touch and read as one.
- `.content{max-width:1360px}` with no auto margins (`App.svelte:187`): left-aligned void on >1360px windows. Whole-page scroll, no styled scrollbar/shadow cue (`App.svelte:185`).
- Hero collapses when idle: one muted line (~52px) vs ~190px active (`Downloads.svelte:230–236`) — limiter/charts jump up on job end/start. Terminal hero keeps same footprint with irrelevant live tiles.
- Breakpoint at 1080px stacks mid-grid (`Downloads.svelte:588–591`); `minWidth:980` (`tauri.conf.json:19`) therefore always renders stacked at minimum size: full-width ~900px log slider (imprecise thumb travel), charts full-width, queue below fold at 980×640. Abrupt teleport 1079↔1081px.

### Hero, progress semantics
- Tiles regressed vs mockup/FR-04: mockup 6 tiles (current, avg, peak, ETA, workers, disk-read-unavailable); app 5 (`Downloads.svelte:202–228`) — **avg and peak speed gone** (PRODUCT §9/FR-04 require them). "Active tasks" + "Workers" tiles duplicate one concept; captions literally repeat the label (`tasks`/`workers`, lines 221/226). ETA/Tasks/Workers provenance is hardcoded muted text, not `ProvenanceTag`; ETA `—` when null carries no reason (line 215).
- Indeterminate states render a **static 35% bar** (`Downloads.svelte:45–49`): visually a determinate 35% progress, violating UI.md "indeterminate for preparing/analyzing". No stripes/motion/label ("Preparing…"). Percent `—` at 30px when null (lines 184–185) reads as breakage. `— of —` bytes line (line 199) loses mockup's `~` uncertainty on totals.
- Completed hero still shows current-speed tiles; screenshot `edm-done-crop.png` shows `DISK WRITE 0 B/s · APPROXIMATE` after finish — a fabricated-looking live zero (`view.ts:92–99` only dashes null/unavailable). Failed jobs: error is 11px inline text inside the wrapping title row (line 159); no dedicated error row, no Retry action. Cancel-confirm expands inline and shifts the row (lines 172–175).
- `versionMeta` prints raw `++Fortnite+Release-44.00-CL-…` strings in the title row (screenshot): long, wraps, pushes badge/actions; no truncation/tooltip/second line.

### Charts (Sparkline)
- Autoscale jumps every sample: `max = niceCeilBytes(max observed)` (`Sparkline.svelte:27`) rescales history; min scale 1 MB/s (`format.ts:52`) squashes sub-MB speeds to the baseline. Mockup had a fixed, footnoted scale.
- **Nulls drawn as zero**: `y(v ?? 0)` (line 30) — dropouts look like stalls; empty state draws a bottom line + live dot + `no telemetry yet` (lines 71–76; visible in `edm-final-center.png` as an apparent flat zero). Violates "never fabricate" visually.
- `preserveAspectRatio="none"` (line 64) with fixed `height:96px`: stroke and SVG axis text distort with container width. Only axis label is top-left inside plot (line 74), overlapping peaks; no mid/bottom ticks.
- No limiter reference: current speed vs cap must be cross-read from the limiter panel. No hover inspect, no peak/avg line, no paused/finished freeze cue. Network and disk lines are both copper (disk only dimmer fill, lines 129–134); the 9px provenance dot is the only differentiator. Window is 60s (foot, line 81) vs mockup 5 min.

### Limiter (BandwidthControl)
- Scale labels `0.05 1 5 10 25 50 1000` are `space-between` (lines 215–217), not positioned at their log coordinates — labels misalign with thumb positions (inherited mockup flaw).
- Unlimited parks the disabled slider at position 0 = 0.05 MB/s (lines 63, 209): reads as "minimum limit", not "no cap".
- **Invisible focus**: number input `outline:none` (`BandwidthControl.svelte:347`) and `.num-box` has no `:focus-within` ring (lines 330–337). Precise-entry field loses keyboard place. Same flaw in mockup.
- Native range styling only (`accent-color`, lines 306–312): thumb/track appearance varies by WebKitGTK; no custom track fill control.
- Status line stays green "Applied…" forever (lines 75, 388–402) — stale success reads as live state. Two stacked live regions (status + hint, lines 261–264) double-announce.
- Note stack: explainer + paused note (+ disabled note) stack up to 3 boxes (lines 266–275). In Settings the shared copy "apply live to the running job" is false — `commitDefault` deliberately does not push while a job runs (`Settings.svelte:19–23`).
- Keyboard: custom arrows/Home/End/PageUp exist (lines 134–174) but are undocumented in UI; spec shortcuts `L [ ] P ?` (UI.md) absent — only `Escape` is bound (`App.svelte:32`, `Downloads.svelte:132`).

### Queue, Library, Settings
- Queue vs mockup table: no `#` position, no size, no mini progress/% (`Downloads.svelte:267–299`). Instead raw DB `priority` (API notes it is "0 for IDLE", commonly equal — `api.ts:122`), which reads as meaningless zeros. Four text/icon actions per row in a fixed 236px column, `min-width:720px` wrapper (lines 498–502); 24×22px icon buttons (lines 559–568). No drag reorder. Active job appears both in hero and queue (lines 277, 287) — mockup queue is upcoming-only. Empty queue is plain text, no CTA to Library (line 308).
- Library: `artworkUrl` exists in DTO (`api.ts:22`) and is used nowhere — no artwork/thumbs in Library, hero, or queue (PRODUCT §9 wants cover art). Install path `word-break:break-all; max-width:280px` (`Library.svelte:147–151`) gives uneven tall rows; Installed/Latest duplicate long version strings as separate columns. Disabled `Update` while a job runs (line 72) has no reason shown. No loading/busy state on "Check for updates" (line 49), no result count, search has no clear button.
- Settings: only Engine/Defaults/Diagnostics vs PRODUCT §9 sections (General/Download/Bandwidth/Engine/Integrations/Storage/Advanced). Workers input has no range hint/validation styling (`Settings.svelte:62–74`). Copy-diagnostics feedback is a transient inline note; button label never changes (lines 80–81).

### States, empty/error, footer, type/color
- **Cold-start flash**: `engineOk=false` while `engineLoading` (null engine) selects the ENGINE UNAVAILABLE panel (`Downloads.svelte:18,134–138`) until detection returns — every launch flashes an error state. Library similarly flashes "No games found" (`Library.svelte:86`) before init completes. No skeletons anywhere.
- Engine-unavailable panel replaces limiter/queue/charts entirely (lines 134–149): engine death mid-job hides queue/actions. No in-panel retry (link to Settings only).
- Banner: raw backend string, `JSON.stringify` fallback can dump JSON (`stores.svelte.ts:33–45`); bar grows pushing content, ✕ target ~24px, no "Error:" label/icon/retry slot (`App.svelte:55–60,157–178`).
- Footer stripped vs mockup: only `engine ok/unavailable` + cadence (`App.svelte:72–76`). No provenance legend anywhere (dots in tiles/charts unexplained except hover tooltip), no proxy/config-lock/version. The legend is cheap and mockup already designed it.
- Contrast measured: `--err #C4655B` on `--surface-2` = **3.83:1** — fails 4.5:1 for the small badge/danger/hint text that uses it (`tokens.css:20,199–205`). `--info` 4.67:1 borderline. Text-3/accent pass (5.4–7.4:1).
- Microtype floor: 9px scale labels, chart foot, tile captions, provenance caps (`tokens.css:257–263`, `Sparkline.svelte:115–121`) — primary provenance meaning at the smallest size in the app.
- Provenance dot is a 9×9px button (`tokens.css:233–242`); popover is fixed `left:0; width:240px` with no edge flip/clamp (`tokens.css:264–286`) — chart-head dots near right edge will overflow/clip. Compact chart dots show no label at all (`Sparkline.svelte:60`).
- Motion: almost none implemented — no transitions on buttons/nav/presets/rows (only prov-pop, `tokens.css:280`) despite spec's 120ms; no `:active` pressed states; no row hover in Library/queue. `prefers-reduced-motion` global kill exists (`tokens.css:296–303`) but there is nothing to animate yet. Focus ring 2px accent is good (`tokens.css:94–97`) except the limiter input above.
- Light theme tokens exist (`tokens.css:33–53`) but are dead: `index.html:2` hardcodes `data-theme="dark"`, Tauri `theme:"Dark"`, no switch in Settings.

### Window chrome, sizing, icon
- `center:true`, 1200×800, no clamp, no window-state plugin (deps: only `tauri-api` + clipboard, `package.json:21–24`; no `set_position`/monitor code in `src-tauri`). Existing screenshots (`edm-final-center.png`, `edm-done-crop.png`, `edm-now-crop.png`) show the window opening **partially off-screen left** on multi-monitor: wordmark, hero title/percent, row actions clipped. Known issue confirmed visually.
- Icon is a placeholder: `src-tauri/icons/icon.png` (512², 1.8 KB) is a solid copper square on near-black — no glyph, illegible at 32px, blends with dark docks. Header wordmark is text-only (`App.svelte:36`); no in-app mark tying to the icon. Native decorations only; no tray/close-while-downloading warning (PRODUCT FR-09, §13).

## 2. Prioritized improvements (graphics first)

### P0
1. **Window placement clamp + persist** — Evidence: `tauri.conf.json:17–22`, screenshots above. Change: on startup clamp window into current monitor work area (Rust: monitor geometry, offset-aware incl. negative-origin monitors), add `tauri-plugin-window-state` for pos/size; keep `center` fallback only when clamped position is valid. Effect: window never opens clipped; multi-monitor launches sane. Effort: M.
2. **Real app icon + header mark** — Evidence: icon.png viewed (copper square); `App.svelte:36` text-only wordmark. Change: simple geometric mark (down-arrow into tray / bold "E" bars) legible at 16px, copper on dark; reuse as small glyph left of NoedM wordmark; regenerate all sizes. Effect: identifiable in dock/taskbar/alt-tab. Effort: M (design) / S (regen).
3. **Sparkline truthfulness pass** — Evidence: `Sparkline.svelte:27–36,64,73–76`. Change: break path at nulls (no zero dips); empty state = no line/dot, dashed baseline only; scale locked per job (peak-so-far with step-up only, or limit-derived steps) with hysteresis; render at measured container aspect (`vector-effect="non-scaling-stroke"`, axis labels as HTML overlays not stretched SVG text). Effect: charts stop lying and stop morphing scale. Effort: M.
4. **Cap line on network chart** — Evidence: `Sparkline.svelte` has no limit input; limiter state global in `stores.svelte.ts:60`. Change: dashed copper cap line + `1.89 / 4.0 MB/s cap` head readout when limited; subtle hatch above cap. Effect: limiter effect visible where users actually look. Effort: S–M.
5. **Progress semantics visuals** — Evidence: `Downloads.svelte:45–49,184–199`. Change: indeterminate = moving segment/stripes + label text ("Preparing…") instead of fake 35%; paused = hatched/frozen fill; terminal = current-speed tiles show `— · finished`; percent-null shows label not giant `—`. Respect reduced-motion. Effect: bar state readable at a glance, no fake precision. Effort: S.
6. **Cold-start loading state** — Evidence: `Downloads.svelte:18,134`; `Library.svelte:85–87`. Change: while `engineLoading`/initial init, render neutral skeleton panels (no ENGINE UNAVAILABLE, no "No games found"). Effect: removes error flash on every launch. Effort: S.
7. **Limiter focus ring + tick alignment** — Evidence: `BandwidthControl.svelte:347,215–217`. Change: `.num-box:focus-within` accent ring; position scale labels at true log % (absolute, clamped at edges); unlimited end-stop at right labelled `∞`. Effect: keyboard place visible; scale stops misleading. Effort: S.
8. **Error-red contrast** — Evidence: measured 3.83:1 (`tokens.css:20`). Change: lighten `--err` text variant for dark (keep dot hue) to ≥4.5:1 on `--surface-2`; apply to badges/danger/hints/error text. Effect: failed states legible. Effort: S.

### P1
9. **Restore avg/peak tiles; unify provenance** — Evidence: `Downloads.svelte:202–228`; no avg/peak fields in `api.ts:32–53` (backend or labelled 60s-derived needed — do not fake job-lifetime avg from 60s buffer). Merge tasks/workers into one tile; every tile gets `ProvenanceTag` + reason text when unavailable. Effort: M (L if backend fields).
10. **Queue row redesign** — Evidence: `Downloads.svelte:267–299,492–568`. Change: `#` position (not DB priority), size, mini-bar+`%` when known, drag handle + existing ↑/↓ keyboard path, collapse actions (↑↓ icons, `✕` remove, "Top" instead of Prioritize+repeat ↑), separate "Now" (hero) from upcoming queue, empty state with Library button. Effect: queue scans like mockup; fewer tab stops. Effort: M.
11. **Hero meta/error layout** — Evidence: screenshots + `Downloads.svelte:156–159`. Change: title row = title + badge + actions; version `a → b` on its own muted second line with ellipsis+`title`; job error in a dedicated full-width row under rowA with retry where applicable. Effect: long CL strings stop breaking the hero. Effort: S.
12. **Library visual identity** — Evidence: `Library.svelte:53–83,147–151`; unused `artworkUrl`. Change: 40×56 cover thumb (or monogram fallback tile) per row; combine Installed/Latest into one `a → b` column; path truncated ellipsis + `title`; row hover; disabled-Update reason text/tooltip. Effect: rows distinguishable; table fits 980px without tall wrapped paths. Effort: M.
13. **Footer provenance legend + state** — Evidence: `App.svelte:72–76` vs mockup footer. Change: restore legend (measured/engine/approx/unavailable) right-aligned; add engine version + proxy/lock line when available. Effect: dots explained without hover. Effort: S.
14. **Empty states with CTAs; idle hero** — Evidence: `Downloads.svelte:230–236,308`; `Library.svelte:85–87`. Change: idle hero shows last completed job summary or "Go to Library" CTA; keep panel footprints stable to avoid jump; queue-empty gets Library button. Effort: S.
15. **Limiter copy/state honesty** — Evidence: `BandwidthControl.svelte:266–275`; `Settings.svelte:19–23,59`. Change: note text per instance (`live` vs `default`); collapse explainer to one line + muted sub-line; fade "Applied" after ~4s; single live region. Effect: settings copy stops contradicting behavior. Effort: S.
16. **Banner treatment** — Evidence: `App.svelte:55–60,157–178`. Change: `Error` label + icon, max-height with internal scroll, optional Retry slot, 28px+ close target. Effect: long backend errors stop reflowing the page. Effort: S.
17. **Interaction polish system** — Evidence: `tokens.css:98–154` (no transitions/active), `Downloads.svelte:517–576` (no row hover). Change: 120ms transitions on buttons/nav/presets/rows; `:active` pressed; row hover `surface-2`; prov-pop 24px hit area + flip/clamp near edges. Effect: spec'd 120ms motion; provenance readable by keyboard/hover. Effort: M.
18. **980px density** — Evidence: `Downloads.svelte:474–502,588–600`; tiles `nth-child(4)` hack misfits 5 tiles. Change: keep mid 2-col down to 980 (limiter 320 + chart rest fits); tiles via `repeat(auto-fit,minmax(150px,1fr))`; queue min-width ≤ panel at 980. Effect: primary metrics above fold at minimum window; no breakpoint teleport. Effort: S.
19. **Microtype floor** — Evidence: 9px labels above. Change: chart foot/scale/tile-cap/prov-cap to 10–11px. Effect: provenance/footnotes legible at 100% scaling. Effort: S.

### P2
20. **History tab** — Evidence: absent in `App.svelte:9` vs PRODUCT §9/UI.md nav. Change: History route listing finished jobs (needs backend history API) or explicitly de-scope in UI.md. Effort: L.
21. **Light theme toggle** — Evidence: dead tokens `tokens.css:33–53`, hardcoded dark `index.html:2`/`tauri.conf.json:23`. Change: Settings toggle (System/Dark/Light), verify chart/badge hierarchy in light. Effort: M.
22. **Chart range + hover inspect** — Evidence: fixed 60s (`Sparkline.svelte:81–82`), capacity 120 (`stores.svelte.ts:63`). Change: 60s/5min toggle (raise retention), hover crosshair with value+time, avg line. Effort: M–L.
23. **Keyboard shortcuts** — Evidence: UI.md spec vs only Escape bound. Change: `L` focus limiter, `[`/`]` step, `P` pause/resume, `?` shortcut overlay. Effort: S–M.
24. **Window chrome / tray / close guard** — Evidence: FR-09; no close handling in frontend, no tray dep. Change: tray icon with progress, close-during-download confirm dialog. Effort: L.
25. **Settings completeness** — Evidence: `Settings.svelte` 3 panels vs PRODUCT §9 list. Change: add missing sections as real controls or marked placeholders; workers range hint/validation colour. Effort: M–L.
26. **Scrollbars + wide-window centering** — Evidence: `App.svelte:182–189`. Change: `margin-inline:auto` centering >1360px; thin styled scrollbar for content region. Effort: S.

## 3. Quick wins — top 5 this week

1. Fix 0px mid→queue gap (one `margin-top` on queue panel) + `margin-inline:auto` content centering. (S)
2. Cold-start skeleton instead of ENGINE UNAVAILABLE / "No games found" flash. (S)
3. Limiter: `:focus-within` ring on `.num-box`, log-aligned scale labels, `∞` end-stop for Unlimited. (S)
4. Indeterminate progress visual (stripes/moving segment + label) replacing fake static 35%. (S)
5. Footer provenance legend restored from mockup + `--err` text colour raised to ≥4.5:1. (S)

## Not verified (app not launched)

- Exact scroll/fold behaviour at 980×640 and native slider thumb/track rendering per WebKitGTK version (screenshots are clipped/off-screen, so hero-left values in captures unreadable).
- Prov-popover clipping at right edge, paused chart shape (zero vs flatline), and queue-with-active-job duplication at runtime — inferred from code, not observed live.
- Whether `artworkUrl` is ever non-null from the backend; light-theme appearance/contrast (tokens exist, theme unreachable).
- Root cause of off-screen placement (Tauri `center` vs compositor multi-monitor handling on Wayland) — clamp/persist in P0-1 must be tested on the actual multi-monitor setup.
