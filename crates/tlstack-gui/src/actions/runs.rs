//! Loading a folder, calibration masters, preview and batch runs, the queue.

use super::FFMPEG_HINT;
use crate::prelude::*;

type CachedMasters = (
    Option<Arc<MasterDark>>,
    Option<Arc<MasterFlat>>,
    Vec<PathBuf>,
    Vec<PathBuf>,
);
type BuiltMasters = (Option<Arc<MasterDark>>, Option<Arc<MasterFlat>>);

/// Nobody may be there to ask when a queued job runs, so it may always process in parts.
fn allow_parts_in_queue(cfg: &mut StackConfig) {
    if let Some(single) = &mut cfg.single_image {
        single.allow_parts = true;
    }
}

fn lower_file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The same text for every spelling of one path. Case does not matter on Windows and macOS.
fn path_key(path: &Path) -> String {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

impl TlStackApp {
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
                self.cancel_mask_search();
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
                self.corrected_preview = None;
                self.preview_meteors = None;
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
                    "No supported RAW/FITS/TIFF/PNG/JPEG images found in {}",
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
        self.queue_current_frame();
    }

    /// Have the current frame read in the background.
    pub(crate) fn queue_current_frame(&mut self) {
        let idx = self.current_frame_idx;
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
        if self.input_frames.is_empty() || self.is_previewing || self.is_batch_running || self.mask_search_busy() {
            return;
        }
        let Some(center_in_enabled) = self.reference_enabled_pos() else {
            self.notify(ToastKind::Info, "No frames enabled. Enable frames in the Frames list first.");
            return;
        };
        let frames = self.enabled_frames();
        let count = self.preview_count();
        let (mut cfg, keeps) = self.preview_config(count);
        if let Some(img) = &self.current_image {
            // The meteor scan reads up to two more frames on each side.
            let around = if keeps.is_some() { 4 } else { 0 };
            let required = single_image_required_bytes(count + around, img.width, img.height);
            if !fits_in_memory(required, available_memory_bytes()) {
                self.notify(ToastKind::Warning, format!(
                    "Not enough free memory to preview {count} frames (needs about {:.1} GB). Choose fewer next to Preview.",
                    required as f64 / (1u64 << 30) as f64
                ));
                return;
            }
        }

        self.is_previewing = true;
        self.notify(ToastKind::Info, format!(
            "Stacking preview window (N={}) around frame {}...",
            count,
            self.current_frame_idx + 1
        ));
        if keeps.is_none() && cfg.keep_meteors.is_some() {
            self.notify(ToastKind::Info, "Meteors show from 3 preview frames on. Choose more next to Preview.");
        }
        let session_id = self.session_id;
        let index = self.current_frame_idx;
        let input_color = self.cfg.input_color;
        let mask = self.sky_mask.clone();
        cfg.found_scan_mask = self.scan_mask_for(&frames);
        self.preview_rc_astro_pending = self.rc_astro_in_use();
        self.preview_keeps_pending = keeps;
        self.scan_frames_pending = Some(self.scan_frames(&frames));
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
                index,
                input_color,
                result: res,
            });
        });
    }

    /// Whether the current settings write anything.
    pub(crate) fn any_output_enabled(&self) -> bool {
        self.output_mode == OutputMode::SingleImage
            || self.cfg.write_sequence
            || self.enable_video
            || self.enable_meteor_tiff
    }

    /// How far a single image stack of the included frames is from fitting into `available`
    /// bytes. `None` when it fits, in timelapse mode, or while the frame size is unknown.
    pub(crate) fn single_image_shortfall(&self, available: Option<u64>) -> Option<MemoryShortfall> {
        if self.output_mode != OutputMode::SingleImage {
            return None;
        }
        let img = self.current_image.as_ref()?;
        let frames = self.enabled_frame_count();
        let required = single_image_required_bytes(frames, img.width, img.height);
        let free = available.filter(|_| !fits_in_memory(required, available))?;
        Some(MemoryShortfall {
            frames,
            required_mb: required >> 20,
            available_mb: free >> 20,
            disk_mb: single_image_disk_bytes(frames, img.width, img.height) >> 20,
            free_disk_mb: None,
            then: AfterMemoryDialog::Run,
        })
    }

    /// Ask how to go on when a single image stack does not fit in RAM.
    pub(crate) fn ask_about_memory(&mut self, short: MemoryShortfall) {
        let out_dir = self
            .output_dir
            .clone()
            .or_else(|| self.input_dir.as_ref().map(|d| d.join("stacked_out")));
        let free_disk_mb = out_dir.and_then(|d| free_disk_bytes(&d)).map(|b| b >> 20);
        self.memory_dialog = Some(MemoryShortfall { free_disk_mb, ..short });
    }

    /// The user agreed to process the single image in parts: go on with what they started.
    pub(crate) fn process_in_parts(&mut self) {
        let Some(short) = self.memory_dialog.filter(MemoryShortfall::can_process_in_parts) else {
            return;
        };
        self.memory_dialog = None;
        match short.then {
            AfterMemoryDialog::Run => self.start_batch(true, &[]),
            AfterMemoryDialog::Queue => self.queue_current(true),
        }
    }

    /// Checks a single image stack before it starts or is queued, and tells the user what is
    /// wrong. Always true in timelapse mode.
    fn single_image_ready(&mut self, then: AfterMemoryDialog, in_parts_ok: bool) -> bool {
        if self.output_mode != OutputMode::SingleImage {
            return true;
        }
        if self.enabled_frame_count() < 2 {
            self.notify(ToastKind::Info, "A single image needs at least 2 frames. Include more in the Frames list.");
            return false;
        }
        if in_parts_ok {
            return true;
        }
        match self.single_image_shortfall(available_memory_bytes()) {
            Some(short) => {
                self.ask_about_memory(MemoryShortfall { then, ..short });
                false
            }
            None => true,
        }
    }

    /// Whether a run may write its files. `runs` holds the settings, input frames and output
    /// folder of every job; `agreed` the files the user already agreed to replace. Asks when
    /// others are at risk, and refuses to write over the photos being stacked.
    fn may_write(&mut self, runs: &[(&StackConfig, &[PathBuf], &Path)], agreed: &[PathBuf], queue: bool) -> bool {
        // An older question is about other settings.
        self.overwrite_dialog = None;
        let mut order: Vec<PathBuf> = Vec::new();
        let mut writers: HashMap<String, usize> = HashMap::new();
        for (cfg, frames, dir) in runs {
            // Settings that cannot run are reported by the run itself.
            for path in cfg.output_files(frames.len(), dir).unwrap_or_default() {
                let count = writers.entry(path_key(&path)).or_default();
                if *count == 0 {
                    order.push(path);
                }
                *count += 1;
            }
        }
        // Names are compared before paths are resolved, which would be slow for every frame.
        let mut inputs: HashMap<String, Vec<&PathBuf>> = HashMap::new();
        for frame in runs.iter().flat_map(|(_, frames, _)| frames.iter()) {
            inputs.entry(lower_file_name(frame)).or_default().push(frame);
        }
        let mut ask = OverwriteQuestion { files: Vec::new(), existing: 0, shared: 0, queue };
        for path in order {
            let (exists, shared) = (path.exists(), writers[&path_key(&path)] > 1);
            if !exists && !shared {
                continue;
            }
            if let Some(same_name) = inputs.get(&lower_file_name(&path)).filter(|_| exists) {
                let target = path.canonicalize().ok();
                if target.is_some() && same_name.iter().any(|f| f.canonicalize().ok() == target) {
                    self.notify(ToastKind::Error, format!(
                        "This would write over a photo that is being stacked: {}. Choose another output folder.",
                        path.display()
                    ));
                    return false;
                }
            }
            ask.existing += usize::from(exists);
            ask.shared += usize::from(shared);
            ask.files.push(path);
        }
        let agreed: HashSet<String> = agreed.iter().map(|f| path_key(f)).collect();
        if ask.files.iter().all(|f| agreed.contains(&path_key(f))) {
            return true;
        }
        self.overwrite_dialog = Some(ask);
        false
    }

    /// The user agreed to replace the files in the dialog: start what they asked for. Asks again
    /// when other files are at risk by now.
    pub(crate) fn replace_files_and_run(&mut self) {
        let Some(ask) = self.overwrite_dialog.take() else {
            return;
        };
        if ask.queue {
            self.start_queue(&ask.files);
        } else {
            self.start_batch(false, &ask.files);
        }
    }

    pub(crate) fn start_batch_stack(&mut self) {
        self.start_batch(false, &[]);
    }

    fn start_batch(&mut self, in_parts_ok: bool, replace: &[PathBuf]) {
        if self.input_frames.is_empty() || self.is_batch_running || self.mask_search_busy() {
            return;
        }
        let frames = self.enabled_frames();
        if frames.is_empty() {
            self.notify(ToastKind::Info, "No frames enabled. Enable frames in the Frames list first.");
            return;
        }
        let needs_out = self.output_mode == OutputMode::SingleImage
            || self.cfg.write_sequence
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
        if !self.single_image_ready(AfterMemoryDialog::Run, in_parts_ok) {
            return;
        }
        let mut cfg = self.build_effective_config_for_output(if out_dir.as_os_str().is_empty() {
            None
        } else {
            Some(out_dir.as_path())
        });
        if let Some(single) = &mut cfg.single_image {
            single.allow_parts = in_parts_ok;
        }
        cfg.found_scan_mask = self.scan_mask_for(&frames);
        let Some(video_left_out) = self.settle_video(&mut cfg) else {
            self.refuse_without_ffmpeg();
            return;
        };
        if !self.may_write(&[(&cfg, &frames, &out_dir)], replace, false) {
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_batch_running = true;
        self.progress = None;
        self.queue_progress_frac = None;
        self.toasts.clear_run_results();
        self.status_line = match self.output_mode {
            OutputMode::Timelapse => format!("Starting batch stacking ({} active frames)...", frames.len()),
            OutputMode::SingleImage => format!("Stacking {} frames into one image...", frames.len()),
        };
        self.warn_about_missing_catalog(&cfg);
        self.video_left_out = video_left_out;
        if video_left_out {
            self.notify(ToastKind::Warning, format!("FFmpeg was not found, so no video is written. {FFMPEG_HINT}"));
        }

        let mask = self.sky_mask.clone();
        let (dark_cached, flat_cached, darks, flats) = self.resolve_cached_masters(cfg.input_color);
        let tx = self.tx.clone();
        let out_dir_done = out_dir.clone();

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            // RAM that ran short since the check is a question, not an error.
            let mut short = None;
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
                .map_err(|e| {
                    if let TlError::NotEnoughMemory { frames, required_mb, available_mb } = e {
                        short = Some(WorkerMsg::MemoryShort { frames, required_mb, available_mb });
                    }
                    e.to_string()
                })
            })) {
                Ok(r) => r,
                Err(p) => Err(format!(
                    "Batch worker panicked: {}",
                    panic_payload_to_string(p)
                )),
            };
            let _ = tx.send(short.unwrap_or_else(|| WorkerMsg::BatchDone {
                output_dir: out_dir_done,
                result: Box::new(res),
            }));
        });
    }

    pub(crate) fn add_current_to_queue(&mut self) {
        self.queue_current(false);
    }

    fn queue_current(&mut self, in_parts_ok: bool) {
        if self.mask_search_busy() {
            return;
        }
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
        let mut cfg = self.build_effective_config_for_output(Some(&output_dir));
        cfg.found_scan_mask = self.scan_mask_for(&active_frames);
        allow_parts_in_queue(&mut cfg);
        self.warn_about_missing_catalog(&cfg);
        if !cfg.has_output() {
            self.notify(ToastKind::Info, "Enable image sequence, video export, or meteor TIFF export before queueing."
                    );
            return;
        }
        if !self.single_image_ready(AfterMemoryDialog::Queue, in_parts_ok) {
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
        if self.mask_search_busy() {
            return;
        }
        let preset = self.to_stack_preset();
        let mut added = 0usize;
        let mut skipped = 0usize;
        // One frame is enough for a timelapse job, but a single image cannot be made from it.
        let min_frames = if self.output_mode == OutputMode::SingleImage { 2 } else { 1 };
        for dir in dirs {
            match discover_frames_in_dir(&dir) {
                Ok(frames) if frames.len() >= min_frames => {
                    let output_dir = dir.join("stacked_out");
                    let mut cfg = preset.to_stack_config(Some(&output_dir));
                    cfg.compute = self.compute;
                    cfg.plate_solve = self.star_color_solve_config();
                    cfg.rc_astro_exe = self.rc_astro_program();
                    self.warn_about_missing_catalog(&cfg);
                    allow_parts_in_queue(&mut cfg);
                    // A folder with its own sidecar is developed with it; any other folder
                    // gets the adjustments shown now, without this sequence's keyframes.
                    if self.input_dir.as_deref() != Some(dir.as_path()) {
                        cfg.develop.sky_level = 0.0; // measured on this sequence
                    }
                    match Sidecar::load_for_dir(&dir) {
                        Ok(Some(side)) => {
                            cfg.develop = side.develop;
                            cfg.keyframes = side.keyframes;
                            cfg.masks = side.masks;
                            cfg.crop = side.crop;
                        }
                        Ok(None) => {}
                        Err(e) => self.notify(
                            ToastKind::Warning,
                            format!("Ignoring {SIDECAR_FILE_NAME} in {}: {e}", dir.display()),
                        ),
                    }
                    if !cfg.has_output() {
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
                "Added {} folder(s) to queue (skipped {} {}); total {}.",
                added,
                skipped,
                if min_frames > 1 { "unreadable or with fewer than 2 frames" } else { "empty/unreadable" },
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
        self.start_queue(&[]);
    }

    fn start_queue(&mut self, replace: &[PathBuf]) {
        if self.batch_queue.is_empty() || self.is_batch_running || self.is_previewing || self.mask_search_busy() {
            return;
        }
        // The jobs keep the settings they were queued with, but use the ffmpeg of now.
        let (mut jobs, mut skipped, mut remarks) = (Vec::new(), Vec::new(), Vec::new());
        for mut job in self.batch_queue.clone() {
            job.cfg.ffmpeg_exe = self.ffmpeg_path.clone();
            match self.settle_video(&mut job.cfg) {
                None => {
                    skipped.push(format!("{}: the video needs FFmpeg, which was not found", job.label));
                    continue;
                }
                Some(true) => remarks.push(format!("{}: no video, FFmpeg was not found", job.label)),
                Some(false) => {}
            }
            jobs.push(job);
        }
        if jobs.is_empty() {
            self.refuse_without_ffmpeg();
            return;
        }
        let runs: Vec<_> =
            jobs.iter().map(|j| (&j.cfg, j.input_frames.as_slice(), j.output_dir.as_path())).collect();
        if !self.may_write(&runs, replace, true) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_batch_running = true;
        self.progress = None;
        self.queue_progress_frac = Some(0.0);
        self.toasts.clear_run_results();
        self.status_line = format!("Starting batch queue ({} job(s))...", jobs.len());
        if !(skipped.is_empty() && remarks.is_empty()) {
            self.notify(ToastKind::Warning, format!("FFmpeg was not found, so the queue writes no video. {FFMPEG_HINT}"));
        }
        let queued = jobs.len() + skipped.len();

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
                    );
                    let report = match report {
                        Ok(report) => report,
                        // The other jobs may well fit: go on with them.
                        Err(
                            e @ (TlError::NotEnoughMemory { .. }
                            | TlError::NotEnoughDisk { .. }
                            | TlError::TempFile(_)),
                        ) => {
                            skipped.push(format!("{}: {e}", job.label));
                            continue;
                        }
                        Err(e) => return Err(format!("Job '{}' ({}): {e}", job.label, job.input_dir.display())),
                    };
                    if report.frames_combined > 0 && report.passthrough_frames > 0 {
                        remarks.push(format!(
                            "{}: {} of {} frames combined, the reference frame has too few stars",
                            job.label, report.frames_combined, report.input_frames
                        ));
                    }

                    if let Some(stars) = report.star_correction.filter(|s| s.skipped.is_some() && job.cfg.star_correction_on()) {
                        remarks.push(format!("{}: {stars}", job.label));
                    }
                    if let Some(note) = &report.scan_mask_note {
                        remarks.push(format!("{}: {note}", job.label));
                    }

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
                    jobs_completed: queued - skipped.len(),
                    total_output_frames: total_outputs,
                    total_meteor_layers,
                    elapsed_secs: t_all.elapsed().as_secs_f64(),
                    alignment_failures: total_failures,
                    peak_rss_mb: peak_rss.or_else(|| process_memory_mb().map(|m| m.peak_rss_mb)),
                    skipped,
                    remarks,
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
}
