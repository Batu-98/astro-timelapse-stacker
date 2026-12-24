use crate::prelude::*;
use tlstack_core::masks::{RADIAL_FEATHER, RASTER_FEATHER};
use crate::ui::icons::ph;
use crate::ui::widgets::*;
use tlstack_core::masks::MAX_FEATHER;

/// Most undo steps kept for mask layer edits.
const MAX_LAYER_UNDO: usize = 30;

impl TlStackApp {
    /// Remember the layer list as it is now, before a stroke or a structural change.
    pub(crate) fn push_layers_undo(&mut self) {
        if self.layer_undo.len() >= MAX_LAYER_UNDO {
            self.layer_undo.remove(0);
        }
        // Brush rasters are shared, so a snapshot costs a few pointers.
        self.layer_undo.push(self.cfg.masks.clone());
        self.layer_redo.clear();
    }

    pub(crate) fn undo_layers(&mut self) {
        if let Some(prev) = self.layer_undo.pop() {
            self.layer_redo.push(std::mem::replace(&mut self.cfg.masks, prev));
            self.after_layers_restored();
        }
    }

    pub(crate) fn redo_layers(&mut self) {
        if let Some(next) = self.layer_redo.pop() {
            self.layer_undo.push(std::mem::replace(&mut self.cfg.masks, next));
            self.after_layers_restored();
        }
    }

    fn after_layers_restored(&mut self) {
        let n = self.cfg.masks.layers.len();
        let keep_tool = self.tool;
        self.select_layer(self.selected_layer.filter(|i| *i < n).or(n.checked_sub(1)));
        // Keep panning if the user was panning; never leave the layer tool on a layer
        // that has nothing to drag.
        if keep_tool != CanvasTool::EditLayer && self.tool == CanvasTool::EditLayer {
            self.tool = keep_tool;
        }
        self.on_layers_edited();
    }

    /// Forget selection, undo history and cached planes (another sequence was loaded).
    pub(crate) fn reset_layer_session(&mut self) {
        self.selected_layer = None;
        self.layer_undo.clear();
        self.layer_redo.clear();
        self.layer_planes = None;
        self.layer_overlay_tex = None;
        self.layer_drag = None;
        self.layer_stroke_last = None;
        if self.tool == CanvasTool::EditLayer {
            self.tool = CanvasTool::Pan;
        }
    }

    /// Something about the layers changed: redraw the preview now.
    pub(crate) fn on_layers_edited(&mut self) {
        self.preview_full_res = false;
        self.textures_dirty = true;
    }

    /// Select layer `idx`; layers edited on the image switch the canvas to the layer tool.
    pub(crate) fn select_layer(&mut self, idx: Option<usize>) {
        self.selected_layer = idx.filter(|i| *i < self.cfg.masks.layers.len());
        let on_canvas = self
            .selected_layer
            .map(|i| &self.cfg.masks.layers[i].shape)
            .is_some_and(|s| matches!(s, MaskShape::Radial(_) | MaskShape::Brush(_)));
        self.tool = if on_canvas { CanvasTool::EditLayer } else { CanvasTool::Pan };
        self.layer_drag = None;
        self.layer_stroke_last = None;
    }

    /// Add a layer of the given kind and select it.
    pub(crate) fn add_layer(&mut self, kind: LayerKind) {
        let shape = match kind {
            LayerKind::Radial => MaskShape::Radial(RadialMask::default()),
            LayerKind::Brush => {
                // The raster takes the aspect of the frame; 3:2 until a frame is loaded.
                let (w, h) = self.current_image.as_ref().map_or((3, 2), |i| (i.width, i.height));
                MaskShape::Brush(BrushMask::for_frame(w, h))
            }
            LayerKind::Sky => MaskShape::Sky,
            LayerKind::Foreground => MaskShape::Foreground,
        };
        self.push_layers_undo();
        let idx = self.cfg.masks.add(shape);
        self.select_layer(Some(idx));
        self.on_layers_edited();
    }

    /// The `Masks` block of the Photo Adjustments & Masks card.
    pub(crate) fn mask_layers_block(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Masks");
        let before = self.cfg.masks.clone();
        let p = crate::ui::theme::palette(ui.visuals());

        toggle_row(ui, "Enable masks", &mut self.cfg.masks.enabled)
            .on_hover_text("Master switch for all mask layers; off keeps the layers but applies none of them");

        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Add").color(p.muted));
            for (kind, label, tip) in [
                (LayerKind::Radial, "Radial", "Elliptical gradient you place and shape on the image"),
                (LayerKind::Brush, "Brush", "A mask you paint on the image"),
                (LayerKind::Sky, "Sky", "Everything the sky mask covers (Freeze Ground & Sky Mask card)"),
                (LayerKind::Foreground, "Foreground", "Everything the sky mask does not cover"),
            ] {
                if ui.button(label).on_hover_text(tip).clicked() {
                    self.add_layer(kind);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.layer_undo.is_empty(), |ui| {
                if icon_button(ui, ph::ARROW_COUNTER_CLOCKWISE, "Undo the last brush stroke or layer change", false)
                    .clicked()
                {
                    self.undo_layers();
                }
            });
            ui.add_enabled_ui(!self.layer_redo.is_empty(), |ui| {
                if icon_button(ui, ph::ARROW_CLOCKWISE, "Redo", false).clicked() {
                    self.redo_layers();
                }
            });
            toggle_row(ui, "Show mask", &mut self.show_layer_overlay)
                .on_hover_text("Tint the area the selected layer covers");
        });

        if self.cfg.masks.layers.is_empty() {
            ui.label(
                egui::RichText::new("No layers. Add one to adjust only a part of the picture.")
                    .small()
                    .weak(),
            );
            return;
        }

        // Layer list, bottom layer first (the order they are applied in).
        let mut select = None;
        for (i, layer) in self.cfg.masks.layers.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                toggle(ui, &mut layer.enabled).on_hover_text("Layer on / off");
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                let label = format!("{}  ·  {}", layer.name, layer.shape.label());
                if ui
                    .selectable_label(self.selected_layer == Some(i), &label)
                    .on_hover_text(&label)
                    .clicked()
                {
                    select = Some(i);
                }
            });
        }
        if let Some(i) = select {
            self.select_layer(Some(i));
        }

        let Some(idx) = self.selected_layer.filter(|i| *i < self.cfg.masks.layers.len()) else {
            ui.label(egui::RichText::new("Select a layer to edit it.").small().weak());
            if self.cfg.masks != before {
                self.on_layers_edited();
            }
            return;
        };

        ui.add_space(4.0);
        let count = self.cfg.masks.layers.len();
        let mut op = None;
        ui.horizontal(|ui| {
            // What the four icon buttons and the margin of the text field leave. A row wider than
            // the panel would make the panel grow with every frame.
            let button_w = (16.0 + 2.0 * ui.spacing().button_padding.x).max(28.0);
            let buttons = 4.0 * (button_w + ui.spacing().item_spacing.x);
            let name_w = (ui.available_width() - buttons - 8.0).clamp(60.0, 200.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.cfg.masks.layers[idx].name)
                    .desired_width(name_w)
                    .hint_text("Layer name"),
            )
            .on_hover_text("Rename the layer");
            ui.add_enabled_ui(idx > 0, |ui| {
                if icon_button(ui, ph::CARET_UP, "Move up (applied earlier)", false).clicked() {
                    op = Some(LayerOp::Move(-1));
                }
            });
            ui.add_enabled_ui(idx + 1 < count, |ui| {
                if icon_button(ui, ph::CARET_DOWN, "Move down (applied later)", false).clicked() {
                    op = Some(LayerOp::Move(1));
                }
            });
            if icon_button(ui, ph::COPY, "Duplicate", false).clicked() {
                op = Some(LayerOp::Duplicate);
            }
            if icon_button(ui, ph::TRASH, "Delete layer", false).clicked() {
                op = Some(LayerOp::Delete);
            }
        });
        if let Some(op) = op {
            // The snapshot must be of the list before this frame's edits.
            if self.layer_undo.len() >= MAX_LAYER_UNDO {
                self.layer_undo.remove(0);
            }
            self.layer_undo.push(before.clone());
            self.layer_redo.clear();
            match op {
                LayerOp::Move(d) => {
                    if let Some(to) = self.cfg.masks.move_layer(idx, d) {
                        self.selected_layer = Some(to);
                    }
                }
                LayerOp::Duplicate => {
                    let copy = self.cfg.masks.duplicate(idx);
                    self.select_layer(copy);
                }
                LayerOp::Delete => {
                    self.cfg.masks.remove(idx);
                    let n = self.cfg.masks.layers.len();
                    self.select_layer(n.checked_sub(1).map(|last| idx.min(last)));
                }
            }
            self.on_layers_edited();
            return;
        }

        let layer = &mut self.cfg.masks.layers[idx];
        let radial = matches!(layer.shape, MaskShape::Radial(_));
        toggle_row(ui, "Invert", &mut layer.invert).on_hover_text("Act on everything outside the mask instead");
        slider_row_reset(
            ui,
            "Opacity",
            &mut layer.opacity,
            0.0..=1.0,
            "",
            Some("How strongly this layer's adjustments are applied"),
            1.0,
        );
        if radial {
            slider_row_reset(
                ui,
                "Feather",
                &mut layer.feather,
                0.0..=100.0,
                "%",
                Some("How much of the radius fades out: 0 is a hard edge, 100 fades from the centre"),
                RADIAL_FEATHER,
            );
        } else {
            slider_row_reset(
                ui,
                "Feather",
                &mut layer.feather,
                0.0..=MAX_FEATHER,
                "",
                Some("Softness of the mask edge, proportional to image size (pixels at a 1600 px short edge), so preview and export match"),
                RASTER_FEATHER,
            );
        }
        let a = &mut layer.adjust;
        slider_row_reset(ui, "Exposure", &mut a.exposure, -5.0..=5.0, " EV", Some("Brightness inside the mask, in stops"), 0.0);
        slider_row_reset(ui, "Contrast", &mut a.contrast, -100.0..=100.0, "", Some("Contrast inside the mask"), 0.0);
        slider_row_reset(ui, "Temperature", &mut a.temperature, -100.0..=100.0, "", Some("Cooler to warmer inside the mask"), 0.0);
        slider_row_reset(ui, "Tint", &mut a.tint, -100.0..=100.0, "", Some("Green to magenta inside the mask"), 0.0);
        slider_row_reset(ui, "Saturation", &mut a.saturation, -100.0..=100.0, "", Some("Colour strength inside the mask"), 0.0);

        let shape_kind = match &layer.shape {
            MaskShape::Radial(_) => LayerKind::Radial,
            MaskShape::Brush(_) => LayerKind::Brush,
            MaskShape::Sky => LayerKind::Sky,
            MaskShape::Foreground => LayerKind::Foreground,
        };
        match shape_kind {
            LayerKind::Radial | LayerKind::Brush => {
                let mut editing = self.tool == CanvasTool::EditLayer;
                if toggle_row(ui, "Edit on image", &mut editing)
                    .on_hover_text("On: dragging on the image edits this mask. Off: dragging pans the view")
                    .changed()
                {
                    self.tool = if editing { CanvasTool::EditLayer } else { CanvasTool::Pan };
                }
            }
            _ => {}
        }
        match shape_kind {
            LayerKind::Radial => {
                ui.label(
                    egui::RichText::new(
                        "Drag the centre dot to move, the round handle to set length and angle, the square handle to set width.",
                    )
                    .small()
                    .weak(),
                );
            }
            LayerKind::Brush => {
                segmented(ui, &mut self.layer_brush_erase, &[(false, "Paint"), (true, "Erase")]);
                let mut size = self.layer_brush_radius * 100.0;
                if slider_row(
                    ui,
                    "Brush size",
                    &mut size,
                    1.0..=30.0,
                    "%",
                    Some("Brush radius as a share of the image's short edge"),
                )
                .changed()
                {
                    self.layer_brush_radius = (size / 100.0).clamp(0.01, 0.30);
                }
                slider_row(
                    ui,
                    "Flow",
                    &mut self.layer_brush_flow,
                    0.05..=1.0,
                    "",
                    Some("How much one pass adds; low values build the mask up gradually"),
                );
                if ui
                    .button("Clear painting")
                    .on_hover_text("Erase everything painted on this layer")
                    .clicked()
                {
                    let (w, h) = match &self.cfg.masks.layers[idx].shape {
                        MaskShape::Brush(b) => (b.width(), b.height()),
                        _ => (3, 2),
                    };
                    self.layer_undo.push(before.clone());
                    self.layer_redo.clear();
                    self.cfg.masks.layers[idx].shape = MaskShape::Brush(BrushMask::for_frame(w, h));
                }
            }
            LayerKind::Sky | LayerKind::Foreground => {
                let all_sky = self.cfg.stack.ground_mode == GroundMode::AllSky;
                if all_sky || self.mask_untouched {
                    info_box(
                        ui,
                        ph::INFO,
                        if all_sky {
                            "Ground mode is All Sky: the whole frame counts as sky, so Foreground covers nothing."
                        } else {
                            "No sky mask painted yet: the whole frame counts as sky. Paint one in the Freeze Ground & Sky Mask card."
                        },
                    );
                }
            }
        }

        if self.cfg.masks != before {
            self.on_layers_edited();
        }
    }
}

/// The four mask types a layer can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerKind {
    Radial,
    Brush,
    Sky,
    Foreground,
}

enum LayerOp {
    Move(isize),
    Duplicate,
    Delete,
}
