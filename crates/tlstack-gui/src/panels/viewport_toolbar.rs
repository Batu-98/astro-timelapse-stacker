use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_viewport_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("viewport_toolbar")
            .exact_height(36.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let can_reset_session = !self.input_frames.is_empty()
                        && !self.is_batch_running
                        && !self.is_previewing;
                    if ui
                        .add_enabled(can_reset_session, egui::Button::new(crate::ui::icons::label(crate::ui::icons::ph::FILE_PLUS, "New Session")))
                        .on_hover_text("Clear loaded frames, sky mask, and preview to start fresh")
                        .clicked()
                    {
                        self.new_session();
                    }
                    ui.separator();

                    if ui.button(crate::ui::icons::label(crate::ui::icons::ph::CORNERS_OUT, "Fit")).on_hover_text("Fit image to viewport (F)").clicked() {
                        self.zoom = 1.0;
                        self.pan = egui::Vec2::ZERO;
                    }
                    if ui
                        .button("100%")
                        .on_hover_text("True 1:1 native pixel zoom (1)")
                        .clicked()
                    {
                        self.zoom = match self.current_fit_img_scale(ctx) {
                            Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                            _ => 2.0,
                        };
                    }
                    let zoom_pct = match self.current_fit_img_scale(ctx) {
                        Some(fit) => fit * self.zoom * 100.0,
                        None => self.zoom * 100.0,
                    };
                    ui.label(egui::RichText::new(format!("{:.0}%", zoom_pct)).small());
                    ui.separator();

                    ui.label("View EV:")
                        .on_hover_text("Preview-only display brightness boost (does not affect saved output)");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.preview_exposure, -2.0..=4.0)
                                .fixed_decimals(1),
                        )
                        .changed()
                    {
                        self.textures_dirty = true;
                    }
                    if self.preview_exposure.abs() > 0.01
                        && ui
                            .small_button("0")
                            .on_hover_text("Reset View EV to 0.0")
                            .clicked()
                    {
                        self.preview_exposure = 0.0;
                        self.textures_dirty = true;
                    }

                    if self.stacked_tex.is_some() {
                        ui.separator();
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Original,
                            "Original",
                        )
                        .on_hover_text("Show unstacked reference frame");
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Split,
                            "Split",
                        )
                        .on_hover_text("Before/After split — drag yellow line on image (Space cycles)");
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Stacked,
                            "Stacked",
                        )
                        .on_hover_text("Show full stacked preview");
                        ui.checkbox(&mut self.show_stars_overlay, "Stars")
                            .on_hover_text("Overlay detected alignment stars on preview");
                        if ui
                            .small_button("×")
                            .on_hover_text("Clear stacked preview")
                            .clicked()
                        {
                            self.stacked_preview = None;
                            self.stacked_tex = None;
                            self.preview_stars.clear();
                            self.view_mode = PreviewViewMode::Original;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.theme_switch(ui);
                        ui.separator();
                        let _ = ui.small_button("?").on_hover_text(
                            "Keyboard Shortcuts:\n\
                             ← / → : Previous / Next frame\n\
                             Space : Preview window / cycle Original-Split-Stacked\n\
                             F / 1 : Fit / 100% zoom (or double-click)\n\
                             P / B / E / H : Pan / Paint Sky / Erase Ground / Horizon Line\n\
                             [ / ] : Decrease / Increase brush size\n\
                             M : Toggle Sky Mask overlay\n\
                             Ctrl+Z : Undo last Sky Mask edit\n\
                             Middle/Right-drag : Pan with any tool",
                        );
                        if !self.input_frames.is_empty() {
                            let label = format!(
                                "Frames ({}/{})",
                                self.enabled_frame_count(),
                                self.input_frames.len()
                            );
                            ui.toggle_value(&mut self.show_frames_panel, label)
                                .on_hover_text("Show/hide frame list panel");
                        }
                        if let Some(mem) = self.cached_mem {
                            ui.label(
                                egui::RichText::new(format!(
                                    "RAM: {:.0} MB (peak {:.0} MB)",
                                    mem.rss_mb, mem.peak_rss_mb
                                ))
                                .small()
                                .weak(),
                            );
                        }
                    });
                });
            });
    }
}
