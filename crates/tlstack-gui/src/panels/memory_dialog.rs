//! "Not enough memory" dialog: how to go on with a single image stack that does not fit in RAM.

use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn show_memory_dialog(&mut self, ctx: &egui::Context) {
        let Some(short) = self.memory_dialog else {
            return;
        };
        let gb = |mb: u64| mb as f64 / 1024.0;
        let (mut close, mut in_parts) = (false, false);
        egui::Window::new("Not enough memory")
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Stacking {} frames needs about {:.1} GB of RAM; {:.1} GB is free.",
                    short.frames,
                    gb(short.required_mb),
                    gb(short.available_mb)
                ));
                ui.add_space(6.0);
                let disk_free = short
                    .free_disk_mb
                    .map(|mb| format!(" ({:.1} GB free)", gb(mb)))
                    .unwrap_or_default();
                ui.label(format!(
                    "Processing in parts gives the same result. It needs about {:.1} GB of temporary \
                     space in the output folder{disk_free} and takes longer.",
                    gb(short.disk_mb),
                ));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let parts = egui::Button::new("Process in parts");
                    in_parts = ui
                        .add_enabled(short.can_process_in_parts(), parts)
                        .on_disabled_hover_text("Not enough free space on the drive of the output folder")
                        .clicked();
                    if ui.button("Choose fewer frames").clicked() {
                        self.show_frames_panel = true;
                        close = true;
                    }
                    close |= ui.button("Cancel").clicked();
                });
            });
        if in_parts {
            self.process_in_parts();
        } else if close {
            self.memory_dialog = None;
        }
    }
}
