use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    /// Label and hover text of the run button.
    pub(crate) fn run_button_text(&self) -> (&'static str, &'static str) {
        if self.output_mode == OutputMode::SingleImage {
            ("Stack Single Image", "Combine all included frames into one image")
        } else if !self.cfg.write_sequence && !self.enable_video && self.enable_meteor_tiff {
            (
                "Start Meteor Scan",
                "Scan all enabled frames for meteor/sky trails and export a Layered TIFF without writing stacked frames",
            )
        } else {
            ("Start Stacking", "Process all enabled frames with the current sliding-window settings")
        }
    }

    pub(crate) fn show_bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_bar")
            .exact_height(52.0)
            .show(ctx, |ui| {
                let p = palette(ui.visuals());
                ui.horizontal_centered(|ui| {
                    let n = self.input_frames.len();
                    if n > 0 {
                        if icon_button(ui, ph::CARET_LEFT, "Previous frame (Left Arrow)", false).clicked() {
                            self.step_frame(-1);
                        }
                        let name = self
                            .input_frames
                            .get(self.current_frame_idx)
                            .and_then(|f| f.file_name())
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        let excluded = !self.frame_enabled.get(self.current_frame_idx).copied().unwrap_or(true);
                        let mut job = egui::text::LayoutJob::default();
                        let font = egui::FontId::proportional(13.0);
                        job.append(&format!("{}", self.current_frame_idx + 1), 0.0, egui::TextFormat::simple(egui::FontId::proportional(13.5), p.text));
                        job.append(&format!(" / {n}"), 0.0, egui::TextFormat::simple(font.clone(), p.muted));
                        job.append(&format!("  ·  {name}"), 0.0, egui::TextFormat::simple(font.clone(), p.faint));
                        if excluded {
                            job.append("  (excluded)", 0.0, egui::TextFormat::simple(font, p.warn));
                        }
                        ui.scope(|ui| {
                            // Leave room for the next-frame, preview and run buttons in a narrow window.
                            ui.set_max_width((ui.available_width() - 400.0).max(60.0));
                            ui.add(egui::Label::new(job).truncate()).on_hover_text(name);
                        });
                        if icon_button(ui, ph::CARET_RIGHT, "Next frame (Right Arrow)", false).clicked() {
                            self.step_frame(1);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.is_batch_running {
                            let cancel = ui
                                .add(
                                    egui::Button::new(egui::RichText::new(label(ph::STOP, "Cancel")).strong().color(p.error))
                                        .stroke(egui::Stroke::new(1.0_f32, p.error))
                                        .fill(egui::Color32::TRANSPARENT)
                                        .min_size(egui::vec2(0.0, 32.0)),
                                )
                                .on_hover_text("Stop after the current frame");
                            if cancel.clicked() {
                                if let Some(flag) = &self.cancel_flag {
                                    flag.store(true, Ordering::Relaxed);
                                }
                            }
                            let frac = self.progress.as_ref().map(|pr| {
                                self.queue_progress_frac.unwrap_or_else(|| {
                                    if pr.total_outputs > 0 {
                                        pr.completed_outputs as f32 / pr.total_outputs as f32
                                    } else {
                                        0.0
                                    }
                                })
                            });
                            ui.add_space(6.0);
                            ui.add(
                                egui::ProgressBar::new(frac.unwrap_or(0.0))
                                    .desired_width(ui.available_width())
                                    .show_percentage()
                                    .text(egui::RichText::new(&self.status_line).small())
                                    .animate(frac.is_none()),
                            );
                            return;
                        }

                        let can_run = self.enabled_frame_count() > 0 && !self.is_previewing;
                        let (run_label, run_tip) = self.run_button_text();
                        if primary_button(ui, ph::PLAY, run_label, can_run).on_hover_text(run_tip).clicked() {
                            self.start_batch_stack();
                        }
                        let mut prev_job = egui::text::LayoutJob::default();
                        let prev_text = if self.is_previewing { "Stacking Preview…" } else { "Preview Window" };
                        prev_job.append(prev_text, 0.0, egui::TextFormat::simple(egui::FontId::proportional(13.0), p.text));
                        prev_job.append("  Space", 0.0, egui::TextFormat::simple(egui::FontId::proportional(11.0), p.faint));
                        let mut prev_tip =
                            "Stack a single window around the current frame for before/after inspection".to_string();
                        if self.output_mode == OutputMode::SingleImage {
                            prev_tip.push_str(&format!(
                                "\nUses only {} frames; the final image uses all {}",
                                self.preview_window_original_indices().len(),
                                self.enabled_frame_count()
                            ));
                        }
                        if !self.preview_stats.is_empty() {
                            prev_tip.push_str(&format!("\nLast: {}", self.preview_stats));
                        }
                        if ui
                            .add_enabled(can_run, egui::Button::new(prev_job).min_size(egui::vec2(0.0, 32.0)))
                            .on_hover_text(prev_tip)
                            .clicked()
                        {
                            self.request_preview_stack();
                        }
                        ui.add_space(10.0);

                        if n > 0 {
                            let window = self.preview_window_original_indices();
                            let range = match (window.iter().min(), window.iter().max()) {
                                (Some(&a), Some(&b)) => a..b + 1,
                                _ => 0..0,
                            };
                            let excluded: Vec<bool> = self.frame_enabled.iter().map(|e| !e).collect();
                            let keyframes = self.keyframe_frame_indices();
                            if let Some(i) =
                                crate::ui::scrubber::scrubber(ui, self.current_frame_idx, n, range, &excluded, &keyframes)
                            {
                                self.select_frame(i);
                            }
                        }
                    });
                });
            });
    }
}
