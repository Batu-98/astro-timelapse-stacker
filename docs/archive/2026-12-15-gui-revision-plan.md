# GUI Revision Implementation Plan

> **Historical document:** Completed in PR #1 (`gui-revision`, 2026-12-15) and superseded by Phases 1–5 (`v0.3.0`–`v0.5.0`). Retained for design history.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn `tlstack-gui` into a tidy, icon-rich desktop tool with working dark/light themes, an icon-card accordion sidebar, a menu bar, a contextual mask toolbar, toasts, a frame scrubber and a new empty state, without changing any stacking behaviour.

**Architecture:** First split the 3,737-line `crates/tlstack-gui/src/main.rs` into focused modules with no visual change (Phase 0). Then add a theme/icon foundation and a small in-crate widget kit, and rebuild each screen region on top of it, one phase per region. Pure logic (summaries, status dots, toasts, scrubber math, recents, shortcut routing, preset-modified detection) lives in plain functions with unit tests; visuals are verified by launching the app in both themes.

**Tech Stack:** Rust 2021, eframe/egui 0.31.x, `egui-phosphor` (Regular), rfd 0.15, serde.

**Spec:** [2026-12-15-gui-revision-design.md](2026-12-15-gui-revision-design.md)
**Visual reference:** `.superpowers/brainstorm/1746-1797364697/content/accordion-v3.html` (git-ignored, local only)

## Global Constraints

- Only `crates/tlstack-gui` changes (plus `Cargo.toml` workspace deps, `.gitignore`, `README.md` screenshots). `tlstack-core` and `tlstack-cli` are untouched.
- egui / eframe stay on **0.31**. The only new dependency is `egui-phosphor` at the version compatible with egui 0.31 (expected `0.9`; confirm with `cargo tree -p tlstack-gui -i egui` showing a single egui version).
- UI labels stay **English**.
- Existing shortcuts keep their meaning: ←/→, F, 1, Space, M, P, B, E, H, `[`/`]`, Ctrl+Z. New ones: Ctrl+N, Ctrl+O, Ctrl+S, L, S, V, `?`. Tab is **not** used.
- Theme choice: System / Dark / Light, default **System**, persisted. The preview canvas is dark in both themes.
- Every new `PersistedGuiState` field must deserialize from old saved state (`#[serde(default)]` is already on the struct; keep it).
- Every phase ends with `cargo build --release -p tlstack-gui`, `cargo clippy -p tlstack-gui -- -D warnings`, `cargo test -p tlstack-gui` all passing, and the app launched and checked in Dark and Light.
- Work on branch `gui-revision`; one commit per task (message prefix `gui:`).

## Review Focus

1. **Old saved state on first launch after upgrade** — app must start with defaults for new fields, not crash or reset the user's preset. Test: `persisted_state_without_new_fields_deserializes` (Task 1.1).
2. **Mask shortcut while another card is open / All Sky mode** — B/E/H open the Mask card and pick the tool; in All Sky they do nothing; leaving the card returns to Pan; Ctrl+Z still undoes. Tests in Task 4.1.
3. **Very long sequences (2,000+ frames) in the scrubber and frames list** — scrubbing stays responsive, excluded markers merge per pixel instead of drawing thousands of rects. Test: `excluded_runs_merge_per_pixel` (Task 6.1).
4. **A failed run while the user is looking elsewhere** — the error must stay visible until dismissed (sticky toast), never auto-expire. Test: `sticky_toasts_never_expire` (Task 5.1).
5. **Recent folder that was deleted or moved** — shown greyed, clicking it shows an error toast and offers removal, no panic. Test: `recent_missing_folder_is_flagged` (Task 7.1).

---

## Phase 0 — Module split (no visual change)

### Task 0.1: Branch and split `main.rs` into modules

**Files:**
- Modify: `crates/tlstack-gui/src/main.rs` (keep only `mod` declarations + `fn main`)
- Create:
  - `src/util.rs` — `panic_payload_to_string`, `format_eta`, `format_bytes`, `short_path_display`, `open_in_file_manager`, `process_memory_mb` (move as-is)
  - `src/state.rs` — `PersistedGuiState`, `PreviewViewMode`, `RunBanner`, `BatchJob`, `QueueSummary`, `CanvasTool`, `StackModeChoice`
  - `src/worker.rs` — `WorkerMsg`, `FrameLoadSlot`, `impl TlStackApp { spawn_frame_loader_worker, poll_messages }`
  - `src/app.rs` — `TlStackApp` struct, `new`, `Drop`, `impl eframe::App` (`save`, `update` reduced to calling panel functions)
  - `src/actions.rs` — `impl TlStackApp` for config/preset/session/mask-undo/frame-selection/load/preview/batch/queue/demo methods (current lines ~541–1403, 1683–1735)
  - `src/shortcuts.rs` — `impl TlStackApp { handle_keyboard_shortcuts }`
  - `src/panels/mod.rs`, `src/panels/sidebar.rs`, `src/panels/bottom_bar.rs`, `src/panels/viewport_toolbar.rs`, `src/panels/canvas.rs` (central panel + `show_empty_state_card`), `src/panels/frames.rs` (`show_frames_panel`)

**Interfaces:**
- Produces: `TlStackApp` fields become `pub(crate)`; each panel is `impl TlStackApp { pub(crate) fn show_<region>(&mut self, ctx: &egui::Context) }` with regions `sidebar`, `bottom_bar`, `viewport_toolbar`, `canvas`, `frames_panel`. `update()` calls them in the current order: sidebar, bottom_bar, viewport_toolbar, frames_panel (if shown), canvas.

- [ ] **Step 0:** `git switch -c gui-revision`. Then commit the planning files by path, as the first commit on the branch:
  `git add -- .gitignore docs/superpowers && git commit -m "docs: GUI revision design and plan" -- .gitignore docs/superpowers`
- [ ] **Step 1:** Confirm that `git status` is clean before moving any code.
- [ ] **Step 2:** Move code into the files above. Move bodies verbatim; only change visibility (`pub(crate)`) and `use` lines. The closures inside `update()` become the bodies of the `show_*` functions.
- [ ] **Step 3:** Run `cargo build --release -p tlstack-gui` and `cargo clippy -p tlstack-gui -- -D warnings`. Expected: success with no new warnings.
- [ ] **Step 4:** Check that no line was dropped. Run `git diff --stat`. Inserted and deleted line counts should differ by less than about 150, which covers module headers and `use` lines.
- [ ] **Step 5:** Run `cargo run --release -p tlstack-gui` and smoke-test it:
  - Generate Demo
  - preview a window
  - paint the mask and press Ctrl+Z
  - run a batch stack into a temp folder
  - switch between Original / Split / Stacked

  Everything should behave as on `main`.
- [ ] **Step 6:** Commit: `gui: split main.rs into modules (no behaviour change)`

---

## Phase 1 — Theme & typography foundation

### Task 1.1: Theme module with persisted choice

**Files:**
- Create: `src/ui/mod.rs`, `src/ui/theme.rs`
- Modify: `src/state.rs`, `src/app.rs`
- Test: `#[cfg(test)] mod tests` in `src/ui/theme.rs` and `src/state.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)] pub enum ThemeChoice { #[default] System, Dark, Light }`
  - `pub fn install(ctx: &egui::Context, choice: ThemeChoice)` — sets `set_visuals_of(Theme::Dark, dark_visuals())`, `set_visuals_of(Theme::Light, light_visuals())`, `ctx.set_theme(ThemePreference::from(choice))`, applies `style_tweaks`.
  - `pub fn dark_visuals() -> egui::Visuals`, `pub fn light_visuals() -> egui::Visuals`
  - `pub struct Palette { pub accent: Color32, pub accent_weak: Color32, pub ok: Color32, pub warn: Color32, pub error: Color32, pub muted: Color32, pub faint: Color32, pub field: Color32, pub card: Color32 }` and `pub fn palette(ui_or_ctx_visuals: &egui::Visuals) -> Palette` (chooses by `visuals.dark_mode`)
  - `pub const CANVAS_BG: Color32 = Color32::from_rgb(7, 8, 12);`
  - `PersistedGuiState.theme: ThemeChoice`; `TlStackApp.theme: ThemeChoice`

Palette values (from the mockup):

| Token | Dark | Light |
|---|---|---|
| panel fill | `#161922` | `#F7F8FB` |
| card | `#1B1F2A` | `#FFFFFF` |
| window/bg | `#12141B` | `#ECEEF3` |
| line (stroke) | `#272C39` | `#DCDFE7` |
| text | `#DDE2EE` | `#1D2230` |
| muted | `#8A92A8` | `#5D6579` |
| faint | `#5E667C` | `#9AA1B2` |
| field (extreme_bg) | `#0E1016` | `#EEF0F5` |
| accent | `#5B8CFF` | `#2F63E0` |
| accent_weak (selection bg) | `#2D4A8C` | `#D9E4FF` |
| ok / warn / error | `#4CC38A` / `#F0B44C` / `#EF5B5B` | `#1F9D63` / `#C98612` / `#D93D3D` |

Style tweaks: body text 14 px, small 12 px, heading 17 px; `spacing.item_spacing = (8, 7)`, `button_padding = (10, 5)`, `interact_size.y = 26`, `slider_width = 220`; corner radius 6 for widgets, 9 for windows/menus.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn persisted_state_without_new_fields_deserializes() {
    let old = r#"{"preview_exposure":0.5,"show_mask_overlay":false}"#;
    let s: PersistedGuiState = serde_json::from_str(old).unwrap();
    assert_eq!(s.theme, ThemeChoice::System);
    assert_eq!(s.preview_exposure, 0.5);
}

#[test]
fn palettes_differ_by_mode() {
    assert!(dark_visuals().dark_mode && !light_visuals().dark_mode);
    assert_ne!(palette(&dark_visuals()).accent, palette(&light_visuals()).accent);
}
```
(Add `serde_json` as a `[dev-dependencies]` of `tlstack-gui`.)

- [ ] **Step 2:** `cargo test -p tlstack-gui` → FAIL (`ThemeChoice` not found).
- [ ] **Step 3:** Implement the interfaces above, then replace the `set_visuals` block in `TlStackApp::new` with `ui::theme::install(&cc.egui_ctx, saved.theme)`. Replace the hard-coded canvas fill `from_rgb(8,10,15)` with `CANVAS_BG`.
- [ ] **Step 4:** `cargo test -p tlstack-gui` → PASS.
- [ ] **Step 5:** Launch with Windows set to light mode. Expected: the app follows System, so it is fully light (panels, bars) and the canvas stays dark. No mixed light and dark panels.
- [ ] **Step 6:** Commit `gui: dark/light themes with persisted choice`

### Task 1.2: Phosphor icons + theme switch in the top bar

**Files:**
- Modify: `Cargo.toml` (`[workspace.dependencies] egui-phosphor = "0.9"`), `crates/tlstack-gui/Cargo.toml`
- Create: `src/ui/icons.rs`
- Modify: `src/app.rs`, `src/panels/viewport_toolbar.rs` (temporary home of the switch until Task 3.1)

**Interfaces:**
- Produces:
  - `pub use egui_phosphor::regular as ph;`
  - `pub fn install_fonts(ctx: &egui::Context)`, which adds the Regular variant to the Proportional family via `egui_phosphor::add_to_fonts`
  - `pub fn label(icon: &str, text: &str) -> String`, which returns `format!("{icon}  {text}")`
  - `impl TlStackApp { pub(crate) fn theme_switch(&mut self, ui: &mut egui::Ui) }`, a two-segment Moon/Sun control. Clicking Moon sets Dark, clicking Sun sets Light. A right-click menu offers "Follow system". The handler calls `ui::theme::install` and stores the choice.

- [ ] **Step 1:** Add the dependency. Run `cargo tree -p tlstack-gui -i egui`. Expected: exactly one `egui v0.31.x`. If you see two, pick the `egui-phosphor` version whose egui requirement is `0.31` and retry.
- [ ] **Step 2:** Implement `install_fonts` and call it in `new` before `theme::install`. Add `theme_switch` at the right end of the current viewport toolbar.
- [ ] **Step 3:** Prefix the existing buttons with icons as a smoke test of the font:
  - Fit → `ph::CORNERS_OUT`
  - New Session → `ph::FILE_PLUS`
  - Undo → `ph::ARROW_COUNTER_CLOCKWISE`

  Launch the app. Expected: the icons render (no tofu boxes) in both themes, and clicking the switch flips the theme instantly.
- [ ] **Step 4:** Restart the app. Expected: the chosen theme persists.
- [ ] **Step 5:** Clippy/tests green. Commit `gui: phosphor icon font and theme switch`

---

## Phase 2 — Widget kit

### Task 2.1: Reusable widgets

**Files:**
- Create: `src/ui/widgets.rs`
- Modify: `src/ui/mod.rs`

**Interfaces (Produces):**
- `pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response`: a pill switch 32×18 that uses palette accent when on and animates with `ctx.animate_bool`. Its Response is `changed()` on click.
- `pub fn toggle_row(ui: &mut Ui, label: &str, on: &mut bool) -> Response`: the label on the left and the toggle right-aligned. Returns the toggle's response.
- `pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> Response`:
  - full available width, equal-width segments
  - the selected segment is filled with the card colour and drawn bold
  - `changed()` fires when the value changes
- `pub fn slider_row<N: egui::emath::Numeric>(ui: &mut Ui, label: &str, value: &mut N, range: RangeInclusive<N>, suffix: &str, hint: Option<&str>) -> Response`. It draws two lines:
  - line 1: the label on the left, an optional `?` hint, and a value `DragValue` in a field-coloured box on the right
  - line 2: a full-width `Slider` with no inline value
- `pub fn sub_header(ui: &mut Ui, text: &str)`: uppercase 11 px faint text followed by a hairline to the right edge.
- `pub fn hint(ui: &mut Ui, text: &str)`: a small circled `?` that shows a hover tooltip with `text`.
- `pub fn info_box(ui: &mut Ui, icon: &str, text: impl Into<WidgetText>)`: a field-coloured frame with a dashed-look stroke in the line colour, padding 8.
- `pub struct PathChipResponse { pub reveal: bool }` and `pub fn path_chip(ui: &mut Ui, icon: &str, path: Option<&Path>, placeholder: &str, count: Option<usize>) -> PathChipResponse`:
  - the path is truncated from the left with `short_path_display`
  - the full path shows on hover
  - a trailing `ph::ARROW_SQUARE_OUT` icon button sets `reveal`
- `pub fn icon_button(ui: &mut Ui, icon: &str, tooltip: &str, selected: bool) -> Response`: square, 28×26.
- `pub fn primary_button(ui: &mut Ui, icon: &str, text: &str, enabled: bool) -> Response`: accent fill, white bold text, min height 32.

- [ ] **Step 1:** Implement the widgets.
- [ ] **Step 2:** Add a debug-only gallery behind `#[cfg(debug_assertions)]`. Ctrl+Shift+G opens an `egui::Window` that shows each widget once.
- [ ] **Step 3:** Run `cargo run -p tlstack-gui` (debug), open the gallery and check each widget in Dark and Light:
  - the segments are equal width
  - the toggle animates
  - the slider row's value box aligns with the slider's right edge
  - `path_chip` truncates a long path
- [ ] **Step 4:** Clippy green. Commit `gui: widget kit (toggle, segmented, slider row, chips, buttons)`

---

## Phase 3 — Menu bar & top bar

### Task 3.1: Top bar with File / View / Help, preset combo, "● modified", RAM, shortcuts, theme

**Files:**
- Create: `src/panels/top_bar.rs`
- Modify: `src/app.rs`, `src/actions.rs`, `src/panels/sidebar.rs` (remove the preset bar + New Session/Reset/Load/Save), `src/panels/viewport_toolbar.rs` (remove theme switch, RAM)
- Test: `src/actions.rs` tests

**Interfaces:**
- Consumes: `ui::widgets::*`, `ui::icons::ph`, `theme_switch`
- Produces:
  - `TlStackApp.baseline_preset: StackPreset`. It is set in `apply_stack_preset` and on reset to defaults.
  - `pub(crate) fn preset_is_modified(&self) -> bool`. It compares `self.to_stack_preset()` with `baseline_preset`, with `name` copied over before comparing.
  - `pub(crate) fn show_top_bar(&mut self, ctx: &egui::Context)`, a `TopBottomPanel::top("top_bar")` added *before* all other panels.
  - `TlStackApp.show_shortcuts: bool`, which is consumed in Task 7.2.

Menu contents:

| Menu | Item | Behaviour |
|---|---|---|
| File | New Session | Ctrl+N |
| File | Open Input Folder… | Ctrl+O |
| File | Open Recent ▸ | Filled in Task 7.1. Until then it lists `last_input_dir`. |
| File | Generate Demo Sequence | |
| — | separator | |
| File | Load Preset… | |
| File | Save Preset As… | Ctrl+S |
| File | Reset Settings to Defaults | |
| — | separator | |
| File | Open Output Folder | |
| View | Original / Split / Stacked | Three radio items |
| View | Show Alignment Stars | S |
| View | Show Sky Mask Overlay | M |
| — | separator | |
| View | Fit to Window | F |
| View | Actual Pixels | 1 |
| — | separator | |
| View | Frames Panel | L |
| View | Theme ▸ | System / Dark / Light |
| Help | Keyboard Shortcuts | ? |
| Help | How Sliding-Window Stacking Works | Opens the README's "How Does Sliding-Window Stacking Work?" section on GitHub via `util::open_url` |
| Help | GitHub / Report an Issue | Opens the repo's issues page via `util::open_url` |

Add `pub fn open_url(url: &str) -> Result<(), String>` to `util.rs`. It uses the same per-OS launcher logic as `open_in_file_manager`: `explorer` on Windows, `open` on macOS, `xdg-open` on Linux. Errors go to an Error toast once Task 5.1 lands; until then they go to `status_line`. The repo URL comes from `env!("CARGO_PKG_REPOSITORY")` if the workspace sets `repository`; otherwise add `repository` to `[workspace.package]` in `Cargo.toml`.
| Help | About | Small window with name, version from `env!("CARGO_PKG_VERSION")` and licence |

Shortcuts are shown with `Button::shortcut_text`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn preset_unmodified_after_apply() {
    let mut app = TlStackApp::new_for_test();
    let p = StackPreset::builtin_presets()[1].clone();
    app.apply_stack_preset(&p);
    assert!(!app.preset_is_modified());
}
#[test]
fn preset_modified_after_change() {
    let mut app = TlStackApp::new_for_test();
    app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
    app.cfg.window_size += 1;
    assert!(app.preset_is_modified());
}
```
`TlStackApp::new_for_test()` is a `#[cfg(test)]` constructor with the same field defaults as `new`. It takes no `CreationContext` and starts no worker thread; the frame loader slot is created but no thread is spawned. Factor the field initialisation into `fn with_defaults(tx, rx, slot) -> Self` and share it with `new`. Use the real field name for window size from `StackConfig`.

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement `baseline_preset`, `preset_is_modified` and `show_top_bar` as specified. To the right of the combo, show `● modified` in the warn colour when the preset is modified. On the right side of the bar, in order: the RAM chip (moved from the viewport toolbar), an `icon_button(ph::KEYBOARD)` that sets `show_shortcuts`, and the theme switch.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Launch the app and check:
  - each menu item works
  - the sidebar no longer has the preset bar, New Session, Reset, Load or Save
  - "● modified" appears after a slider change and clears after re-selecting the preset
- [ ] **Step 6:** Commit `gui: menu bar, preset modified indicator`

---

## Phase 4 — Accordion sidebar

### Task 4.1: Section model, summaries, status dots, mask-tool routing

**Files:**
- Create: `src/panels/sidebar/mod.rs` (replaces `sidebar.rs`), `src/panels/sidebar/model.rs`
- Modify: `src/state.rs`, `src/shortcuts.rs`, `src/actions.rs`
- Test: `src/panels/sidebar/model.rs` tests

**Interfaces (Produces):**
- `#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)] pub enum Section { Sequence, Window, Align, Mask, Output, Queue }`, with `Section::ALL: [Section; 6]`, `fn title(self) -> &'static str` and `fn icon(self) -> &'static str`:

| Variant | Title | Icon |
|---|---|---|
| `Sequence` | "Sequence & Calibration" | `ph::FOLDER_OPEN` |
| `Window` | "Sliding Window" | `ph::STACK` |
| `Align` | "Star Alignment & Stacking" | `ph::STAR` |
| `Mask` | "Freeze Ground & Sky Mask" | `ph::MOUNTAINS` |
| `Output` | "Output & Video" | `ph::EXPORT` |
| `Queue` | "Batch Queue" | `ph::QUEUE` |
- `pub enum Status { Ok, Warn(&'static str), Neutral }`.
- `impl TlStackApp`:
  - `pub(crate) fn section_summary(&self, s: Section) -> String`
  - `pub(crate) fn section_status(&self, s: Section) -> Status`
  - `pub(crate) fn set_open_section(&mut self, s: Option<Section>)`
  - `pub(crate) fn select_mask_tool(&mut self, tool: CanvasTool)`
- `TlStackApp.open_section: Option<Section>`, persisted as `PersistedGuiState.open_section`. The default is `Some(Section::Sequence)`.
- `TlStackApp.mask_untouched: bool`, a cached flag that is not persisted:
  - `true` on new session and on input load
  - `false` at the end of a paint/erase/horizon stroke, and on Fill sky, Clear and Load PNG
  - undo restores the flag value that was saved along with the undo snapshot
  - `pub(crate) fn mark_mask_edited(&mut self)` sets it to `false` and is called from those places

Summary strings:

| Section | Format | Example |
|---|---|---|
| Sequence | `"{n} frames · {darks}"` | `"no darks"` / `"12 darks"`. With no input: `"No folder"`. |
| Window | `"N={n} · Sliding"` or `"N={n} · Blocks"` | Blocks when stride == N |
| Align | `"Kappa-Sigma {k:.1}"`, `"Mean"` or `"Median"` | |
| Mask | `"Freeze + Stack"`, `"Ref only"` or `"All sky"` | |
| Output | formats joined with `" · "` from {"TIFF 16", "PNG 16", "JPEG"}, {"H.264", "HEVC", "ProRes"} and "Meteors" | `"Nothing enabled"` when none |
| Queue | `"{k} folders"` | `"Empty"` when none |

Status rules (spec, refined):

| Section | Warn when |
|---|---|
| Sequence | No input → `Warn("No input folder")`; or no output dir → `Warn("No output folder")` |
| Mask | Mode is Freeze+Stack or Ref only, and `self.mask_untouched` → `Warn("Sky mask not painted — whole frame treated as sky")`. Never scan `SkyMask.alpha` here: this runs on every repaint. |
| Output | No sequence, no video and no meteor → `Warn("No output enabled")` |
| Queue | Always `Neutral` |
| Others | `Ok` |

Routing rules (user decision):
- `set_open_section(s)`: if the previous section was `Some(Mask)` and `s != Some(Mask)`, set `self.tool = CanvasTool::Pan`.
- `select_mask_tool(t)`:
  - In All Sky mode it is a no-op.
  - Otherwise it calls `set_open_section(Some(Mask))` and then sets `self.tool = t`.
  - The B, E, H and `[`/`]` handlers in `shortcuts.rs` call it; `[`/`]` keeps the current tool, or uses PaintSky if the current tool is Pan.
  - **P does not go through `select_mask_tool`.** It sets `self.tool = CanvasTool::Pan` directly and never opens the Mask card.
- Ctrl+Z is unchanged.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn b_opens_mask_card_and_selects_brush() {
    let mut a = TlStackApp::new_for_test();
    a.set_open_section(Some(Section::Window));
    a.select_mask_tool(CanvasTool::PaintSky);
    assert_eq!(a.open_section, Some(Section::Mask));
    assert!(a.tool == CanvasTool::PaintSky);
}
#[test] fn leaving_mask_card_returns_to_pan() {
    let mut a = TlStackApp::new_for_test();
    a.select_mask_tool(CanvasTool::EraseGround);
    a.set_open_section(Some(Section::Output));
    assert!(a.tool == CanvasTool::Pan);
    a.select_mask_tool(CanvasTool::EraseGround);
    a.set_open_section(None);
    assert!(a.tool == CanvasTool::Pan);
}
#[test] fn mask_tools_inactive_in_all_sky() {
    let mut a = TlStackApp::new_for_test();
    a.set_ground_mode_all_sky_for_test();
    a.set_open_section(Some(Section::Window));
    a.select_mask_tool(CanvasTool::PaintSky);
    assert_eq!(a.open_section, Some(Section::Window));
    assert!(a.tool == CanvasTool::Pan);
}
#[test] fn summaries_match_spec() {
    let a = TlStackApp::new_for_test();
    assert_eq!(a.section_summary(Section::Sequence), "No folder");
    assert_eq!(a.section_summary(Section::Queue), "Empty");
}
#[test] fn sequence_warns_without_input() {
    let a = TlStackApp::new_for_test();
    assert!(matches!(a.section_status(Section::Sequence), Status::Warn(_)));
}
#[test] fn mask_warns_when_untouched_in_freeze_mode() {
    let a = TlStackApp::new_for_test(); // default mode Freeze+Stack, mask_untouched = true
    assert!(matches!(a.section_status(Section::Mask), Status::Warn(_)));
}
#[test] fn mask_ok_after_edit() {
    let mut a = TlStackApp::new_for_test();
    a.mark_mask_edited();
    assert!(matches!(a.section_status(Section::Mask), Status::Ok));
}
```
(`set_ground_mode_all_sky_for_test` is a `#[cfg(test)]` helper that sets whatever field holds the ground mode today. `CanvasTool` needs `Debug` for these asserts if you prefer `assert_eq!`.)

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement `model.rs` and wire the routing into `shortcuts.rs`.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Commit `gui: sidebar section model, summaries, status, mask tool routing`

### Task 4.2: Accordion cards and rebuilt section contents

**Files:**
- Create: `src/panels/sidebar/{card.rs, sequence.rs, window.rs, align.rs, mask.rs, output.rs, queue.rs}`
- Modify: `src/panels/sidebar/mod.rs`

**Interfaces:**
- Consumes: Task 4.1 model, Task 2.1 widgets.
- Produces:
  - `fn card(ui: &mut Ui, app_open: &mut Option<Section>, s: Section, summary: &str, status: Status, body: impl FnOnce(&mut Ui)) -> bool`. It returns whether the header was clicked; the caller calls `set_open_section` on the toggled value.
  - One `impl TlStackApp { fn section_<name>(&mut self, ui: &mut Ui) }` per section file.

Card visuals:
- **Header:**
  - a 28 px icon tile, using the accent_weak fill when the card is open
  - the bold title, which never wraps
  - when the card is closed: the summary (faint, ellipsised) and a status dot (ok/warn colour, whose hover shows the Warn text; no dot for Neutral)
  - a chevron rotated 90° when the card is open
- **Body:** padding 10/13.
- **Panel:** `SidePanel::left` `default_width(340)`, `min_width(300)`, cards separated by 8 px.

Section contents. Use the widget kit everywhere and keep every existing control; only the layout changes.

- **Sequence:**
  - "Input" sub-header: `path_chip` showing the input dir and frame count, plus "Change…" and "Recent ▾" buttons
  - "Output" sub-header: `path_chip`
  - "Calibration" sub-header: a grid with two rows, Dark frames and Flat frames, each with its count and an "Add" button; then the hot-pixel `toggle_row` and a σ `slider_row`
  - Generate Demo is removed here; it lives in the File menu and the empty state
- **Window:**
  - `slider_row` for "Frames per stack (N)"
  - `slider_row` for "Stride"
  - `segmented` Mode: Sliding (1) / Blocks (N). This sets stride.
  - `segmented` "Sequence edges": Full windows only / Keep frame count
  - `info_box` showing "{enabled} enabled frames → {outputs} output frames ≈ {secs:.1} s at {fps} fps", with outputs computed by the existing helper used for that today
- **Align:**
  - `segmented` method: Kappa-Sigma / Mean / Median
  - Sigma kappa `slider_row` with a hint, shown only for Kappa-Sigma
  - toggles: wide-angle mesh, normalize sky brightness
  - an "Advanced" `CollapsingHeader` holding any remaining align options; omit it if there are none
- **Mask:**
  - `segmented` ground handling: Freeze + Stack / Ref only / All sky
  - Horizon feather `slider_row` (px)
  - `info_box` "Paint the sky mask with the tools at the top of the preview. B brush · E erase · [ ] brush size"
  - "Mask" sub-header with Fill sky / Clear, then Load PNG / Save PNG
  - the "Show mask overlay" toggle
  - Pan/Paint/Erase/Line/Undo and brush size are removed here and move to Task 5.2
- **Output:**
  - toggle "Write image sequence"
  - `segmented` format, then `segmented` gamma
  - Output EV `slider_row`
  - "Video" sub-header: the toggle, `segmented` codec, FPS `slider_row`
  - "Advanced" fold: input gamma for non-RAW, and the Meteor Trails block (all its current controls)
- **Queue:** a list of jobs (folder icon, label, frame count, remove ×), then "Add current" / "Add folders…", then "Run queue (k)" and "Clear"

- [ ] **Step 1:** Implement `card` and the six section functions.
- [ ] **Step 2:** Make a control-parity check by hand. List every widget label in `git show main:crates/tlstack-gui/src/main.rs` between `"1. Sequence & Calibration"` and the bottom bar, and tick each one off against its new home in the sidebar, the top bar or (for the mask tools) Task 5.2. Paste the ticked list into the commit message body.
- [ ] **Step 3:** Launch the app and check:
  - only one card is open at a time
  - clicking the open header closes it
  - the summaries update live
  - the Mask dot turns amber on a fresh session and green after painting
  - B pressed while Window is open switches the panel to Mask
  - the open card persists across a restart
- [ ] **Step 4:** Clippy and tests green. Commit `gui: accordion sidebar`

---

## Phase 5 — Viewport

### Task 5.1: Toast system replacing status line messages and RunBanner

**Files:**
- Create: `src/ui/toast.rs`
- Modify: `src/app.rs`, `src/worker.rs`, `src/actions.rs`, all panels that write `status_line` (55 sites), `src/state.rs` (delete `RunBanner`), `src/panels/bottom_bar.rs` (remove the banner UI)

**Interfaces (Produces):**
- `pub enum ToastKind { Info, Success, Warning, Error }`
- `pub enum ToastAction { OpenFolder(PathBuf), NewSession, Compare }`
- `pub struct Toast { pub id: u64, pub kind: ToastKind, pub text: String, pub actions: Vec<ToastAction>, pub sticky: bool, pub created: f64 }`
- `pub struct ToastQueue` with:
  - `push(&mut self, kind, text, actions, now: f64) -> u64`
  - `dismiss(&mut self, id)`
  - `prune(&mut self, now: f64)`
  - `visible(&self) -> &[Toast]`
- Constants: `INFO_TTL_SECS = 4.0`, `MAX_VISIBLE = 4`
- `impl TlStackApp { pub(crate) fn notify(&mut self, kind: ToastKind, text: impl Into<String>) }`. It uses `ctx.input(|i| i.time)`, cached each frame in `self.now`.
- `pub(crate) fn notify_with(&mut self, kind, text, actions: Vec<ToastAction>)`
- `pub fn show_toasts(ui: &mut Ui, queue: &mut ToastQueue, rect: Rect) -> Option<ToastAction>`. It draws bottom-right inside the canvas rect, newest on top, with a left stripe in the kind colour, a × button and action links.

Rules:
- `sticky = matches!(kind, Warning | Error) || !actions.is_empty()`.
- `prune` removes non-sticky toasts older than the TTL.
- When more than `MAX_VISIBLE` toasts exist, `push` drops the oldest **non-sticky** toast first.
- While any non-sticky toast is visible, call `ctx.request_repaint_after(0.5s)`. Do not repaint every frame.
- `status_line` remains, but only as the progress label for running jobs (Task 6.2). One-off messages go through `notify`:
  - errors → Error
  - "Failed …" → Error
  - "Applied/Loaded/Saved …" → Success
  - anything else → Info
- The old `RunBanner` cases map as follows:

| RunBanner case | Toast |
|---|---|
| `BatchSuccess` | Success, or Warning if `had_warnings`, with `[OpenFolder(output_dir), NewSession]` |
| `QueueSuccess` | Success / Warning, with `[NewSession]` |
| `Error` | Error |

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn info_toast_expires_after_ttl() {
    let mut q = ToastQueue::default();
    q.push(ToastKind::Info, "x".into(), vec![], 0.0);
    q.prune(3.9); assert_eq!(q.visible().len(), 1);
    q.prune(4.1); assert_eq!(q.visible().len(), 0);
}
#[test] fn sticky_toasts_never_expire() {
    let mut q = ToastQueue::default();
    q.push(ToastKind::Error, "boom".into(), vec![], 0.0);
    q.push(ToastKind::Success, "done".into(), vec![ToastAction::NewSession], 0.0);
    q.prune(10_000.0); assert_eq!(q.visible().len(), 2);
}
#[test] fn overflow_drops_oldest_non_sticky_first() {
    let mut q = ToastQueue::default();
    let e = q.push(ToastKind::Error, "e".into(), vec![], 0.0);
    for i in 0..5 { q.push(ToastKind::Info, format!("{i}"), vec![], i as f64); }
    assert_eq!(q.visible().len(), MAX_VISIBLE);
    assert!(q.visible().iter().any(|t| t.id == e));
}
#[test] fn dismiss_removes_sticky() {
    let mut q = ToastQueue::default();
    let id = q.push(ToastKind::Error, "boom".into(), vec![], 0.0);
    q.dismiss(id);
    assert!(q.visible().is_empty());
}
```

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement `toast.rs`, `notify` and `notify_with`, then migrate every `status_line = …` message site. Run `grep -n "status_line" crates/tlstack-gui/src`. Expected: only progress-label writes remain (in the progress handlers inside `worker.rs`) plus the read in `bottom_bar.rs`.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Launch the app and check:
  - applying a preset shows a toast that fades after about 4 s
  - pointing the output at a read-only folder and running a batch shows a red toast that stays
  - a successful batch shows a toast with Open Folder and New Session, and both work
- [ ] **Step 6:** Commit `gui: toast notifications replace status messages and run banner`

### Task 5.2: Viewport toolbar restyle + floating contextual mask toolbar

**Files:**
- Modify: `src/panels/viewport_toolbar.rs`, `src/panels/canvas.rs`

**Interfaces:**
- Consumes: `select_mask_tool`, `open_section`, the widgets
- Produces: `impl TlStackApp { fn show_mask_toolbar(&mut self, ui: &mut Ui, canvas_rect: Rect) }`

**Viewport toolbar**, in order:
- `segmented` Original / Split / Stacked, fixed 240 px
- `icon_button(ph::CROSSHAIR)` for stars (S)
- a separator
- `icon_button(ph::CORNERS_OUT)` for Fit (F)
- the zoom % label
- a "1:1" button
- `ph::SUN` with the View EV slider (110 px) and its value box; double-click resets it to 0
- a spacer
- the Clear-preview `icon_button(ph::ERASER)`, shown only when a stacked preview exists
- `icon_button(ph::SIDEBAR_SIMPLE)` for the frames panel (L)

**Mask toolbar.** An `egui::Area`, anchored top-centre of the canvas rect + 14 px, with a card fill, rounded 10 and a shadow. Shown only when `open_section == Some(Mask)` and the ground mode is not All Sky. It contains:
- Pan (`ph::HAND`)
- Paint sky (`ph::PAINT_BRUSH`)
- Erase ground (`ph::ERASER`)
- Horizon line (`ph::LINE_SEGMENT`)
- a separator
- "Size", a brush-size slider (80 px) and its value
- a separator
- Undo (`ph::ARROW_COUNTER_CLOCKWISE`), disabled when the undo stack is empty

Tooltips include the shortcut. The brush cursor preview is unchanged.

The "Floating async status pill" stays as it is.

- [ ] **Step 1:** Implement the toolbar and the mask toolbar.
- [ ] **Step 2:** Launch the app and check:
  - the mask toolbar appears only with the Mask card open, and disappears in All Sky
  - painting and erasing work, `[`/`]` change the size shown in the toolbar, and Undo works
  - a click on the toolbar does not paint through onto the canvas; the Area consumes the pointer
- [ ] **Step 3:** Commit `gui: viewport toolbar restyle and contextual mask toolbar`

---

## Phase 6 — Bottom bar & frames panel

### Task 6.1: Frame scrubber

**Files:**
- Create: `src/ui/scrubber.rs`
- Test: in-file tests

**Interfaces (Produces):**
- `pub fn index_to_x(idx: usize, n: usize, left: f32, width: f32) -> f32`. Frame centres span the full width; for `n == 1` it returns the centre.
- `pub fn x_to_index(x: f32, n: usize, left: f32, width: f32) -> usize`. Clamped; the inverse of `index_to_x`, rounding to the nearest index.
- `pub fn excluded_runs(excluded: &[bool], width_px: usize) -> Vec<(usize, usize)>`. It returns pixel ranges `[start, end)` to paint, merged so that adjacent or overlapping pixels become one run. Its cost is O(n), and its output length is at most `width_px`.
- `pub fn scrubber(ui: &mut Ui, current: usize, n: usize, window: std::ops::Range<usize>, excluded: &[bool]) -> Option<usize>`:
  - track height 6, window band height 12 at 55 % accent, warn-coloured excluded runs, and a 3 px accent knob
  - hover shows "Frame {i+1}"
  - click or drag returns the new index; the caller calls `select_frame`

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn index_x_roundtrip() {
    for n in [1usize, 2, 9, 300, 2500] {
        for i in [0, n / 2, n - 1] {
            assert_eq!(x_to_index(index_to_x(i, n, 10.0, 500.0), n, 10.0, 500.0), i);
        }
    }
}
#[test] fn x_to_index_clamps() {
    assert_eq!(x_to_index(-50.0, 300, 0.0, 500.0), 0);
    assert_eq!(x_to_index(9_999.0, 300, 0.0, 500.0), 299);
}
#[test] fn excluded_runs_merge_per_pixel() {
    let mut ex = vec![false; 2000];
    for i in 100..400 { ex[i] = true; }
    let runs = excluded_runs(&ex, 200);
    assert_eq!(runs.len(), 1);
    assert!(runs[0].0 >= 9 && runs[0].1 <= 41);
}
#[test] fn no_excluded_no_runs() { assert!(excluded_runs(&vec![false; 50], 300).is_empty()); }
```

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Commit `gui: frame scrubber widget`

### Task 6.2: Bottom bar + frames panel restyle

**Files:**
- Modify: `src/panels/bottom_bar.rs`, `src/panels/frames.rs`

**Interfaces:**
- Consumes: `scrubber`, `primary_button`, `icon_button`, `preview_window_original_indices`, `select_frame`, `step_frame`

**Bottom bar**, 52 px tall, left to right:
- ◀ (`ph::CARET_LEFT`)
- "**{i+1}** / {n} · {file name}"
- ▶
- the scrubber, filling the remaining width
- the secondary button "Preview Window" with a faint "Space" label
- `primary_button(ph::PLAY, "Start Stacking")`. In meteor-only mode it reads "Start Meteor Scan" instead.

While a batch or queue runs, the scrubber area becomes:
- a progress bar
- the progress label (the former `status_line`): "frame x / y · fps · ETA"
- for a queue, the "job k / K · label" prefix

…and the primary button becomes a red-outlined "Cancel" (`ph::STOP`).

**Frames panel**, `default_width(200)`:
- header: `ph::FILM_STRIP` "Frames", then "{enabled} / {n}" in faint text, then a select all/none `icon_button(ph::CHECKS)`
- rows: checkbox, then the 3-digit index, then the file name
- rows in the current window get the accent_weak fill
- the reference frame gets an accent outline and a "REF" badge
- disabled rows render at 45 % opacity

Keep auto-scroll-to-current as it works today.

- [ ] **Step 1:** Implement the bottom bar and the frames panel.
- [ ] **Step 2:** Launch with the demo sequence and check:
  - dragging the scrubber changes the frame
  - excluding a frame in the list shows an orange tick on the scrubber
  - running a batch swaps to progress and Cancel, and Cancel works
  - on finish, a toast appears and the Start button returns
- [ ] **Step 3:** Test with a long sequence. Run `tlstack` demo generation with 2000 frames if the CLI supports a count; otherwise copy the demo frames into one folder so it holds 2,000 or more. Scrubbing must stay smooth.
- [ ] **Step 4:** Commit `gui: bottom bar with scrubber, progress and primary action; frames panel restyle`

---

## Phase 7 — Empty state, recents, shortcuts

### Task 7.1: Recent folders + new empty state

**Files:**
- Create: `src/state/recent.rs` (turn `state.rs` into `state/mod.rs`)
- Modify: `src/actions.rs` (`load_input_dir` calls `recent.touch`), `src/panels/canvas.rs` (replace `show_empty_state_card`), `src/panels/top_bar.rs` (File ▸ Open Recent), `src/panels/sidebar/sequence.rs` ("Recent ▾")
- Test: in-file tests

**Interfaces (Produces):**
- `#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)] pub struct RecentFolder { pub path: PathBuf, pub frame_count: usize, pub last_opened_unix: u64 }`
- `#[derive(Clone, Debug, Default, Serialize, Deserialize)] pub struct RecentList(pub Vec<RecentFolder>)` with:
  - `touch(&mut self, path: PathBuf, frame_count: usize, now_unix: u64)`: dedupe by path, newest first, cap `MAX_RECENT = 8`
  - `remove(&mut self, path: &Path)`
  - `entries(&self) -> &[RecentFolder]`
- `pub fn is_missing(f: &RecentFolder) -> bool` (`!f.path.is_dir()`)
- `pub fn relative_time(now_unix: u64, then_unix: u64) -> String`:

| Elapsed | Output |
|---|---|
| under 1 min | "just now" |
| under 1 h | "{m} min ago" |
| under 24 h | "{h} h ago" |
| under 48 h | "yesterday" |
| under 30 days | "{d} days ago" |
| otherwise | "{d} days ago" |

- `PersistedGuiState.recent: RecentList`. On first load, seed it from `last_input_dir` (with a frame count of 0, shown as "—").

**Empty state**, centred on `CANVAS_BG`, width 520, a 2 px dashed `#ffffff30` rounded box:
- a 54 px icon tile (`ph::FOLDER_OPEN`)
- the title "Drop a folder of night-sky frames"
- the subtitle "RAW (CR2, CR3, ARW, NEF, DNG…), TIFF, PNG or JPEG"
- `primary_button("Open Folder…")` and a secondary "Try Demo" button
- a "Recent" list of up to 5 rows: folder icon, name, then "{n} frames · {relative}"
  - missing folders are greyed with "not found"
  - clicking a missing one shows an Error toast with an action to remove it
- The drag-hover overlay is unchanged.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn touch_dedupes_and_orders_newest_first() {
    let mut r = RecentList::default();
    r.touch("a".into(), 10, 1); r.touch("b".into(), 20, 2); r.touch("a".into(), 11, 3);
    let p: Vec<_> = r.entries().iter().map(|f| f.path.clone()).collect();
    assert_eq!(p, vec![PathBuf::from("a"), PathBuf::from("b")]);
    assert_eq!(r.entries()[0].frame_count, 11);
}
#[test] fn caps_at_eight() {
    let mut r = RecentList::default();
    for i in 0..12 { r.touch(format!("d{i}").into(), 1, i); }
    assert_eq!(r.entries().len(), MAX_RECENT);
    assert_eq!(r.entries()[0].path, PathBuf::from("d11"));
}
#[test] fn recent_missing_folder_is_flagged() {
    let f = RecentFolder { path: "Z:/definitely/not/here".into(), frame_count: 3, last_opened_unix: 0 };
    assert!(is_missing(&f));
}
#[test] fn relative_time_buckets() {
    assert_eq!(relative_time(100, 90), "just now");
    assert_eq!(relative_time(3_600 * 5, 0), "5 h ago");
    assert_eq!(relative_time(86_400 + 10, 0), "yesterday");
    assert_eq!(relative_time(86_400 * 3, 0), "3 days ago");
}
```

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement and wire up.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Launch with a fresh session. The empty state should show recents; opening one loads it; renaming that folder on disk shows it as "not found"; and File ▸ Open Recent lists the same entries.
- [ ] **Step 6:** Commit `gui: recent folders and new empty state`

### Task 7.2: Shortcuts window, new shortcuts, README screenshots

**Files:**
- Create: `src/panels/shortcuts_window.rs`
- Modify: `src/shortcuts.rs`, `README.md`

**Interfaces:**
- Produces: `pub const SHORTCUTS: &[(&str, &str, &str)]`, as (group, keys, action). It drives both the window and the menu hints.
- Consumes: `show_shortcuts`.

Groups and rows:
- **Navigation:** ← / →, Space (preview window), F, 1, V (cycle view), L (frames panel), S (stars), M (mask overlay)
- **Mask:** P, B, E, H, `[` / `]`, Ctrl+Z
- **File:** Ctrl+N, Ctrl+O, Ctrl+S, `?`

New key handling in `shortcuts.rs`. Each new shortcut fires only when no text field has focus (`ctx.wants_keyboard_input()` is false):

| Key | Action |
|---|---|
| Ctrl+N | `new_session` |
| Ctrl+O | Folder dialog → `load_input_dir` |
| Ctrl+S | Save preset dialog |
| L | Toggle frames panel |
| S | Toggle stars overlay |
| V | Cycle Original → Split → Stacked |
| `?` | Toggles `show_shortcuts`. Detect it via `egui::Event::Text(t)` where `t == "?"` in `i.events`. Do not use `Key::Questionmark` or Shift+Slash: those differ on non-US layouts, and on a Turkish Q keyboard `?` is Shift+`*`. |
| Esc | Closes the shortcuts window |

- [ ] **Step 1: Write the failing test**

```rust
#[test] fn shortcut_table_has_no_duplicate_keys() {
    let mut seen = std::collections::HashSet::new();
    for (_, keys, _) in SHORTCUTS { assert!(seen.insert(*keys), "duplicate {keys}"); }
}
#[test] fn view_cycle_order() {
    assert!(next_view(PreviewViewMode::Original) == PreviewViewMode::Split);
    assert!(next_view(PreviewViewMode::Split) == PreviewViewMode::Stacked);
    assert!(next_view(PreviewViewMode::Stacked) == PreviewViewMode::Original);
}
```
(`pub(crate) fn next_view(m: PreviewViewMode) -> PreviewViewMode` in `shortcuts.rs`.)

- [ ] **Step 2:** Run `cargo test -p tlstack-gui`. Expected: FAIL.
- [ ] **Step 3:** Implement the window as a centred `egui::Window`, 520 wide, with group sub-headers and two-column rows; keys are drawn as small rounded "kbd" chips. Then add the key handling.
- [ ] **Step 4:** Run `cargo test -p tlstack-gui`. Expected: PASS.
- [ ] **Step 5:** Launch the app and check:
  - every shortcut in the table works
  - typing into a DragValue does not trigger single-letter shortcuts
  - `?` and the keyboard icon both open the window
- [ ] **Step 6:** Take screenshots of the empty state, a Dark session with the Mask card open, and a Light session. Save them to `docs/screenshots/` (`gui-empty.png`, `gui-dark.png`, `gui-light.png`). Add them to the README's GUI section and update the GUI bullet list to the new features: theme switch, menu bar, accordion, scrubber, toasts, recents, and the shortcuts window.
- [ ] **Step 7:** Final gate: run `cargo test --release --workspace` and `cargo clippy --workspace -- -D warnings`. Both must pass.
- [ ] **Step 8:** Commit `gui: shortcuts window, new shortcuts, README screenshots`
