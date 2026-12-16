use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_bottom_bar(&mut self, ctx: &egui::Context) {
        let bottom_h = if self.last_run_banner.is_some() {
            116.0
        } else {
            86.0
        };
        egui::TopBottomPanel::bottom("bottom_bar")
            .exact_height(bottom_h)
            .show(ctx, |ui| {
                ui.add_space(4.0);

                // Post-run completion banner with quick actions (Open Output / New Session / Dismiss)
                let mut dismiss_banner = false;
                let mut open_out_dir: Option<PathBuf> = None;
                let mut trigger_new_session = false;
                if let Some(banner) = self.last_run_banner.clone() {
                    let (fill, stroke, text) = match &banner {
                        RunBanner::BatchSuccess {
                            summary,
                            had_warnings,
                            ..
                        }
                        | RunBanner::QueueSuccess {
                            summary,
                            had_warnings,
                        } => {
                            if *had_warnings {
                                (
                                    egui::Color32::from_rgb(56, 42, 16),
                                    egui::Color32::from_rgb(217, 155, 38),
                                    summary.as_str(),
                                )
                            } else {
                                (
                                    egui::Color32::from_rgb(16, 48, 34),
                                    egui::Color32::from_rgb(52, 185, 120),
                                    summary.as_str(),
                                )
                            }
                        }
                        RunBanner::Error(msg) => (
                            egui::Color32::from_rgb(60, 22, 26),
                            egui::Color32::from_rgb(220, 76, 86),
                            msg.as_str(),
                        ),
                    };
                    egui::Frame::NONE
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0_f32, stroke))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(text)
                                            .small()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Dismiss notification")
                                            .clicked()
                                        {
                                            dismiss_banner = true;
                                        }
                                        if !self.is_batch_running
                                            && ui
                                                .small_button("New Session")
                                                .on_hover_text("Clear current frames and start fresh")
                                                .clicked()
                                        {
                                            trigger_new_session = true;
                                        }
                                        if let RunBanner::BatchSuccess { output_dir, .. } = &banner
                                        {
                                            if !output_dir.as_os_str().is_empty()
                                                && ui
                                                    .small_button("Open Output Folder")
                                                    .on_hover_text(output_dir.display().to_string())
                                                    .clicked()
                                            {
                                                open_out_dir = Some(output_dir.clone());
                                            }
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
                if dismiss_banner {
                    self.last_run_banner = None;
                }
                if let Some(dir) = open_out_dir {
                    if let Err(e) = open_in_file_manager(&dir) {
                        self.status_line = e;
                    }
                }
                if trigger_new_session {
                    self.new_session();
                }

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
                    ui.label(egui::RichText::new(&self.status_line).small());
                }
            });
    }
}
