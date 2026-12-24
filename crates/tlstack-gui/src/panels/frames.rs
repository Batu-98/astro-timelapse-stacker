use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn show_frames_panel(&mut self, ctx: &egui::Context) {
        if !self.show_frames_panel || self.input_frames.is_empty() {
            return;
        }
        let window_set = self.preview_window_original_indices();
        let enabled_cnt = self.enabled_frame_count();
        let total_cnt = self.input_frames.len();
        // The preview window is centred on the enabled frame nearest the current one; that frame is the reference.
        let ref_idx = (0..total_cnt)
            .filter(|&i| self.frame_enabled.get(i).copied().unwrap_or(true))
            .min_by_key(|&i| i.abs_diff(self.current_frame_idx));

        egui::SidePanel::right("frames_panel")
            .default_width(200.0)
            .min_width(180.0)
            .max_width(480.0)
            .resizable(true)
            .show(ctx, |ui| {
                let p = palette(ui.visuals());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(ph::FILM_STRIP).size(16.0).color(p.muted));
                    ui.strong("Frames");
                    ui.label(egui::RichText::new(format!("{enabled_cnt} / {total_cnt}")).small().color(p.faint));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, ph::X, "Hide frames panel (L)", false).clicked() {
                            self.show_frames_panel = false;
                        }
                        if let Some(dir) = self.input_dir.clone() {
                            if ui
                                .add_enabled_ui(!self.is_batch_running, |ui| {
                                    icon_button(ui, ph::ARROWS_CLOCKWISE, "Rescan input folder for new or removed frames", false)
                                })
                                .inner
                                .clicked()
                            {
                                self.load_input_dir(dir);
                            }
                        }
                    });
                });

                ui.horizontal(|ui| {
                    let can_edit = !self.is_batch_running;
                    let has_filter = !self.frame_filter.is_empty();
                    // Exactly what the buttons take: a row wider than the panel would push it to its
                    // widest size and hold it there.
                    let buttons = if has_filter { 3.0 } else { 2.0 };
                    let button_w = 16.0 + 2.0 * ui.spacing().button_padding.x;
                    let reserve = buttons * (button_w.max(28.0) + ui.spacing().item_spacing.x) + 10.0;
                    ui.add(
                        egui::TextEdit::singleline(&mut self.frame_filter)
                            .hint_text(format!("{}  Filter", ph::MAGNIFYING_GLASS))
                            .desired_width((ui.available_width() - reserve).max(40.0)),
                    );
                    if has_filter && icon_button(ui, ph::X, "Clear filter", false).clicked() {
                        self.frame_filter.clear();
                    }
                    ui.add_enabled_ui(can_edit, |ui| {
                        let all_on = self.frame_enabled.iter().all(|&e| e);
                        if icon_button(
                            ui,
                            ph::CHECKS,
                            if all_on { "Exclude all frames" } else { "Include all frames" },
                            false,
                        )
                        .clicked()
                        {
                            self.frame_enabled.fill(!all_on);
                        }
                        if icon_button(ui, ph::SWAP, "Invert included / excluded", false).clicked() {
                            for en in &mut self.frame_enabled {
                                *en = !*en;
                            }
                        }
                    });
                });
                ui.add_space(2.0);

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
                let row_h = 26.0;
                let footer_h = 40.0;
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

                            let enabled = self.frame_enabled.get(idx).copied().unwrap_or(true);
                            let is_ref = Some(idx) == ref_idx;
                            let bg = if is_current {
                                p.accent_weak
                            } else if in_window {
                                p.accent_weak.gamma_multiply(0.45)
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            let stroke = if is_ref {
                                egui::Stroke::new(1.0_f32, p.accent)
                            } else {
                                egui::Stroke::NONE
                            };
                            ui.scope(|ui| {
                                if !enabled {
                                    ui.multiply_opacity(0.45);
                                }
                                egui::Frame::new()
                                    .fill(bg)
                                    .stroke(stroke)
                                    .corner_radius(egui::CornerRadius::same(5))
                                    .inner_margin(egui::Margin::symmetric(4, 1))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            if let Some(en) = self.frame_enabled.get_mut(idx) {
                                                ui.add_enabled(!self.is_batch_running, egui::Checkbox::without_text(en))
                                                    .on_hover_text("Include or exclude this frame from stacking");
                                            }
                                            ui.label(
                                                egui::RichText::new(format!("{:>3}", idx + 1))
                                                    .monospace()
                                                    .small()
                                                    .color(p.faint),
                                            );
                                            let name_col = if is_current { p.text } else { p.muted };
                                            let hover = match &size_str {
                                                Some(sz) => format!("#{} — {name} ({sz})", idx + 1),
                                                None => format!("#{} — {name}", idx + 1),
                                            };
                                            // The name stays left-aligned like every other row; the REF badge
                                            // follows it, so the name is cut short to leave room for the badge.
                                            let badge_w = if is_ref { 34.0 } else { 0.0 };
                                            let name_w = (ui.available_width() - badge_w).max(20.0);
                                            let name_resp = ui
                                                .scope(|ui| {
                                                    ui.set_max_width(name_w);
                                                    ui.add(
                                                        egui::Label::new(egui::RichText::new(name).color(name_col))
                                                            .truncate()
                                                            .sense(egui::Sense::click()),
                                                    )
                                                })
                                                .inner;
                                            if name_resp.on_hover_text(&hover).clicked() {
                                                clicked_frame = Some(idx);
                                            }
                                            if is_ref {
                                                ui.label(egui::RichText::new("REF").small().strong().color(p.accent))
                                                    .on_hover_text("Alignment reference of the preview window");
                                            }
                                        });
                                    });
                            });
                        }
                    });

                if let Some(idx) = clicked_frame {
                    self.select_frame(idx);
                }

                ui.separator();
                let (footer, warn) = self.frames_footer();
                let footer = egui::RichText::new(footer).small();
                ui.label(if warn { footer.color(palette(ui.visuals()).warn) } else { footer.weak() });
            });
    }

    /// Text under the frame list, and whether it is a warning.
    pub(crate) fn frames_footer(&self) -> (String, bool) {
        let n = self.enabled_frame_count();
        if self.output_mode == OutputMode::SingleImage {
            return match n {
                0 | 1 => ("Need at least 2 frames".into(), true),
                _ => (format!("{n} frames -> 1 image"), false),
            };
        }
        let (size, stride) = (self.cfg.window_size, self.cfg.stride);
        if n < size {
            return (format!("Need >= {size} active frames (have {n})"), true);
        }
        match plan_windows(n, size, stride, self.cfg.edge_handling) {
            Ok(w) => (format!("N={size} stride={stride} -> {} output frame(s)", w.len()), false),
            Err(_) => ("Adjust window settings".into(), false),
        }
    }

}
