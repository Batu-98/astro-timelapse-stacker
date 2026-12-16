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
    pub(crate) enable_video: bool,
    pub(crate) video_codec: VideoCodec,
    pub(crate) video_fps: u32,
    pub(crate) video_filename: String,
    pub(crate) enable_meteor_tiff: bool,
    pub(crate) meteor_sensitivity: MeteorSensitivity,
    pub(crate) meteor_align_to_ref: bool,
    pub(crate) meteor_use_current_ref: bool,
    pub(crate) meteor_filename: String,

    // Timeline & image preview state
    pub(crate) current_frame_idx: usize,
    pub(crate) current_image: Option<LinearImage>,
    pub(crate) stacked_preview: Option<LinearImage>,
    pub(crate) preview_stars: Vec<Star>,
    pub(crate) preview_stats: String,
    pub(crate) preview_exposure: f32,
    pub(crate) show_stars_overlay: bool,
    pub(crate) show_mask_overlay: bool,
    pub(crate) view_mode: PreviewViewMode,
    pub(crate) split_pos: f32,
    pub(crate) dragging_split: bool,

    // Textures
    pub(crate) orig_tex: Option<egui::TextureHandle>,
    pub(crate) stacked_tex: Option<egui::TextureHandle>,
    pub(crate) mask_tex: Option<egui::TextureHandle>,
    pub(crate) textures_dirty: bool,
    pub(crate) mask_tex_dirty: bool,

    // Sky mask & editing tools (maintained at compact mask resolution <= 1200px for snappy painting)
    pub(crate) sky_mask: Option<SkyMask>,
    pub(crate) mask_undo_stack: Vec<SkyMask>,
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
    pub(crate) last_run_banner: Option<RunBanner>,
    pub(crate) last_mem_poll: Instant,
    pub(crate) cached_mem: Option<ProcessMemoryMb>,
    pub(crate) status_line: String,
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
    pub(crate) fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Sleek dark astro-friendly palette
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = egui::Color32::from_rgb(18, 20, 28);
        visuals.window_fill = egui::Color32::from_rgb(22, 25, 34);
        visuals.extreme_bg_color = egui::Color32::from_rgb(10, 12, 18);
        cc.egui_ctx.set_visuals(visuals);

        let (tx, rx) = mpsc::channel();
        let frame_loader_slot = Arc::new((
            Mutex::new(FrameLoadSlot {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        Self::spawn_frame_loader_worker(Arc::clone(&frame_loader_slot), tx.clone());

        let mut app = Self {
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
            enable_video: false,
            video_codec: VideoCodec::H264Mp4,
            video_fps: 24,
            video_filename: "timelapse_stacked.mp4".to_string(),
            enable_meteor_tiff: false,
            meteor_sensitivity: MeteorSensitivity::Medium,
            meteor_align_to_ref: false,
            meteor_use_current_ref: false,
            meteor_filename: "meteors_layers.tif".to_string(),
            current_frame_idx: 0,
            current_image: None,
            stacked_preview: None,
            preview_stars: Vec::new(),
            preview_stats: String::new(),
            preview_exposure: 0.0,
            show_stars_overlay: false,
            show_mask_overlay: true,
            view_mode: PreviewViewMode::Original,
            split_pos: 0.5,
            dragging_split: false,
            orig_tex: None,
            stacked_tex: None,
            mask_tex: None,
            textures_dirty: false,
            mask_tex_dirty: false,
            sky_mask: None,
            mask_undo_stack: Vec::new(),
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
            last_run_banner: None,
            last_mem_poll: Instant::now() - Duration::from_secs(5),
            cached_mem: process_memory_mb(),
            status_line: "Drop a folder of RAW/TIFF/PNG frames or click 'Open Input Folder' (or 'Generate Demo').".into(),
        };

        if let Some(storage) = cc.storage {
            if let Some(saved) = eframe::get_value::<PersistedGuiState>(storage, eframe::APP_KEY) {
                app.apply_stack_preset(&saved.preset);
                app.preview_exposure = saved.preview_exposure.clamp(-2.0, 4.0);
                app.show_stars_overlay = saved.show_stars_overlay;
                app.show_mask_overlay = saved.show_mask_overlay;
                app.show_frames_panel = saved.show_frames_panel;
                app.meteor_use_current_ref = saved.meteor_use_current_ref;
                app.brush_radius_norm = saved.brush_radius_norm.clamp(0.01, 0.20);
                app.last_input_dir = saved.last_input_dir.filter(|d| d.is_dir());
                if saved.last_output_dir.as_ref().is_some_and(|d| d.is_dir()) {
                    app.output_dir = saved.last_output_dir;
                    app.output_dir_is_auto = false;
                }
                if let Some(ddir) = saved.last_dark_dir.filter(|d| d.is_dir()) {
                    if let Ok(fs) = discover_frames_in_dir(&ddir) {
                        if !fs.is_empty() {
                            app.dark_dir = Some(ddir);
                            app.dark_frames = fs;
                        }
                    }
                }
                if let Some(fdir) = saved.last_flat_dir.filter(|d| d.is_dir()) {
                    if let Ok(fs) = discover_frames_in_dir(&fdir) {
                        if !fs.is_empty() {
                            app.flat_dir = Some(fdir);
                            app.flat_frames = fs;
                        }
                    }
                }
            }
        }
        app
    }

}

impl eframe::App for TlStackApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.to_persisted_state());
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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

        self.rebuild_textures_if_needed(ctx);
        self.handle_keyboard_shortcuts(ctx);

        self.show_sidebar(ctx);
        self.show_frames_panel(ctx);
        self.show_bottom_bar(ctx);
        self.show_viewport_toolbar(ctx);
        self.show_canvas(ctx);
    }
}
