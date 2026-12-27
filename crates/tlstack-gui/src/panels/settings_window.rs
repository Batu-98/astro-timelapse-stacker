//! Program Settings modal window opened from the top menu bar.
//! Controls Compute Backend (CPU / GPU / Auto), CPU performance profile, manual thread override,
//! and Proxy StageCache limits.

use crate::actions::{CatalogStatus, FfmpegStatus, RcAstroStatus};
use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::theme::palette;
use crate::ui::widgets::*;
use egui::RichText;
use tlstack_core::catalog_download::{DownloadProgress, DATA_LICENCE_SUMMARY};
use tlstack_core::ffmpeg::FfmpegSource;

/// What the user asked for in the star catalog section.
enum CatalogAction {
    PickFolder,
    UseDefault,
    Check,
    Download,
    Cancel,
}

/// What the user asked for in the FFmpeg section.
enum FfmpegAction {
    Pick,
    FindAutomatically,
    Check,
    Install,
    Cancel,
}

fn download_bar(ui: &mut egui::Ui, prog: &DownloadProgress) {
    let bar = if prog.total_bytes > 0 {
        let frac = (prog.done_bytes as f32 / prog.total_bytes as f32).clamp(0.0, 1.0);
        let done_mb = prog.done_bytes as f64 / (1024.0 * 1024.0);
        let total_mb = prog.total_bytes as f64 / (1024.0 * 1024.0);
        egui::ProgressBar::new(frac).text(format!("{} — {done_mb:.1}/{total_mb:.1} MB", prog.file))
    } else {
        egui::ProgressBar::new(0.0).animate(true).text(prog.file.as_str())
    };
    ui.add(bar);
}

impl TlStackApp {
    pub(crate) fn show_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            // The licence dialog belongs to Settings: closing Settings dismisses it.
            self.show_catalog_licence = false;
            return;
        }
        // Probe GPU adapter info asynchronously on a background thread so opening
        // Program Settings never blocks the UI thread or initializes shaders in CPU mode.
        if self.cached_gpu_info.is_none() && !self.gpu_probe_started {
            self.gpu_probe_started = true;
            let tx = self.tx.clone();
            let ctx_clone = ctx.clone();
            std::thread::spawn(move || {
                let info = gpu_device_info();
                let _ = tx.send(WorkerMsg::GpuInfoProbed(info));
                ctx_clone.request_repaint();
            });
        }
        let gpu_info = self.cached_gpu_info.clone();
        let mut open = self.show_settings;
        let mut close_clicked = false;
        let mut catalog_action = None;
        let mut ffmpeg_action = None;
        let mut pick_rc_astro = false;
        let mut recheck_rc_astro = false;
        let total_cores = ComputeSettings::available_cores();
        let max_height = (ctx.screen_rect().height() - 110.0).max(200.0);
        egui::Window::new(format!("{}  Program Settings", ph::GEAR))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                // The default bar is transparent until the pointer is over it.
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                // Taller than a small screen: scroll, so that Close stays in reach.
                egui::ScrollArea::vertical()
                    .max_height(max_height)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        let p = palette(ui.visuals());

                        if self.catalog_needs_install() {
                            egui::Frame::new()
                                .fill(p.accent_weak)
                                .stroke(egui::Stroke::new(1.0_f32, p.accent))
                                .corner_radius(egui::CornerRadius::same(7))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    catalog_action = self.catalog_rows(ui);
                                });
                        } else {
                            catalog_action = self.catalog_rows(ui);
                        }

                        ui.add_space(6.0);
                        ffmpeg_action = self.ffmpeg_rows(ui);

                        ui.add_space(6.0);
                        sub_header(ui, "Compute Backend");
                        let prev_mode = self.compute.compute_mode;
                        segmented(
                            ui,
                            &mut self.compute.compute_mode,
                            &[
                                (ComputeMode::Cpu, "CPU"),
                                (ComputeMode::Gpu, "GPU"),
                                (ComputeMode::AutoFastest, "Auto (Fastest)"),
                            ],
                        );
                        if self.compute.compute_mode != prev_mode {
                            self.textures_dirty = true;
                        }
                        let (gpu_status, gpu_color) = match &gpu_info {
                            None => ("Detecting GPU…".to_string(), p.faint),
                            Some(info) if info.available => (
                                format!("Detected GPU: {} ({})", info.name, info.backend),
                                p.muted,
                            ),
                            Some(info) => (
                                match &info.error {
                                    Some(err) => format!("GPU unavailable ({err}) — CPU fallback active"),
                                    None => "GPU unavailable — CPU fallback active".to_string(),
                                },
                                p.warn,
                            ),
                        };
                        ui.add(egui::Label::new(RichText::new(gpu_status).small().color(gpu_color)).selectable(true));
                        ui.label(
                            RichText::new(
                                "Auto keeps interactive proxies (<= 2 MP) on CPU for instant slider response and accelerates full-res Refresh & Batch Export on GPU.",
                            )
                            .small()
                            .color(p.faint),
                        );

                        ui.add_space(6.0);
                        sub_header(ui, "CPU & Threading");
                        ui.label(RichText::new("Performance profile").weak());
                        let prev_profile = self.compute.profile;
                        segmented(
                            ui,
                            &mut self.compute.profile,
                            &[
                                (PerformanceProfile::Eco, "Eco (40%)"),
                                (PerformanceProfile::Balanced, "Balanced (75%)"),
                                (PerformanceProfile::Max, "Max (100%)"),
                            ],
                        );
                        if self.compute.profile != prev_profile {
                            self.compute.manual_threads = None;
                        }

                        let mut use_manual = self.compute.manual_threads.is_some();
                        if toggle_row(ui, "Manual worker thread limit", &mut use_manual).changed() {
                            if use_manual {
                                self.compute.manual_threads = Some(self.compute.effective_threads());
                            } else {
                                self.compute.manual_threads = None;
                            }
                        }
                        if let Some(ref mut manual) = self.compute.manual_threads {
                            slider_row(
                                ui,
                                "Worker threads",
                                manual,
                                1..=total_cores.max(1),
                                "",
                                Some("Caps parallel worker threads so the UI stays responsive during batch runs"),
                            );
                        }
                        ui.label(
                            RichText::new(format!(
                                "Active worker pool: {} / {} logical CPU cores",
                                self.compute.effective_threads(),
                                total_cores
                            ))
                            .small()
                            .color(p.muted),
                        );

                        ui.add_space(6.0);
                        sub_header(ui, "Interactive Proxy Preview & Cache");
                        let prev_dim = self.compute.proxy_max_dim;
                        slider_row(
                            ui,
                            "Proxy resolution",
                            &mut self.compute.proxy_max_dim,
                            600..=1600,
                            " px",
                            Some("Longest edge for interactive Proxy previews (batch export always runs at full native resolution)"),
                        );
                        if self.compute.proxy_max_dim != prev_dim {
                            self.stage_cache.clear();
                            self.textures_dirty = true;
                        }

                        let prev_budget = self.compute.cache_budget_mb;
                        slider_row(
                            ui,
                            "Proxy cache budget",
                            &mut self.compute.cache_budget_mb,
                            64..=1024,
                            " MB",
                            Some("LRU memory budget for Proxy stage caching (never holds full-resolution batch frames)"),
                        );
                        if self.compute.cache_budget_mb != prev_budget {
                            self.stage_cache.set_budget_mb(self.compute.effective_cache_budget_mb());
                        }

                        let stats = self.stage_cache.stats();
                        ui.horizontal(|ui| {
                            let used_mb = stats.bytes_used as f64 / (1024.0 * 1024.0);
                            let budget_mb = stats.budget_bytes as f64 / (1024.0 * 1024.0);
                            ui.label(
                                RichText::new(format!(
                                    "Cache: {} entries · {:.1} / {:.0} MB · {} hits / {} misses",
                                    stats.entries, used_mb, budget_mb, stats.hits, stats.misses
                                ))
                                .small()
                                .color(p.faint),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Clear Cache").clicked() {
                                    self.stage_cache.clear();
                                    self.notify(ToastKind::Info, "Cleared Proxy StageCache.");
                                }
                            });
                        });

                        ui.add_space(6.0);
                        sub_header(ui, "Sky / Ground Mask Overlay");
                        let prev_style = self.mask_overlay;
                        slider_row(
                            ui,
                            "Overlay opacity",
                            &mut self.mask_overlay.opacity_pct,
                            0.0..=100.0,
                            " %",
                            Some("How strongly the mask tint covers the photo; low values keep the photo readable"),
                        );
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Overlay colour").color(p.muted));
                            ui.color_edit_button_srgb(&mut self.mask_overlay.color);
                        });
                        toggle_row(ui, "Paint ground instead of sky", &mut self.mask_overlay.paint_ground).on_hover_text(
                            "Tint and paint the ground area: the brush adds ground and the eraser takes it away. The mask itself is unchanged (white = sky).",
                        );
                        if self.mask_overlay != prev_style {
                            self.mask_tex_dirty = true;
                        }

                        ui.add_space(6.0);
                        sub_header(ui, "RC Astro");
                        if toggle_row(ui, "Use RC Astro", &mut self.rc_astro_on)
                            .on_hover_text(
                                "Shows BlurXTerminator and NoiseXTerminator in Astro Settings. They run through RC Astro's own command line tool, which you install and license yourself. RC Astro is a separate commercial product",
                            )
                            .changed()
                        {
                            recheck_rc_astro = true;
                        }
                        if self.rc_astro_on {
                            let (text, color) = match &self.rc_astro_status {
                                RcAstroStatus::Unknown | RcAstroStatus::Checking => ("Checking…".to_string(), p.faint),
                                RcAstroStatus::Ready(info) => {
                                    let state = |ok: bool| if ok { "licensed" } else { "not licensed" };
                                    (
                                        format!(
                                            "Version {} · BlurXTerminator {} · NoiseXTerminator {}",
                                            info.version,
                                            state(info.bxt),
                                            state(info.nxt)
                                        ),
                                        if info.bxt || info.nxt { p.muted } else { p.warn },
                                    )
                                }
                                RcAstroStatus::Failed(e) => (e.clone(), p.warn),
                            };
                            ui.add(egui::Label::new(RichText::new(text).small().color(color)).selectable(true));
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Browse…").clicked() {
                                    pick_rc_astro = true;
                                }
                                if self.rc_astro_path.is_some() && ui.button("Find automatically").clicked() {
                                    self.rc_astro_path = None;
                                    recheck_rc_astro = true;
                                }
                                if ui.button("Check again").clicked() {
                                    recheck_rc_astro = true;
                                }
                            });
                        }

                        ui.add_space(8.0);
                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("Reset to Defaults").clicked() {
                                self.compute = ComputeSettings::default();
                                self.mask_overlay = MaskOverlayStyle::default();
                                self.rc_astro_on = false;
                                recheck_rc_astro = true;
                                self.mask_tex_dirty = true;
                                self.stage_cache.set_budget_mb(self.compute.effective_cache_budget_mb());
                                self.stage_cache.clear();
                                self.textures_dirty = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Close").clicked() {
                                    close_clicked = true;
                                }
                            });
                        });
                    });
            });
        self.show_settings = open && !close_clicked;
        match catalog_action {
            Some(CatalogAction::PickFolder) => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.catalog_path = Some(dir);
                    self.start_catalog_check();
                }
            }
            Some(CatalogAction::UseDefault) => {
                self.catalog_path = None;
                self.start_catalog_check();
            }
            Some(CatalogAction::Check) => self.start_catalog_check(),
            Some(CatalogAction::Download) => self.request_catalog_download(),
            Some(CatalogAction::Cancel) => self.cancel_catalog_download(),
            None => {}
        }
        match ffmpeg_action {
            Some(FfmpegAction::Pick) => {
                let mut dialog = rfd::FileDialog::new();
                if cfg!(windows) {
                    dialog = dialog.add_filter("ffmpeg", &["exe"]);
                }
                if let Some(path) = dialog.pick_file() {
                    self.ffmpeg_path = Some(path);
                    self.start_ffmpeg_check();
                }
            }
            Some(FfmpegAction::FindAutomatically) => {
                self.ffmpeg_path = None;
                self.start_ffmpeg_check();
            }
            Some(FfmpegAction::Check) => self.start_ffmpeg_check(),
            Some(FfmpegAction::Install) => self.start_ffmpeg_install(),
            Some(FfmpegAction::Cancel) => self.cancel_ffmpeg_install(),
            None => {}
        }
        if pick_rc_astro {
            let mut dialog = rfd::FileDialog::new();
            if cfg!(windows) {
                dialog = dialog.add_filter("rc-astro", &["exe"]);
            }
            if let Some(path) = dialog.pick_file() {
                self.rc_astro_path = Some(path);
                recheck_rc_astro = true;
            }
        }
        if recheck_rc_astro {
            self.start_rc_astro_check();
        }
        self.show_catalog_licence_dialog(ctx);
    }

    /// The program that writes videos: state, path and installation. Returns what the user asked for.
    fn ffmpeg_rows(&mut self, ui: &mut egui::Ui) -> Option<FfmpegAction> {
        sub_header(ui, "Video export (FFmpeg)");
        let p = palette(ui.visuals());
        let mut action = None;
        let (text, color) = match &self.ffmpeg_status {
            FfmpegStatus::Checking => ("Checking…".to_string(), p.faint),
            FfmpegStatus::Missing if self.ffmpeg_path.is_some() => {
                ("The chosen program does not exist any more.".to_string(), p.warn)
            }
            FfmpegStatus::Missing => {
                ("Not found. Only the video export needs it; images are written without it.".to_string(), p.warn)
            }
            FfmpegStatus::Ready { version, .. } => (format!("Version {version}"), p.muted),
            FfmpegStatus::Failed(e) => (e.clone(), p.warn),
            FfmpegStatus::Downloading(prog) => {
                download_bar(ui, prog);
                if ui.button("Cancel").clicked() {
                    return Some(FfmpegAction::Cancel);
                }
                return None;
            }
        };
        ui.add(egui::Label::new(RichText::new(text).small().color(color)).selectable(true));
        let path = match (&self.ffmpeg_status, &self.ffmpeg_path) {
            (FfmpegStatus::Ready { path, .. }, _) | (_, Some(path)) => path.display().to_string(),
            _ => "Automatic".to_string(),
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Program").color(p.muted));
            ui.add(egui::Label::new(RichText::new(path).small().color(p.faint)).selectable(true));
        });
        let source = FfmpegSource::for_this_system().filter(|_| self.ffmpeg_needs_install());
        ui.horizontal_wrapped(|ui| {
            if ui.button("Browse…").clicked() {
                action = Some(FfmpegAction::Pick);
            }
            if self.ffmpeg_path.is_some() && ui.button("Find automatically").clicked() {
                action = Some(FfmpegAction::FindAutomatically);
            }
            if ui.button("Check again").clicked() {
                action = Some(FfmpegAction::Check);
            }
            if source.is_some()
                && primary_button(ui, ph::DOWNLOAD_SIMPLE, "Install FFmpeg", !self.is_batch_running).clicked()
            {
                action = Some(FfmpegAction::Install);
            }
        });
        if let Some(source) = source {
            ui.label(RichText::new(source.summary).small().color(p.faint));
        } else if self.ffmpeg_needs_install() {
            ui.label(
                RichText::new("Install it with the package manager of your system, then press Check again.")
                    .small()
                    .color(p.faint),
            );
        }
        action
    }

    /// Star catalog status, folder and download. Returns what the user asked for.
    fn catalog_rows(&mut self, ui: &mut egui::Ui) -> Option<CatalogAction> {
        sub_header(ui, "Star catalog");
        let p = palette(ui.visuals());
        let downloading = self.is_catalog_downloading();
        let mut action = None;
        match &self.catalog_status {
            CatalogStatus::Checking => {
                ui.label(RichText::new("Checking star catalog…").small().color(p.faint));
            }
            CatalogStatus::Missing => {
                ui.label(
                    RichText::new(
                        "Not installed. Plate solving needs the star catalog (about 13 MB).",
                    )
                    .small()
                    .color(p.warn),
                );
            }
            CatalogStatus::Ready { version, path, .. } => {
                ui.add(
                    egui::Label::new(RichText::new(format!("Installed: {version}")).small().color(p.muted))
                        .selectable(true),
                );
                ui.add(
                    egui::Label::new(RichText::new(path.display().to_string()).small().color(p.faint))
                        .selectable(true),
                );
            }
            CatalogStatus::Corrupt(e) => {
                ui.add(
                    egui::Label::new(RichText::new(format!("Catalog is damaged: {e}")).small().color(p.warn))
                        .selectable(true),
                );
            }
            CatalogStatus::Downloading(prog) => {
                download_bar(ui, prog);
                if ui.button("Cancel").clicked() {
                    action = Some(CatalogAction::Cancel);
                }
            }
            CatalogStatus::Failed(e) => {
                ui.add(
                    egui::Label::new(RichText::new(format!("Download failed: {e}")).small().color(p.warn))
                        .selectable(true),
                );
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Folder").color(p.muted));
            let folder_text = self
                .catalog_path
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_else(|| "Automatic (default location)".to_string());
            ui.add(egui::Label::new(RichText::new(folder_text).small().color(p.faint)).selectable(true));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!downloading, egui::Button::new("Choose…")).clicked() {
                action = Some(CatalogAction::PickFolder);
            }
            if ui
                .add_enabled(
                    !downloading && self.catalog_path.is_some(),
                    egui::Button::new("Use default"),
                )
                .clicked()
            {
                action = Some(CatalogAction::UseDefault);
            }
            if ui
                .add_enabled(!downloading, egui::Button::new("Check again").small())
                .clicked()
            {
                action = Some(CatalogAction::Check);
            }
            if !downloading {
                let dl_label = if matches!(self.catalog_status, CatalogStatus::Ready { .. }) {
                    "Re-download"
                } else {
                    "Download"
                };
                let clicked = if self.catalog_needs_install() {
                    primary_button(ui, ph::DOWNLOAD_SIMPLE, dl_label, true).clicked()
                } else {
                    ui.button(dl_label).clicked()
                };
                if clicked {
                    action = Some(CatalogAction::Download);
                }
            }
        });
        action
    }

    fn show_catalog_licence_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_catalog_licence {
            return;
        }
        let mut accept = false;
        let mut cancel = false;
        egui::Window::new("Star catalog data licence")
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                // The summary carries hard line breaks for terminals; let egui wrap it instead.
                ui.add(egui::Label::new(DATA_LICENCE_SUMMARY.replace('\n', " ")).wrap());
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Accept and download").clicked() {
                        accept = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if accept {
            self.accept_catalog_licence();
        } else if cancel {
            self.show_catalog_licence = false;
        }
    }
}
