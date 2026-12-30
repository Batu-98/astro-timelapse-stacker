pub mod align;
pub mod astro;
pub mod auto_mask;
pub mod cache;
pub mod calibration;
pub mod catalog;
#[cfg(feature = "catalog-download")]
pub mod catalog_download;
pub mod compute;
pub mod demosaic;
pub mod error;
pub mod crop;
pub mod dehaze;
pub mod develop;
pub mod exif;
pub mod ffmpeg;
pub mod fits;
pub mod flicker;
mod frame_store;
pub mod gpu;
pub mod image_buf;
pub mod kdtree;
pub mod keyframes;
pub mod io;
pub mod layered_tiff;
mod lens;
pub mod masks;
pub mod meteor;
pub mod npy;
pub mod pipeline;
pub mod platesolve;
pub mod preset;
pub mod rc_astro;
pub mod sidecar;
pub mod single_image;
mod single_stack;
pub mod stack;
pub mod star_color;
pub mod star_correct;
pub mod star_patterns;
pub mod stars;
pub mod synthetic;
pub mod stretch;
pub mod sysinfo;
pub mod transform;
pub mod warp;
pub mod watermark;

pub use align::{align_stars, AlignConfig, LocalMesh, StarTransform};
pub use astro::{
    apply_astro, apply_astro_with_refs, AstroConfig, AstroState, StarColorMode, StarColorResult,
};
pub use cache::{
    downsample_proxy, downsample_to, hash_stage_key, ScaledRadius, StageCache, StageCacheStats, StageId,
    MAX_PROXY_DIM,
};
pub use calibration::{
    build_master_dark, build_master_dark_from_paths, build_master_flat,
    build_master_flat_from_paths, MasterDark, MasterFlat,
};
pub use compute::{ComputeMode, ComputeSettings, PerformanceProfile};
pub use gpu::{
    apply_develop_and_masks_with_compute, gpu_device_info, lock_gpu_test,
    set_force_gpu_failure_for_test, stack_window_with_compute, with_forced_gpu_failure_for_test,
    ComputeRunInfo, GpuDeviceInfo, AUTO_GPU_MIN_PIXELS,
};
pub use crop::{parse_ratio, Crop, CropRatio, CropRect, PxRect, MIN_CROP_PX};
pub use dehaze::apply_dehaze;
pub use stretch::{MAX_SKY_BLACK, SKY_MEASURE_EDGE};
pub use develop::{
    apply_develop, apply_whole_picture_steps, build_luts, CurvePoints, DetailBase, DetailNeeds, DevelopConfig, ToneCurves,
};
pub use error::{Result, TlError};
pub use star_color::StarColorRefs;
pub use star_correct::StarCorrectionReport;
pub use masks::{
    apply_masks, BrushMask, LocalAdjust, MaskLayer, MaskPlanes, MaskShape, MaskStack, RadialMask,
};
pub use keyframes::{
    count_exif_steps, exif_step_gains, frame_key, read_sequence_meta, sequence_exif_gains,
    Keyframe, KeyframeConfig, ResolvedKeyframes,
};
pub use exif::{
    lookup_sensor, read_frame_meta, relative_ev, resolve_optics, FrameMeta, Optics,
    OpticsOverride, OpticsSource, SensorInfo,
};
pub use ffmpeg::{find_ffmpeg, probe_ffmpeg, user_ffmpeg_dir};
pub use flicker::{deflicker_gains, measure_frame_luma, smooth_luma_series, FlickerConfig};
pub use image_buf::{BayerImage, CfaPattern, DecodedFrame, LinearImage, SkyMask};
pub use io::{
    build_video_filter_graph, decode_frame, discover_frames_in_dir, resolve_video_dimensions,
    save_image, save_image_with_watermark, FfmpegVideoWriter, InputColorSpace, OutputFormat,
    OutputGamma, VideoAspect, VideoCodec, VideoFitMode, VideoQuality, VideoResolution,
};
pub use layered_tiff::{
    write_layered_tiff, write_layered_tiff_sparse, LayeredTiffLayer, SparseLayeredTiffLayer,
    SparseRgbaSpan,
};
pub use meteor::{
    MeteorCoordMode, MeteorExportConfig, MeteorLight, MeteorReport, MeteorSensitivity, TrailClass,
};
pub use pipeline::{
    build_calibration_masters, plan_windows, prepare_mask, preview_single_window,
    preview_single_window_with_masters, process_sequence, process_sequence_with_masters,
    EdgeHandling, KeptMeteors, PassthroughConfig, PassthroughMode, PlateSolveConfig, PreviewResult,
    ProgressUpdate, RunReport, ScanMask, StackConfig, StageTimings, VideoExportConfig, WindowSolve, WindowStarColor,
};
pub use preset::{LoadedPresetFile, OutputMode, PresetStackMode, StackPreset};
pub use rc_astro::{find_rc_astro, probe_rc_astro, RcAstro, RcAstroInfo, RcAstroSettings};
pub use sidecar::{
    import_xmp_sequence, parse_xmp, read_xmp, sidecar_path_for_dir, xmp_sidecar_for, Sidecar,
    XmpImport, XmpSettings, SIDECAR_FILE_NAME,
};
pub use single_image::{
    fits_in_memory, fits_on_disk, sanitize_stem, single_image_disk_bytes,
    single_image_required_bytes, unique_output_path, SingleImageConfig, DEFAULT_SINGLE_IMAGE_STEM,
};
pub use stack::{stack_window, GroundMode, StackMode, StackParams};
pub use stars::{detect_stars, Star, StarDetectConfig};
pub use sysinfo::{
    available_memory_bytes, free_disk_bytes, process_memory_mb, ProcessMemoryMb,
};
pub use transform::Orientation;
pub use watermark::{
    composite_watermark_u16_rgb, composite_watermark_u8_rgb, compute_placement,
    delete_watermark_preset, list_watermark_presets, load_watermark_preset, save_watermark_preset,
    watermark_presets_dir, LoadedWatermark, WatermarkAnchor, WatermarkConfig, WatermarkPreset,
};

struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{}] {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

static STDERR_LOGGER: StderrLogger = StderrLogger;

/// Initialize a minimal stderr logger for CLI/GUI binaries (idempotent).
/// Defaults to `Warn` unless `RUST_LOG` specifies `error|warn|info|debug|trace|off`.
pub fn init_stderr_logger() {
    let level = match std::env::var("RUST_LOG")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "off" => log::LevelFilter::Off,
        "error" => log::LevelFilter::Error,
        "info" => log::LevelFilter::Info,
        "debug" => log::LevelFilter::Debug,
        "trace" => log::LevelFilter::Trace,
        _ => log::LevelFilter::Warn,
    };
    if log::set_logger(&STDERR_LOGGER).is_ok() {
        log::set_max_level(level);
    }
}
