use crate::prelude::*;
use crate::shortcuts::SHORTCUTS;
use crate::ui::theme::palette;

impl TlStackApp {
    pub(crate) fn show_shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let mut open = true;
        let max_height = (ctx.screen_rect().height() - 110.0).max(200.0);
        egui::Window::new("Keyboard shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_width(520.0)
            .max_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                egui::ScrollArea::vertical()
                    .max_height(max_height)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_window_fits_in_1280x620_screen() {
        let mut app = TlStackApp::new_for_test();
        let ctx = egui::Context::default();
        crate::ui::icons::install_fonts(&ctx);
        crate::ui::theme::install(&ctx, app.theme);
        app.show_shortcuts = true;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 620.0));
        for i in 0..8 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(i as f64 * 0.1),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| app.show_shortcuts_window(ctx));
        }
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("Keyboard shortcuts")))
            .expect("shortcuts window area rect");
        assert!(screen.contains_rect(rect), "window {rect:?} escapes screen {screen:?}");
    }
}
