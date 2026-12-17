# GUI Revision — Design

> **Historical document:** Completed in PR #1 (`gui-revision`, 2026-12-15) and superseded by Phases 1–5 (`v0.3.0`–`v0.5.0`). Retained for design history.

Date: 2026-12-15
Scope: `crates/tlstack-gui` only. No change to `tlstack-core` or the CLI.
Reference mockup: `.superpowers/brainstorm/1746-1797364697/content/accordion-v3.html` (interactive; dark/light toggle, accordion, empty state).

## Intent

The app is functionally complete and now public (README, funding link). The GUI looks cramped and unfinished:
the intended dark theme is not applied (Windows light theme overrides it, so light-grey panels sit next to a black canvas),
there are no icons, text is small, spacing is tight, and buttons wrap randomly in one long scrolling column.
Goal: someone opening it for the first time should see a tidy, modern desktop tool in the class of Sequator / Lightroom,
and settings should be easier to scan and reach.

## Goals

- Dark **and** light themes that actually apply, switchable top-right (System / Dark / Light), persisted.
- Icons on every button and section (Phosphor icon font).
- Left panel becomes an **icon-card accordion**: six cards, only one open at a time; closed cards show a one-line summary and a status dot.
- Card contents laid out in the roomy style of mockup A: label left, value box right, full-width slider below; segmented controls instead of radio rows; toggle switches instead of checkboxes; small sub-headers grouping related controls.
- All nine interaction improvements the user approved:
  1. **Menu bar** File / View / Help (New Session, Open, Open Recent, Demo, Load/Save/Reset Preset, Open Output; view toggles; shortcuts, how-it-works, about).
  2. **Closed-card summary + status dot** (green = ready, amber = needs attention, e.g. sky mask not painted, output folder unset).
  3. **Contextual mask toolbar** floating over the preview (Pan, Brush, Erase, Horizon line, brush size, Undo), visible only while the Freeze Ground card is open.
  4. **Frame scrubber** in the bottom bar (draggable timeline, active window highlighted, excluded frames marked) + Preview Window button + large primary Start button.
  5. **Toast notifications** (bottom-right of the canvas, auto-dismiss, optional action such as "Open Output") replacing the one-line status text.
  6. **New empty state**: large drop zone, Open Folder (primary) + Try Demo, list of recent folders.
  7. **Segmented controls + toggle switches** (see Goals above).
  8. **"Advanced" sub-folds** in cards for rarely used settings + **"?" hover hints** replacing long inline labels.
  9. **Keyboard shortcut window** (`?` key and a top-bar button) + **"● modified"** indicator next to the preset combo when settings differ from the selected preset.

## Non-goals

- No change to stacking behaviour, settings semantics, or presets format.
- No thumbnail filmstrip (mockup C was rejected).
- No UI translation; labels stay English.
- No custom window chrome / title bar.

## Anti-goals (would be a failure even if it "works")

- Any existing feature, setting or keyboard shortcut becomes unreachable or silently changes meaning.
- Preview/paint responsiveness gets worse (e.g. heavy per-frame repainting from animations or toasts).
- A setting ends up more than one card-open + one "Advanced" click away.

## Constraints

- egui / eframe **0.31** (workspace `Cargo.toml`). Fonts: `default_fonts` only today.
- `crates/tlstack-gui/src/main.rs` is a single 3,737-line file; every phase touches it.
- Existing shortcuts must keep working: ←/→, F, 1, Space, M, P, B, E, H, `[`/`]`, Ctrl+Z.
- Persisted GUI state lives in `PersistedGuiState` (eframe storage); new fields must default safely so old saved state still loads.
- Windows is the primary platform; it must also build on macOS/Linux (no OS-specific UI code).

## Approaches considered

| Approach | Trade-off | Verdict |
|---|---|---|
| **A. Split `main.rs` into modules first, then restyle phase by phase** | One no-visual-change refactor phase up front; afterwards each phase touches small, focused files and diffs are reviewable. | **Chosen** (builder's call, stated to user) |
| B. Restyle in place inside `main.rs` | Faster start, but every phase produces large diffs in a 3.7k-line file; hard to review and easy to break unrelated code. | Rejected |
| C. Swap to a different UI toolkit (Slint, Tauri) | Biggest visual freedom, but rewrites the whole GUI and throws away working preview/painting code. | Rejected — out of proportion to the goal |

## Decisions (calls made by Claude, open to correction)

- **Icons:** `egui-phosphor` (MIT/Apache, Regular variant), version matching egui 0.31 (expected 0.9.x; confirm at build time).
- **Theme fix:** register both palettes with `ctx.set_visuals_of(Theme::Dark, …)` / `set_visuals_of(Theme::Light, …)` and drive selection with `ThemePreference` (System / Dark / Light), persisted in `PersistedGuiState`. Default: System.
- **The preview canvas stays dark in both themes**, so image colours are judged against a neutral dark surround.
- **Toasts, toggle switch, segmented control, scrubber** are small in-crate widgets — no extra dependencies besides `egui-phosphor`.
- **View-mode cycle key is `V`**, not Tab (Tab is egui's focus navigation). New shortcuts: Ctrl+N new session, Ctrl+O open folder, Ctrl+S save preset, L frames panel, S alignment stars, V cycle Original/Split/Stacked, `?` shortcuts window. None collide with existing ones.
- **Recent folders:** up to 8, persisted, shown in File ▸ Open Recent and on the empty state.
- **Accordion:** clicking an open card's header collapses it (zero open is allowed); the open card is persisted.
- **Status-dot rules (initial):** Sequence = amber if no input / no output folder; Mask = amber if mode is Freeze+Stack and mask is empty; Output = amber if neither sequence nor video nor meteor is enabled; others green. Builder may refine.
- Sidebar stays resizable; default width ≈ 340 px, min ≈ 300 px.
- **Mask shortcuts vs. the accordion (user's decision).** Pressing B, E or H (or `[`/`]`) opens the Freeze Ground card (closing whichever card was open), which brings up the floating mask toolbar, then selects the tool. Closing that card — or opening another card — switches the active tool back to Pan. Ctrl+Z keeps undoing the last mask change regardless of which card is open. When the mode is All Sky, B/E/H stay inactive as today.
- **Toasts have two kinds.** Info toasts (preset applied, preview stacked, file saved) auto-dismiss after ~4 s. Run results and every warning/error are *sticky*: they stay until dismissed, use severity colours (ok / warn / error), and can carry up to two actions. The existing run-completion banner (`RunBanner`: Open Output Folder, New Session) becomes a sticky toast and is removed in phase 5.
- **Progress text stays in the bottom bar.** While a run is active, the status line's progress role moves next to the Start/Cancel control (progress bar + "frame x / y · fps · ETA"). Toasts replace only the status line's *message* role; the ~51 call sites writing `status_line` are routed to a `notify(kind, text)` helper.
- **Recent folders store** path, frame count and last-opened time, so the empty state can show "300 frames · 2 days ago" without rescanning at startup. A missing folder is greyed out and can be removed.

## Phases

Each phase ends with a building, runnable app, verified by launching it and checking both themes, and is committed on its own.

0. **Module split (no visual change).** Move code out of `main.rs` into `app.rs` (state + message polling), `ui/` (theme, icons, widgets, toast) and `panels/` (top bar, sidebar sections, viewport, frames, bottom bar). Behaviour identical.
1. **Theme & typography foundation.** Fix theme override; dark + light palettes as in the mockup; spacing, font sizes, rounding; add Phosphor font; theme switch top-right; persist preference.
2. **Widget kit.** Toggle switch, segmented control, slider row (label · value box · full-width slider), sub-header, path chip, info box, `?` hint, icon button, primary button.
3. **Menu bar & top bar.** File / View / Help menus; preset combo with "● modified"; RAM chip; shortcuts button. Remove the now-duplicated buttons from the sidebar.
4. **Accordion sidebar.** Six icon cards, single-open, summaries + status dots; rebuild each section with the widget kit; Advanced sub-folds; mask *tools* leave the sidebar (mask *settings* stay).
5. **Viewport.** Restyled toolbar (segmented Original/Split/Stacked, icon buttons, EV); floating contextual mask toolbar; toast system replacing the status line.
6. **Bottom bar & frames panel.** Frame scrubber with window/excluded markers; Preview + primary Start (switches to progress + Cancel while running); frames list restyle (window highlight, REF badge, select all/none).
7. **Empty state, recents, shortcuts.** New empty state with recent folders; recent-folder persistence; shortcuts window; new shortcuts; refresh README screenshots.

## Left to the builder

- Exact colour values, spacing numbers and icon choices per button (mockup is the guide, not pixel spec).
- Internal module boundaries inside `panels/` and `ui/`.
- Summary text wording per card.
- How the scrubber handles very long sequences (e.g. 2,000 frames) visually, as long as it stays responsive.
