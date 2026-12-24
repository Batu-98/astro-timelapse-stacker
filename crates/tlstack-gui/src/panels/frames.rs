use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::{palette, Palette};
use crate::ui::widgets::*;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum FrameStatusFilter {
    #[default]
    All,
    Included,
    Excluded,
}

#[derive(Clone, Debug, Default)]
struct FramePanelState {
    session_id: u64,
    status: FrameStatusFilter,
    toggle_anchor: Option<usize>,
    last_current_idx: Option<usize>,
    last_scroll_y: f32,
    last_viewport_h: f32,
}

enum RowAction {
    Toggle { idx: usize, shift: bool },
    ExcludeBefore(usize),
    ExcludeAfter(usize),
    IncludeOnly(usize),
    IncludeAll,
    RevealFolder(PathBuf),
}

fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn filter_frame_indices(
    frames: &[PathBuf],
    enabled: &[bool],
    query: &str,
    status: FrameStatusFilter,
) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    // "#4" is frame 4 and nothing else; a bare "4" also finds 14, 40 and names with a 4.
    let exact = q.strip_prefix('#').and_then(|n| n.trim().parse::<usize>().ok());
    (0..frames.len())
        .filter(|&i| {
            let is_on = enabled.get(i).copied().unwrap_or(true);
            let status_ok = match status {
                FrameStatusFilter::All => true,
                FrameStatusFilter::Included => is_on,
                FrameStatusFilter::Excluded => !is_on,
            };
            if !status_ok {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            if let Some(n) = exact {
                return i + 1 == n;
            }
            let name_match = frames[i]
                .file_name()
                .and_then(|s| s.to_str())
                .map(|name| name.to_lowercase().contains(&q))
                .unwrap_or(false);
            name_match || (i + 1).to_string().contains(&q)
        })
        .collect()
}

fn apply_checkbox_toggle(
    enabled: &mut [bool],
    filtered: &[usize],
    idx: usize,
    anchor: Option<usize>,
    shift: bool,
) {
    let Some(cur) = enabled.get(idx).copied() else {
        return;
    };
    let target = !cur;
    if shift {
        if let Some(a) = anchor {
            let (lo, hi) = (a.min(idx), a.max(idx));
            for &i in filtered {
                if (lo..=hi).contains(&i) {
                    if let Some(en) = enabled.get_mut(i) {
                        *en = target;
                    }
                }
            }
            return;
        }
    }
    if let Some(en) = enabled.get_mut(idx) {
        *en = target;
    }
}

fn status_filter_bar(
    ui: &mut egui::Ui,
    p: &Palette,
    status: &mut FrameStatusFilter,
    total: usize,
    enabled_cnt: usize,
    current_idx: usize,
    current_offscreen: bool,
) -> bool {
    let excluded_cnt = total.saturating_sub(enabled_cnt);
    let h = 22.0;
    let jump_w = 24.0;
    let gap = 4.0;
    let total_w = ui.available_width();
    let seg_w_total = (total_w - jump_w - gap).max(60.0);
    let mut jump_clicked = false;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(seg_w_total, h), Sense::hover());
        let painter = ui.painter_at(rect.expand(1.0));
        painter.rect_filled(rect, CornerRadius::same(6), p.field);
        painter.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0_f32, p.line), StrokeKind::Inside);

        let options = [
            (FrameStatusFilter::All, "All", format!("Show all {total} frames")),
            (FrameStatusFilter::Included, "Active", format!("Show included frames ({enabled_cnt})")),
            (FrameStatusFilter::Excluded, "Excl.", format!("Show excluded frames ({excluded_cnt})")),
        ];
        let inner = rect.shrink(2.0);
        let seg_w = inner.width() / options.len() as f32;
        let font = FontId::proportional(11.5);
        for (i, (opt, label, tip)) in options.iter().enumerate() {
            let seg = Rect::from_min_size(
                Pos2::new(inner.left() + seg_w * i as f32, inner.top()),
                egui::vec2(seg_w, inner.height()),
            );
            let seg_resp = ui.interact(seg, resp.id.with(i), Sense::click());
            if seg_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let selected = *status == *opt;
            if seg_resp.clicked() && !selected {
                *status = *opt;
            }
            if selected {
                painter.rect_filled(seg.shrink(0.5), CornerRadius::same(4), p.card);
                painter.rect_stroke(
                    seg.shrink(0.5),
                    CornerRadius::same(4),
                    Stroke::new(1.0_f32, p.line),
                    StrokeKind::Inside,
                );
            } else if seg_resp.hovered() {
                painter.rect_filled(
                    seg.shrink(0.5),
                    CornerRadius::same(4),
                    ui.visuals().widgets.hovered.weak_bg_fill,
                );
            }
            let color = if selected { p.text } else { p.muted };
            let galley = painter.layout_no_wrap((*label).to_string(), font.clone(), color);
            let pos = seg.center() - galley.size() / 2.0;
            if selected {
                painter.galley(pos + egui::vec2(0.35, 0.0), galley.clone(), color);
            }
            painter.galley(pos, galley, color);
            seg_resp.on_hover_text(tip);
        }

        let (j_rect, j_resp) = ui.allocate_exact_size(egui::vec2(jump_w, h), Sense::click());
        if j_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let j_fill = if j_resp.hovered() {
            ui.visuals().widgets.hovered.weak_bg_fill
        } else if current_offscreen {
            p.accent_weak.gamma_multiply(0.55)
        } else {
            p.field
        };
        let j_stroke = if j_resp.hovered() || current_offscreen {
            p.accent.gamma_multiply(0.8)
        } else {
            p.line
        };
        let j_painter = ui.painter_at(j_rect.expand(1.0));
        j_painter.rect_filled(j_rect, CornerRadius::same(6), j_fill);
        j_painter.rect_stroke(j_rect, CornerRadius::same(6), Stroke::new(1.0_f32, j_stroke), StrokeKind::Inside);
        let j_col = if current_offscreen || j_resp.hovered() { p.text } else { p.muted };
        j_painter.text(j_rect.center(), egui::Align2::CENTER_CENTER, ph::CROSSHAIR, FontId::proportional(13.5), j_col);
        if j_resp.on_hover_text(format!("Jump to current frame (#{})", current_idx + 1)).clicked() {
            jump_clicked = true;
        }
    });
    jump_clicked
}

fn draw_checkbox(painter: &egui::Painter, center: Pos2, checked: bool, hovered: bool, can_edit: bool, p: &Palette) {
    let box_rect = Rect::from_center_size(center, egui::vec2(14.0, 14.0));
    let r = CornerRadius::same(3);
    let dim = if can_edit { 1.0 } else { 0.5 };
    if checked {
        let fill = if hovered && can_edit {
            blend(p.accent, Color32::WHITE, 0.12)
        } else {
            p.accent
        }
        .gamma_multiply(dim);
        painter.rect_filled(box_rect, r, fill);
        let ck = Color32::WHITE.gamma_multiply(dim);
        let pts = [
            Pos2::new(box_rect.left() + 3.2, box_rect.center().y + 0.3),
            Pos2::new(box_rect.center().x - 0.8, box_rect.bottom() - 3.3),
            Pos2::new(box_rect.right() - 2.8, box_rect.top() + 3.5),
        ];
        painter.line_segment([pts[0], pts[1]], Stroke::new(1.75_f32, ck));
        painter.line_segment([pts[1], pts[2]], Stroke::new(1.75_f32, ck));
    } else {
        painter.rect_filled(box_rect, r, p.field);
        let border = if hovered && can_edit { p.accent } else { p.muted }.gamma_multiply(dim);
        painter.rect_stroke(box_rect, r, Stroke::new(1.25_f32, border), StrokeKind::Inside);
    }
}

struct RowMenu<'a> {
    idx: usize,
    total_cnt: usize,
    enabled_cnt: usize,
    enabled: bool,
    can_edit: bool,
    path: &'a Path,
}

fn show_row_context_menu(ui: &mut egui::Ui, m: &RowMenu<'_>, action: &mut Option<RowAction>) {
    let n = m.idx + 1;
    let toggle_label = if m.enabled { format!("Exclude frame #{n}") } else { format!("Include frame #{n}") };
    if ui.add_enabled(m.can_edit, egui::Button::new(toggle_label)).clicked() {
        *action = Some(RowAction::Toggle { idx: m.idx, shift: false });
        ui.close_menu();
    }
    if m.idx > 0 && ui.add_enabled(m.can_edit, egui::Button::new(format!("Exclude before #{n}"))).clicked() {
        *action = Some(RowAction::ExcludeBefore(m.idx));
        ui.close_menu();
    }
    if m.idx + 1 < m.total_cnt && ui.add_enabled(m.can_edit, egui::Button::new(format!("Exclude after #{n}"))).clicked() {
        *action = Some(RowAction::ExcludeAfter(m.idx));
        ui.close_menu();
    }
    if ui.add_enabled(m.can_edit, egui::Button::new(format!("Include only #{n}"))).clicked() {
        *action = Some(RowAction::IncludeOnly(m.idx));
        ui.close_menu();
    }
    if m.enabled_cnt < m.total_cnt && ui.add_enabled(m.can_edit, egui::Button::new("Include all frames")).clicked() {
        *action = Some(RowAction::IncludeAll);
        ui.close_menu();
    }
    if let Some(parent) = m.path.parent() {
        ui.separator();
        if ui.button("Open containing folder").clicked() {
            *action = Some(RowAction::RevealFolder(parent.to_path_buf()));
            ui.close_menu();
        }
    }
}

impl TlStackApp {
    pub(crate) fn show_frames_panel(&mut self, ctx: &egui::Context) {
        if !self.show_frames_panel || self.input_frames.is_empty() {
            return;
        }
        let window_set = self.preview_window_original_indices();
        let keyframe_set: HashSet<usize> = self.keyframe_frame_indices().into_iter().collect();
        let enabled_cnt = self.enabled_frame_count();
        let total_cnt = self.input_frames.len();
        // The preview window is centred on the enabled frame nearest the current one; that frame is the reference.
        let ref_idx = (0..total_cnt)
            .filter(|&i| self.frame_enabled.get(i).copied().unwrap_or(true))
            .min_by_key(|&i| i.abs_diff(self.current_frame_idx));

        let state_id = egui::Id::new("frames_panel_state");
        let mut state: FramePanelState = ctx.data_mut(|d| d.get_temp(state_id)).unwrap_or_default();
        if state.session_id != self.session_id {
            state = FramePanelState {
                session_id: self.session_id,
                ..Default::default()
            };
        }

        let mut rescan = None;
        let before = (self.frame_filter.clone(), state.status, self.frame_enabled.clone());

        egui::SidePanel::right("frames_panel")
            .default_width(200.0)
            .min_width(180.0)
            .max_width(480.0)
            .resizable(true)
            .show(ctx, |ui| {
                let p = palette(ui.visuals());
                let dark = ui.visuals().dark_mode;
                let can_edit = !self.is_batch_running;

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ph::FILM_STRIP).size(16.0).color(p.muted));
                    ui.strong("Frames");
                    let cnt_col = if enabled_cnt == 0 { p.warn } else { p.muted };
                    ui.label(RichText::new(format!("{enabled_cnt} / {total_cnt}")).small().color(cnt_col));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, ph::X, "Hide frames panel (L)", false).clicked() {
                            self.show_frames_panel = false;
                        }
                        if let Some(dir) = self.input_dir.clone() {
                            if ui
                                .add_enabled_ui(can_edit, |ui| {
                                    icon_button(ui, ph::ARROWS_CLOCKWISE, "Rescan input folder for new or removed frames", false)
                                })
                                .inner
                                .clicked()
                            {
                                rescan = Some(dir);
                            }
                        }
                    });
                });

                let mut filtered = filter_frame_indices(
                    &self.input_frames,
                    &self.frame_enabled,
                    &self.frame_filter,
                    state.status,
                );
                let is_filtered = !self.frame_filter.trim().is_empty() || state.status != FrameStatusFilter::All;

                ui.horizontal(|ui| {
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
                    )
                    .on_hover_text("Filter by file name or frame number. #314 finds only frame 314");
                    if has_filter && icon_button(ui, ph::X, "Clear filter", false).clicked() {
                        self.frame_filter.clear();
                    }
                    ui.add_enabled_ui(can_edit && !filtered.is_empty(), |ui| {
                        let all_on = filtered.iter().all(|&i| self.frame_enabled.get(i).copied().unwrap_or(true));
                        let check_tip = if is_filtered {
                            if all_on {
                                format!("Exclude all {} shown frames", filtered.len())
                            } else {
                                format!("Include all {} shown frames", filtered.len())
                            }
                        } else if all_on {
                            "Exclude all frames".to_string()
                        } else {
                            "Include all frames".to_string()
                        };
                        if icon_button(ui, ph::CHECKS, &check_tip, false).clicked() {
                            for &i in &filtered {
                                if let Some(en) = self.frame_enabled.get_mut(i) {
                                    *en = !all_on;
                                }
                            }
                        }
                        let inv_tip = if is_filtered {
                            format!("Invert {} shown frames", filtered.len())
                        } else {
                            "Invert included / excluded".to_string()
                        };
                        if icon_button(ui, ph::SWAP, &inv_tip, false).clicked() {
                            for &i in &filtered {
                                if let Some(en) = self.frame_enabled.get_mut(i) {
                                    *en = !*en;
                                }
                            }
                        }
                    });
                });

                let row_h = 26.0;
                let row_gap = 2.0;
                let row_step = row_h + row_gap;
                let current_pos_before = filtered.iter().position(|&i| i == self.current_frame_idx);
                let current_offscreen = match current_pos_before {
                    None => true,
                    Some(pos) => {
                        let top = pos as f32 * row_step;
                        let bot = top + row_h;
                        state.last_viewport_h > row_h
                            && (top < state.last_scroll_y || bot > state.last_scroll_y + state.last_viewport_h)
                    }
                };

                let jump_to_current = status_filter_bar(
                    ui,
                    &p,
                    &mut state.status,
                    total_cnt,
                    enabled_cnt,
                    self.current_frame_idx,
                    current_offscreen,
                );
                if jump_to_current && current_pos_before.is_none() {
                    self.frame_filter.clear();
                    state.status = FrameStatusFilter::All;
                }

                // Recompute in case text filter or status filter changed this frame.
                filtered = filter_frame_indices(
                    &self.input_frames,
                    &self.frame_enabled,
                    &self.frame_filter,
                    state.status,
                );
                let is_filtered = !self.frame_filter.trim().is_empty() || state.status != FrameStatusFilter::All;

                let footer_h = if is_filtered { 52.0 } else { 36.0 };
                let scroll_h = (ui.available_height() - footer_h).max(80.0);

                let current_changed = state.last_current_idx != Some(self.current_frame_idx);
                if current_changed {
                    state.last_current_idx = Some(self.current_frame_idx);
                }
                let scroll_target_y = if jump_to_current || current_changed {
                    filtered.iter().position(|&i| i == self.current_frame_idx).and_then(|pos| {
                        let top = pos as f32 * row_step;
                        let bot = top + row_h;
                        let vh = if state.last_viewport_h > row_h { state.last_viewport_h } else { scroll_h };
                        let outside = top < state.last_scroll_y || bot > state.last_scroll_y + vh;
                        if jump_to_current || outside {
                            let max_scroll = (filtered.len() as f32 * row_step - row_gap - vh).max(0.0);
                            Some((top - (vh - row_h) * 0.5).clamp(0.0, max_scroll))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                };

                let mut clicked_frame: Option<usize> = None;
                let mut row_action: Option<RowAction> = None;
                let idx_digits = total_cnt.max(1).to_string().len().max(3);
                let idx_col_w = (idx_digits as f32 * 7.4 + 6.0).ceil();
                let shift_held = ui.input(|i| i.modifiers.shift);

                if filtered.is_empty() {
                    ui.allocate_ui(egui::vec2(ui.available_width(), scroll_h), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space((scroll_h * 0.3).max(16.0));
                            ui.label(RichText::new("No matching frames").color(p.muted));
                            ui.add_space(4.0);
                            if ui.small_button("Clear filters").clicked() {
                                self.frame_filter.clear();
                                state.status = FrameStatusFilter::All;
                            }
                        });
                    });
                } else {
                    let scroll_out = ui
                        .scope(|ui| {
                            ui.spacing_mut().item_spacing.y = row_gap;
                            let mut scroll = egui::ScrollArea::vertical()
                                .id_salt("frames_list")
                                .max_height(scroll_h)
                                .auto_shrink([false, false]);
                            if let Some(y) = scroll_target_y {
                                scroll = scroll.vertical_scroll_offset(y);
                            }
                            scroll.show_rows(ui, row_h, filtered.len(), |ui, row_range| {
                                let row_w = ui.available_width();
                                let row_hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;
                                let en_name_col = blend(p.text, p.muted, 0.15);
                                let en_idx_col = blend(p.muted, p.text, 0.22);
                                let ex_cur_name_col = blend(p.text, p.muted, 0.25);
                                let ref_text_col = if dark { p.text } else { p.accent };

                                for row_pos in row_range {
                                    let idx = filtered[row_pos];
                                    let is_current = idx == self.current_frame_idx;
                                    let in_window = window_set.contains(&idx);
                                    let is_keyframe = keyframe_set.contains(&idx);
                                    let enabled = self.frame_enabled.get(idx).copied().unwrap_or(true);
                                    let is_ref = Some(idx) == ref_idx;
                                    let path = &self.input_frames[idx];
                                    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("?");
                                    let size_str = self
                                        .frame_sizes_bytes
                                        .get(idx)
                                        .copied()
                                        .flatten()
                                        .map(format_bytes);

                                    let (row_rect, _) = ui.allocate_exact_size(egui::vec2(row_w, row_h), Sense::hover());
                                    let row_id = ui.id().with(("frame_row", idx));
                                    let cb_w = 26.0_f32.min(row_w);
                                    let cb_rect = Rect::from_min_max(
                                        row_rect.min,
                                        Pos2::new(row_rect.left() + cb_w, row_rect.max.y),
                                    );
                                    let body_rect = Rect::from_min_max(
                                        Pos2::new(cb_rect.right(), row_rect.top()),
                                        row_rect.max,
                                    );

                                    let cb_resp = ui.interact(cb_rect, row_id.with("cb"), Sense::click());
                                    let body_resp = ui.interact(body_rect, row_id.with("body"), Sense::click());

                                    let row_hovered = cb_resp.hovered() || body_resp.hovered();
                                    if (cb_resp.hovered() && can_edit) || body_resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if cb_resp.clicked() && can_edit {
                                        row_action = Some(RowAction::Toggle { idx, shift: shift_held });
                                    } else if body_resp.clicked() {
                                        clicked_frame = Some(idx);
                                    }

                                    if ui.is_rect_visible(row_rect) {
                                        let painter = ui.painter_at(row_rect);
                                        let bg = if is_current {
                                            p.accent_weak
                                        } else if row_hovered {
                                            if in_window {
                                                // `blend` ignores alpha, so both colours must be opaque.
                                                blend(row_hover_bg, p.accent_weak, 0.45)
                                            } else {
                                                row_hover_bg
                                            }
                                        } else if in_window {
                                            p.accent_weak.gamma_multiply(0.38)
                                        } else {
                                            Color32::TRANSPARENT
                                        };
                                        if bg != Color32::TRANSPARENT {
                                            painter.rect_filled(row_rect, CornerRadius::same(5), bg);
                                        }
                                        if is_current {
                                            let bar = Rect::from_min_max(
                                                Pos2::new(row_rect.left() + 1.0, row_rect.top() + 3.0),
                                                Pos2::new(row_rect.left() + 3.5, row_rect.bottom() - 3.0),
                                            );
                                            let bar_col = if enabled { p.accent } else { p.warn };
                                            painter.rect_filled(bar, CornerRadius::same(2), bar_col);
                                        } else if in_window {
                                            let rail = Rect::from_min_max(
                                                Pos2::new(row_rect.left() + 1.5, row_rect.top() + 4.0),
                                                Pos2::new(row_rect.left() + 3.0, row_rect.bottom() - 4.0),
                                            );
                                            painter.rect_filled(rail, CornerRadius::same(1), p.accent.gamma_multiply(0.55));
                                        }

                                        let cb_center = Pos2::new(row_rect.left() + 14.0, row_rect.center().y);
                                        draw_checkbox(&painter, cb_center, enabled, cb_resp.hovered(), can_edit, &p);

                                        let idx_col = if is_current {
                                            p.text
                                        } else if enabled {
                                            en_idx_col
                                        } else {
                                            p.muted
                                        };
                                        let idx_text = format!("{:>width$}", idx + 1, width = idx_digits);
                                        let idx_right = cb_rect.right() + idx_col_w - 4.0;
                                        painter.text(
                                            Pos2::new(idx_right, row_rect.center().y),
                                            egui::Align2::RIGHT_CENTER,
                                            idx_text,
                                            FontId::monospace(11.5),
                                            idx_col,
                                        );

                                        let mut right_edge = row_rect.right() - 6.0;
                                        if is_ref {
                                            let pill_w = 30.0;
                                            let pill_h = 15.0;
                                            let pill = Rect::from_min_size(
                                                Pos2::new(right_edge - pill_w, row_rect.center().y - pill_h * 0.5),
                                                egui::vec2(pill_w, pill_h),
                                            );
                                            painter.rect_filled(pill, CornerRadius::same(4), p.accent_weak);
                                            painter.rect_stroke(
                                                pill,
                                                CornerRadius::same(4),
                                                Stroke::new(1.0_f32, p.accent),
                                                StrokeKind::Inside,
                                            );
                                            painter.text(
                                                pill.center(),
                                                egui::Align2::CENTER_CENTER,
                                                "REF",
                                                FontId::proportional(10.0),
                                                ref_text_col,
                                            );
                                            right_edge = pill.left() - 5.0;
                                        }
                                        if is_keyframe {
                                            let c = Pos2::new(right_edge - 3.5, row_rect.center().y);
                                            painter.add(egui::Shape::convex_polygon(
                                                vec![
                                                    Pos2::new(c.x, c.y - 3.5),
                                                    Pos2::new(c.x + 3.5, c.y),
                                                    Pos2::new(c.x, c.y + 3.5),
                                                    Pos2::new(c.x - 3.5, c.y),
                                                ],
                                                p.ok,
                                                Stroke::NONE,
                                            ));
                                            right_edge -= 11.0;
                                        }

                                        let name_left = cb_rect.right() + idx_col_w + 3.0;
                                        let name_max_w = (right_edge - name_left).max(12.0);
                                        let name_col = match (is_current, enabled) {
                                            (true, true) => p.text,
                                            (true, false) => ex_cur_name_col,
                                            (false, true) => en_name_col,
                                            (false, false) => p.muted,
                                        };
                                        let mut job = egui::text::LayoutJob::single_section(
                                            name.to_owned(),
                                            egui::TextFormat {
                                                font_id: FontId::proportional(13.0),
                                                color: name_col,
                                                strikethrough: if enabled {
                                                    Stroke::NONE
                                                } else {
                                                    Stroke::new(1.0_f32, p.muted.gamma_multiply(0.75))
                                                },
                                                ..Default::default()
                                            },
                                        );
                                        job.wrap = egui::text::TextWrapping {
                                            max_width: name_max_w,
                                            max_rows: 1,
                                            break_anywhere: true,
                                            overflow_character: Some('…'),
                                        };
                                        let galley = painter.layout_job(job);
                                        let text_pos = Pos2::new(name_left, row_rect.center().y - galley.size().y * 0.5);
                                        if is_current && enabled {
                                            painter.galley(text_pos + egui::vec2(0.35, 0.0), galley.clone(), name_col);
                                        }
                                        painter.galley(text_pos, galley, name_col);
                                    }

                                    let cb_tip = if can_edit {
                                        if enabled {
                                            "Exclude from stacking · Shift+click for range"
                                        } else {
                                            "Include in stacking · Shift+click for range"
                                        }
                                    } else {
                                        "Cannot change included frames while stacking"
                                    };
                                    cb_resp.clone().on_hover_text(cb_tip);

                                    if body_resp.hovered() {
                                        let mut hover = match &size_str {
                                            Some(sz) => format!("#{} — {name} ({sz})", idx + 1),
                                            None => format!("#{} — {name}", idx + 1),
                                        };
                                        let mut tags = Vec::new();
                                        if !enabled {
                                            tags.push("Excluded");
                                        }
                                        if is_ref {
                                            tags.push("Alignment reference");
                                        } else if in_window {
                                            tags.push("In preview window");
                                        }
                                        if is_keyframe {
                                            tags.push("Keyframe");
                                        }
                                        if !tags.is_empty() {
                                            hover.push('\n');
                                            hover.push_str(&tags.join(" · "));
                                        }
                                        hover.push_str("\nRight-click for options");
                                        body_resp.clone().on_hover_text(hover);
                                    }

                                    let menu = RowMenu { idx, total_cnt, enabled_cnt, enabled, can_edit, path };
                                    body_resp.context_menu(|ui| show_row_context_menu(ui, &menu, &mut row_action));
                                    cb_resp.context_menu(|ui| show_row_context_menu(ui, &menu, &mut row_action));
                                }
                            })
                        })
                        .inner;
                    state.last_scroll_y = scroll_out.state.offset.y;
                    state.last_viewport_h = scroll_out.inner_rect.height();
                }

                if let Some(action) = row_action {
                    match action {
                        RowAction::Toggle { idx, shift } => {
                            apply_checkbox_toggle(&mut self.frame_enabled, &filtered, idx, state.toggle_anchor, shift);
                            state.toggle_anchor = Some(idx);
                        }
                        RowAction::ExcludeBefore(idx) => {
                            for en in self.frame_enabled.iter_mut().take(idx) {
                                *en = false;
                            }
                        }
                        RowAction::ExcludeAfter(idx) => {
                            for en in self.frame_enabled.iter_mut().skip(idx + 1) {
                                *en = false;
                            }
                        }
                        RowAction::IncludeOnly(idx) => {
                            self.frame_enabled.fill(false);
                            if let Some(en) = self.frame_enabled.get_mut(idx) {
                                *en = true;
                            }
                        }
                        RowAction::IncludeAll => {
                            self.frame_enabled.fill(true);
                        }
                        RowAction::RevealFolder(dir) => {
                            if let Err(e) = open_in_file_manager(&dir) {
                                self.notify(ToastKind::Error, e);
                            }
                        }
                    }
                }

                if let Some(idx) = clicked_frame {
                    self.select_frame(idx);
                }

                ui.separator();
                if is_filtered {
                    ui.label(
                        RichText::new(format!("Showing {} of {total_cnt}", filtered.len()))
                            .small()
                            .color(p.muted),
                    );
                }
                let (footer, warn) = self.frames_footer();
                let footer_col = if warn { p.warn } else { p.muted };
                ui.add(egui::Label::new(RichText::new(&footer).small().color(footer_col)).truncate())
                    .on_hover_text(&footer);
            });

        // Parts of the panel were drawn before the click that changed them.
        if (&before.0, before.1, &before.2) != (&self.frame_filter, state.status, &self.frame_enabled) {
            ctx.request_repaint();
        }
        ctx.data_mut(|d| d.insert_temp(state_id, state));
        // Not while drawing: the counts and marks above belong to the old frame list.
        if let Some(dir) = rescan {
            self.load_input_dir(dir);
            ctx.request_repaint();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_matches_name_number_and_status_and_shift_toggle_sets_range() {
        let frames: Vec<PathBuf> = (1..=6).map(|i| PathBuf::from(format!("SHZ_{:04}.NEF", 5580 + i))).collect();
        let mut enabled = vec![true, false, true, false, true, true];

        assert_eq!(filter_frame_indices(&frames, &enabled, "5583", FrameStatusFilter::All), vec![2]);
        assert_eq!(filter_frame_indices(&frames, &enabled, "#4", FrameStatusFilter::All), vec![3]);
        let many: Vec<PathBuf> = (0..45).map(|i| PathBuf::from(format!("{}.NEF", ["a", "b"][i % 2]))).collect();
        assert_eq!(filter_frame_indices(&many, &[], "#4", FrameStatusFilter::All), vec![3]);
        assert_eq!(filter_frame_indices(&many, &[], "#04", FrameStatusFilter::All), vec![3]);
        assert_eq!(filter_frame_indices(&many, &[], "4", FrameStatusFilter::All).len(), 10);
        assert_eq!(filter_frame_indices(&frames, &enabled, "", FrameStatusFilter::Excluded), vec![1, 3]);
        assert_eq!(filter_frame_indices(&frames, &enabled, "", FrameStatusFilter::Included), vec![0, 2, 4, 5]);

        let all: Vec<usize> = (0..6).collect();
        apply_checkbox_toggle(&mut enabled, &all, 4, Some(1), true);
        assert_eq!(enabled, vec![true, false, false, false, false, true]);

        // Upwards, and only the frames the filter shows.
        let mut enabled = vec![true; 6];
        apply_checkbox_toggle(&mut enabled, &[0, 2, 4], 0, Some(4), true);
        assert_eq!(enabled, vec![false, true, false, true, false, true]);
    }
}
