use crate::prelude::*;

/// (group, keys, action) — drives the shortcuts window.
pub(crate) const SHORTCUTS: &[(&str, &str, &str)] = &[
    ("Navigation", "← / →", "Previous / next frame"),
    ("Navigation", "Space", "Preview window (then cycle views)"),
    ("Navigation", "F", "Fit image to viewport"),
    ("Navigation", "1", "1:1 pixel zoom"),
    ("Navigation", "V", "Cycle Original / Split / Stacked"),
    ("Navigation", "L", "Show / hide frames panel"),
    ("Navigation", "S", "Show / hide alignment stars"),
    ("Navigation", "M", "Show / hide sky mask overlay"),
    ("Navigation", "Double-click", "Fit image / 100% (Pan tool)"),
    ("Navigation", "Middle-drag / Right-drag", "Pan with any tool"),
    ("Frames", "Shift+click", "Include / exclude a range (on the checkboxes)"),
    ("Frames", "Right-click", "Exclude before / after, include only this frame"),
    ("Crop", "C", "Open / finish the crop"),
    ("Crop", "Enter / Esc", "Keep / undo the crop while the tool is open"),
    ("Mask", "P", "Pan"),
    ("Mask", "B", "Paint sky"),
    ("Mask", "E", "Erase ground"),
    ("Mask", "H", "Horizon line"),
    ("Mask", "[ / ]", "Smaller / larger brush"),
    ("Mask", "Ctrl+Z", "Undo sky mask edit, or layer edit while the mask layers are open"),
    ("Mask", "Ctrl+Y / Ctrl+Shift+Z", "Redo mask layer edit"),
    ("File", "Ctrl+N", "New session"),
    ("File", "Ctrl+O", "Open input folder"),
    ("File", "Ctrl+S", "Save preset as…"),
    ("File", "?", "This list"),
    ("Sliders", "Double-click", "Reset an adjustment or mask slider"),
];

pub(crate) fn next_view(m: PreviewViewMode) -> PreviewViewMode {
    match m {
        PreviewViewMode::Original => PreviewViewMode::Split,
        PreviewViewMode::Split => PreviewViewMode::Stacked,
        PreviewViewMode::Stacked => PreviewViewMode::Original,
    }
}

/// Windows and dialogs that Esc closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialog {
    Overwrite,
    Memory,
    FoundMask,
    CatalogLicence,
    Settings,
    CatalogOffer,
    Shortcuts,
    About,
}

impl TlStackApp {
    /// The open window or dialog that Esc closes next: questions first, then plain windows.
    pub(crate) fn top_dialog(&self) -> Option<Dialog> {
        [
            (self.overwrite_dialog.is_some(), Dialog::Overwrite),
            (self.memory_dialog.is_some(), Dialog::Memory),
            (self.found_mask.is_some(), Dialog::FoundMask),
            (self.show_settings && self.show_catalog_licence, Dialog::CatalogLicence),
            (self.show_settings, Dialog::Settings),
            (self.show_catalog_offer, Dialog::CatalogOffer),
            (self.show_shortcuts, Dialog::Shortcuts),
            (self.show_about, Dialog::About),
        ]
        .into_iter()
        .find_map(|(open, dialog)| open.then_some(dialog))
    }

    /// Closes the topmost dialog the way its Cancel button does.
    fn close_top_dialog(&mut self) {
        match self.top_dialog() {
            Some(Dialog::Overwrite) => self.overwrite_dialog = None,
            Some(Dialog::Memory) => self.memory_dialog = None,
            Some(Dialog::FoundMask) => self.found_mask = None,
            Some(Dialog::CatalogLicence) => self.show_catalog_licence = false,
            Some(Dialog::Settings) => self.show_settings = false,
            Some(Dialog::CatalogOffer) => self.answer_catalog_offer(false),
            Some(Dialog::Shortcuts) => self.show_shortcuts = false,
            Some(Dialog::About) => self.show_about = false,
            None => {}
        }
    }

    pub(crate) fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        let left_text_field = std::mem::replace(&mut self.had_keyboard_focus, ctx.wants_keyboard_input());
        if ctx.wants_keyboard_input() {
            return;
        }
        let mut do_prev = false;
        let mut do_next = false;
        let mut do_fit = false;
        let mut do_100 = false;
        let mut do_space = false;
        let (mut do_crop, mut do_keep_crop) = (false, false);
        let mut do_undo_mask = false;
        let mut do_redo_layers = false;
        let mut do_toggle_mask = false;
        let mut set_tool: Option<CanvasTool> = None;
        let mut brush_delta: f32 = 0.0;
        let (mut do_new, mut do_open, mut do_save) = (false, false, false);
        let (mut do_frames, mut do_stars, mut do_view, mut do_help, mut do_esc) = (false, false, false, false, false);

        ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            if cmd && i.key_pressed(egui::Key::Z) {
                if i.modifiers.shift {
                    do_redo_layers = true;
                } else {
                    do_undo_mask = true;
                }
            }
            if cmd && i.key_pressed(egui::Key::Y) {
                do_redo_layers = true;
            }
            if cmd && i.key_pressed(egui::Key::N) {
                do_new = true;
            }
            if cmd && i.key_pressed(egui::Key::O) {
                do_open = true;
            }
            if cmd && i.key_pressed(egui::Key::S) {
                do_save = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                do_esc = true;
            }
            // Layout-independent: '?' is Shift+/ on US but Shift+* on Turkish Q.
            if i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == "?")) {
                do_help = true;
            }
            if !cmd && !i.modifiers.alt {
                if i.key_pressed(egui::Key::ArrowLeft) {
                    do_prev = true;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    do_next = true;
                }
                if i.key_pressed(egui::Key::C) {
                    do_crop = true;
                }
                if i.key_pressed(egui::Key::Enter) {
                    do_keep_crop = true;
                }
                if i.key_pressed(egui::Key::F) {
                    do_fit = true;
                }
                if i.key_pressed(egui::Key::Num1) {
                    do_100 = true;
                }
                if i.key_pressed(egui::Key::Space) {
                    do_space = true;
                }
                if i.key_pressed(egui::Key::M) {
                    do_toggle_mask = true;
                }
                if i.key_pressed(egui::Key::L) {
                    do_frames = true;
                }
                if i.key_pressed(egui::Key::S) && !i.modifiers.shift {
                    do_stars = true;
                }
                if i.key_pressed(egui::Key::V) {
                    do_view = true;
                }
                if i.key_pressed(egui::Key::P) {
                    set_tool = Some(CanvasTool::Pan);
                } else if i.key_pressed(egui::Key::B) {
                    set_tool = Some(CanvasTool::PaintSky);
                } else if i.key_pressed(egui::Key::E) {
                    set_tool = Some(CanvasTool::EraseGround);
                } else if i.key_pressed(egui::Key::H) {
                    set_tool = Some(CanvasTool::HorizonLine);
                }
            }
            // Many layouts (Turkish Q, German) type the brackets with AltGr, which Windows can
            // report as Ctrl+Alt.
            if cmd == i.modifiers.alt {
                if i.key_pressed(egui::Key::OpenBracket) {
                    brush_delta -= 0.01;
                }
                if i.key_pressed(egui::Key::CloseBracket) {
                    brush_delta += 0.01;
                }
            }
        });

        // While the card with the mask layers is open, undo / redo belong to them, also when the
        // selected layer has nothing to drag. The sky mask is not in sight then.
        let layers_have_focus =
            self.tool == CanvasTool::EditLayer || self.open_section == Some(crate::panels::sidebar::Section::Develop);
        if do_redo_layers && layers_have_focus {
            self.redo_layers();
        }
        if do_undo_mask && layers_have_focus {
            self.undo_layers();
        } else if do_undo_mask {
            self.undo_mask();
        }
        let idle = !self.is_batch_running;
        if do_new && idle {
            self.new_session();
        }
        if do_open && idle {
            self.open_input_dialog();
        }
        if do_save {
            self.save_preset_dialog();
        }
        if do_help {
            self.show_shortcuts = !self.show_shortcuts;
        }
        // Esc in a text field or an open list only leaves that.
        if do_esc && !left_text_field && !ctx.memory(|m| m.any_popup_open()) {
            if self.top_dialog().is_some() {
                self.close_top_dialog();
            } else {
                self.cancel_crop();
            }
        }
        if self.top_dialog().is_none() {
            if self.crop_before.is_some() && (do_crop || do_keep_crop) {
                self.finish_crop();
            } else if do_crop {
                self.open_crop_tool();
            }
        }
        if do_frames && !self.input_frames.is_empty() {
            self.show_frames_panel = !self.show_frames_panel;
        }
        if do_stars {
            self.show_stars_overlay = !self.show_stars_overlay;
        }
        if do_view && self.stacked_tex.is_some() {
            self.view_mode = next_view(self.view_mode);
        }
        if do_prev {
            self.step_frame(-1);
        }
        if do_next {
            self.step_frame(1);
        }
        if do_fit {
            self.fit_view();
        }
        if do_100 {
            self.actual_pixels_view(ctx);
        }
        if do_space {
            if self.stacked_tex.is_some() {
                self.view_mode = match self.view_mode {
                    PreviewViewMode::Split => PreviewViewMode::Stacked,
                    PreviewViewMode::Stacked => PreviewViewMode::Original,
                    PreviewViewMode::Original => PreviewViewMode::Split,
                };
            } else if !self.input_frames.is_empty() && !self.is_previewing && !self.is_batch_running
            {
                self.request_preview_stack();
            }
        }
        if do_toggle_mask {
            self.show_mask_overlay = !self.show_mask_overlay;
        }
        match set_tool {
            // P only switches to Pan; it never opens the Mask card.
            Some(CanvasTool::Pan) => self.tool = CanvasTool::Pan,
            // B / E / H open the Mask card (and its floating toolbar), then pick the tool.
            Some(t) => self.select_mask_tool(t),
            None => {}
        }
        if brush_delta.abs() > 0.0 && self.tool == CanvasTool::EditLayer {
            // [ and ] size the layer brush, not the sky-mask brush.
            self.layer_brush_radius = (self.layer_brush_radius + brush_delta).clamp(0.01, 0.30);
        } else if brush_delta.abs() > 0.0 && self.cfg.stack.ground_mode != GroundMode::AllSky {
            let tool = if self.tool == CanvasTool::Pan { CanvasTool::PaintSky } else { self.tool };
            self.select_mask_tool(tool);
            self.brush_radius_norm = (self.brush_radius_norm + brush_delta).clamp(0.01, 0.20);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_table_has_no_duplicate_keys() {
        let mut seen = std::collections::HashSet::new();
        for (group, keys, _) in SHORTCUTS {
            assert!(seen.insert((*group, *keys)), "duplicate {group} / {keys}");
        }
    }

    #[test]
    fn brackets_size_the_brush_with_and_without_altgr() {
        let altgr = egui::Modifiers { ctrl: true, alt: true, command: true, ..Default::default() };
        let press = |key, modifiers| {
            let mut app = TlStackApp::new_for_test();
            app.tool = CanvasTool::EditLayer;
            app.layer_brush_radius = 0.10;
            let ctx = egui::Context::default();
            let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            let input = egui::RawInput { modifiers, events: vec![event], ..Default::default() };
            let _ = ctx.run(input, |ctx| app.handle_keyboard_shortcuts(ctx));
            app
        };
        for modifiers in [egui::Modifiers::NONE, altgr] {
            let smaller = press(egui::Key::OpenBracket, modifiers).layer_brush_radius;
            let larger = press(egui::Key::CloseBracket, modifiers).layer_brush_radius;
            assert!((smaller - 0.09).abs() < 1e-6 && (larger - 0.11).abs() < 1e-6, "{modifiers:?}: {smaller} {larger}");
        }
        // Ctrl or Alt alone is not AltGr, and AltGr does not trigger the letter shortcuts.
        assert_eq!(press(egui::Key::OpenBracket, egui::Modifiers::CTRL).layer_brush_radius, 0.10);
        assert_eq!(press(egui::Key::OpenBracket, egui::Modifiers::ALT).layer_brush_radius, 0.10);
        assert!(press(egui::Key::P, altgr).tool == CanvasTool::EditLayer);
    }

    #[test]
    fn view_cycle_order() {
        assert!(next_view(PreviewViewMode::Original) == PreviewViewMode::Split);
        assert!(next_view(PreviewViewMode::Split) == PreviewViewMode::Stacked);
        assert!(next_view(PreviewViewMode::Stacked) == PreviewViewMode::Original);
    }
}
