use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let mut do_prev = false;
        let mut do_next = false;
        let mut do_fit = false;
        let mut do_100 = false;
        let mut do_space = false;
        let mut do_undo_mask = false;
        let mut do_toggle_mask = false;
        let mut set_tool: Option<CanvasTool> = None;
        let mut brush_delta: f32 = 0.0;

        ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            if cmd && i.key_pressed(egui::Key::Z) {
                do_undo_mask = true;
            }
            if !cmd && !i.modifiers.alt {
                if i.key_pressed(egui::Key::ArrowLeft) {
                    do_prev = true;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    do_next = true;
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
                if i.key_pressed(egui::Key::P) {
                    set_tool = Some(CanvasTool::Pan);
                } else if i.key_pressed(egui::Key::B) {
                    set_tool = Some(CanvasTool::PaintSky);
                } else if i.key_pressed(egui::Key::E) {
                    set_tool = Some(CanvasTool::EraseGround);
                } else if i.key_pressed(egui::Key::H) {
                    set_tool = Some(CanvasTool::HorizonLine);
                }
                if i.key_pressed(egui::Key::OpenBracket) {
                    brush_delta -= 0.01;
                }
                if i.key_pressed(egui::Key::CloseBracket) {
                    brush_delta += 0.01;
                }
            }
        });

        if do_undo_mask {
            self.undo_mask();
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
        if brush_delta.abs() > 0.0 && self.cfg.stack.ground_mode != GroundMode::AllSky {
            let tool = if self.tool == CanvasTool::Pan { CanvasTool::PaintSky } else { self.tool };
            self.select_mask_tool(tool);
            self.brush_radius_norm = (self.brush_radius_norm + brush_delta).clamp(0.01, 0.20);
        }
    }

}
