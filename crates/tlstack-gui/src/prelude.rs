// Shared imports for all GUI modules.
#![allow(unused_imports)]

pub(crate) use eframe::egui;
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use std::collections::{HashMap, HashSet};
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) use std::sync::{mpsc, Arc, Condvar, Mutex};
pub(crate) use std::time::{Duration, Instant};
pub(crate) use tlstack_core::auto_mask::AutoMask;
pub(crate) use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig};
pub(crate) use tlstack_core::{
    apply_astro, apply_astro_with_refs, build_master_dark_from_paths, build_master_flat_from_paths, composite_watermark_u8_rgb,
    decode_frame, delete_watermark_preset, discover_frames_in_dir, downsample_proxy, downsample_to,
    hash_stage_key, list_watermark_presets, plan_windows, preview_single_window_with_masters,
    process_memory_mb, process_sequence_with_masters, resolve_video_dimensions, save_image,
    save_watermark_preset, apply_whole_picture_steps, apply_develop, apply_develop_and_masks_with_compute, frame_key,
    gpu_device_info, import_xmp_sequence, read_frame_meta, resolve_optics,
    watermark_presets_dir, AstroConfig, AstroState, CurvePoints, DetailBase, DetailNeeds,
    BrushMask, DevelopConfig, GpuDeviceInfo, Keyframe, LocalAdjust, MaskLayer, MaskPlanes,
    MaskShape, MaskStack, RadialMask, Sidecar, Crop, CropRatio, CropRect, PxRect, MAX_SKY_BLACK, SKY_MEASURE_EDGE, MIN_CROP_PX, SIDECAR_FILE_NAME,
    sidecar_path_for_dir,
    ComputeMode, ComputeSettings, DecodedFrame, EdgeHandling, FrameMeta, GroundMode, OpticsOverride,
    OpticsSource, PassthroughMode,
    InputColorSpace, LinearImage, LoadedPresetFile, LoadedWatermark, MasterDark, MasterFlat,
    MeteorCoordMode, MeteorLight, MeteorSensitivity, Orientation, OutputFormat, OutputGamma, OutputMode, PerformanceProfile,
    PresetStackMode, PreviewResult, ProcessMemoryMb, ProgressUpdate, RunReport, ScanMask, SkyMask,
    available_memory_bytes, fits_in_memory, fits_on_disk, free_disk_bytes, single_image_disk_bytes,
    single_image_required_bytes, TlError,
    StackConfig, StackPreset, StageCache, StageId, Star, StarColorMode, StarColorRefs, StarCorrectionReport, VideoAspect, VideoCodec, VideoFitMode,
    VideoQuality, VideoResolution, WatermarkAnchor,
    WatermarkConfig, WatermarkPreset,
};

pub(crate) use crate::app::TlStackApp;
pub(crate) use crate::panels::crop_canvas::CropDrag;
pub(crate) use crate::panels::layer_canvas::LayerHandle;
pub(crate) use crate::panels::sidebar::layers::LayerKind;
pub(crate) use crate::state::*;
pub(crate) use crate::util::*;
pub(crate) use crate::worker::*;
pub(crate) use crate::ui::toast::{ToastAction, ToastKind};
