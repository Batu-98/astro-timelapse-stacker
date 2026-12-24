//! Frame scrubber: a timeline track with the stacking window band and excluded-frame markers.

use eframe::egui;
use egui::{CornerRadius, Rect, Sense, Ui};

use crate::ui::theme::palette;

/// X of frame `idx`'s centre; frame centres span the whole width (a lone frame sits in the middle).
pub(crate) fn index_to_x(idx: usize, n: usize, left: f32, width: f32) -> f32 {
    if n <= 1 {
        return left + width / 2.0;
    }
    left + width * idx.min(n - 1) as f32 / (n - 1) as f32
}

/// Nearest frame index for `x`, clamped to `0..n`.
pub(crate) fn x_to_index(x: f32, n: usize, left: f32, width: f32) -> usize {
    if n <= 1 || width <= 0.0 {
        return 0;
    }
    let t = ((x - left) / width).clamp(0.0, 1.0);
    ((t * (n - 1) as f32).round() as usize).min(n - 1)
}

/// Pixel ranges `[start, end)` covering excluded frames, merged per pixel so a long sequence
/// never produces more runs than there are pixels. O(n).
pub(crate) fn excluded_runs(excluded: &[bool], width_px: usize) -> Vec<(usize, usize)> {
    let n = excluded.len();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    if n == 0 || width_px == 0 {
        return runs;
    }
    let w = width_px as f32;
    let half = if n > 1 { w / (n - 1) as f32 / 2.0 } else { w / 2.0 };
    for (i, _) in excluded.iter().enumerate().filter(|(_, &e)| e) {
        // Centred on the frame's x (as `index_to_x`), so the marker sits under the cursor.
        let c = index_to_x(i, n, 0.0, w);
        let start = ((c - half).floor().max(0.0) as usize).min(width_px - 1);
        let end = ((c + half).ceil() as usize).max(start + 1).min(width_px);
        match runs.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => runs.push((start, end)),
        }
    }
    runs
}

/// Timeline track. Returns a new frame index when the user clicks or drags.
pub(crate) fn scrubber(
    ui: &mut Ui,
    current: usize,
    n: usize,
    window: std::ops::Range<usize>,
    excluded: &[bool],
    keyframes: &[usize],
) -> Option<usize> {
    let p = palette(ui.visuals());
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), Sense::click_and_drag());
    if n == 0 || !ui.is_rect_visible(rect) {
        return None;
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let pad = 6.0;
    let left = rect.left() + pad;
    let width = (rect.width() - 2.0 * pad).max(1.0);
    let painter = ui.painter_at(rect.expand(2.0));
    let cy = rect.center().y;

    // Track
    let track = Rect::from_min_max(egui::pos2(left, cy - 3.0), egui::pos2(left + width, cy + 3.0));
    painter.rect_filled(track, CornerRadius::same(3), p.field);

    // Excluded frames
    let w_px = width.round().max(1.0) as usize;
    for (a, b) in excluded_runs(excluded, w_px) {
        let r = Rect::from_min_max(egui::pos2(left + a as f32, cy - 3.0), egui::pos2(left + b as f32, cy + 3.0));
        painter.rect_filled(r, CornerRadius::ZERO, p.warn.gamma_multiply(0.85));
    }

    // Stacking window band
    if window.end > window.start {
        let half = if n > 1 { width / (n - 1) as f32 / 2.0 } else { width / 2.0 };
        let x0 = (index_to_x(window.start, n, left, width) - half).max(left);
        let x1 = (index_to_x(window.end - 1, n, left, width) + half).min(left + width);
        let band = Rect::from_min_max(egui::pos2(x0, cy - 6.0), egui::pos2(x1.max(x0 + 2.0), cy + 6.0));
        painter.rect_filled(band, CornerRadius::same(3), p.accent.gamma_multiply(0.55));
    }

    // Keyframe markers: a small diamond above the track.
    for &k in keyframes.iter().filter(|k| **k < n) {
        let x = index_to_x(k, n, left, width);
        let c = egui::pos2(x, cy - 7.0);
        painter.add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(c.x, c.y - 3.5),
                egui::pos2(c.x + 3.5, c.y),
                egui::pos2(c.x, c.y + 3.5),
                egui::pos2(c.x - 3.5, c.y),
            ],
            p.ok,
            egui::Stroke::NONE,
        ));
    }

    // Knob
    let kx = index_to_x(current, n, left, width);
    painter.rect_filled(
        Rect::from_center_size(egui::pos2(kx, cy), egui::vec2(3.0, 16.0)),
        CornerRadius::same(1),
        p.accent,
    );

    if let Some(pos) = resp.hover_pos() {
        let i = x_to_index(pos.x, n, left, width);
        let label = if keyframes.contains(&i) {
            format!("Frame {} · keyframe", i + 1)
        } else {
            format!("Frame {}", i + 1)
        };
        resp.clone().on_hover_text_at_pointer(label);
    }
    if resp.clicked() || resp.dragged() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let i = x_to_index(pos.x, n, left, width);
            if i != current {
                return Some(i);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_x_roundtrip() {
        for n in [1usize, 2, 9, 300, 2500] {
            for i in [0, n / 2, n - 1] {
                assert_eq!(x_to_index(index_to_x(i, n, 10.0, 500.0), n, 10.0, 500.0), i);
            }
        }
    }

    #[test]
    fn x_to_index_clamps() {
        assert_eq!(x_to_index(-50.0, 300, 0.0, 500.0), 0);
        assert_eq!(x_to_index(9_999.0, 300, 0.0, 500.0), 299);
    }

    #[test]
    fn excluded_runs_merge_per_pixel() {
        let mut ex = vec![false; 2000];
        for e in ex.iter_mut().take(400).skip(100) {
            *e = true;
        }
        let runs = excluded_runs(&ex, 200);
        assert_eq!(runs.len(), 1);
        assert!(runs[0].0 >= 9 && runs[0].1 <= 41);
    }

    #[test]
    fn excluded_marker_sits_on_frame_centre() {
        let mut ex = vec![false; 10];
        ex[8] = true;
        let runs = excluded_runs(&ex, 100);
        let cx = index_to_x(8, 10, 0.0, 100.0) as usize; // 88
        assert_eq!(runs.len(), 1);
        assert!(runs[0].0 <= cx && cx < runs[0].1, "{runs:?} vs {cx}");
        // A click at the marker's left edge must select the excluded frame.
        assert_eq!(x_to_index(runs[0].0 as f32 + 0.5, 10, 0.0, 100.0), 8);
    }

    #[test]
    fn no_excluded_no_runs() {
        assert!(excluded_runs(&[false; 50], 300).is_empty());
    }
}
