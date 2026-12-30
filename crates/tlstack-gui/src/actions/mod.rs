//! What the app does: settings and presets, loading and running sequences, building
//! previews, and the per-sequence sidecar.

mod auto_mask;
mod catalog;
mod ffmpeg;
mod meteors;
mod preview;
mod rc_astro;
mod runs;
pub(crate) mod sidecar;
#[cfg(test)]
mod tests;

pub(crate) use auto_mask::MaskSearch;
pub(crate) use catalog::CatalogStatus;
pub(crate) use ffmpeg::{FfmpegStatus, FFMPEG_HINT};
pub(crate) use meteors::ScanFrames;
pub(crate) use rc_astro::RcAstroStatus;

use crate::prelude::*;

impl TlStackApp {
    pub(crate) fn current_fit_img_scale(&self, ctx: &egui::Context) -> Option<f32> {
        let (ow, oh) = self.shown_dimensions()?;
        if self.last_viewport_size.x <= 1.0 || self.last_viewport_size.y <= 1.0 {
            return None;
        }
        let ppp = ctx.pixels_per_point();
        let sx = (self.last_viewport_size.x * ppp) / (ow.max(1) as f32);
        let sy = (self.last_viewport_size.y * ppp) / (oh.max(1) as f32);
        Some(sx.min(sy))
    }

    pub(crate) fn build_effective_config_for_output(&self, out_dir: Option<&std::path::Path>) -> StackConfig {
        let mut cfg = self.to_stack_preset().to_stack_config(out_dir);
        cfg.compute = self.compute;
        // Keyframes are per sequence and not part of a preset: hand them to the run directly.
        cfg.keyframes = self.cfg.keyframes.clone();
        cfg.masks = self.cfg.masks.clone();
        cfg.crop = self.cfg.crop;
        cfg.plate_solve = self.star_color_solve_config();
        cfg.rc_astro_exe = self.rc_astro_program();
        cfg.ffmpeg_exe = self.ffmpeg_path.clone();
        if let Some(single) = &mut cfg.single_image {
            single.ref_index = self.reference_enabled_pos();
        }
        if self.meteor_align_to_ref && self.meteor_use_current_ref {
            if let Some(ref mut mcfg) = cfg.meteor_export {
                let active_ref = if self
                    .frame_enabled
                    .get(self.current_frame_idx)
                    .copied()
                    .unwrap_or(false)
                {
                    let idx = self.frame_enabled[..self.current_frame_idx]
                        .iter()
                        .filter(|&&e| e)
                        .count();
                    Some(idx)
                } else {
                    None
                };
                mcfg.coord_mode = MeteorCoordMode::AlignedToReference {
                    ref_frame_index: active_ref,
                };
            }
        }
        cfg
    }

    pub(crate) fn build_effective_config(&self) -> StackConfig {
        self.build_effective_config_for_output(self.output_dir.as_deref())
    }

    pub(crate) fn to_stack_preset(&self) -> StackPreset {
        let mut preset = StackPreset::from_stack_config(self.selected_preset_name.clone(), &self.cfg);
        preset.stack_mode = match self.mode_choice {
            StackModeChoice::KappaSigma => PresetStackMode::KappaSigma,
            StackModeChoice::Mean => PresetStackMode::Mean,
            StackModeChoice::Median => PresetStackMode::Median,
        };
        preset.kappa = self.kappa;
        preset.enable_hot_pixel = self.enable_hot_pixel;
        preset.hot_pixel_sigma = self.hot_pixel_sigma;
        preset.output_mode = self.output_mode;
        preset.single_image_filename = self.single_image_filename.clone();
        preset.enable_video = self.enable_video;
        preset.video_codec = self.video_codec;
        preset.video_fps = self.video_fps;
        preset.video_filename = self.video_filename.clone();
        preset.video_resolution = self.video_resolution;
        preset.video_aspect = self.video_aspect;
        preset.video_fit_mode = self.video_fit_mode;
        preset.video_quality = self.video_quality;
        preset.enable_meteor_tiff = self.enable_meteor_tiff;
        preset.meteor_sensitivity = self.meteor_sensitivity;
        preset.keep_meteors = self.cfg.keep_meteors.is_some();
        preset.meteor_align_to_ref = self.meteor_align_to_ref;
        preset.meteor_filename = self.meteor_filename.clone();
        preset
    }

    pub(crate) fn apply_stack_preset(&mut self, p: &StackPreset) {
        let keep_orientation = self.cfg.orientation;
        let keep_watermark = self.cfg.watermark.clone();
        // The develop look and its keyframes belong to the sequence, not to a stacking preset.
        let keep_develop = self.cfg.develop.clone();
        let keep_keyframes = self.cfg.keyframes.clone();
        let keep_masks = self.cfg.masks.clone();
        let keep_crop = self.cfg.crop;
        let input_color_before = self.cfg.input_color;
        self.selected_preset_name = if p.name.trim().is_empty() {
            "Custom".to_string()
        } else {
            p.name.clone()
        };
        self.cfg = p.to_stack_config(self.output_dir.as_deref());
        // Built-in presets and Reset preserve session-local orientation and watermark.
        self.cfg.orientation = keep_orientation;
        self.cfg.watermark = keep_watermark;
        self.cfg.develop = keep_develop;
        self.cfg.keyframes = keep_keyframes;
        self.cfg.masks = keep_masks;
        self.cfg.crop = keep_crop;
        if self.cfg.input_color != input_color_before {
            self.after_input_color_change();
        }
        self.mode_choice = match p.stack_mode {
            PresetStackMode::KappaSigma => StackModeChoice::KappaSigma,
            PresetStackMode::Mean => StackModeChoice::Mean,
            PresetStackMode::Median => StackModeChoice::Median,
        };
        self.kappa = p.kappa.clamp(1.5, 4.0);
        self.enable_hot_pixel = p.enable_hot_pixel;
        self.hot_pixel_sigma = p.hot_pixel_sigma.clamp(2.5, 12.0);
        self.output_mode = p.output_mode;
        self.single_image_filename = p.single_image_filename.clone();
        self.enable_video = p.enable_video;
        self.video_codec = p.video_codec;
        self.video_fps = p.video_fps.clamp(1, 120);
        self.video_filename = p.video_filename.clone();
        self.video_resolution = p.video_resolution;
        self.video_aspect = p.video_aspect;
        self.video_fit_mode = p.video_fit_mode;
        self.video_quality = p.video_quality;
        if let VideoResolution::Custom { width, height } = p.video_resolution {
            self.video_custom_w = width.clamp(64, 16384);
            self.video_custom_h = height.clamp(64, 16384);
        }
        self.enable_meteor_tiff = p.enable_meteor_tiff;
        self.meteor_sensitivity = p.meteor_sensitivity;
        self.meteor_align_to_ref = p.meteor_align_to_ref;
        self.meteor_filename = p.meteor_filename.clone();
        self.mask_tex_dirty = true;
        self.textures_dirty = true;
        self.baseline_preset = self.to_stack_preset();
    }

    /// Apply a user-loaded `.toml` preset file, overwriting `orientation` and `watermark`
    /// only when those fields were explicitly present in the file.
    pub(crate) fn apply_loaded_preset_file(&mut self, loaded: &LoadedPresetFile) {
        self.apply_stack_preset(&loaded.preset);
        self.note_rc_astro_left_out();
        if loaded.has_orientation {
            self.cfg.orientation = loaded.preset.orientation;
            self.mask_tex_dirty = true;
            self.textures_dirty = true;
        }
        if loaded.has_watermark {
            self.cfg.watermark = loaded.preset.watermark.clone();
            self.watermark_cache_path = None;
            self.textures_dirty = true;
        }
        if loaded.has_develop {
            self.cfg.develop = loaded.preset.develop.clone();
            // The preset may come from another night.
            self.update_sky_level();
            self.cfg.keyframes.exif_compensation = loaded.preset.exif_compensation;
            self.textures_dirty = true;
        }
        self.baseline_preset = self.to_stack_preset();
    }

    /// File ▸ Open Input Folder… / Ctrl+O.
    pub(crate) fn open_input_dialog(&mut self) {
        if self.is_batch_running {
            return;
        }
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.load_input_dir(dir);
        }
    }

    /// File ▸ Generate Demo Sequence: asks for a parent folder, writes `tlstack_demo` inside it.
    pub(crate) fn generate_demo_dialog(&mut self) {
        if self.is_batch_running {
            return;
        }
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.start_generate_demo(dir.join("tlstack_demo"));
        }
    }

    /// File ▸ Load Preset…
    pub(crate) fn load_preset_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new().add_filter("TOML Preset", &["toml"]).pick_file() {
            match StackPreset::load_from_file_detailed(&path) {
                Ok(loaded) => {
                    self.apply_loaded_preset_file(&loaded);
                    self.notify(ToastKind::Success, format!("Loaded preset '{}' from {}", self.selected_preset_name, path.display()));
                }
                Err(e) => self.notify(ToastKind::Error, format!("Failed loading preset: {e}")),
            }
        }
    }

    /// File ▸ Save Preset As… / Ctrl+S.
    pub(crate) fn save_preset_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("TOML Preset", &["toml"])
            .set_file_name("tlstack_preset.toml")
            .save_file()
        {
            self.save_preset_to(&path);
        }
    }

    pub(crate) fn save_preset_to(&mut self, path: &Path) {
        // The saved file becomes the preset the settings come from, named after the file.
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.trim().is_empty()) {
            self.selected_preset_name = stem.to_string();
        }
        match self.to_stack_preset().save_to_file(path) {
            Ok(()) => {
                self.baseline_preset = self.to_stack_preset();
                self.notify(ToastKind::Success, format!("Saved preset to {}", path.display()));
            }
            Err(e) => self.notify(ToastKind::Error, format!("Failed saving preset: {e}")),
        }
    }

    /// View ▸ Fit to Window / F.
    pub(crate) fn fit_view(&mut self) {
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
    }

    /// View ▸ Actual Pixels / 1.
    pub(crate) fn actual_pixels_view(&mut self, ctx: &egui::Context) {
        self.zoom = match self.current_fit_img_scale(ctx) {
            Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
            _ => 2.0,
        };
    }

    /// File ▸ Open Output Folder.
    pub(crate) fn open_output_folder(&mut self) {
        if let Some(dir) = self.output_dir.clone() {
            if let Err(e) = open_in_file_manager(&dir) {
                self.notify(ToastKind::Error, e);
            }
        }
    }

    /// True when the current settings differ from the last applied preset.
    /// Cached missing flag for a recent folder; unknown paths count as present until checked.
    pub(crate) fn recent_is_missing(&self, path: &Path) -> bool {
        self.recent_status.lock().map(|m| m.get(path).copied().unwrap_or(false)).unwrap_or(false)
    }

    /// Re-checks recent folders on a background thread, at most every 5 s.
    pub(crate) fn refresh_recent_status(&mut self, ctx: &egui::Context) {
        if self.now - self.recent_checked_at < 5.0 || self.recent_check_inflight.load(Ordering::Relaxed) {
            return;
        }
        self.recent_checked_at = self.now;
        self.recent_check_inflight.store(true, Ordering::Relaxed);
        let entries: Vec<RecentFolder> = self.recent.entries().to_vec();
        let status = Arc::clone(&self.recent_status);
        let inflight = Arc::clone(&self.recent_check_inflight);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let results: Vec<(PathBuf, bool)> = entries.into_iter().map(|f| { let m = is_missing(&f); (f.path, m) }).collect();
            if let Ok(mut map) = status.lock() {
                map.clear();
                map.extend(results);
            }
            inflight.store(false, Ordering::Relaxed);
            // Show a "not found" label without waiting for the next input event.
            ctx.request_repaint();
        });
    }

    /// One-off message for the user (auto-dismissing info/success, sticky warning/error).
    pub(crate) fn notify(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.notify_with(kind, text, Vec::new());
    }

    pub(crate) fn notify_with(&mut self, kind: ToastKind, text: impl Into<String>, actions: Vec<ToastAction>) {
        self.toasts.push(kind, text.into(), actions, self.now);
    }

    /// Draws toasts over the canvas and runs the action link the user clicked.
    pub(crate) fn show_toast_layer(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        if self.toasts.visible().is_empty() {
            return;
        }
        if self.toasts.has_transient() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let mut ui = egui::Ui::new(ctx.clone(), egui::Id::new("toast_layer"), egui::UiBuilder::new().max_rect(rect));
        match crate::ui::toast::show_toasts(&mut ui, &mut self.toasts, rect) {
            Some(ToastAction::OpenFolder(dir)) => {
                if let Err(e) = open_in_file_manager(&dir) {
                    self.notify(ToastKind::Error, e);
                }
            }
            Some(ToastAction::NewSession) => self.new_session(),
            Some(ToastAction::RemoveRecent(path)) => self.recent.remove(&path),
            None => {}
        }
    }

    pub(crate) fn preset_is_modified(&self) -> bool {
        !self
            .to_stack_preset()
            .same_stacking_settings(&self.baseline_preset)
    }

    pub(crate) fn to_persisted_state(&self) -> PersistedGuiState {
        PersistedGuiState {
            settings_version: CURRENT_SETTINGS_VERSION,
            preset: self.to_stack_preset(),
            preview_exposure: self.preview_exposure,
            show_stars_overlay: self.show_stars_overlay,
            show_mask_overlay: self.show_mask_overlay,
            mask_overlay: self.mask_overlay,
            show_frames_panel: self.show_frames_panel,
            meteor_use_current_ref: self.meteor_use_current_ref,
            brush_radius_norm: self.brush_radius_norm,
            last_input_dir: self.input_dir.clone().or_else(|| self.last_input_dir.clone()),
            last_output_dir: if self.output_dir_is_auto {
                None
            } else {
                self.output_dir.clone()
            },
            last_dark_dir: self.dark_dir.clone(),
            last_flat_dir: self.flat_dir.clone(),
            theme: self.theme,
            recent: self.recent.clone(),
            open_section: self.open_section,
            baseline_preset: Some(self.baseline_preset.clone()),
            compute: self.compute,
            auto_preview: self.auto_preview,
            optics_override: self.optics_override,
            orientation: self.cfg.orientation,
            watermark: self.cfg.watermark.clone(),
            catalog_path: self.catalog_path.clone(),
            catalog_licence_accepted: self.catalog_licence_accepted,
            catalog_offer_answered: self.catalog_offer_answered,
            rc_astro_on: self.rc_astro_on,
            rc_astro_path: self.rc_astro_path.clone(),
            ffmpeg_path: self.ffmpeg_path.clone(),
        }
    }

    pub(crate) fn new_session(&mut self) {
        if self.is_batch_running || self.is_previewing {
            self.notify(ToastKind::Info, "Wait for current job to finish or cancel it before starting a new session.");
            return;
        }
        self.cancel_mask_search();
        self.session_id = self.session_id.wrapping_add(1);
        let (lock, _) = &*self.frame_loader_slot;
        if let Ok(mut guard) = lock.lock() {
            guard.pending = None;
        }
        self.reset_undo = None;
        self.crop_before = None;
        self.crop_drag = None;
        self.cfg.crop = Crop::default();
        self.input_dir = None;
        self.input_frames.clear();
        self.frame_enabled.clear();
        self.frame_sizes_bytes.clear();
        self.frame_filter.clear();
        self.output_dir = None;
        self.output_dir_is_auto = true;
        self.current_frame_idx = 0;
        self.current_image = None;
        self.stacked_preview = None;
        self.corrected_preview = None;
        self.preview_meteors = None;
        self.preview_stars.clear();
        self.preview_stats.clear();
        self.view_mode = PreviewViewMode::Original;
        self.split_pos = 0.5;
        self.dragging_split = false;
        self.orig_tex = None;
        self.stacked_tex = None;
        self.mask_tex = None;
        self.textures_dirty = false;
        self.mask_tex_dirty = false;
        self.preview_full_res = false;
        self.pending_preview_since = None;
        self.stage_cache.clear();
        self.sky_mask = None;
        self.mask_undo_stack.clear();
        self.mask_untouched_undo.clear();
        self.mask_untouched = true;
        self.mask_stroke_active = false;
        self.tool = CanvasTool::Pan;
        self.horizon_drag_start = None;
        self.horizon_drag_cur = None;
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.is_loading_frame = false;
        self.progress = None;
        self.queue_progress_frac = None;
        self.toasts.clear_run_results();
        self.notify(ToastKind::Info, "Started a new session. Drop a folder or click 'Open Input Folder'.");
    }

    pub(crate) fn reset_settings_to_defaults(&mut self) {
        if self.is_batch_running {
            return;
        }
        let default_preset = StackPreset::default();
        self.apply_stack_preset(&default_preset);
        self.meteor_use_current_ref = false;
        self.preview_exposure = 0.0;
        self.show_stars_overlay = false;
        self.show_mask_overlay = true;
        self.brush_radius_norm = 0.05;
        self.textures_dirty = true;
        self.notify(ToastKind::Info, "Reset stacking and preview settings to defaults.");
    }

    pub(crate) fn push_mask_undo(&mut self) {
        if let Some(m) = &self.sky_mask {
            const MAX_UNDO: usize = 15;
            if self.mask_undo_stack.len() >= MAX_UNDO {
                self.mask_undo_stack.remove(0);
                self.mask_untouched_undo.remove(0);
            }
            self.mask_undo_stack.push(m.clone());
            self.mask_untouched_undo.push(self.mask_untouched);
            // Every mask edit pushes an undo snapshot first, so this is the single "edited" hook.
            // Without a mask there is nothing to edit yet.
            self.mark_mask_edited();
        }
    }

    pub(crate) fn undo_mask(&mut self) {
        if let Some(prev) = self.mask_undo_stack.pop() {
            self.sky_mask = Some(prev);
            if let Some(untouched) = self.mask_untouched_undo.pop() {
                self.mask_untouched = untouched;
            }
            self.mask_tex_dirty = true;
            self.notify(ToastKind::Info, format!(
                "Undid sky mask edit ({} undo step(s) left).",
                self.mask_undo_stack.len()
            ));
        }
    }

    pub(crate) fn enabled_frame_count(&self) -> usize {
        self.frame_enabled.iter().filter(|&&e| e).count()
    }

    /// Reference frame, as a position among the included frames: the open frame, or the
    /// included frame nearest to it (the earlier one on a tie).
    pub(crate) fn reference_enabled_pos(&self) -> Option<usize> {
        (0..self.input_frames.len())
            .filter(|&i| self.frame_enabled.get(i).copied().unwrap_or(true))
            .enumerate()
            .min_by_key(|&(_, i)| i.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
    }

    pub(crate) fn enabled_frames(&self) -> Vec<PathBuf> {
        self.input_frames
            .iter()
            .zip(self.frame_enabled.iter())
            .filter_map(|(p, &en)| if en { Some(p.clone()) } else { None })
            .collect()
    }

    /// Frames the preview stacks unless the user chose another number: the window in timelapse
    /// mode, all included frames (up to a quick preview) for a single image.
    pub(crate) fn default_preview_count(&self) -> usize {
        const QUICK: usize = 20;
        let enabled = self.enabled_frame_count();
        let wanted = match self.output_mode {
            OutputMode::SingleImage => QUICK,
            OutputMode::Timelapse => self.cfg.window_size,
        };
        wanted.min(enabled).max(1)
    }

    /// Frames the next preview stacks.
    pub(crate) fn preview_count(&self) -> usize {
        self.preview_count_chosen[usize::from(self.output_mode == OutputMode::SingleImage)]
            .map_or_else(|| self.default_preview_count(), |n| n.min(self.enabled_frame_count()).max(1))
    }

    /// Choose how many frames the preview stacks; the default number follows the settings again.
    pub(crate) fn set_preview_count(&mut self, n: usize) {
        let chosen = (n != self.default_preview_count()).then_some(n);
        self.preview_count_chosen[usize::from(self.output_mode == OutputMode::SingleImage)] = chosen;
    }

    /// Returns the original indices (in `self.input_frames`) that belong to the preview window
    /// around `self.current_frame_idx` among enabled frames.
    pub(crate) fn preview_window_original_indices(&self) -> HashSet<usize> {
        let mut set = HashSet::new();
        let enabled_orig: Vec<usize> = self
            .frame_enabled
            .iter()
            .enumerate()
            .filter_map(|(i, &en)| if en { Some(i) } else { None })
            .collect();
        if enabled_orig.is_empty() {
            return set;
        }
        let center_pos = enabled_orig
            .iter()
            .enumerate()
            .min_by_key(|(_, &orig)| orig.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
            .unwrap_or(0);
        let n = self.preview_count();
        let half_l = n / 2;
        let start = center_pos.saturating_sub(half_l);
        let end = (start + n).min(enabled_orig.len());
        let start = end.saturating_sub(n);
        for &orig_idx in &enabled_orig[start..end] {
            set.insert(orig_idx);
        }
        set
    }

    pub(crate) fn select_frame(&mut self, new_idx: usize) {
        if new_idx >= self.input_frames.len() || new_idx == self.current_frame_idx {
            return;
        }
        self.drop_stacked_preview();
        self.request_load_frame(new_idx);
    }

    fn drop_stacked_preview(&mut self) {
        self.sky_probe = None;
        self.preview_full_res = false;
        self.stacked_preview = None;
        self.corrected_preview = None;
        self.preview_meteors = None;
        self.stacked_tex = None;
        self.preview_stars.clear();
        self.view_mode = PreviewViewMode::Original;
    }

    /// Whether the input gamma setting changes how the current frame is read.
    pub(crate) fn input_color_matters(&self) -> bool {
        self.input_frames
            .get(self.current_frame_idx)
            .is_some_and(|p| !tlstack_core::io::is_raw_path(p) && !tlstack_core::io::is_fits_path(p))
    }

    /// The input gamma changed: read the frame on screen again. Its stack is outdated too.
    pub(crate) fn after_input_color_change(&mut self) {
        if self.input_color_matters() {
            self.drop_stacked_preview();
            self.queue_current_frame();
        }
    }

    pub(crate) fn step_frame(&mut self, delta: isize) {
        if self.input_frames.is_empty() {
            return;
        }
        let max_idx = (self.input_frames.len() - 1) as isize;
        let next = (self.current_frame_idx as isize + delta).clamp(0, max_idx) as usize;
        self.select_frame(next);
    }
}
