//! Editing mask layers on the image: radial handles, brush strokes and the mask tint.

use crate::panels::sidebar::Section;
use crate::prelude::*;

/// Which handle of a radial layer is being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerHandle {
    Centre,
    /// End of the first axis: sets its length and the angle.
    AxisA,
    /// End of the second axis: sets its length.
    AxisB,
}

/// Frame width / height in units of the short edge (radial radii are in those units).
fn short_edge_scale(sensor: (u32, u32)) -> (f32, f32) {
    let short = sensor.0.min(sensor.1).max(1) as f32;
    (sensor.0 as f32 / short, sensor.1 as f32 / short)
}

/// Sensor-normalised positions of the centre, first-axis and second-axis handles.
pub(crate) fn radial_handles(mask: &RadialMask, sensor: (u32, u32)) -> [(f32, f32); 3] {
    let (sx, sy) = short_edge_scale(sensor);
    let (sin, cos) = mask.angle_deg.to_radians().sin_cos();
    [
        (mask.cx, mask.cy),
        (mask.cx + mask.rx * cos / sx, mask.cy + mask.rx * sin / sy),
        (mask.cx - mask.ry * sin / sx, mask.cy + mask.ry * cos / sy),
    ]
}

/// Point of the ellipse outline at parameter `t` (radians), sensor-normalised.
fn radial_outline_point(mask: &RadialMask, sensor: (u32, u32), t: f32) -> (f32, f32) {
    let (sx, sy) = short_edge_scale(sensor);
    let (sin, cos) = mask.angle_deg.to_radians().sin_cos();
    let (a, b) = (mask.rx * t.cos(), mask.ry * t.sin());
    (mask.cx + (a * cos - b * sin) / sx, mask.cy + (a * sin + b * cos) / sy)
}

/// Move `handle` of `mask` to the sensor-normalised point `p`.
pub(crate) fn drag_radial(mask: &mut RadialMask, handle: LayerHandle, p: (f32, f32), sensor: (u32, u32)) {
    let (sx, sy) = short_edge_scale(sensor);
    let (dx, dy) = ((p.0 - mask.cx) * sx, (p.1 - mask.cy) * sy);
    match handle {
        LayerHandle::Centre => {
            mask.cx = p.0.clamp(0.0, 1.0);
            mask.cy = p.1.clamp(0.0, 1.0);
        }
        LayerHandle::AxisA => {
            mask.rx = dx.hypot(dy).clamp(0.01, 3.0);
            mask.angle_deg = dy.atan2(dx).to_degrees();
        }
        LayerHandle::AxisB => mask.ry = dx.hypot(dy).clamp(0.01, 3.0),
    }
}

impl TlStackApp {
    /// Draw and edit the selected mask layer on the image. `resp` is the canvas response,
    /// `img_rect` where the whole frame is (or would be, with a crop) and `view_rect` the part of
    /// it that is shown; `busy` is true while the pointer is doing
    /// something else (panning, moving the split).
    pub(crate) fn layer_canvas(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        img_rect: egui::Rect,
        view_rect: egui::Rect,
        busy: bool,
    ) {
        if self.open_section != Some(Section::Develop) || !self.cfg.masks.enabled {
            return;
        }
        let Some(idx) = self.selected_layer.filter(|i| *i < self.cfg.masks.layers.len()) else {
            return;
        };
        let Some(sensor) = self.current_image.as_ref().map(|i| (i.width, i.height)) else {
            return;
        };
        let orientation = self.cfg.orientation;
        let painter = ui.painter_at(ui.clip_rect());
        let to_screen = |p: (f32, f32)| {
            let (vx, vy) = orientation.map_norm_point(p.0, p.1);
            egui::pos2(
                img_rect.left() + vx * img_rect.width(),
                img_rect.top() + vy * img_rect.height(),
            )
        };
        let to_sensor = |pos: egui::Pos2| {
            orientation.unmap_norm_point(
                (pos.x - img_rect.left()) / img_rect.width().max(1.0),
                (pos.y - img_rect.top()) / img_rect.height().max(1.0),
            )
        };

        if self.show_layer_overlay {
            if let Some(tex) = self.layer_overlay_texture(ui.ctx(), idx, sensor) {
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                painter.with_clip_rect(view_rect.intersect(ui.clip_rect())).image(tex, img_rect, uv, egui::Color32::WHITE);
            }
        }

        let editing = self.tool == CanvasTool::EditLayer && !busy;
        let accent = egui::Color32::from_rgb(250, 204, 21);
        match self.cfg.masks.layers[idx].shape.clone() {
            MaskShape::Radial(mut mask) => {
                let handles = radial_handles(&mask, sensor).map(to_screen);
                if editing {
                    if resp.drag_started() {
                        // Where the button went down: by the time egui calls it a drag, a fast
                        // pointer has already left the handle.
                        let pressed_at = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
                        self.layer_drag = pressed_at.and_then(|ptr| {
                            [LayerHandle::Centre, LayerHandle::AxisA, LayerHandle::AxisB]
                                .into_iter()
                                .zip(handles)
                                .map(|(h, pos)| (h, pos.distance(ptr)))
                                .filter(|(_, d)| *d <= 16.0)
                                .min_by(|a, b| a.1.total_cmp(&b.1))
                                .map(|(h, _)| h)
                        });
                        if self.layer_drag.is_some() {
                            self.push_layers_undo();
                        }
                    }
                    if let (true, Some(handle), Some(ptr)) = (resp.dragged(), self.layer_drag, resp.interact_pointer_pos()) {
                        drag_radial(&mut mask, handle, to_sensor(ptr), sensor);
                        self.cfg.masks.layers[idx].shape = MaskShape::Radial(mask);
                        self.on_layers_edited();
                    }
                }
                if !resp.dragged() {
                    self.layer_drag = None;
                }
                let outline: Vec<egui::Pos2> = (0..=72)
                    .map(|k| to_screen(radial_outline_point(&mask, sensor, k as f32 * std::f32::consts::TAU / 72.0)))
                    .collect();
                painter.add(egui::Shape::line(outline, egui::Stroke::new(1.5_f32, accent)));
                let handles = radial_handles(&mask, sensor).map(to_screen);
                let dark = egui::Stroke::new(1.5_f32, egui::Color32::BLACK);
                painter.circle(handles[0], 5.0, accent, dark);
                painter.circle(handles[1], 6.0, egui::Color32::WHITE, egui::Stroke::new(2.0_f32, accent));
                painter.rect(
                    egui::Rect::from_center_size(handles[2], egui::vec2(10.0, 10.0)),
                    egui::CornerRadius::same(1),
                    egui::Color32::WHITE,
                    egui::Stroke::new(2.0_f32, accent),
                    egui::StrokeKind::Inside,
                );
            }
            MaskShape::Brush(_) => {
                if editing {
                    let pointer = resp.interact_pointer_pos();
                    if resp.drag_started() || (resp.clicked() && self.layer_stroke_last.is_none()) {
                        self.push_layers_undo();
                    }
                    if let (true, Some(ptr)) = (resp.clicked() || resp.dragged(), pointer) {
                        // Beside a cropped picture its edge counts, never a part that the crop hides.
                        let shown = |pos: egui::Pos2| if view_rect == img_rect { pos } else { view_rect.clamp(pos) };
                        let p = to_sensor(shown(ptr));
                        // A drag is reported a little after the press: start where it began.
                        let press = painter.ctx().input(|i| i.pointer.press_origin()).filter(|_| resp.drag_started());
                        let from = self.layer_stroke_last.or(press.map(|p| to_sensor(shown(p)))).unwrap_or(p);
                        let (radius, flow, erase) = (self.layer_brush_radius, self.layer_brush_flow, self.layer_brush_erase);
                        if let MaskShape::Brush(brush) = &mut self.cfg.masks.layers[idx].shape {
                            if from == p {
                                brush.stamp(p.0, p.1, radius, flow, erase);
                            } else {
                                brush.stroke(from, p, radius, flow, erase);
                            }
                        }
                        self.layer_stroke_last = Some(p);
                        self.on_layers_edited();
                    }
                    if !resp.dragged() {
                        self.layer_stroke_last = None;
                    }
                    if let Some(hover) = resp.hover_pos() {
                        let r = self.layer_brush_radius * img_rect.width().min(img_rect.height());
                        let col = if self.layer_brush_erase {
                            egui::Color32::from_rgb(248, 113, 113)
                        } else {
                            accent
                        };
                        crate::panels::canvas::paint_brush_outline(&painter, hover, r, col);
                    }
                } else {
                    self.layer_stroke_last = None;
                }
            }
            MaskShape::Sky | MaskShape::Foreground => {}
        }
    }

    /// Tint texture of the area layer `idx` covers, in view orientation. Rebuilt only when
    /// the layer's geometry, the sky mask or the orientation changes.
    fn layer_overlay_texture(&mut self, ctx: &egui::Context, idx: usize, sensor: (u32, u32)) -> Option<egui::TextureId> {
        const OVERLAY_DIM: f32 = 320.0;
        let layer = self.cfg.masks.layers.get(idx)?.clone();
        let uses_sky = matches!(layer.shape, MaskShape::Sky | MaskShape::Foreground);
        let single = MaskStack {
            enabled: true,
            layers: vec![MaskLayer { enabled: true, ..layer }],
        };
        let sky_key = if uses_sky { self.sky_mask_key() } else { None };
        let orientation = self.cfg.orientation;
        let key = hash_stage_key(&(single.geometry_key(), sky_key, orientation, sensor));
        if let Some((k, tex)) = &self.layer_overlay_tex {
            if *k == key {
                return Some(tex.id());
            }
        }
        let scale = OVERLAY_DIM / sensor.0.max(sensor.1).max(1) as f32;
        let (sw, sh) = (
            ((sensor.0 as f32 * scale).round() as u32).max(1),
            ((sensor.1 as f32 * scale).round() as u32).max(1),
        );
        let sky = if uses_sky { self.layer_sky_mask() } else { None };
        let planes = MaskPlanes::build(&single, sw, sh, sky);
        let (vw, vh) = orientation.output_dimensions(sw, sh);
        let mut rgba = vec![0u8; (vw * vh * 4) as usize];
        for (i, px) in rgba.chunks_mut(4).enumerate() {
            let (x, y) = (i as u32 % vw, i as u32 / vw);
            let (u, v) = orientation.unmap_norm_point((x as f32 + 0.5) / vw as f32, (y as f32 + 0.5) / vh as f32);
            let a = planes.layer_alpha(0, u, v);
            px.copy_from_slice(&[239, 68, 68, (a * 105.0) as u8]);
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([vw as usize, vh as usize], &rgba);
        let tex = ctx.load_texture("layer_overlay", image, egui::TextureOptions::LINEAR);
        let id = tex.id();
        self.layer_overlay_tex = Some((key, tex));
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_a_handle_puts_it_under_the_pointer() {
        for sensor in [(6000u32, 4000u32), (4000, 6000), (1000, 1000)] {
            let mut m = RadialMask::default();
            drag_radial(&mut m, LayerHandle::Centre, (0.3, 0.7), sensor);
            drag_radial(&mut m, LayerHandle::AxisA, (0.45, 0.55), sensor);
            drag_radial(&mut m, LayerHandle::AxisB, (0.36, 0.78), sensor);
            let h = radial_handles(&m, sensor);
            assert!((h[0].0 - 0.3).abs() < 1e-5 && (h[0].1 - 0.7).abs() < 1e-5);
            assert!((h[1].0 - 0.45).abs() < 1e-5 && (h[1].1 - 0.55).abs() < 1e-5, "{sensor:?}: {h:?}");
            // The second axis is perpendicular to the first; only its length follows the pointer.
            let (sx, sy) = short_edge_scale(sensor);
            let want = ((0.36f32 - 0.3) * sx).hypot((0.78 - 0.7) * sy);
            assert!((m.ry - want).abs() < 1e-5);
            let a = ((h[1].0 - h[0].0) * sx, (h[1].1 - h[0].1) * sy);
            let b = ((h[2].0 - h[0].0) * sx, (h[2].1 - h[0].1) * sy);
            assert!((a.0 * b.0 + a.1 * b.1).abs() < 1e-5, "axes must stay perpendicular");
            // The outline passes through both axis handles.
            let p0 = radial_outline_point(&m, sensor, 0.0);
            let p1 = radial_outline_point(&m, sensor, std::f32::consts::FRAC_PI_2);
            assert!((p0.0 - h[1].0).abs() < 1e-5 && (p0.1 - h[1].1).abs() < 1e-5);
            assert!((p1.0 - h[2].0).abs() < 1e-5 && (p1.1 - h[2].1).abs() < 1e-5);
        }
    }

    #[test]
    fn a_fast_drag_still_grabs_the_handle_it_was_pressed_on() {
        let mut app = TlStackApp::new_for_test();
        app.current_image = Some(LinearImage::new_zeroed(600, 400));
        app.open_section = Some(Section::Develop);
        app.cfg.masks.enabled = true;
        app.cfg.masks.layers = vec![MaskLayer { shape: MaskShape::Radial(RadialMask::default()), ..Default::default() }];
        app.selected_layer = Some(0);
        app.show_layer_overlay = false;
        app.tool = CanvasTool::EditLayer;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let start = RadialMask::default();
        let from = egui::pos2(start.cx * 600.0, start.cy * 400.0);
        let to = from + egui::vec2(90.0, 60.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        // The pointer is 108 points away by the first frame that counts as a drag.
        let frames = [
            vec![],
            vec![egui::Event::PointerMoved(from)],
            vec![button(from, true)],
            vec![egui::Event::PointerMoved(to)],
            vec![button(to, false)],
        ];
        for (i, events) in frames.into_iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(rect),
                time: Some(i as f64 * 0.02),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());
                    app.layer_canvas(ui, &resp, rect, rect, false);
                });
            });
        }
        let MaskShape::Radial(m) = &app.cfg.masks.layers[0].shape else { unreachable!() };
        assert!((m.cx - to.x / 600.0).abs() < 1e-3 && (m.cy - to.y / 400.0).abs() < 1e-3, "{m:?}");
    }

    #[test]
    fn handle_positions_agree_with_where_the_mask_acts() {
        // Just inside the first-axis handle the layer acts, just outside it does not.
        let sensor = (600u32, 400u32);
        let mut m = RadialMask::default();
        drag_radial(&mut m, LayerHandle::Centre, (0.4, 0.5), sensor);
        drag_radial(&mut m, LayerHandle::AxisA, (0.62, 0.68), sensor);
        drag_radial(&mut m, LayerHandle::AxisB, (0.35, 0.56), sensor);
        let stack = MaskStack {
            enabled: true,
            layers: vec![MaskLayer {
                feather: 0.0,
                shape: MaskShape::Radial(m),
                ..Default::default()
            }],
        };
        let planes = MaskPlanes::build(&stack, sensor.0, sensor.1, None);
        let h = radial_handles(&m, sensor);
        for handle in [h[1], h[2]] {
            let towards = |t: f32| (h[0].0 + (handle.0 - h[0].0) * t, h[0].1 + (handle.1 - h[0].1) * t);
            let (inside, outside) = (towards(0.95), towards(1.05));
            assert_eq!(planes.layer_alpha(0, inside.0, inside.1), 1.0);
            assert_eq!(planes.layer_alpha(0, outside.0, outside.1), 0.0);
        }
    }
}
