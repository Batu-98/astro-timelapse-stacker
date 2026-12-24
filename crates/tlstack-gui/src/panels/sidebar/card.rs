//! One accordion card: icon tile, title, summary + status dot when closed, chevron, and body when open.

use super::{Section, Status};
use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::palette;
use egui::{text::LayoutJob, Align2, CornerRadius, FontId, Rect, Sense, Stroke, TextFormat, Ui};

const HEADER_H: f32 = 46.0;

/// Draws the card and returns `true` when its header was clicked (caller toggles `open_section`).
pub(crate) fn card(
    ui: &mut Ui,
    open: bool,
    section: Section,
    summary: &str,
    status: Status,
    body: impl FnOnce(&mut Ui),
) -> bool {
    let p = palette(ui.visuals());
    let mut clicked = false;
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEADER_H), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            clicked = resp.clicked();
            let painter = ui.painter_at(rect);
            if resp.hovered() {
                painter.rect_filled(rect.shrink(1.0), CornerRadius::same(8), ui.visuals().widgets.hovered.weak_bg_fill);
            }

            // Icon tile
            let tile = Rect::from_center_size(egui::pos2(rect.left() + 25.0, rect.center().y), egui::vec2(28.0, 28.0));
            let (tile_bg, tile_fg) = if open { (p.accent_weak, p.text) } else { (p.field, p.muted) };
            painter.rect_filled(tile, CornerRadius::same(7), tile_bg);
            painter.text(tile.center(), Align2::CENTER_CENTER, section.icon(), FontId::proportional(16.0), tile_fg);

            // Title
            let title_galley = painter.layout_no_wrap(section.title().to_string(), FontId::proportional(14.0), p.text);
            let title_pos = egui::pos2(tile.right() + 10.0, rect.center().y - title_galley.size().y / 2.0);
            let title_right = title_pos.x + title_galley.size().x;
            // Faux-bold by drawing the title twice, 0.35 px apart. That reads as a heavier weight
            // for light text on a dark card, but smears dark text on a light card, so the light
            // theme draws it once.
            if ui.visuals().dark_mode {
                painter.galley(title_pos + egui::vec2(0.35, 0.0), title_galley.clone(), p.text);
            }
            painter.galley(title_pos, title_galley, p.text);

            // Chevron
            let chev = if open { ph::CARET_DOWN } else { ph::CARET_RIGHT };
            painter.text(
                egui::pos2(rect.right() - 14.0, rect.center().y),
                Align2::CENTER_CENTER,
                chev,
                FontId::proportional(13.0),
                p.faint,
            );

            if !open {
                // Status indicator
                let dot_c = egui::pos2(rect.right() - 32.0, rect.center().y);
                match status {
                    Status::Ok => {
                        painter.circle_filled(dot_c, 3.5, p.ok);
                    }
                    Status::Warn(msg) => {
                        painter.text(dot_c, Align2::CENTER_CENTER, ph::WARNING, FontId::proportional(14.0), p.warn);
                        let dot_rect = Rect::from_center_size(dot_c, egui::vec2(14.0, 14.0));
                        ui.interact(dot_rect, resp.id.with("dot"), Sense::hover()).on_hover_text(msg);
                    }
                    Status::Neutral => {}
                }

                // Summary, right-aligned before the dot, ellipsised to the space left after the title
                let max_w = (rect.right() - 44.0) - (title_right + 12.0);
                if max_w > 24.0 {
                    let mut job = LayoutJob::single_section(
                        summary.to_string(),
                        TextFormat::simple(FontId::proportional(12.0), p.faint),
                    );
                    job.wrap.max_width = max_w;
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    job.wrap.overflow_character = Some('…');
                    let g = ui.fonts(|f| f.layout_job(job));
                    let pos = egui::pos2(rect.right() - 44.0 - g.size().x, rect.center().y - g.size().y / 2.0);
                    painter.galley(pos, g, p.faint);
                }
            }

            if open {
                let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(line.x_range(), line.center().y, Stroke::new(1.0_f32, p.line));
                egui::Frame::new()
                    .inner_margin(egui::Margin { left: 13, right: 13, top: 10, bottom: 14 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 7.0;
                        body(ui);
                    });
            }
        });
    clicked
}
