use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn show_empty_state_card(&mut self, ui: &mut egui::Ui) {
        let p = palette(ui.visuals());
        self.refresh_recent_status(ui.ctx());
        let recent: Vec<RecentFolder> = self.recent.entries().iter().take(5).cloned().collect();
        let now = unix_now();
        let mut open_clicked = false;
        let mut demo_clicked = false;
        let mut open_recent: Option<PathBuf> = None;

        let area = ui.available_rect_before_wrap();
        let w = 520.0_f32.min(area.width() - 32.0);
        let h = 268.0 + if recent.is_empty() { 0.0 } else { 34.0 + recent.len() as f32 * 34.0 };
        let card = egui::Rect::from_center_size(area.center(), egui::vec2(w, h.min(area.height() - 24.0)));

        // Dashed drop-zone outline.
        let dash = egui::Stroke::new(2.0_f32, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 0x30));
        let c = card.shrink(1.0);
        for seg in [
            [c.left_top(), c.right_top()],
            [c.right_top(), c.right_bottom()],
            [c.right_bottom(), c.left_bottom()],
            [c.left_bottom(), c.left_top()],
        ] {
            ui.painter().extend(egui::Shape::dashed_line(&seg, dash, 8.0, 6.0));
        }

        let text = egui::Color32::from_gray(230);
        let muted = egui::Color32::from_gray(150);
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(card.shrink(28.0)), |ui| {
            ui.vertical_centered(|ui| {
                let (tile, _) = ui.allocate_exact_size(egui::vec2(54.0, 54.0), egui::Sense::hover());
                ui.painter().rect_filled(tile, egui::CornerRadius::same(14), p.accent.gamma_multiply(0.22));
                ui.painter().text(
                    tile.center(),
                    egui::Align2::CENTER_CENTER,
                    ph::FOLDER_OPEN,
                    egui::FontId::proportional(28.0),
                    p.accent,
                );
                ui.add_space(12.0);
                ui.label(egui::RichText::new("Drop a folder of night-sky frames").size(19.0).strong().color(text));
                ui.label(egui::RichText::new("RAW (CR2, CR3, ARW, NEF, DNG…), FITS, TIFF, PNG or JPEG").color(muted));
                ui.add_space(16.0);
                let bw = 290.0;
                ui.allocate_ui(egui::vec2(bw, 34.0), |ui| {
                    ui.horizontal(|ui| {
                        if primary_button(ui, ph::FOLDER_OPEN, "Open Folder…", true).on_hover_text("Ctrl+O").clicked() {
                            open_clicked = true;
                        }
                        if ui
                            .add(egui::Button::new(label(ph::SPARKLE, "Try Demo")).min_size(egui::vec2(0.0, 32.0)))
                            .on_hover_text("Generate a 9-frame synthetic starfield + horizon sequence")
                            .clicked()
                        {
                            demo_clicked = true;
                        }
                    });
                });

                if !recent.is_empty() {
                    ui.add_space(18.0);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.label(egui::RichText::new("RECENT").small().strong().color(muted));
                        for f in &recent {
                            let missing = self.recent_is_missing(&f.path);
                            let name = f
                                .path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| f.path.display().to_string());
                            let detail = if missing { "not found".to_string() } else { recent_detail(f, now) };
                            let (row, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(row, egui::CornerRadius::same(6), egui::Color32::from_white_alpha(10));
                            }
                            let alpha = if missing { 0.45 } else { 1.0 };
                            let y = row.center().y;
                            ui.painter().text(
                                egui::pos2(row.left() + 10.0, y),
                                egui::Align2::LEFT_CENTER,
                                ph::FOLDER,
                                egui::FontId::proportional(15.0),
                                muted.gamma_multiply(alpha),
                            );
                            ui.painter().text(
                                egui::pos2(row.left() + 34.0, y),
                                egui::Align2::LEFT_CENTER,
                                &name,
                                egui::FontId::proportional(13.5),
                                text.gamma_multiply(alpha),
                            );
                            ui.painter().text(
                                egui::pos2(row.right() - 10.0, y),
                                egui::Align2::RIGHT_CENTER,
                                &detail,
                                egui::FontId::proportional(12.0),
                                if missing { p.warn } else { muted },
                            );
                            if resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(f.path.display().to_string())
                                .clicked()
                            {
                                open_recent = Some(f.path.clone());
                            }
                        }
                    });
                }
            });
        });

        if open_clicked {
            self.open_input_dialog();
        } else if demo_clicked {
            self.generate_demo_dialog();
        } else if let Some(path) = open_recent {
            self.open_recent(path);
        }
    }

    pub(crate) fn show_canvas(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let rect = ui.available_rect_before_wrap();
            self.last_viewport_size = rect.size();
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, crate::ui::theme::CANVAS_BG);

            let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());

            let Some(orig_tex) = self.orig_tex.clone() else {
                if self.is_loading_frame {
                    ui.centered_and_justified(|ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new());
                            ui.label("Decoding first frame...");
                        });
                    });
                } else {
                    self.show_empty_state_card(ui);
                }
                if is_hovering_files {
                    let p = ui.painter_at(rect);
                    p.rect_filled(
                        rect.shrink(12.0),
                        10.0,
                        egui::Color32::from_rgba_unmultiplied(37, 99, 235, 55),
                    );
                    p.rect_stroke(
                        rect.shrink(12.0),
                        10.0,
                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(96, 165, 250)),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop folder or image to load sequence",
                        egui::FontId::proportional(20.0),
                        egui::Color32::WHITE,
                    );
                }
                return;
            };

            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());

            let tex_size = orig_tex.size_vec2();
            let fit_scale = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);

            // Mouse wheel zoom centered on cursor position
            if resp.hovered() {
                let scroll = ui.input(|i| i.raw_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    let old_zoom = self.zoom;
                    let factor = (1.0 + scroll * 0.0015).clamp(0.7, 1.4);
                    let new_zoom = (old_zoom * factor).clamp(0.25, 24.0);
                    if let Some(cursor) = resp.hover_pos() {
                        let ratio = new_zoom / old_zoom.max(1e-4);
                        let img_center = rect.center() + self.pan;
                        let offset = cursor - img_center;
                        self.pan -= offset * (ratio - 1.0);
                    }
                    self.zoom = new_zoom;
                }
            }

            // Double-click in Pan mode toggles Fit <-> 100%
            if resp.double_clicked() && self.tool == CanvasTool::Pan && self.crop_before.is_none() {
                if (self.zoom - 1.0).abs() > 0.05 || self.pan.length() > 2.0 {
                    self.zoom = 1.0;
                    self.pan = egui::Vec2::ZERO;
                } else {
                    self.zoom = match self.current_fit_img_scale(ctx) {
                        Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                        _ => 2.0,
                    };
                }
            }

            let draw_size = tex_size * fit_scale * self.zoom;
            let view_rect = egui::Rect::from_center_size(rect.center() + self.pan, draw_size);
            // Where the whole frame is, or would be when only a part of it is shown. Masks, stars
            // and layers are placed in the whole frame.
            let img_rect = whole_frame_rect(view_rect, self.shown_crop(), self.current_image.as_ref().map(|i| {
                self.cfg.orientation.output_dimensions(i.width, i.height)
            }));
            let on_picture = painter.with_clip_rect(view_rect.intersect(rect));
            let cropping = self.crop_before.is_some();

            // Direct dragging of Before/After split divider on canvas
            let split_active =
                self.view_mode == PreviewViewMode::Split && self.stacked_tex.is_some() && !cropping;
            let split_x = view_rect.left() + view_rect.width() * self.split_pos;
            let on_split = |p: egui::Pos2| {
                split_active
                    && (p.x - split_x).abs() <= SPLIT_GRAB
                    && p.y >= view_rect.top()
                    && p.y <= view_rect.bottom()
            };
            let near_split = resp.hover_pos().or_else(|| resp.interact_pointer_pos()).is_some_and(on_split);
            // A drag is reported only after the pointer has moved, so where it began counts, not
            // where the pointer is by now.
            let press = ui.input(|i| i.pointer.press_origin());
            if near_split || self.dragging_split {
                ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::ResizeHorizontal);
            }
            let primary_down = ui.input(|i| i.pointer.primary_down());
            if resp.drag_started() && primary_down && press.is_some_and(on_split) {
                self.dragging_split = true;
            }
            if self.dragging_split {
                if resp.dragged() {
                    if let Some(ptr) = resp.interact_pointer_pos() {
                        self.split_pos =
                            ((ptr.x - view_rect.left()) / view_rect.width().max(1.0)).clamp(0.0, 1.0);
                    }
                } else {
                    self.dragging_split = false;
                }
            }

            // Pan handling (Pan tool OR middle/secondary mouse button drag)
            let mid_or_right_drag =
                ui.input(|i| i.pointer.middle_down() || i.pointer.secondary_down());
            if !self.dragging_split
                && resp.dragged()
                && ((self.tool == CanvasTool::Pan && !cropping) || mid_or_right_drag)
            {
                self.pan += resp.drag_delta();
            }

            // Draw original / split / stacked image
            let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            // The split line would be in the way of the crop.
            let view = if cropping && self.view_mode == PreviewViewMode::Split { PreviewViewMode::Stacked } else { self.view_mode };
            match (view, &self.stacked_tex) {
                (PreviewViewMode::Split, Some(stk_tex)) => {
                    let split_x = view_rect.left() + view_rect.width() * self.split_pos;
                    let left_rect = egui::Rect::from_min_max(
                        view_rect.min,
                        egui::pos2(split_x, view_rect.max.y),
                    );
                    let right_rect = egui::Rect::from_min_max(
                        egui::pos2(split_x, view_rect.min.y),
                        view_rect.max,
                    );
                    let left_uv = egui::Rect::from_min_max(
                        egui::pos2(0.0, 0.0),
                        egui::pos2(self.split_pos, 1.0),
                    );
                    let right_uv = egui::Rect::from_min_max(
                        egui::pos2(self.split_pos, 0.0),
                        egui::pos2(1.0, 1.0),
                    );

                    painter.image(orig_tex.id(), left_rect, left_uv, egui::Color32::WHITE);
                    painter.image(stk_tex.id(), right_rect, right_uv, egui::Color32::WHITE);
                    let line_w = if near_split || self.dragging_split {
                        3.0_f32
                    } else {
                        2.0_f32
                    };
                    painter.line_segment(
                        [
                            egui::pos2(split_x, view_rect.top()),
                            egui::pos2(split_x, view_rect.bottom()),
                        ],
                        egui::Stroke::new(line_w, egui::Color32::from_rgb(250, 204, 21)),
                    );
                    // Draggable handle pill at vertical center
                    let handle_center = egui::pos2(
                        split_x,
                        view_rect.center().y.clamp(rect.top() + 30.0, rect.bottom() - 30.0),
                    );
                    let handle_rect =
                        egui::Rect::from_center_size(handle_center, egui::vec2(22.0, 28.0));
                    painter.rect_filled(
                        handle_rect,
                        6.0,
                        egui::Color32::from_rgba_unmultiplied(15, 18, 28, 220),
                    );
                    painter.rect_stroke(
                        handle_rect,
                        6.0,
                        egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(250, 204, 21)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        handle_center,
                        egui::Align2::CENTER_CENTER,
                        "↔",
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_rgb(250, 204, 21),
                    );

                    for (pos, align, text, color) in [
                        (
                            egui::pos2((split_x - 10.0).max(rect.left() + 65.0), rect.top() + 14.0),
                            egui::Align2::RIGHT_TOP,
                            "ORIGINAL",
                            egui::Color32::from_rgb(255, 220, 140),
                        ),
                        (
                            egui::pos2((split_x + 10.0).min(rect.right() - 75.0), rect.top() + 14.0),
                            egui::Align2::LEFT_TOP,
                            "STACKED",
                            egui::Color32::from_rgb(120, 240, 180),
                        ),
                    ] {
                        let galley = painter.layout_no_wrap(text.to_string(), egui::FontId::proportional(12.0), color);
                        let text_rect = align.anchor_size(pos, galley.size());
                        painter.rect_filled(
                            text_rect.expand2(egui::vec2(6.0, 3.0)),
                            egui::CornerRadius::same(4),
                            egui::Color32::from_black_alpha(150),
                        );
                        painter.galley(text_rect.min, galley, color);
                    }
                }
                (PreviewViewMode::Stacked, Some(stk_tex)) => {
                    painter.image(stk_tex.id(), view_rect, full_uv, egui::Color32::WHITE);
                }
                _ => {
                    painter.image(orig_tex.id(), view_rect, full_uv, egui::Color32::WHITE);
                }
            }

            // Sky mask overlay
            if self.show_mask_overlay && self.cfg.stack.ground_mode != GroundMode::AllSky {
                if let Some(mtex) = &self.mask_tex {
                    on_picture.image(mtex.id(), img_rect, full_uv, egui::Color32::WHITE);
                }
            }

            // Detected stars overlay
            if self.show_stars_overlay {
                if let Some(cur) = &self.current_image {
                    let inv_w = 1.0 / cur.width.max(1) as f32;
                    let inv_h = 1.0 / cur.height.max(1) as f32;
                    for s in &self.preview_stars {
                        let (mx, my) = self.cfg.orientation.map_norm_point(s.x * inv_w, s.y * inv_h);
                        let pos = egui::pos2(
                            img_rect.left() + mx * img_rect.width(),
                            img_rect.top() + my * img_rect.height(),
                        );
                        on_picture.circle_stroke(
                            pos,
                            4.0,
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(74, 222, 128)),
                        );
                    }
                }
            }

            // Interactive Sky Mask Brush / Eraser / Horizon Line painting
            if self.cfg.stack.ground_mode != GroundMode::AllSky
                && !mid_or_right_drag
                && !self.dragging_split
                && !cropping
            {
                if let Some(pointer) = resp.interact_pointer_pos() {
                    // Beside the picture its edge counts, never a part that the crop hides.
                    let pointer = view_rect.clamp(pointer);
                    let nx = ((pointer.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0);
                    let ny = ((pointer.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0);
                    let (src_nx, src_ny) = self.cfg.orientation.unmap_norm_point(nx, ny);

                    match self.tool {
                        CanvasTool::PaintSky | CanvasTool::EraseGround => {
                            // The paint tool marks the highlighted region: sky, or ground when swapped.
                            let paint_sky = (self.tool == CanvasTool::PaintSky) != self.mask_overlay.paint_ground;
                            if resp.drag_started() || (resp.clicked() && !self.mask_stroke_active) {
                                self.push_mask_undo();
                                self.mask_stroke_active = true;
                            }
                            if resp.drag_started() {
                                self.mask_stroke_last = press.map(|p| {
                                    let p = view_rect.clamp(p);
                                    let nx = ((p.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0);
                                    let ny = ((p.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0);
                                    self.cfg.orientation.unmap_norm_point(nx, ny)
                                });
                            }
                            let stroke_ends = resp.drag_stopped() && self.mask_stroke_active;
                            if resp.clicked() || resp.dragged() || stroke_ends {
                                if let Some(mask) = &mut self.sky_mask {
                                    let size = ((mask.width - 1) as f32, (mask.height - 1) as f32);
                                    let to_px = |(x, y): (f32, f32)| (x * size.0, y * size.1);
                                    let r =
                                        self.brush_radius_norm * mask.width.max(mask.height) as f32;
                                    let to = (src_nx, src_ny);
                                    let from = self.mask_stroke_last.replace(to).unwrap_or(to);
                                    let new = mask.paint_stroke(to_px(from), to_px(to), r, 0.65, paint_sky);
                                    let old = self.mask_painted.unwrap_or(new);
                                    self.mask_painted = Some([
                                        old[0].min(new[0]),
                                        old[1].min(new[1]),
                                        old[2].max(new[2]),
                                        old[3].max(new[3]),
                                    ]);
                                    // The tint is drawn at the start of the next frame.
                                    ctx.request_repaint();
                                }
                            }
                            if !resp.dragged() {
                                self.mask_stroke_active = false;
                                self.mask_stroke_last = None;
                            }
                        }
                        CanvasTool::HorizonLine => {
                            if resp.drag_started() {
                                self.horizon_drag_start = Some((nx, ny));
                                self.horizon_drag_cur = Some((nx, ny));
                            } else if resp.dragged() {
                                self.horizon_drag_cur = Some((nx, ny));
                            } else if resp.drag_stopped() {
                                if let (Some((x0, y0)), Some((x1, y1))) =
                                    (self.horizon_drag_start.take(), self.horizon_drag_cur.take())
                                {
                                    self.push_mask_undo();
                                    let orientation = self.cfg.orientation;
                                    if let Some(mask) = &mut self.sky_mask {
                                        *mask = horizon_mask_from_view_line(
                                            orientation,
                                            mask.width,
                                            mask.height,
                                            (x0, y0),
                                            (x1, y1),
                                        );
                                        self.mask_tex_dirty = true;
                                    }
                                }
                            }
                        }
                        CanvasTool::Pan | CanvasTool::EditLayer => {}
                    }
                } else {
                    self.mask_stroke_active = false;
                    self.mask_stroke_last = None;
                }

                // Visual cursor preview for brush / horizon line
                if let Some(hover) = resp.hover_pos() {
                    if matches!(self.tool, CanvasTool::PaintSky | CanvasTool::EraseGround) {
                        let r_screen =
                            self.brush_radius_norm * img_rect.width().max(img_rect.height());
                        let col = if self.tool == CanvasTool::PaintSky {
                            let c = self.mask_overlay.color;
                            egui::Color32::from_rgb(c[0], c[1], c[2])
                        } else {
                            egui::Color32::from_rgb(248, 113, 113)
                        };
                        paint_brush_outline(&painter, hover, r_screen, col);
                    }
                }
                if let (Some((x0, y0)), Some((x1, y1))) =
                    (self.horizon_drag_start, self.horizon_drag_cur)
                {
                    let p0 = egui::pos2(
                        img_rect.left() + x0 * img_rect.width(),
                        img_rect.top() + y0 * img_rect.height(),
                    );
                    let p1 = egui::pos2(
                        img_rect.left() + x1 * img_rect.width(),
                        img_rect.top() + y1 * img_rect.height(),
                    );
                    painter.line_segment(
                        [p0, p1],
                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(56, 189, 248)),
                    );
                }
            }

            if cropping {
                self.crop_canvas(ui, &resp, img_rect, mid_or_right_drag);
            } else {
                self.layer_canvas(ui, &resp, img_rect, view_rect, mid_or_right_drag || self.dragging_split);
            }

            self.show_mask_toolbar(ui, rect);

            // Floating async status pill (loading frame / stacking preview)
            if self.is_loading_frame || self.is_previewing {
                // Sit below the mask toolbar when it is showing.
                let pill_y = if self.open_section == Some(crate::panels::sidebar::Section::Mask)
                    && self.cfg.stack.ground_mode != GroundMode::AllSky
                {
                    62.0
                } else {
                    14.0
                };
                let msg = if self.is_previewing {
                    format!("Stacking preview (N={})...", self.preview_count())
                } else {
                    "Decoding frame...".to_string()
                };
                egui::Area::new(egui::Id::new("viewport_busy_pill"))
                    .interactable(false)
                    .pivot(egui::Align2::CENTER_TOP)
                    .fixed_pos(egui::pos2(rect.center().x, rect.top() + pill_y))
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(15, 20, 32, 225))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(59, 130, 246)))
                            .corner_radius(14.0)
                            .inner_margin(egui::Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(14.0));
                                    ui.label(
                                        egui::RichText::new(msg)
                                            .small()
                                            .color(egui::Color32::WHITE),
                                    );
                                });
                            });
                    });
            }

            self.show_outdated_preview_note(ctx, rect);

            // Active drag-and-drop overlay
            if is_hovering_files {
                painter.rect_filled(
                    rect.shrink(12.0),
                    10.0,
                    egui::Color32::from_rgba_unmultiplied(37, 99, 235, 55),
                );
                painter.rect_stroke(
                    rect.shrink(12.0),
                    10.0,
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(96, 165, 250)),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Drop folder or image to load sequence",
                    egui::FontId::proportional(20.0),
                    egui::Color32::WHITE,
                );
            }
        });
    }
}

/// The rectangle of the whole turned frame of `frame` pixels when only its `part` is drawn in `view`.
fn whole_frame_rect(view: egui::Rect, part: Option<PxRect>, frame: Option<(u32, u32)>) -> egui::Rect {
    let (Some(part), Some((fw, fh))) = (part, frame) else {
        return view;
    };
    let scale = egui::vec2(view.width() / part.w as f32, view.height() / part.h as f32);
    let min = view.min - egui::vec2(part.x as f32, part.y as f32) * scale;
    egui::Rect::from_min_size(min, egui::vec2(fw as f32, fh as f32) * scale)
}

/// How far from the split line, in points, it can still be grabbed; a little wider than its handle.
const SPLIT_GRAB: f32 = 14.0;

pub(crate) fn paint_brush_outline(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: egui::Color32) {
    painter.circle_stroke(center, radius, egui::Stroke::new(3.5_f32, egui::Color32::from_black_alpha(170)));
    painter.circle_stroke(center, radius, egui::Stroke::new(1.5_f32, color));
    painter.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
}

impl TlStackApp {
    /// Note over the picture while it does not show the current astro settings.
    fn show_outdated_preview_note(&mut self, ctx: &egui::Context, canvas: egui::Rect) {
        let Some((text, new_stack)) = self.astro_preview_outdated() else {
            return;
        };
        let mut update = false;
        egui::Area::new(egui::Id::new("outdated_preview_note"))
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(egui::pos2(canvas.center().x, canvas.bottom() - 16.0))
            .show(ctx, |ui| {
                let p = palette(ui.visuals());
                egui::Frame::new()
                    .fill(p.card)
                    .stroke(egui::Stroke::new(1.5_f32, p.warn))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(ph::WARNING).color(p.warn));
                            ui.label(egui::RichText::new(text).color(p.text));
                            let idle = !self.is_batch_running;
                            update = primary_button(ui, ph::ARROWS_CLOCKWISE, "Update preview", idle).clicked();
                        });
                    });
            });
        if update && new_stack {
            self.request_preview_stack();
        } else if update {
            self.refresh_preview_now();
        }
    }
}

/// Sky mask (in source space) for a horizon line dragged on the *oriented* view from `p0` to `p1`
/// (normalized view coordinates). The sky is the side that is up on screen, whatever the
/// rotation / flip, so the tool behaves the same in every orientation.
pub(crate) fn horizon_mask_from_view_line(
    orientation: Orientation,
    mask_w: u32,
    mask_h: u32,
    p0: (f32, f32),
    p1: (f32, f32),
) -> SkyMask {
    // A (near-)vertical drag has no "above": treat it as a level horizon at the release height.
    let (v0, v1) = if (p1.0 - p0.0).abs() > 0.01 { (p0, p1) } else { ((0.0, p1.1), (1.0, p1.1)) };
    // A point straight above the line's midpoint on screen marks the sky side.
    let sky_view = ((v0.0 + v1.0) * 0.5, (v0.1 + v1.1) * 0.5 - 1.0);
    let to_px = |(nx, ny): (f32, f32)| {
        let (sx, sy) = orientation.unmap_norm_point(nx, ny);
        (sx * mask_w as f32, sy * mask_h as f32)
    };
    SkyMask::from_line_through(mask_w, mask_h, to_px(v0), to_px(v1), to_px(sky_view), 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mask value under the view point `(nx, ny)` for a mask built in `orientation`.
    fn sample_view(mask: &SkyMask, orientation: Orientation, nx: f32, ny: f32) -> f32 {
        let (sx, sy) = orientation.unmap_norm_point(nx, ny);
        let x = ((sx * mask.width as f32) as u32).min(mask.width - 1);
        let y = ((sy * mask.height as f32) as u32).min(mask.height - 1);
        mask.get(x, y)
    }

    #[test]
    fn horizon_line_puts_sky_above_the_line_in_every_orientation() {
        for q in 0..4u8 {
            for fh in [false, true] {
                for fv in [false, true] {
                    let o = Orientation { rotation_quarter_turns: q, flip_h: fh, flip_v: fv };
                    let mask = horizon_mask_from_view_line(o, 96, 64, (0.1, 0.6), (0.9, 0.6));
                    assert_eq!(sample_view(&mask, o, 0.5, 0.2), 1.0, "sky above, {o:?}");
                    assert_eq!(sample_view(&mask, o, 0.5, 0.9), 0.0, "ground below, {o:?}");
                }
            }
        }
    }

    #[test]
    fn unrotated_horizon_line_matches_the_previous_behaviour() {
        let new = horizon_mask_from_view_line(Orientation::IDENTITY, 96, 64, (0.0, 0.5), (1.0, 0.5));
        let old = SkyMask::from_horizon_line(96, 64, 32.0, 32.0, 4.0);
        for (a, b) in new.alpha.iter().zip(&old.alpha) {
            assert!((a - b).abs() < 1e-4);
        }
    }
}
