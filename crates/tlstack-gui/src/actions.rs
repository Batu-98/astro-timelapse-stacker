use crate::prelude::*;

type CachedMasters = (
    Option<Arc<MasterDark>>,
    Option<Arc<MasterFlat>>,
    Vec<PathBuf>,
    Vec<PathBuf>,
);
type BuiltMasters = (Option<Arc<MasterDark>>, Option<Arc<MasterFlat>>);

impl TlStackApp {
    pub(crate) fn current_fit_img_scale(&self, ctx: &egui::Context) -> Option<f32> {
        let img = self.current_image.as_ref()?;
        if self.last_viewport_size.x <= 1.0 || self.last_viewport_size.y <= 1.0 {
            return None;
        }
        let (ow, oh) = self.cfg.orientation.output_dimensions(img.width, img.height);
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
        self.mode_choice = match p.stack_mode {
            PresetStackMode::KappaSigma => StackModeChoice::KappaSigma,
            PresetStackMode::Mean => StackModeChoice::Mean,
            PresetStackMode::Median => StackModeChoice::Median,
        };
        self.kappa = p.kappa.clamp(1.5, 4.0);
        self.enable_hot_pixel = p.enable_hot_pixel;
        self.hot_pixel_sigma = p.hot_pixel_sigma.clamp(2.5, 12.0);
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
        }
    }

    pub(crate) fn new_session(&mut self) {
        if self.is_batch_running || self.is_previewing {
            self.notify(ToastKind::Info, "Wait for current job to finish or cancel it before starting a new session.");
            return;
        }
        self.session_id = self.session_id.wrapping_add(1);
        let (lock, _) = &*self.frame_loader_slot;
        if let Ok(mut guard) = lock.lock() {
            guard.pending = None;
        }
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

    pub(crate) fn enabled_frames(&self) -> Vec<PathBuf> {
        self.input_frames
            .iter()
            .zip(self.frame_enabled.iter())
            .filter_map(|(p, &en)| if en { Some(p.clone()) } else { None })
            .collect()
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
        if enabled_orig.is_empty() || self.cfg.window_size == 0 {
            return set;
        }
        let center_pos = enabled_orig
            .iter()
            .enumerate()
            .min_by_key(|(_, &orig)| orig.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
            .unwrap_or(0);
        let n = self.cfg.window_size;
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
        self.preview_full_res = false;
        self.stacked_preview = None;
        self.stacked_tex = None;
        self.preview_stars.clear();
        self.view_mode = PreviewViewMode::Original;
        self.request_load_frame(new_idx);
    }

    pub(crate) fn step_frame(&mut self, delta: isize) {
        if self.input_frames.is_empty() {
            return;
        }
        let max_idx = (self.input_frames.len() - 1) as isize;
        let next = (self.current_frame_idx as isize + delta).clamp(0, max_idx) as usize;
        self.select_frame(next);
    }

    pub(crate) fn load_input_dir(&mut self, dir: PathBuf) {
        // Every entry point (dialog, drag-and-drop, recent list, rescan) goes through here.
        if self.is_batch_running {
            self.notify(ToastKind::Info, "Wait for the running job to finish or cancel it before opening another folder.");
            return;
        }
        // Rescanning the same folder keeps the painted mask, exclusions and the current frame.
        let rescan = self.input_dir.as_deref() == Some(dir.as_path());
        let keep_mask = rescan && self.sky_mask.is_some();
        let excluded_before: std::collections::HashSet<PathBuf> = if rescan {
            self.input_frames
                .iter()
                .zip(&self.frame_enabled)
                .filter(|(_, e)| !**e)
                .map(|(p, _)| p.clone())
                .collect()
        } else {
            Default::default()
        };
        let current_before = if rescan { self.input_frames.get(self.current_frame_idx).cloned() } else { None };
        match discover_frames_in_dir(&dir) {
            Ok(frames) if !frames.is_empty() => {
                self.session_id = self.session_id.wrapping_add(1);
                self.recent.touch(dir.clone(), frames.len(), unix_now());
                self.toasts.clear_run_results();
                self.recent_checked_at = f64::NEG_INFINITY;
                self.notify(ToastKind::Success, format!("Loaded {} frames from {}", frames.len(), dir.display()));
                if self.output_dir.is_none() || self.output_dir_is_auto {
                    self.output_dir = Some(dir.join("stacked_out"));
                    self.output_dir_is_auto = true;
                }
                // Auto-load sky_mask.png if present in the input folder (e.g. from demo generator)
                let auto_mask = dir.join("sky_mask.png");
                if keep_mask {
                    // Rescan: the mask being edited (and its undo history) stays.
                } else if auto_mask.exists() {
                    match SkyMask::load_png(&auto_mask) {
                        Ok(m) => {
                            self.sky_mask = Some(m);
                            self.mask_tex_dirty = true;
                            self.mask_untouched = false;
                        }
                        Err(e) => {
                            self.sky_mask = None;
                            self.mask_untouched = true;
                            self.notify(ToastKind::Error, format!("Loaded {} frames, but failed loading sky_mask.png: {e}", frames.len()));
                        }
                    }
                } else {
                    self.sky_mask = None;
                    self.mask_tex = None;
                    self.mask_untouched = true;
                }
                if !keep_mask {
                    self.mask_undo_stack.clear();
                    self.mask_untouched_undo.clear();
                }
                self.frame_sizes_bytes = frames
                    .iter()
                    .map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                    .collect();
                self.frame_enabled = frames.iter().map(|p| !excluded_before.contains(p)).collect();
                self.frame_filter.clear();
                // Header-only read of one file: cheap enough for the UI thread.
                self.sequence_meta = frames.first().and_then(|p| read_frame_meta(p).ok());
                let new_folder = self.input_dir.as_ref() != Some(&dir);
                self.load_sidecar_for(&dir, new_folder);
                self.input_dir = Some(dir.clone());
                self.last_input_dir = Some(dir);
                self.input_frames = frames;
                self.current_frame_idx = current_before
                    .and_then(|c| self.input_frames.iter().position(|p| *p == c))
                    .unwrap_or(self.input_frames.len() / 2);
                self.stacked_preview = None;
                self.stacked_tex = None;
                self.preview_full_res = false;
                self.view_mode = PreviewViewMode::Original;
                self.preview_stars.clear();
                self.progress = None;
                self.queue_progress_frac = None;
                        self.zoom = 1.0;
                self.pan = egui::Vec2::ZERO;
                self.request_load_frame(self.current_frame_idx);
            }
            Ok(_) => {
                self.notify(ToastKind::Info, format!(
                    "No supported RAW/TIFF/PNG/JPEG images found in {}",
                    dir.display()
                ));
            }
            Err(e) => {
                self.notify(ToastKind::Error, format!("Error reading directory: {e}"));
            }
        }
    }

    pub(crate) fn request_load_frame(&mut self, idx: usize) {
        if idx >= self.input_frames.len() {
            return;
        }
        self.current_frame_idx = idx;
        self.sync_develop_to_frame();
        self.is_loading_frame = true;
        let session_id = self.session_id;
        let path = self.input_frames[idx].clone();
        let input_color = self.cfg.input_color;
        let (lock, cvar) = &*self.frame_loader_slot;
        if let Ok(mut guard) = lock.lock() {
            guard.pending = Some((session_id, idx, path, input_color, self.compute));
            cvar.notify_one();
        }
    }

    pub(crate) fn resolve_cached_masters(&self, input_color: InputColorSpace) -> CachedMasters {
        let dark_cached = if self.dark_frames.is_empty() {
            None
        } else if self.cached_dark_key.as_ref()
            == Some(&(self.dark_frames.clone(), input_color))
        {
            self.cached_master_dark.clone()
        } else {
            None
        };
        let flat_cached = if self.flat_frames.is_empty() {
            None
        } else if self.cached_flat_key.as_ref()
            == Some(&(self.flat_frames.clone(), input_color))
        {
            self.cached_master_flat.clone()
        } else {
            None
        };
        (
            dark_cached,
            flat_cached,
            self.dark_frames.clone(),
            self.flat_frames.clone(),
        )
    }

    pub(crate) fn build_missing_masters_and_notify(
        dark_cached: Option<Arc<MasterDark>>,
        flat_cached: Option<Arc<MasterFlat>>,
        darks: &[PathBuf],
        flats: &[PathBuf],
        input_color: InputColorSpace,
        tx: &mpsc::Sender<WorkerMsg>,
    ) -> tlstack_core::Result<BuiltMasters> {
        let mut built_any = false;
        let dark = match (dark_cached, darks.is_empty()) {
            (Some(d), false) => Some(d),
            (_, true) => None,
            (None, false) => {
                built_any = true;
                Some(Arc::new(build_master_dark_from_paths(darks, input_color)?))
            }
        };
        let flat = match (flat_cached, flats.is_empty()) {
            (Some(f), false) => Some(f),
            (_, true) => None,
            (None, false) => {
                built_any = true;
                Some(Arc::new(build_master_flat_from_paths(flats, input_color)?))
            }
        };
        if built_any {
            let _ = tx.send(WorkerMsg::MastersBuilt {
                dark_key: if dark.is_some() {
                    Some((darks.to_vec(), input_color))
                } else {
                    None
                },
                dark: dark.clone(),
                flat_key: if flat.is_some() {
                    Some((flats.to_vec(), input_color))
                } else {
                    None
                },
                flat: flat.clone(),
            });
        }
        Ok((dark, flat))
    }

    pub(crate) fn request_preview_stack(&mut self) {
        if self.input_frames.is_empty() || self.is_previewing || self.is_batch_running {
            return;
        }
        let enabled_pairs: Vec<(usize, PathBuf)> = self
            .input_frames
            .iter()
            .zip(self.frame_enabled.iter())
            .enumerate()
            .filter_map(|(i, (p, &en))| if en { Some((i, p.clone())) } else { None })
            .collect();
        if enabled_pairs.is_empty() {
            self.notify(ToastKind::Info, "No frames enabled. Enable frames in the Frames list first.");
            return;
        }
        let center_in_enabled = enabled_pairs
            .iter()
            .enumerate()
            .min_by_key(|(_, (orig_i, _))| orig_i.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
            .unwrap_or(0);
        let frames: Vec<PathBuf> = enabled_pairs.into_iter().map(|(_, p)| p).collect();

        self.is_previewing = true;
        self.notify(ToastKind::Info, format!(
            "Stacking preview window (N={}) around frame {}...",
            self.cfg.window_size,
            self.current_frame_idx + 1
        ));
        let session_id = self.session_id;
        let mask = self.sky_mask.clone();
        let cfg = self.build_effective_config();
        let (dark_cached, flat_cached, darks, flats) = self.resolve_cached_masters(cfg.input_color);
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (master_dark, master_flat) = cfg
                    .compute
                    .run_in_pool(|| {
                        Self::build_missing_masters_and_notify(
                            dark_cached,
                            flat_cached,
                            &darks,
                            &flats,
                            cfg.input_color,
                            &tx,
                        )
                    })
                    .map_err(|e| e.to_string())?;
                preview_single_window_with_masters(
                    &frames,
                    center_in_enabled,
                    mask.as_ref(),
                    master_dark.as_deref(),
                    master_flat.as_deref(),
                    &cfg,
                )
                .map_err(|e| e.to_string())
            })) {
                Ok(r) => r,
                Err(p) => Err(format!(
                    "Preview worker panicked: {}",
                    panic_payload_to_string(p)
                )),
            };
            let _ = tx.send(WorkerMsg::PreviewDone {
                session_id,
                result: res,
            });
        });
    }

    pub(crate) fn start_batch_stack(&mut self) {
        if self.input_frames.is_empty() || self.is_batch_running {
            return;
        }
        let frames = self.enabled_frames();
        if frames.is_empty() {
            self.notify(ToastKind::Info, "No frames enabled. Enable frames in the Frames list first.");
            return;
        }
        let needs_out = self.cfg.write_sequence
            || (self.enable_video && !PathBuf::from(&self.video_filename).is_absolute())
            || (self.enable_meteor_tiff && !PathBuf::from(&self.meteor_filename).is_absolute());
        let out_dir = match &self.output_dir {
            Some(d) => d.clone(),
            None if needs_out => {
                self.notify(ToastKind::Info, "Please select an output folder first.");
                return;
            }
            None => PathBuf::new(),
        };
        let cfg = self.build_effective_config_for_output(if out_dir.as_os_str().is_empty() {
            None
        } else {
            Some(out_dir.as_path())
        });

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_batch_running = true;
        self.progress = None;
        self.queue_progress_frac = None;
        self.toasts.clear_run_results();
        self.status_line = format!("Starting batch stacking ({} active frames)...", frames.len());

        let mask = self.sky_mask.clone();
        let (dark_cached, flat_cached, darks, flats) = self.resolve_cached_masters(cfg.input_color);
        let tx = self.tx.clone();
        let out_dir_done = out_dir.clone();

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (master_dark, master_flat) = cfg
                    .compute
                    .run_in_pool(|| {
                        Self::build_missing_masters_and_notify(
                            dark_cached,
                            flat_cached,
                            &darks,
                            &flats,
                            cfg.input_color,
                            &tx,
                        )
                    })
                    .map_err(|e| e.to_string())?;
                process_sequence_with_masters(
                    &frames,
                    &out_dir,
                    mask.as_ref(),
                    master_dark.as_deref(),
                    master_flat.as_deref(),
                    &cfg,
                    Some(cancel),
                    move |p| {
                        let _ = tx_prog.send(WorkerMsg::BatchProgress(p));
                    },
                )
                .map_err(|e| e.to_string())
            })) {
                Ok(r) => r,
                Err(p) => Err(format!(
                    "Batch worker panicked: {}",
                    panic_payload_to_string(p)
                )),
            };
            let _ = tx.send(WorkerMsg::BatchDone {
                output_dir: out_dir_done,
                result: res,
            });
        });
    }

    pub(crate) fn add_current_to_queue(&mut self) {
        let active_frames = self.enabled_frames();
        if active_frames.is_empty() {
            self.notify(ToastKind::Info, "Load and enable at least one frame before queueing.");
            return;
        }
        let Some(input_dir) = self.input_dir.clone() else {
            self.notify(ToastKind::Info, "No input folder selected.");
            return;
        };
        let output_dir = self
            .output_dir
            .clone()
            .unwrap_or_else(|| input_dir.join("stacked_out"));
        let cfg = self.build_effective_config_for_output(Some(&output_dir));
        if !cfg.write_sequence && cfg.video_export.is_none() && cfg.meteor_export.is_none() {
            self.notify(ToastKind::Info, "Enable image sequence, video export, or meteor TIFF export before queueing."
                    );
            return;
        }
        let label = input_dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Sequence")
            .to_string();
        let frame_count = active_frames.len();
        self.batch_queue.push(BatchJob {
            label: label.clone(),
            input_dir,
            input_frames: active_frames,
            output_dir,
            dark_frames: self.dark_frames.clone(),
            flat_frames: self.flat_frames.clone(),
            sky_mask: self.sky_mask.clone(),
            cfg,
        });
        self.notify(ToastKind::Info, format!(
            "Added '{}' ({} frames) to batch queue ({} queued).",
            label,
            frame_count,
            self.batch_queue.len()
        ));
    }

    pub(crate) fn add_folders_to_queue(&mut self, dirs: Vec<PathBuf>) {
        let preset = self.to_stack_preset();
        let mut added = 0usize;
        let mut skipped = 0usize;
        for dir in dirs {
            match discover_frames_in_dir(&dir) {
                Ok(frames) if !frames.is_empty() => {
                    let output_dir = dir.join("stacked_out");
                    let mut cfg = preset.to_stack_config(Some(&output_dir));
                    cfg.compute = self.compute;
                    // A folder with its own sidecar is developed with it; any other folder
                    // gets the adjustments shown now, without this sequence's keyframes.
                    match Sidecar::load_for_dir(&dir) {
                        Ok(Some(side)) => {
                            cfg.develop = side.develop;
                            cfg.keyframes = side.keyframes;
                            cfg.masks = side.masks;
                        }
                        Ok(None) => {}
                        Err(e) => self.notify(
                            ToastKind::Warning,
                            format!("Ignoring {SIDECAR_FILE_NAME} in {}: {e}", dir.display()),
                        ),
                    }
                    if !cfg.write_sequence
                        && cfg.video_export.is_none()
                        && cfg.meteor_export.is_none()
                    {
                        self.notify(ToastKind::Info, "Enable image sequence, video export, or meteor TIFF export before queueing."
                                );
                        return;
                    }
                    let auto_mask = dir.join("sky_mask.png");
                    let sky_mask = if auto_mask.exists() {
                        match SkyMask::load_png(&auto_mask) {
                            Ok(m) => Some(m),
                            Err(e) => {
                                self.notify(ToastKind::Error, format!(
                                    "Warning: failed loading {}: {e}",
                                    auto_mask.display()
                                ));
                                None
                            }
                        }
                    } else {
                        self.sky_mask.clone()
                    };
                    let label = dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Sequence")
                        .to_string();
                    self.batch_queue.push(BatchJob {
                        label,
                        input_dir: dir,
                        input_frames: frames,
                        output_dir,
                        dark_frames: self.dark_frames.clone(),
                        flat_frames: self.flat_frames.clone(),
                        sky_mask,
                        cfg,
                    });
                    added += 1;
                }
                _ => {
                    skipped += 1;
                }
            }
        }
        let msg = if skipped > 0 {
            format!(
                "Added {} folder(s) to queue (skipped {} empty/unreadable); total {}.",
                added,
                skipped,
                self.batch_queue.len()
            )
        } else {
            format!(
                "Added {} folder(s) to queue; total {}.",
                added,
                self.batch_queue.len()
            )
        };
        self.notify(ToastKind::Info, msg);
    }

    pub(crate) fn start_batch_queue(&mut self) {
        if self.batch_queue.is_empty() || self.is_batch_running || self.is_previewing {
            return;
        }
        let jobs = self.batch_queue.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_batch_running = true;
        self.progress = None;
        self.queue_progress_frac = Some(0.0);
        self.toasts.clear_run_results();
        self.status_line = format!("Starting batch queue ({} job(s))...", jobs.len());

        let seed_dark = self
            .cached_dark_key
            .clone()
            .zip(self.cached_master_dark.clone());
        let seed_flat = self
            .cached_flat_key
            .clone()
            .zip(self.cached_master_flat.clone());
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let t_all = Instant::now();
                let mut dark_cache: HashMap<(Vec<PathBuf>, InputColorSpace), Arc<MasterDark>> =
                    HashMap::new();
                let mut flat_cache: HashMap<(Vec<PathBuf>, InputColorSpace), Arc<MasterFlat>> =
                    HashMap::new();
                if let Some((k, v)) = seed_dark {
                    dark_cache.insert(k, v);
                }
                if let Some((k, v)) = seed_flat {
                    flat_cache.insert(k, v);
                }

                let job_count = jobs.len();
                let mut total_outputs = 0usize;
                let mut total_meteor_layers = 0usize;
                let mut total_failures = 0usize;
                let mut peak_rss: Option<f64> = None;

                for (job_idx, job) in jobs.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("Cancelled".to_string());
                    }
                    let dark_arc = if job.dark_frames.is_empty() {
                        None
                    } else {
                        let key = (job.dark_frames.clone(), job.cfg.input_color);
                        if let Some(d) = dark_cache.get(&key) {
                            Some(Arc::clone(d))
                        } else {
                            let built = Arc::new(
                                job.cfg
                                    .compute
                                    .run_in_pool(|| {
                                        build_master_dark_from_paths(&job.dark_frames, job.cfg.input_color)
                                    })
                                    .map_err(|e| format!("{}: {e}", job.label))?,
                            );
                            let _ = tx.send(WorkerMsg::MastersBuilt {
                                dark_key: Some(key.clone()),
                                dark: Some(Arc::clone(&built)),
                                flat_key: None,
                                flat: None,
                            });
                            dark_cache.insert(key, Arc::clone(&built));
                            Some(built)
                        }
                    };
                    let flat_arc = if job.flat_frames.is_empty() {
                        None
                    } else {
                        let key = (job.flat_frames.clone(), job.cfg.input_color);
                        if let Some(f) = flat_cache.get(&key) {
                            Some(Arc::clone(f))
                        } else {
                            let built = Arc::new(
                                job.cfg
                                    .compute
                                    .run_in_pool(|| {
                                        build_master_flat_from_paths(&job.flat_frames, job.cfg.input_color)
                                    })
                                    .map_err(|e| format!("{}: {e}", job.label))?,
                            );
                            let _ = tx.send(WorkerMsg::MastersBuilt {
                                dark_key: None,
                                dark: None,
                                flat_key: Some(key.clone()),
                                flat: Some(Arc::clone(&built)),
                            });
                            flat_cache.insert(key, Arc::clone(&built));
                            Some(built)
                        }
                    };

                    let tx_prog = tx.clone();
                    let label = job.label.clone();
                    let report = process_sequence_with_masters(
                        &job.input_frames,
                        &job.output_dir,
                        job.sky_mask.as_ref(),
                        dark_arc.as_deref(),
                        flat_arc.as_deref(),
                        &job.cfg,
                        Some(cancel.clone()),
                        move |p| {
                            let _ = tx_prog.send(WorkerMsg::QueueProgress {
                                job_idx,
                                job_count,
                                job_label: label.clone(),
                                update: p,
                            });
                        },
                    )
                    .map_err(|e| format!("Job '{}' ({}): {e}", job.label, job.input_dir.display()))?;

                    total_outputs += report.output_frames;
                    if let Some(mr) = &report.meteor_report {
                        total_meteor_layers += mr.layers_written;
                    }
                    total_failures += report.alignment_failures;
                    if let Some(pk) = report.peak_rss_mb {
                        peak_rss = Some(peak_rss.map_or(pk, |cur| cur.max(pk)));
                    }
                }

                Ok(QueueSummary {
                    jobs_completed: job_count,
                    total_output_frames: total_outputs,
                    total_meteor_layers,
                    elapsed_secs: t_all.elapsed().as_secs_f64(),
                    alignment_failures: total_failures,
                    peak_rss_mb: peak_rss.or_else(|| process_memory_mb().map(|m| m.peak_rss_mb)),
                })
            })) {
                Ok(r) => r,
                Err(p) => Err(format!(
                    "Batch queue worker panicked: {}",
                    panic_payload_to_string(p)
                )),
            };
            let _ = tx.send(WorkerMsg::QueueDone(res));
        });
    }

    pub(crate) fn start_generate_demo(&mut self, dir: PathBuf) {
        self.notify(ToastKind::Info, format!("Generating synthetic demo sequence in {}...", dir.display()));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (|| -> Result<PathBuf, String> {
                    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                    let syn = generate_synthetic_sequence(&SyntheticSceneConfig {
                        width: 960,
                        height: 600,
                        num_frames: 9,
                        rotation_per_frame_rad: 0.015,
                        radial_distortion_k1: -0.20,
                        noise_sigma: 0.032,
                        num_stars: 180,
                        satellite_frame: Some(4),
                        num_hot_pixels: 50,
                    });
                    for (i, img) in syn.frames.iter().enumerate() {
                        let p = dir.join(format!("night_demo_{:03}.tif", i + 1));
                        save_image(img, &p, OutputFormat::Tiff16, OutputGamma::Srgb, 0.0)
                            .map_err(|e| e.to_string())?;
                    }
                    syn.ground_truth_mask
                        .save_png(&dir.join("sky_mask.png"))
                        .map_err(|e| e.to_string())?;
                    Ok(dir)
                })()
            })) {
                Ok(r) => r,
                Err(p) => Err(format!(
                    "Demo generator panicked: {}",
                    panic_payload_to_string(p)
                )),
            };
            let _ = tx.send(WorkerMsg::DemoGenerated(res));
        });
    }

    pub(crate) fn ensure_mask_initialized(&mut self) {
        if self.sky_mask.is_none() {
            if let Some(img) = &self.current_image {
                let scale = ((img.width.max(img.height) as f32) / 960.0).max(1.0);
                let mw = ((img.width as f32) / scale).round().max(64.0) as u32;
                let mh = ((img.height as f32) / scale).round().max(64.0) as u32;
                self.sky_mask = Some(SkyMask::full_sky(mw, mh));
                self.mask_tex_dirty = true;
            }
        }
    }

    /// Schedule a debounced (~180 ms) proxy preview refresh when `Auto` is enabled,
    /// or mark a pending refresh waiting for manual `Refresh` when `Auto` is off.
    pub(crate) fn schedule_preview_refresh(&mut self) {
        self.preview_full_res = false;
        self.pending_preview_since = Some(self.now);
    }

    /// Force an immediate full-resolution preview refresh with all active settings
    /// (never inserted into `StageCache`).
    pub(crate) fn refresh_preview_now(&mut self) {
        self.preview_full_res = true;
        self.pending_preview_since = None;
        self.textures_dirty = true;
        self.mask_tex_dirty = true;
    }

    fn resolve_loaded_watermark(&mut self) -> Option<Arc<LoadedWatermark>> {
        if !self.cfg.watermark.is_active() {
            return None;
        }
        let path = self.cfg.watermark.image_path.as_ref()?.clone();
        if self.watermark_cache_path.as_ref() == Some(&path) {
            return self.watermark_cache_img.clone();
        }
        self.watermark_cache_path = Some(path.clone());
        match LoadedWatermark::load_from_path(&path) {
            Ok(loaded) => {
                let arc = Arc::new(loaded);
                self.watermark_cache_img = Some(Arc::clone(&arc));
                Some(arc)
            }
            Err(e) => {
                self.watermark_cache_img = None;
                self.notify(ToastKind::Warning, format!("Watermark load failed: {e}"));
                None
            }
        }
    }

    /// Oriented proxy of the frame currently held in `current_image` (cached per image generation).
    #[cfg(test)]
    pub(crate) fn current_oriented_proxy(&mut self) -> Option<Arc<LinearImage>> {
        let img = self.current_image.as_ref()?;
        Some(oriented_proxy(
            &mut self.stage_cache,
            StageId::DecodedProxy,
            self.current_image_gen,
            self.compute.effective_proxy_max_dim(),
            self.cfg.orientation,
            img,
        ))
    }

    /// Oriented proxy of the stacked preview currently held in `stacked_preview`.
    #[cfg(test)]
    pub(crate) fn stacked_oriented_proxy(&mut self) -> Option<Arc<LinearImage>> {
        let stk = self.stacked_preview.clone()?;
        let max_dim = self.compute.effective_proxy_max_dim();
        Some(self.stacked_proxy_with_astro(&stk, max_dim))
    }

    /// The sky mask the astro stage sees (none in all-sky mode), as in the export.
    fn astro_mask(&self) -> Option<&SkyMask> {
        self.sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky)
    }

    /// Oriented proxy of the stacked frame `stk`, with the astro stage applied when it is on.
    fn stacked_proxy_with_astro(&mut self, stk: &LinearImage, max_dim: u32) -> Arc<LinearImage> {
        if !self.cfg.astro.is_active() {
            return oriented_proxy(
                &mut self.stage_cache,
                StageId::StackedProxy,
                self.stacked_preview_gen,
                max_dim,
                self.cfg.orientation,
                stk,
            );
        }
        // Hashing a full-resolution mask is too slow to repeat on every slider step.
        if self.mask_tex_dirty {
            self.astro_mask_key = None;
        }
        let mask = self
            .sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky);
        let mask_key = mask.map(|m| {
            *self.astro_mask_key.get_or_insert_with(|| {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (m.width, m.height).hash(&mut h);
                for a in &m.alpha {
                    h.write_u32(a.to_bits());
                }
                h.finish()
            })
        });
        astro_oriented_proxy(
            &mut self.stage_cache,
            self.stacked_preview_gen,
            max_dim,
            self.cfg.orientation,
            stk,
            (&self.cfg.astro, mask, mask_key),
            &self.compute,
        )
    }

    /// `img` with the develop stage applied, or `None` when the stage is off or neutral.
    ///
    /// `base_slot` names a cache slot and a key identifying `img`: the blurred planes the
    /// local tools need are built once per image and reused while sliders are dragged. The
    /// develop stage commutes with rotation and mirroring, so it can run on the oriented
    /// proxy and still match the export (which develops before orienting).
    fn developed(
        &mut self,
        img: &LinearImage,
        base_slot: Option<(usize, u64)>,
        orientation: Orientation,
    ) -> Option<LinearImage> {
        let (develop_on, masks_on) = (self.cfg.develop.is_active(), self.cfg.masks.is_active());
        if !develop_on && !masks_on {
            return None;
        }
        let mut out = img.clone();
        // Full-res Refresh (`base_slot.is_none()`) uses the fused GPU Develop+Masks backend
        // (with safe CPU fallback & warning Toast on error). Interactive Proxy drags
        // (`base_slot.is_some()`, <= 1600 px) always keep the cached CPU `DetailBase` path
        // so slider drags stay ~10-20 ms even when `ComputeMode::Gpu` is selected.
        if base_slot.is_none() {
            let develop = if develop_on {
                self.cfg.develop.clone()
            } else {
                DevelopConfig::default()
            };
            let planes_opt = if masks_on {
                let (sw, sh) = if orientation.rotation_quarter_turns % 2 == 1 {
                    (img.height, img.width)
                } else {
                    (img.width, img.height)
                };
                Some(self.layer_planes_for(sw, sh, base_slot.is_some()))
            } else {
                None
            };
            let stack = self.cfg.masks.clone();
            let mode = self.compute.compute_mode;
            let info = self.compute.run_in_pool(|| {
                let mask_arg = planes_opt
                    .as_deref()
                    .map(|p| (&stack, p, orientation));
                apply_develop_and_masks_with_compute(&mut out, &develop, None, mask_arg, mode)
            });
            if let Some(warn) = info.fallback_warning {
                self.notify(ToastKind::Warning, warn);
            }
            return Some(out);
        }

        let develop = develop_on.then(|| self.cfg.develop.clone());
        let base = match (&develop, base_slot) {
            (Some(dev), Some((slot, key))) if dev.needs_detail() => {
                let hit = self.develop_bases[slot]
                    .as_ref()
                    .filter(|(k, b)| *k == key && b.matches(img))
                    .map(|(_, b)| Arc::clone(b));
                Some(hit.unwrap_or_else(|| {
                    let built = Arc::new(self.compute.run_in_pool(|| DetailBase::build(img, DetailNeeds::ALL)));
                    self.develop_bases[slot] = Some((key, Arc::clone(&built)));
                    built
                }))
            }
            _ => None,
        };
        let planes = if masks_on {
            // Layers are defined on the sensor frame: `img` may already be turned.
            let (sw, sh) = if orientation.rotation_quarter_turns % 2 == 1 {
                (img.height, img.width)
            } else {
                (img.width, img.height)
            };
            Some(self.layer_planes_for(sw, sh, base_slot.is_some()))
        } else {
            None
        };
        let stack = masks_on.then(|| self.cfg.masks.clone());
        self.compute.run_in_pool(|| {
            if let Some(dev) = &develop {
                apply_develop(&mut out, dev, base.as_deref());
            }
            if let (Some(p), Some(s)) = (&planes, &stack) {
                p.apply(&mut out, s, orientation);
            }
        });
        Some(out)
    }

    /// The sky mask as mask layers see it: `None` (all sky) in All-Sky mode.
    pub(crate) fn layer_sky_mask(&self) -> Option<&SkyMask> {
        self.astro_mask()
    }

    /// Content hash of the sky mask in effect, cached until the mask is edited.
    pub(crate) fn sky_mask_key(&mut self) -> Option<u64> {
        if self.mask_tex_dirty {
            self.astro_mask_key = None;
        }
        let mask = self
            .sky_mask
            .as_ref()
            .filter(|_| self.cfg.stack.ground_mode != GroundMode::AllSky)?;
        Some(*self.astro_mask_key.get_or_insert_with(|| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (mask.width, mask.height).hash(&mut h);
            for a in &mask.alpha {
                h.write_u32(a.to_bits());
            }
            h.finish()
        }))
    }

    /// Alpha planes of the mask layers for a `w` x `h` sensor frame. They depend on where
    /// the layers are, not on what they do, so slider drags reuse them; `keep` stores the
    /// result (proxy previews) or leaves the cache alone (full-resolution Refresh).
    fn layer_planes_for(&mut self, w: u32, h: u32, keep: bool) -> Arc<MaskPlanes> {
        let uses_sky = self
            .cfg
            .masks
            .layers
            .iter()
            .any(|l| l.enabled && matches!(l.shape, MaskShape::Sky | MaskShape::Foreground));
        let sky_key = if uses_sky { self.sky_mask_key() } else { None };
        let key = hash_stage_key(&(self.cfg.masks.geometry_key(), w, h, uses_sky, sky_key));
        if let Some((k, planes)) = &self.layer_planes {
            if *k == key && planes.matches(&self.cfg.masks, w, h) {
                return Arc::clone(planes);
            }
        }
        let sky = if uses_sky { self.layer_sky_mask() } else { None };
        let built = Arc::new(
            self.compute
                .run_in_pool(|| MaskPlanes::build(&self.cfg.masks, w, h, sky)),
        );
        if keep {
            self.layer_planes = Some((key, Arc::clone(&built)));
        }
        built
    }

    /// File name of the frame under the scrubber, as keyframes address it.
    pub(crate) fn current_frame_key(&self) -> Option<String> {
        self.input_frames.get(self.current_frame_idx).map(|p| frame_key(p))
    }

    /// With keyframes present, load the values interpolated for the current frame into the
    /// sliders, so what is shown is what that frame gets on export.
    pub(crate) fn sync_develop_to_frame(&mut self) {
        if self.cfg.keyframes.keyframes.is_empty() {
            return;
        }
        let (resolved, enabled) = self.keyframes_as_exported();
        if resolved.is_empty() {
            return;
        }
        // An excluded frame is not exported; show what its nearest exported neighbour gets.
        let Some(pos) = enabled
            .iter()
            .enumerate()
            .min_by_key(|(_, orig)| orig.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
        else {
            return;
        };
        let next = resolved.develop_for(&self.cfg.develop, pos);
        if next != self.cfg.develop {
            self.cfg.develop = next;
            self.textures_dirty = true;
        }
    }

    /// Keyframes resolved exactly as a run resolves them: against the enabled frames only,
    /// so excluding frames between two keyframes changes preview and export alike. Returns
    /// the resolved keyframes and the original index of every enabled frame.
    fn keyframes_as_exported(&self) -> (tlstack_core::ResolvedKeyframes, Vec<usize>) {
        let enabled: Vec<usize> = (0..self.input_frames.len())
            .filter(|i| self.frame_enabled.get(*i).copied().unwrap_or(true))
            .collect();
        let frames: Vec<PathBuf> = enabled.iter().map(|i| self.input_frames[*i].clone()).collect();
        (self.cfg.keyframes.resolve(&frames), enabled)
    }

    /// Original frame indices that carry a keyframe the export will use (scrubber markers).
    pub(crate) fn keyframe_frame_indices(&self) -> Vec<usize> {
        if self.cfg.keyframes.keyframes.is_empty() {
            return Vec::new();
        }
        let (resolved, enabled) = self.keyframes_as_exported();
        resolved.indices().into_iter().filter_map(|i| enabled.get(i).copied()).collect()
    }

    /// `Reset all`: neutral adjustments and curves. Keyframes are kept and not touched, so
    /// the values they control are re-read from them.
    pub(crate) fn reset_develop(&mut self) {
        self.cfg.develop.reset();
        self.sync_develop_to_frame();
        self.preview_full_res = false;
        self.textures_dirty = true;
    }

    /// Pin the keyframed values of the current settings on the current frame.
    pub(crate) fn set_keyframe_here(&mut self) {
        if let Some(name) = self.current_frame_key() {
            let key = Keyframe::capture(&name, &self.cfg.develop);
            self.cfg.keyframes.set(key);
        }
    }

    /// Called after the card changed `cfg.develop` (`before` is the previous value).
    pub(crate) fn on_develop_edited(&mut self, before: &DevelopConfig) {
        // Cheap enough to redraw at once instead of waiting for the debounce.
        self.preview_full_res = false;
        self.textures_dirty = true;
        let d = &self.cfg.develop;
        let keyed_changed = d.exposure != before.exposure
            || d.temperature != before.temperature
            || d.tint != before.tint
            || d.curves.rgb != before.curves.rgb;
        if keyed_changed && !self.cfg.keyframes.keyframes.is_empty() {
            self.set_keyframe_here();
        }
    }

    fn current_sidecar(&self) -> Sidecar {
        Sidecar {
            develop: self.cfg.develop.clone(),
            keyframes: self.cfg.keyframes.clone(),
            masks: self.cfg.masks.clone(),
        }
    }

    /// True when adjustments or keyframes differ from what the sidecar holds. Values that
    /// only follow the scrubber between keyframes do not count as a change.
    pub(crate) fn sidecar_is_unsaved(&self) -> bool {
        let mut now = self.current_sidecar();
        let mut saved = self.sidecar_baseline.clone();
        if !now.keyframes.keyframes.is_empty() {
            for d in [&mut now.develop, &mut saved.develop] {
                d.exposure = 0.0;
                d.temperature = 0.0;
                d.tint = 0.0;
                d.curves.rgb = CurvePoints::default();
            }
        }
        now != saved
    }

    /// Load `sequence.tlstack.xml` from `dir` if it exists. A sidecar wins over whatever is
    /// set at the moment; without one, a newly opened folder starts with no keyframes.
    pub(crate) fn load_sidecar_for(&mut self, dir: &Path, new_folder: bool) {
        match Sidecar::load_for_dir(dir) {
            Ok(Some(side)) => {
                if new_folder || side != self.sidecar_baseline {
                    self.cfg.develop = side.develop.clone();
                    self.cfg.keyframes = side.keyframes.clone();
                    self.cfg.masks = side.masks.clone();
                    self.reset_layer_session();
                    self.notify(
                        ToastKind::Info,
                        format!(
                            "Loaded adjustments from {SIDECAR_FILE_NAME} ({} keyframes, {} mask layers)",
                            side.keyframes.keyframes.len(),
                            side.masks.layers.len()
                        ),
                    );
                }
                self.sidecar_baseline = side;
            }
            Ok(None) => {
                if new_folder {
                    // Keyframes and mask layers belong to the sequence that was open before.
                    self.cfg.keyframes.keyframes.clear();
                    self.cfg.masks.layers.clear();
                    self.reset_layer_session();
                    self.sidecar_baseline = self.current_sidecar();
                }
            }
            Err(e) => {
                if new_folder {
                    // Never carry another sequence's keyframes or layers over an unreadable sidecar.
                    self.cfg.keyframes.keyframes.clear();
                    self.cfg.masks.layers.clear();
                    self.reset_layer_session();
                    self.sidecar_baseline = self.current_sidecar();
                }
                self.notify(
                    ToastKind::Warning,
                    format!("Could not read {SIDECAR_FILE_NAME}: {e}. Saving the sidecar will replace it."),
                );
            }
        }
        self.develop_bases = [None, None];
        self.textures_dirty = true;
    }

    /// Write the adjustments and keyframes next to the photos (never into them).
    pub(crate) fn save_sidecar(&mut self) {
        let Some(dir) = self.input_dir.clone() else {
            return;
        };
        let side = self.current_sidecar();
        match side.save_for_dir(&dir) {
            Ok(path) => {
                self.sidecar_baseline = side;
                self.notify(ToastKind::Success, format!("Saved {}", path.display()));
            }
            Err(e) => self.notify(ToastKind::Error, format!("Could not save the sidecar: {e}")),
        }
    }

    /// Import Lightroom / Camera Raw `.xmp` sidecars found next to the frames (read only).
    pub(crate) fn import_xmp(&mut self) {
        match import_xmp_sequence(&self.input_frames, &self.cfg.develop) {
            Ok(Some(import)) => {
                self.cfg.develop = import.develop;
                let keys = import.keyframes.len();
                if keys > 0 {
                    self.cfg.keyframes.keyframes = import.keyframes;
                }
                self.sync_develop_to_frame();
                self.textures_dirty = true;
                self.notify(
                    ToastKind::Success,
                    format!(
                        "Imported {} .xmp file(s), {keys} keyframe(s). White balance is an approximation: check it by eye.",
                        import.files_read
                    ),
                );
            }
            Ok(None) => self.notify(
                ToastKind::Info,
                "No .xmp files with white balance, exposure or tone curve next to these photos",
            ),
            Err(e) => self.notify(ToastKind::Error, format!("XMP import failed: {e}")),
        }
    }

    /// RGB8 preview of the stacked frame. Stage order matches the export:
    /// stack -> astro -> develop -> orientation -> watermark, on the Proxy or (Refresh) at
    /// full resolution.
    pub(crate) fn build_stacked_preview_rgb(
        &mut self,
        source: &LinearImage,
        max_tex_side: u32,
        wm_loaded: Option<&LoadedWatermark>,
    ) -> (u32, u32, Vec<u8>) {
        if !self.cfg.astro.is_active() {
            return self.build_preview_rgb(
                StageId::StackedProxy,
                self.stacked_preview_gen,
                source,
                max_tex_side,
                wm_loaded,
            );
        }
        let wm_cfg = self.cfg.watermark.clone();
        let (w, h, mut rgb) = if self.preview_full_res {
            // Full-resolution Refresh: nothing full-size enters the StageCache.
            let mut img = source.clone();
            let astro = self.cfg.astro;
            let mask = self.astro_mask();
            self.compute
                .run_in_pool(|| apply_astro(&mut img, mask, &astro, &mut AstroState::default()));
            if let Some(dev) = self.developed(&img, None, Orientation::IDENTITY) {
                img = dev;
            }
            if !self.cfg.orientation.is_identity() {
                img = self.cfg.orientation.apply_to_image(&img);
            }
            img.to_srgb_u8_preview(max_tex_side.max(64), self.preview_exposure)
        } else {
            let max_dim = self.compute.effective_proxy_max_dim().min(max_tex_side.max(64));
            let proxy = self.stacked_proxy_with_astro(source, max_dim);
            let key = hash_stage_key(&(
                StageId::AstroProxy,
                self.stacked_preview_gen,
                max_dim,
                self.cfg.orientation,
                self.cfg.astro.cache_key(),
                self.astro_mask_key,
            ));
            match self.developed(&proxy, Some((1, key)), self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(max_dim, self.preview_exposure),
                None => proxy.to_srgb_u8_preview(max_dim, self.preview_exposure),
            }
        };
        if let Some(wm) = wm_loaded {
            composite_watermark_u8_rgb(&mut rgb, w, h, wm, &wm_cfg, OutputGamma::Srgb);
        }
        (w, h, rgb)
    }

    /// Render an RGB8 preview buffer for `source` using either the full-resolution Refresh path
    /// (clamped only to `max_tex_side`, bypassing `StageCache`) or the Proxy `StageCache` path.
    pub(crate) fn build_preview_rgb(
        &mut self,
        stage: StageId,
        image_gen: u64,
        source: &LinearImage,
        max_tex_side: u32,
        wm_loaded: Option<&LoadedWatermark>,
    ) -> (u32, u32, Vec<u8>) {
        let wm_cfg = self.cfg.watermark.clone();
        let (w, h, mut rgb) = if self.preview_full_res {
            // Full-resolution Refresh: bypass StageCache completely so full-res frames never enter cache.
            let oriented_owned = if self.cfg.orientation.is_identity() {
                None
            } else {
                Some(self.cfg.orientation.apply_to_image(source))
            };
            let target = oriented_owned.as_ref().unwrap_or(source);
            let cap = max_tex_side.max(64);
            match self.developed(target, None, self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(cap, self.preview_exposure),
                None => target.to_srgb_u8_preview(cap, self.preview_exposure),
            }
        } else {
            let max_dim = self.compute.effective_proxy_max_dim().min(max_tex_side.max(64));
            let proxy = oriented_proxy(
                &mut self.stage_cache,
                stage,
                image_gen,
                max_dim,
                self.cfg.orientation,
                source,
            );
            let key = hash_stage_key(&(stage, image_gen, max_dim, self.cfg.orientation));
            // One slot per pane, so the two previews do not evict each other's planes.
            let slot = usize::from(stage == StageId::StackedProxy);
            match self.developed(&proxy, Some((slot, key)), self.cfg.orientation) {
                Some(img) => img.to_srgb_u8_preview(max_dim, self.preview_exposure),
                None => proxy.to_srgb_u8_preview(max_dim, self.preview_exposure),
            }
        };
        if let Some(wm) = wm_loaded {
            composite_watermark_u8_rgb(&mut rgb, w, h, wm, &wm_cfg, OutputGamma::Srgb);
        }
        (w, h, rgb)
    }

    pub(crate) fn rebuild_textures_if_needed(&mut self, ctx: &egui::Context) {
        let stacked_redrawn = self.textures_dirty;
        if self.textures_dirty {
            self.textures_dirty = false;
            let max_tex_side = (ctx.input(|i| i.max_texture_side) as u32).clamp(600, 16384);
            let wm_loaded = self.resolve_loaded_watermark();

            if let Some(img) = self.current_image.clone() {
                let (w, h, rgb) = self.build_preview_rgb(
                    StageId::DecodedProxy,
                    self.current_image_gen,
                    &img,
                    max_tex_side,
                    wm_loaded.as_deref(),
                );
                let color_img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.orig_tex = Some(ctx.load_texture(
                    "orig_frame",
                    color_img,
                    egui::TextureOptions::LINEAR,
                ));
            }
            if let Some(stk) = self.stacked_preview.clone() {
                let (w, h, rgb) = self.build_stacked_preview_rgb(&stk, max_tex_side, wm_loaded.as_deref());
                let color_img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.stacked_tex = Some(ctx.load_texture(
                    "stacked_frame",
                    color_img,
                    egui::TextureOptions::LINEAR,
                ));
            } else {
                self.stacked_tex = None;
            }
        }

        if self.mask_tex_dirty {
            self.mask_tex_dirty = false;
            self.astro_mask_key = None;
            // The astro stage only works on the sky, so an edited mask changes the stacked
            // preview too: redraw it (debounced, so a brush stroke stays smooth).
            let layers_follow_sky = self.cfg.masks.is_active()
                && self.cfg.masks.layers.iter().any(|l| {
                    l.is_active() && matches!(l.shape, MaskShape::Sky | MaskShape::Foreground)
                });
            if (self.cfg.astro.is_active() && self.stacked_preview.is_some() && !stacked_redrawn) || layers_follow_sky {
                self.schedule_preview_refresh();
            }
            if let Some(mask) = &self.sky_mask {
                let mut rgba = vec![0u8; (mask.width as usize) * (mask.height as usize) * 4];
                for (i, &a) in mask.alpha.iter().enumerate() {
                    let base = i * 4;
                    if a > 0.02 {
                        // Soft cyan highlight for Sky region
                        rgba[base] = 56;
                        rgba[base + 1] = 189;
                        rgba[base + 2] = 248;
                        rgba[base + 3] = (a.clamp(0.0, 1.0) * 85.0) as u8;
                    }
                }
                let (oriented_rgba, ow, oh) =
                    self.cfg.orientation.apply_to_rgba8(&rgba, mask.width, mask.height);
                let ci = egui::ColorImage::from_rgba_unmultiplied(
                    [ow as usize, oh as usize],
                    &oriented_rgba,
                );
                self.mask_tex = Some(ctx.load_texture(
                    "sky_mask",
                    ci,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

}

/// Downsampled + oriented proxy of `source`, served from `cache` when possible.
///
/// `image_gen` identifies the pixels in `source` (it changes whenever the owning slot is
/// reassigned), so a cached proxy is never returned for a different image. Borrows `source`
/// instead of cloning it: a 24 MP frame is ~144 MB.
fn oriented_proxy(
    cache: &mut StageCache,
    stage: StageId,
    image_gen: u64,
    max_dim: u32,
    orient: Orientation,
    source: &LinearImage,
) -> Arc<LinearImage> {
    let base_key = hash_stage_key(&(stage, image_gen, max_dim));
    if orient.is_identity() {
        if let Some(hit) = cache.get(stage, base_key) {
            return hit;
        }
        let ds = Arc::new(downsample_proxy(source, max_dim));
        cache.insert(stage, base_key, Arc::clone(&ds));
        return ds;
    }
    let orient_key = hash_stage_key(&(stage, image_gen, max_dim, orient));
    if let Some(hit) = cache.get(StageId::OrientedProxy, orient_key) {
        return hit;
    }
    let base_proxy = if let Some(hit) = cache.get(stage, base_key) {
        hit
    } else {
        let ds = Arc::new(downsample_proxy(source, max_dim));
        cache.insert(stage, base_key, Arc::clone(&ds));
        ds
    };
    let oriented = Arc::new(orient.apply_to_image(&base_proxy));
    cache.insert(StageId::OrientedProxy, orient_key, Arc::clone(&oriented));
    oriented
}

/// Stacked proxy with the astro stage applied, then oriented.
///
/// Stage order matches the export: stack -> astro -> orientation. The astro result is cached
/// on the settings and the sky mask, so turning the image or changing the watermark reuses it
/// and only an astro control (or the mask) recomputes it.
fn astro_oriented_proxy(
    cache: &mut StageCache,
    image_gen: u64,
    max_dim: u32,
    orient: Orientation,
    source: &LinearImage,
    (astro, mask, mask_key): (&AstroConfig, Option<&SkyMask>, Option<u64>),
    compute: &ComputeSettings,
) -> Arc<LinearImage> {
    let astro_key = hash_stage_key(&(StageId::AstroProxy, image_gen, max_dim, astro.cache_key(), mask_key));
    let oriented_key = hash_stage_key(&(astro_key, orient));
    if !orient.is_identity() {
        if let Some(hit) = cache.get(StageId::OrientedProxy, oriented_key) {
            return hit;
        }
    }
    let processed = if let Some(hit) = cache.get(StageId::AstroProxy, astro_key) {
        hit
    } else {
        let base = oriented_proxy(
            cache,
            StageId::StackedProxy,
            image_gen,
            max_dim,
            Orientation::IDENTITY,
            source,
        );
        let mut img = (*base).clone();
        compute.run_in_pool(|| apply_astro(&mut img, mask, astro, &mut AstroState::default()));
        let img = Arc::new(img);
        cache.insert(StageId::AstroProxy, astro_key, Arc::clone(&img));
        img
    };
    if orient.is_identity() {
        return processed;
    }
    let oriented = Arc::new(orient.apply_to_image(&processed));
    cache.insert(StageId::OrientedProxy, oriented_key, Arc::clone(&oriented));
    oriented
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_image(value: u16) -> LinearImage {
        let mut img = LinearImage::new_zeroed(8, 4);
        img.data.fill(value);
        img
    }

    #[test]
    fn proxy_cache_never_serves_a_previous_frame() {
        let mut app = TlStackApp::new_for_test();
        app.input_frames = vec![PathBuf::from("a.tif"), PathBuf::from("b.tif")];
        app.current_frame_idx = 0;
        app.tx.send(WorkerMsg::FrameLoaded { session_id: app.session_id, index: 0, image: flat_image(100) }).unwrap();
        app.poll_messages(&egui::Context::default());
        assert_eq!(app.current_oriented_proxy().unwrap().data[0], 100);

        // The user moves to frame 1; a refresh fires while frame 0 is still on screen.
        app.current_frame_idx = 1;
        assert_eq!(app.current_oriented_proxy().unwrap().data[0], 100);
        // Frame 1 arrives: the proxy must show it, not the entry cached during the load.
        app.tx.send(WorkerMsg::FrameLoaded { session_id: app.session_id, index: 1, image: flat_image(200) }).unwrap();
        app.poll_messages(&egui::Context::default());
        assert_eq!(app.current_oriented_proxy().unwrap().data[0], 200);
    }

    #[test]
    fn proxy_cache_follows_a_rerun_preview_and_hits_on_orientation_change() {
        let mut app = TlStackApp::new_for_test();
        let preview = |v: u16| WorkerMsg::PreviewDone {
            session_id: 1,
            result: Ok(tlstack_core::pipeline::PreviewResult {
                reference_image: flat_image(v),
                stacked_image: flat_image(v + 1),
                reference_stars: Vec::new(),
                avg_inliers: 0,
                avg_rms_px: 0.0,
                alignment_failures: 0,
                elapsed_secs: 0.0,
                passthrough: false,
                compute_backend_used: "CPU".to_string(),
                gpu_fallback_warning: None,
            }),
        };
        app.tx.send(preview(10)).unwrap();
        app.poll_messages(&egui::Context::default());
        assert_eq!(app.current_oriented_proxy().unwrap().data[0], 10);
        assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 11);

        // Same frame, same dimensions, different pixels: both sides must update.
        app.tx.send(preview(50)).unwrap();
        app.poll_messages(&egui::Context::default());
        assert_eq!(app.current_oriented_proxy().unwrap().data[0], 50);
        assert_eq!(app.stacked_oriented_proxy().unwrap().data[0], 51);

        // Rotating reuses the cached downsample (upstream is not recomputed)...
        let before = app.stage_cache.stats();
        app.cfg.orientation.rotate_cw();
        let rotated = app.stacked_oriented_proxy().unwrap();
        assert_eq!((rotated.width, rotated.height), (4, 8));
        let after = app.stage_cache.stats();
        assert_eq!(after.hits, before.hits + 1);
        // ...and asking again is a pure hit on the oriented entry.
        app.stacked_oriented_proxy().unwrap();
        assert_eq!(app.stage_cache.stats().hits, after.hits + 1);
        assert_eq!(app.stage_cache.stats().misses, after.misses);
    }

    /// A star field the astro stage has something to do with.
    /// Whether interactive-speed budgets are asserted. They are release-build figures for a
    /// developer machine: unoptimised builds are several times slower, and shared CI
    /// runners (which set `CI`) are too uneven, so there the times are only printed.
    fn timing_budgets_enforced() -> bool {
        !cfg!(debug_assertions) && std::env::var_os("CI").is_none()
    }

    fn starry_image() -> LinearImage {
        let (w, h) = (320u32, 240u32);
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                let mut v = 0.05f32;
                for gy in 0..5u32 {
                    for gx in 0..7u32 {
                        let (cx, cy) = (30.0 + gx as f32 * 43.0, 30.0 + gy as f32 * 45.0);
                        let d2 = (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2);
                        v += 0.3 * (-d2 / (2.0 * 1.6 * 1.6)).exp();
                    }
                }
                img.set_rgb_f32(x, y, [v, v * 0.8, v * 0.6]);
            }
        }
        img
    }

    #[test]
    fn astro_stage_shows_in_the_stacked_proxy_and_is_cached_across_orientation() {
        let mut app = TlStackApp::new_for_test();
        app.stacked_preview = Some(starry_image());
        app.stacked_preview_gen = 1;
        let plain = app.stacked_oriented_proxy().unwrap();

        app.cfg.astro.star_reduction_enabled = true;
        app.cfg.astro.star_reduction_strength = 1.0;
        let reduced = app.stacked_oriented_proxy().unwrap();
        assert!(reduced.data != plain.data, "astro settings must change the preview");

        // Same settings again: served from the cache, bit-identical.
        let hits = app.stage_cache.stats().hits;
        let again = app.stacked_oriented_proxy().unwrap();
        assert!(Arc::ptr_eq(&reduced, &again));
        assert_eq!(app.stage_cache.stats().hits, hits + 1);

        // Turning the image reuses the astro result instead of recomputing it.
        app.cfg.orientation.rotate_cw();
        let turned = app.stacked_oriented_proxy().unwrap();
        assert_eq!((turned.width, turned.height), (reduced.height, reduced.width));
        assert!(turned.data == app.cfg.orientation.apply_to_image(&reduced).data);

        // A different setting is a different image; switching everything off restores the plain proxy.
        app.cfg.orientation = Orientation::IDENTITY;
        app.cfg.astro.star_reduction_strength = 0.3;
        let lighter = app.stacked_oriented_proxy().unwrap();
        assert!(lighter.data != reduced.data);

        // The texture path uses the same image, on the Proxy and on a full-resolution Refresh.
        app.preview_exposure = 0.0;
        let shown = app.build_stacked_preview_rgb(&starry_image(), 4096, None);
        assert!(shown.2 == lighter.to_srgb_u8_preview(4096, 0.0).2);
        app.preview_full_res = true;
        assert!(app.build_stacked_preview_rgb(&starry_image(), 4096, None).2 == shown.2);
        app.preview_full_res = false;
        app.cfg.astro.star_reduction_enabled = false;
        assert!(app.stacked_oriented_proxy().unwrap().data == plain.data);

        // The sky mask is part of the key: masking the stars out leaves them untouched.
        app.cfg.astro.star_reduction_enabled = true;
        app.sky_mask = Some(SkyMask::empty(320, 240));
        app.mask_tex_dirty = true;
        assert!(app.stacked_oriented_proxy().unwrap().data == plain.data);
    }

    /// 1600 px proxy with a gradient and some structure, like a real preview frame.
    fn proxy_sized_image() -> LinearImage {
        let (w, h) = (1600u32, 1067u32);
        let mut img = LinearImage::new_zeroed(w, h);
        for (i, px) in img.data.chunks_mut(3).enumerate() {
            let (x, y) = ((i as u32 % w) as f32, (i as u32 / w) as f32);
            let v = 0.02 + 0.6 * (x / w as f32) * (y / h as f32) + 0.02 * ((x * 0.37).sin() * (y * 0.29).cos());
            let v = (v.clamp(0.0, 1.0) * 65535.0) as u16;
            px[0] = v;
            px[1] = (v as f32 * 0.9) as u16;
            px[2] = (v as f32 * 0.8) as u16;
        }
        img
    }

    #[test]
    fn develop_shows_in_both_previews_and_follows_the_master_switch() {
        let mut app = TlStackApp::new_for_test();
        app.preview_exposure = 0.0;
        let img = starry_image();
        app.stacked_preview_gen = 1;
        let plain_cur = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        let plain_stk = app.build_stacked_preview_rgb(&img, 4096, None);

        app.cfg.develop.enabled = true;
        app.cfg.develop.exposure = 1.0;
        app.cfg.develop.clarity = 40.0;
        app.cfg.develop.curves.rgb = CurvePoints(vec![[0.0, 0.0], [0.4, 0.55], [1.0, 1.0]]);
        let dev_cur = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        let dev_stk = app.build_stacked_preview_rgb(&img, 4096, None);
        let mean = |v: &[u8]| v.iter().map(|b| *b as f64).sum::<f64>() / v.len() as f64;
        assert!(mean(&dev_cur.2) > mean(&plain_cur.2) * 1.2, "current frame must be developed");
        assert!(mean(&dev_stk.2) > mean(&plain_stk.2) * 1.2, "stacked frame must be developed");
        assert!(app.develop_bases[0].is_some() && app.develop_bases[1].is_some());

        // What the preview shows is what the export stage produces.
        let mut expected = img.clone();
        apply_develop(&mut expected, &app.cfg.develop, None);
        assert!(dev_stk.2 == expected.to_srgb_u8_preview(4096, 0.0).2);

        // Develop runs before orientation in the export; the preview may run it after.
        app.cfg.orientation.rotate_cw();
        let turned = app.build_stacked_preview_rgb(&img, 4096, None);
        let want = app.cfg.orientation.apply_to_image(&expected).to_srgb_u8_preview(4096, 0.0);
        assert_eq!((turned.0, turned.1), (want.0, want.1));
        assert!(turned.2 == want.2, "develop must commute with orientation");
        app.cfg.orientation = Orientation::IDENTITY;

        // Full-resolution Refresh shows the same stage.
        app.preview_full_res = true;
        assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == dev_stk.2);
        assert!(app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2 == dev_cur.2);
        app.preview_full_res = false;

        // Master switch off: exactly the undeveloped preview, values kept.
        app.cfg.develop.enabled = false;
        assert!(app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2 == plain_cur.2);
        assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == plain_stk.2);
        assert_eq!(app.cfg.develop.exposure, 1.0);
    }

    /// Roadmap criterion: dragging a slider or a curve point redraws a 1600 px proxy in < 40 ms.
    #[test]
    fn slider_and_curve_drag_on_the_proxy_stays_under_40_ms() {
        let mut app = TlStackApp::new_for_test();
        app.compute.proxy_max_dim = 1600;
        let img = proxy_sized_image();
        app.cfg.develop.enabled = true;
        app.cfg.develop.contrast = 25.0;
        app.cfg.develop.shadows = 30.0;
        app.cfg.develop.clarity = 30.0;
        app.cfg.develop.texture = 20.0;
        app.cfg.develop.vibrance = 20.0;
        // First draw builds the proxy and the blurred planes; a drag only repeats what follows.
        let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        let mut best = f64::MAX;
        for step in 0..12 {
            app.cfg.develop.exposure = 0.1 * step as f32;
            app.cfg.develop.curves.rgb = CurvePoints(vec![[0.0, 0.0], [0.4, 0.45 + 0.01 * step as f32], [1.0, 1.0]]);
            let t = std::time::Instant::now();
            let out = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(out.0, 1600);
        }
        eprintln!("develop proxy redraw (1600 px, curve + sliders + local tools): best {best:.1} ms");
        if timing_budgets_enforced() {
            assert!(best < 40.0, "proxy redraw took {best:.1} ms");
        }
    }

    #[test]
    fn sidecar_is_loaded_with_the_folder_and_saved_only_on_request() {
        let dir = temp_frames_dir("sidecar", &["a1.png", "a2.png", "a3.png"]);
        let mut develop = DevelopConfig { enabled: true, contrast: 30.0, ..Default::default() };
        develop.curves.blue = CurvePoints(vec![[0.0, 0.0], [0.5, 0.4], [1.0, 1.0]]);
        let mut side = Sidecar { develop, ..Default::default() };
        side.keyframes.exif_compensation = true;
        side.keyframes.set(Keyframe { frame: "a1.png".into(), exposure: 0.0, ..Default::default() });
        side.keyframes.set(Keyframe { frame: "a3.png".into(), exposure: 2.0, ..Default::default() });
        side.save_for_dir(&dir).unwrap();
        let source_before = std::fs::read(dir.join("a2.png")).unwrap();

        // Opening the folder applies the sidecar, whatever was set before.
        let mut app = TlStackApp::new_for_test();
        app.cfg.develop.saturation = 50.0;
        app.load_input_dir(dir.clone());
        assert_eq!(app.input_frames.len(), 3, "the sidecar is not mistaken for a frame");
        assert!(app.cfg.develop.enabled && app.cfg.develop.contrast == 30.0);
        assert_eq!(app.cfg.develop.saturation, 0.0);
        assert_eq!(app.cfg.develop.curves.blue, side.develop.curves.blue);
        assert!(app.cfg.keyframes.exif_compensation);
        assert_eq!(app.cfg.keyframes.keyframes.len(), 2);
        // The middle frame is selected: its sliders show the interpolated value.
        assert_eq!(app.current_frame_idx, 1);
        assert!((app.cfg.develop.exposure - 1.0).abs() < 1e-3, "{}", app.cfg.develop.exposure);
        assert!(!app.sidecar_is_unsaved(), "scrubbing between keyframes is not an edit");
        // The run gets the keyframes although presets do not carry them.
        assert_eq!(app.build_effective_config().keyframes, app.cfg.keyframes);
        assert_eq!(app.build_effective_config().develop, app.cfg.develop);

        // Scrubbing follows the ramp; editing a keyed value pins a keyframe on this frame.
        app.select_frame(2);
        assert!((app.cfg.develop.exposure - 2.0).abs() < 1e-3);
        app.select_frame(1);
        let before = app.cfg.develop.clone();
        app.cfg.develop.exposure = 0.25;
        app.on_develop_edited(&before);
        assert!(app.cfg.keyframes.has("a2.png"));
        assert!(app.sidecar_is_unsaved());
        // A non-keyed slider does not create keyframes.
        app.select_frame(0);
        let before = app.cfg.develop.clone();
        app.cfg.develop.contrast = 10.0;
        app.on_develop_edited(&before);
        assert_eq!(app.cfg.keyframes.keyframes.len(), 3);

        // Rescanning the folder keeps unsaved edits; nothing is written until Save.
        app.load_input_dir(dir.clone());
        assert_eq!(app.cfg.develop.contrast, 10.0);
        assert_eq!(app.cfg.keyframes.keyframes.len(), 3);
        assert_eq!(Sidecar::load_for_dir(&dir).unwrap().unwrap(), side);
        app.save_sidecar();
        let stored = Sidecar::load_for_dir(&dir).unwrap().unwrap();
        assert_eq!(stored.keyframes.keyframes.len(), 3);
        assert_eq!(stored.develop.contrast, 10.0);
        assert!(!app.sidecar_is_unsaved());
        assert_eq!(std::fs::read(dir.join("a2.png")).unwrap(), source_before, "frames are never written");

        // A stacking preset changes neither the look nor the keyframes.
        app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
        assert_eq!(app.cfg.develop.contrast, 10.0);
        assert_eq!(app.cfg.keyframes.keyframes.len(), 3);
        assert!(!app.preset_is_modified());

        // Another folder without a sidecar keeps the look but not this sequence's keyframes.
        let other = temp_frames_dir("sidecar_other", &["b1.png", "b2.png"]);
        app.load_input_dir(other.clone());
        assert!(app.cfg.keyframes.keyframes.is_empty());
        assert_eq!(app.cfg.develop.contrast, 10.0);
        assert!(!sidecar_path_for_dir(&other).exists());

        // Queueing the first folder picks up its own sidecar.
        app.add_folders_to_queue(vec![dir.clone()]);
        assert_eq!(app.batch_queue.last().unwrap().cfg.keyframes.keyframes.len(), 3);

        // The look survives a restart through the persisted state.
        let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
        let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
        let mut restored = TlStackApp::new_for_test();
        restored.restore_persisted(saved);
        assert_eq!(restored.cfg.develop, app.cfg.develop);
        assert!(restored.cfg.keyframes.exif_compensation);
    }

    #[test]
    fn keyframes_follow_the_exported_frames_and_survive_reset_and_bad_sidecars() {
        let dir = temp_frames_dir("kf_excluded", &["a1.png", "a2.png", "a3.png", "a4.png", "a5.png"]);
        let mut app = TlStackApp::new_for_test();
        app.load_input_dir(dir.clone());
        app.cfg.develop.enabled = true;
        app.cfg.keyframes.set(Keyframe { frame: "a1.png".into(), exposure: 0.0, ..Default::default() });
        app.cfg.keyframes.set(Keyframe { frame: "a5.png".into(), exposure: 3.0, ..Default::default() });
        // a2 is excluded: the export sees a1, a3, a4, a5, so a3 sits one third along the ramp.
        app.frame_enabled[1] = false;
        app.current_frame_idx = 0;
        app.select_frame(2);
        let run_frames = app.enabled_frames();
        let want = app
            .cfg
            .keyframes
            .resolve(&run_frames)
            .develop_for(&app.cfg.develop, 1)
            .exposure;
        assert!((app.cfg.develop.exposure - want).abs() < 1e-6);
        assert!((want - 1.5).abs() > 0.2, "must differ from the all-frames position ({want})");
        assert_eq!(app.keyframe_frame_indices(), vec![0, 4], "markers sit on the original frames");

        // Reset all neither adds a keyframe nor changes the keyed value of this frame.
        app.cfg.develop.contrast = 40.0;
        app.reset_develop();
        assert_eq!(app.cfg.keyframes.keyframes.len(), 2);
        assert_eq!(app.cfg.develop.contrast, 0.0);
        assert!((app.cfg.develop.exposure - want).abs() < 1e-6);

        // An unreadable sidecar in a newly opened folder does not inherit these keyframes.
        let broken = temp_frames_dir("kf_broken", &["b1.png", "b2.png"]);
        std::fs::write(sidecar_path_for_dir(&broken), b"<tlstack><develop").unwrap();
        app.load_input_dir(broken.clone());
        assert!(app.cfg.keyframes.keyframes.is_empty());
        assert_eq!(std::fs::read(sidecar_path_for_dir(&broken)).unwrap(), b"<tlstack><develop");
    }

    /// Radial, brush and foreground layers placed off-centre, so a wrong orientation shows.
    fn off_centre_layers(app: &mut TlStackApp, w: u32, h: u32) {
        let mut brush = BrushMask::for_frame(w, h);
        brush.stroke((0.1, 0.85), (0.35, 0.6), 0.06, 0.9, false);
        app.cfg.masks.add(MaskShape::Radial(RadialMask {
            cx: 0.8,
            cy: 0.25,
            rx: 0.3,
            ry: 0.12,
            angle_deg: 30.0,
        }));
        app.cfg.masks.add(MaskShape::Brush(brush));
        app.cfg.masks.add(MaskShape::Foreground);
        app.cfg.masks.layers[0].adjust.exposure = 1.0;
        app.cfg.masks.layers[1].adjust.temperature = 50.0;
        app.cfg.masks.layers[1].adjust.saturation = 40.0;
        app.cfg.masks.layers[2].adjust.exposure = -1.0;
        app.cfg.masks.layers[2].feather = 8.0;
    }

    #[test]
    fn mask_layers_show_in_the_preview_exactly_where_the_export_puts_them() {
        let mut app = TlStackApp::new_for_test();
        app.preview_exposure = 0.0;
        let img = starry_image();
        app.stacked_preview_gen = 1;
        let plain = app.build_stacked_preview_rgb(&img, 4096, None);

        // Layers alone, global adjustments off and neutral: still applied.
        off_centre_layers(&mut app, img.width, img.height);
        let mut sky = SkyMask::empty(img.width, img.height);
        sky.alpha[..(img.width * 90) as usize].fill(1.0);
        app.sky_mask = Some(sky.clone());
        app.mask_tex_dirty = true;
        assert!(!app.cfg.develop.is_active());
        let shown = app.build_stacked_preview_rgb(&img, 4096, None);
        assert!(shown.2 != plain.2, "layers must show without any global adjustment");
        assert!(app.layer_planes.is_some());

        // The export stage: sensor orientation, planes built for the frame.
        let mut export = img.clone();
        tlstack_core::apply_masks(&mut export, &app.cfg.masks, Some(&sky));
        assert!(shown.2 == export.to_srgb_u8_preview(4096, 0.0).2);
        // The run is handed the same layers.
        assert_eq!(app.build_effective_config().masks, app.cfg.masks);

        // Turned and mirrored previews show each layer where the export puts it.
        let close = |a: &[u8], b: &[u8]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1);
        for step in 0..4 {
            app.cfg.orientation.rotate_cw();
            if step == 2 {
                app.cfg.orientation.toggle_flip_h();
            }
            let want = app.cfg.orientation.apply_to_image(&export).to_srgb_u8_preview(4096, 0.0);
            let turned = app.build_stacked_preview_rgb(&img, 4096, None);
            assert_eq!((turned.0, turned.1), (want.0, want.1));
            assert!(close(&turned.2, &want.2), "preview and export disagree in {}", app.cfg.orientation.summary());
            // The current-frame pane and the full-resolution Refresh agree as well.
            let current = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
            assert!(close(&current.2, &want.2));
            app.preview_full_res = true;
            assert!(close(&app.build_stacked_preview_rgb(&img, 4096, None).2, &want.2));
            assert!(close(&app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None).2, &want.2));
            app.preview_full_res = false;
        }
        app.cfg.orientation = Orientation::IDENTITY;

        // Repainting the sky mask moves the Foreground layer (its planes are rebuilt).
        let before_paint = app.build_stacked_preview_rgb(&img, 4096, None);
        if let Some(m) = &mut app.sky_mask {
            m.alpha.fill(1.0);
        }
        app.mask_tex_dirty = true;
        let after_paint = app.build_stacked_preview_rgb(&img, 4096, None);
        assert!(after_paint.2 != before_paint.2, "the foreground layer must follow the sky mask");
        // All Sky ignores the painted mask: same result as a mask that is sky everywhere.
        if let Some(m) = &mut app.sky_mask {
            m.alpha.fill(0.0);
        }
        app.mask_tex_dirty = true;
        app.cfg.stack.ground_mode = GroundMode::AllSky;
        assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == after_paint.2);

        // Master switch off: the undeveloped preview again, layers kept.
        app.cfg.masks.enabled = false;
        assert!(app.build_stacked_preview_rgb(&img, 4096, None).2 == plain.2);
        assert_eq!(app.cfg.masks.layers.len(), 3);
    }

    #[test]
    fn layer_slider_and_brush_edits_redraw_the_proxy_quickly() {
        let mut app = TlStackApp::new_for_test();
        app.compute.proxy_max_dim = 1600;
        let img = proxy_sized_image();
        off_centre_layers(&mut app, img.width, img.height);
        app.cfg.develop.enabled = true;
        app.cfg.develop.contrast = 20.0;
        let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
        let planes_before = app.layer_planes.as_ref().map(|(k, _)| *k);

        // Adjusting a layer reuses the planes: only the per-pixel pass runs.
        let mut best = f64::MAX;
        for step in 0..10 {
            app.cfg.masks.layers[0].adjust.exposure = 0.1 * step as f32;
            app.cfg.masks.layers[1].opacity = 0.5 + 0.04 * step as f32;
            let t = std::time::Instant::now();
            let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        assert_eq!(app.layer_planes.as_ref().map(|(k, _)| *k), planes_before, "sliders must not rebuild planes");
        eprintln!("layer slider redraw (1600 px, develop + 3 layers): best {best:.1} ms");

        // A brush stroke changes the geometry: planes are rebuilt, still interactive.
        let mut best_paint = f64::MAX;
        for step in 0..6 {
            if let MaskShape::Brush(b) = &mut app.cfg.masks.layers[1].shape {
                b.stamp(0.3 + 0.05 * step as f32, 0.4, 0.05, 0.6, false);
            }
            let t = std::time::Instant::now();
            let _ = app.build_preview_rgb(StageId::DecodedProxy, 1, &img, 4096, None);
            best_paint = best_paint.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        assert_ne!(app.layer_planes.as_ref().map(|(k, _)| *k), planes_before);
        eprintln!("layer brush redraw (1600 px, planes rebuilt): best {best_paint:.1} ms");
        if timing_budgets_enforced() {
            assert!(best < 40.0, "layer slider redraw took {best:.1} ms");
            assert!(best_paint < 120.0, "brush redraw took {best_paint:.1} ms");
        }
    }

    #[test]
    fn mask_layers_live_in_the_sidecar_and_never_in_presets() {
        let dir = temp_frames_dir("layers_sidecar", &["a1.png", "a2.png"]);
        let mut app = TlStackApp::new_for_test();
        app.load_input_dir(dir.clone());
        off_centre_layers(&mut app, 300, 200);
        app.cfg.masks.layers[0].name = "Zodiacal glow layer".into();
        assert!(app.sidecar_is_unsaved());
        app.save_sidecar();
        assert!(!app.sidecar_is_unsaved());
        let source = std::fs::read(dir.join("a1.png")).unwrap();
        assert_eq!(source, b"x", "frames are never written");

        // A stacking preset or a reset keeps the layers; presets do not store them.
        let layers = app.cfg.masks.clone();
        app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
        assert_eq!(app.cfg.masks, layers);
        assert!(!app.preset_is_modified());
        let stored = serde_json::to_string(&app.to_stack_preset()).unwrap();
        assert!(!stored.contains("Zodiacal glow layer"), "layers must not leak into presets");

        // Opening the folder in a fresh session brings every layer back, brush included.
        let mut fresh = TlStackApp::new_for_test();
        fresh.cfg.masks.add(MaskShape::Sky);
        fresh.selected_layer = Some(0);
        fresh.load_input_dir(dir.clone());
        assert_eq!(fresh.cfg.masks, layers);
        assert!(fresh.selected_layer.is_none() && fresh.layer_undo.is_empty());
        // Queueing the folder from another session uses its own layers.
        let mut other = TlStackApp::new_for_test();
        other.add_folders_to_queue(vec![dir.clone()]);
        assert_eq!(other.batch_queue[0].cfg.masks, layers);

        // Another folder starts without this sequence's layers; a broken sidecar too.
        let plain = temp_frames_dir("layers_plain", &["b1.png"]);
        fresh.load_input_dir(plain);
        assert!(fresh.cfg.masks.layers.is_empty());
        app.load_input_dir(dir.clone());
        let broken = temp_frames_dir("layers_broken", &["c1.png"]);
        std::fs::write(sidecar_path_for_dir(&broken), b"<tlstack><masks").unwrap();
        app.load_input_dir(broken);
        assert!(app.cfg.masks.layers.is_empty());
    }

    #[test]
    fn brush_strokes_undo_and_redo_without_touching_other_layers() {
        let mut app = TlStackApp::new_for_test();
        app.add_layer(LayerKind::Radial);
        app.add_layer(LayerKind::Brush);
        let empty = app.cfg.masks.clone();
        let paint = |app: &mut TlStackApp, x: f32| {
            app.push_layers_undo();
            if let MaskShape::Brush(b) = &mut app.cfg.masks.layers[1].shape {
                b.stroke((x, 0.2), (x, 0.8), 0.05, 1.0, false);
            }
        };
        paint(&mut app, 0.3);
        let one = app.cfg.masks.clone();
        paint(&mut app, 0.7);
        let two = app.cfg.masks.clone();
        assert!(one != empty && two != one);
        app.undo_layers();
        assert_eq!(app.cfg.masks, one);
        app.undo_layers();
        assert_eq!(app.cfg.masks, empty);
        app.redo_layers();
        app.redo_layers();
        assert_eq!(app.cfg.masks, two);
        // A new stroke after an undo drops the redo branch.
        app.undo_layers();
        paint(&mut app, 0.5);
        assert!(app.layer_redo.is_empty());
        app.redo_layers();
        assert!(app.cfg.masks != two && app.cfg.masks != one);
    }

    #[test]
    fn star_shape_setting_reaches_preset_state_and_the_astro_preview() {
        let mut app = TlStackApp::new_for_test();
        app.cfg.astro.star_shape_enabled = true;
        app.cfg.astro.star_shape_strength = 0.6;
        app.cfg.astro.star_shape_threshold = 0.2;
        assert!(app.cfg.astro.is_active());
        assert!(app.preset_is_modified());
        let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
        let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
        let mut restored = TlStackApp::new_for_test();
        restored.restore_persisted(saved);
        assert_eq!(restored.cfg.astro, app.cfg.astro);
        assert_eq!(restored.build_effective_config().astro, app.cfg.astro);
        // The setting is part of the astro proxy key, so the preview cannot go stale.
        let key = app.cfg.astro.cache_key();
        app.cfg.astro.star_shape_threshold = 0.3;
        assert_ne!(app.cfg.astro.cache_key(), key);
    }

    #[test]
    fn state_saved_before_the_develop_stage_still_loads() {
        let mut json: serde_json::Value = serde_json::to_value(TlStackApp::new_for_test().to_persisted_state()).unwrap();
        let preset = json.get_mut("preset").unwrap().as_object_mut().unwrap();
        assert!(preset.remove("develop").is_some());
        assert!(preset.remove("exif_compensation").is_some());
        let saved: PersistedGuiState = serde_json::from_value(json).unwrap();
        let mut app = TlStackApp::new_for_test();
        app.restore_persisted(saved);
        assert_eq!(app.cfg.develop, DevelopConfig::default());
        assert!(!app.cfg.keyframes.exif_compensation);
    }

    #[test]
    fn new_settings_survive_the_preset_and_persisted_state_round_trip() {
        let mut app = TlStackApp::new_for_test();
        app.cfg.flicker.enabled = true;
        app.cfg.flicker.strength = 0.6;
        app.cfg.passthrough.mode = PassthroughMode::UnalignedBlend;
        app.cfg.passthrough.min_stars = 20;
        app.cfg.astro.color_calibration_enabled = true;
        app.cfg.astro.star_saturation = 2.2;
        app.optics_override.focal_length_mm = Some(14.0);

        let json = serde_json::to_string(&app.to_persisted_state()).unwrap();
        let saved: PersistedGuiState = serde_json::from_str(&json).unwrap();
        assert_eq!(saved.optics_override.focal_length_mm, Some(14.0));

        let mut restored = TlStackApp::new_for_test();
        restored.apply_stack_preset(&saved.preset);
        assert_eq!(restored.cfg.flicker, app.cfg.flicker);
        assert_eq!(restored.cfg.passthrough, app.cfg.passthrough);
        assert_eq!(restored.cfg.astro, app.cfg.astro);
        assert_eq!(restored.build_effective_config().astro, app.cfg.astro);
        assert!(!restored.preset_is_modified());
        restored.cfg.astro.star_reduction_enabled = true;
        assert!(restored.preset_is_modified());
    }

    #[test]
    fn folders_added_to_queue_keep_compute_settings() {
        let dir = temp_frames_dir("queue_compute", &["a1.png", "a2.png"]);
        let mut app = TlStackApp::new_for_test();
        app.compute.profile = PerformanceProfile::Eco;
        app.compute.manual_threads = Some(2);
        app.add_folders_to_queue(vec![dir]);
        assert_eq!(app.batch_queue.len(), 1);
        assert_eq!(app.batch_queue[0].cfg.compute, app.compute);
    }

    #[test]
    fn preset_unmodified_after_apply() {
        let mut app = TlStackApp::new_for_test();
        let p = StackPreset::builtin_presets()[1].clone();
        app.apply_stack_preset(&p);
        assert!(!app.preset_is_modified());
    }

    #[test]
    fn preset_modified_after_change() {
        let mut app = TlStackApp::new_for_test();
        app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
        app.cfg.window_size += 1;
        assert!(app.preset_is_modified());
    }

    fn temp_frames_dir(tag: &str, names: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tlstack_gui_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in names {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn modified_mark_survives_restart_without_stored_baseline() {
        // State saved by the previous version: a builtin preset name with edited settings.
        let mut src = TlStackApp::new_for_test();
        src.apply_stack_preset(&StackPreset::builtin_presets()[0]);
        src.cfg.window_size += 2;
        let mut saved = src.to_persisted_state();
        saved.baseline_preset = None;
        let mut app = TlStackApp::new_for_test();
        app.restore_persisted(saved);
        assert!(app.preset_is_modified());
    }

    #[test]
    fn modified_mark_survives_restart_with_stored_baseline() {
        let mut src = TlStackApp::new_for_test();
        src.kappa = 3.7;
        let mut app = TlStackApp::new_for_test();
        app.restore_persisted(src.to_persisted_state());
        assert!(app.preset_is_modified());
    }

    #[test]
    fn saving_preset_renames_it_after_the_file() {
        let dir = temp_frames_dir("save_preset", &[]);
        let mut app = TlStackApp::new_for_test();
        app.kappa = 3.7;
        let path = dir.join("my_night.toml");
        app.save_preset_to(&path);
        assert_eq!(app.selected_preset_name, "my_night");
        assert!(!app.preset_is_modified());
        assert_eq!(StackPreset::load_from_file(&path).unwrap().name, "my_night");
    }

    #[test]
    fn load_is_ignored_while_batch_runs() {
        let dir = temp_frames_dir("busy", &["a1.png", "a2.png"]);
        let mut app = TlStackApp::new_for_test();
        app.is_batch_running = true;
        app.load_input_dir(dir);
        assert!(app.input_dir.is_none());
    }

    #[test]
    fn rescan_keeps_mask_and_exclusions() {
        let dir = temp_frames_dir("rescan", &["a1.png", "a2.png", "a3.png"]);
        let mut app = TlStackApp::new_for_test();
        app.load_input_dir(dir.clone());
        app.frame_enabled[1] = false; // a2
        let mut m = SkyMask::full_sky(8, 8);
        m.alpha.fill(0.25);
        app.sky_mask = Some(m);
        app.mask_untouched = false;
        std::fs::write(dir.join("a0.png"), b"x").unwrap();
        app.load_input_dir(dir.clone());
        assert_eq!(app.input_frames.len(), 4);
        let a2 = app.input_frames.iter().position(|p| p.ends_with("a2.png")).unwrap();
        assert_eq!(app.frame_enabled.iter().filter(|e| !**e).count(), 1);
        assert!(!app.frame_enabled[a2]);
        assert_eq!(app.sky_mask.as_ref().map(|m| m.alpha[0]), Some(0.25));
        assert!(!app.mask_untouched);
    }

    #[test]
    fn preview_done_reports_unaligned_frames() {
        let mut app = TlStackApp::new_for_test();
        app.is_previewing = true;
        let img = || tlstack_core::image_buf::LinearImage::new_zeroed(2, 2);
        app.tx
            .send(WorkerMsg::PreviewDone {
                session_id: app.session_id,
                result: Ok(tlstack_core::pipeline::PreviewResult {
                    reference_image: img(),
                    stacked_image: img(),
                    reference_stars: Vec::new(),
                    avg_inliers: 40,
                    avg_rms_px: 0.5,
                    alignment_failures: 3,
                    elapsed_secs: 1.0,
                    passthrough: false,
                    compute_backend_used: "CPU".to_string(),
                    gpu_fallback_warning: None,
                }),
            })
            .unwrap();
        app.poll_messages(&egui::Context::default());
        let t = app.toasts.visible().iter().find(|t| t.text.contains("skipped 3")).expect("preview toast");
        assert!(t.kind == crate::ui::toast::ToastKind::Warning);
    }

    #[test]
    fn preset_unmodified_after_reset() {
        let mut app = TlStackApp::new_for_test();
        app.kappa = 3.3;
        app.reset_settings_to_defaults();
        assert!(!app.preset_is_modified());
    }

    #[test]
    fn preset_apply_and_reset_preserve_orientation_and_watermark() {
        let mut app = TlStackApp::new_for_test();
        app.apply_stack_preset(&StackPreset::builtin_presets()[0]);
        app.cfg.orientation.rotate_cw();
        app.cfg.watermark.enabled = true;
        app.cfg.watermark.image_path = Some(PathBuf::from("my_logo.png"));
        app.cfg.watermark.scale_pct = 18.0;

        // Rotating or enabling watermark must NOT mark the stacking preset as modified.
        assert!(!app.preset_is_modified());

        // Applying another built-in preset preserves both orientation and watermark.
        app.apply_stack_preset(&StackPreset::builtin_presets()[1]);
        assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
        assert!(app.cfg.watermark.enabled);
        assert_eq!(app.cfg.watermark.scale_pct, 18.0);
        assert!(!app.preset_is_modified());

        // Resetting settings to defaults also preserves orientation and watermark.
        app.reset_settings_to_defaults();
        assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
        assert!(app.cfg.watermark.enabled);
        assert_eq!(app.cfg.watermark.image_path, Some(PathBuf::from("my_logo.png")));

        // Persisted state keeps them across restarts.
        let saved = app.to_persisted_state();
        let mut restored = TlStackApp::new_for_test();
        restored.restore_persisted(saved);
        assert_eq!(restored.cfg.orientation.rotation_quarter_turns, 1);
        assert!(restored.cfg.watermark.enabled);
        assert_eq!(restored.cfg.watermark.image_path, Some(PathBuf::from("my_logo.png")));
    }

    #[test]
    fn loaded_toml_applies_orientation_and_watermark_only_when_present() {
        let dir = temp_frames_dir("preset_orient_wm", &[]);
        let mut app = TlStackApp::new_for_test();
        app.cfg.orientation.rotate_cw();
        app.cfg.watermark.enabled = true;
        app.cfg.watermark.scale_pct = 22.0;

        // 1. Legacy TOML without orientation/watermark keeps current values
        let legacy_path = dir.join("legacy.toml");
        std::fs::write(&legacy_path, "name = \"Legacy\"\nwindow_size = 7\n").unwrap();
        let loaded_legacy = StackPreset::load_from_file_detailed(&legacy_path).unwrap();
        assert!(!loaded_legacy.has_orientation);
        assert!(!loaded_legacy.has_watermark);
        app.apply_loaded_preset_file(&loaded_legacy);
        assert_eq!(app.cfg.window_size, 7);
        assert_eq!(app.cfg.orientation.rotation_quarter_turns, 1);
        assert!(app.cfg.watermark.enabled);

        // 2. Full TOML with orientation & watermark applies them
        let mut full = StackPreset::default();
        full.orientation.toggle_flip_h();
        full.watermark.enabled = true;
        full.watermark.scale_pct = 9.0;
        let full_path = dir.join("full.toml");
        full.save_to_file(&full_path).unwrap();
        let loaded_full = StackPreset::load_from_file_detailed(&full_path).unwrap();
        assert!(loaded_full.has_orientation);
        assert!(loaded_full.has_watermark);
        app.apply_loaded_preset_file(&loaded_full);
        assert!(app.cfg.orientation.flip_h);
        assert_eq!(app.cfg.orientation.rotation_quarter_turns, 0);
        assert_eq!(app.cfg.watermark.scale_pct, 9.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_renders_full_res_without_polluting_stage_cache_and_auto_returns_to_proxy() {
        let mut app = TlStackApp::new_for_test();
        // Simulate a 24 MP-like large frame (3000x2000 > proxy_max_dim 1400)
        let img = LinearImage::new_zeroed(3000, 2000);
        let tag = hash_stage_key(&(1u64, 0usize));

        // 1. Explicit Refresh: renders at full resolution (clamped to max_tex_side=8192)
        // and MUST NOT insert anything into StageCache.
        app.refresh_preview_now();
        let (w_full, h_full, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
        assert_eq!((w_full, h_full), (3000, 2000));
        assert_eq!(app.stage_cache.stats().entries, 0);

        // Respects GPU max_texture_side cap when smaller than image
        let (w_cap, h_cap, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 2048, None);
        assert_eq!(w_cap, 2048);
        assert!(h_cap <= 2048);
        assert_eq!(app.stage_cache.stats().entries, 0);

        // 2. Subsequent Auto update returns to proxy resolution and populates StageCache
        app.schedule_preview_refresh();
        let (w_proxy, h_proxy, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
        assert_eq!(w_proxy, app.compute.effective_proxy_max_dim());
        assert!(h_proxy < 2000);
        assert!(app.stage_cache.stats().entries > 0);
    }

    #[test]
    fn gui_proxy_pipeline_reuses_stage_cache_on_watermark_and_orientation_changes() {
        let mut app = TlStackApp::new_for_test();
        let img = LinearImage::new_zeroed(2400, 1600);
        let tag = hash_stage_key(&(1u64, 0usize));
        let wm = LoadedWatermark::from_rgba8(16, 8, [255, 255, 255, 255].repeat(16 * 8));

        // First proxy render populates DecodedProxy + OrientedProxy
        let _ = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, None);
        let hits_after_first = app.stage_cache.stats().hits;

        // Watermark/exposure change hits OrientedProxy directly without recomputing upstream
        app.cfg.watermark.enabled = true;
        app.cfg.watermark.image_path = Some(PathBuf::from("wm.png"));
        let _ = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, Some(&wm));
        assert!(app.stage_cache.stats().hits > hits_after_first);

        // Orientation change hits DecodedProxy (upstream downsample reused)
        let hits_before_rot = app.stage_cache.stats().hits;
        app.cfg.orientation.rotate_cw();
        let (rw, rh, _) = app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 8192, Some(&wm));
        assert!(rh > rw, "90° CW rotation must swap proxy dimensions");
        assert!(app.stage_cache.stats().hits > hits_before_rot);
    }

    #[test]
    fn gpu_fallback_emits_warning_toast_in_preview_refresh_and_batch() {
        let mut app = TlStackApp::new_for_test();
        app.compute.compute_mode = ComputeMode::Gpu;
        app.cfg.develop.enabled = true;
        app.cfg.develop.exposure = 0.5;
        let img = LinearImage::new_zeroed(64, 48);
        let tag = hash_stage_key(&(7u64, 0usize));

        // 1. Forced GPU failure during full-resolution Refresh falls back to CPU & shows Warning Toast.
        app.refresh_preview_now();
        let (w, h, _) = tlstack_core::with_forced_gpu_failure_for_test(|| {
            app.build_preview_rgb(StageId::DecodedProxy, tag, &img, 4096, None)
        });
        assert_eq!((w, h), (64, 48));
        let refresh_toast = app
            .toasts
            .visible()
            .iter()
            .find(|t| t.text.contains("GPU unavailable — running on CPU"))
            .expect("expected GPU fallback warning toast on Refresh");
        assert!(refresh_toast.kind == ToastKind::Warning);

        // 2. PreviewDone carrying a GPU fallback warning surfaces it as a Warning Toast.
        let mut app2 = TlStackApp::new_for_test();
        app2.is_previewing = true;
        let tiny = || LinearImage::new_zeroed(4, 4);
        app2.tx
            .send(WorkerMsg::PreviewDone {
                session_id: app2.session_id,
                result: Ok(PreviewResult {
                    reference_image: tiny(),
                    stacked_image: tiny(),
                    reference_stars: Vec::new(),
                    avg_inliers: 25,
                    avg_rms_px: 0.3,
                    alignment_failures: 0,
                    elapsed_secs: 0.2,
                    passthrough: false,
                    compute_backend_used: "CPU (fallback)".to_string(),
                    gpu_fallback_warning: Some("GPU unavailable — running on CPU (test)".into()),
                }),
            })
            .unwrap();
        app2.poll_messages(&egui::Context::default());
        let prev_toast = app2
            .toasts
            .visible()
            .iter()
            .find(|t| t.text.contains("GPU unavailable — running on CPU"))
            .expect("expected GPU fallback warning toast on PreviewDone");
        assert!(prev_toast.kind == ToastKind::Warning);

        // 3. BatchDone carrying a GPU fallback warning surfaces it as a Warning Toast.
        let mut app3 = TlStackApp::new_for_test();
        app3.is_batch_running = true;
        app3.tx
            .send(WorkerMsg::BatchDone {
                output_dir: PathBuf::new(),
                result: Ok(RunReport {
                    input_frames: 5,
                    output_frames: 3,
                    elapsed_secs: 1.5,
                    avg_matched_stars: 40.0,
                    avg_rms_error_px: 0.4,
                    alignment_failures: 0,
                    stage_timings: tlstack_core::StageTimings::default(),
                    peak_rss_mb: None,
                    output_paths: Vec::new(),
                    meteor_report: None,
                    passthrough_frames: 0,
                    exif_compensated_frames: 0,
                    unmatched_keyframes: Vec::new(),
                    compute_backend_used: "CPU (fallback)".to_string(),
                    gpu_fallback_warning: Some("GPU unavailable — running on CPU (batch)".into()),
                }),
            })
            .unwrap();
        app3.poll_messages(&egui::Context::default());
        let batch_toast = app3
            .toasts
            .visible()
            .iter()
            .find(|t| t.text.contains("GPU unavailable — running on CPU"))
            .expect("expected GPU fallback warning toast on BatchDone");
        assert!(batch_toast.kind == ToastKind::Warning);
    }

    #[test]
    fn legacy_persisted_cpu_mode_migrates_once_to_auto_fastest() {
        // Legacy pre-v0.5.0 state (no `settings_version`, saved hidden `Cpu`) migrates to AutoFastest.
        let legacy: PersistedGuiState =
            serde_json::from_str(r#"{"compute":{"compute_mode":"Cpu"}}"#).unwrap();
        assert_eq!(legacy.settings_version, 0);
        let mut app = TlStackApp::new_for_test();
        app.restore_persisted(legacy);
        assert_eq!(app.compute.compute_mode, ComputeMode::AutoFastest);

        // Once saved at `CURRENT_SETTINGS_VERSION`, an explicit `Cpu` choice is preserved.
        app.compute.compute_mode = ComputeMode::Cpu;
        let saved = app.to_persisted_state();
        assert_eq!(saved.settings_version, CURRENT_SETTINGS_VERSION);
        let mut restored = TlStackApp::new_for_test();
        restored.restore_persisted(saved);
        assert_eq!(restored.compute.compute_mode, ComputeMode::Cpu);
    }
}
