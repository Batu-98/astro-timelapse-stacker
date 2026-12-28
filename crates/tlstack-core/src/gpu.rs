//! Profile-guided headless `wgpu` GPU compute backend for:
//! 1. Fused strip `Develop + Layered Masks` (`develop_and_mask.wgsl` + `luma_sqrt.wgsl` + `box_blur.wgsl`)
//! 2. Strip `Warp + Stack` (`warp_and_stack.wgsl`: centered homography, LocalMesh, Catmull-Rom,
//!    Mean / Median / Kappa-Sigma with Freeze Ground & Sky Mask)
//! 3. `Combine` of already warped samples (`combine_u16.wgsl`) for single images of many frames
//!
//! Architectural invariants:
//! - `LinearImage.data` (`&[u16]`) is transferred as packed `array<u32>` (2 pixels = 3 `u32`,
//!   144 MB @ 24 MP instead of 384 MB RGBA f32) with lock-free pixel-pair writes in WGSL.
//! - Strip processing keeps VRAM bounded (`< 250 MB` even on 60 MP RAW sequences).
//! - `ComputeMode::AutoFastest` keeps interactive proxies (`<= 2 MP`) on CPU (avoiding PCIe
//!   round-trip overhead) and routes full-resolution Refresh & Batch Export to GPU.
//! - Any GPU initialization, VRAM, or validation failure falls back safely to CPU and returns
//!   a user-visible warning message for Toast / CLI reporting.

use crate::align::StarTransform;
use crate::compute::ComputeMode;
use crate::develop::{apply_develop, DetailBase, DevelopConfig};
use crate::frame_store::{BandCombiner, CombineRule, CpuCombiner};
use crate::image_buf::{LinearImage, SkyMask};
use crate::masks::{MaskPlanes, MaskStack};
use crate::stack::{stack_window, StackParams};
use crate::transform::Orientation;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pixel threshold above which `ComputeMode::AutoFastest` prefers GPU over CPU.
/// Interactive proxies (`<= 1600 px`, `<= 1.7 MP`) stay on CPU (~10-17 ms without PCIe latency).
pub const AUTO_GPU_MIN_PIXELS: usize = 2_000_000;

static FORCE_GPU_FAILURE: AtomicBool = AtomicBool::new(false);
static GPU_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquire the process-wide GPU test lock so tests toggling `FORCE_GPU_FAILURE` never race
/// with concurrent GPU parity tests in the same test binary.
pub fn lock_gpu_test() -> std::sync::MutexGuard<'static, ()> {
    GPU_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
}

/// Test helper: force the GPU backend to report unavailability so CPU fallback and UI Toast
/// paths can be deterministically verified on machines that have a working GPU.
pub fn set_force_gpu_failure_for_test(force: bool) {
    FORCE_GPU_FAILURE.store(force, Ordering::SeqCst);
}

/// Run `f` with `FORCE_GPU_FAILURE` enabled under the shared GPU test lock, restoring `false`
/// automatically even if `f` panics.
pub fn with_forced_gpu_failure_for_test<R>(f: impl FnOnce() -> R) -> R {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            FORCE_GPU_FAILURE.store(false, Ordering::SeqCst);
        }
    }
    let _lock = lock_gpu_test();
    FORCE_GPU_FAILURE.store(true, Ordering::SeqCst);
    let _reset = ResetGuard;
    f()
}

/// Test helper: lose the GPU device the way a driver crash does. It stays lost for the whole
/// process, so only a test binary of its own may call this. `false` when no GPU was in use.
#[doc(hidden)]
pub fn lose_gpu_for_test() -> bool {
    #[cfg(feature = "gpu")]
    {
        imp::lose_device()
    }
    #[cfg(not(feature = "gpu"))]
    {
        false
    }
}

/// Information about the active or detected GPU compute adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuDeviceInfo {
    pub available: bool,
    pub name: String,
    pub backend: String,
    pub error: Option<String>,
}

/// Outcome metadata returned alongside a compute stage execution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComputeRunInfo {
    pub used_gpu: bool,
    pub backend_label: String,
    /// Present when GPU was requested (or attempted in Auto) and failed, triggering CPU fallback.
    pub fallback_warning: Option<String>,
}

/// Query whether a usable `wgpu` GPU compute adapter is available on this host.
/// Lightweight: probes adapter info only without creating a device or compiling shaders
/// (reuses cached context info if the compute device was already initialized).
pub fn gpu_device_info() -> GpuDeviceInfo {
    if FORCE_GPU_FAILURE.load(Ordering::SeqCst) {
        return GpuDeviceInfo {
            available: false,
            name: String::new(),
            backend: "None".to_string(),
            error: Some("Simulated GPU failure".to_string()),
        };
    }
    #[cfg(feature = "gpu")]
    {
        imp::probe_device_info()
    }
    #[cfg(not(feature = "gpu"))]
    {
        GpuDeviceInfo {
            available: false,
            name: String::new(),
            backend: "Disabled".to_string(),
            error: Some("Built without `gpu` feature".to_string()),
        }
    }
}

const GPU_LOST: &str = "the GPU stopped responding";

/// Runs `work` on the GPU. wgpu panics when the device is lost, for example after a driver crash;
/// that becomes an error here, so that the caller goes on with the CPU. The panic leaves the locks
/// of the GPU context poisoned: later calls fail at once with the same error.
fn catch_gpu_loss<R>(work: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| Err(GPU_LOST.to_string()))
}

/// Decide whether a stage on an image with `pixels` pixels should try the GPU.
pub fn should_attempt_gpu(mode: ComputeMode, pixels: usize) -> bool {
    match mode {
        ComputeMode::Cpu => false,
        ComputeMode::Gpu => true,
        ComputeMode::AutoFastest => pixels > AUTO_GPU_MIN_PIXELS,
    }
}

/// Run the fused `Develop + Layered Masks` stage using the requested `ComputeMode`.
/// Falls back cleanly to CPU if GPU is disabled, unavailable, or encounters an error.
#[allow(clippy::too_many_arguments)]
pub fn apply_develop_and_masks_with_compute(
    img: &mut LinearImage,
    develop: &DevelopConfig,
    detail_base: Option<&DetailBase>,
    masks: Option<(&MaskStack, &MaskPlanes, Orientation)>,
    mode: ComputeMode,
) -> ComputeRunInfo {
    // Dehaze has no shader: it runs here once, and never again in a fallback below.
    if develop.needs_dehaze() && img.width > 0 && img.height > 0 {
        crate::dehaze::apply_dehaze(img, develop.dehaze);
        return apply_develop_and_masks_with_compute(img, &develop.without_dehaze(), None, masks, mode);
    }
    let dev_active = develop.is_active();
    let mask_active = masks.is_some_and(|(s, _, _)| s.is_active());
    if !dev_active && !mask_active {
        return ComputeRunInfo {
            used_gpu: false,
            backend_label: "CPU".to_string(),
            fallback_warning: None,
        };
    }

    let pixels = img.pixel_count();
    if should_attempt_gpu(mode, pixels) {
        #[cfg(feature = "gpu")]
        {
            if FORCE_GPU_FAILURE.load(Ordering::SeqCst) {
                let reason = "GPU unavailable — running on CPU (simulated GPU error)".to_string();
                run_develop_and_masks_cpu(img, develop, detail_base, masks);
                return ComputeRunInfo {
                    used_gpu: false,
                    backend_label: "CPU (fallback)".to_string(),
                    fallback_warning: Some(reason),
                };
            }
            match catch_gpu_loss(|| imp::run_develop_and_masks_gpu(img, develop, masks)) {
                Ok(label) => {
                    return ComputeRunInfo {
                        used_gpu: true,
                        backend_label: label,
                        fallback_warning: None,
                    };
                }
                Err(e) => {
                    log::warn!("GPU develop+masks failed ({e}); falling back to CPU");
                    run_develop_and_masks_cpu(img, develop, detail_base, masks);
                    let warning = format!("GPU unavailable — running on CPU ({e})");
                    return ComputeRunInfo {
                        used_gpu: false,
                        backend_label: "CPU (fallback)".to_string(),
                        fallback_warning: Some(warning),
                    };
                }
            }
        }
        #[cfg(not(feature = "gpu"))]
        {
            run_develop_and_masks_cpu(img, develop, detail_base, masks);
            let warning = if mode == ComputeMode::Gpu {
                Some("GPU unavailable — running on CPU (built without GPU support)".to_string())
            } else {
                None
            };
            return ComputeRunInfo {
                used_gpu: false,
                backend_label: "CPU".to_string(),
                fallback_warning: warning,
            };
        }
    }

    run_develop_and_masks_cpu(img, develop, detail_base, masks);
    ComputeRunInfo {
        used_gpu: false,
        backend_label: "CPU".to_string(),
        fallback_warning: None,
    }
}

fn run_develop_and_masks_cpu(
    img: &mut LinearImage,
    develop: &DevelopConfig,
    detail_base: Option<&DetailBase>,
    masks: Option<(&MaskStack, &MaskPlanes, Orientation)>,
) {
    if develop.is_active() {
        apply_develop(img, develop, detail_base);
    }
    if let Some((stack, planes, orient)) = masks {
        if stack.is_active() {
            planes.apply(img, stack, orient);
        }
    }
}

/// Most frames the GPU stacker takes (the size of its shader's sample arrays).
pub(crate) const GPU_MAX_STACK_FRAMES: usize = 32;

/// Run `stack_window` using the requested `ComputeMode` (strip-based GPU shader when enabled
/// and beneficial; automatic CPU fallback on error or `N > 32`).
pub fn stack_window_with_compute(
    frames: &[&LinearImage],
    transforms: &[StarTransform],
    ref_idx: usize,
    sky_mask: Option<&SkyMask>,
    params: &StackParams,
    mode: ComputeMode,
) -> (LinearImage, ComputeRunInfo) {
    let pixels = frames.get(ref_idx).map_or(0, |f| f.pixel_count());
    let gpu_eligible = frames.len() <= GPU_MAX_STACK_FRAMES && frames.len() > 1 && should_attempt_gpu(mode, pixels);

    if gpu_eligible {
        #[cfg(feature = "gpu")]
        {
            if FORCE_GPU_FAILURE.load(Ordering::SeqCst) {
                let out = stack_window(frames, transforms, ref_idx, sky_mask, params);
                return (
                    out,
                    ComputeRunInfo {
                        used_gpu: false,
                        backend_label: "CPU (fallback)".to_string(),
                        fallback_warning: Some(
                            "GPU unavailable — running on CPU (simulated GPU error)".to_string(),
                        ),
                    },
                );
            }
            match catch_gpu_loss(|| imp::run_stack_window_gpu(frames, transforms, ref_idx, sky_mask, params)) {
                Ok((out, label)) => {
                    return (
                        out,
                        ComputeRunInfo {
                            used_gpu: true,
                            backend_label: label,
                            fallback_warning: None,
                        },
                    );
                }
                Err(e) => {
                    log::warn!("GPU stack_window failed ({e}); falling back to CPU");
                    let out = stack_window(frames, transforms, ref_idx, sky_mask, params);
                    return (
                        out,
                        ComputeRunInfo {
                            used_gpu: false,
                            backend_label: "CPU (fallback)".to_string(),
                            fallback_warning: Some(format!(
                                "GPU unavailable — running on CPU ({e})"
                            )),
                        },
                    );
                }
            }
        }
        #[cfg(not(feature = "gpu"))]
        {
            let out = stack_window(frames, transforms, ref_idx, sky_mask, params);
            let warning = if mode == ComputeMode::Gpu {
                Some("GPU unavailable — running on CPU (built without GPU support)".to_string())
            } else {
                None
            };
            return (
                out,
                ComputeRunInfo {
                    used_gpu: false,
                    backend_label: "CPU".to_string(),
                    fallback_warning: warning,
                },
            );
        }
    }

    let out = stack_window(frames, transforms, ref_idx, sky_mask, params);
    (
        out,
        ComputeRunInfo {
            used_gpu: false,
            backend_label: "CPU".to_string(),
            fallback_warning: None,
        },
    )
}

/// Most frames the GPU combines: WGSL guarantees 8 KB for the sample array of a pixel.
pub(crate) const GPU_MAX_COMBINE_FRAMES: usize = 2048;

/// Fills `out` and returns the name of the GPU, see [`BandCombiner::combine`].
type GpuCombine = fn(&[u16], usize, &CombineRule, &mut [u16]) -> Result<String, String>;

/// Combines on the GPU where the compute mode asks for it. After a GPU error the rest, including
/// the failed block, runs on the CPU with the same result.
pub(crate) struct AutoCombiner {
    gpu: GpuCombine,
    try_gpu: bool,
    gpu_label: Option<String>,
    warning: Option<String>,
}

impl AutoCombiner {
    pub(crate) fn new(mode: ComputeMode, pixels: usize) -> Self {
        let wanted = should_attempt_gpu(mode, pixels);
        let built_in = cfg!(feature = "gpu");
        let warning = (!built_in && mode == ComputeMode::Gpu)
            .then(|| "GPU unavailable — running on CPU (built without GPU support)".to_string());
        Self {
            gpu: combine_on_gpu,
            try_gpu: wanted && built_in,
            gpu_label: None,
            warning,
        }
    }

    pub(crate) fn run_info(&self) -> ComputeRunInfo {
        let used_gpu = self.gpu_label.is_some() && self.warning.is_none();
        ComputeRunInfo {
            used_gpu,
            backend_label: match (&self.gpu_label, &self.warning) {
                (Some(label), None) => label.clone(),
                (None, None) => "CPU".to_string(),
                (_, Some(_)) => "CPU (fallback)".to_string(),
            },
            fallback_warning: self.warning.clone(),
        }
    }
}

impl BandCombiner for AutoCombiner {
    fn combine(&mut self, samples: &[u16], frames: usize, rule: &CombineRule, out: &mut [u16]) {
        if self.try_gpu {
            let result = if frames > GPU_MAX_COMBINE_FRAMES {
                Err(format!("more than {GPU_MAX_COMBINE_FRAMES} frames"))
            } else if FORCE_GPU_FAILURE.load(Ordering::SeqCst) {
                Err("simulated GPU error".to_string())
            } else {
                catch_gpu_loss(|| (self.gpu)(samples, frames, rule, out))
            };
            match result {
                Ok(label) => {
                    self.gpu_label = Some(label);
                    return;
                }
                Err(e) => {
                    log::warn!("GPU combine failed ({e}); falling back to CPU");
                    self.try_gpu = false;
                    self.warning = Some(format!("GPU unavailable — running on CPU ({e})"));
                }
            }
        }
        CpuCombiner.combine(samples, frames, rule, out);
    }
}

#[cfg(feature = "gpu")]
use imp::run_combine_gpu as combine_on_gpu;

#[cfg(not(feature = "gpu"))]
fn combine_on_gpu(_: &[u16], _: usize, _: &CombineRule, _: &mut [u16]) -> Result<String, String> {
    Err("built without GPU support".to_string())
}

#[cfg(feature = "gpu")]
mod imp {
    use super::*;
    use crate::cache::ScaledRadius;
    use crate::develop::{build_luts, DetailNeeds};
    use crate::masks::Plane;
    use crate::stack::{estimate_sky_median_rgb, GroundMode, StackMode};
    use bytemuck::{Pod, Zeroable};
    use rayon::prelude::*;
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    use wgpu::util::DeviceExt;

    const DEV_STRIP_H: u32 = 1024;
    const STACK_STRIP_H_MAX: u32 = 512;
    const STACK_STRIP_TARGET_BYTES: u64 = 112 * 1024 * 1024;

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct CombineUniforms {
        frames: u32,
        len: u32,
        mode: u32,
        bright_guard_n2: u32,
        factor: u32,
        min_limit: u32,
        row_invocations: u32,
        _pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct LumaParams {
        width: u32,
        height: u32,
        _pad0: u32,
        _pad1: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct BlurParams {
        width: u32,
        height: u32,
        radius: u32,
        _pad: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct DevMaskParams {
        width: u32,
        strip_height: u32,
        full_height: u32,
        y_offset: u32,
        halo_top: u32,
        flags: u32,
        orient_rot: u32,
        orient_flips: u32,
        texture_gain: f32,
        clarity_gain: f32,
        deblur_gain: f32,
        saturation: f32,
        vibrance: f32,
        layer_count: u32,
        _pad0: u32,
        _pad1: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct MaskLayerGpu {
        kind: u32,
        has_lut: u32,
        lut_offset_u16: u32,
        raster_offset: u32,
        raster_w: u32,
        raster_h: u32,
        invert: u32,
        _pad: u32,
        opacity: f32,
        saturation: f32,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        inner: f32,
        cos_a: f32,
        sin_a: f32,
        sx: f32,
        sy: f32,
        _pad2: f32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct StackUniforms {
        width: u32,
        height: u32,
        y_offset: u32,
        strip_height: u32,
        num_frames: u32,
        ref_idx: u32,
        stack_mode: u32,
        ground_mode: u32,
        bright_guard_n2: u32,
        has_mask: u32,
        kappa: f32,
        cx: f32,
        cy: f32,
        _pad0: u32,
        _pad1: u32,
        _pad2: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct FrameDesc {
        h0: [f32; 4],
        h1: [f32; 4],
        h2: [f32; 4],
        offset_rgb: [f32; 4],
        data_offset_u16: u32,
        src_y0: u32,
        src_rows: u32,
        mesh_cols: u32,
        mesh_rows: u32,
        mesh_offset: u32,
        mesh_w: f32,
        mesh_h: f32,
    }

    pub(super) struct GpuContext {
        pub(super) info: GpuDeviceInfo,
        device: wgpu::Device,
        queue: wgpu::Queue,
        luma_pipeline: wgpu::ComputePipeline,
        blur_h_pipeline: wgpu::ComputePipeline,
        blur_v_pipeline: wgpu::ComputePipeline,
        dev_mask_pipeline: wgpu::ComputePipeline,
        stack_pipeline: wgpu::ComputePipeline,
        /// Combine pipelines by the size of their sample array, built when first needed.
        combine_pipelines: Mutex<HashMap<usize, wgpu::ComputePipeline>>,
        /// Serialize GPU submissions cleanly across concurrent callers (e.g. preview + tests).
        lock: Mutex<()>,
        /// Set by wgpu when the device is lost.
        lost: Arc<AtomicBool>,
    }

    impl GpuContext {
        /// wgpu reports a loss with a panic, which poisons the lock, or with an error.
        fn is_lost(&self) -> bool {
            self.lost.load(Ordering::SeqCst) || self.lock.is_poisoned()
        }
    }

    static GPU_CONTEXT: OnceLock<Result<GpuContext, String>> = OnceLock::new();
    static GPU_PROBE_INFO: OnceLock<GpuDeviceInfo> = OnceLock::new();

    pub(super) fn probe_device_info() -> GpuDeviceInfo {
        match GPU_CONTEXT.get() {
            Some(Ok(ctx)) if ctx.is_lost() => {
                return GpuDeviceInfo {
                    available: false,
                    error: Some(GPU_LOST.to_string()),
                    ..ctx.info.clone()
                }
            }
            Some(Ok(ctx)) => return ctx.info.clone(),
            Some(Err(e)) => {
                return GpuDeviceInfo {
                    available: false,
                    name: String::new(),
                    backend: "None".to_string(),
                    error: Some(e.clone()),
                }
            }
            None => {}
        }
        GPU_PROBE_INFO
            .get_or_init(|| {
                let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::PRIMARY,
                    ..Default::default()
                });
                let Some(adapter) =
                    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::HighPerformance,
                        compatible_surface: None,
                        force_fallback_adapter: false,
                    }))
                else {
                    return GpuDeviceInfo {
                        available: false,
                        name: String::new(),
                        backend: "None".to_string(),
                        error: Some("No hardware GPU adapter found".to_string()),
                    };
                };
                let info = adapter.get_info();
                if info.device_type == wgpu::DeviceType::Cpu {
                    return GpuDeviceInfo {
                        available: false,
                        name: info.name.clone(),
                        backend: format!("{:?}", info.backend),
                        error: Some(format!("Only software adapter '{}' found", info.name)),
                    };
                }
                if let Err(e) = check_limits(&adapter.limits()) {
                    return GpuDeviceInfo {
                        available: false,
                        name: info.name,
                        backend: format!("{:?}", info.backend),
                        error: Some(e),
                    };
                }
                GpuDeviceInfo {
                    available: true,
                    name: info.name,
                    backend: format!("{:?}", info.backend),
                    error: None,
                }
            })
            .clone()
    }

    pub(super) fn get_context() -> Result<&'static GpuContext, String> {
        let ctx = GPU_CONTEXT
            .get_or_init(|| catch_gpu_loss(init_context))
            .as_ref()
            .map_err(Clone::clone)?;
        if ctx.is_lost() {
            return Err(GPU_LOST.to_string());
        }
        Ok(ctx)
    }

    pub(super) fn lose_device() -> bool {
        match GPU_CONTEXT.get() {
            Some(Ok(ctx)) => {
                ctx.device.destroy();
                // After a driver crash wgpu reports the loss at once, after `destroy` only later.
                ctx.lost.store(true, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }

    /// Storage buffers of the largest shader, `develop_and_mask.wgsl`. WebGPU promises only 8.
    const STORAGE_BUFFERS: u32 = 10;

    fn check_limits(limits: &wgpu::Limits) -> Result<(), String> {
        let found = limits.max_storage_buffers_per_shader_stage;
        if found < STORAGE_BUFFERS {
            return Err(format!("this GPU allows {found} storage buffers, {STORAGE_BUFFERS} are needed"));
        }
        Ok(())
    }

    #[test]
    fn a_gpu_with_too_few_storage_buffers_is_refused() {
        let used = |shader: &str| shader.matches("var<storage").count() as u32;
        let most = [
            include_str!("shaders/box_blur.wgsl"),
            include_str!("shaders/combine_u16.wgsl"),
            include_str!("shaders/develop_and_mask.wgsl"),
            include_str!("shaders/luma_sqrt.wgsl"),
            include_str!("shaders/warp_and_stack.wgsl"),
        ]
        .map(used)
        .into_iter()
        .max();
        assert_eq!(most, Some(STORAGE_BUFFERS));
        let limits = |n| wgpu::Limits { max_storage_buffers_per_shader_stage: n, ..Default::default() };
        assert!(check_limits(&limits(STORAGE_BUFFERS)).is_ok());
        assert!(check_limits(&limits(8)).unwrap_err().contains('8'));
    }

    fn init_context() -> Result<GpuContext, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| "No hardware GPU adapter found".to_string())?;

        let adapter_info = adapter.get_info();
        if adapter_info.device_type == wgpu::DeviceType::Cpu {
            return Err(format!(
                "Only software adapter '{}' found",
                adapter_info.name
            ));
        }

        // Request adapter's own limits so 24-60 MP buffers exceed the 128 MB wgpu default limit.
        let limits = adapter.limits();
        check_limits(&limits)?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("tlstack-gpu-compute"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| format!("Failed creating GPU device: {e}"))?;

        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::SeqCst));
        // Without these scopes wgpu panics on a shader or pipeline that the driver refuses.
        device.push_error_scope(wgpu::ErrorFilter::Internal);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let luma_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("luma_sqrt.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/luma_sqrt.wgsl").into()),
        });
        let blur_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("box_blur.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/box_blur.wgsl").into()),
        });
        let dev_mask_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("develop_and_mask.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/develop_and_mask.wgsl").into()),
        });
        let stack_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("warp_and_stack.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/warp_and_stack.wgsl").into()),
        });

        let luma_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("luma_sqrt"),
            layout: None,
            module: &luma_mod,
            entry_point: Some("extract_luma_sqrt"),
            compilation_options: Default::default(),
            cache: None,
        });
        let blur_h_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("blur_h"),
            layout: None,
            module: &blur_mod,
            entry_point: Some("blur_h"),
            compilation_options: Default::default(),
            cache: None,
        });
        let blur_v_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("blur_v"),
            layout: None,
            module: &blur_mod,
            entry_point: Some("blur_v"),
            compilation_options: Default::default(),
            cache: None,
        });
        let dev_mask_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("develop_and_mask"),
            layout: None,
            module: &dev_mask_mod,
            entry_point: Some("develop_and_mask_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let stack_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("warp_and_stack"),
            layout: None,
            module: &stack_mod,
            entry_point: Some("warp_and_stack_main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let oom_err = pollster::block_on(device.pop_error_scope());
        let val_err = pollster::block_on(device.pop_error_scope());
        let internal_err = pollster::block_on(device.pop_error_scope());
        if let Some(e) = oom_err.or(val_err).or(internal_err) {
            return Err(format!("GPU pipeline error: {e}"));
        }

        let backend = format!("{:?}", adapter_info.backend);
        let info = GpuDeviceInfo {
            available: true,
            name: adapter_info.name,
            backend,
            error: None,
        };
        Ok(GpuContext {
            info,
            device,
            queue,
            luma_pipeline,
            blur_h_pipeline,
            blur_v_pipeline,
            dev_mask_pipeline,
            stack_pipeline,
            combine_pipelines: Mutex::new(HashMap::new()),
            lock: Mutex::new(()),
            lost,
        })
    }

    fn pack_u16_slice(src: &[u16]) -> Cow<'_, [u8]> {
        if src.is_empty() {
            return Cow::Owned(vec![0u8; 4]);
        }
        let raw: &[u8] = bytemuck::cast_slice(src);
        if raw.len().is_multiple_of(4) {
            Cow::Borrowed(raw)
        } else {
            let mut padded = Vec::with_capacity(raw.len() + 2);
            padded.extend_from_slice(raw);
            padded.extend_from_slice(&[0u8, 0u8]);
            Cow::Owned(padded)
        }
    }

    fn pack_u8_slice_aligned4(src: &[u8]) -> Cow<'_, [u8]> {
        if src.is_empty() {
            return Cow::Owned(vec![0u8; 4]);
        }
        let rem = src.len() % 4;
        if rem == 0 {
            Cow::Borrowed(src)
        } else {
            let mut padded = Vec::with_capacity(src.len() + (4 - rem));
            padded.extend_from_slice(src);
            padded.resize(src.len() + (4 - rem), 0);
            Cow::Owned(padded)
        }
    }

    fn submit_and_readback_into(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut enc: wgpu::CommandEncoder,
        src_buf: &wgpu::Buffer,
        byte_len: u64,
        dst_u16: &mut [u16],
    ) -> Result<(), String> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tlstack-readback"),
            size: byte_len,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(src_buf, 0, &staging, 0, byte_len);
        queue.submit(Some(enc.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| format!("GPU readback channel error: {e}"))?
            .map_err(|e| format!("GPU readback map error: {e}"))?;
        let mapped = slice.get_mapped_range();
        let copy_bytes = dst_u16.len() * 2;
        bytemuck::cast_slice_mut::<u16, u8>(dst_u16).copy_from_slice(&mapped[..copy_bytes]);
        drop(mapped);
        staging.unmap();
        Ok(())
    }

    fn create_dummy_u32(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(&[0u32]),
            usage: wgpu::BufferUsages::STORAGE,
        })
    }

    fn create_dummy_f32(device: &wgpu::Device, label: &str) -> wgpu::Buffer {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(&[0.0f32]),
            usage: wgpu::BufferUsages::STORAGE,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_box_blur3(
        ctx: &GpuContext,
        enc: &mut wgpu::CommandEncoder,
        src: &wgpu::Buffer,
        dst: &wgpu::Buffer,
        tmp: &wgpu::Buffer,
        width: u32,
        height: u32,
        radius: u32,
    ) {
        let bp = BlurParams {
            width,
            height,
            radius,
            _pad: 0,
        };
        let ubuf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("blur-params"),
                contents: bytemuck::bytes_of(&bp),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let h_layout = ctx.blur_h_pipeline.get_bind_group_layout(0);
        let v_layout = ctx.blur_v_pipeline.get_bind_group_layout(0);

        // Pass 1: src -> tmp (H), tmp -> dst (V)
        // Pass 2: dst -> tmp (H), tmp -> dst (V)
        // Pass 3: dst -> tmp (H), tmp -> dst (V)
        for pass in 0..3 {
            let h_in = if pass == 0 { src } else { dst };
            let bg_h = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("blur-h-bg"),
                layout: &h_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: h_in.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: tmp.as_entire_binding(),
                    },
                ],
            });
            let bg_v = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("blur-v-bg"),
                layout: &v_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: tmp.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: dst.as_entire_binding(),
                    },
                ],
            });
            {
                let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("blur-h"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&ctx.blur_h_pipeline);
                cpass.set_bind_group(0, &bg_h, &[]);
                cpass.dispatch_workgroups(height.div_ceil(64), 1, 1);
            }
            {
                let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("blur-v"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&ctx.blur_v_pipeline);
                cpass.set_bind_group(0, &bg_v, &[]);
                cpass.dispatch_workgroups(width.div_ceil(64), 1, 1);
            }
        }
    }

    pub(super) fn run_develop_and_masks_gpu(
        img: &mut LinearImage,
        develop: &DevelopConfig,
        masks: Option<(&MaskStack, &MaskPlanes, Orientation)>,
    ) -> Result<String, String> {
        let ctx = get_context()?;
        let _guard = ctx
            .lock
            .lock()
            .map_err(|_| GPU_LOST.to_string())?;

        ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
        ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);

        let result = run_develop_and_masks_inner(ctx, img, develop, masks);

        let oom_err = pollster::block_on(ctx.device.pop_error_scope());
        let val_err = pollster::block_on(ctx.device.pop_error_scope());
        if let Some(e) = oom_err {
            return Err(format!("GPU out of memory: {e}"));
        }
        if let Some(e) = val_err {
            return Err(format!("GPU validation error: {e}"));
        }
        // Commit only after both error scopes came back clean: on any error `img` stays
        // untouched, so the CPU fallback develops the original pixels.
        if let Some(out_data) = result? {
            img.data = out_data;
        }
        Ok(format!("GPU ({} / {})", ctx.info.name, ctx.info.backend))
    }

    /// Returns the developed pixels (`None` for an empty image) without touching `img`.
    fn run_develop_and_masks_inner(
        ctx: &GpuContext,
        img: &LinearImage,
        develop: &DevelopConfig,
        masks: Option<(&MaskStack, &MaskPlanes, Orientation)>,
    ) -> Result<Option<Vec<u16>>, String> {
        let (w, h) = (img.width, img.height);
        if w == 0 || h == 0 {
            return Ok(None);
        }

        let dev_enabled = develop.is_active();
        let needs = if dev_enabled {
            DetailNeeds::of(develop)
        } else {
            DetailNeeds {
                deblur: false,
                texture: false,
                clarity: false,
            }
        };
        let has_detail = needs.deblur || needs.texture || needs.clarity;

        let radius_px = |ref_px: f32| -> u32 {
            ScaledRadius::from_px_at_ref(ref_px, ScaledRadius::DEFAULT_REF_DIM)
                .px_for(w, h)
                .round()
                .max(1.0) as u32
        };
        let r_fine = radius_px(1.0);
        let r_texture = radius_px(3.0);
        let r_clarity = radius_px(28.0);
        let max_r = if needs.clarity {
            r_clarity
        } else if needs.texture {
            r_texture
        } else if needs.deblur {
            r_fine
        } else {
            0
        };
        // 3-pass box blur support is 3 * r pixels on each side.
        let halo = if has_detail { 3 * max_r } else { 0 };

        // Build global develop LUT once (3 * 65536 u16 = 384 KB)
        let dev_luts_opt = if dev_enabled { build_luts(develop) } else { None };
        let dev_lut_buf = if let Some(ref luts) = dev_luts_opt {
            let mut flat = Vec::with_capacity(3 * 65536);
            flat.extend_from_slice(&luts[0]);
            flat.extend_from_slice(&luts[1]);
            flat.extend_from_slice(&luts[2]);
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dev-luts"),
                    contents: bytemuck::cast_slice(&flat),
                    usage: wgpu::BufferUsages::STORAGE,
                })
        } else {
            create_dummy_u32(&ctx.device, "dev-luts-dummy")
        };

        // Pack all active mask layers once for the entire image (Group 1)
        let mut gpu_layers: Vec<MaskLayerGpu> = Vec::new();
        let mut layer_luts_u16: Vec<u16> = Vec::new();
        let mut layer_rasters_u8: Vec<u8> = Vec::new();
        let mut orient = Orientation::IDENTITY;

        if let Some((stack, planes, o)) = masks {
            orient = o;
            if stack.is_active() && planes.layer_planes().len() == stack.layers.len() {
                for (layer, plane_opt) in stack.layers.iter().zip(planes.layer_planes()) {
                    if !layer.is_active() {
                        continue;
                    }
                    let Some(plane) = plane_opt else {
                        continue;
                    };
                    let (has_lut, lut_offset_u16) =
                        if let Some(luts) = build_luts(&layer.adjust.as_develop()) {
                            let off = layer_luts_u16.len() as u32;
                            layer_luts_u16.extend_from_slice(&luts[0]);
                            layer_luts_u16.extend_from_slice(&luts[1]);
                            layer_luts_u16.extend_from_slice(&luts[2]);
                            (1u32, off)
                        } else {
                            (0u32, 0u32)
                        };
                    let sat = (1.0 + layer.adjust.saturation.clamp(-100.0, 100.0) / 100.0).max(0.0);
                    let opacity = layer.opacity.clamp(0.0, 1.0);
                    match plane {
                        Plane::Radial {
                            mask,
                            inner,
                            cos,
                            sin,
                            sx,
                            sy,
                            invert,
                        } => {
                            gpu_layers.push(MaskLayerGpu {
                                kind: 0,
                                has_lut,
                                lut_offset_u16,
                                raster_offset: 0,
                                raster_w: 1,
                                raster_h: 1,
                                invert: u32::from(*invert),
                                _pad: 0,
                                opacity,
                                saturation: sat,
                                cx: mask.cx,
                                cy: mask.cy,
                                rx: mask.rx,
                                ry: mask.ry,
                                inner: *inner,
                                cos_a: *cos,
                                sin_a: *sin,
                                sx: *sx,
                                sy: *sy,
                                _pad2: 0.0,
                            });
                        }
                        Plane::Raster { w: rw, h: rh, data } => {
                            let off = layer_rasters_u8.len() as u32;
                            layer_rasters_u8.extend_from_slice(data);
                            gpu_layers.push(MaskLayerGpu {
                                kind: 1,
                                has_lut,
                                lut_offset_u16,
                                raster_offset: off,
                                raster_w: *rw as u32,
                                raster_h: *rh as u32,
                                invert: 0,
                                _pad: 0,
                                opacity,
                                saturation: sat,
                                cx: 0.0,
                                cy: 0.0,
                                rx: 1.0,
                                ry: 1.0,
                                inner: 0.0,
                                cos_a: 1.0,
                                sin_a: 0.0,
                                sx: 1.0,
                                sy: 1.0,
                                _pad2: 0.0,
                            });
                        }
                    }
                }
            }
        }

        let layers_buf = if gpu_layers.is_empty() {
            let dummy = MaskLayerGpu::zeroed();
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mask-layers-dummy"),
                    contents: bytemuck::bytes_of(&dummy),
                    usage: wgpu::BufferUsages::STORAGE,
                })
        } else {
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("mask-layers"),
                    contents: bytemuck::cast_slice(&gpu_layers),
                    usage: wgpu::BufferUsages::STORAGE,
                })
        };
        let layer_luts_buf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("layer-luts"),
                contents: &pack_u16_slice(&layer_luts_u16),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let layer_rasters_buf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("layer-rasters"),
                contents: &pack_u8_slice_aligned4(&layer_rasters_u8),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let bg1_layout = ctx.dev_mask_pipeline.get_bind_group_layout(1);
        let bg1 = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dev-mask-bg1"),
            layout: &bg1_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: layers_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: layer_luts_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: layer_rasters_buf.as_entire_binding(),
                },
            ],
        });

        let mut flags = 0u32;
        if has_detail {
            flags |= 1;
        }
        if needs.deblur {
            flags |= 2;
        }
        if needs.texture {
            flags |= 4;
        }
        if needs.clarity {
            flags |= 8;
        }
        if dev_luts_opt.is_some() {
            flags |= 16;
        }
        if dev_enabled && develop.has_colour_ops() {
            flags |= 32;
        }
        let orient_flips = (u32::from(orient.flip_h)) | (u32::from(orient.flip_v) << 1);

        let dummy_f32 = create_dummy_f32(&ctx.device, "plane-dummy");
        let bg0_layout = ctx.dev_mask_pipeline.get_bind_group_layout(0);
        let luma_layout = ctx.luma_pipeline.get_bind_group_layout(0);

        let row_samples = (w as usize) * 3;
        // Take a snapshot of source strips or write into a fresh output vec so halo rows
        // always see unmodified input pixels.
        let mut out_data = vec![0u16; img.data.len()];

        let mut y0 = 0u32;
        while y0 < h {
            let strip_h = DEV_STRIP_H.min(h - y0);
            let y1 = y0 + strip_h;
            let strip_u16_start = (y0 as usize) * row_samples;
            let strip_u16_end = (y1 as usize) * row_samples;
            let out_byte_len = (((strip_u16_end - strip_u16_start) * 2).div_ceil(4) * 4) as u64;

            // Upload source rows ONCE (including DetailBase halo when needed); `develop_and_mask.wgsl`
            // indexes `src_packed` with `y_local + p.halo_top` so no duplicate strip upload occurs.
            let yin0 = if has_detail { y0.saturating_sub(halo) } else { y0 };
            let yin1 = if has_detail { (y1 + halo).min(h) } else { y1 };
            let halo_top = y0 - yin0;
            let in_h = yin1 - yin0;
            let src_slice =
                &img.data[(yin0 as usize) * row_samples..(yin1 as usize) * row_samples];
            let src_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dev-src-strip"),
                    contents: &pack_u16_slice(src_slice),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            let dst_strip_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dev-dst-strip"),
                size: out_byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });

            let mut enc = ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("dev-mask-strip-enc"),
                });

            let luma_buf;
            let fine_buf;
            let texture_buf;
            let clarity_buf;

            if has_detail {
                let plane_bytes = (w as u64) * (in_h as u64) * 4;
                luma_buf = Some(ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("detail-luma"),
                    size: plane_bytes,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                }));
                let tmp_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("detail-tmp"),
                    size: plane_bytes,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                });

                let lp = LumaParams {
                    width: w,
                    height: in_h,
                    _pad0: 0,
                    _pad1: 0,
                };
                let lp_buf = ctx
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("luma-params"),
                        contents: bytemuck::bytes_of(&lp),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
                let luma_bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("luma-bg"),
                    layout: &luma_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: lp_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: src_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: luma_buf.as_ref().unwrap().as_entire_binding(),
                        },
                    ],
                });
                {
                    let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("extract-luma"),
                        timestamp_writes: None,
                    });
                    cpass.set_pipeline(&ctx.luma_pipeline);
                    cpass.set_bind_group(0, &luma_bg, &[]);
                    cpass.dispatch_workgroups((w * in_h).div_ceil(256), 1, 1);
                }

                fine_buf = if needs.deblur {
                    let b = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("detail-fine"),
                        size: plane_bytes,
                        usage: wgpu::BufferUsages::STORAGE,
                        mapped_at_creation: false,
                    });
                    encode_box_blur3(
                        ctx,
                        &mut enc,
                        luma_buf.as_ref().unwrap(),
                        &b,
                        &tmp_buf,
                        w,
                        in_h,
                        r_fine,
                    );
                    Some(b)
                } else {
                    None
                };
                texture_buf = if needs.texture {
                    let b = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("detail-texture"),
                        size: plane_bytes,
                        usage: wgpu::BufferUsages::STORAGE,
                        mapped_at_creation: false,
                    });
                    encode_box_blur3(
                        ctx,
                        &mut enc,
                        luma_buf.as_ref().unwrap(),
                        &b,
                        &tmp_buf,
                        w,
                        in_h,
                        r_texture,
                    );
                    Some(b)
                } else {
                    None
                };
                clarity_buf = if needs.clarity {
                    let b = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("detail-clarity"),
                        size: plane_bytes,
                        usage: wgpu::BufferUsages::STORAGE,
                        mapped_at_creation: false,
                    });
                    encode_box_blur3(
                        ctx,
                        &mut enc,
                        luma_buf.as_ref().unwrap(),
                        &b,
                        &tmp_buf,
                        w,
                        in_h,
                        r_clarity,
                    );
                    Some(b)
                } else {
                    None
                };
            } else {
                luma_buf = None;
                fine_buf = None;
                texture_buf = None;
                clarity_buf = None;
            }

            let params = DevMaskParams {
                width: w,
                strip_height: strip_h,
                full_height: h,
                y_offset: y0,
                halo_top,
                flags,
                orient_rot: u32::from(orient.rotation_quarter_turns & 3),
                orient_flips,
                texture_gain: develop.texture / 100.0 * 1.2,
                clarity_gain: develop.clarity / 100.0 * 0.8,
                deblur_gain: (develop.deblur / 100.0).clamp(0.0, 1.0) * 1.5,
                saturation: (1.0 + develop.saturation / 100.0).max(0.0),
                vibrance: develop.vibrance / 100.0,
                layer_count: gpu_layers.len() as u32,
                _pad0: 0,
                _pad1: 0,
            };
            let params_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("dev-mask-params"),
                    contents: bytemuck::bytes_of(&params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let bg0 = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dev-mask-bg0"),
                layout: &bg0_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: src_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: dst_strip_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: dev_lut_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: luma_buf.as_ref().unwrap_or(&dummy_f32).as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: fine_buf.as_ref().unwrap_or(&dummy_f32).as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: texture_buf
                            .as_ref()
                            .unwrap_or(&dummy_f32)
                            .as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: clarity_buf
                            .as_ref()
                            .unwrap_or(&dummy_f32)
                            .as_entire_binding(),
                    },
                ],
            });

            let pairs = (w * strip_h).div_ceil(2);
            {
                let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("develop-and-mask"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&ctx.dev_mask_pipeline);
                cpass.set_bind_group(0, &bg0, &[]);
                cpass.set_bind_group(1, &bg1, &[]);
                cpass.dispatch_workgroups(pairs.div_ceil(256), 1, 1);
            }
            let dst_u16 = &mut out_data[strip_u16_start..strip_u16_end];
            submit_and_readback_into(
                &ctx.device,
                &ctx.queue,
                enc,
                &dst_strip_buf,
                out_byte_len,
                dst_u16,
            )?;

            y0 = y1;
        }

        Ok(Some(out_data))
    }

    /// Pipeline whose sample array holds `frames` frames, rounded up to a power of two.
    fn combine_pipeline(ctx: &GpuContext, frames: usize) -> Result<wgpu::ComputePipeline, String> {
        let size = frames.next_power_of_two().max(64);
        let mut pipelines = ctx
            .combine_pipelines
            .lock()
            .map_err(|_| GPU_LOST.to_string())?;
        if let Some(found) = pipelines.get(&size) {
            return Ok(found.clone());
        }
        let source = format!(
            "const MAX_FRAMES: u32 = {size}u;\n{}",
            include_str!("shaders/combine_u16.wgsl")
        );
        ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
        ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let module = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("combine_u16.wgsl"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = ctx
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("combine_u16"),
                layout: None,
                module: &module,
                entry_point: Some("combine_main"),
                compilation_options: Default::default(),
                cache: None,
            });
        let oom_err = pollster::block_on(ctx.device.pop_error_scope());
        let val_err = pollster::block_on(ctx.device.pop_error_scope());
        if let Some(e) = oom_err.or(val_err) {
            return Err(format!("GPU pipeline error: {e}"));
        }
        pipelines.insert(size, pipeline.clone());
        Ok(pipeline)
    }

    /// Same contract as [`BandCombiner::combine`]; `out` is only valid after `Ok`.
    pub(super) fn run_combine_gpu(
        samples: &[u16],
        frames: usize,
        rule: &CombineRule,
        out: &mut [u16],
    ) -> Result<String, String> {
        let ctx = get_context()?;
        let _guard = ctx
            .lock
            .lock()
            .map_err(|_| GPU_LOST.to_string())?;
        let pipeline = combine_pipeline(ctx, frames)?;

        ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
        ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let result = run_combine_inner(ctx, &pipeline, samples, frames, rule, out);
        let oom_err = pollster::block_on(ctx.device.pop_error_scope());
        let val_err = pollster::block_on(ctx.device.pop_error_scope());
        if let Some(e) = oom_err {
            return Err(format!("GPU out of memory: {e}"));
        }
        if let Some(e) = val_err {
            return Err(format!("GPU validation error: {e}"));
        }
        result?;
        Ok(format!("GPU ({} / {})", ctx.info.name, ctx.info.backend))
    }

    fn run_combine_inner(
        ctx: &GpuContext,
        pipeline: &wgpu::ComputePipeline,
        samples: &[u16],
        frames: usize,
        rule: &CombineRule,
        out: &mut [u16],
    ) -> Result<(), String> {
        const GROUP: u32 = 64;
        /// Workgroups per dispatch row, below the limit of 65,535 per dimension.
        const ROW_GROUPS: u32 = 32_768;
        let uniforms = CombineUniforms {
            frames: frames as u32,
            len: out.len() as u32,
            mode: match rule.mode {
                StackMode::Mean => 0,
                StackMode::Median => 1,
                StackMode::KappaSigma { .. } => 2,
            },
            bright_guard_n2: u32::from(rule.bright_guard_n2),
            factor: rule.factor,
            min_limit: rule.min_limit,
            row_invocations: ROW_GROUPS * GROUP,
            _pad: 0,
        };
        let words = (out.len() as u32).div_ceil(2);
        let out_bytes = words as u64 * 4;
        let uniform_buf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("combine-uniforms"),
                contents: bytemuck::bytes_of(&uniforms),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let samples_buf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("combine-samples"),
                contents: &pack_u16_slice(samples),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let out_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("combine-out"),
            size: out_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("combine-bg"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: samples_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });
        let mut enc = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("combine-enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("combine"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let groups = words.div_ceil(GROUP);
            pass.dispatch_workgroups(groups.min(ROW_GROUPS), groups.div_ceil(ROW_GROUPS), 1);
        }
        submit_and_readback_into(&ctx.device, &ctx.queue, enc, &out_buf, out_bytes, out)
    }

    pub(super) fn run_stack_window_gpu(
        frames: &[&LinearImage],
        transforms: &[StarTransform],
        ref_idx: usize,
        sky_mask: Option<&SkyMask>,
        params: &StackParams,
    ) -> Result<(LinearImage, String), String> {
        let ctx = get_context()?;
        let _guard = ctx
            .lock
            .lock()
            .map_err(|_| GPU_LOST.to_string())?;

        ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
        ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);

        let result = run_stack_window_inner(ctx, frames, transforms, ref_idx, sky_mask, params);

        let oom_err = pollster::block_on(ctx.device.pop_error_scope());
        let val_err = pollster::block_on(ctx.device.pop_error_scope());
        if let Some(e) = oom_err {
            return Err(format!("GPU out of memory: {e}"));
        }
        if let Some(e) = val_err {
            return Err(format!("GPU validation error: {e}"));
        }
        let img = result?;
        Ok((img, format!("GPU ({} / {})", ctx.info.name, ctx.info.backend)))
    }

    fn run_stack_window_inner(
        ctx: &GpuContext,
        frames: &[&LinearImage],
        transforms: &[StarTransform],
        ref_idx: usize,
        sky_mask: Option<&SkyMask>,
        params: &StackParams,
    ) -> Result<LinearImage, String> {
        let ref_img = frames[ref_idx];
        let (w, h) = (ref_img.width, ref_img.height);
        let n = frames.len();
        if w == 0 || h == 0 || n == 0 || n > GPU_MAX_STACK_FRAMES {
            return Err("Unsupported frame dimensions or window size for GPU stack".into());
        }

        let effective_mask = match params.ground_mode {
            GroundMode::AllSky => None,
            GroundMode::WindowStack | GroundMode::ReferenceOnly => {
                sky_mask.filter(|m| !m.is_all_sky())
            }
        };

        // Compute per-frame sky normalization offsets on CPU (samples 8192 pts = <0.5 ms)
        let offsets: Vec<[f32; 3]> = if params.normalize_sky_brightness && n > 1 {
            let ref_med = estimate_sky_median_rgb(ref_img, effective_mask);
            frames
                .iter()
                .enumerate()
                .map(|(k, img)| {
                    if k == ref_idx {
                        [0.0, 0.0, 0.0]
                    } else {
                        let m = estimate_sky_median_rgb(img, effective_mask);
                        [ref_med[0] - m[0], ref_med[1] - m[1], ref_med[2] - m[2]]
                    }
                })
                .collect()
        } else {
            vec![[0.0, 0.0, 0.0]; n]
        };

        // Upload SkyMask once as packed u16 (parallel conversion, exact 1/65535 precision)
        let mask_buf = if let Some(m) = effective_mask {
            let u16s: Vec<u16> = m
                .alpha
                .par_iter()
                .map(|&a| (a.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16)
                .collect();
            ctx.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("stack-mask-u16"),
                    contents: &pack_u16_slice(&u16s),
                    usage: wgpu::BufferUsages::STORAGE,
                })
        } else {
            create_dummy_u32(&ctx.device, "stack-mask-dummy")
        };

        // Upload all LocalMeshes once (tiny: ~1.5 KB per frame)
        let mut meshes_flat: Vec<[f32; 2]> = Vec::new();
        let mut mesh_meta: Vec<(u32, u32, u32, f32, f32)> = Vec::with_capacity(n);
        for tf in transforms {
            if let Some(m) = &tf.local_mesh {
                let off = meshes_flat.len() as u32;
                for &(dx, dy) in &m.offsets {
                    meshes_flat.push([dx, dy]);
                }
                mesh_meta.push((m.cols as u32, m.rows as u32, off, m.width, m.height));
            } else {
                mesh_meta.push((0, 0, 0, 1.0, 1.0));
            }
        }
        if meshes_flat.is_empty() {
            meshes_flat.push([0.0, 0.0]);
        }
        let meshes_buf = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("stack-meshes"),
                contents: bytemuck::cast_slice(&meshes_flat),
                usage: wgpu::BufferUsages::STORAGE,
            });

        // Precompute centered homographies in f64 for high f32 shader precision
        let cx = (w as f64) * 0.5;
        let cy = (h as f64) * 0.5;
        let centered_h: Vec<[[f32; 4]; 3]> = transforms
            .iter()
            .map(|tf| {
                let m = &tf.homography;
                // H * [x_c + cx, y_c + cy, 1]^T
                let row = |r: usize| -> [f32; 4] {
                    let a = m[(r, 0)];
                    let b = m[(r, 1)];
                    let c = m[(r, 0)] * cx + m[(r, 1)] * cy + m[(r, 2)];
                    [a as f32, b as f32, c as f32, 0.0]
                };
                [row(0), row(1), row(2)]
            })
            .collect();

        let (stack_mode_u32, kappa) = match params.mode {
            StackMode::Mean => (0u32, 2.5f32),
            StackMode::Median => (1u32, 2.5f32),
            StackMode::KappaSigma { kappa } => (2u32, kappa),
        };
        let ground_mode_u32 = match params.ground_mode {
            GroundMode::WindowStack => 0u32,
            GroundMode::ReferenceOnly => 1u32,
            GroundMode::AllSky => 2u32,
        };

        let bg_layout = ctx.stack_pipeline.get_bind_group_layout(0);
        let row_samples = (w as usize) * 3;
        let mut out = LinearImage::new_zeroed(w, h);

        // Choose strip height dynamically to keep per-strip packed input under ~112 MB
        // and strictly within the adapter's storage/buffer size limits, even when
        // rotation or LocalMesh offsets expand the required source row span.
        let limits = ctx.device.limits();
        let max_buf_bytes = (limits.max_storage_buffer_binding_size as u64)
            .min(limits.max_buffer_size)
            .min((u32::MAX as u64) * 2);
        let budget = STACK_STRIP_TARGET_BYTES.min(max_buf_bytes.saturating_mul(3) / 4);
        let bytes_per_row_all = ((w as u64) * 6 * (n as u64)).max(1);
        let strip_step = ((budget / bytes_per_row_all) as u32).clamp(1, STACK_STRIP_H_MAX);
        let mut frames_u16: Vec<u16> = Vec::new();

        let mut y0 = 0u32;
        while y0 < h {
            let mut strip_h = strip_step.min(h - y0);
            let (y1, descs, slice_ranges, packed_u16_total) = loop {
                let y1 = y0 + strip_h;
                let mut descs: Vec<FrameDesc> = Vec::with_capacity(n);
                let mut packed_u16_total = 0u64;
                let mut slice_ranges: Vec<(u32, u32)> = Vec::with_capacity(n);

                for (k, tf) in transforms.iter().enumerate() {
                    let mut sy_min = y0 as f32;
                    let mut sy_max = (y1 - 1) as f32;
                    // Bound the source y extent as homography part + local-mesh part. A homography
                    // is linear-fractional, so over the strip rectangle its y reaches its extremes
                    // at the corners (sampling a few edge points as well is cheap insurance). The
                    // bilinear mesh offset always lies within its node range, so adding the node
                    // [min dy, max dy] covers peaks that fall between any sampled x positions.
                    let xs = [0.0f32, w as f32 * 0.25, w as f32 * 0.5, w as f32 * 0.75, (w - 1) as f32];
                    let ys = [y0 as f32, (y0 + strip_h / 2) as f32, (y1 - 1) as f32];
                    let (mesh_dy_min, mesh_dy_max) = tf.local_mesh.as_ref().map_or((0.0f32, 0.0f32), |m| {
                        m.offsets.iter().fold((0.0f32, 0.0f32), |(lo, hi), &(_, dy)| {
                            if dy.is_finite() {
                                (lo.min(dy), hi.max(dy))
                            } else {
                                (lo, hi)
                            }
                        })
                    });
                    let hm = &tf.homography;
                    for &yy in &ys {
                        for &xx in &xs {
                            let (xd, yd) = (xx as f64, yy as f64);
                            let vy = hm[(1, 0)] * xd + hm[(1, 1)] * yd + hm[(1, 2)];
                            let vz = hm[(2, 0)] * xd + hm[(2, 1)] * yd + hm[(2, 2)];
                            let sy = if vz.abs() > 1e-12 { (vy / vz) as f32 } else { f32::NAN };
                            if sy.is_finite() {
                                sy_min = sy_min.min(sy + mesh_dy_min);
                                sy_max = sy_max.max(sy + mesh_dy_max);
                            }
                        }
                    }
                    // Include generous margin (+6 px) for Catmull-Rom 4x4 taps & local mesh curvature
                    let src_y0 = (sy_min.floor() as i32 - 6).clamp(0, (h - 1) as i32) as u32;
                    let src_y1 = ((sy_max.ceil() as i32 + 7).clamp(src_y0 as i32 + 1, h as i32)) as u32;
                    // Ensure reference/ground rows are also covered when ground stacking is needed
                    let (src_y0, src_y1) = if effective_mask.is_some() {
                        (src_y0.min(y0), src_y1.max(y1))
                    } else {
                        (src_y0, src_y1)
                    };
                    let src_rows = src_y1 - src_y0;
                    slice_ranges.push((src_y0, src_y1));

                    let (mc, mr, moff, mw, mh) = mesh_meta[k];
                    descs.push(FrameDesc {
                        h0: centered_h[k][0],
                        h1: centered_h[k][1],
                        h2: centered_h[k][2],
                        offset_rgb: [offsets[k][0], offsets[k][1], offsets[k][2], 0.0],
                        data_offset_u16: packed_u16_total.min(u32::MAX as u64) as u32,
                        src_y0,
                        src_rows,
                        mesh_cols: mc,
                        mesh_rows: mr,
                        mesh_offset: moff,
                        mesh_w: mw,
                        mesh_h: mh,
                    });
                    packed_u16_total = packed_u16_total
                        .saturating_add((src_rows as u64).saturating_mul(row_samples as u64));
                }

                let packed_bytes = packed_u16_total.saturating_mul(2).div_ceil(4).saturating_mul(4);
                let out_bytes = (strip_h as u64)
                    .saturating_mul(row_samples as u64)
                    .saturating_mul(2)
                    .div_ceil(4)
                    .saturating_mul(4);
                if packed_u16_total <= u32::MAX as u64
                    && packed_bytes <= max_buf_bytes
                    && out_bytes <= max_buf_bytes
                {
                    break (y1, descs, slice_ranges, packed_u16_total as usize);
                }
                if strip_h <= 1 {
                    return Err(format!(
                        "Stack strip buffer ({packed_bytes} B) exceeds GPU limit ({max_buf_bytes} B)"
                    ));
                }
                strip_h = (strip_h / 2).max(1);
            };

            // Pack all `N` frame row slices contiguously into one reusable strip buffer
            frames_u16.clear();
            frames_u16.reserve(packed_u16_total);
            for (k, &(sy0, sy1)) in slice_ranges.iter().enumerate() {
                let start = (sy0 as usize) * row_samples;
                let end = (sy1 as usize) * row_samples;
                frames_u16.extend_from_slice(&frames[k].data[start..end]);
            }

            let uniforms = StackUniforms {
                width: w,
                height: h,
                y_offset: y0,
                strip_height: strip_h,
                num_frames: n as u32,
                ref_idx: ref_idx as u32,
                stack_mode: stack_mode_u32,
                ground_mode: ground_mode_u32,
                bright_guard_n2: u32::from(params.bright_outlier_guard_n2),
                has_mask: u32::from(effective_mask.is_some()),
                kappa,
                cx: cx as f32,
                cy: cy as f32,
                _pad0: 0,
                _pad1: 0,
                _pad2: 0,
            };

            let u_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("stack-uniforms"),
                    contents: bytemuck::bytes_of(&uniforms),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let descs_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("stack-frame-descs"),
                    contents: bytemuck::cast_slice(&descs),
                    usage: wgpu::BufferUsages::STORAGE,
                });
            let frames_buf = ctx
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("stack-frames-packed"),
                    contents: &pack_u16_slice(&frames_u16),
                    usage: wgpu::BufferUsages::STORAGE,
                });

            let strip_u16_len = (strip_h as usize) * row_samples;
            let out_byte_len = ((strip_u16_len * 2).div_ceil(4) * 4) as u64;
            let out_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("stack-out-strip"),
                size: out_byte_len,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });

            let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("stack-bg"),
                layout: &bg_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: u_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: descs_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: frames_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: meshes_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: mask_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: out_buf.as_entire_binding(),
                    },
                ],
            });

            let mut enc = ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("stack-strip-enc"),
                });
            let pairs = (w * strip_h).div_ceil(2);
            {
                let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("warp-and-stack"),
                    timestamp_writes: None,
                });
                cpass.set_pipeline(&ctx.stack_pipeline);
                cpass.set_bind_group(0, &bg, &[]);
                cpass.dispatch_workgroups(pairs.div_ceil(256), 1, 1);
            }
            let dst_start = (y0 as usize) * row_samples;
            let dst_end = (y1 as usize) * row_samples;
            submit_and_readback_into(
                &ctx.device,
                &ctx.queue,
                enc,
                &out_buf,
                out_byte_len,
                &mut out.data[dst_start..dst_end],
            )?;

            y0 = y1;
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::LocalMesh;
    use crate::develop::{CurvePoints, ToneCurves};
    use crate::masks::{LocalAdjust, MaskLayer, MaskShape, RadialMask};
    use crate::stack::{GroundMode, StackMode};
    use nalgebra::Matrix3;

    fn sample_image(w: u32, h: u32, seed_offset: u32) -> LinearImage {
        let mut img = LinearImage::new_zeroed(w, h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let ripple = 0.03 * (((x + seed_offset) as f32 * 0.4).sin() * (y as f32 * 0.35).cos());
                let r = (0.08 + 0.55 * fx + ripple).clamp(0.0, 1.0);
                let g = (0.06 + 0.45 * fy - ripple * 0.5).clamp(0.0, 1.0);
                let b = (0.10 + 0.50 * (1.0 - fx * 0.6) + ripple * 0.3).clamp(0.0, 1.0);
                img.set_rgb_f32(x, y, [r, g, b]);
            }
        }
        img
    }

    #[test]
    fn forced_gpu_failure_falls_back_to_cpu_with_warning() {
        let orig = sample_image(64, 48, 0);
        let dev = DevelopConfig {
            enabled: true,
            exposure: 0.6,
            contrast: 20.0,
            clarity: 25.0,
            dehaze: 40.0, // must not run twice
            vibrance: 15.0,
            ..Default::default()
        };

        let mut cpu_img = orig.clone();
        apply_develop(&mut cpu_img, &dev, None);

        let (fb_img, info) = with_forced_gpu_failure_for_test(|| {
            let mut fb = orig.clone();
            let info =
                apply_develop_and_masks_with_compute(&mut fb, &dev, None, None, ComputeMode::Gpu);
            (fb, info)
        });

        assert!(!info.used_gpu);
        assert!(info.fallback_warning.is_some());
        assert_eq!(fb_img.data, cpu_img.data);
    }

    /// Prints which adapter the parity tests below ran on, or that they were skipped.
    /// CI runs this with `--nocapture` so the log shows what the GPU tests proved.
    #[test]
    fn gpu_adapter_report() {
        let _guard = lock_gpu_test();
        let info = gpu_device_info();
        if info.available {
            println!("GPU adapter for parity tests: {} ({})", info.name, info.backend);
        } else {
            println!(
                "No GPU adapter: parity tests are skipped ({})",
                info.error.as_deref().unwrap_or("no reason given")
            );
        }
    }

    #[test]
    fn gpu_develop_after_dehaze_matches_cpu() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        let orig = sample_image(321, 213, 0);
        let dehaze_only = DevelopConfig {
            enabled: true,
            dehaze: 45.0,
            ..Default::default()
        };
        let with_detail = DevelopConfig {
            clarity: 30.0,
            texture: 20.0,
            ..dehaze_only.clone()
        };
        for (dev, limit) in [(dehaze_only, 0), (with_detail, 2)] {
            let (mut cpu, mut gpu) = (orig.clone(), orig.clone());
            apply_develop(&mut cpu, &dev, None);
            let info = apply_develop_and_masks_with_compute(&mut gpu, &dev, None, None, ComputeMode::Gpu);
            assert!(info.fallback_warning.is_none());
            let diff = cpu.data.iter().zip(&gpu.data).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(diff <= Some(limit), "{diff:?} > {limit}");
            assert!(cpu.data != orig.data);
        }
    }

    #[test]
    fn gpu_develop_and_masks_match_cpu_within_2_u16() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        let orig = sample_image(321, 213, 0); // Odd dimensions test trailing odd pixel too!
        let dev = DevelopConfig {
            enabled: true,
            temperature: 18.0,
            tint: -9.0,
            exposure: 0.45,
            contrast: 22.0,
            highlights: -15.0,
            shadows: 20.0,
            whites: 10.0,
            blacks: -8.0,
            texture: 25.0,
            clarity: 30.0,
            dehaze: 0.0, // see gpu_develop_after_dehaze_matches_cpu
            deblur: 20.0,
            vibrance: 20.0,
            saturation: 12.0,
            curves: ToneCurves {
                rgb: CurvePoints(vec![[0.0, 0.0], [0.3, 0.24], [0.75, 0.82], [1.0, 1.0]]),
                ..Default::default()
            },
        };
        let sky = SkyMask::from_horizon_line(321, 213, 120.0, 140.0, 8.0);
        let mut stack = MaskStack::default();
        stack.layers.push(MaskLayer {
            name: "Radial".into(),
            enabled: true,
            invert: false,
            opacity: 0.85,
            feather: 45.0,
            shape: MaskShape::Radial(RadialMask {
                cx: 0.45,
                cy: 0.40,
                rx: 0.35,
                ry: 0.25,
                angle_deg: 18.0,
            }),
            adjust: LocalAdjust {
                exposure: 0.35,
                contrast: 15.0,
                temperature: 12.0,
                tint: -4.0,
                saturation: 18.0,
            },
        });
        stack.layers.push(MaskLayer {
            name: "Sky".into(),
            enabled: true,
            invert: false,
            opacity: 0.9,
            feather: 12.0,
            shape: MaskShape::Sky,
            adjust: LocalAdjust {
                exposure: -0.25,
                contrast: 10.0,
                temperature: -14.0,
                tint: 5.0,
                saturation: 10.0,
            },
        });
        let planes = MaskPlanes::build(&stack, 321, 213, Some(&sky));

        let max_d = |a: &[u16], b: &[u16]| a.iter().zip(b).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0);
        // 1. Point ops (WB/Exposure/Tone/Curves) + Colour (Vibrance/Sat) + Masks -> 100% <= 2/65535
        {
            let mut dev_no_detail = dev.clone();
            dev_no_detail.texture = 0.0;
            dev_no_detail.clarity = 0.0;
            dev_no_detail.deblur = 0.0;
            let mut c = orig.clone();
            apply_develop(&mut c, &dev_no_detail, None);
            planes.apply(&mut c, &stack, Orientation::IDENTITY);
            let mut g = orig.clone();
            let info = apply_develop_and_masks_with_compute(
                &mut g,
                &dev_no_detail,
                None,
                Some((&stack, &planes, Orientation::IDENTITY)),
                ComputeMode::Gpu,
            );
            assert!(info.used_gpu);
            let d = max_d(&c.data, &g.data);
            assert!(d <= 2, "Develop(point+colour)+Masks max_diff must be <= 2 (got {d})");
        }
        // 2. DetailBase only (Texture + Clarity + Deblur, 3-pass box blur) -> 100% <= 2/65535
        {
            let dev_detail_only = DevelopConfig {
                enabled: true,
                texture: dev.texture,
                clarity: dev.clarity,
                deblur: dev.deblur,
                ..Default::default()
            };
            let mut c = orig.clone();
            apply_develop(&mut c, &dev_detail_only, None);
            let mut g = orig.clone();
            let info = apply_develop_and_masks_with_compute(
                &mut g,
                &dev_detail_only,
                None,
                None,
                ComputeMode::Gpu,
            );
            assert!(info.used_gpu);
            let d = max_d(&c.data, &g.data);
            assert!(d <= 2, "DetailBase-only max_diff must be <= 2 (got {d})");
        }

        // 3. Multi-strip (height = 1152 > DEV_STRIP_H = 1024) with Clarity halo across y = 1024
        {
            let tall = sample_image(128, 1152, 2);
            let tall_sky = SkyMask::from_horizon_line(128, 1152, 700.0, 740.0, 8.0);
            let tall_planes = MaskPlanes::build(&stack, 128, 1152, Some(&tall_sky));
            let tall_dev = DevelopConfig {
                enabled: true,
                clarity: 25.0,
                texture: 20.0,
                exposure: 0.25,
                saturation: 10.0,
                ..Default::default()
            };
            let mut c = tall.clone();
            apply_develop(&mut c, &tall_dev, None);
            tall_planes.apply(&mut c, &stack, Orientation::IDENTITY);
            let mut g = tall.clone();
            let info = apply_develop_and_masks_with_compute(
                &mut g,
                &tall_dev,
                None,
                Some((&stack, &tall_planes, Orientation::IDENTITY)),
                ComputeMode::Gpu,
            );
            assert!(info.used_gpu);
            let mut sq = 0.0f64;
            let mut w2 = 0usize;
            for (&a, &b) in c.data.iter().zip(g.data.iter()) {
                if a.abs_diff(b) <= 2 {
                    w2 += 1;
                }
                let df = (a as f64 - b as f64) / 65535.0;
                sq += df * df;
            }
            let frac = w2 as f64 / c.data.len() as f64;
            let rmse = (sq / c.data.len() as f64).sqrt();
            assert!(
                frac >= 0.998 && rmse < 1e-4,
                "Multi-strip Develop+Masks parity failed: within_2={:.4}%, rmse={rmse:.6}",
                frac * 100.0
            );
        }

        // 3. Full combined Develop (DetailBase -> steep LUT -> Vibrance/Sat) + 2 Masks
        //    (1-ULP GPU FMA/sqrt before a steep 5x LUT index quantization step can jump 1 index -> <= 8/65535 on <0.2% of pixels)
        let mut cpu_img = orig.clone();
        apply_develop(&mut cpu_img, &dev, None);
        planes.apply(&mut cpu_img, &stack, Orientation::IDENTITY);

        let mut gpu_img = orig.clone();
        let info = apply_develop_and_masks_with_compute(
            &mut gpu_img,
            &dev,
            None,
            Some((&stack, &planes, Orientation::IDENTITY)),
            ComputeMode::Gpu,
        );
        assert!(info.used_gpu, "expected GPU execution, got {info:?}");
        assert!(info.fallback_warning.is_none());

        let mut max_diff = 0u16;
        let mut within_2 = 0usize;
        let mut sum_sq = 0.0f64;
        for (&a, &b) in cpu_img.data.iter().zip(gpu_img.data.iter()) {
            let d = a.abs_diff(b);
            if d <= 2 {
                within_2 += 1;
            }
            if d > max_diff {
                max_diff = d;
            }
            let df = (a as f64 - b as f64) / 65535.0;
            sum_sq += df * df;
        }
        let frac_within_2 = within_2 as f64 / cpu_img.data.len() as f64;
        let rmse = (sum_sq / cpu_img.data.len() as f64).sqrt();
        assert!(
            frac_within_2 >= 0.995 && max_diff <= 8 && rmse < 1e-4,
            "Full Develop+Masks parity failed: within_2={:.4}%, max_diff={max_diff}, rmse={rmse:.6}",
            frac_within_2 * 100.0
        );
    }

    #[test]
    fn gpu_stack_mesh_peak_between_sample_columns_matches_cpu_across_strips() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        // Tall enough for several 512-row strips; a 12-column mesh whose only large offset
        // (+/-30 px in y) sits on node column 1 (x ~ 0.09 w), between the bound sample points.
        let (w, h) = (220u32, 1200u32);
        let frames_owned: Vec<LinearImage> = (0..3).map(|i| sample_image(w, h, i * 7)).collect();
        let frames: Vec<&LinearImage> = frames_owned.iter().collect();
        let (cols, rows) = (12usize, 9usize);
        let mesh_with = |dy: f32| {
            let mut offsets = vec![(0.0f32, 0.0f32); cols * rows];
            for r in 0..rows {
                offsets[r * cols + 1] = (0.0, dy);
            }
            LocalMesh {
                cols,
                rows,
                width: w as f32,
                height: h as f32,
                offsets,
            }
        };
        let tf = |dy: f32| StarTransform {
            homography: Matrix3::new(1.0, 0.0, 0.4, 0.0, 1.0, -0.3, 0.0, 0.0, 1.0),
            local_mesh: Some(mesh_with(dy)),
            inlier_count: 40,
            rms_error_px: 0.4,
            lens: None,
        };
        let tfs = [tf(30.0), StarTransform::identity(), tf(-30.0)];
        let params = StackParams {
            mode: StackMode::Mean,
            ground_mode: GroundMode::AllSky,
            bright_outlier_guard_n2: false,
            normalize_sky_brightness: false,
        };
        let cpu = stack_window(&frames, &tfs, 1, None, &params);
        let (gpu, info) = stack_window_with_compute(&frames, &tfs, 1, None, &params, ComputeMode::Gpu);
        assert!(info.used_gpu, "expected GPU stack, got {info:?}");
        // Check across all strips including strip boundaries (y = 512, y = 1024), excluding
        // the top/bottom 35-row image border where ±30px mesh displacement lands on sy == 0.0
        // and 1-ULP f32 vs f64 rounding can flip the out-of-bounds check on a single pixel.
        let row_s = (w as usize) * 3;
        let interior_cpu = &cpu.data[35 * row_s..(h as usize - 35) * row_s];
        let interior_gpu = &gpu.data[35 * row_s..(h as usize - 35) * row_s];
        let total = interior_cpu.len();
        let within_2 = interior_cpu
            .iter()
            .zip(interior_gpu)
            .filter(|(&a, &b)| a.abs_diff(b) <= 2)
            .count();
        let max_d = interior_cpu
            .iter()
            .zip(interior_gpu)
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap_or(0);
        assert!(
            within_2 as f64 / total as f64 >= 0.999 && max_d <= 8,
            "mesh-peak strip parity failed: within_2={:.4}%, max_diff={max_d}",
            within_2 as f64 * 100.0 / total as f64
        );
    }

    #[test]
    fn gpu_stack_kappa_sigma_median_mean_match_cpu_parity() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        let (w, h) = (256u32, 192u32);
        let mut f0 = sample_image(w, h, 0);
        let f1 = sample_image(w, h, 1);
        let f2 = sample_image(w, h, 2);
        let mut f3 = sample_image(w, h, 3);
        let f4 = sample_image(w, h, 4);
        // Inject a bright satellite streak into frame 3 to exercise Kappa-Sigma rejection
        for x in 40..180 {
            f3.set_rgb_f32(x, 60, [0.95, 0.95, 0.95]);
        }
        f0.set_rgb_f32(100, 50, [0.9, 0.8, 0.7]);

        let frames = [&f0, &f1, &f2, &f3, &f4];
        let mut mesh_offsets = vec![(0.0f32, 0.0f32); 8 * 6];
        for (i, o) in mesh_offsets.iter_mut().enumerate() {
            *o = (((i % 8) as f32 - 3.5) * 0.15, ((i / 8) as f32 - 2.5) * 0.12);
        }
        let mesh = LocalMesh {
            cols: 8,
            rows: 6,
            width: w as f32,
            height: h as f32,
            offsets: mesh_offsets,
        };
        let make_tf = |dx: f64, dy: f64, with_mesh: bool| StarTransform {
            homography: Matrix3::new(1.0, 0.002, dx, -0.002, 1.0, dy, 0.0, 0.0, 1.0),
            local_mesh: with_mesh.then(|| mesh.clone()),
            inlier_count: 40,
            rms_error_px: 0.4,
            lens: None,
        };
        let tfs = [
            make_tf(-2.3, 1.1, true),
            make_tf(-1.2, 0.5, true),
            StarTransform::identity(),
            make_tf(1.3, -0.6, true),
            make_tf(2.5, -1.3, true),
        ];
        let mask = SkyMask::from_horizon_line(w, h, 130.0, 145.0, 6.0);

        for mode in [
            StackMode::Mean,
            StackMode::Median,
            StackMode::KappaSigma { kappa: 2.5 },
        ] {
            let params = StackParams {
                mode,
                ground_mode: GroundMode::WindowStack,
                bright_outlier_guard_n2: true,
                normalize_sky_brightness: true,
            };
            let cpu = stack_window(&frames, &tfs, 2, Some(&mask), &params);
            let (gpu, info) =
                stack_window_with_compute(&frames, &tfs, 2, Some(&mask), &params, ComputeMode::Gpu);
            assert!(info.used_gpu, "expected GPU stack for {mode:?}, got {info:?}");

            let total = cpu.data.len();
            let mut within_2 = 0usize;
            let mut sq_err = 0.0f64;
            for (&a, &b) in cpu.data.iter().zip(gpu.data.iter()) {
                let d = a.abs_diff(b);
                if d <= 2 {
                    within_2 += 1;
                }
                let dn = (a as f64 - b as f64) / 65535.0;
                sq_err += dn * dn;
            }
            let frac = within_2 as f64 / total as f64;
            let rmse = (sq_err / total as f64).sqrt();
            assert!(
                frac >= 0.999 && rmse < 1e-4,
                "Stack {mode:?} parity failed: within_2={:.4}% (need >=99.9%), RMSE={rmse:.6} (need <1e-4)",
                frac * 100.0
            );
        }
    }

    /// `frames` samples per value: clustered, with outliers, extremes, gaps and one empty column.
    fn combine_input(frames: usize, len: usize) -> Vec<u16> {
        let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ frames as u64;
        (0..frames * len)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let r = (x >> 24) as u32;
                match r % 40 {
                    _ if i % len == 5 => 0,
                    0 | 1 => 0,
                    2 => 65_535,
                    3 => 1,
                    4 => (r >> 8) as u16,
                    _ => ((i % len) * 60 % 60_000) as u16 + 2000 + ((r >> 8) % 900) as u16,
                }
            })
            .collect()
    }

    fn combine_rules() -> Vec<CombineRule> {
        let mut rules = Vec::new();
        for mode in [
            StackMode::Mean,
            StackMode::Median,
            StackMode::KappaSigma { kappa: 2.5 },
            StackMode::KappaSigma { kappa: 40.0 },
            StackMode::KappaSigma { kappa: 1.0e12 },
        ] {
            for bright_outlier_guard_n2 in [false, true] {
                rules.push(CombineRule::new(&StackParams {
                    mode,
                    bright_outlier_guard_n2,
                    ..Default::default()
                }));
            }
        }
        rules
    }

    #[test]
    fn gpu_combine_is_identical_to_cpu() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        // An odd length covers the half-filled last output word.
        let len = 4001;
        for frames in [1, 2, 3, 32, 33, 64, 150, 700, 2048] {
            let samples = combine_input(frames, len);
            for rule in combine_rules() {
                let mut want = vec![0u16; len];
                CpuCombiner.combine(&samples, frames, &rule, &mut want);
                assert_eq!(want[5], 0, "an empty column stays empty");
                let mut got = vec![7u16; len];
                let mut auto = AutoCombiner::new(ComputeMode::Gpu, len);
                auto.combine(&samples, frames, &rule, &mut got);
                let info = auto.run_info();
                assert!(info.used_gpu, "{info:?}");
                assert!(got == want, "{frames} frames, {rule:?}");
            }
        }
    }

    #[test]
    fn gpu_combine_covers_a_full_block() {
        let _guard = lock_gpu_test();
        if !gpu_device_info().available {
            return;
        }
        // As many samples as a 64 MB block of a single frame has: more than one dispatch row.
        let samples: Vec<u16> = (0..32u32 << 20).map(|i| (i % 65_521) as u16).collect();
        let mut got = vec![0u16; samples.len()];
        let mut auto = AutoCombiner::new(ComputeMode::Gpu, samples.len());
        auto.combine(&samples, 1, &combine_rules()[0], &mut got);
        assert!(auto.run_info().used_gpu);
        assert!(got == samples);
    }

    #[test]
    fn gpu_combine_failure_falls_back_to_cpu() {
        let samples = combine_input(40, 500);
        let rule = combine_rules()[4];
        let mut want = vec![0u16; 500];
        CpuCombiner.combine(&samples, 40, &rule, &mut want);
        let (got, info) = with_forced_gpu_failure_for_test(|| {
            let mut got = vec![0u16; 500];
            let mut auto = AutoCombiner::new(ComputeMode::Gpu, 500);
            auto.combine(&samples, 40, &rule, &mut got);
            (got, auto.run_info())
        });
        assert!(got == want);
        assert!(!info.used_gpu);
        assert!(info.fallback_warning.is_some());
    }

    #[test]
    fn combine_finishes_on_the_cpu_when_the_gpu_is_lost_halfway() {
        let _guard = lock_gpu_test();
        fn works(
            samples: &[u16],
            frames: usize,
            rule: &CombineRule,
            out: &mut [u16],
        ) -> Result<String, String> {
            CpuCombiner.combine(samples, frames, rule, out);
            Ok("GPU (test)".to_string())
        }
        fn fails(_: &[u16], _: usize, _: &CombineRule, out: &mut [u16]) -> Result<String, String> {
            out.fill(7);
            Err("device lost".to_string())
        }
        // wgpu panics when it waits for a lost device.
        fn panics(_: &[u16], _: usize, _: &CombineRule, out: &mut [u16]) -> Result<String, String> {
            out.fill(7);
            panic!("Error in Device::poll")
        }
        let rule = combine_rules()[4];
        let samples = combine_input(40, 9);
        let mut want = vec![0u16; 9];
        CpuCombiner.combine(&samples, 40, &rule, &mut want);
        for broken in [fails as GpuCombine, panics] {
            let mut auto = AutoCombiner {
                gpu: works,
                try_gpu: true,
                gpu_label: None,
                warning: None,
            };
            for gpu in [works as GpuCombine, broken, works] {
                auto.gpu = gpu;
                let mut got = vec![0u16; 9];
                auto.combine(&samples, 40, &rule, &mut got);
                assert!(got == want);
            }
            let info = auto.run_info();
            assert!(!info.used_gpu && info.fallback_warning.is_some(), "{info:?}");
        }
    }

    #[test]
    fn combine_uses_the_cpu_when_asked_or_too_many_frames() {
        let _guard = lock_gpu_test();
        let rule = combine_rules()[2];
        for (mode, frames, warns) in [
            (ComputeMode::Cpu, 40, false),
            (ComputeMode::AutoFastest, 40, false),
            (ComputeMode::Gpu, GPU_MAX_COMBINE_FRAMES + 1, true),
        ] {
            let samples = combine_input(frames, 9);
            let mut want = vec![0u16; 9];
            CpuCombiner.combine(&samples, frames, &rule, &mut want);
            let mut got = vec![0u16; 9];
            let mut auto = AutoCombiner::new(mode, 9);
            auto.combine(&samples, frames, &rule, &mut got);
            let info = auto.run_info();
            assert!(got == want);
            assert!(!info.used_gpu);
            assert_eq!(info.fallback_warning.is_some(), warns, "{info:?}");
        }
    }
}
