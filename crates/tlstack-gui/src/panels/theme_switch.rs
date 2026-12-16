use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::{self, ThemeChoice};

impl TlStackApp {
    /// Moon / Sun two-segment switch; right-click offers "Follow system".
    /// Must be called inside a right-to-left layout (sun is added first so it ends up on the right).
    pub(crate) fn theme_switch(&mut self, ui: &mut egui::Ui) {
        let dark_now = ui.ctx().style().visuals.dark_mode;
        let mut pick: Option<ThemeChoice> = None;
        let sun = ui
            .selectable_label(!dark_now, ph::SUN)
            .on_hover_text("Light theme (right-click: follow system)");
        let moon = ui
            .selectable_label(dark_now, ph::MOON)
            .on_hover_text("Dark theme (right-click: follow system)");
        if sun.clicked() {
            pick = Some(ThemeChoice::Light);
        }
        if moon.clicked() {
            pick = Some(ThemeChoice::Dark);
        }
        for r in [&sun, &moon] {
            r.context_menu(|ui| {
                let label = if self.theme == ThemeChoice::System {
                    format!("{} Follow system", ph::CHECK)
                } else {
                    "Follow system".to_string()
                };
                if ui.button(label).clicked() {
                    pick = Some(ThemeChoice::System);
                    ui.close_menu();
                }
            });
        }
        if let Some(choice) = pick {
            self.theme = choice;
            theme::install(ui.ctx(), choice);
        }
    }
}
