//! Tone curve editor: drag points, click the curve to add one, double-click or right-click a
//! point to remove it. The curve drawn is the one applied (monotone cubic Hermite).

use eframe::egui;
use egui::{Color32, CornerRadius, Pos2, Sense, Stroke, Ui};
use tlstack_core::CurvePoints;

use crate::ui::theme::palette;

/// Smallest horizontal gap kept between two neighbouring points.
const MIN_GAP: f32 = 0.02;

/// Index of the point closest to `pos` (curve coordinates) within `radius`, if any.
pub(crate) fn nearest_point(points: &CurvePoints, pos: [f32; 2], radius: f32) -> Option<usize> {
    points
        .0
        .iter()
        .enumerate()
        .map(|(i, p)| (i, (p[0] - pos[0]).hypot(p[1] - pos[1])))
        .filter(|(_, d)| *d <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Insert a point at `pos`, keeping the list sorted; returns its index. `None` when it would
/// sit too close to an existing point.
pub(crate) fn insert_point(points: &mut CurvePoints, pos: [f32; 2]) -> Option<usize> {
    let x = pos[0].clamp(0.0, 1.0);
    if points.0.iter().any(|p| (p[0] - x).abs() < MIN_GAP) {
        return None;
    }
    let at = points.0.iter().position(|p| p[0] > x).unwrap_or(points.0.len());
    points.0.insert(at, [x, pos[1].clamp(0.0, 1.0)]);
    Some(at)
}

/// Move point `idx` to `pos`. The two end points keep their `x`; inner points stay between
/// their neighbours, so the order never changes.
pub(crate) fn move_point(points: &mut CurvePoints, idx: usize, pos: [f32; 2]) {
    let n = points.0.len();
    if idx >= n {
        return;
    }
    let x = if idx == 0 || idx + 1 == n {
        points.0[idx][0]
    } else {
        let (lo, hi) = (points.0[idx - 1][0] + MIN_GAP, points.0[idx + 1][0] - MIN_GAP);
        if lo <= hi {
            pos[0].clamp(lo, hi)
        } else {
            points.0[idx][0]
        }
    };
    points.0[idx] = [x, pos[1].clamp(0.0, 1.0)];
}

/// Remove an inner point; the end points cannot be removed.
pub(crate) fn remove_point(points: &mut CurvePoints, idx: usize) -> bool {
    if idx == 0 || idx + 1 >= points.0.len() {
        return false;
    }
    points.0.remove(idx);
    true
}

/// Draw the editor for `points`. Returns true when the curve was changed.
pub(crate) fn curve_editor(ui: &mut Ui, id_salt: &str, points: &mut CurvePoints, line: Color32) -> bool {
    let p = palette(ui.visuals());
    let side = ui.available_width().clamp(120.0, 260.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), Sense::click_and_drag());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let inner = rect.shrink(6.0);
    let to_screen =
        |c: [f32; 2]| Pos2::new(inner.left() + c[0] * inner.width(), inner.bottom() - c[1] * inner.height());
    let to_curve = |s: Pos2| {
        [
            ((s.x - inner.left()) / inner.width()).clamp(0.0, 1.0),
            ((inner.bottom() - s.y) / inner.height()).clamp(0.0, 1.0),
        ]
    };
    let grab = 10.0 / inner.width();
    let drag_id = ui.id().with(("curve_drag", id_salt));
    let mut changed = false;

    if let Some(pos) = resp.interact_pointer_pos() {
        let c = to_curve(pos);
        if resp.double_clicked() || resp.secondary_clicked() {
            if let Some(i) = nearest_point(points, c, grab) {
                changed |= remove_point(points, i);
            }
        } else if resp.drag_started() || (resp.clicked() && nearest_point(points, c, grab).is_none()) {
            let idx = nearest_point(points, c, grab).or_else(|| {
                let added = insert_point(points, c);
                changed |= added.is_some();
                added
            });
            ui.data_mut(|d| d.insert_temp(drag_id, idx));
        }
        if resp.dragged() {
            if let Some(i) = ui.data(|d| d.get_temp::<Option<usize>>(drag_id)).flatten() {
                let before = points.0.get(i).copied();
                move_point(points, i, c);
                changed |= points.0.get(i).copied() != before;
            }
        }
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.insert_temp(drag_id, None::<usize>));
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(4), p.field);
    for k in 1..4 {
        let t = k as f32 / 4.0;
        let grid = Stroke::new(1.0_f32, p.line);
        painter.line_segment([to_screen([t, 0.0]), to_screen([t, 1.0])], grid);
        painter.line_segment([to_screen([0.0, t]), to_screen([1.0, t])], grid);
    }
    painter.line_segment([to_screen([0.0, 0.0]), to_screen([1.0, 1.0])], Stroke::new(1.0_f32, p.faint));
    let samples = points.sample(96);
    let path: Vec<Pos2> = samples
        .iter()
        .enumerate()
        .map(|(i, y)| to_screen([i as f32 / 95.0, *y]))
        .collect();
    painter.add(egui::Shape::line(path, Stroke::new(2.0_f32, line)));
    let hovered = resp.hover_pos().and_then(|pos| nearest_point(points, to_curve(pos), grab));
    for (i, pt) in points.0.iter().enumerate() {
        let r = if hovered == Some(i) { 5.0 } else { 3.5 };
        painter.circle(to_screen(*pt), r, p.card, Stroke::new(1.5_f32, line));
    }
    resp.on_hover_text(
        "Drag a point to bend the curve · click to add a point · double-click or right-click a point to remove it",
    );
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_stay_sorted_and_end_points_stay_put() {
        let mut c = CurvePoints::default();
        let i = insert_point(&mut c, [0.5, 0.7]).unwrap();
        assert_eq!(i, 1);
        assert_eq!(insert_point(&mut c, [0.505, 0.2]), None, "too close to an existing point");
        let j = insert_point(&mut c, [0.2, 0.1]).unwrap();
        assert_eq!((j, c.0.len()), (1, 4));
        assert!(c.0.windows(2).all(|w| w[0][0] < w[1][0]));

        // An inner point cannot be dragged past its neighbours.
        move_point(&mut c, 1, [0.9, 0.3]);
        assert!(c.0[1][0] < c.0[2][0] && (c.0[1][1] - 0.3).abs() < 1e-6);
        move_point(&mut c, 2, [-1.0, 2.0]);
        assert!(c.0[2][0] > c.0[1][0] && c.0[2][1] == 1.0);
        // End points move only vertically.
        move_point(&mut c, 0, [0.4, 0.15]);
        assert_eq!(c.0[0], [0.0, 0.15]);
        move_point(&mut c, 3, [0.1, 0.8]);
        assert_eq!(c.0[3], [1.0, 0.8]);
        assert_eq!(c.sanitized(), c, "the editor never produces a curve that needs repair");

        assert!(!remove_point(&mut c, 0) && !remove_point(&mut c, 3));
        assert!(remove_point(&mut c, 1));
        assert_eq!(c.0.len(), 3);
    }

    #[test]
    fn nearest_point_respects_the_grab_radius() {
        let c = CurvePoints(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        assert_eq!(nearest_point(&c, [0.52, 0.61], 0.05), Some(1));
        assert_eq!(nearest_point(&c, [0.3, 0.3], 0.05), None);
        assert_eq!(nearest_point(&c, [0.98, 0.99], 0.05), Some(2));
    }

    #[test]
    fn editor_lays_out_headlessly_without_changing_the_curve() {
        let ctx = egui::Context::default();
        let mut c = CurvePoints(vec![[0.0, 0.0], [0.4, 0.55], [1.0, 1.0]]);
        let before = c.clone();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(!curve_editor(ui, "t", &mut c, Color32::WHITE));
            });
        });
        assert_eq!(c, before);
    }
}
