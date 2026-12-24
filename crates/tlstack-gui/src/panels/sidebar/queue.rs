use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::theme::palette;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_queue(&mut self, ui: &mut egui::Ui) {
        let p = palette(ui.visuals());
        let mut remove_idx: Option<usize> = None;
        if self.batch_queue.is_empty() {
            ui.label(egui::RichText::new("Queue several folders to stack them one after another with the current settings.").weak());
        }
        for (i, job) in self.batch_queue.iter().enumerate() {
            egui::Frame::new()
                .fill(p.field)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(ph::FOLDER).color(p.muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.is_batch_running && icon_button(ui, ph::X, "Remove from queue", false).clicked() {
                                remove_idx = Some(i);
                            }
                            ui.label(egui::RichText::new(format!("{} frames", job.input_frames.len())).small().color(p.faint));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(&job.label).truncate())
                                    .on_hover_text(&job.label);
                            });
                        });
                    });
                });
        }
        if let Some(idx) = remove_idx {
            self.batch_queue.remove(idx);
        }

        ui.columns(2, |cols| {
            if cols[0]
                .add_enabled_ui(!self.input_frames.is_empty(), |ui| {
                    ui.add_sized([ui.available_width(), 26.0], egui::Button::new(label(ph::PLUS, "Add current")))
                })
                .inner
                .clicked()
            {
                self.add_current_to_queue();
            }
            if cols[1]
                .add_sized([cols[1].available_width(), 26.0], egui::Button::new(label(ph::FOLDERS, "Add folders…")))
                .clicked()
            {
                if let Some(dirs) = rfd::FileDialog::new().pick_folders() {
                    self.add_folders_to_queue(dirs);
                }
            }
        });
        let can_run = !self.batch_queue.is_empty() && !self.is_batch_running && !self.is_previewing;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_run, egui::Button::new(label(ph::PLAY, &format!("Run queue ({})", self.batch_queue.len()))))
                .clicked()
            {
                self.start_batch_queue();
            }
            if !self.batch_queue.is_empty()
                && !self.is_batch_running
                && ui.button(label(ph::TRASH, "Clear")).clicked()
            {
                self.batch_queue.clear();
                self.notify(ToastKind::Info, "Cleared batch queue.");
            }
        });
    }
}
