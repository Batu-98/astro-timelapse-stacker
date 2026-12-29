//! The crop tool on the image: opening and closing it, its handles and its overlay.

use crate::panels::sidebar::Section;
use crate::prelude::*;

/// What a drag of the crop changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CropHandle {
    /// Inside the crop: the whole rectangle moves.
    Move,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl CropHandle {
    /// Which side it moves on each axis: -1 left / top, 1 right / bottom, 0 none.
    fn sides(self) -> (f32, f32) {
        match self {
            Self::Move => (0.0, 0.0),
            Self::Left => (-1.0, 0.0),
            Self::Right => (1.0, 0.0),
            Self::Top => (0.0, -1.0),
            Self::Bottom => (0.0, 1.0),
            Self::TopLeft => (-1.0, -1.0),
            Self::TopRight => (1.0, -1.0),
            Self::BottomLeft => (-1.0, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }

    fn cursor(self) -> egui::CursorIcon {
        match self {
            Self::Move => egui::CursorIcon::Move,
            Self::Left | Self::Right => egui::CursorIcon::ResizeHorizontal,
            Self::Top | Self::Bottom => egui::CursorIcon::ResizeVertical,
            Self::TopLeft | Self::BottomRight => egui::CursorIcon::ResizeNwSe,
            Self::TopRight | Self::BottomLeft => egui::CursorIcon::ResizeNeSw,
        }
    }
}

/// A drag of the crop: the handle, and the crop (as seen) and pointer where it began.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CropDrag {
    handle: CropHandle,
    start: CropRect,
    from: egui::Pos2,
}

/// One axis of a drag, in pixels: start and length of the crop, the side that moves, the space.
#[derive(Clone, Copy)]
struct Axis {
    start: f32,
    len: f32,
    side: f32,
    size: f32,
}

impl Axis {
    /// The longest the crop can get on this axis while what must stay in place does.
    fn room(self) -> f32 {
        if self.side > 0.0 {
            self.size - self.start
        } else if self.side < 0.0 {
            self.start + self.len
        } else {
            let middle = self.start + self.len / 2.0;
            2.0 * middle.min(self.size - middle)
        }
    }

    /// Where a crop of the new length starts: the opposite side stays, or else the middle.
    fn start_for(self, len: f32) -> f32 {
        let start = if self.side > 0.0 {
            self.start
        } else if self.side < 0.0 {
            self.start + self.len - len
        } else {
            self.start + (self.len - len) / 2.0
        };
        start.clamp(0.0, (self.size - len).max(0.0))
    }
}

/// `start` is the rectangle at the press and `by` the movement since, both as fractions of the
/// turned frame of `frame` pixels; `ratio` is width / height in pixels. The result is inside the
/// frame and, where the frame allows it, at least [`MIN_CROP_PX`] on each side.
pub(crate) fn drag_crop(
    start: CropRect,
    handle: CropHandle,
    by: (f32, f32),
    ratio: Option<f32>,
    frame: (u32, u32),
) -> CropRect {
    let (fw, fh) = (frame.0.max(1) as f32, frame.1.max(1) as f32);
    let (dx, dy) = (by.0 * fw, by.1 * fh);
    let (sx, sy) = handle.sides();
    let x = Axis { start: start.x * fw, len: start.w * fw, side: sx, size: fw };
    let y = Axis { start: start.y * fh, len: start.h * fh, side: sy, size: fh };
    if handle == CropHandle::Move {
        let moved = |a: Axis, d: f32| (a.start + d).clamp(0.0, (a.size - a.len).max(0.0));
        return CropRect { x: moved(x, dx) / fw, y: moved(y, dy) / fh, ..start };
    }
    let least = MIN_CROP_PX as f32;
    let (w, h) = match ratio {
        None => {
            let side = |a: Axis, d: f32| if a.side == 0.0 { a.len } else { (a.len + a.side * d).max(least).min(a.room()) };
            (side(x, dx), side(y, dy))
        }
        Some(r) => {
            // Everything as a width. On a corner the axis that moved more decides.
            let by_width = sy == 0.0 || (sx != 0.0 && dx.abs() >= dy.abs() * r);
            let wanted = if by_width { x.len + sx * dx } else { (y.len + sy * dy) * r };
            let w = wanted.max(least.max(least * r)).min(x.room().min(y.room() * r));
            (w, w / r)
        }
    };
    CropRect { x: x.start_for(w) / fw, y: y.start_for(h) / fh, w: w / fw, h: h / fh }
}

/// How far from a handle or an edge, in points, it can still be grabbed.
const GRAB: f32 = 16.0;

/// The handle under `at`: the nearest corner, then an edge, then the inside.
fn handle_at(crop: egui::Rect, at: egui::Pos2) -> Option<CropHandle> {
    let corners = [
        (CropHandle::TopLeft, crop.left_top()),
        (CropHandle::TopRight, crop.right_top()),
        (CropHandle::BottomLeft, crop.left_bottom()),
        (CropHandle::BottomRight, crop.right_bottom()),
    ];
    let edges = [
        (CropHandle::Left, (at.x - crop.left()).abs()),
        (CropHandle::Right, (at.x - crop.right()).abs()),
        (CropHandle::Top, (at.y - crop.top()).abs()),
        (CropHandle::Bottom, (at.y - crop.bottom()).abs()),
    ];
    let nearest = |list: Vec<(CropHandle, f32)>| {
        let near = list.into_iter().filter(|(_, d)| *d <= GRAB);
        near.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(h, _)| h)
    };
    if !crop.expand(GRAB).contains(at) {
        return None;
    }
    // In the middle of a small crop everything is near; it can still be moved there.
    if (at - crop.center()).abs().max_elem() < crop.size().min_elem() / 6.0 {
        return Some(CropHandle::Move);
    }
    nearest(corners.map(|(h, p)| (h, p.distance(at))).to_vec())
        .or_else(|| nearest(edges.to_vec()))
        .or(crop.contains(at).then_some(CropHandle::Move))
}

impl TlStackApp {
    /// Size of the open photo before rotate and flip.
    fn sensor_size(&self) -> Option<(u32, u32)> {
        self.current_image.as_ref().map(|i| (i.width, i.height))
    }

    /// Part of the turned frame that the preview shows of a picture of `sensor` pixels. `None`
    /// is all of it: there is no crop, or it is being edited.
    pub(crate) fn shown_part(&self, sensor: (u32, u32)) -> Option<PxRect> {
        if self.crop_before.is_some() {
            return None;
        }
        self.cfg.crop.pixels(sensor, self.cfg.orientation)
    }

    /// [`Self::shown_part`] of the open photo.
    pub(crate) fn shown_crop(&self) -> Option<PxRect> {
        self.shown_part(self.sensor_size()?)
    }

    /// Size in photo pixels of what the preview shows.
    pub(crate) fn shown_dimensions(&self) -> Option<(u32, u32)> {
        let (w, h) = self.sensor_size()?;
        Some(self.shown_crop().map_or(self.cfg.orientation.output_dimensions(w, h), |p| (p.w, p.h)))
    }

    /// Show the whole frame with the crop on it. The crop from now comes back with
    /// [`Self::cancel_crop`].
    pub(crate) fn open_crop_tool(&mut self) {
        if self.crop_before.is_some() || self.current_image.is_none() {
            return;
        }
        self.set_open_section(Some(Section::Develop));
        self.crop_before = Some(self.cfg.crop);
        self.after_crop_tool_change();
    }

    /// Close the tool and keep the crop.
    pub(crate) fn finish_crop(&mut self) {
        if self.crop_before.take().is_none() {
            return;
        }
        if self.sensor_size().is_some_and(|s| self.cfg.crop.pixels(s, self.cfg.orientation).is_none()) {
            self.cfg.crop.rect = None; // the whole frame
        }
        self.after_crop_tool_change();
    }

    /// Close the tool and go back to the crop from before it was opened.
    pub(crate) fn cancel_crop(&mut self) {
        if let Some(before) = self.crop_before.take() {
            self.cfg.crop = before;
            self.after_crop_tool_change();
        }
    }

    /// No crop at all.
    pub(crate) fn reset_crop(&mut self) {
        self.cfg.crop = Crop::default();
        self.after_crop_tool_change();
    }

    fn after_crop_tool_change(&mut self) {
        self.crop_drag = None;
        self.textures_dirty = true;
        self.fit_view();
    }

    /// Lock `ratio` and fit the largest crop of it around the middle of the current one.
    pub(crate) fn set_crop_ratio(&mut self, ratio: CropRatio) {
        self.cfg.crop.ratio = ratio;
        let Some(sensor) = self.sensor_size() else {
            return;
        };
        let o = self.cfg.orientation;
        if let Some(value) = ratio.view_value(sensor, o) {
            let now = self.crop_as_seen();
            let centre = (now.x + now.w / 2.0, now.y + now.h / 2.0);
            let fitted = CropRect::largest(value, o.output_dimensions(sensor.0, sensor.1), centre);
            self.cfg.crop.rect = Some(CropRect::from_view(fitted, o));
        }
    }

    /// The crop in the turned frame; the whole frame when there is none.
    fn crop_as_seen(&self) -> CropRect {
        let rect = self.cfg.crop.rect.and_then(CropRect::sanitized);
        rect.unwrap_or(CropRect::FULL).to_view(self.cfg.orientation)
    }

    /// Draw and drag the crop while its tool is open. `img_rect` is where the whole frame is
    /// drawn; `busy` is true while the pointer is panning. Only the overlay changes: the picture
    /// is not computed again.
    pub(crate) fn crop_canvas(&mut self, ui: &egui::Ui, resp: &egui::Response, img_rect: egui::Rect, busy: bool) {
        let (true, Some(sensor)) = (self.crop_before.is_some(), self.sensor_size()) else {
            return;
        };
        let o = self.cfg.orientation;
        let on_screen = |r: CropRect| {
            let min = img_rect.min + egui::vec2(r.x, r.y) * img_rect.size();
            egui::Rect::from_min_size(min, egui::vec2(r.w, r.h) * img_rect.size())
        };

        // Where the button went down: a fast pointer has left the handle by the time it is a drag.
        let press = ui.input(|i| i.pointer.press_origin());
        if resp.drag_started() && !busy {
            let start = self.crop_as_seen();
            self.crop_drag = press.or(resp.interact_pointer_pos()).and_then(|from| {
                handle_at(on_screen(start), from).map(|handle| CropDrag { handle, start, from })
            });
        }
        if let (Some(drag), true, Some(at)) = (self.crop_drag, resp.dragged(), resp.interact_pointer_pos()) {
            let by = (at - drag.from) / img_rect.size();
            let ratio = self.cfg.crop.ratio.view_value(sensor, o);
            let new = drag_crop(drag.start, drag.handle, (by.x, by.y), ratio, o.output_dimensions(sensor.0, sensor.1));
            self.cfg.crop.rect = Some(CropRect::from_view(new, o));
            ui.ctx().request_repaint();
        }
        if !resp.dragged() {
            self.crop_drag = None;
        }

        let crop = on_screen(self.crop_as_seen());
        let hovered = resp.hover_pos().filter(|_| !busy).and_then(|p| handle_at(crop, p));
        if let Some(handle) = self.crop_drag.map(|d| d.handle).or(hovered) {
            ui.output_mut(|out| out.cursor_icon = handle.cursor());
        }
        paint_crop(&ui.painter_at(ui.clip_rect()), img_rect, crop);
    }
}

/// Shade outside the crop, thirds, frame and handles.
fn paint_crop(painter: &egui::Painter, img: egui::Rect, crop: egui::Rect) {
    let shade = egui::Color32::from_black_alpha(153);
    for part in [
        egui::Rect::from_min_max(img.min, egui::pos2(img.right(), crop.top())),
        egui::Rect::from_min_max(egui::pos2(img.left(), crop.bottom()), img.max),
        egui::Rect::from_min_max(egui::pos2(img.left(), crop.top()), egui::pos2(crop.left(), crop.bottom())),
        egui::Rect::from_min_max(egui::pos2(crop.right(), crop.top()), egui::pos2(img.right(), crop.bottom())),
    ] {
        if part.is_positive() {
            painter.rect_filled(part, 0.0, shade);
        }
    }
    let thin = egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(90));
    for third in [1.0 / 3.0, 2.0 / 3.0] {
        painter.vline(crop.left() + crop.width() * third, crop.y_range(), thin);
        painter.hline(crop.x_range(), crop.top() + crop.height() * third, thin);
    }
    // Dark below white, so that it shows on bright pictures too.
    let dark = |w: f32| egui::Stroke::new(w, egui::Color32::from_black_alpha(170));
    let white = |w: f32| egui::Stroke::new(w, egui::Color32::WHITE);
    painter.rect_stroke(crop, 0.0, dark(3.0), egui::StrokeKind::Middle);
    painter.rect_stroke(crop, 0.0, white(1.0), egui::StrokeKind::Middle);
    let arm = 18.0_f32.min(crop.width() / 3.0).min(crop.height() / 3.0);
    let (c, half) = (crop.center(), arm / 2.0);
    let mut lines = Vec::new();
    for (corner, dx, dy) in [
        (crop.left_top(), arm, arm),
        (crop.right_top(), -arm, arm),
        (crop.left_bottom(), arm, -arm),
        (crop.right_bottom(), -arm, -arm),
    ] {
        lines.push([corner, corner + egui::vec2(dx, 0.0)]);
        lines.push([corner, corner + egui::vec2(0.0, dy)]);
    }
    for x in [crop.left(), crop.right()] {
        lines.push([egui::pos2(x, c.y - half), egui::pos2(x, c.y + half)]);
    }
    for y in [crop.top(), crop.bottom()] {
        lines.push([egui::pos2(c.x - half, y), egui::pos2(c.x + half, y)]);
    }
    for stroke in [dark(6.0), white(4.0)] {
        for line in &lines {
            painter.line_segment(*line, stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: (u32, u32) = (6000, 4000);
    const START: CropRect = CropRect { x: 0.25, y: 0.25, w: 0.5, h: 0.5 };
    const HANDLES: [CropHandle; 9] = [
        CropHandle::Move,
        CropHandle::Left,
        CropHandle::Right,
        CropHandle::Top,
        CropHandle::Bottom,
        CropHandle::TopLeft,
        CropHandle::TopRight,
        CropHandle::BottomLeft,
        CropHandle::BottomRight,
    ];

    #[test]
    fn dragging_stays_inside_and_keeps_the_ratio() {
        for ratio in [None, Some(1.5), Some(16.0 / 9.0), Some(9.0 / 16.0)] {
            let start = ratio.map_or(START, |r| {
                let l = CropRect::largest(r, FRAME, (0.5, 0.5));
                CropRect { x: 0.5 - l.w / 4.0, y: 0.5 - l.h / 4.0, w: l.w / 2.0, h: l.h / 2.0 }
            });
            for handle in HANDLES {
                for by in [(0.1, 0.05), (-0.1, 0.2), (2.0, 2.0), (-2.0, -2.0), (2.0, -2.0)] {
                    let r = drag_crop(start, handle, by, ratio, FRAME);
                    let what = format!("{handle:?} {by:?} {ratio:?}: {r:?}");
                    assert!(r.x >= -1e-5 && r.y >= -1e-5 && r.x + r.w <= 1.00001 && r.y + r.h <= 1.00001, "{what}");
                    assert!(r.w * 6000.0 >= 63.9 && r.h * 4000.0 >= 63.9, "{what}");
                    if let Some(want) = ratio {
                        assert!((r.w * 6000.0 / (r.h * 4000.0) / want - 1.0).abs() < 1e-3, "{what}");
                    }
                    if handle == CropHandle::Move {
                        assert!((r.w - start.w).abs() < 1e-5 && (r.h - start.h).abs() < 1e-5, "{what}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_opposite_corner_stays() {
        let r = drag_crop(START, CropHandle::TopLeft, (0.1, 0.05), None, FRAME);
        assert!((r.x - 0.35).abs() < 1e-5 && (r.y - 0.30).abs() < 1e-5);
        assert!((r.x + r.w - 0.75).abs() < 1e-5 && (r.y + r.h - 0.75).abs() < 1e-5);
        // Locked: the pointer moved 600 px to the left and 100 px up, so the width decides.
        let r = drag_crop(START, CropHandle::TopLeft, (-0.1, -0.025), Some(1.5), FRAME);
        assert!((r.x - 0.15).abs() < 1e-5 && (r.y - 0.15).abs() < 1e-5, "{r:?}");
        assert!((r.x + r.w - 0.75).abs() < 1e-5 && (r.y + r.h - 0.75).abs() < 1e-5);
        // An edge grows the other side evenly.
        let r = drag_crop(START, CropHandle::Right, (0.1, 0.3), Some(1.5), FRAME);
        assert!((r.x - 0.25).abs() < 1e-5 && (r.w - 0.6).abs() < 1e-5 && (r.y + r.h / 2.0 - 0.5).abs() < 1e-5);
    }

    #[test]
    fn a_frame_smaller_than_the_smallest_crop_does_not_panic() {
        for handle in HANDLES {
            for ratio in [None, Some(16.0 / 9.0)] {
                let r = drag_crop(CropRect::FULL, handle, (-0.3, 0.4), ratio, (40, 30));
                assert!(r.x >= -1e-5 && r.x + r.w <= 1.00001 && r.y >= -1e-5 && r.y + r.h <= 1.00001);
            }
        }
    }
}
