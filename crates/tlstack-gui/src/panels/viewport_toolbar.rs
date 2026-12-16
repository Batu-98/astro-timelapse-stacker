use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_viewport_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("viewport_toolbar")
            .exact_height(36.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if ui.button(crate::ui::icons::label(crate::ui::icons::ph::CORNERS_OUT, "Fit")).on_hover_text("Fit image to viewport (F)").clicked() {
                        self.fit_view();
                    }
                    if ui
                        .button("100%")
                        .on_hover_text("True 1:1 native pixel zoom (1)")
                        .clicked()
                    {
                        self.actual_pixels_view(ctx);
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
                        if !self.input_frames.is_empty() {
                            let label = format!(
                                "Frames ({}/{})",
                                self.enabled_frame_count(),
                                self.input_frames.len()
                            );
                            ui.toggle_value(&mut self.show_frames_panel, label)
                                .on_hover_text("Show/hide frame list panel");
                        }
                    });
                });
            });
    }
}
