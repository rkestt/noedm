# Downloads screen — UI spec (NoedM)

Throwaway static design prototype. Companion: `downloads-mockup.html`. No production wiring. Sources: PRODUCT.md §9/§10/FR-04/FR-05, ARCHITECTURE.md §6/§7. Dark-only desktop utility, 1000–1400 px.

## Direction
Compact native utility, not a website. Steam download-manager density. Neutral stepped surfaces, one restrained copper accent for live values. Depth from 1px borders, no shadows. Numerals tabular/mono.
Reject: gradients, oversized rounded cards, decorative icons, marketing hero, neon.

## Grid
```
┌ header: NoedM · Downloads|Library|History|Settings · engine chip · SAMPLE ┐
├ active job hero: title · phase badge · actions / big % · progress bar · bytes / metric tiles ┤
├ left: limiter ─────────────────────┬ right: network graph / disk write graph ┤
├ queue (one job, paused specimen) ──────────────────────────────────────────┤
└ footer status: engine · proxy · provenance legend · cadence · sample ──────┘
```
Content fills the window, 20px gutters; 8px gaps + 1px dividers. No floating cards.

## Components (one line each)
- `NavBar` — text tabs, active = accent underline; engine + sample chips on right.
- `JobCard` — hero: name, operation, phase badge, pause/cancel; big % + `role=progressbar` bar; bytes of total; metric tiles.
- `PhaseBadge` — small dot + label in a desaturated hue; text always carries the meaning.
- `ProgressBar` — determinate fill, indeterminate for preparing/analyzing, frozen when paused.
- `MetricTile` — label, value + unit, provenance caption; `UnavailableMetric` shows `— unavailable (reason)`, never 0.
- `RateControl` — slider + numeric input + Mbps secondary + note (below).
- `AreaChart` — inline SVG area, solid accent fill, 1px grid, 2 Hz step, no tween; network (measured) / disk write (approximate).
- `QueueRow` — position, name, operation, size, state badge, mini progress, actions.
- `FooterStatusBar` — engine/lock/proxy state, provenance legend, cadence.

## Limiter control (FR-05)
- One value `v` (MB/s decimal, 1e6 B/s): slider + number + Mbps text all bound; editing any updates the rest instantly.
- Slider log-tapered 0.05–1000 MB/s so 1–5 is reachable; number input is the precise entry.
- Mbps = `v × 8`, secondary text only, always labelled "Mbps (megabits per second)".
- Presets: Unlimited, 1, 5, 10, 25, 50; Unlimited disables slider + number.
- Debounce 300 ms, then live apply to the running job — no restart, no worker reduction. Caption: "Applies to all workers".
- Validation: min 0.05, max 1000; clamp on commit with an inline hint.
- Disabled when engine unavailable / config locked (reason shown inline).
- While paused: stays editable, persists, applies on resume (no traffic shaped while stopped).

## State badges
`IDLE` (empty, no bar) · `QUEUED` · `PREPARING`/`ANALYZING` (indeterminate) · `DOWNLOADING` (accent) · `PAUSING` · `PAUSED` (frozen, blue-grey) · `RECOVERING` · `PATCHING`/`VERIFYING` (reserved) · `COMPLETED` (green) · `FAILED`/`CANCELLED` (rust) · `ENGINE UNAVAILABLE` · `CONFIG LOCKED`. Backend is source of truth; UI never infers a state.

## Tokens
- Surfaces: `--bg #14171B`, `--surface #1B1F24`, `--surface-2 #22272E`, `--border #323941`.
- Text: `--text #E7ECF1`, `--text-2 #AEB7C2`, `--text-3 #8B95A0` (≥4.5:1).
- Accent (one): `--accent #C99A54` copper, `--accent-fg #14171B`; used for live values, progress fill, focus, slider, active nav.
- Status hues (small dots only): ok `#79A86B`, info `#6E93B8`, err `#C4655B`, neutral `#7A848F`.
- Type: system UI stack; numerals `ui-monospace`, tabular. Scale 11/12/13/15/20/30 px.
- Space: 4px base; radii ≤6px (progress 2px); 1px borders, no shadows.
- Motion: hover/focus 120ms, progress tied to 1s tick, graphs step at 2 Hz; none on load.

## Accessibility (5 bullets)
- Contrast: primary ≥7:1, secondary/muted ≥4.5:1, accent-on-surface ≥4.5:1; dots always paired with text.
- `role=progressbar` with aria-valuenow/valuetext; `aria-busy` when indeterminate.
- Live metrics `aria-live=off` at 2 Hz; one `role=status` announces state transitions only.
- Focus order = DOM order (nav → hero actions → limiter → queue → footer); 2px accent focus ring.
- `prefers-reduced-motion` disables all transitions; keys: `L` focus limiter, `[`/`]` step, `P` pause, `?` shortcuts.

## Verification
Static HTML only: no external assets, fonts or network; self-contained. No browser run per reduced scope.
