use crate::panels::sidebar::Section;
use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn show_viewport_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("viewport_toolbar")
            .exact_height(40.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let has_stack = self.stacked_tex.is_some();
                    ui.add_enabled_ui(has_stack, |ui| {
                        ui.allocate_ui(egui::vec2(240.0, 28.0), |ui| {
                            segmented(
                                ui,
                                &mut self.view_mode,
                                &[
                                    (PreviewViewMode::Original, "Original"),
                                    (PreviewViewMode::Split, "Split"),
                                    (PreviewViewMode::Stacked, "Stacked"),
                                ],
                            )
                        })
                        .response
                        .on_hover_text("Original / Before-After split / Stacked preview (Space cycles)")
                        .on_disabled_hover_text("Run Preview Window (Space) to compare original and stacked");
                        if icon_button(ui, ph::CROSSHAIR, "Show alignment stars (S)", self.show_stars_overlay).clicked() {
                            self.show_stars_overlay = !self.show_stars_overlay;
                        }
                    });
                    ui.separator();

                    if icon_button(ui, ph::CORNERS_OUT, "Fit image to viewport (F)", false).clicked() {
                        self.fit_view();
                    }
                    let zoom_pct = match self.current_fit_img_scale(ctx) {
                        Some(fit) => fit * self.zoom * 100.0,
                        None => self.zoom * 100.0,
                    };
                    ui.label(egui::RichText::new(format!("{zoom_pct:.0}%")).small().color(palette(ui.visuals()).muted));
                    if ui.button("1:1").on_hover_text("True 1:1 native pixel zoom (1)").clicked() {
                        self.actual_pixels_view(ctx);
                    }
                    ui.separator();

                    ui.label(egui::RichText::new(ph::SUN).size(16.0))
                        .on_hover_text("View EV: preview-only brightness (does not affect saved output). Double-click the slider to reset.");
                    ui.spacing_mut().slider_width = 110.0;
                    let r = ui.add(egui::Slider::new(&mut self.preview_exposure, -2.0..=4.0).fixed_decimals(1));
                    if r.double_clicked() {
                        self.preview_exposure = 0.0;
                    }
                    if r.changed() || r.double_clicked() {
                        self.schedule_preview_refresh();
                    }
                    ui.separator();

                    // Auto (debounced proxy toggle) & Refresh
                    let auto_tip = if self.auto_preview {
                        "Auto preview ON (~180 ms debounced proxy updates). Click to switch to manual Refresh."
                    } else {
                        "Auto preview OFF (changes wait until you click Refresh)."
                    };
                    let auto_btn = ui
                        .selectable_label(self.auto_preview, "Auto")
                        .on_hover_text(auto_tip);
                    if auto_btn.clicked() {
                        self.auto_preview = !self.auto_preview;
                        if self.auto_preview && self.pending_preview_since.is_some() {
                            self.refresh_preview_now();
                        }
                    }
                    let has_pending = self.pending_preview_since.is_some() && !self.auto_preview;
                    if icon_button(
                        ui,
                        ph::ARROWS_CLOCKWISE,
                        "Refresh preview at full resolution (applies all active settings without caching full-res)",
                        has_pending || self.preview_full_res,
                    )
                    .clicked()
                    {
                        self.refresh_preview_now();
                    }
                    ui.separator();

                    // Non-destructive Orientation buttons (90° CCW, 90° CW, Flip H, Flip V)
                    let mut orient_changed = false;
                    if icon_button(
                        ui,
                        ph::ARROW_COUNTER_CLOCKWISE,
                        "Rotate 90° CCW (non-destructive; never modifies source file)",
                        false,
                    )
                    .clicked()
                    {
                        self.cfg.orientation.rotate_ccw();
                        orient_changed = true;
                    }
                    if icon_button(
                        ui,
                        ph::ARROW_CLOCKWISE,
                        "Rotate 90° CW (non-destructive; never modifies source file)",
                        false,
                    )
                    .clicked()
                    {
                        self.cfg.orientation.rotate_cw();
                        orient_changed = true;
                    }
                    if icon_button(
                        ui,
                        ph::FLIP_HORIZONTAL,
                        "Flip horizontal (non-destructive)",
                        self.cfg.orientation.flip_h,
                    )
                    .clicked()
                    {
                        self.cfg.orientation.toggle_flip_h();
                        orient_changed = true;
                    }
                    if icon_button(
                        ui,
                        ph::FLIP_VERTICAL,
                        "Flip vertical (non-destructive)",
                        self.cfg.orientation.flip_v,
                    )
                    .clicked()
                    {
                        self.cfg.orientation.toggle_flip_v();
                        orient_changed = true;
                    }
                    if orient_changed {
                        self.textures_dirty = true;
                        self.mask_tex_dirty = true;
                        self.pending_preview_since = None;
                    }
                    if !self.cfg.orientation.is_identity() {
                        let summary = self.cfg.orientation.summary();
                        if ui
                            .small_button(&summary)
                            .on_hover_text("Click to reset orientation to Original")
                            .clicked()
                        {
                            self.cfg.orientation.reset();
                            self.textures_dirty = true;
                            self.mask_tex_dirty = true;
                            self.pending_preview_since = None;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !self.input_frames.is_empty()
                            && icon_button(
                                ui,
                                ph::SIDEBAR_SIMPLE,
                                &format!(
                                    "Frames panel, {}/{} enabled (L)",
                                    self.enabled_frame_count(),
                                    self.input_frames.len()
                                ),
                                self.show_frames_panel,
                            )
                            .clicked()
                        {
                            self.show_frames_panel = !self.show_frames_panel;
                        }
                        if has_stack && icon_button(ui, ph::ERASER, "Clear stacked preview", false).clicked() {
                            self.stacked_preview = None;
                            self.corrected_preview = None;
                            self.stacked_tex = None;
                            self.preview_stars.clear();
                            self.view_mode = PreviewViewMode::Original;
                        }
                    });
                });
            });
    }

    /// Floating mask tools over the canvas, shown while the Freeze Ground card is open.
    pub(crate) fn show_mask_toolbar(&mut self, ui: &mut egui::Ui, canvas_rect: egui::Rect) {
        // The toolbar sits on the foreground layer, above every window, so it is hidden while a
        // window (Settings, Shortcuts, About) is open instead of drawing over it.
        let window_open = self.show_settings || self.show_shortcuts || self.show_about;
        if window_open || self.open_section != Some(Section::Mask) || self.cfg.stack.ground_mode == GroundMode::AllSky {
            return;
        }
        let p = palette(ui.visuals());
        egui::Area::new(egui::Id::new("mask_toolbar"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(egui::pos2(canvas_rect.center().x, canvas_rect.top() + 14.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.card)
                    .stroke(egui::Stroke::new(1.0_f32, p.line))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (tool, icon, tip) in [
                                (CanvasTool::Pan, ph::HAND, "Pan (P)"),
                                (
                                    CanvasTool::PaintSky,
                                    ph::PAINT_BRUSH,
                                    if self.mask_overlay.paint_ground { "Paint ground (B)" } else { "Paint sky (B)" },
                                ),
                                (
                                    CanvasTool::EraseGround,
                                    ph::ERASER,
                                    if self.mask_overlay.paint_ground { "Erase ground paint (E)" } else { "Erase ground (E)" },
                                ),
                                (CanvasTool::HorizonLine, ph::LINE_SEGMENT, "Horizon line: drag across the horizon (H)"),
                            ] {
                                if icon_button(ui, icon, tip, self.tool == tool).clicked() {
                                    self.tool = tool;
                                }
                            }
                            ui.separator();
                            ui.label(egui::RichText::new("Size").color(p.muted));
                            ui.spacing_mut().slider_width = 80.0;
                            ui.add(
                                egui::Slider::new(&mut self.brush_radius_norm, 0.01..=0.20)
                                    .show_value(false),
                            )
                            .on_hover_text("Brush size ([ and ])");
                            ui.label(egui::RichText::new(format!("{:.0}%", self.brush_radius_norm * 100.0)).small().color(p.muted));
                            ui.separator();
                            ui.add_enabled_ui(!self.mask_undo_stack.is_empty(), |ui| {
                                if icon_button(ui, ph::ARROW_COUNTER_CLOCKWISE, "Undo mask edit (Ctrl+Z)", false).clicked() {
                                    self.undo_mask();
                                }
                            });
                        });
                    });
            });
    }
}
