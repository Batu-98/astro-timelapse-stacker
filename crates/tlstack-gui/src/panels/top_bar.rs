//! Top bar: app mark, File / View / Help menus, preset combo with "modified" flag,
//! RAM chip, shortcuts button and theme switch.

use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::theme::{self, palette, ThemeChoice};
use crate::ui::widgets::icon_button;
use egui::RichText;

const REPO_URL: &str = env!("CARGO_PKG_REPOSITORY");

fn menu_item(ui: &mut egui::Ui, icon: &str, text: &str, shortcut: &str, enabled: bool) -> bool {
    let mut b = egui::Button::new(label(icon, text));
    if !shortcut.is_empty() {
        b = b.shortcut_text(shortcut);
    }
    let clicked = ui.add_enabled(enabled, b).clicked();
    if clicked {
        ui.close_menu();
    }
    clicked
}

impl TlStackApp {
    pub(crate) fn show_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar").exact_height(38.0).show(ctx, |ui| {
            // Captions, not text to copy: a drag over them must not select them.
            ui.style_mut().interaction.selectable_labels = false;
            egui::menu::bar(ui, |ui| {
                let p = palette(ui.visuals());
                ui.label(RichText::new(ph::SHOOTING_STAR).size(18.0).color(p.accent));
                ui.label(RichText::new("Timelapse Stacker").strong());
                ui.add_space(8.0);

                ui.menu_button("File", |ui| self.file_menu(ui));
                ui.menu_button("View", |ui| self.view_menu(ui));
                if ui
                    .button("Settings")
                    .on_hover_text("Program Settings (CPU profile, thread limit, proxy cache)")
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }
                ui.menu_button("Help", |ui| self.help_menu(ui));
                ui.separator();

                ui.label(RichText::new("Preset").small().color(p.faint));
                let mut picked: Option<StackPreset> = None;
                egui::ComboBox::from_id_salt("preset_combo")
                    .selected_text(&self.selected_preset_name)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for preset in StackPreset::builtin_presets() {
                            let selected = self.selected_preset_name == preset.name;
                            if ui.selectable_label(selected, &preset.name).clicked() {
                                picked = Some(preset);
                            }
                        }
                    });
                if let Some(preset) = picked {
                    self.apply_stack_preset(&preset);
                    self.note_rc_astro_left_out();
                    self.notify(ToastKind::Success, format!("Applied preset: {}", preset.name));
                }
                if self.preset_is_modified() {
                    ui.label(RichText::new(format!("{} modified", ph::DOT_OUTLINE)).small().color(p.warn))
                        .on_hover_text("Settings differ from the selected preset. Save Preset As… (Ctrl+S) to keep them.");
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.theme_switch(ui);
                    ui.separator();
                    if icon_button(ui, ph::KEYBOARD, "Keyboard shortcuts (?)", self.show_shortcuts).clicked() {
                        self.show_shortcuts = !self.show_shortcuts;
                    }
                    if let Some(mem) = self.cached_mem {
                        ui.label(RichText::new(format!("RAM {:.0} MB", mem.rss_mb)).small().color(p.faint))
                            .on_hover_text(format!("Peak {:.0} MB", mem.peak_rss_mb));
                    }
                });
            });
        });
        self.show_about_window(ctx);
        self.show_shortcuts_window(ctx);
        self.show_settings_window(ctx);
        self.show_catalog_offer_dialog(ctx);
        self.show_memory_dialog(ctx);
        self.show_overwrite_dialog(ctx);
        self.show_found_mask_dialog(ctx);
    }

    fn file_menu(&mut self, ui: &mut egui::Ui) {
        let idle = !self.is_batch_running && !self.is_previewing;
        if menu_item(ui, ph::FILE_PLUS, "New Session", "Ctrl+N", idle && !self.input_frames.is_empty()) {
            self.new_session();
        }
        if menu_item(ui, ph::FOLDER_OPEN, "Open Input Folder…", "Ctrl+O", idle) {
            self.open_input_dialog();
        }
        ui.menu_button(label(ph::CLOCK_COUNTER_CLOCKWISE, "Open Recent"), |ui| {
            ui.add_enabled_ui(idle, |ui| self.recent_menu_items(ui));
        });
        if menu_item(ui, ph::SPARKLE, "Generate Demo Sequence…", "", idle) {
            self.generate_demo_dialog();
        }
        ui.separator();
        if menu_item(ui, ph::FOLDER_SIMPLE, "Load Preset…", "", true) {
            self.load_preset_dialog();
        }
        if menu_item(ui, ph::FLOPPY_DISK, "Save Preset As…", "Ctrl+S", true) {
            self.save_preset_dialog();
        }
        if menu_item(ui, ph::ARROW_COUNTER_CLOCKWISE, "Reset Settings to Defaults", "", !self.is_batch_running) {
            self.reset_settings_to_defaults();
        }
        ui.separator();
        if menu_item(ui, ph::ARROW_SQUARE_OUT, "Open Output Folder", "", self.output_dir.is_some()) {
            self.open_output_folder();
        }
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        let has_stack = self.stacked_preview.is_some();
        for (mode, text) in [
            (PreviewViewMode::Original, "Original"),
            (PreviewViewMode::Split, "Split"),
            (PreviewViewMode::Stacked, "Stacked"),
        ] {
            let enabled = mode == PreviewViewMode::Original || has_stack;
            if ui.add_enabled(enabled, egui::RadioButton::new(self.view_mode == mode, text)).clicked() {
                self.view_mode = mode;
                ui.close_menu();
            }
        }
        ui.separator();
        if ui.checkbox(&mut self.show_stars_overlay, "Show Alignment Stars").changed() {
            ui.close_menu();
        }
        if ui.checkbox(&mut self.show_mask_overlay, "Show Sky Mask Overlay").changed() {
            ui.close_menu();
        }
        ui.separator();
        if menu_item(ui, ph::CORNERS_OUT, "Fit to Window", "F", true) {
            self.fit_view();
        }
        if menu_item(ui, ph::MAGNIFYING_GLASS_PLUS, "Actual Pixels (100%)", "1", true) {
            let ctx = ui.ctx().clone();
            self.actual_pixels_view(&ctx);
        }
        ui.separator();
        if ui.checkbox(&mut self.show_frames_panel, "Frames Panel").changed() {
            ui.close_menu();
        }
        ui.menu_button(label(ph::CIRCLE_HALF, "Theme"), |ui| {
            for (choice, text) in [
                (ThemeChoice::System, "Follow System"),
                (ThemeChoice::Dark, "Dark"),
                (ThemeChoice::Light, "Light"),
            ] {
                if ui.radio(self.theme == choice, text).clicked() {
                    self.theme = choice;
                    theme::install(ui.ctx(), choice);
                    ui.close_menu();
                }
            }
        });
    }

    fn help_menu(&mut self, ui: &mut egui::Ui) {
        if menu_item(ui, ph::KEYBOARD, "Keyboard Shortcuts", "?", true) {
            self.show_shortcuts = true;
        }
        if menu_item(ui, ph::BOOK_OPEN, "How Sliding-Window Stacking Works", "", true) {
            let url = format!("{REPO_URL}#how-does-sliding-window-stacking-work-the-simple-version");
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        if menu_item(ui, ph::GITHUB_LOGO, "GitHub / Report an Issue", "", true) {
            ui.ctx().open_url(egui::OpenUrl::new_tab(format!("{REPO_URL}/issues")));
        }
        ui.separator();
        if menu_item(ui, ph::INFO, "About", "", true) {
            self.show_about = true;
        }
    }

    fn show_about_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_about;
        egui::Window::new("About")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.heading("Astro Timelapse Stacker");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.label("Sliding-window night-sky timelapse stacker.");
                ui.label(format!("License: {}", env!("CARGO_PKG_LICENSE")));
                ui.hyperlink(REPO_URL);
            });
        self.show_about = open;
    }
}
