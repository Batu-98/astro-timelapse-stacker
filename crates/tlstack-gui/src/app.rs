use crate::prelude::*;

pub(crate) struct TlStackApp {
    // Session & sequence/calibration folders
    pub(crate) session_id: u64,
    pub(crate) input_dir: Option<PathBuf>,
    pub(crate) last_input_dir: Option<PathBuf>,
    pub(crate) input_frames: Vec<PathBuf>,
    pub(crate) frame_enabled: Vec<bool>,
    pub(crate) frame_sizes_bytes: Vec<Option<u64>>,
    pub(crate) frame_filter: String,
    pub(crate) show_frames_panel: bool,
    pub(crate) output_dir: Option<PathBuf>,
    pub(crate) output_dir_is_auto: bool,
    pub(crate) dark_dir: Option<PathBuf>,
    pub(crate) dark_frames: Vec<PathBuf>,
    pub(crate) flat_dir: Option<PathBuf>,
    pub(crate) flat_frames: Vec<PathBuf>,

    // Multi-folder batch queue & presets
    pub(crate) batch_queue: Vec<BatchJob>,
    pub(crate) selected_preset_name: String,

    // Cached calibration masters (reused across previews & batch)
    pub(crate) cached_dark_key: Option<(Vec<PathBuf>, InputColorSpace)>,
    pub(crate) cached_master_dark: Option<Arc<MasterDark>>,
    pub(crate) cached_flat_key: Option<(Vec<PathBuf>, InputColorSpace)>,
    pub(crate) cached_master_flat: Option<Arc<MasterFlat>>,

    // Config state
    pub(crate) cfg: StackConfig,
    pub(crate) mode_choice: StackModeChoice,
    pub(crate) kappa: f32,
    pub(crate) enable_hot_pixel: bool,
    pub(crate) hot_pixel_sigma: f32,
    pub(crate) output_mode: OutputMode,
    /// Frames the preview stacks when the user chose a number, for timelapse and single image.
    /// `None` follows the settings.
    pub(crate) preview_count_chosen: [Option<usize>; 2],
    pub(crate) single_image_filename: String,
    pub(crate) enable_video: bool,
    pub(crate) video_codec: VideoCodec,
    pub(crate) video_fps: u32,
    pub(crate) video_filename: String,
    pub(crate) video_resolution: VideoResolution,
    pub(crate) video_aspect: VideoAspect,
    pub(crate) video_fit_mode: VideoFitMode,
    pub(crate) video_quality: VideoQuality,
    pub(crate) video_custom_w: u32,
    pub(crate) video_custom_h: u32,
    pub(crate) enable_meteor_tiff: bool,
    pub(crate) meteor_sensitivity: MeteorSensitivity,
    pub(crate) meteor_align_to_ref: bool,
    pub(crate) meteor_use_current_ref: bool,
    pub(crate) meteor_filename: String,

    // Timeline & image preview state
    pub(crate) current_frame_idx: usize,
    pub(crate) current_image: Option<LinearImage>,
    pub(crate) stacked_preview: Option<LinearImage>,
    /// The sky level of Stretch has to be measured again, but there was no stack to do it on.
    pub(crate) sky_level_stale: bool,
    /// Small copy of the stack with this `stacked_preview_gen`, for measuring the sky.
    pub(crate) sky_probe: Option<(u64, Arc<LinearImage>)>,
    /// `stacked_preview` with all smeared stars corrected; shown mixed with it by strength.
    pub(crate) corrected_preview: Option<Arc<LinearImage>>,
    /// What the star shape correction did for `stacked_preview` (`None`: it was off).
    pub(crate) preview_star_correction: Option<StarCorrectionReport>,
    /// Whether the picture on screen was drawn with the star shape correction in use.
    pub(crate) star_shape_shown: bool,
    /// Catalog stars of `stacked_preview`, or why it has no plate solution (`None`: not tried).
    pub(crate) star_color_refs: Option<Result<Arc<StarColorRefs>, String>>,
    /// Bumped every time `current_image` / `stacked_preview` is replaced; the proxy cache keys on
    /// these so an entry can never outlive the pixels it was built from.
    pub(crate) current_image_gen: u64,
    pub(crate) stacked_preview_gen: u64,
    pub(crate) preview_stars: Vec<Star>,
    pub(crate) preview_stats: String,
    pub(crate) preview_exposure: f32,
    pub(crate) show_stars_overlay: bool,
    pub(crate) show_mask_overlay: bool,
    pub(crate) mask_overlay: MaskOverlayStyle,
    pub(crate) view_mode: PreviewViewMode,
    pub(crate) split_pos: f32,
    pub(crate) dragging_split: bool,

    // Textures
    pub(crate) orig_tex: Option<egui::TextureHandle>,
    pub(crate) stacked_tex: Option<egui::TextureHandle>,
    pub(crate) mask_tex: Option<egui::TextureHandle>,
    pub(crate) textures_dirty: bool,
    pub(crate) mask_tex_dirty: bool,
    /// Mask pixels changed by the brush since the tint was drawn (`[x0, y0, x1, y1]`, ends included).
    pub(crate) mask_painted: Option<[u32; 4]>,
    /// Last point of the sky mask stroke in progress (sensor-normalised).
    pub(crate) mask_stroke_last: Option<(f32, f32)>,

    // Sky mask & editing tools (maintained at compact mask resolution <= 1200px for snappy painting)
    pub(crate) sky_mask: Option<SkyMask>,
    pub(crate) mask_undo_stack: Vec<SkyMask>,
    pub(crate) mask_search: Option<crate::actions::MaskSearch>,
    /// Found mask that waits for the user's yes to replace theirs.
    pub(crate) found_mask: Option<AutoMask>,
    pub(crate) mask_stroke_active: bool,
    pub(crate) tool: CanvasTool,
    pub(crate) brush_radius_norm: f32,
    pub(crate) horizon_drag_start: Option<(f32, f32)>,
    pub(crate) horizon_drag_cur: Option<(f32, f32)>,

    // Viewport pan & zoom
    pub(crate) zoom: f32,
    pub(crate) pan: egui::Vec2,
    pub(crate) last_viewport_size: egui::Vec2,

    // Async worker communication & single debounced frame-loader thread
    pub(crate) tx: mpsc::Sender<WorkerMsg>,
    pub(crate) rx: mpsc::Receiver<WorkerMsg>,
    pub(crate) frame_loader_slot: Arc<(Mutex<FrameLoadSlot>, Condvar)>,
    pub(crate) is_loading_frame: bool,
    pub(crate) is_previewing: bool,
    pub(crate) is_batch_running: bool,
    pub(crate) cancel_flag: Option<Arc<AtomicBool>>,
    pub(crate) progress: Option<ProgressUpdate>,
    pub(crate) queue_progress_frac: Option<f32>,
    pub(crate) toasts: crate::ui::toast::ToastQueue,
    /// `ctx.input(|i| i.time)` cached at the start of each frame (toast timestamps).
    pub(crate) now: f64,
    pub(crate) last_mem_poll: Instant,
    pub(crate) cached_mem: Option<ProcessMemoryMb>,
    pub(crate) status_line: String,
    pub(crate) theme: crate::ui::theme::ThemeChoice,
    /// Settings as last applied from a preset (or reset); `preset_is_modified` compares against it.
    pub(crate) baseline_preset: StackPreset,
    /// Keyboard-shortcut window visibility.
    pub(crate) show_shortcuts: bool,
    /// About window visibility.
    pub(crate) show_about: bool,
    /// Program Settings window visibility (opened from top menu bar).
    pub(crate) show_settings: bool,
    /// Open "Not enough memory" dialog.
    pub(crate) memory_dialog: Option<MemoryShortfall>,
    /// Open "Replace existing files?" dialog.
    pub(crate) overwrite_dialog: Option<OverwriteQuestion>,
    /// Last free RAM reading and the egui time it was taken at.
    pub(crate) free_ram_read: Option<(f64, Option<u64>)>,
    /// Performance profile, thread override, proxy resolution and StageCache budget.
    pub(crate) compute: ComputeSettings,
    /// Proxy-only LRU StageCache (never holds full-resolution batch frames).
    pub(crate) stage_cache: StageCache,
    /// Automatic debounced (~180 ms) proxy preview updates when display/watermark controls change.
    pub(crate) auto_preview: bool,
    /// When true, the next texture rebuild renders at full native resolution (clamped to GPU max texture side)
    /// without inserting into `StageCache`. Resets to proxy mode on subsequent `Auto` updates or frame changes.
    pub(crate) preview_full_res: bool,
    /// Long side in pixels that a `preview_full_res` redraw is reduced to. Auto Res sets what the
    /// zoom needs; `u32::MAX` (a click on Refresh) keeps every pixel.
    pub(crate) preview_res_limit: u32,
    /// Since when the picture has been still while it needs another resolution, and its zoom then.
    pub(crate) full_res_wait: Option<(f64, f32)>,
    /// Timestamp (`self.now`) when a debounced preview refresh was last requested.
    pub(crate) pending_preview_since: Option<f64>,
    /// Cached decoded watermark image for instant preview compositing.
    pub(crate) watermark_cache_path: Option<PathBuf>,
    pub(crate) watermark_cache_img: Option<Arc<LoadedWatermark>>,
    /// Saved watermark presets loaded from the user config directory.
    pub(crate) watermark_presets: Vec<WatermarkPreset>,
    pub(crate) watermark_preset_name: String,
    /// Open accordion card in the left panel (`None` = all collapsed).
    pub(crate) open_section: Option<crate::panels::sidebar::Section>,
    /// True while the sky mask is still the untouched all-sky default (cached; never scan the mask per frame).
    pub(crate) mask_untouched: bool,
    pub(crate) recent: RecentList,
    /// Cached "folder missing" flags for recent entries, filled off the UI thread
    /// (a stat on a sleeping network drive can block for seconds).
    pub(crate) recent_status: Arc<Mutex<HashMap<PathBuf, bool>>>,
    pub(crate) recent_check_inflight: Arc<AtomicBool>,
    pub(crate) recent_checked_at: f64,
    /// `mask_untouched` values saved alongside `mask_undo_stack` entries.
    pub(crate) mask_untouched_undo: Vec<bool>,
    /// Capture metadata of the first frame of the loaded sequence.
    pub(crate) sequence_meta: Option<FrameMeta>,
    /// Manual focal length / pixel pitch overrides.
    pub(crate) optics_override: OpticsOverride,
    /// Content hash of `sky_mask` for the astro preview cache; `None` until needed and
    /// again after every mask change.
    pub(crate) astro_mask_key: Option<u64>,
    /// Blurred luminance planes for the develop preview of the original (0) and stacked (1)
    /// proxy, keyed on the image they were built from. Slider drags reuse them.
    pub(crate) develop_bases: [Option<(u64, Arc<DetailBase>)>; 2],
    /// Tone curve shown in the curve editor.
    pub(crate) curve_channel: crate::panels::sidebar::develop::CurveChannel,
    /// Develop settings and keyframes as last loaded from / saved to the sidecar.
    pub(crate) sidecar_baseline: Sidecar,
    /// Takes back the last `Reset all` / `Clear all` of the Photo Adjustments card.
    pub(crate) reset_undo: Option<crate::actions::sidecar::ResetUndo>,
    /// A widget had the keyboard in the previous frame. egui drops the focus on Esc before the
    /// shortcuts run, so this tells "leave the text field" from "close the window".
    pub(crate) had_keyboard_focus: bool,
    /// Mask layer being edited in the Photo Adjustments card.
    pub(crate) selected_layer: Option<usize>,
    /// Alpha planes of the mask layers for the preview, with the key they were built for.
    pub(crate) layer_planes: Option<(u64, Arc<MaskPlanes>)>,
    /// Earlier / undone states of the layer list (brush strokes and structural changes).
    pub(crate) layer_undo: Vec<MaskStack>,
    pub(crate) layer_redo: Vec<MaskStack>,
    /// Layer brush radius as a fraction of the image's short edge.
    pub(crate) layer_brush_radius: f32,
    pub(crate) layer_brush_flow: f32,
    pub(crate) layer_brush_erase: bool,
    /// Radial handle being dragged.
    pub(crate) layer_drag: Option<LayerHandle>,
    /// The crop from before its tool was opened; `Some` while the tool is open.
    pub(crate) crop_before: Option<Crop>,
    pub(crate) crop_drag: Option<CropDrag>,
    /// Last point of the brush stroke in progress (sensor-normalised).
    pub(crate) layer_stroke_last: Option<(f32, f32)>,
    /// Tint the area covered by the selected layer.
    pub(crate) show_layer_overlay: bool,
    pub(crate) layer_overlay_tex: Option<(u64, egui::TextureHandle)>,
    /// Lazily queried GPU compute adapter info shown in Program Settings (never polled per frame).
    pub(crate) cached_gpu_info: Option<GpuDeviceInfo>,
    /// True once a background thread has been spawned to probe GPU adapter info.
    pub(crate) gpu_probe_started: bool,
    pub(crate) catalog_path: Option<PathBuf>,
    pub(crate) catalog_licence_accepted: bool,
    pub(crate) catalog_offer_answered: bool,
    /// Open "Download the star catalog?" dialog.
    pub(crate) show_catalog_offer: bool,
    pub(crate) catalog_status: crate::actions::CatalogStatus,
    pub(crate) catalog_check_gen: u64,
    pub(crate) catalog_cancel: Option<Arc<AtomicBool>>,
    pub(crate) show_catalog_licence: bool,
    pub(crate) rc_astro_on: bool,
    pub(crate) rc_astro_path: Option<PathBuf>,
    pub(crate) rc_astro_status: crate::actions::RcAstroStatus,
    pub(crate) rc_astro_check_gen: u64,
    pub(crate) ffmpeg_path: Option<PathBuf>,
    pub(crate) ffmpeg_status: crate::actions::FfmpegStatus,
    pub(crate) ffmpeg_check_gen: u64,
    pub(crate) ffmpeg_cancel: Option<Arc<AtomicBool>>,
    /// The running batch leaves the video out because ffmpeg is missing.
    pub(crate) video_left_out: bool,
    /// RC Astro settings `stacked_preview` was made with, and those of the preview being made.
    pub(crate) preview_rc_astro: tlstack_core::RcAstroSettings,
    pub(crate) preview_rc_astro_pending: tlstack_core::RcAstroSettings,
    /// The light of the meteors in `stacked_preview`, which does not contain it.
    pub(crate) preview_meteors: Option<Arc<MeteorLight>>,
    /// *Keep meteors* as `stacked_preview` was made, and as the preview being made.
    pub(crate) preview_keeps: Option<MeteorSensitivity>,
    pub(crate) preview_keeps_pending: Option<MeteorSensitivity>,
    /// Whether the picture on screen has meteors added.
    pub(crate) meteors_shown: bool,
    /// The sky mask found for the meteor scan, and the frames of the preview being made.
    pub(crate) found_scan_mask: Option<(crate::actions::ScanFrames, Arc<ScanMask>)>,
    pub(crate) scan_frames_pending: Option<crate::actions::ScanFrames>,
}

impl Drop for TlStackApp {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.frame_loader_slot;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cvar.notify_one();
        }
    }
}

impl TlStackApp {
    /// Field defaults shared by `new` and the test constructor. Starts no threads.
    fn with_defaults(
        tx: mpsc::Sender<WorkerMsg>,
        rx: mpsc::Receiver<WorkerMsg>,
        frame_loader_slot: Arc<(Mutex<FrameLoadSlot>, Condvar)>,
    ) -> Self {
        Self {
            session_id: 1,
            input_dir: None,
            last_input_dir: None,
            input_frames: Vec::new(),
            frame_enabled: Vec::new(),
            frame_sizes_bytes: Vec::new(),
            frame_filter: String::new(),
            show_frames_panel: true,
            output_dir: None,
            output_dir_is_auto: true,
            dark_dir: None,
            dark_frames: Vec::new(),
            flat_dir: None,
            flat_frames: Vec::new(),
            batch_queue: Vec::new(),
            selected_preset_name: "Default".to_string(),
            cached_dark_key: None,
            cached_master_dark: None,
            cached_flat_key: None,
            cached_master_flat: None,
            cfg: StackConfig::default(),
            mode_choice: StackModeChoice::KappaSigma,
            kappa: 2.5,
            enable_hot_pixel: true,
            hot_pixel_sigma: 5.0,
            output_mode: OutputMode::Timelapse,
            preview_count_chosen: [None; 2],
            single_image_filename: tlstack_core::DEFAULT_SINGLE_IMAGE_STEM.to_string(),
            enable_video: false,
            video_codec: VideoCodec::H264Mp4,
            video_fps: 24,
            video_filename: "timelapse_stacked.mp4".to_string(),
            video_resolution: VideoResolution::Original,
            video_aspect: VideoAspect::Original,
            video_fit_mode: VideoFitMode::Crop,
            video_quality: VideoQuality::High,
            video_custom_w: 3840,
            video_custom_h: 2160,
            enable_meteor_tiff: false,
            meteor_sensitivity: MeteorSensitivity::Medium,
            meteor_align_to_ref: false,
            meteor_use_current_ref: false,
            meteor_filename: "meteors_layers.tif".to_string(),
            current_frame_idx: 0,
            current_image: None,
            stacked_preview: None,
            corrected_preview: None,
            preview_star_correction: None,
            star_shape_shown: false,
            star_color_refs: None,
            sky_level_stale: false,
            sky_probe: None,
            current_image_gen: 0,
            stacked_preview_gen: 0,
            preview_stars: Vec::new(),
            preview_stats: String::new(),
            preview_exposure: 0.0,
            show_stars_overlay: false,
            show_mask_overlay: true,
            mask_overlay: MaskOverlayStyle::default(),
            view_mode: PreviewViewMode::Original,
            split_pos: 0.5,
            dragging_split: false,
            orig_tex: None,
            stacked_tex: None,
            mask_tex: None,
            textures_dirty: false,
            mask_tex_dirty: false,
            mask_painted: None,
            mask_stroke_last: None,
            sky_mask: None,
            mask_undo_stack: Vec::new(),
            mask_search: None,
            found_mask: None,
            mask_stroke_active: false,
            tool: CanvasTool::Pan,
            brush_radius_norm: 0.05,
            horizon_drag_start: None,
            horizon_drag_cur: None,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            last_viewport_size: egui::Vec2::ZERO,
            tx,
            rx,
            frame_loader_slot,
            is_loading_frame: false,
            is_previewing: false,
            is_batch_running: false,
            cancel_flag: None,
            progress: None,
            queue_progress_frac: None,
            toasts: Default::default(),
            now: 0.0,
            last_mem_poll: Instant::now() - Duration::from_secs(5),
            cached_mem: process_memory_mb(),
            status_line: String::new(),
            theme: crate::ui::theme::ThemeChoice::System,
            baseline_preset: StackPreset::default(),
            show_shortcuts: false,
            show_about: false,
            show_settings: false,
            memory_dialog: None,
            overwrite_dialog: None,
            free_ram_read: None,
            compute: ComputeSettings::default(),
            stage_cache: StageCache::new(ComputeSettings::default().effective_cache_budget_mb()),
            auto_preview: true,
            preview_full_res: false,
            preview_res_limit: u32::MAX,
            full_res_wait: None,
            pending_preview_since: None,
            watermark_cache_path: None,
            watermark_cache_img: None,
            watermark_presets: Vec::new(),
            watermark_preset_name: String::new(),
            open_section: Some(crate::panels::sidebar::Section::Sequence),
            mask_untouched: true,
            recent: RecentList::default(),
            recent_status: Arc::new(Mutex::new(HashMap::new())),
            recent_check_inflight: Arc::new(AtomicBool::new(false)),
            recent_checked_at: f64::NEG_INFINITY,
            mask_untouched_undo: Vec::new(),
            sequence_meta: None,
            optics_override: OpticsOverride::default(),
            astro_mask_key: None,
            develop_bases: [None, None],
            curve_channel: Default::default(),
            sidecar_baseline: Sidecar::default(),
            reset_undo: None,
            had_keyboard_focus: false,
            selected_layer: None,
            layer_planes: None,
            layer_undo: Vec::new(),
            layer_redo: Vec::new(),
            layer_brush_radius: 0.06,
            layer_brush_flow: 0.6,
            layer_brush_erase: false,
            layer_drag: None,
            crop_before: None,
            crop_drag: None,
            layer_stroke_last: None,
            show_layer_overlay: true,
            layer_overlay_tex: None,
            cached_gpu_info: None,
            gpu_probe_started: false,
            catalog_path: None,
            catalog_licence_accepted: false,
            catalog_offer_answered: false,
            show_catalog_offer: false,
            catalog_status: crate::actions::CatalogStatus::Missing,
            catalog_check_gen: 0,
            catalog_cancel: None,
            show_catalog_licence: false,
            rc_astro_on: false,
            rc_astro_path: None,
            rc_astro_status: crate::actions::RcAstroStatus::Unknown,
            rc_astro_check_gen: 0,
            ffmpeg_path: None,
            ffmpeg_status: crate::actions::FfmpegStatus::Checking,
            ffmpeg_check_gen: 0,
            ffmpeg_cancel: None,
            video_left_out: false,
            preview_rc_astro: Default::default(),
            preview_rc_astro_pending: Default::default(),
            preview_meteors: None,
            preview_keeps: None,
            preview_keeps_pending: None,
            meteors_shown: false,
            found_scan_mask: None,
            scan_frames_pending: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        let (tx, rx) = mpsc::channel();
        let slot = Arc::new((Mutex::new(FrameLoadSlot { pending: None, shutdown: false }), Condvar::new()));
        Self::with_defaults(tx, rx, slot)
    }

    pub(crate) fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let frame_loader_slot = Arc::new((
            Mutex::new(FrameLoadSlot {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        Self::spawn_frame_loader_worker(Arc::clone(&frame_loader_slot), tx.clone());

        let mut app = Self::with_defaults(tx, rx, frame_loader_slot);
        app.watermark_presets = list_watermark_presets();

        if let Some(storage) = cc.storage {
            if let Some(saved) = eframe::get_value::<PersistedGuiState>(storage, eframe::APP_KEY) {
                app.restore_persisted(saved);
            }
        }
        app.start_catalog_check();
        app.start_rc_astro_check();
        app.start_ffmpeg_check();
        crate::ui::icons::install_fonts(&cc.egui_ctx);
        crate::ui::theme::install(&cc.egui_ctx, app.theme);
        app
    }

    /// Everything below the top bar. Returns the area of the picture.
    pub(crate) fn show_main_area(&mut self, ctx: &egui::Context) -> egui::Rect {
        self.show_sidebar(ctx);
        // Before the frames panel: the bottom bar needs the width more than the list its height.
        self.show_bottom_bar(ctx);
        self.show_frames_panel(ctx);
        self.show_viewport_toolbar(ctx);
        let canvas_rect = ctx.available_rect();
        self.show_canvas(ctx);
        canvas_rect
    }

    /// The calibration folder of the previous run with its frames. Says so when they are gone:
    /// the next result would be uncalibrated without a word.
    fn restore_calibration(&mut self, kind: &str, dir: Option<PathBuf>) -> Option<(PathBuf, Vec<PathBuf>)> {
        let dir = dir?;
        match discover_frames_in_dir(&dir) {
            Ok(frames) if !frames.is_empty() => Some((dir, frames)),
            _ => {
                self.notify(
                    ToastKind::Warning,
                    format!("No {kind} frames found in {}. Stacking runs without them.", dir.display()),
                );
                None
            }
        }
    }

    /// Applies the state saved by the previous run.
    pub(crate) fn restore_persisted(&mut self, saved: PersistedGuiState) {
        self.apply_stack_preset(&saved.preset);
        // Keep the "modified" mark across restarts: compare against what the settings were
        // applied from, not against the restored settings themselves.
        let baseline = saved.baseline_preset.clone().or_else(|| {
            StackPreset::builtin_presets()
                .into_iter()
                .chain(std::iter::once(StackPreset::default()))
                .find(|p| p.name == saved.preset.name)
        });
        if let Some(b) = baseline {
            let settings = self.to_stack_preset();
            self.apply_stack_preset(&b);
            self.baseline_preset = self.to_stack_preset();
            let keep = self.baseline_preset.clone();
            self.apply_stack_preset(&settings);
            self.baseline_preset = keep;
        }
        self.theme = saved.theme;
        self.compute = saved.compute;
        // One-time v0.5.0 migration: pre-v0.5.0 versions persisted the hidden default
        // `ComputeMode::Cpu`; upgrade those once to `AutoFastest` while respecting any
        // explicit `Cpu` choice saved on `settings_version >= 1`.
        if saved.settings_version < CURRENT_SETTINGS_VERSION
            && self.compute.compute_mode == ComputeMode::Cpu
        {
            self.compute.compute_mode = ComputeMode::AutoFastest;
        }
        self.stage_cache
            .set_budget_mb(self.compute.effective_cache_budget_mb());
        self.auto_preview = saved.auto_preview;
        self.optics_override = saved.optics_override;
        // The develop look is session state like orientation: restored as saved, not reset
        // by the preset baseline juggling above.
        self.cfg.develop = saved.preset.develop.clone();
        self.cfg.keyframes.exif_compensation = saved.preset.exif_compensation;
        // Preserve orientation & watermark across restarts (falling back to legacy preset fields if needed)
        self.cfg.orientation = if !saved.orientation.is_identity() {
            saved.orientation
        } else {
            saved.preset.orientation
        };
        self.cfg.watermark = if saved.watermark != WatermarkConfig::default() {
            saved.watermark
        } else {
            saved.preset.watermark
        };
        self.watermark_cache_path = None;
        self.open_section = saved.open_section;
        self.recent = saved.recent.clone();
        if self.recent.entries().is_empty() {
            // First launch after upgrade: seed from the single remembered folder (count/time unknown).
            if let Some(d) = saved.last_input_dir.clone() {
                self.recent.touch(d, 0, 0);
            }
        }
        self.preview_exposure = saved.preview_exposure.clamp(-2.0, 4.0);
        self.show_stars_overlay = saved.show_stars_overlay;
        self.show_mask_overlay = saved.show_mask_overlay;
        self.mask_overlay = MaskOverlayStyle {
            opacity_pct: saved.mask_overlay.opacity_pct.clamp(0.0, 100.0),
            ..saved.mask_overlay
        };
        self.show_frames_panel = saved.show_frames_panel;
        self.meteor_use_current_ref = saved.meteor_use_current_ref;
        self.brush_radius_norm = saved.brush_radius_norm.clamp(0.01, 0.20);
        self.last_input_dir = saved.last_input_dir.filter(|d| d.is_dir());
        if saved.last_output_dir.as_ref().is_some_and(|d| d.is_dir()) {
            self.output_dir = saved.last_output_dir;
            self.output_dir_is_auto = false;
        }
        if let Some((dir, frames)) = self.restore_calibration("dark", saved.last_dark_dir) {
            self.dark_dir = Some(dir);
            self.dark_frames = frames;
        }
        if let Some((dir, frames)) = self.restore_calibration("flat", saved.last_flat_dir) {
            self.flat_dir = Some(dir);
            self.flat_frames = frames;
        }
        self.catalog_path = saved.catalog_path;
        self.catalog_licence_accepted = saved.catalog_licence_accepted;
        self.catalog_offer_answered = saved.catalog_offer_answered;
        self.rc_astro_on = saved.rc_astro_on;
        self.rc_astro_path = saved.rc_astro_path;
        self.ffmpeg_path = saved.ffmpeg_path;
    }

}

impl eframe::App for TlStackApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.to_persisted_state());
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.now = ctx.input(|i| i.time);
        self.toasts.prune(self.now);
        self.poll_messages(ctx);
        if self.last_mem_poll.elapsed() >= Duration::from_millis(500) {
            self.last_mem_poll = Instant::now();
            self.cached_mem = process_memory_mb();
        }

        // Handle folder / file drag-and-drop
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(first) = dropped.first() {
            if first.is_dir() {
                self.load_input_dir(first.clone());
            } else if let Some(parent) = first.parent() {
                self.load_input_dir(parent.to_path_buf());
            }
        }

        self.refresh_when_due(ctx);
        self.follow_zoom_with_resolution(ctx);
        self.rebuild_textures_if_needed(ctx);
        self.handle_keyboard_shortcuts(ctx);

        self.show_top_bar(ctx);
        let canvas_rect = self.show_main_area(ctx);
        self.show_toast_layer(ctx, canvas_rect);
        #[cfg(debug_assertions)]
        crate::ui::gallery::show(ctx);
    }
}

impl TlStackApp {
    /// Debounced (~180 ms) automatic proxy preview refresh when Auto mode is enabled.
    pub(crate) fn refresh_when_due(&mut self, ctx: &egui::Context) {
        // Without Auto mode this marks the picture as old.
        self.redraw_when_meteors_switch();
        if self.auto_preview {
            self.redraw_when_star_shape_switches();
            // Not in the middle of a brush stroke: that would stop the brush for a moment.
            let painting = self.mask_stroke_active && ctx.input(|i| i.pointer.primary_down());
            if let Some(since) = self.pending_preview_since.filter(|_| !painting) {
                let elapsed = self.now - since;
                if elapsed >= 0.18 {
                    self.pending_preview_since = None;
                    self.preview_full_res = false;
                    self.textures_dirty = true;
                } else {
                    let wait_ms = ((0.18 - elapsed) * 1000.0).ceil().max(16.0) as u64;
                    ctx.request_repaint_after(Duration::from_millis(wait_ms));
                }
            }
        }
    }
}
