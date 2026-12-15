#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig};
use tlstack_core::{
    build_master_dark_from_paths, build_master_flat_from_paths, decode_frame,
    discover_frames_in_dir, plan_windows, preview_single_window_with_masters, process_memory_mb,
    process_sequence_with_masters, save_image, DecodedFrame, EdgeHandling, GroundMode,
    InputColorSpace, LinearImage, MasterDark, MasterFlat, MeteorCoordMode, MeteorSensitivity,
    OutputFormat, OutputGamma, PresetStackMode, PreviewResult, ProcessMemoryMb, ProgressUpdate,
    RunReport, SkyMask, StackConfig, StackPreset, Star, VideoCodec,
};

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "Unknown worker panic".to_string()
    }
}

fn main() -> eframe::Result<()> {
    tlstack_core::init_stderr_logger();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Timelapse Stacker — Night Sky Astro Stacker")
            .with_inner_size([1320.0, 840.0])
            .with_min_inner_size([960.0, 620.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "Timelapse Stacker",
        options,
        Box::new(|cc| Ok(Box::new(TlStackApp::new(cc)))),
    )
}

fn format_eta(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn short_path_display(path: &Path) -> String {
    let full = path.display().to_string();
    if full.chars().count() <= 38 {
        return full;
    }
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if comps.len() >= 2 {
        format!(".../{}/{}", comps[comps.len() - 2], comps[comps.len() - 1])
    } else {
        full
    }
}

fn open_in_file_manager(path: &Path) -> Result<(), String> {
    let target = if path.exists() {
        path.to_path_buf()
    } else if let Some(parent) = path.parent() {
        if parent.exists() {
            parent.to_path_buf()
        } else {
            return Err(format!("Path does not exist: {}", path.display()));
        }
    } else {
        return Err(format!("Path does not exist: {}", path.display()));
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer");
        c.arg(&target);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(&target);
        c
    };
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&target);
        c
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open {}: {e}", target.display()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct PersistedGuiState {
    preset: StackPreset,
    preview_exposure: f32,
    show_stars_overlay: bool,
    show_mask_overlay: bool,
    show_frames_panel: bool,
    meteor_use_current_ref: bool,
    brush_radius_norm: f32,
    last_input_dir: Option<PathBuf>,
    last_output_dir: Option<PathBuf>,
    last_dark_dir: Option<PathBuf>,
    last_flat_dir: Option<PathBuf>,
}

impl Default for PersistedGuiState {
    fn default() -> Self {
        Self {
            preset: StackPreset::default(),
            preview_exposure: 0.0,
            show_stars_overlay: false,
            show_mask_overlay: true,
            show_frames_panel: true,
            meteor_use_current_ref: false,
            brush_radius_norm: 0.05,
            last_input_dir: None,
            last_output_dir: None,
            last_dark_dir: None,
            last_flat_dir: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewViewMode {
    Original,
    Split,
    Stacked,
}

#[derive(Clone)]
enum RunBanner {
    BatchSuccess {
        output_dir: PathBuf,
        summary: String,
        had_warnings: bool,
    },
    QueueSuccess {
        summary: String,
        had_warnings: bool,
    },
    Error(String),
}

#[derive(Clone)]
struct BatchJob {
    label: String,
    input_dir: PathBuf,
    input_frames: Vec<PathBuf>,
    output_dir: PathBuf,
    dark_frames: Vec<PathBuf>,
    flat_frames: Vec<PathBuf>,
    sky_mask: Option<SkyMask>,
    cfg: StackConfig,
}

struct QueueSummary {
    jobs_completed: usize,
    total_output_frames: usize,
    total_meteor_layers: usize,
    elapsed_secs: f64,
    alignment_failures: usize,
    peak_rss_mb: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CanvasTool {
    Pan,
    PaintSky,
    EraseGround,
    HorizonLine,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StackModeChoice {
    KappaSigma,
    Mean,
    Median,
}

enum WorkerMsg {
    FrameLoaded {
        session_id: u64,
        index: usize,
        image: LinearImage,
    },
    MastersBuilt {
        dark_key: Option<(Vec<PathBuf>, InputColorSpace)>,
        dark: Option<Arc<MasterDark>>,
        flat_key: Option<(Vec<PathBuf>, InputColorSpace)>,
        flat: Option<Arc<MasterFlat>>,
    },
    PreviewDone {
        session_id: u64,
        result: Result<PreviewResult, String>,
    },
    BatchProgress(ProgressUpdate),
    BatchDone {
        output_dir: PathBuf,
        result: Result<RunReport, String>,
    },
    QueueProgress {
        job_idx: usize,
        job_count: usize,
        job_label: String,
        update: ProgressUpdate,
    },
    QueueDone(Result<QueueSummary, String>),
    DemoGenerated(Result<PathBuf, String>),
    Error(String),
}

struct FrameLoadSlot {
    pending: Option<(u64, usize, PathBuf, InputColorSpace)>,
    shutdown: bool,
}

struct TlStackApp {
    // Session & sequence/calibration folders
    session_id: u64,
    input_dir: Option<PathBuf>,
    last_input_dir: Option<PathBuf>,
    input_frames: Vec<PathBuf>,
    frame_enabled: Vec<bool>,
    frame_sizes_bytes: Vec<Option<u64>>,
    frame_filter: String,
    show_frames_panel: bool,
    output_dir: Option<PathBuf>,
    output_dir_is_auto: bool,
    dark_dir: Option<PathBuf>,
    dark_frames: Vec<PathBuf>,
    flat_dir: Option<PathBuf>,
    flat_frames: Vec<PathBuf>,

    // Multi-folder batch queue & presets
    batch_queue: Vec<BatchJob>,
    selected_preset_name: String,

    // Cached calibration masters (reused across previews & batch)
    cached_dark_key: Option<(Vec<PathBuf>, InputColorSpace)>,
    cached_master_dark: Option<Arc<MasterDark>>,
    cached_flat_key: Option<(Vec<PathBuf>, InputColorSpace)>,
    cached_master_flat: Option<Arc<MasterFlat>>,

    // Config state
    cfg: StackConfig,
    mode_choice: StackModeChoice,
    kappa: f32,
    enable_hot_pixel: bool,
    hot_pixel_sigma: f32,
    enable_video: bool,
    video_codec: VideoCodec,
    video_fps: u32,
    video_filename: String,
    enable_meteor_tiff: bool,
    meteor_sensitivity: MeteorSensitivity,
    meteor_align_to_ref: bool,
    meteor_use_current_ref: bool,
    meteor_filename: String,

    // Timeline & image preview state
    current_frame_idx: usize,
    current_image: Option<LinearImage>,
    stacked_preview: Option<LinearImage>,
    preview_stars: Vec<Star>,
    preview_stats: String,
    preview_exposure: f32,
    show_stars_overlay: bool,
    show_mask_overlay: bool,
    view_mode: PreviewViewMode,
    split_pos: f32,
    dragging_split: bool,

    // Textures
    orig_tex: Option<egui::TextureHandle>,
    stacked_tex: Option<egui::TextureHandle>,
    mask_tex: Option<egui::TextureHandle>,
    textures_dirty: bool,
    mask_tex_dirty: bool,

    // Sky mask & editing tools (maintained at compact mask resolution <= 1200px for snappy painting)
    sky_mask: Option<SkyMask>,
    mask_undo_stack: Vec<SkyMask>,
    mask_stroke_active: bool,
    tool: CanvasTool,
    brush_radius_norm: f32,
    horizon_drag_start: Option<(f32, f32)>,
    horizon_drag_cur: Option<(f32, f32)>,

    // Viewport pan & zoom
    zoom: f32,
    pan: egui::Vec2,
    last_viewport_size: egui::Vec2,

    // Async worker communication & single debounced frame-loader thread
    tx: mpsc::Sender<WorkerMsg>,
    rx: mpsc::Receiver<WorkerMsg>,
    frame_loader_slot: Arc<(Mutex<FrameLoadSlot>, Condvar)>,
    is_loading_frame: bool,
    is_previewing: bool,
    is_batch_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress: Option<ProgressUpdate>,
    queue_progress_frac: Option<f32>,
    last_run_banner: Option<RunBanner>,
    last_mem_poll: Instant,
    cached_mem: Option<ProcessMemoryMb>,
    status_line: String,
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
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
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

    fn spawn_frame_loader_worker(
        slot: Arc<(Mutex<FrameLoadSlot>, Condvar)>,
        tx: mpsc::Sender<WorkerMsg>,
    ) {
        std::thread::spawn(move || {
            let (lock, cvar) = &*slot;
            loop {
                let req = {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    while guard.pending.is_none() && !guard.shutdown {
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    if guard.shutdown {
                        return;
                    }
                    guard.pending.take()
                };
                let Some((session_id, idx, path, input_color)) = req else {
                    continue;
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    decode_frame(&path, input_color).map(|dec| match dec {
                        DecodedFrame::Bayer(b) => tlstack_core::demosaic::demosaic_bayer(&b),
                        DecodedFrame::LinearRgb(img) => img,
                    })
                }));
                match outcome {
                    Ok(Ok(image)) => {
                        let _ = tx.send(WorkerMsg::FrameLoaded {
                            session_id,
                            index: idx,
                            image,
                        });
                    }
                    Ok(Err(e)) => {
                        let _ = tx.send(WorkerMsg::Error(format!("Frame decode failed: {e}")));
                    }
                    Err(p) => {
                        let _ = tx.send(WorkerMsg::Error(format!(
                            "Frame decode panicked: {}",
                            panic_payload_to_string(p)
                        )));
                    }
                }
            }
        });
    }

    fn current_fit_img_scale(&self, ctx: &egui::Context) -> Option<f32> {
        let img = self.current_image.as_ref()?;
        if self.last_viewport_size.x <= 1.0 || self.last_viewport_size.y <= 1.0 {
            return None;
        }
        let ppp = ctx.pixels_per_point();
        let sx = (self.last_viewport_size.x * ppp) / (img.width.max(1) as f32);
        let sy = (self.last_viewport_size.y * ppp) / (img.height.max(1) as f32);
        Some(sx.min(sy))
    }

    fn build_effective_config_for_output(&self, out_dir: Option<&std::path::Path>) -> StackConfig {
        let mut cfg = self.to_stack_preset().to_stack_config(out_dir);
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

    fn build_effective_config(&self) -> StackConfig {
        self.build_effective_config_for_output(self.output_dir.as_deref())
    }

    fn to_stack_preset(&self) -> StackPreset {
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
        preset.enable_meteor_tiff = self.enable_meteor_tiff;
        preset.meteor_sensitivity = self.meteor_sensitivity;
        preset.meteor_align_to_ref = self.meteor_align_to_ref;
        preset.meteor_filename = self.meteor_filename.clone();
        preset
    }

    fn apply_stack_preset(&mut self, p: &StackPreset) {
        self.selected_preset_name = if p.name.trim().is_empty() {
            "Custom".to_string()
        } else {
            p.name.clone()
        };
        self.cfg = p.to_stack_config(self.output_dir.as_deref());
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
        self.enable_meteor_tiff = p.enable_meteor_tiff;
        self.meteor_sensitivity = p.meteor_sensitivity;
        self.meteor_align_to_ref = p.meteor_align_to_ref;
        self.meteor_filename = p.meteor_filename.clone();
        self.mask_tex_dirty = true;
    }

    fn to_persisted_state(&self) -> PersistedGuiState {
        PersistedGuiState {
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
        }
    }

    fn new_session(&mut self) {
        if self.is_batch_running || self.is_previewing {
            self.status_line = "Wait for current job to finish or cancel it before starting a new session.".into();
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
        self.sky_mask = None;
        self.mask_undo_stack.clear();
        self.mask_stroke_active = false;
        self.tool = CanvasTool::Pan;
        self.horizon_drag_start = None;
        self.horizon_drag_cur = None;
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.is_loading_frame = false;
        self.progress = None;
        self.queue_progress_frac = None;
        self.last_run_banner = None;
        self.status_line = "Started a new session. Drop a folder or click 'Open Input Folder'.".into();
    }

    fn reset_settings_to_defaults(&mut self) {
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
        self.status_line = "Reset stacking and preview settings to defaults.".into();
    }

    fn push_mask_undo(&mut self) {
        if let Some(m) = &self.sky_mask {
            const MAX_UNDO: usize = 15;
            if self.mask_undo_stack.len() >= MAX_UNDO {
                self.mask_undo_stack.remove(0);
            }
            self.mask_undo_stack.push(m.clone());
        }
    }

    fn undo_mask(&mut self) {
        if let Some(prev) = self.mask_undo_stack.pop() {
            self.sky_mask = Some(prev);
            self.mask_tex_dirty = true;
            self.status_line = format!(
                "Undid sky mask edit ({} undo step(s) left).",
                self.mask_undo_stack.len()
            );
        }
    }

    fn enabled_frame_count(&self) -> usize {
        self.frame_enabled.iter().filter(|&&e| e).count()
    }

    fn enabled_frames(&self) -> Vec<PathBuf> {
        self.input_frames
            .iter()
            .zip(self.frame_enabled.iter())
            .filter_map(|(p, &en)| if en { Some(p.clone()) } else { None })
            .collect()
    }

    /// Returns the original indices (in `self.input_frames`) that belong to the preview window
    /// around `self.current_frame_idx` among enabled frames.
    fn preview_window_original_indices(&self) -> HashSet<usize> {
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

    fn select_frame(&mut self, new_idx: usize) {
        if new_idx >= self.input_frames.len() || new_idx == self.current_frame_idx {
            return;
        }
        self.stacked_preview = None;
        self.stacked_tex = None;
        self.preview_stars.clear();
        self.view_mode = PreviewViewMode::Original;
        self.request_load_frame(new_idx);
    }

    fn step_frame(&mut self, delta: isize) {
        if self.input_frames.is_empty() {
            return;
        }
        let max_idx = (self.input_frames.len() - 1) as isize;
        let next = (self.current_frame_idx as isize + delta).clamp(0, max_idx) as usize;
        self.select_frame(next);
    }

    fn load_input_dir(&mut self, dir: PathBuf) {
        match discover_frames_in_dir(&dir) {
            Ok(frames) if !frames.is_empty() => {
                self.session_id = self.session_id.wrapping_add(1);
                self.status_line = format!("Loaded {} frames from {}", frames.len(), dir.display());
                if self.output_dir.is_none() || self.output_dir_is_auto {
                    self.output_dir = Some(dir.join("stacked_out"));
                    self.output_dir_is_auto = true;
                }
                // Auto-load sky_mask.png if present in the input folder (e.g. from demo generator)
                let auto_mask = dir.join("sky_mask.png");
                if auto_mask.exists() {
                    match SkyMask::load_png(&auto_mask) {
                        Ok(m) => {
                            self.sky_mask = Some(m);
                            self.mask_tex_dirty = true;
                        }
                        Err(e) => {
                            self.sky_mask = None;
                            self.status_line =
                                format!("Loaded {} frames, but failed loading sky_mask.png: {e}", frames.len());
                        }
                    }
                } else {
                    self.sky_mask = None;
                    self.mask_tex = None;
                }
                self.mask_undo_stack.clear();
                self.frame_sizes_bytes = frames
                    .iter()
                    .map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                    .collect();
                self.frame_enabled = vec![true; frames.len()];
                self.frame_filter.clear();
                self.input_dir = Some(dir.clone());
                self.last_input_dir = Some(dir);
                self.input_frames = frames;
                self.current_frame_idx = self.input_frames.len() / 2;
                self.stacked_preview = None;
                self.stacked_tex = None;
                self.view_mode = PreviewViewMode::Original;
                self.preview_stars.clear();
                self.progress = None;
                self.queue_progress_frac = None;
                self.last_run_banner = None;
                self.zoom = 1.0;
                self.pan = egui::Vec2::ZERO;
                self.request_load_frame(self.current_frame_idx);
            }
            Ok(_) => {
                self.status_line = format!(
                    "No supported RAW/TIFF/PNG/JPEG images found in {}",
                    dir.display()
                );
            }
            Err(e) => {
                self.status_line = format!("Error reading directory: {e}");
            }
        }
    }

    fn request_load_frame(&mut self, idx: usize) {
        if idx >= self.input_frames.len() {
            return;
        }
        self.current_frame_idx = idx;
        self.is_loading_frame = true;
        let session_id = self.session_id;
        let path = self.input_frames[idx].clone();
        let input_color = self.cfg.input_color;
        let (lock, cvar) = &*self.frame_loader_slot;
        if let Ok(mut guard) = lock.lock() {
            guard.pending = Some((session_id, idx, path, input_color));
            cvar.notify_one();
        }
    }

    fn resolve_cached_masters(
        &self,
        input_color: InputColorSpace,
    ) -> (
        Option<Arc<MasterDark>>,
        Option<Arc<MasterFlat>>,
        Vec<PathBuf>,
        Vec<PathBuf>,
    ) {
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

    fn build_missing_masters_and_notify(
        dark_cached: Option<Arc<MasterDark>>,
        flat_cached: Option<Arc<MasterFlat>>,
        darks: &[PathBuf],
        flats: &[PathBuf],
        input_color: InputColorSpace,
        tx: &mpsc::Sender<WorkerMsg>,
    ) -> tlstack_core::Result<(Option<Arc<MasterDark>>, Option<Arc<MasterFlat>>)> {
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

    fn request_preview_stack(&mut self) {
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
            self.status_line = "No frames enabled. Enable frames in the Frames list first.".into();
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
        self.status_line = format!(
            "Stacking preview window (N={}) around frame {}...",
            self.cfg.window_size,
            self.current_frame_idx + 1
        );
        let session_id = self.session_id;
        let mask = self.sky_mask.clone();
        let cfg = self.build_effective_config();
        let (dark_cached, flat_cached, darks, flats) = self.resolve_cached_masters(cfg.input_color);
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (master_dark, master_flat) = Self::build_missing_masters_and_notify(
                    dark_cached,
                    flat_cached,
                    &darks,
                    &flats,
                    cfg.input_color,
                    &tx,
                )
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

    fn start_batch_stack(&mut self) {
        if self.input_frames.is_empty() || self.is_batch_running {
            return;
        }
        let frames = self.enabled_frames();
        if frames.is_empty() {
            self.status_line = "No frames enabled. Enable frames in the Frames list first.".into();
            return;
        }
        let needs_out = self.cfg.write_sequence
            || (self.enable_video && !PathBuf::from(&self.video_filename).is_absolute())
            || (self.enable_meteor_tiff && !PathBuf::from(&self.meteor_filename).is_absolute());
        let out_dir = match &self.output_dir {
            Some(d) => d.clone(),
            None if needs_out => {
                self.status_line = "Please select an output folder first.".into();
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
        self.last_run_banner = None;
        self.status_line = format!("Starting batch stacking ({} active frames)...", frames.len());

        let mask = self.sky_mask.clone();
        let (dark_cached, flat_cached, darks, flats) = self.resolve_cached_masters(cfg.input_color);
        let tx = self.tx.clone();
        let out_dir_done = out_dir.clone();

        std::thread::spawn(move || {
            let tx_prog = tx.clone();
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (master_dark, master_flat) = Self::build_missing_masters_and_notify(
                    dark_cached,
                    flat_cached,
                    &darks,
                    &flats,
                    cfg.input_color,
                    &tx,
                )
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

    fn add_current_to_queue(&mut self) {
        let active_frames = self.enabled_frames();
        if active_frames.is_empty() {
            self.status_line = "Load and enable at least one frame before queueing.".into();
            return;
        }
        let Some(input_dir) = self.input_dir.clone() else {
            self.status_line = "No input folder selected.".into();
            return;
        };
        let output_dir = self
            .output_dir
            .clone()
            .unwrap_or_else(|| input_dir.join("stacked_out"));
        let cfg = self.build_effective_config_for_output(Some(&output_dir));
        if !cfg.write_sequence && cfg.video_export.is_none() && cfg.meteor_export.is_none() {
            self.status_line =
                "Enable image sequence, video export, or meteor TIFF export before queueing."
                    .into();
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
        self.status_line = format!(
            "Added '{}' ({} frames) to batch queue ({} queued).",
            label,
            frame_count,
            self.batch_queue.len()
        );
    }

    fn add_folders_to_queue(&mut self, dirs: Vec<PathBuf>) {
        let preset = self.to_stack_preset();
        let mut added = 0usize;
        let mut skipped = 0usize;
        for dir in dirs {
            match discover_frames_in_dir(&dir) {
                Ok(frames) if !frames.is_empty() => {
                    let output_dir = dir.join("stacked_out");
                    let cfg = preset.to_stack_config(Some(&output_dir));
                    if !cfg.write_sequence
                        && cfg.video_export.is_none()
                        && cfg.meteor_export.is_none()
                    {
                        self.status_line =
                            "Enable image sequence, video export, or meteor TIFF export before queueing."
                                .into();
                        return;
                    }
                    let auto_mask = dir.join("sky_mask.png");
                    let sky_mask = if auto_mask.exists() {
                        match SkyMask::load_png(&auto_mask) {
                            Ok(m) => Some(m),
                            Err(e) => {
                                self.status_line = format!(
                                    "Warning: failed loading {}: {e}",
                                    auto_mask.display()
                                );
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
        self.status_line = if skipped > 0 {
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
    }

    fn start_batch_queue(&mut self) {
        if self.batch_queue.is_empty() || self.is_batch_running || self.is_previewing {
            return;
        }
        let jobs = self.batch_queue.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        self.is_batch_running = true;
        self.progress = None;
        self.queue_progress_frac = Some(0.0);
        self.last_run_banner = None;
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
                                build_master_dark_from_paths(&job.dark_frames, job.cfg.input_color)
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
                                build_master_flat_from_paths(&job.flat_frames, job.cfg.input_color)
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

    fn start_generate_demo(&mut self, dir: PathBuf) {
        self.status_line = format!("Generating synthetic demo sequence in {}...", dir.display());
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

    fn ensure_mask_initialized(&mut self) {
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

    fn poll_messages(&mut self, ctx: &egui::Context) {
        let mut got_any = false;
        while let Ok(msg) = self.rx.try_recv() {
            got_any = true;
            match msg {
                WorkerMsg::FrameLoaded {
                    session_id,
                    index,
                    image,
                } => {
                    if session_id == self.session_id && index == self.current_frame_idx {
                        self.is_loading_frame = false;
                        self.current_image = Some(image);
                        self.ensure_mask_initialized();
                        self.textures_dirty = true;
                    }
                }
                WorkerMsg::MastersBuilt {
                    dark_key,
                    dark,
                    flat_key,
                    flat,
                } => {
                    if dark_key.is_some() {
                        self.cached_dark_key = dark_key;
                        self.cached_master_dark = dark;
                    }
                    if flat_key.is_some() {
                        self.cached_flat_key = flat_key;
                        self.cached_master_flat = flat;
                    }
                }
                WorkerMsg::PreviewDone {
                    session_id,
                    result: Ok(res),
                } => {
                    self.is_previewing = false;
                    if session_id != self.session_id {
                        continue;
                    }
                    self.current_image = Some(res.reference_image);
                    self.stacked_preview = Some(res.stacked_image);
                    self.preview_stars = res.reference_stars;
                    self.view_mode = PreviewViewMode::Split;
                    self.textures_dirty = true;
                    self.preview_stats = if res.alignment_failures > 0 {
                        format!(
                            "Preview ready in {:.2}s | {} matched stars | RMS {:.2}px | skipped {} unaligned",
                            res.elapsed_secs, res.avg_inliers, res.avg_rms_px, res.alignment_failures
                        )
                    } else {
                        format!(
                            "Preview ready in {:.2}s | {} matched stars | RMS {:.2}px",
                            res.elapsed_secs, res.avg_inliers, res.avg_rms_px
                        )
                    };
                    self.status_line = self.preview_stats.clone();
                }
                WorkerMsg::PreviewDone {
                    session_id,
                    result: Err(e),
                } => {
                    self.is_previewing = false;
                    if session_id == self.session_id {
                        self.status_line = format!("Preview error: {e}");
                    }
                }
                WorkerMsg::BatchProgress(p) => {
                    let eta_part = p
                        .eta_secs
                        .filter(|e| *e > 0.5)
                        .map(|e| format!(" | ETA {}", format_eta(e)))
                        .unwrap_or_default();
                    let ram_part = p
                        .rss_mb
                        .map(|mb| format!(" | RAM {:.0}MB", mb))
                        .unwrap_or_default();
                    if let (Some(rss), Some(peak)) = (p.rss_mb, p.peak_rss_mb) {
                        self.cached_mem = Some(ProcessMemoryMb {
                            rss_mb: rss,
                            peak_rss_mb: peak,
                        });
                    }
                    let skip_part = if p.alignment_failures > 0 {
                        format!(" | skipped={}", p.alignment_failures)
                    } else {
                        String::new()
                    };
                    self.status_line = format!(
                        "{} — {} | {:.2} fps{}{} | stars={} rms={:.2}px{}",
                        p.stage,
                        p.current_frame_name,
                        p.frames_per_sec,
                        eta_part,
                        ram_part,
                        p.matched_stars,
                        p.rms_error_px,
                        skip_part
                    );
                    self.queue_progress_frac = None;
                    self.progress = Some(p);
                }
                WorkerMsg::BatchDone {
                    output_dir,
                    result: Ok(report),
                } => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let peak_part = report
                        .peak_rss_mb
                        .map(|mb| format!(" | peak {:.0} MB", mb))
                        .unwrap_or_default();
                    let meteor_part = match &report.meteor_report {
                        Some(mr) if mr.layers_written > 0 => format!(
                            " | Meteor TIFF: {} layers ({} Meteor, {} Plane?, {} Sat?)",
                            mr.layers_written, mr.meteor_count, mr.plane_count, mr.satellite_count
                        ),
                        Some(mr) => format!(
                            " | Meteor scan: 0 trails found ({} scanned)",
                            mr.scanned_frames
                        ),
                        None => String::new(),
                    };
                    let summary = if report.output_frames == 0 && report.meteor_report.is_some() {
                        format!(
                            "Meteor scan done in {:.2}s{}!{}",
                            report.elapsed_secs,
                            peak_part,
                            meteor_part
                        )
                    } else if report.alignment_failures > 0 {
                        format!(
                            "Done! {} stacked frames in {:.2}s ({:.2} fps{}) | avg stars={:.1}, avg RMS={:.2}px | skipped {} unaligned{}",
                            report.output_frames,
                            report.elapsed_secs,
                            report.output_frames as f64 / report.elapsed_secs.max(1e-6),
                            peak_part,
                            report.avg_matched_stars,
                            report.avg_rms_error_px,
                            report.alignment_failures,
                            meteor_part
                        )
                    } else {
                        format!(
                            "Done! {} stacked frames in {:.2}s ({:.2} fps{}) | avg stars={:.1}, avg RMS={:.2}px{}",
                            report.output_frames,
                            report.elapsed_secs,
                            report.output_frames as f64 / report.elapsed_secs.max(1e-6),
                            peak_part,
                            report.avg_matched_stars,
                            report.avg_rms_error_px,
                            meteor_part
                        )
                    };
                    self.status_line = summary.clone();
                    self.last_run_banner = Some(RunBanner::BatchSuccess {
                        output_dir,
                        summary,
                        had_warnings: report.alignment_failures > 0,
                    });
                }
                WorkerMsg::BatchDone {
                    output_dir: _,
                    result: Err(e),
                } => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let msg = format!("Batch stopped: {e}");
                    self.status_line = msg.clone();
                    self.last_run_banner = Some(RunBanner::Error(msg));
                }
                WorkerMsg::QueueProgress {
                    job_idx,
                    job_count,
                    job_label,
                    update,
                } => {
                    let inner = if update.total_outputs > 0 {
                        update.completed_outputs as f32 / update.total_outputs as f32
                    } else {
                        0.0
                    };
                    self.queue_progress_frac =
                        Some(((job_idx as f32) + inner) / (job_count.max(1) as f32));
                    let eta_part = update
                        .eta_secs
                        .filter(|e| *e > 0.5)
                        .map(|e| format!(" | ETA {}", format_eta(e)))
                        .unwrap_or_default();
                    let ram_part = update
                        .rss_mb
                        .map(|mb| format!(" | RAM {:.0}MB", mb))
                        .unwrap_or_default();
                    if let (Some(rss), Some(peak)) = (update.rss_mb, update.peak_rss_mb) {
                        self.cached_mem = Some(ProcessMemoryMb {
                            rss_mb: rss,
                            peak_rss_mb: peak,
                        });
                    }
                    self.status_line = format!(
                        "[Job {}/{}: {}] {} | {:.2} fps{}{} | stars={} rms={:.2}px",
                        job_idx + 1,
                        job_count,
                        job_label,
                        update.current_frame_name,
                        update.frames_per_sec,
                        eta_part,
                        ram_part,
                        update.matched_stars,
                        update.rms_error_px
                    );
                    self.progress = Some(update);
                }
                WorkerMsg::QueueDone(Ok(sum)) => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let peak_part = sum
                        .peak_rss_mb
                        .map(|mb| format!(" | peak {:.0} MB", mb))
                        .unwrap_or_default();
                    let skip_part = if sum.alignment_failures > 0 {
                        format!(" | skipped {} unaligned", sum.alignment_failures)
                    } else {
                        String::new()
                    };
                    let meteor_part = if sum.total_meteor_layers > 0 {
                        format!(" | {} meteor layers", sum.total_meteor_layers)
                    } else {
                        String::new()
                    };
                    let summary = format!(
                        "Queue done! {} job(s), {} frames in {:.2}s ({:.2} fps{}){}{}",
                        sum.jobs_completed,
                        sum.total_output_frames,
                        sum.elapsed_secs,
                        sum.total_output_frames as f64 / sum.elapsed_secs.max(1e-6),
                        peak_part,
                        skip_part,
                        meteor_part
                    );
                    self.status_line = summary.clone();
                    self.last_run_banner = Some(RunBanner::QueueSuccess {
                        summary,
                        had_warnings: sum.alignment_failures > 0,
                    });
                }
                WorkerMsg::QueueDone(Err(e)) => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let msg = format!("Queue stopped: {e}");
                    self.status_line = msg.clone();
                    self.last_run_banner = Some(RunBanner::Error(msg));
                }
                WorkerMsg::DemoGenerated(Ok(dir)) => {
                    self.load_input_dir(dir);
                }
                WorkerMsg::DemoGenerated(Err(e)) => {
                    self.status_line = format!("Demo generation failed: {e}");
                }
                WorkerMsg::Error(e) => {
                    self.is_loading_frame = false;
                    self.status_line = e;
                }
            }
        }

        if got_any || self.is_loading_frame || self.is_previewing || self.is_batch_running {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    fn rebuild_textures_if_needed(&mut self, ctx: &egui::Context) {
        const MAX_TEX: u32 = 1600;
        if self.textures_dirty {
            self.textures_dirty = false;
            if let Some(img) = &self.current_image {
                let (w, h, rgb) = img.to_srgb_u8_preview(MAX_TEX, self.preview_exposure);
                let color_img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                self.orig_tex = Some(ctx.load_texture(
                    "orig_frame",
                    color_img,
                    egui::TextureOptions::LINEAR,
                ));
            }
            if let Some(stk) = &self.stacked_preview {
                let (w, h, rgb) = stk.to_srgb_u8_preview(MAX_TEX, self.preview_exposure);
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
                let ci = egui::ColorImage::from_rgba_unmultiplied(
                    [mask.width as usize, mask.height as usize],
                    &rgba,
                );
                self.mask_tex = Some(ctx.load_texture(
                    "sky_mask",
                    ci,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let mut do_prev = false;
        let mut do_next = false;
        let mut do_fit = false;
        let mut do_100 = false;
        let mut do_space = false;
        let mut do_undo_mask = false;
        let mut do_toggle_mask = false;
        let mut set_tool: Option<CanvasTool> = None;
        let mut brush_delta: f32 = 0.0;

        ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            if cmd && i.key_pressed(egui::Key::Z) {
                do_undo_mask = true;
            }
            if !cmd && !i.modifiers.alt {
                if i.key_pressed(egui::Key::ArrowLeft) {
                    do_prev = true;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    do_next = true;
                }
                if i.key_pressed(egui::Key::F) {
                    do_fit = true;
                }
                if i.key_pressed(egui::Key::Num1) {
                    do_100 = true;
                }
                if i.key_pressed(egui::Key::Space) {
                    do_space = true;
                }
                if i.key_pressed(egui::Key::M) {
                    do_toggle_mask = true;
                }
                if i.key_pressed(egui::Key::P) {
                    set_tool = Some(CanvasTool::Pan);
                } else if i.key_pressed(egui::Key::B) {
                    set_tool = Some(CanvasTool::PaintSky);
                } else if i.key_pressed(egui::Key::E) {
                    set_tool = Some(CanvasTool::EraseGround);
                } else if i.key_pressed(egui::Key::H) {
                    set_tool = Some(CanvasTool::HorizonLine);
                }
                if i.key_pressed(egui::Key::OpenBracket) {
                    brush_delta -= 0.01;
                }
                if i.key_pressed(egui::Key::CloseBracket) {
                    brush_delta += 0.01;
                }
            }
        });

        if do_undo_mask {
            self.undo_mask();
        }
        if do_prev {
            self.step_frame(-1);
        }
        if do_next {
            self.step_frame(1);
        }
        if do_fit {
            self.zoom = 1.0;
            self.pan = egui::Vec2::ZERO;
        }
        if do_100 {
            self.zoom = match self.current_fit_img_scale(ctx) {
                Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                _ => 2.0,
            };
        }
        if do_space {
            if self.stacked_tex.is_some() {
                self.view_mode = match self.view_mode {
                    PreviewViewMode::Split => PreviewViewMode::Stacked,
                    PreviewViewMode::Stacked => PreviewViewMode::Original,
                    PreviewViewMode::Original => PreviewViewMode::Split,
                };
            } else if !self.input_frames.is_empty() && !self.is_previewing && !self.is_batch_running
            {
                self.request_preview_stack();
            }
        }
        if do_toggle_mask {
            self.show_mask_overlay = !self.show_mask_overlay;
        }
        if let Some(t) = set_tool {
            if t == CanvasTool::Pan || self.cfg.stack.ground_mode != GroundMode::AllSky {
                self.tool = t;
            }
        }
        if brush_delta.abs() > 0.0 {
            self.brush_radius_norm = (self.brush_radius_norm + brush_delta).clamp(0.01, 0.20);
        }
    }

    fn show_frames_panel(&mut self, ctx: &egui::Context) {
        if !self.show_frames_panel || self.input_frames.is_empty() {
            return;
        }
        let window_set = self.preview_window_original_indices();
        let enabled_cnt = self.enabled_frame_count();
        let total_cnt = self.input_frames.len();

        egui::SidePanel::right("frames_panel")
            .default_width(245.0)
            .min_width(195.0)
            .max_width(380.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.strong(format!("Frames ({enabled_cnt}/{total_cnt})"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Hide Frames panel")
                            .clicked()
                        {
                            self.show_frames_panel = false;
                        }
                        if let Some(dir) = self.input_dir.clone() {
                            if ui
                                .add_enabled(!self.is_batch_running, egui::Button::new("↻").small())
                                .on_hover_text("Rescan input folder for new or removed frames")
                                .clicked()
                            {
                                self.load_input_dir(dir);
                            }
                        }
                    });
                });

                // Search / filter input
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.frame_filter)
                            .hint_text("Filter filename...")
                            .desired_width(ui.available_width() - 26.0),
                    );
                    if !self.frame_filter.is_empty() && ui.small_button("×").clicked() {
                        self.frame_filter.clear();
                    }
                });

                // Bulk enable/disable controls
                ui.horizontal(|ui| {
                    let can_edit = !self.is_batch_running;
                    if ui
                        .add_enabled(can_edit, egui::Button::new("All").small())
                        .on_hover_text("Enable all frames for stacking")
                        .clicked()
                    {
                        self.frame_enabled.fill(true);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new("None").small())
                        .on_hover_text("Disable all frames")
                        .clicked()
                    {
                        self.frame_enabled.fill(false);
                    }
                    if ui
                        .add_enabled(can_edit, egui::Button::new("Invert").small())
                        .on_hover_text("Invert enabled/disabled selection")
                        .clicked()
                    {
                        for en in &mut self.frame_enabled {
                            *en = !*en;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("[W] = active window")
                                .small()
                                .color(egui::Color32::from_rgb(120, 210, 175)),
                        );
                    });
                });
                ui.separator();

                // Build filtered index list
                let filter_lc = self.frame_filter.trim().to_lowercase();
                let filtered: Vec<usize> = (0..self.input_frames.len())
                    .filter(|&i| {
                        if filter_lc.is_empty() {
                            return true;
                        }
                        self.input_frames[i]
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|name| name.to_lowercase().contains(&filter_lc))
                            .unwrap_or(false)
                    })
                    .collect();

                let mut clicked_frame: Option<usize> = None;
                let row_h = 22.0;
                let footer_h = 26.0;
                let scroll_h = (ui.available_height() - footer_h).max(80.0);

                egui::ScrollArea::vertical()
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, filtered.len(), |ui, row_range| {
                        for row_pos in row_range {
                            let idx = filtered[row_pos];
                            let is_current = idx == self.current_frame_idx;
                            let in_window = window_set.contains(&idx);
                            let name = self.input_frames[idx]
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("?");
                            let size_str = self
                                .frame_sizes_bytes
                                .get(idx)
                                .copied()
                                .flatten()
                                .map(format_bytes);

                            let bg = if is_current {
                                egui::Color32::from_rgba_unmultiplied(37, 99, 235, 85)
                            } else if in_window {
                                egui::Color32::from_rgba_unmultiplied(34, 197, 94, 28)
                            } else {
                                egui::Color32::TRANSPARENT
                            };

                            egui::Frame::NONE
                                .fill(bg)
                                .corner_radius(3.0)
                                .inner_margin(egui::Margin::symmetric(3, 1))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(en) = self.frame_enabled.get_mut(idx) {
                                            ui.add_enabled(
                                                !self.is_batch_running,
                                                egui::Checkbox::without_text(en),
                                            )
                                            .on_hover_text("Include or exclude this frame from stacking");
                                        }
                                        let enabled =
                                            self.frame_enabled.get(idx).copied().unwrap_or(true);
                                        let label_col = if !enabled {
                                            egui::Color32::from_gray(105)
                                        } else if is_current {
                                            egui::Color32::WHITE
                                        } else {
                                            egui::Color32::from_gray(215)
                                        };
                                        let tag = if in_window { "W" } else { " " };
                                        let row_text = egui::RichText::new(format!(
                                            "{:>3} {} {}",
                                            idx + 1,
                                            tag,
                                            name
                                        ))
                                        .small()
                                        .monospace()
                                        .color(label_col);
                                        let label_resp = ui
                                            .add(
                                                egui::Label::new(row_text)
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(match &size_str {
                                                Some(sz) => format!(
                                                    "#{} — {} ({}){}",
                                                    idx + 1,
                                                    name,
                                                    sz,
                                                    if in_window {
                                                        "\nIn current preview window"
                                                    } else {
                                                        ""
                                                    }
                                                ),
                                                None => format!("#{} — {}", idx + 1, name),
                                            });
                                        if label_resp.clicked() {
                                            clicked_frame = Some(idx);
                                        }
                                    });
                                });
                        }
                    });

                if let Some(idx) = clicked_frame {
                    self.select_frame(idx);
                }

                ui.separator();
                let footer_text = if enabled_cnt < self.cfg.window_size {
                    egui::RichText::new(format!(
                        "Need >= {} active frames (have {})",
                        self.cfg.window_size, enabled_cnt
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(250, 180, 90))
                } else {
                    match plan_windows(
                        enabled_cnt,
                        self.cfg.window_size,
                        self.cfg.stride,
                        self.cfg.edge_handling,
                    ) {
                        Ok(w) => egui::RichText::new(format!(
                            "N={} stride={} -> {} output frame(s)",
                            self.cfg.window_size,
                            self.cfg.stride,
                            w.len()
                        ))
                        .small()
                        .weak(),
                        Err(_) => egui::RichText::new("Adjust window settings").small().weak(),
                    }
                };
                ui.label(footer_text);
            });
    }

    fn show_empty_state_card(&mut self, ui: &mut egui::Ui) {
        let mut open_folder_clicked = false;
        let mut demo_clicked = false;
        let mut reopen_dir: Option<PathBuf> = None;

        ui.centered_and_justified(|ui| {
            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(18, 22, 32))
                .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(45, 55, 78)))
                .corner_radius(10.0)
                .inner_margin(egui::Margin::same(24))
                .show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.vertical_centered(|ui| {
                        ui.heading(
                            egui::RichText::new("Timelapse Stacker")
                                .size(22.0)
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(
                                "Drag & drop a folder of RAW / TIFF / PNG night-sky frames anywhere",
                            )
                            .color(egui::Color32::from_gray(175)),
                        );
                        ui.add_space(16.0);

                        ui.horizontal_centered(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("  Open Input Folder...  ")
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(37, 99, 235))
                                    .min_size(egui::vec2(160.0, 32.0)),
                                )
                                .clicked()
                            {
                                open_folder_clicked = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new("  Generate Demo  ")
                                        .min_size(egui::vec2(130.0, 32.0)),
                                )
                                .on_hover_text("Create a 9-frame synthetic starfield + horizon demo")
                                .clicked()
                            {
                                demo_clicked = true;
                            }
                        });

                        if let Some(prev) = self.last_input_dir.clone().filter(|d| d.is_dir()) {
                            ui.add_space(10.0);
                            let label = format!("Reopen Last: {}", short_path_display(&prev));
                            if ui
                                .button(label)
                                .on_hover_text(prev.display().to_string())
                                .clicked()
                            {
                                reopen_dir = Some(prev);
                            }
                        }

                        ui.add_space(14.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
                                "Shortcuts: ←/→ Frames · Space Preview/Compare · F Fit · 1 100% · P/B/E/H Tools · Ctrl+Z Undo Mask",
                            )
                            .small()
                            .weak(),
                        );
                    });
                });
        });

        if open_folder_clicked {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                self.load_input_dir(dir);
            }
        } else if demo_clicked {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                self.start_generate_demo(dir.join("tlstack_demo"));
            }
        } else if let Some(prev) = reopen_dir {
            self.load_input_dir(prev);
        }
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

        // LEFT CONTROL SIDEBAR
        egui::SidePanel::left("controls_panel")
            .default_width(315.0)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Timelapse Stacker");
                    ui.label(
                        egui::RichText::new("Lightweight Night-Sky Sliding-Window Stacker")
                            .small()
                            .weak(),
                    );
                    ui.add_space(4.0);

                    // Presets Bar (Built-in + TOML Load/Save + Reset)
                    ui.horizontal_wrapped(|ui| {
                        let presets = StackPreset::builtin_presets();
                        let mut picked: Option<StackPreset> = None;
                        egui::ComboBox::from_id_salt("preset_combo")
                            .selected_text(&self.selected_preset_name)
                            .width(126.0)
                            .show_ui(ui, |ui| {
                                for p in &presets {
                                    let selected = self.selected_preset_name == p.name;
                                    if ui.selectable_label(selected, &p.name).clicked() {
                                        picked = Some(p.clone());
                                    }
                                }
                            });
                        if let Some(p) = picked {
                            self.apply_stack_preset(&p);
                            self.status_line = format!("Applied preset: {}", p.name);
                        }
                        if ui
                            .small_button("Load")
                            .on_hover_text("Load stacking settings from a .toml preset file")
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("TOML Preset", &["toml"])
                                .pick_file()
                            {
                                match StackPreset::load_from_file(&path) {
                                    Ok(p) => {
                                        self.apply_stack_preset(&p);
                                        self.status_line = format!(
                                            "Loaded preset '{}' from {}",
                                            self.selected_preset_name,
                                            path.display()
                                        );
                                    }
                                    Err(e) => {
                                        self.status_line = format!("Failed loading preset: {e}");
                                    }
                                }
                            }
                        }
                        if ui
                            .small_button("Save")
                            .on_hover_text("Save current stacking settings to a .toml preset file")
                            .clicked()
                        {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("TOML Preset", &["toml"])
                                .set_file_name("tlstack_preset.toml")
                                .save_file()
                            {
                                match self.to_stack_preset().save_to_file(&path) {
                                    Ok(()) => {
                                        self.status_line =
                                            format!("Saved preset to {}", path.display());
                                    }
                                    Err(e) => {
                                        self.status_line = format!("Failed saving preset: {e}");
                                    }
                                }
                            }
                        }
                        if ui
                            .add_enabled(
                                !self.is_batch_running,
                                egui::Button::new("Reset").small(),
                            )
                            .on_hover_text("Reset all stacking & preview settings back to defaults")
                            .clicked()
                        {
                            self.reset_settings_to_defaults();
                        }
                    });
                    ui.add_space(6.0);

                    // 1. Files & Calibration
                    egui::CollapsingHeader::new("1. Sequence & Calibration")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Select Input Folder..."),
                                    )
                                    .on_hover_text("Open a folder of RAW (.NEF/.CR2/.ARW/.DNG), TIFF, PNG, or JPEG frames")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.load_input_dir(dir);
                                    }
                                }
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Generate Demo"),
                                    )
                                    .on_hover_text("Generate a 9-frame synthetic starfield + horizon demo sequence")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.start_generate_demo(dir.join("tlstack_demo"));
                                    }
                                }
                                if self.input_dir.is_none() {
                                    if let Some(prev) = self.last_input_dir.clone() {
                                        if prev.is_dir()
                                            && ui
                                                .small_button("Reopen Last")
                                                .on_hover_text(prev.display().to_string())
                                                .clicked()
                                        {
                                            self.load_input_dir(prev);
                                        }
                                    }
                                }
                            });
                            if let Some(dir) = self.input_dir.clone() {
                                ui.horizontal(|ui| {
                                    let active = self.enabled_frame_count();
                                    let total = self.input_frames.len();
                                    let count_str = if active == total {
                                        format!("{total} frames")
                                    } else {
                                        format!("{active}/{total} active")
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!(
                                                "{} ({count_str})",
                                                short_path_display(&dir)
                                            ))
                                            .small()
                                            .color(egui::Color32::LIGHT_BLUE),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(dir.display().to_string());
                                    if ui
                                        .small_button("Open")
                                        .on_hover_text("Reveal input folder in file explorer")
                                        .clicked()
                                    {
                                        if let Err(e) = open_in_file_manager(&dir) {
                                            self.status_line = e;
                                        }
                                    }
                                });
                            }

                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        !self.is_batch_running,
                                        egui::Button::new("Output Folder..."),
                                    )
                                    .on_hover_text("Choose destination folder for stacked images & video")
                                    .clicked()
                                {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        self.output_dir = Some(dir);
                                        self.output_dir_is_auto = false;
                                    }
                                }
                                if let Some(out) = self.output_dir.clone() {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(short_path_display(&out))
                                                .small()
                                                .weak(),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(out.display().to_string());
                                    if ui
                                        .small_button("Open")
                                        .on_hover_text("Open output folder in file explorer")
                                        .clicked()
                                    {
                                        if let Err(e) = open_in_file_manager(&out) {
                                            self.status_line = e;
                                        }
                                    }
                                }
                            });

                            ui.horizontal(|ui| {
                                if ui.button("Darks...").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        match discover_frames_in_dir(&dir) {
                                            Ok(fs) if !fs.is_empty() => {
                                                self.status_line = format!(
                                                    "Loaded {} dark frame(s) from {}",
                                                    fs.len(),
                                                    dir.display()
                                                );
                                                self.dark_frames = fs;
                                                self.dark_dir = Some(dir);
                                                self.cached_dark_key = None;
                                                self.cached_master_dark = None;
                                            }
                                            Ok(_) => {
                                                self.status_line = format!(
                                                    "No supported dark frames found in {}",
                                                    dir.display()
                                                );
                                            }
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Error reading darks folder: {e}");
                                            }
                                        }
                                    }
                                }
                                ui.label(egui::RichText::new(format!("{} darks", self.dark_frames.len())).small());
                                if !self.dark_frames.is_empty() && ui.small_button("x").clicked() {
                                    self.dark_frames.clear();
                                    self.dark_dir = None;
                                    self.cached_dark_key = None;
                                    self.cached_master_dark = None;
                                }
                            });

                            ui.horizontal(|ui| {
                                if ui.button("Flats...").clicked() {
                                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                        match discover_frames_in_dir(&dir) {
                                            Ok(fs) if !fs.is_empty() => {
                                                self.status_line = format!(
                                                    "Loaded {} flat frame(s) from {}",
                                                    fs.len(),
                                                    dir.display()
                                                );
                                                self.flat_frames = fs;
                                                self.flat_dir = Some(dir);
                                                self.cached_flat_key = None;
                                                self.cached_master_flat = None;
                                            }
                                            Ok(_) => {
                                                self.status_line = format!(
                                                    "No supported flat frames found in {}",
                                                    dir.display()
                                                );
                                            }
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Error reading flats folder: {e}");
                                            }
                                        }
                                    }
                                }
                                ui.label(egui::RichText::new(format!("{} flats", self.flat_frames.len())).small());
                                if !self.flat_frames.is_empty() && ui.small_button("x").clicked() {
                                    self.flat_frames.clear();
                                    self.flat_dir = None;
                                    self.cached_flat_key = None;
                                    self.cached_master_flat = None;
                                }
                            });

                            ui.horizontal(|ui| {
                                ui.checkbox(&mut self.enable_hot_pixel, "Hot-Pixel Removal")
                                    .on_hover_text("Remove isolated bright sensor hot pixels before demosaicing using a Bayer-aware median filter");
                                if self.enable_hot_pixel {
                                    ui.add(
                                        egui::DragValue::new(&mut self.hot_pixel_sigma)
                                            .speed(0.1)
                                            .range(2.5..=12.0)
                                            .prefix("σ="),
                                    )
                                    .on_hover_text("Detection threshold in local MAD sigmas (lower = more aggressive)");
                                }
                            });
                        });

                    // 2. Sliding Window
                    egui::CollapsingHeader::new("2. Sliding Window")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut self.cfg.window_size, 2..=15)
                                    .text("Frames / Stack (N)"),
                            )
                            .on_hover_text("Number of consecutive frames combined into each output frame (higher = lower noise)");
                            let max_stride = self.cfg.window_size.max(1);
                            if self.cfg.stride > max_stride {
                                self.cfg.stride = max_stride;
                            }
                            ui.add(
                                egui::Slider::new(&mut self.cfg.stride, 1..=max_stride)
                                    .text("Stride (Step)"),
                            )
                            .on_hover_text("Step size between consecutive windows: 1 = smooth sliding window, N = non-overlapping blocks");
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button("Sliding (1)")
                                    .on_hover_text("Slide by 1 frame per output (preserves smooth timelapse motion)")
                                    .clicked()
                                {
                                    self.cfg.stride = 1;
                                }
                                if ui
                                    .small_button("Disjoint Blocks (N)")
                                    .on_hover_text("Group every N frames into 1 output frame (shorter timelapse)")
                                    .clicked()
                                {
                                    self.cfg.stride = self.cfg.window_size;
                                }
                            });

                            ui.horizontal(|ui| {
                                ui.label("Edges:");
                                ui.radio_value(
                                    &mut self.cfg.edge_handling,
                                    EdgeHandling::FullWindowsOnly,
                                    "Full Only",
                                )
                                .on_hover_text("Only output windows with full N frames (uniform noise level)");
                                ui.radio_value(
                                    &mut self.cfg.edge_handling,
                                    EdgeHandling::KeepFrameCount,
                                    "Keep Count",
                                )
                                .on_hover_text("Shrink windows at the start/end so output frame count matches input");
                            });

                            let active_cnt = self.enabled_frame_count();
                            if active_cnt > 0 {
                                match plan_windows(
                                    active_cnt,
                                    self.cfg.window_size,
                                    self.cfg.stride,
                                    self.cfg.edge_handling,
                                ) {
                                    Ok(w) => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Output: {} frames (noise ~{:.2}x lower)",
                                                w.len(),
                                                (self.cfg.window_size as f32).sqrt()
                                            ))
                                            .small()
                                            .color(egui::Color32::from_rgb(120, 220, 160)),
                                        );
                                    }
                                    Err(_) => {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Need at least {} active frames (currently {})",
                                                self.cfg.window_size, active_cnt
                                            ))
                                            .small()
                                            .color(egui::Color32::from_rgb(250, 180, 90)),
                                        );
                                    }
                                }
                            }
                        });

                    // 3. Alignment & Stacking
                    egui::CollapsingHeader::new("3. Star Alignment & Stacking")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut self.mode_choice,
                                    StackModeChoice::KappaSigma,
                                    "Kappa-Sigma",
                                )
                                .on_hover_text("Rejects satellite/airplane trails & outliers while preserving full SNR");
                                ui.radio_value(&mut self.mode_choice, StackModeChoice::Mean, "Mean")
                                    .on_hover_text("Fast simple average (no trail rejection)");
                                ui.radio_value(
                                    &mut self.mode_choice,
                                    StackModeChoice::Median,
                                    "Median",
                                )
                                .on_hover_text("Strong outlier rejection, slightly less noise reduction than Kappa-Sigma");
                            });
                            if self.mode_choice == StackModeChoice::KappaSigma {
                                ui.add(
                                    egui::Slider::new(&mut self.kappa, 1.5..=4.0)
                                        .text("Sigma Kappa"),
                                )
                                .on_hover_text("Outlier clipping threshold (2.0–2.5 recommended for removing satellites/airplanes)");
                                if self.cfg.window_size == 2 {
                                    ui.checkbox(
                                        &mut self.cfg.stack.bright_outlier_guard_n2,
                                        "N=2 Bright Streak Guard",
                                    )
                                    .on_hover_text("Suppresses sudden bright streaks (satellites/planes) even when stacking only 2 frames");
                                }
                            }
                            ui.checkbox(
                                &mut self.cfg.align.enable_local_mesh,
                                "Wide-Angle Local Mesh Compensation",
                            )
                            .on_hover_text("Corrects residual wide-angle lens distortion (14–24mm) across image corners");
                            ui.checkbox(
                                &mut self.cfg.stack.normalize_sky_brightness,
                                "Normalize Sky Brightness (Twilight)",
                            )
                            .on_hover_text("Matches sky background brightness across frames during dusk/dawn/moonrise transitions");
                        });

                    // 4. Freeze Ground & Sky Mask
                    egui::CollapsingHeader::new("4. Freeze Ground & Sky Mask")
                        .default_open(true)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::WindowStack,
                                    "Freeze+Stack",
                                )
                                .on_hover_text("Stacks foreground without star warping (clean static landscape)");
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::ReferenceOnly,
                                    "Ref Only",
                                )
                                .on_hover_text("Uses only the reference frame for foreground (preserves moving lights/trees/water)");
                                ui.radio_value(
                                    &mut self.cfg.stack.ground_mode,
                                    GroundMode::AllSky,
                                    "All Sky",
                                )
                                .on_hover_text("No ground mask — aligns and stacks the entire frame as sky");
                            });

                            if self.cfg.stack.ground_mode != GroundMode::AllSky {
                                ui.add(
                                    egui::Slider::new(&mut self.cfg.mask_feather_px, 0.0..=40.0)
                                        .text("Horizon Feather (px)"),
                                )
                                .on_hover_text("Gaussian blur width along the sky/ground boundary for seamless blending");
                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(&mut self.tool, CanvasTool::Pan, "Pan")
                                        .on_hover_text("Drag to pan viewport (P)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::PaintSky,
                                        "Paint Sky",
                                    )
                                    .on_hover_text("Brush sky region in cyan (B)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::EraseGround,
                                        "Erase Ground",
                                    )
                                    .on_hover_text("Erase foreground/ground from sky mask (E)");
                                    ui.selectable_value(
                                        &mut self.tool,
                                        CanvasTool::HorizonLine,
                                        "Horizon Line",
                                    )
                                    .on_hover_text("Click & drag a line across the horizon to split sky/ground (H)");
                                });
                                if matches!(
                                    self.tool,
                                    CanvasTool::PaintSky | CanvasTool::EraseGround
                                ) {
                                    ui.add(
                                        egui::Slider::new(&mut self.brush_radius_norm, 0.01..=0.20)
                                            .text("Brush Size"),
                                    )
                                    .on_hover_text("Shortcut: [ and ] keys");
                                }
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add_enabled(
                                            !self.mask_undo_stack.is_empty(),
                                            egui::Button::new("Undo").small(),
                                        )
                                        .on_hover_text("Undo last sky mask change (Ctrl+Z)")
                                        .clicked()
                                    {
                                        self.undo_mask();
                                    }
                                    if ui
                                        .small_button("Fill Sky")
                                        .on_hover_text("Mark entire image as sky")
                                        .clicked()
                                    {
                                        self.push_mask_undo();
                                        if let Some(m) = &mut self.sky_mask {
                                            m.alpha.fill(1.0);
                                            self.mask_tex_dirty = true;
                                        }
                                    }
                                    if ui
                                        .small_button("Clear (Ground)")
                                        .on_hover_text("Mark entire image as ground")
                                        .clicked()
                                    {
                                        self.push_mask_undo();
                                        if let Some(m) = &mut self.sky_mask {
                                            m.alpha.fill(0.0);
                                            self.mask_tex_dirty = true;
                                        }
                                    }
                                    if ui
                                        .small_button("Load PNG")
                                        .on_hover_text("Load grayscale PNG sky mask (white=sky, black=ground)")
                                        .clicked()
                                    {
                                        if let Some(p) = rfd::FileDialog::new()
                                            .add_filter("PNG", &["png"])
                                            .pick_file()
                                        {
                                            match SkyMask::load_png(&p) {
                                                Ok(m) => {
                                                    self.push_mask_undo();
                                                    self.sky_mask = Some(m);
                                                    self.mask_tex_dirty = true;
                                                    self.status_line = format!(
                                                        "Loaded sky mask from {}",
                                                        p.display()
                                                    );
                                                }
                                                Err(e) => {
                                                    self.status_line =
                                                        format!("Failed loading sky mask: {e}");
                                                }
                                            }
                                        }
                                    }
                                    if ui
                                        .small_button("Save PNG")
                                        .on_hover_text("Save current sky mask as grayscale PNG")
                                        .clicked()
                                    {
                                        if let Some(m) = &self.sky_mask {
                                            if let Some(p) = rfd::FileDialog::new()
                                                .set_file_name("sky_mask.png")
                                                .save_file()
                                            {
                                                match m.save_png(&p) {
                                                    Ok(()) => {
                                                        self.status_line = format!(
                                                            "Saved sky mask to {}",
                                                            p.display()
                                                        );
                                                    }
                                                    Err(e) => {
                                                        self.status_line = format!(
                                                            "Failed saving sky mask: {e}"
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                });
                                ui.checkbox(&mut self.show_mask_overlay, "Show Sky Mask Overlay")
                                    .on_hover_text("Toggle cyan sky mask tint (M)");
                            }
                        });

                    // 5. Output & FFmpeg Video
                    egui::CollapsingHeader::new("5. Output & Video")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Input (non-RAW):");
                                ui.radio_value(
                                    &mut self.cfg.input_color,
                                    InputColorSpace::Srgb,
                                    "sRGB",
                                );
                                ui.radio_value(
                                    &mut self.cfg.input_color,
                                    InputColorSpace::Linear,
                                    "Linear",
                                );
                            });
                            ui.checkbox(&mut self.cfg.write_sequence, "Write Image Sequence");
                            if self.cfg.write_sequence {
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Tiff16,
                                        "16-bit TIFF",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Png16,
                                        "16-bit PNG",
                                    );
                                    ui.radio_value(
                                        &mut self.cfg.output_format,
                                        OutputFormat::Jpeg8,
                                        "JPEG",
                                    );
                                });
                            }
                            ui.horizontal(|ui| {
                                ui.label("Gamma:");
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Srgb,
                                    "sRGB",
                                );
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Rec709,
                                    "Rec.709",
                                );
                                ui.radio_value(
                                    &mut self.cfg.output_gamma,
                                    OutputGamma::Linear,
                                    "Linear",
                                );
                            });
                            ui.add(
                                egui::Slider::new(&mut self.cfg.exposure_stops, -2.0..=3.0)
                                    .text("Output EV"),
                            );

                            ui.separator();
                            ui.checkbox(&mut self.enable_video, "Direct FFmpeg Video Export");
                            if self.enable_video {
                                ui.horizontal(|ui| {
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::H264Mp4,
                                        "H.264",
                                    );
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::Hevc10Mp4,
                                        "HEVC 10b",
                                    );
                                    ui.radio_value(
                                        &mut self.video_codec,
                                        VideoCodec::ProRes422Hq,
                                        "ProRes",
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label("FPS:");
                                    ui.add(egui::DragValue::new(&mut self.video_fps).range(1..=120));
                                    ui.text_edit_singleline(&mut self.video_filename);
                                });
                            }

                            ui.separator();
                            ui.checkbox(
                                &mut self.enable_meteor_tiff,
                                "Bonus: Meteor Trails (Layered TIFF)",
                            )
                            .on_hover_text(
                                "Detect bright linear trails across all frames and save ONLY frames with trails as transparent 16-bit RGBA Photoshop layers (Tag 37724 / Lr16). Planes/satellites are tagged in layer names without deletion. Works alone even if 'Write Image Sequence' is unchecked.",
                            );
                            if self.enable_meteor_tiff {
                                ui.horizontal(|ui| {
                                    ui.label("Sensitivity:");
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::Low,
                                        "Low",
                                    );
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::Medium,
                                        "Medium",
                                    );
                                    ui.radio_value(
                                        &mut self.meteor_sensitivity,
                                        MeteorSensitivity::High,
                                        "High",
                                    );
                                });
                                ui.horizontal(|ui| {
                                    ui.label("Coords:");
                                    ui.radio_value(
                                        &mut self.meteor_align_to_ref,
                                        false,
                                        "Original",
                                    )
                                    .on_hover_text("Keep each meteor in its original captured sensor frame coordinates");
                                    ui.radio_value(
                                        &mut self.meteor_align_to_ref,
                                        true,
                                        "Align to Ref",
                                    )
                                    .on_hover_text("Star-align all meteor layers onto a single reference frame (Radiant composite)");
                                });
                                if self.meteor_align_to_ref {
                                    let ref_desc = if self.meteor_use_current_ref {
                                        format!("Current preview frame (#{})", self.current_frame_idx + 1)
                                    } else {
                                        "Auto (middle frame)".to_string()
                                    };
                                    ui.checkbox(
                                        &mut self.meteor_use_current_ref,
                                        "Use preview frame as anchor",
                                    )
                                    .on_hover_text(format!("Anchor reference frame: {}", ref_desc));
                                }
                                ui.horizontal(|ui| {
                                    ui.label("TIFF:");
                                    ui.text_edit_singleline(&mut self.meteor_filename);
                                });
                            }
                        });

                    // 6. Multi-Folder Batch Queue
                    let queue_title = format!("6. Batch Queue ({})", self.batch_queue.len());
                    egui::CollapsingHeader::new(queue_title)
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let can_add_cur = !self.input_frames.is_empty();
                                if ui
                                    .add_enabled(can_add_cur, egui::Button::new("Add Current"))
                                    .clicked()
                                {
                                    self.add_current_to_queue();
                                }
                                if ui.button("Add Folders...").clicked() {
                                    if let Some(dirs) = rfd::FileDialog::new().pick_folders() {
                                        self.add_folders_to_queue(dirs);
                                    }
                                }
                                if !self.batch_queue.is_empty()
                                    && !self.is_batch_running
                                    && ui.small_button("Clear").clicked()
                                {
                                    self.batch_queue.clear();
                                    self.status_line = "Cleared batch queue.".into();
                                }
                            });

                            let mut remove_idx: Option<usize> = None;
                            for (i, job) in self.batch_queue.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}. {} ({} frames)",
                                            i + 1,
                                            job.label,
                                            job.input_frames.len()
                                        ))
                                        .small(),
                                    );
                                    if !self.is_batch_running && ui.small_button("x").clicked() {
                                        remove_idx = Some(i);
                                    }
                                });
                            }
                            if let Some(idx) = remove_idx {
                                self.batch_queue.remove(idx);
                            }

                            let can_run_queue = !self.batch_queue.is_empty()
                                && !self.is_batch_running
                                && !self.is_previewing;
                            if ui
                                .add_enabled(
                                    can_run_queue,
                                    egui::Button::new(format!(
                                        "Run Queue ({})",
                                        self.batch_queue.len()
                                    )),
                                )
                                .clicked()
                            {
                                self.start_batch_queue();
                            }
                        });
                });
            });

        // RIGHT COLLAPSIBLE FRAMES PANEL
        self.show_frames_panel(ctx);

        // BOTTOM TIMELINE, COMPLETION BANNER & BATCH ACTION BAR
        let bottom_h = if self.last_run_banner.is_some() {
            116.0
        } else {
            86.0
        };
        egui::TopBottomPanel::bottom("bottom_bar")
            .exact_height(bottom_h)
            .show(ctx, |ui| {
                ui.add_space(4.0);

                // Post-run completion banner with quick actions (Open Output / New Session / Dismiss)
                let mut dismiss_banner = false;
                let mut open_out_dir: Option<PathBuf> = None;
                let mut trigger_new_session = false;
                if let Some(banner) = self.last_run_banner.clone() {
                    let (fill, stroke, text) = match &banner {
                        RunBanner::BatchSuccess {
                            summary,
                            had_warnings,
                            ..
                        }
                        | RunBanner::QueueSuccess {
                            summary,
                            had_warnings,
                        } => {
                            if *had_warnings {
                                (
                                    egui::Color32::from_rgb(56, 42, 16),
                                    egui::Color32::from_rgb(217, 155, 38),
                                    summary.as_str(),
                                )
                            } else {
                                (
                                    egui::Color32::from_rgb(16, 48, 34),
                                    egui::Color32::from_rgb(52, 185, 120),
                                    summary.as_str(),
                                )
                            }
                        }
                        RunBanner::Error(msg) => (
                            egui::Color32::from_rgb(60, 22, 26),
                            egui::Color32::from_rgb(220, 76, 86),
                            msg.as_str(),
                        ),
                    };
                    egui::Frame::NONE
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0_f32, stroke))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(text)
                                            .small()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Dismiss notification")
                                            .clicked()
                                        {
                                            dismiss_banner = true;
                                        }
                                        if !self.is_batch_running
                                            && ui
                                                .small_button("New Session")
                                                .on_hover_text("Clear current frames and start fresh")
                                                .clicked()
                                        {
                                            trigger_new_session = true;
                                        }
                                        if let RunBanner::BatchSuccess { output_dir, .. } = &banner
                                        {
                                            if !output_dir.as_os_str().is_empty()
                                                && ui
                                                    .small_button("Open Output Folder")
                                                    .on_hover_text(output_dir.display().to_string())
                                                    .clicked()
                                            {
                                                open_out_dir = Some(output_dir.clone());
                                            }
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
                if dismiss_banner {
                    self.last_run_banner = None;
                }
                if let Some(dir) = open_out_dir {
                    if let Err(e) = open_in_file_manager(&dir) {
                        self.status_line = e;
                    }
                }
                if trigger_new_session {
                    self.new_session();
                }

                ui.horizontal(|ui| {
                    if !self.input_frames.is_empty() {
                        let max_idx = self.input_frames.len() - 1;
                        if ui
                            .add_enabled(
                                self.current_frame_idx > 0,
                                egui::Button::new("◀").small(),
                            )
                            .on_hover_text("Previous frame (Left Arrow)")
                            .clicked()
                        {
                            self.step_frame(-1);
                        }
                        let mut disp = self.current_frame_idx + 1;
                        let resp = ui.add(
                            egui::Slider::new(&mut disp, 1..=(max_idx + 1))
                                .show_value(true)
                                .text(format!("/ {}", max_idx + 1)),
                        );
                        if resp.changed() {
                            self.select_frame(disp - 1);
                        }
                        if ui
                            .add_enabled(
                                self.current_frame_idx < max_idx,
                                egui::Button::new("▶").small(),
                            )
                            .on_hover_text("Next frame (Right Arrow)")
                            .clicked()
                        {
                            self.step_frame(1);
                        }
                        if let Some(p) = self.input_frames.get(self.current_frame_idx) {
                            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                                let disabled_tag = if !self
                                    .frame_enabled
                                    .get(self.current_frame_idx)
                                    .copied()
                                    .unwrap_or(true)
                                {
                                    " (excluded)"
                                } else {
                                    ""
                                };
                                ui.label(
                                    egui::RichText::new(format!("{name}{disabled_tag}")).weak(),
                                );
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.is_batch_running {
                            if ui
                                .button(
                                    egui::RichText::new("Cancel Batch")
                                        .color(egui::Color32::from_rgb(255, 110, 110))
                                        .strong(),
                                )
                                .clicked()
                            {
                                if let Some(flag) = &self.cancel_flag {
                                    flag.store(true, Ordering::Relaxed);
                                }
                            }
                        } else {
                            let has_active = self.enabled_frame_count() > 0;
                            let can_run = has_active && !self.is_previewing;
                            let is_meteor_only = !self.cfg.write_sequence
                                && !self.enable_video
                                && self.enable_meteor_tiff;
                            let run_label = if is_meteor_only {
                                "Start Meteor Scan"
                            } else {
                                "Start Batch Stack"
                            };
                            let run_tip = if is_meteor_only {
                                "Scan all enabled frames for meteor/sky trails and export a Layered TIFF without writing stacked frames"
                            } else {
                                "Process all enabled frames with current sliding-window settings"
                            };
                            if ui
                                .add_enabled(
                                    can_run,
                                    egui::Button::new(
                                        egui::RichText::new(run_label)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(37, 99, 235)),
                                )
                                .on_hover_text(run_tip)
                                .clicked()
                            {
                                self.start_batch_stack();
                            }

                            if ui
                                .add_enabled(
                                    can_run,
                                    egui::Button::new(if self.is_previewing {
                                        "Stacking Preview..."
                                    } else {
                                        "Preview Window"
                                    }),
                                )
                                .on_hover_text("Stack a single window around the current frame for Before/After inspection (Space)")
                                .clicked()
                            {
                                self.request_preview_stack();
                            }
                        }
                    });
                });

                ui.add_space(4.0);
                if let Some(p) = &self.progress {
                    let frac = self.queue_progress_frac.unwrap_or_else(|| {
                        if p.total_outputs > 0 {
                            p.completed_outputs as f32 / p.total_outputs as f32
                        } else {
                            0.0
                        }
                    });
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .show_percentage()
                            .text(&self.status_line),
                    );
                } else {
                    ui.label(egui::RichText::new(&self.status_line).small());
                }
            });

        // TOP VIEWPORT TOOLBAR
        egui::TopBottomPanel::top("viewport_toolbar")
            .exact_height(36.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let can_reset_session = !self.input_frames.is_empty()
                        && !self.is_batch_running
                        && !self.is_previewing;
                    if ui
                        .add_enabled(can_reset_session, egui::Button::new("New Session"))
                        .on_hover_text("Clear loaded frames, sky mask, and preview to start fresh")
                        .clicked()
                    {
                        self.new_session();
                    }
                    ui.separator();

                    if ui.button("Fit").on_hover_text("Fit image to viewport (F)").clicked() {
                        self.zoom = 1.0;
                        self.pan = egui::Vec2::ZERO;
                    }
                    if ui
                        .button("100%")
                        .on_hover_text("True 1:1 native pixel zoom (1)")
                        .clicked()
                    {
                        self.zoom = match self.current_fit_img_scale(ctx) {
                            Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                            _ => 2.0,
                        };
                    }
                    let zoom_pct = match self.current_fit_img_scale(ctx) {
                        Some(fit) => fit * self.zoom * 100.0,
                        None => self.zoom * 100.0,
                    };
                    ui.label(egui::RichText::new(format!("{:.0}%", zoom_pct)).small());
                    ui.separator();

                    ui.label("View EV:")
                        .on_hover_text("Preview-only display brightness boost (does not affect saved output)");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.preview_exposure, -2.0..=4.0)
                                .fixed_decimals(1),
                        )
                        .changed()
                    {
                        self.textures_dirty = true;
                    }
                    if self.preview_exposure.abs() > 0.01
                        && ui
                            .small_button("0")
                            .on_hover_text("Reset View EV to 0.0")
                            .clicked()
                    {
                        self.preview_exposure = 0.0;
                        self.textures_dirty = true;
                    }

                    if self.stacked_tex.is_some() {
                        ui.separator();
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Original,
                            "Original",
                        )
                        .on_hover_text("Show unstacked reference frame");
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Split,
                            "Split",
                        )
                        .on_hover_text("Before/After split — drag yellow line on image (Space cycles)");
                        ui.selectable_value(
                            &mut self.view_mode,
                            PreviewViewMode::Stacked,
                            "Stacked",
                        )
                        .on_hover_text("Show full stacked preview");
                        ui.checkbox(&mut self.show_stars_overlay, "Stars")
                            .on_hover_text("Overlay detected alignment stars on preview");
                        if ui
                            .small_button("×")
                            .on_hover_text("Clear stacked preview")
                            .clicked()
                        {
                            self.stacked_preview = None;
                            self.stacked_tex = None;
                            self.preview_stars.clear();
                            self.view_mode = PreviewViewMode::Original;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let _ = ui.small_button("?").on_hover_text(
                            "Keyboard Shortcuts:\n\
                             ← / → : Previous / Next frame\n\
                             Space : Preview window / cycle Original-Split-Stacked\n\
                             F / 1 : Fit / 100% zoom (or double-click)\n\
                             P / B / E / H : Pan / Paint Sky / Erase Ground / Horizon Line\n\
                             [ / ] : Decrease / Increase brush size\n\
                             M : Toggle Sky Mask overlay\n\
                             Ctrl+Z : Undo last Sky Mask edit\n\
                             Middle/Right-drag : Pan with any tool",
                        );
                        if !self.input_frames.is_empty() {
                            let label = format!(
                                "Frames ({}/{})",
                                self.enabled_frame_count(),
                                self.input_frames.len()
                            );
                            ui.toggle_value(&mut self.show_frames_panel, label)
                                .on_hover_text("Show/hide frame list panel");
                        }
                        if let Some(mem) = self.cached_mem {
                            ui.label(
                                egui::RichText::new(format!(
                                    "RAM: {:.0} MB (peak {:.0} MB)",
                                    mem.rss_mb, mem.peak_rss_mb
                                ))
                                .small()
                                .weak(),
                            );
                        }
                    });
                });
            });

        // CENTRAL INTERACTIVE VIEWPORT
        egui::CentralPanel::default().show(ctx, |ui| {
            let rect = ui.available_rect_before_wrap();
            self.last_viewport_size = rect.size();
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(8, 10, 15));

            let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());

            let Some(orig_tex) = self.orig_tex.clone() else {
                if self.is_loading_frame {
                    ui.centered_and_justified(|ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new());
                            ui.label("Decoding first frame...");
                        });
                    });
                } else {
                    self.show_empty_state_card(ui);
                }
                if is_hovering_files {
                    let p = ui.painter_at(rect);
                    p.rect_filled(
                        rect.shrink(12.0),
                        10.0,
                        egui::Color32::from_rgba_unmultiplied(37, 99, 235, 55),
                    );
                    p.rect_stroke(
                        rect.shrink(12.0),
                        10.0,
                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(96, 165, 250)),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop folder or image to load sequence",
                        egui::FontId::proportional(20.0),
                        egui::Color32::WHITE,
                    );
                }
                return;
            };

            let resp = ui.allocate_rect(rect, egui::Sense::click_and_drag());

            let tex_size = orig_tex.size_vec2();
            let fit_scale = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);

            // Mouse wheel zoom centered on cursor position
            if resp.hovered() {
                let scroll = ui.input(|i| i.raw_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    let old_zoom = self.zoom;
                    let factor = (1.0 + scroll * 0.0015).clamp(0.7, 1.4);
                    let new_zoom = (old_zoom * factor).clamp(0.25, 24.0);
                    if let Some(cursor) = resp.hover_pos() {
                        let ratio = new_zoom / old_zoom.max(1e-4);
                        let img_center = rect.center() + self.pan;
                        let offset = cursor - img_center;
                        self.pan -= offset * (ratio - 1.0);
                    }
                    self.zoom = new_zoom;
                }
            }

            // Double-click in Pan mode toggles Fit <-> 100%
            if resp.double_clicked() && self.tool == CanvasTool::Pan {
                if (self.zoom - 1.0).abs() > 0.05 || self.pan.length() > 2.0 {
                    self.zoom = 1.0;
                    self.pan = egui::Vec2::ZERO;
                } else {
                    self.zoom = match self.current_fit_img_scale(ctx) {
                        Some(fit) if fit > 1e-4 => (1.0 / fit).clamp(0.25, 24.0),
                        _ => 2.0,
                    };
                }
            }

            let draw_size = tex_size * fit_scale * self.zoom;
            let img_rect = egui::Rect::from_center_size(rect.center() + self.pan, draw_size);

            // Direct dragging of Before/After split divider on canvas
            let split_active =
                self.view_mode == PreviewViewMode::Split && self.stacked_tex.is_some();
            let split_x = img_rect.left() + img_rect.width() * self.split_pos;
            let near_split = split_active
                && resp
                    .hover_pos()
                    .or_else(|| resp.interact_pointer_pos())
                    .is_some_and(|p| {
                        (p.x - split_x).abs() <= 10.0
                            && p.y >= img_rect.top()
                            && p.y <= img_rect.bottom()
                    });
            if near_split || self.dragging_split {
                ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::ResizeHorizontal);
            }
            let primary_down = ui.input(|i| i.pointer.primary_down());
            if split_active && resp.drag_started() && near_split && primary_down {
                self.dragging_split = true;
            }
            if self.dragging_split {
                if resp.dragged() {
                    if let Some(ptr) = resp.interact_pointer_pos() {
                        self.split_pos =
                            ((ptr.x - img_rect.left()) / img_rect.width().max(1.0)).clamp(0.0, 1.0);
                    }
                } else {
                    self.dragging_split = false;
                }
            }

            // Pan handling (Pan tool OR middle/secondary mouse button drag)
            let mid_or_right_drag =
                ui.input(|i| i.pointer.middle_down() || i.pointer.secondary_down());
            if !self.dragging_split
                && resp.dragged()
                && (self.tool == CanvasTool::Pan || mid_or_right_drag)
            {
                self.pan += resp.drag_delta();
            }

            // Draw original / split / stacked image
            let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            match (self.view_mode, &self.stacked_tex) {
                (PreviewViewMode::Split, Some(stk_tex)) => {
                    let split_x = img_rect.left() + img_rect.width() * self.split_pos;
                    let left_rect = egui::Rect::from_min_max(
                        img_rect.min,
                        egui::pos2(split_x, img_rect.max.y),
                    );
                    let right_rect = egui::Rect::from_min_max(
                        egui::pos2(split_x, img_rect.min.y),
                        img_rect.max,
                    );
                    let left_uv = egui::Rect::from_min_max(
                        egui::pos2(0.0, 0.0),
                        egui::pos2(self.split_pos, 1.0),
                    );
                    let right_uv = egui::Rect::from_min_max(
                        egui::pos2(self.split_pos, 0.0),
                        egui::pos2(1.0, 1.0),
                    );

                    painter.image(orig_tex.id(), left_rect, left_uv, egui::Color32::WHITE);
                    painter.image(stk_tex.id(), right_rect, right_uv, egui::Color32::WHITE);
                    let line_w = if near_split || self.dragging_split {
                        3.0_f32
                    } else {
                        2.0_f32
                    };
                    painter.line_segment(
                        [
                            egui::pos2(split_x, img_rect.top()),
                            egui::pos2(split_x, img_rect.bottom()),
                        ],
                        egui::Stroke::new(line_w, egui::Color32::from_rgb(250, 204, 21)),
                    );
                    // Draggable handle pill at vertical center
                    let handle_center = egui::pos2(
                        split_x,
                        img_rect.center().y.clamp(rect.top() + 30.0, rect.bottom() - 30.0),
                    );
                    let handle_rect =
                        egui::Rect::from_center_size(handle_center, egui::vec2(22.0, 28.0));
                    painter.rect_filled(
                        handle_rect,
                        6.0,
                        egui::Color32::from_rgba_unmultiplied(15, 18, 28, 220),
                    );
                    painter.rect_stroke(
                        handle_rect,
                        6.0,
                        egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(250, 204, 21)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        handle_center,
                        egui::Align2::CENTER_CENTER,
                        "↔",
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_rgb(250, 204, 21),
                    );

                    painter.text(
                        egui::pos2((split_x - 10.0).max(rect.left() + 65.0), rect.top() + 14.0),
                        egui::Align2::RIGHT_TOP,
                        "ORIGINAL",
                        egui::FontId::proportional(12.0),
                        egui::Color32::from_rgb(255, 220, 140),
                    );
                    painter.text(
                        egui::pos2((split_x + 10.0).min(rect.right() - 75.0), rect.top() + 14.0),
                        egui::Align2::LEFT_TOP,
                        "STACKED",
                        egui::FontId::proportional(12.0),
                        egui::Color32::from_rgb(120, 240, 180),
                    );
                }
                (PreviewViewMode::Stacked, Some(stk_tex)) => {
                    painter.image(stk_tex.id(), img_rect, full_uv, egui::Color32::WHITE);
                }
                _ => {
                    painter.image(orig_tex.id(), img_rect, full_uv, egui::Color32::WHITE);
                }
            }

            // Sky mask overlay
            if self.show_mask_overlay && self.cfg.stack.ground_mode != GroundMode::AllSky {
                if let Some(mtex) = &self.mask_tex {
                    painter.image(mtex.id(), img_rect, full_uv, egui::Color32::WHITE);
                }
            }

            // Detected stars overlay
            if self.show_stars_overlay {
                if let Some(cur) = &self.current_image {
                    let sx = img_rect.width() / cur.width.max(1) as f32;
                    let sy = img_rect.height() / cur.height.max(1) as f32;
                    for s in &self.preview_stars {
                        let pos = egui::pos2(img_rect.left() + s.x * sx, img_rect.top() + s.y * sy);
                        painter.circle_stroke(
                            pos,
                            4.0,
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(74, 222, 128)),
                        );
                    }
                }
            }

            // Interactive Sky Mask Brush / Eraser / Horizon Line painting
            if self.cfg.stack.ground_mode != GroundMode::AllSky
                && !mid_or_right_drag
                && !self.dragging_split
            {
                if let Some(pointer) = resp.interact_pointer_pos() {
                    let nx = ((pointer.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0);
                    let ny = ((pointer.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0);

                    match self.tool {
                        CanvasTool::PaintSky | CanvasTool::EraseGround => {
                            let paint_sky = self.tool == CanvasTool::PaintSky;
                            if resp.drag_started() || (resp.clicked() && !self.mask_stroke_active) {
                                self.push_mask_undo();
                                self.mask_stroke_active = true;
                            }
                            if resp.clicked() || resp.dragged() {
                                if let Some(mask) = &mut self.sky_mask {
                                    let mx = nx * (mask.width - 1) as f32;
                                    let my = ny * (mask.height - 1) as f32;
                                    let r =
                                        self.brush_radius_norm * mask.width.max(mask.height) as f32;
                                    mask.paint_circle(mx, my, r, 0.65, paint_sky);
                                    self.mask_tex_dirty = true;
                                }
                            }
                            if !resp.dragged() {
                                self.mask_stroke_active = false;
                            }
                        }
                        CanvasTool::HorizonLine => {
                            if resp.drag_started() {
                                self.horizon_drag_start = Some((nx, ny));
                                self.horizon_drag_cur = Some((nx, ny));
                            } else if resp.dragged() {
                                self.horizon_drag_cur = Some((nx, ny));
                            } else if resp.drag_stopped() {
                                if let (Some((x0, y0)), Some((x1, y1))) =
                                    (self.horizon_drag_start.take(), self.horizon_drag_cur.take())
                                {
                                    self.push_mask_undo();
                                    if let Some(mask) = &mut self.sky_mask {
                                        let dx = (x1 - x0).abs();
                                        let (yl, yr) = if dx > 0.01 {
                                            let slope = (y1 - y0) / (x1 - x0);
                                            let y_left = (y0 - slope * x0) * mask.height as f32;
                                            let y_right =
                                                (y0 + slope * (1.0 - x0)) * mask.height as f32;
                                            (y_left, y_right)
                                        } else {
                                            let ym = y1 * mask.height as f32;
                                            (ym, ym)
                                        };
                                        *mask = SkyMask::from_horizon_line(
                                            mask.width,
                                            mask.height,
                                            yl,
                                            yr,
                                            4.0,
                                        );
                                        self.mask_tex_dirty = true;
                                    }
                                }
                            }
                        }
                        CanvasTool::Pan => {}
                    }
                } else {
                    self.mask_stroke_active = false;
                }

                // Visual cursor preview for brush / horizon line
                if let Some(hover) = resp.hover_pos() {
                    if matches!(self.tool, CanvasTool::PaintSky | CanvasTool::EraseGround) {
                        let r_screen =
                            self.brush_radius_norm * img_rect.width().max(img_rect.height());
                        let col = if self.tool == CanvasTool::PaintSky {
                            egui::Color32::from_rgb(56, 189, 248)
                        } else {
                            egui::Color32::from_rgb(248, 113, 113)
                        };
                        painter.circle_stroke(hover, r_screen, egui::Stroke::new(1.5_f32, col));
                    }
                }
                if let (Some((x0, y0)), Some((x1, y1))) =
                    (self.horizon_drag_start, self.horizon_drag_cur)
                {
                    let p0 = egui::pos2(
                        img_rect.left() + x0 * img_rect.width(),
                        img_rect.top() + y0 * img_rect.height(),
                    );
                    let p1 = egui::pos2(
                        img_rect.left() + x1 * img_rect.width(),
                        img_rect.top() + y1 * img_rect.height(),
                    );
                    painter.line_segment(
                        [p0, p1],
                        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(56, 189, 248)),
                    );
                }
            }

            // Floating async status pill (loading frame / stacking preview)
            if self.is_loading_frame || self.is_previewing {
                let msg = if self.is_previewing {
                    format!("Stacking preview (N={})...", self.cfg.window_size)
                } else {
                    "Decoding frame...".to_string()
                };
                egui::Area::new(egui::Id::new("viewport_busy_pill"))
                    .interactable(false)
                    .fixed_pos(egui::pos2(rect.center().x - 95.0, rect.top() + 14.0))
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied(15, 20, 32, 225))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(59, 130, 246)))
                            .corner_radius(14.0)
                            .inner_margin(egui::Margin::symmetric(12, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(14.0));
                                    ui.label(
                                        egui::RichText::new(msg)
                                            .small()
                                            .color(egui::Color32::WHITE),
                                    );
                                });
                            });
                    });
            }

            // Active drag-and-drop overlay
            if is_hovering_files {
                painter.rect_filled(
                    rect.shrink(12.0),
                    10.0,
                    egui::Color32::from_rgba_unmultiplied(37, 99, 235, 55),
                );
                painter.rect_stroke(
                    rect.shrink(12.0),
                    10.0,
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(96, 165, 250)),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Drop folder or image to load sequence",
                    egui::FontId::proportional(20.0),
                    egui::Color32::WHITE,
                );
            }
        });
    }
}
