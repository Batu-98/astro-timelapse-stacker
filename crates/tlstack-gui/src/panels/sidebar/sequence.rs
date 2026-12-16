use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_sequence(&mut self, ui: &mut egui::Ui) {
        let idle = !self.is_batch_running;

        sub_header(ui, "Input");
        let chip = path_chip(
            ui,
            ph::FOLDER_OPEN,
            self.input_dir.as_deref(),
            "No folder loaded",
            self.input_dir.as_ref().map(|_| self.enabled_frame_count()),
        );
        if chip.reveal {
            if let Some(dir) = self.input_dir.clone() {
                if let Err(e) = open_in_file_manager(&dir) {
                    self.notify(ToastKind::Error, e);
                }
            }
        }
        ui.horizontal(|ui| {
            let open_text = if self.input_dir.is_some() { "Change…" } else { "Open…" };
            if ui
                .add_enabled(idle, egui::Button::new(label(ph::FOLDER_OPEN, open_text)))
                .on_hover_text("Open a folder of RAW (.NEF/.CR2/.ARW/.DNG), TIFF, PNG, or JPEG frames (Ctrl+O)")
                .clicked()
            {
                self.open_input_dialog();
            }
            ui.add_enabled_ui(idle, |ui| {
                ui.menu_button(label(ph::CLOCK_COUNTER_CLOCKWISE, "Recent"), |ui| {
                    self.recent_menu_items(ui);
                });
            });
        });

        sub_header(ui, "Output");
        let chip = path_chip(ui, ph::EXPORT, self.output_dir.as_deref(), "Choose an output folder", None);
        if chip.reveal {
            self.open_output_folder();
        }
        if ui
            .add_enabled(idle, egui::Button::new(label(ph::FOLDER_OPEN, "Change…")))
            .on_hover_text("Choose destination folder for stacked images & video")
            .clicked()
        {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                self.output_dir = Some(dir);
                self.output_dir_is_auto = false;
            }
        }

        sub_header(ui, "Calibration");
        egui::Grid::new("calibration_grid").num_columns(4).spacing([8.0, 6.0]).show(ui, |ui| {
            for dark in [true, false] {
                let (name, n) = if dark {
                    ("Dark frames", self.dark_frames.len())
                } else {
                    ("Flat frames", self.flat_frames.len())
                };
                ui.label(name);
                let count = if n == 0 { "none".to_string() } else { format!("{n} frames") };
                ui.label(egui::RichText::new(count).small().weak());
                let btn = if n == 0 { "Add" } else { "Change" };
                if ui.button(label(ph::PLUS, btn)).clicked() {
                    self.pick_calibration_dir(dark);
                }
                if n > 0 {
                    if icon_button(ui, ph::X, "Remove", false).clicked() {
                        self.clear_calibration(dark);
                    }
                } else {
                    ui.label("");
                }
                ui.end_row();
            }
        });

        toggle_row(ui, "Hot-pixel removal", &mut self.enable_hot_pixel).on_hover_text(
            "Remove isolated bright sensor hot pixels before demosaicing using a Bayer-aware median filter",
        );
        if self.enable_hot_pixel {
            slider_row(
                ui,
                "Threshold σ",
                &mut self.hot_pixel_sigma,
                2.5..=12.0,
                "",
                Some("Detection threshold in local MAD sigmas (lower = more aggressive)"),
            );
        }
    }

    /// Entries of the "Recent" menu (sidebar and File ▸ Open Recent).
    pub(crate) fn recent_menu_items(&mut self, ui: &mut egui::Ui) {
        match self.last_input_dir.clone().filter(|d| d.is_dir()) {
            Some(dir) => {
                if ui.button(label(ph::FOLDER, &short_path_display(&dir))).on_hover_text(dir.display().to_string()).clicked() {
                    ui.close_menu();
                    self.load_input_dir(dir);
                }
            }
            None => {
                ui.label(egui::RichText::new("No recent folders").weak());
            }
        }
    }

    fn pick_calibration_dir(&mut self, dark: bool) {
        let kind = if dark { "dark" } else { "flat" };
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        match discover_frames_in_dir(&dir) {
            Ok(fs) if !fs.is_empty() => {
                self.notify(ToastKind::Success, format!("Loaded {} {kind} frame(s) from {}", fs.len(), dir.display()));
                if dark {
                    self.dark_frames = fs;
                    self.dark_dir = Some(dir);
                    self.cached_dark_key = None;
                    self.cached_master_dark = None;
                } else {
                    self.flat_frames = fs;
                    self.flat_dir = Some(dir);
                    self.cached_flat_key = None;
                    self.cached_master_flat = None;
                }
            }
            Ok(_) => self.notify(ToastKind::Info, format!("No supported {kind} frames found in {}", dir.display())),
            Err(e) => self.notify(ToastKind::Error, format!("Error reading {kind}s folder: {e}")),
        }
    }

    fn clear_calibration(&mut self, dark: bool) {
        if dark {
            self.dark_frames.clear();
            self.dark_dir = None;
            self.cached_dark_key = None;
            self.cached_master_dark = None;
        } else {
            self.flat_frames.clear();
            self.flat_dir = None;
            self.cached_flat_key = None;
            self.cached_master_flat = None;
        }
    }
}
