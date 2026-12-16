use crate::prelude::*;
use crate::shortcuts::SHORTCUTS;
use crate::ui::theme::palette;

impl TlStackApp {
    pub(crate) fn show_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let mut open = true;
        egui::Window::new("Keyboard shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_width(520.0)
            .max_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let p = palette(ui.visuals());
                let mut group = "";
                for (g, keys, action) in SHORTCUTS {
                    if *g != group {
                        group = g;
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new(g.to_uppercase()).small().strong().color(p.faint));
                    }
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(150.0, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| kbd(ui, keys),
                        );
                        ui.label(egui::RichText::new(*action).color(p.text));
                    });
                }
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Single-letter keys are ignored while a text field has focus.").small().color(p.faint));
            });
        if !open {
            self.show_shortcuts = false;
        }
    }
}

/// Keys drawn as small rounded chips; " / " separates alternatives.
fn kbd(ui: &mut egui::Ui, keys: &str) {
    let p = palette(ui.visuals());
    for (i, part) in keys.split(" / ").enumerate() {
        if i > 0 {
            ui.label(egui::RichText::new("/").color(p.faint));
        }
        egui::Frame::new()
            .fill(p.field)
            .stroke(egui::Stroke::new(1.0_f32, p.line))
            .corner_radius(egui::CornerRadius::same(5))
            .inner_margin(egui::Margin::symmetric(7, 2))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(part).monospace().size(12.0).color(p.text));
            });
    }
}
