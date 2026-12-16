use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_bar")
            .exact_height(86.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    if !self.input_frames.is_empty() {
                        let max_idx = self.input_frames.len() - 1;
                        if ui
                            .add_enabled(
                                self.current_frame_idx > 0,
                                egui::Button::new("◀").small(),
                            )
                            .on_hover_text("Previous frame (Left Arrow)")
                            .clicked()
                        {
                            self.step_frame(-1);
                        }
                        let mut disp = self.current_frame_idx + 1;
                        let resp = ui.add(
                            egui::Slider::new(&mut disp, 1..=(max_idx + 1))
                                .show_value(true)
                                .text(format!("/ {}", max_idx + 1)),
                        );
                        if resp.changed() {
                            self.select_frame(disp - 1);
                        }
                        if ui
                            .add_enabled(
                                self.current_frame_idx < max_idx,
                                egui::Button::new("▶").small(),
                            )
                            .on_hover_text("Next frame (Right Arrow)")
                            .clicked()
                        {
                            self.step_frame(1);
                        }
                        if let Some(p) = self.input_frames.get(self.current_frame_idx) {
                            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                                let disabled_tag = if !self
                                    .frame_enabled
                                    .get(self.current_frame_idx)
                                    .copied()
                                    .unwrap_or(true)
                                {
                                    " (excluded)"
                                } else {
                                    ""
                                };
                                ui.label(
                                    egui::RichText::new(format!("{name}{disabled_tag}")).weak(),
                                );
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.is_batch_running {
                            if ui
                                .button(
                                    egui::RichText::new("Cancel Batch")
                                        .color(egui::Color32::from_rgb(255, 110, 110))
                                        .strong(),
                                )
                                .clicked()
                            {
                                if let Some(flag) = &self.cancel_flag {
                                    flag.store(true, Ordering::Relaxed);
                                }
                            }
                        } else {
                            let has_active = self.enabled_frame_count() > 0;
                            let can_run = has_active && !self.is_previewing;
                            let is_meteor_only = !self.cfg.write_sequence
                                && !self.enable_video
                                && self.enable_meteor_tiff;
                            let run_label = if is_meteor_only {
                                "Start Meteor Scan"
                            } else {
                                "Start Batch Stack"
                            };
                            let run_tip = if is_meteor_only {
                                "Scan all enabled frames for meteor/sky trails and export a Layered TIFF without writing stacked frames"
                            } else {
                                "Process all enabled frames with current sliding-window settings"
                            };
                            if ui
                                .add_enabled(
                                    can_run,
                                    egui::Button::new(
                                        egui::RichText::new(run_label)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(37, 99, 235)),
                                )
                                .on_hover_text(run_tip)
                                .clicked()
                            {
                                self.start_batch_stack();
                            }

                            if ui
                                .add_enabled(
                                    can_run,
                                    egui::Button::new(if self.is_previewing {
                                        "Stacking Preview..."
                                    } else {
                                        "Preview Window"
                                    }),
                                )
                                .on_hover_text("Stack a single window around the current frame for Before/After inspection (Space)")
                                .clicked()
                            {
                                self.request_preview_stack();
                            }
                        }
                    });
                });

                ui.add_space(4.0);
                if let Some(p) = &self.progress {
                    let frac = self.queue_progress_frac.unwrap_or_else(|| {
                        if p.total_outputs > 0 {
                            p.completed_outputs as f32 / p.total_outputs as f32
                        } else {
                            0.0
                        }
                    });
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .show_percentage()
                            .text(&self.status_line),
                    );
                } else {
                    let idle_text = if self.status_line.is_empty() { &self.preview_stats } else { &self.status_line };
                    ui.label(egui::RichText::new(idle_text).small().weak());
                }
            });
    }
}
