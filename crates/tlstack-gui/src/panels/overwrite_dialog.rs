//! "Replace existing files?" dialog: shown before a run that would write over files.

use crate::prelude::*;
use crate::ui::widgets::danger_button;

impl TlStackApp {
    pub(crate) fn show_overwrite_dialog(&mut self, ctx: &egui::Context) {
        let Some(ask) = &self.overwrite_dialog else {
            return;
        };
        let (mut replace, mut cancel) = (false, false);
        egui::Window::new("Replace existing files?")
            .collapsible(false)
            .resizable(false)
            .default_width(400.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                if ask.existing > 0 {
                    ui.label(format!(
                        "{} file(s) from before will be replaced. This cannot be undone.",
                        ask.existing
                    ));
                }
                if ask.shared > 0 {
                    ui.label(format!(
                        "{} file(s) will be written more than once{}; only the last one stays.",
                        ask.shared,
                        if ask.queue { ", by different jobs in the queue" } else { "" }
                    ));
                }
                ui.add_space(6.0);
                const SHOWN: usize = 4;
                for path in ask.files.iter().take(SHOWN) {
                    ui.add(egui::Label::new(egui::RichText::new(path.display().to_string()).small()).selectable(true));
                }
                if ask.files.len() > SHOWN {
                    ui.label(egui::RichText::new(format!("and {} more", ask.files.len() - SHOWN)).small());
                }
                ui.add_space(6.0);
                ui.label("To keep them, cancel and choose another output folder or file name.");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    replace = danger_button(ui, "Replace").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if replace {
            self.replace_files_and_run();
        } else if cancel {
            self.overwrite_dialog = None;
        }
    }
}
