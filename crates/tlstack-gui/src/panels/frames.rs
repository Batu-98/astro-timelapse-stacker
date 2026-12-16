use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_frames_panel(&mut self, ctx: &egui::Context) {
        if !self.show_frames_panel || self.input_frames.is_empty() {
            return;
        }
        let window_set = self.preview_window_original_indices();
        let enabled_cnt = self.enabled_frame_count();
        let total_cnt = self.input_frames.len();

        egui::SidePanel::right("frames_panel")
            .default_width(245.0)
            .min_width(195.0)
            .max_width(380.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong(format!("Frames ({enabled_cnt}/{total_cnt})"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Hide Frames panel")
                            .clicked()
                        {
                            self.show_frames_panel = false;
                        }
                        if let Some(dir) = self.input_dir.clone() {
                            if ui
                                .add_enabled(!self.is_batch_running, egui::Button::new("↻").small())
                                .on_hover_text("Rescan input folder for new or removed frames")
                                .clicked()
                            {
                                self.load_input_dir(dir);
                            }
                        }
                    });
                });

                // Search / filter input
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.frame_filter)
                            .hint_text("Filter filename...")
                            .desired_width(ui.available_width() - 26.0),
                    );
                    if !self.frame_filter.is_empty() && ui.small_button("×").clicked() {
                        self.frame_filter.clear();
                    }
                });

                // Bulk enable/disable controls
                ui.horizontal(|ui| {
                    let can_edit = !self.is_batch_running;
                    if ui
                        .add_enabled(can_edit, egui::Button::new("All").small())
                        .on_hover_text("Enable all frames for stacking")
                        .clicked()
                    {
                        self.frame_enabled.fill(true);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new("None").small())
                        .on_hover_text("Disable all frames")
                        .clicked()
                    {
                        self.frame_enabled.fill(false);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new("Invert").small())
                        .on_hover_text("Invert enabled/disabled selection")
                        .clicked()
                    {
                        for en in &mut self.frame_enabled {
                            *en = !*en;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("[W] = active window")
                                .small()
                                .color(egui::Color32::from_rgb(120, 210, 175)),
                        );
                    });
                });
                ui.separator();

                // Build filtered index list
                let filter_lc = self.frame_filter.trim().to_lowercase();
                let filtered: Vec<usize> = (0..self.input_frames.len())
                    .filter(|&i| {
                        if filter_lc.is_empty() {
                            return true;
                        }
                        self.input_frames[i]
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|name| name.to_lowercase().contains(&filter_lc))
                            .unwrap_or(false)
                    })
                    .collect();

                let mut clicked_frame: Option<usize> = None;
                let row_h = 22.0;
                let footer_h = 26.0;
                let scroll_h = (ui.available_height() - footer_h).max(80.0);

                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, filtered.len(), |ui, row_range| {
                        for row_pos in row_range {
                            let idx = filtered[row_pos];
                            let is_current = idx == self.current_frame_idx;
                            let in_window = window_set.contains(&idx);
                            let name = self.input_frames[idx]
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("?");
                            let size_str = self
                                .frame_sizes_bytes
                                .get(idx)
                                .copied()
                                .flatten()
                                .map(format_bytes);

                            let bg = if is_current {
                                egui::Color32::from_rgba_unmultiplied(37, 99, 235, 85)
                            } else if in_window {
                                egui::Color32::from_rgba_unmultiplied(34, 197, 94, 28)
                            } else {
                                egui::Color32::TRANSPARENT
                            };

                            egui::Frame::NONE
                                .fill(bg)
                                .corner_radius(3.0)
                                .inner_margin(egui::Margin::symmetric(3, 1))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(en) = self.frame_enabled.get_mut(idx) {
                                            ui.add_enabled(
                                                !self.is_batch_running,
                                                egui::Checkbox::without_text(en),
                                            )
                                            .on_hover_text("Include or exclude this frame from stacking");
                                        }
                                        let enabled =
                                            self.frame_enabled.get(idx).copied().unwrap_or(true);
                                        let label_col = if !enabled {
                                            egui::Color32::from_gray(105)
                                        } else if is_current {
                                            egui::Color32::WHITE
                                        } else {
                                            egui::Color32::from_gray(215)
                                        };
                                        let tag = if in_window { "W" } else { " " };
                                        let row_text = egui::RichText::new(format!(
                                            "{:>3} {} {}",
                                            idx + 1,
                                            tag,
                                            name
                                        ))
                                        .small()
                                        .monospace()
                                        .color(label_col);
                                        let label_resp = ui
                                            .add(
                                                egui::Label::new(row_text)
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(match &size_str {
                                                Some(sz) => format!(
                                                    "#{} — {} ({}){}",
                                                    idx + 1,
                                                    name,
                                                    sz,
                                                    if in_window {
                                                        "\nIn current preview window"
                                                    } else {
                                                        ""
                                                    }
                                                ),
                                                None => format!("#{} — {}", idx + 1, name),
                                            });
                                        if label_resp.clicked() {
                                            clicked_frame = Some(idx);
                                        }
                                    });
                                });
                        }
                    });

                if let Some(idx) = clicked_frame {
                    self.select_frame(idx);
                }

                ui.separator();
                let footer_text = if enabled_cnt < self.cfg.window_size {
                    egui::RichText::new(format!(
                        "Need >= {} active frames (have {})",
                        self.cfg.window_size, enabled_cnt
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(250, 180, 90))
                } else {
                    match plan_windows(
                        enabled_cnt,
                        self.cfg.window_size,
                        self.cfg.stride,
                        self.cfg.edge_handling,
                    ) {
                        Ok(w) => egui::RichText::new(format!(
                            "N={} stride={} -> {} output frame(s)",
                            self.cfg.window_size,
                            self.cfg.stride,
                            w.len()
                        ))
                        .small()
                        .weak(),
                        Err(_) => egui::RichText::new("Adjust window settings").small().weak(),
                    }
                };
                ui.label(footer_text);
            });
    }

}
