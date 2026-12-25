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
                .on_hover_text("Open a folder of RAW (.NEF/.CR2/.ARW/.DNG), FITS, TIFF, PNG, or JPEG frames (Ctrl+O)")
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

        ui.label(egui::RichText::new("Input gamma (TIFF, PNG, JPEG)").weak());
        let gamma = segmented(
            ui,
            &mut self.cfg.input_color,
            &[(InputColorSpace::Srgb, "sRGB"), (InputColorSpace::Linear, "Linear")],
        );
        if gamma.changed() {
            self.after_input_color_change();
        }

        if self.input_dir.is_some() {
            self.sequence_metadata_block(ui);
        }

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

    /// One-line camera / lens / exposure summary of `meta` (empty when nothing is known).
    pub(crate) fn metadata_summary(meta: &FrameMeta) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(model) = &meta.model {
            let make = meta.make.as_deref().unwrap_or("");
            let first = make.split_whitespace().next().unwrap_or("");
            if first.is_empty() || model.to_ascii_uppercase().starts_with(&first.to_ascii_uppercase()) {
                parts.push(model.clone());
            } else {
                parts.push(format!("{first} {model}"));
            }
        }
        if let Some(f) = meta.focal_length_mm {
            parts.push(format!("{f:.0} mm"));
        }
        if let Some(n) = meta.f_number {
            parts.push(format!("f/{n:.1}"));
        }
        if let Some(t) = meta.exposure_time_s {
            parts.push(if t >= 1.0 { format!("{t:.0} s") } else { format!("1/{:.0} s", 1.0 / t) });
        }
        if let Some(iso) = meta.iso {
            parts.push(format!("ISO {iso}"));
        }
        parts.join(" · ")
    }

    /// Camera metadata, plate scale / field of view and the manual lens & sensor overrides.
    fn sequence_metadata_block(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Camera & lens");
        let meta = self.sequence_meta.clone().unwrap_or_default();
        let summary = Self::metadata_summary(&meta);
        if summary.is_empty() {
            ui.label(egui::RichText::new("No EXIF metadata in these frames").small().weak());
        } else {
            ui.label(egui::RichText::new(summary).small());
        }
        let dims = self.current_image.as_ref().map(|img| (img.width, img.height));
        match dims.and_then(|(w, h)| resolve_optics(&meta, &self.optics_override, w, h)) {
            Some(o) => {
                let pitch_from = match o.pitch_source {
                    OpticsSource::Manual => "manual",
                    OpticsSource::Exif => "EXIF",
                    OpticsSource::SensorTable => "sensor table",
                };
                ui.label(
                    egui::RichText::new(format!(
                        "{:.1}\u{2033}/px · FOV {:.1}° × {:.1}° · {:.2} µm ({pitch_from})",
                        o.plate_scale_arcsec_px, o.fov_deg.0, o.fov_deg.1, o.pixel_pitch_um
                    ))
                    .small()
                    .weak(),
                );
            }
            None if dims.is_some() => {
                ui.label(
                    egui::RichText::new("Plate scale unknown — enter the focal length and pixel pitch below")
                        .small()
                        .weak(),
                );
            }
            None => {}
        }
        egui::Grid::new("optics_override_grid").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
            for (name, slot, suffix, max, tip) in [
                (
                    "Focal length",
                    &mut self.optics_override.focal_length_mm,
                    " mm",
                    2000.0,
                    "Manual focal length for lenses that report none (0 = use EXIF)",
                ),
                (
                    "Pixel pitch",
                    &mut self.optics_override.pixel_pitch_um,
                    " µm",
                    30.0,
                    "Manual sensor pixel pitch for cameras missing from the built-in table (0 = automatic)",
                ),
            ] {
                ui.label(egui::RichText::new(name).weak());
                let mut v = slot.unwrap_or(0.0);
                let resp = ui
                    .add(
                        egui::DragValue::new(&mut v)
                            .range(0.0..=max)
                            .speed(0.1)
                            .suffix(suffix)
                            .custom_formatter(|n, _| if n <= 0.0 { "auto".to_string() } else { format!("{n:.2}") }),
                    )
                    .on_hover_text(tip);
                if resp.changed() {
                    *slot = (v > 0.0).then_some(v);
                }
                ui.end_row();
            }
        });
    }

    /// Entries of the "Recent" menu (sidebar and File ▸ Open Recent).
    pub(crate) fn recent_menu_items(&mut self, ui: &mut egui::Ui) {
        self.refresh_recent_status(ui.ctx());
        let entries = self.recent.entries().to_vec();
        if entries.is_empty() {
            ui.label(egui::RichText::new("No recent folders").weak());
            return;
        }
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        let now = unix_now();
        for f in entries {
            let missing = self.recent_is_missing(&f.path);
            let detail = if missing { "not found".to_string() } else { recent_detail(&f, now) };
            let mut text = label(ph::FOLDER, &short_path_display(&f.path));
            text.push_str(&format!("   {detail}"));
            let rt = if missing { egui::RichText::new(text).weak() } else { egui::RichText::new(text) };
            if ui.button(rt).on_hover_text(f.path.display().to_string()).clicked() {
                ui.close_menu();
                self.open_recent(f.path);
            }
        }
    }

    /// Opens a recent folder, or reports it missing with an offer to forget it.
    pub(crate) fn open_recent(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.load_input_dir(path);
        } else {
            self.notify_with(
                ToastKind::Error,
                format!("Folder not found: {}", path.display()),
                vec![ToastAction::RemoveRecent(path)],
            );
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

