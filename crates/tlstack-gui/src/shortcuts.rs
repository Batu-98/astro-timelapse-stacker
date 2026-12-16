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
            self.zoom = 1.0;
            self.pan = egui::Vec2::ZERO;
        }
        if do_100 {
            self.zoom = match self.current_fit_img_scale(ctx) {
                Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                _ => 2.0,
            };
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
        if let Some(t) = set_tool {
            if t == CanvasTool::Pan || self.cfg.stack.ground_mode != GroundMode::AllSky {
                self.tool = t;
            }
        }
        if brush_delta.abs() > 0.0 {
            self.brush_radius_norm = (self.brush_radius_norm + brush_delta).clamp(0.01, 0.20);
        }
    }

}
