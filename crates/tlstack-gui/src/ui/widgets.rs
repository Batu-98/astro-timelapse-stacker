//! Small reusable widgets shared by every panel.

use crate::prelude::*;
use crate::ui::icons::{self, ph};
use crate::ui::theme::palette;
use egui::{Color32, CornerRadius, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, WidgetText};
use std::ops::RangeInclusive;

/// Pill switch (32×18). `changed()` fires on click.
pub(crate) fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = egui::vec2(32.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let p = palette(ui.visuals());
        let t = ui.ctx().animate_bool(resp.id, *on);
        let off_bg = p.line;
        let bg = lerp_color(off_bg, p.accent, t);
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(9), bg);
        let r = rect.height() / 2.0 - 2.0;
        let x = egui::lerp((rect.left() + r + 2.0)..=(rect.right() - r - 2.0), t);
        painter.circle_filled(egui::pos2(x, rect.center().y), r, Color32::WHITE);
        if resp.hovered() {
            painter.rect_stroke(rect, CornerRadius::same(9), Stroke::new(1.0_f32, p.accent), StrokeKind::Outside);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Label on the left, toggle right-aligned. Returns the toggle's response.
pub(crate) fn toggle_row(ui: &mut Ui, label: &str, on: &mut bool) -> Response {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| toggle(ui, on))
            .inner
    })
    .inner
}

/// Full-width segmented control with equal-width segments. `changed()` fires when the value changes.
pub(crate) fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> Response {
    let p = palette(ui.visuals());
    let h = 28.0;
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
    let painter = ui.painter_at(rect.expand(1.0));
    painter.rect_filled(rect, CornerRadius::same(7), p.field);
    painter.rect_stroke(rect, CornerRadius::same(7), Stroke::new(1.0_f32, p.line), StrokeKind::Inside);
    let n = options.len().max(1) as f32;
    let inner = rect.shrink(2.0);
    let w = inner.width() / n;
    for (i, (opt, text)) in options.iter().enumerate() {
        let seg = Rect::from_min_size(egui::pos2(inner.left() + w * i as f32, inner.top()), egui::vec2(w, inner.height()));
        let seg_resp = ui.interact(seg, resp.id.with(i), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = *value == *opt;
        if seg_resp.clicked() && !selected {
            *value = *opt;
            resp.mark_changed();
        }
        if selected {
            painter.rect_filled(seg.shrink(0.5), CornerRadius::same(5), p.card);
            painter.rect_stroke(seg.shrink(0.5), CornerRadius::same(5), Stroke::new(1.0_f32, p.line), StrokeKind::Inside);
        } else if seg_resp.hovered() {
            painter.rect_filled(seg.shrink(0.5), CornerRadius::same(5), ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let font = egui::FontId::proportional(13.0);
        let color = if selected { p.text } else { p.muted };
        let galley = painter.layout_no_wrap(text.to_string(), font, color);
        let pos = seg.center() - galley.size() / 2.0;
        if selected {
            // faux-bold: draw twice with a sub-pixel offset
            painter.galley(pos + egui::vec2(0.4, 0.0), galley.clone(), color);
        }
        painter.galley(pos, galley, color);
    }
    resp
}

/// Two lines: label (+ optional `?` hint) with a value box on the right, then a full-width slider.
pub(crate) fn slider_row<N: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut N,
    range: RangeInclusive<N>,
    suffix: &str,
    hint_text: Option<&str>,
) -> Response {
    slider_row_impl(ui, label, value, range, suffix, hint_text, None)
}

/// [`slider_row`] whose slider goes back to `default` on a double-click.
pub(crate) fn slider_row_reset<N: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut N,
    range: RangeInclusive<N>,
    suffix: &str,
    hint_text: Option<&str>,
    default: N,
) -> Response {
    slider_row_impl(ui, label, value, range, suffix, hint_text, Some(default))
}

/// Slider without a value box that goes back to `default` on a double-click.
pub(crate) fn reset_slider<N: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut N,
    range: RangeInclusive<N>,
    default: N,
) -> Response {
    let slider = ui.add(egui::Slider::new(value, range).show_value(false));
    // egui's slider only senses drags, so it never reports a double-click by itself.
    let mut resp = slider.interact(Sense::click()) | slider;
    if resp.double_clicked() {
        // The clicks themselves moved the value to the pointer; this has the last word.
        *value = default;
        resp.mark_changed();
    }
    resp
}

fn slider_row_impl<N: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut N,
    range: RangeInclusive<N>,
    suffix: &str,
    hint_text: Option<&str>,
    default: Option<N>,
) -> Response {
    let span = range.end().to_f64() - range.start().to_f64();
    let mut resp = ui
        .horizontal(|ui| {
            ui.label(RichText::new(label).color(palette(ui.visuals()).muted));
            if let Some(h) = hint_text {
                hint(ui, h);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::DragValue::new(value)
                        .range(range.clone())
                        .speed((span / 300.0).max(1e-3))
                        .suffix(suffix),
                )
            })
            .inner
        })
        .inner;
    let slider = ui
        .scope(|ui| {
            ui.spacing_mut().slider_width = ui.available_width();
            match default {
                Some(default) => reset_slider(ui, value, range, default),
                None => ui.add(egui::Slider::new(value, range).show_value(false)),
            }
        })
        .inner;
    if slider.changed() {
        resp.mark_changed();
    }
    resp | slider
}

/// Uppercase 11 px faint caption followed by a hairline to the right edge.
pub(crate) fn sub_header(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let p = palette(ui.visuals());
        ui.label(RichText::new(text.to_uppercase()).size(11.0).color(p.faint));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0_f32, p.line));
    });
}

/// Small `?` glyph that shows `text` as a tooltip on hover.
pub(crate) fn hint(ui: &mut Ui, text: &str) -> Response {
    let p = palette(ui.visuals());
    ui.add(egui::Label::new(RichText::new(ph::QUESTION).size(13.0).color(p.faint)).sense(Sense::hover()))
        .on_hover_text(text)
}

/// Field-coloured box with a leading icon and wrapped text.
pub(crate) fn info_box(ui: &mut Ui, icon: &str, text: impl Into<WidgetText>) {
    let p = palette(ui.visuals());
    egui::Frame::new()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(icon).color(p.muted));
                ui.label(text);
            });
        });
}

pub(crate) struct PathChipResponse {
    pub(crate) reveal: bool,
}

/// Path box: icon, left-truncated path (full path on hover), optional count, and a reveal button.
pub(crate) fn path_chip(
    ui: &mut Ui,
    icon: &str,
    path: Option<&Path>,
    placeholder: &str,
    count: Option<usize>,
) -> PathChipResponse {
    let p = palette(ui.visuals());
    let mut reveal = false;
    egui::Frame::new()
        .fill(p.field)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon).color(p.muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if path.is_some() && icon_button(ui, ph::ARROW_SQUARE_OUT, "Reveal in file manager", false).clicked() {
                        reveal = true;
                    }
                    if let Some(n) = count {
                        ui.label(RichText::new(n.to_string()).small().color(p.faint));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| match path {
                        Some(path) => {
                            ui.add(egui::Label::new(short_path_display(path)).truncate().selectable(true))
                                .on_hover_text(path.display().to_string());
                        }
                        None => {
                            ui.label(RichText::new(placeholder).color(p.faint));
                        }
                    });
                });
            });
        });
    PathChipResponse { reveal }
}

/// Square 28×26 icon-only button with tooltip.
pub(crate) fn icon_button(ui: &mut Ui, icon: &str, tooltip: &str, selected: bool) -> Response {
    ui.add(
        egui::Button::new(RichText::new(icon).size(16.0))
            .min_size(egui::vec2(28.0, 26.0))
            .selected(selected),
    )
    .on_hover_text(tooltip)
}

/// Toggle button with two short lines of text, as high as an [`icon_button`].
pub(crate) fn two_line_toggle(ui: &mut Ui, lines: [&str; 2], selected: bool) -> Response {
    let button = egui::Button::new("").min_size(egui::vec2(44.0, 28.0)).selected(selected);
    let resp = ui.add(button);
    let color = if selected { ui.visuals().selection.stroke.color } else { ui.style().interact(&resp).text_color() };
    let color = if ui.is_enabled() { color } else { color.gamma_multiply(0.5) };
    for (line, dy) in lines.iter().zip([-5.5, 5.5]) {
        let at = resp.rect.center() + egui::vec2(0.0, dy);
        ui.painter().text(at, egui::Align2::CENTER_CENTER, line, egui::FontId::proportional(11.0), color);
    }
    resp
}

/// Accent-filled main action button, min height 32.
pub(crate) fn primary_button(ui: &mut Ui, icon: &str, text: &str, enabled: bool) -> Response {
    let p = palette(ui.visuals());
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(icons::label(icon, text)).strong().color(Color32::WHITE))
            .fill(p.accent)
            .min_size(egui::vec2(0.0, 32.0)),
    )
}

/// Destructive action button: error-coloured strong text and a 1 px error stroke.
pub(crate) fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let p = palette(ui.visuals());
    ui.add(
        egui::Button::new(RichText::new(text).strong().color(p.error))
            .stroke(Stroke::new(1.0_f32, p.error)),
    )
}
