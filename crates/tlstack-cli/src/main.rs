use clap::{Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tlstack_core::catalog::{find_catalog, user_catalog_dir, StarCatalog, CATALOG_ENV};
use tlstack_core::catalog_download::{download_catalog, CatalogSource, DATA_LICENCE_SUMMARY};
use tlstack_core::demosaic::demosaic_bayer;
use tlstack_core::platesolve::{
    detect_for_solve, focal_px, solve, SolveInput, SolveOptions, BUDGET_SECONDS,
};
use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig};
use tlstack_core::{
    count_exif_steps, decode_frame, parse_ratio, Crop, CropRatio, CropRect, MAX_SKY_BLACK, MIN_CROP_PX, discover_frames_in_dir, find_rc_astro, import_xmp_sequence,
    load_watermark_preset, process_sequence, read_frame_meta, read_sequence_meta, relative_ev,
    resolve_optics, save_image, ComputeMode, DecodedFrame, DevelopConfig, EdgeHandling, FrameMeta,
    GroundMode, InputColorSpace, LinearImage, MeteorCoordMode, MeteorExportConfig,
    MeteorSensitivity, OpticsOverride, Orientation, OutputFormat, OutputGamma, OutputMode, PassthroughMode,
    PerformanceProfile, PlateSolveConfig, PresetStackMode, RcAstroSettings, Sidecar, SkyMask, StackPreset,
    StarColorMode, TlError,
    VideoAspect, VideoCodec, VideoExportConfig, VideoFitMode, VideoQuality, VideoResolution,
    WatermarkAnchor, WindowSolve, WindowStarColor,
};

/// RC Astro options of `stack`. Only these flags start the tools, never a preset alone.
#[derive(clap::Args, Clone, Debug, Default)]
struct RcAstroArgs {
    /// Sharpen the sky of each stacked frame with your own BlurXTerminator, 0.0..0.7
    /// (default: 0.25; 0 only corrects star shapes)
    #[arg(long, value_name = "SHARPEN", num_args = 0..=1)]
    bxt: Option<Option<f32>>,
    /// Denoise each stacked frame with your own NoiseXTerminator, 0.0..1.0 (default: 0.6)
    #[arg(long, value_name = "DENOISE", num_args = 0..=1)]
    nxt: Option<Option<f32>>,
    /// Colour denoise strength for --nxt, 0.0..1.0 (default: 0.9)
    #[arg(long, value_name = "V", requires = "nxt")]
    nxt_color: Option<f32>,
    /// The rc-astro program, when it is neither on PATH nor in its default folder
    #[arg(long, value_name = "PATH")]
    rc_astro: Option<PathBuf>,
}

impl RcAstroArgs {
    fn wanted(&self) -> bool {
        self.bxt.is_some() || self.nxt.is_some()
    }

    /// Strengths missing on the command line come from the preset. Returns the tools that only
    /// the preset asks for; they do not run.
    fn apply_to(&self, s: &mut RcAstroSettings) -> Vec<&'static str> {
        let mut left_out = Vec::new();
        if s.bxt_enabled && self.bxt.is_none() {
            left_out.push("BlurXTerminator (--bxt)");
        }
        if s.nxt_enabled && self.nxt.is_none() {
            left_out.push("NoiseXTerminator (--nxt)");
        }
        if self.wanted() {
            s.bxt_enabled = self.bxt.is_some();
            s.nxt_enabled = self.nxt.is_some();
        }
        if let Some(v) = self.bxt.flatten() {
            s.bxt_sharpen = v.clamp(0.0, RcAstroSettings::MAX_SHARPEN);
        }
        if let Some(v) = self.nxt.flatten() {
            s.nxt_denoise = v.clamp(0.0, 1.0);
        }
        if let Some(v) = self.nxt_color {
            s.nxt_color = v.clamp(0.0, 1.0);
        }
        left_out
    }

    fn program(&self) -> tlstack_core::Result<Option<PathBuf>> {
        if !self.wanted() {
            return Ok(None);
        }
        let found = match &self.rc_astro {
            Some(path) => path.is_file().then(|| path.clone()),
            None => find_rc_astro(None),
        };
        found.map(Some).ok_or_else(|| {
            TlError::RcAstro("the rc-astro program was not found; give its path with --rc-astro".into())
        })
    }
}

/// Develop stage options of `stack`. Any `--dev-*` value switches the stage on.
#[derive(clap::Args, Clone, Debug, Default)]
struct DevelopArgs {
    /// White balance shift -100..100 (positive is warmer)
    #[arg(long, allow_hyphen_values = true)]
    dev_temperature: Option<f32>,
    /// Green / magenta shift -100..100 (positive is more magenta)
    #[arg(long, allow_hyphen_values = true)]
    dev_tint: Option<f32>,
    /// Stretch 0..100: opens the faint night sky with one fixed curve for the whole sequence
    #[arg(long)]
    dev_stretch: Option<f32>,
    /// Share of the sky level that Stretch turns black, 0..80 percent
    #[arg(long)]
    dev_sky_black: Option<f32>,
    /// Linear brightness (0..0.5) of the darkest sky, for --dev-sky-black. Auto in the app measures
    /// it and keeps it in the sidecar
    #[arg(long)]
    dev_sky_level: Option<f32>,
    /// Exposure in stops, -5..5
    #[arg(long, allow_hyphen_values = true)]
    dev_exposure: Option<f32>,
    /// Contrast -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_contrast: Option<f32>,
    /// Highlights -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_highlights: Option<f32>,
    /// Shadows -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_shadows: Option<f32>,
    /// Whites -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_whites: Option<f32>,
    /// Blacks -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_blacks: Option<f32>,
    /// Texture (fine local contrast) -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_texture: Option<f32>,
    /// Clarity (mid-tone local contrast) -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_clarity: Option<f32>,
    /// Dehaze (removes the veil of haze and light pollution) 0..100
    #[arg(long)]
    dev_dehaze: Option<f32>,
    /// Deblur (light edge-preserving sharpening) 0..100
    #[arg(long)]
    dev_deblur: Option<f32>,
    /// Vibrance -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_vibrance: Option<f32>,
    /// Saturation -100..100
    #[arg(long, allow_hyphen_values = true)]
    dev_saturation: Option<f32>,

    /// Holy Grail: spread ISO / shutter / aperture steps found in the metadata into smooth ramps
    #[arg(long)]
    holy_grail: bool,

    /// Develop sidecar to use instead of `sequence.tlstack.xml` in the input folder
    #[arg(long)]
    sidecar: Option<PathBuf>,

    /// Do not load `sequence.tlstack.xml` from the input folder
    #[arg(long, conflicts_with = "sidecar")]
    no_sidecar: bool,

    /// Import Lightroom / Camera Raw .xmp sidecars found next to the frames (read only)
    #[arg(long)]
    import_xmp: bool,

    /// Keep only one part of the picture in every output: `16:9` for the largest centred part of
    /// that ratio, `X,Y,W,H` in pixels of the rotated / flipped frame, or `none` to ignore the
    /// crop of the sidecar
    #[arg(long, value_name = "RATIO|X,Y,W,H|none")]
    crop: Option<CropArg>,

    /// Write the develop settings, keyframes, crop and mask layers in effect to `sequence.tlstack.xml` in the input folder
    #[arg(long)]
    save_sidecar: bool,

    /// Put the light smeared by the lens back into the stars, with this strength 0.0..1.0
    #[arg(long)]
    star_shape: Option<f32>,

    /// Without effect since the star shape correction learns the smear itself
    #[arg(long, hide = true)]
    star_shape_threshold: Option<f32>,
}

/// Value of `--crop`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CropArg {
    None,
    Ratio(u32, u32),
    Pixels(u32, u32, u32, u32),
}

impl std::str::FromStr for CropArg {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        if s.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        if let Some((w, h)) = parse_ratio(s) {
            return Ok(Self::Ratio(w, h));
        }
        let numbers: Option<Vec<u32>> = s.split(',').map(|v| v.trim().parse().ok()).collect();
        match numbers.as_deref() {
            Some(&[x, y, w, h]) if w > 0 && h > 0 => Ok(Self::Pixels(x, y, w, h)),
            _ => Err("expected a ratio like 16:9, X,Y,W,H in pixels, or none".into()),
        }
    }
}

impl CropArg {
    /// `sensor` is the size of the frames before rotate and flip.
    fn to_crop(self, sensor: (u32, u32), o: Orientation) -> Result<Crop, TlError> {
        let frame = o.output_dimensions(sensor.0, sensor.1);
        let (view, ratio) = match self {
            Self::None => return Ok(Crop::default()),
            Self::Ratio(w, h) => (
                CropRect::largest(w as f32 / h as f32, frame, (0.5, 0.5)),
                CropRatio::from_view(w, h, o),
            ),
            Self::Pixels(x, y, w, h) => {
                let inside = |start: u32, len: u32, size: u32| {
                    len >= MIN_CROP_PX.min(size) && start.checked_add(len).is_some_and(|end| end <= size)
                };
                if !inside(x, w, frame.0) || !inside(y, h, frame.1) {
                    return Err(TlError::InvalidConfig(format!(
                        "--crop {x},{y},{w},{h} must be at least {MIN_CROP_PX} px wide and high, inside the frame of {} x {} px",
                        frame.0, frame.1
                    )));
                }
                let (fw, fh) = (frame.0 as f32, frame.1 as f32);
                let view = CropRect { x: x as f32 / fw, y: y as f32 / fh, w: w as f32 / fw, h: h as f32 / fh };
                (view, CropRatio::Free)
            }
        };
        Ok(Crop { rect: Some(CropRect::from_view(view, o)), ratio })
    }
}

impl DevelopArgs {
    /// Copy every value given on the command line into `develop`.
    fn apply_to(&self, develop: &mut DevelopConfig) {
        let limit = |v: f32| v.clamp(-100.0, 100.0);
        type Field<'a> = (Option<f32>, &'a mut f32, fn(f32) -> f32);
        let fields: [Field<'_>; 17] = [
            (self.dev_temperature, &mut develop.temperature, limit),
            (self.dev_tint, &mut develop.tint, limit),
            (self.dev_stretch, &mut develop.stretch, |v| v.clamp(0.0, 100.0)),
            (self.dev_sky_black, &mut develop.sky_black, |v| v.clamp(0.0, MAX_SKY_BLACK)),
            (self.dev_sky_level, &mut develop.sky_level, |v| v.clamp(0.0, 0.5)),
            (self.dev_exposure, &mut develop.exposure, |v| v.clamp(-5.0, 5.0)),
            (self.dev_contrast, &mut develop.contrast, limit),
            (self.dev_highlights, &mut develop.highlights, limit),
            (self.dev_shadows, &mut develop.shadows, limit),
            (self.dev_whites, &mut develop.whites, limit),
            (self.dev_blacks, &mut develop.blacks, limit),
            (self.dev_texture, &mut develop.texture, limit),
            (self.dev_clarity, &mut develop.clarity, limit),
            (self.dev_dehaze, &mut develop.dehaze, |v| v.clamp(0.0, 100.0)),
            (self.dev_deblur, &mut develop.deblur, |v| v.clamp(0.0, 100.0)),
            (self.dev_vibrance, &mut develop.vibrance, limit),
            (self.dev_saturation, &mut develop.saturation, limit),
        ];
        let mut any = false;
        for (value, slot, clamp) in fields {
            if let Some(v) = value {
                *slot = clamp(v);
                any = true;
            }
        }
        if any {
            develop.enabled = true;
        }
    }

    /// `develop` is what the run uses, with the values of preset and sidecar.
    fn check(&self, develop: &DevelopConfig) -> Result<(), TlError> {
        if self.dev_sky_black.is_some_and(|v| v > 0.0) && (develop.sky_level.is_nan() || develop.sky_level <= 0.0) {
            return Err(TlError::InvalidConfig(
                "--dev-sky-black needs the brightness of the sky: give --dev-sky-level, or a sidecar saved after Auto in Stretch".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Parser)]
#[command(
    name = "tlstack",
    version,
    about = "Lightweight night-sky timelapse sliding-window astro stacker"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Commands {
    /// Stack a night-sky timelapse image sequence using a sliding window
    Stack {
        /// Directory containing input timelapse frames (RAW, TIFF, PNG, JPEG)
        #[arg(short, long)]
        input: PathBuf,

        /// Output directory for stacked sequence frames
        #[arg(short, long)]
        output: PathBuf,

        /// Optional TOML preset file supplying base stacking settings
        #[arg(long)]
        preset: Option<PathBuf>,

        /// Optional path to save the resolved stacking preset as a TOML file
        #[arg(long)]
        save_preset: Option<PathBuf>,

        /// Number of consecutive frames to stack per output frame (1 = no stacking, default: 3)
        #[arg(short = 'n', long)]
        window: Option<usize>,

        /// Step between consecutive windows (1 = sliding window, N = disjoint chunks, default: 1)
        #[arg(short, long)]
        stride: Option<usize>,

        /// Edge handling at sequence boundaries (default: full)
        #[arg(long, value_enum)]
        edge: Option<EdgeArg>,

        /// Pixel stacking & outlier rejection mode (default: sigma)
        #[arg(short, long, value_enum)]
        mode: Option<ModeArg>,

        /// Kappa multiplier for Kappa-Sigma clipping (default: 2.5)
        #[arg(long)]
        kappa: Option<f32>,

        /// Foreground (ground) handling mode (default: window)
        #[arg(short, long, value_enum)]
        ground: Option<GroundArg>,

        /// Optional grayscale PNG sky mask (white = sky, black = ground)
        #[arg(long)]
        mask: Option<PathBuf>,

        /// Quick flat horizon line as fraction of height from top (e.g. 0.68 = top 68% sky)
        #[arg(long, conflicts_with = "mask")]
        horizon: Option<f32>,

        /// Sky mask boundary feather radius in pixels (default: 12.0)
        #[arg(long)]
        feather: Option<f32>,

        /// Disable wide-angle local distortion mesh compensation
        #[arg(long)]
        no_local_mesh: bool,

        /// Optional directory of dark calibration frames
        #[arg(long)]
        darks: Option<PathBuf>,

        /// Optional directory of flat calibration frames
        #[arg(long)]
        flats: Option<PathBuf>,

        /// Automatic hot/cold pixel sigma threshold (0 disables, default: 5.0)
        #[arg(long)]
        hot_pixel: Option<f32>,

        /// Assumed color space for non-RAW inputs (TIFF/PNG/JPEG, default: srgb)
        #[arg(long, value_enum)]
        input_color: Option<InputColorArg>,

        /// Output image sequence format (default: tiff16)
        #[arg(short, long, value_enum)]
        format: Option<FormatArg>,

        /// Output transfer curve / gamma (default: srgb)
        #[arg(long, value_enum)]
        gamma: Option<GammaArg>,

        /// Output exposure adjustment in EV stops (default: 0.0)
        #[arg(long, allow_hyphen_values = true)]
        exposure: Option<f32>,

        /// Output filename prefix (default: stacked_)
        #[arg(long)]
        prefix: Option<String>,

        /// Optional direct FFmpeg video output path (e.g. out.mp4 or out.mov)
        #[arg(long)]
        video: Option<PathBuf>,

        /// The ffmpeg program for --video (default: the copy installed by the app, then PATH)
        #[arg(long, value_name = "PATH")]
        ffmpeg: Option<PathBuf>,

        /// Output video frame rate (when --video is set, default: 24)
        #[arg(long)]
        fps: Option<u32>,

        /// Video codec (when --video is set, default: h264)
        #[arg(long, value_enum)]
        codec: Option<CodecArg>,

        /// Target video resolution: original, 4k, 1440p, 1080p, or WxH (e.g. 3840x2160)
        #[arg(long)]
        video_resolution: Option<String>,

        /// Target video aspect ratio: original, 16:9, 9:16, or 4:5
        #[arg(long)]
        video_aspect: Option<String>,

        /// How frames fit when video aspect differs from source: crop or fit (default: crop)
        #[arg(long, value_enum)]
        video_fit: Option<VideoFitArg>,

        /// Video encoding quality tier: balanced, high, or archival (default: high)
        #[arg(long, value_enum)]
        video_quality: Option<VideoQualityArg>,

        /// Skip writing individual image sequence files (useful with --video or --meteor-tiff)
        #[arg(long)]
        no_sequence: bool,

        /// Export bonus Photoshop-compatible Layered TIFF with only frames containing meteor/sky trails
        #[arg(long, num_args = 0..=1, default_missing_value = "meteors_layers.tif")]
        meteor_tiff: Option<PathBuf>,

        /// Add each meteor back to one stacked frame, in full brightness (kappa-sigma or median, --window 3 or more)
        #[arg(long, conflicts_with = "meteor_only")]
        keep_meteors: bool,

        /// Meteor trail detection sensitivity (default: medium)
        #[arg(long, value_enum)]
        meteor_sensitivity: Option<MeteorSensitivityArg>,

        /// Coordinate space for extracted meteor layers (default: original)
        #[arg(long, value_enum)]
        meteor_align: Option<MeteorAlignArg>,

        /// 0-based anchor frame index when --meteor-align=reference (default: middle frame)
        #[arg(long)]
        meteor_ref_frame: Option<usize>,

        /// Shorthand: scan for meteor trails without writing stacked sequence frames or a video
        #[arg(long, conflicts_with = "video")]
        meteor_only: bool,

        /// Non-destructive output rotation in clockwise degrees (0, 90, 180, 270)
        #[arg(long)]
        rotate: Option<u16>,

        /// Non-destructive horizontal flip applied to output
        #[arg(long)]
        flip_h: bool,

        /// Non-destructive vertical flip applied to output
        #[arg(long)]
        flip_v: bool,

        /// Optional watermark image path (.png, .jpg, .webp) composited in output gamma space
        #[arg(long)]
        watermark: Option<PathBuf>,

        /// Load a saved watermark preset by name from the user config directory
        #[arg(long)]
        watermark_preset: Option<String>,

        /// Watermark width as percentage of output width (1..100, default: 12)
        #[arg(long)]
        watermark_scale: Option<f32>,

        /// Watermark opacity (0.0..1.0, default: 0.75)
        #[arg(long)]
        watermark_opacity: Option<f32>,

        /// Watermark anchor position (tl, tc, tr, ml, center, mr, bl, bc, br; default: br)
        #[arg(long)]
        watermark_anchor: Option<String>,

        /// CPU performance profile (eco=40%, balanced=75%, max=100%)
        #[arg(long, value_enum)]
        profile: Option<ProfileArg>,

        /// Optional manual worker thread count override
        #[arg(long)]
        threads: Option<usize>,

        /// Compute backend for stacking & develop/masks (cpu, gpu, or auto; default: auto)
        #[arg(long, value_enum)]
        compute: Option<ComputeArg>,

        /// Treat starless (daylight / cloudy) windows as alignment failures instead of passing them through
        #[arg(long)]
        no_passthrough: bool,

        /// What a starless window becomes (default: reference)
        #[arg(long, value_enum)]
        passthrough_mode: Option<PassthroughArg>,

        /// A reference frame with fewer stars than this counts as starless (default: 4)
        #[arg(long)]
        min_stars: Option<usize>,

        /// Enable ramp-preserving anti-flicker (adds a brightness-measurement pass over the inputs)
        #[arg(long)]
        anti_flicker: bool,

        /// Anti-flicker strength 0.0..1.0 (default: 1.0)
        #[arg(long)]
        flicker_strength: Option<f32>,

        /// Anti-flicker smoothing half-window in frames (default: 24)
        #[arg(long)]
        flicker_radius: Option<usize>,

        /// Enable star saturation with this multiplier (1.0 = unchanged, e.g. 1.5)
        #[arg(long)]
        star_saturation: Option<f32>,

        /// Enable star reduction with this strength 0.0..1.0
        #[arg(long)]
        star_reduction: Option<f32>,

        /// Enable catalog-free star colour calibration (stars only; leaves sky and ground untouched)
        #[arg(long)]
        star_color_calibration: bool,

        /// Star colour calibration against the median star or the Gaia colours of the star
        /// catalog (turns the calibration on; photometric plate-solves every window)
        #[arg(long, value_enum)]
        star_color: Option<StarColorArg>,

        /// Enable chroma denoise with this strength 0.0..1.0
        #[arg(long)]
        chroma_denoise: Option<f32>,

        /// Plate-solve every stacked window against the star catalog and write plate_solve.json
        #[arg(long)]
        plate_solve: bool,

        /// Star catalog folder for plate solving
        #[arg(long)]
        catalog: Option<PathBuf>,

        /// Manual focal length in mm for plate solving (manual lenses, or to override EXIF)
        #[arg(long)]
        focal_length: Option<f32>,

        /// Manual pixel pitch in micrometres for plate solving (cameras missing from the sensor table)
        #[arg(long)]
        pixel_pitch: Option<f32>,

        #[command(flatten)]
        rc: RcAstroArgs,

        #[command(flatten)]
        dev: DevelopArgs,
    },

    /// Manage the star catalog used for plate solving
    Catalog {
        #[command(subcommand)]
        command: CatalogCommands,
    },

    /// Plate-solve a single frame (or the middle frame of a directory) against the star catalog
    Solve {
        /// Input frame or directory containing timelapse frames
        #[arg(short, long)]
        input: PathBuf,

        /// Manual focal length in mm (manual lenses, or to override EXIF)
        #[arg(long)]
        focal_length: Option<f32>,

        /// Manual pixel pitch in micrometres (cameras missing from the sensor table)
        #[arg(long)]
        pixel_pitch: Option<f32>,

        /// Star catalog folder (no fallback when given)
        #[arg(long)]
        catalog: Option<PathBuf>,

        /// Print the solution or failure as JSON on stdout
        #[arg(long)]
        json: bool,
    },

    /// Print camera, lens and exposure metadata of a sequence with plate scale and field of view
    Info {
        /// Directory containing timelapse frames (RAW, TIFF, PNG, JPEG)
        #[arg(short, long)]
        input: PathBuf,

        /// Manual focal length in mm (manual lenses, or to override EXIF)
        #[arg(long)]
        focal_length: Option<f32>,

        /// Manual pixel pitch in micrometres (cameras missing from the sensor table)
        #[arg(long)]
        pixel_pitch: Option<f32>,
    },

    /// Generate a realistic synthetic night-sky timelapse dataset for testing
    GenDemo {
        /// Output directory for synthetic 16-bit TIFF frames and sky_mask.png
        #[arg(short, long)]
        output: PathBuf,

        /// Number of frames to generate
        #[arg(short = 'n', long, default_value_t = 9)]
        frames: usize,

        /// Frame width in pixels
        #[arg(long, default_value_t = 960)]
        width: u32,

        /// Frame height in pixels
        #[arg(long, default_value_t = 600)]
        height: u32,
    },
}

#[derive(Subcommand)]
enum CatalogCommands {
    /// Check whether a star catalog is installed and validate its layout
    Status {
        /// Star catalog folder (no fallback when given)
        #[arg(long)]
        catalog: Option<PathBuf>,
    },
    /// Verify the SHA-256 checksum of every file in the star catalog
    Verify {
        /// Star catalog folder (no fallback when given)
        #[arg(long)]
        catalog: Option<PathBuf>,
    },
    /// Download and install the star catalog into the user data directory
    Download {
        /// Accept the Gaia/Hipparcos CC BY-NC 3.0 IGO data licence without prompting
        #[arg(long)]
        accept_data_licence: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum EdgeArg {
    Full,
    Keep,
}

#[derive(Clone, Copy, ValueEnum)]
enum PassthroughArg {
    /// Pass the reference frame through untouched
    Reference,
    /// Combine the window's frames without alignment
    Blend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum StarColorArg {
    /// The median star of the field is white; needs no star catalog
    CatalogFree,
    /// Stars get their Gaia colours, with a G2V star white; windows without a plate solution
    /// use the catalog-free estimate
    Photometric,
}

impl From<StarColorArg> for StarColorMode {
    fn from(mode: StarColorArg) -> Self {
        match mode {
            StarColorArg::CatalogFree => StarColorMode::CatalogFree,
            StarColorArg::Photometric => StarColorMode::Photometric,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Sigma,
    Mean,
    Median,
}

#[derive(Clone, Copy, ValueEnum)]
enum GroundArg {
    Window,
    Reference,
    AllSky,
}

#[derive(Clone, Copy, ValueEnum)]
enum InputColorArg {
    Srgb,
    Linear,
}

#[derive(Clone, Copy, ValueEnum)]
enum FormatArg {
    Tiff16,
    Png16,
    Jpeg8,
    /// Linear 32-bit float FITS (no gamma, no watermark; WCS header with --plate-solve)
    Fits32,
}

#[derive(Clone, Copy, ValueEnum)]
enum GammaArg {
    Srgb,
    Rec709,
    Linear,
}

#[derive(Clone, Copy, ValueEnum)]
enum CodecArg {
    H264,
    Hevc10,
    Prores,
}

#[derive(Clone, Copy, ValueEnum)]
enum VideoFitArg {
    Crop,
    Fit,
}

#[derive(Clone, Copy, ValueEnum)]
enum VideoQualityArg {
    Balanced,
    High,
    Archival,
}

#[derive(Clone, Copy, ValueEnum)]
enum MeteorSensitivityArg {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, ValueEnum)]
enum MeteorAlignArg {
    Original,
    Reference,
}

#[derive(Clone, Copy, ValueEnum)]
enum ProfileArg {
    Eco,
    Balanced,
    Max,
}

#[derive(Clone, Copy, ValueEnum)]
enum ComputeArg {
    Cpu,
    Gpu,
    Auto,
}

fn main() -> ExitCode {
    tlstack_core::init_stderr_logger();
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn catalog_dir(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = configured {
        if dir.join("manifest.json").is_file() {
            Some(dir.to_path_buf())
        } else {
            None
        }
    } else {
        find_catalog(None)
    }
}

fn searched_places(configured: Option<&Path>) -> Vec<PathBuf> {
    if let Some(dir) = configured {
        return vec![dir.to_path_buf()];
    }
    let mut places = Vec::new();
    if let Some(val) = std::env::var(CATALOG_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        places.push(PathBuf::from(val));
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        places.push(dir.join("catalog"));
    }
    places.push(user_catalog_dir());
    places
}

/// The frames of a calibration folder. A given folder without frames is an error: the result would
/// look finished but be uncalibrated.
fn calibration_frames(option: &str, dir: Option<&Path>) -> tlstack_core::Result<Vec<PathBuf>> {
    let Some(dir) = dir else {
        return Ok(Vec::new());
    };
    let frames = discover_frames_in_dir(dir)
        .map_err(|e| TlError::InvalidConfig(format!("{option}: cannot read {}: {e}", dir.display())))?;
    if frames.is_empty() {
        return Err(TlError::InvalidConfig(format!(
            "{option}: no supported RAW/FITS/TIFF/PNG/JPEG images found in {}",
            dir.display()
        )));
    }
    Ok(frames)
}

/// Refuse solver options that would have no effect. Checked after parsing, because photometric
/// star colour can also come from a preset.
fn check_solve_options(solving: bool, options_given: bool) -> tlstack_core::Result<()> {
    if options_given && !solving {
        return Err(TlError::InvalidConfig(
            "--catalog, --focal-length and --pixel-pitch need --plate-solve or --star-color photometric.".into(),
        ));
    }
    Ok(())
}

/// Refuse timelapse options when the preset makes one image of all frames, which ignores them.
/// `options` holds each option and whether it was given.
fn check_single_image_options(single: bool, options: &[(&str, bool)]) -> tlstack_core::Result<()> {
    let given: Vec<&str> = options.iter().filter(|(_, given)| *given).map(|(name, _)| *name).collect();
    if single && !given.is_empty() {
        return Err(TlError::InvalidConfig(format!(
            "The preset makes a single image of all frames, so {} would have no effect. Leave it out, or use a timelapse preset.",
            given.join(", ")
        )));
    }
    Ok(())
}

/// One line on how many windows got catalog colours, and the range of the applied gains.
fn format_star_colors(colors: &[WindowStarColor]) -> String {
    let photometric: Vec<_> = colors
        .iter()
        .filter(|c| c.result.method == Some(StarColorMode::Photometric))
        .collect();
    let mut line = format!("Star colour: {}/{} windows photometric", photometric.len(), colors.len());
    if photometric.len() < colors.len() {
        line += ", the rest catalog-free or unchanged";
    }
    if !photometric.is_empty() {
        let mut stars: Vec<usize> = photometric.iter().map(|c| c.result.stars).collect();
        stars.sort_unstable();
        let range = |c: usize| {
            let gains = photometric.iter().map(|w| w.result.gain[c]);
            let (lo, hi) = gains.fold((f32::MAX, f32::MIN), |(lo, hi), g| (lo.min(g), hi.max(g)));
            format!("{lo:.3}..{hi:.3}")
        };
        line += &format!(
            " | median {} stars | gains R {} G {} B {}",
            stars[stars.len() / 2],
            range(0),
            range(1),
            range(2)
        );
    }
    line
}

fn open_catalog(configured: Option<&Path>) -> tlstack_core::Result<StarCatalog> {
    let dir = catalog_dir(configured).ok_or_else(|| {
        TlError::InvalidConfig("Star catalog not found. Run `tlstack catalog download`.".into())
    })?;
    StarCatalog::open(&dir, false).map_err(|e| TlError::InvalidConfig(e.to_string()))
}

fn check_catalog(configured: Option<&Path>, verify: bool) -> ExitCode {
    let Some(dir) = catalog_dir(configured) else {
        let searched = searched_places(configured)
            .into_iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!("Star catalog: not installed (searched: {searched})");
        println!("Run `tlstack catalog download` to install it.");
        return ExitCode::from(1);
    };
    if verify {
        println!("Verifying {} ...", dir.display());
    }
    match StarCatalog::open(&dir, verify) {
        Ok(cat) => {
            let status = if verify {
                "all checksums verified"
            } else {
                "layout checked"
            };
            println!(
                "Star catalog: {} at {} ({} stars, {status})",
                cat.version,
                cat.directory.display(),
                cat.stars.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("Star catalog: corrupt: {e}");
            ExitCode::from(2)
        }
    }
}

fn is_yes(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn format_ra(ra_deg: f64) -> String {
    if !ra_deg.is_finite() {
        return "?".to_string();
    }
    let norm = ra_deg.rem_euclid(360.0);
    let total_tenths = (norm / 15.0 * 36000.0).round() as i64;
    let wrapped = total_tenths.rem_euclid(864_000);
    let h = wrapped / 36_000;
    let m = (wrapped % 36_000) / 600;
    let s = (wrapped % 600) / 10;
    let t = wrapped % 10;
    format!("{h:02}h{m:02}m{s:02}.{t}s")
}

fn format_dec(dec_deg: f64) -> String {
    if !dec_deg.is_finite() {
        return "?".to_string();
    }
    let total_arcsec = (dec_deg * 3600.0).round() as i64;
    let sign = if total_arcsec >= 0 { '+' } else { '-' };
    let abs = total_arcsec.unsigned_abs();
    let d = abs / 3600;
    let m = (abs % 3600) / 60;
    let s = abs % 60;
    format!("{sign}{d:02}°{m:02}′{s:02}″")
}

fn format_window_solve(ws: &WindowSolve) -> String {
    match &ws.result {
        Ok(sol) => {
            let hinted = if sol.hinted { ", hinted" } else { "" };
            format!(
                "Plate solve #{} {}: RA {} Dec {} roll {:.1}° | {} stars, P95 {:.2} px | {} ms{}",
                ws.output_index,
                ws.center_frame,
                format_ra(sol.center_ra_deg),
                format_dec(sol.center_dec_deg),
                sol.roll_deg,
                sol.matched,
                sol.residual_p95_px,
                sol.elapsed_ms,
                hinted
            )
        }
        Err(err) => format!(
            "Plate solve #{} {}: not solved ({})",
            ws.output_index, ws.center_frame, err.reason
        ),
    }
}

fn run(cli: Cli) -> tlstack_core::Result<ExitCode> {
    match cli.command {
        Commands::Catalog { command } => match command {
            CatalogCommands::Status { catalog } => Ok(check_catalog(catalog.as_deref(), false)),
            CatalogCommands::Verify { catalog } => Ok(check_catalog(catalog.as_deref(), true)),
            CatalogCommands::Download {
                accept_data_licence,
            } => {
                println!("{DATA_LICENCE_SUMMARY}\n");
                if !accept_data_licence {
                    print!("Accept? [y/N] ");
                    io::stdout().flush()?;
                    let mut line = String::new();
                    let read = io::stdin().lock().read_line(&mut line)?;
                    if read == 0 || !is_yes(&line) {
                        println!("Download cancelled.");
                        return Ok(ExitCode::from(1));
                    }
                }
                let target = user_catalog_dir();
                println!("Downloading the star catalog to {} ...", target.display());
                let pb = ProgressBar::new(0);
                pb.set_style(
                    ProgressStyle::with_template(
                        "{bar:32.cyan/blue} {bytes}/{total_bytes} {msg}",
                    )
                    .unwrap()
                    .progress_chars("#>-"),
                );
                let cancel = AtomicBool::new(false);
                let source = CatalogSource::default();
                let res = download_catalog(&source, &target, &cancel, &mut |p| {
                    if p.total_bytes > 0 {
                        pb.set_length(p.total_bytes);
                    }
                    pb.set_position(p.done_bytes);
                    pb.set_message(p.file);
                });
                match res {
                    Ok(path) => {
                        pb.finish();
                        let cat = StarCatalog::open(&path, false)
                            .map_err(|e| TlError::InvalidConfig(e.to_string()))?;
                        println!(
                            "Installed star catalog {} at {} ({} stars).",
                            cat.version,
                            path.display(),
                            cat.stars.len()
                        );
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(e) => {
                        pb.abandon();
                        eprintln!("Error: {e}");
                        Ok(ExitCode::from(1))
                    }
                }
            }
        },
        Commands::Solve {
            input,
            focal_length,
            pixel_pitch,
            catalog,
            json,
        } => {
            let frame_path = if input.is_dir() {
                let frames = discover_frames_in_dir(&input)?;
                if frames.is_empty() {
                    return Err(TlError::InvalidConfig(format!(
                        "No supported frames found in {}",
                        input.display()
                    )));
                }
                frames[frames.len() / 2].clone()
            } else {
                input
            };
            let cat = open_catalog(catalog.as_deref())?;
            let img: LinearImage = match decode_frame(&frame_path, InputColorSpace::default())? {
                DecodedFrame::Bayer(bayer) => demosaic_bayer(&bayer),
                DecodedFrame::LinearRgb(img) => img,
            };
            let meta = read_frame_meta(&frame_path).unwrap_or_default();
            let manual = OpticsOverride {
                focal_length_mm: focal_length,
                pixel_pitch_um: pixel_pitch,
            };
            let (focal, pitch) =
                if let Some(o) = resolve_optics(&meta, &manual, img.width, img.height) {
                    (
                        Some(focal_px(o.focal_length_mm as f64, o.pixel_pitch_um as f64)),
                        Some(o.pixel_pitch_um as f64),
                    )
                } else {
                    (
                        None,
                        manual
                            .pixel_pitch_um
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .or(meta
                                .focal_plane_pitch_um
                                .filter(|v| v.is_finite() && *v > 0.0))
                            .map(|v| v as f64),
                    )
                };
            let stars = detect_for_solve(&img, None);
            let solve_input = SolveInput {
                stars: &stars,
                width: img.width,
                height: img.height,
                mask: None,
                focal_px: focal,
                pitch_um: pitch,
                epoch: None,
            };
            let res = solve(&solve_input, &cat, &SolveOptions::default());
            let frame_name = frame_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| frame_path.display().to_string());
            let frame_line = format!(
                "Frame:    {frame_name} ({}x{}, {} stars detected)",
                img.width,
                img.height,
                stars.len()
            );
            if json {
                eprintln!("{frame_line}");
                match res {
                    Ok(sol) => {
                        let out = serde_json::to_string_pretty(&sol)
                            .map_err(|e| TlError::InvalidConfig(e.to_string()))?;
                        println!("{out}");
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(fail) => {
                        let out = serde_json::to_string_pretty(&fail)
                            .map_err(|e| TlError::InvalidConfig(e.to_string()))?;
                        println!("{out}");
                        Ok(ExitCode::from(1))
                    }
                }
            } else {
                println!("{frame_line}");
                match res {
                    Ok(sol) => {
                        println!(
                            "Centre:   RA {}  Dec {}",
                            format_ra(sol.center_ra_deg),
                            format_dec(sol.center_dec_deg)
                        );
                        println!("Roll:     {:.2}°", sol.roll_deg);
                        println!("FOV:      {:.2}° x {:.2}°", sol.fov_deg.0, sol.fov_deg.1);
                        if let Some(p) = pitch {
                            let mm = sol.focal_px * p / 1000.0;
                            println!(
                                "Focal:    {:.1} px = {:.2} mm at {:.2} um   k1 {:.4}",
                                sol.focal_px, mm, p, sol.k1
                            );
                        } else {
                            println!("Focal:    {:.1} px   k1 {:.4}", sol.focal_px, sol.k1);
                        }
                        println!(
                            "Matched:  {} stars, log-odds {:.1}",
                            sol.matched, sol.log_odds
                        );
                        println!(
                            "Fit:      {:.2} px RMS, P95 {:.2} px",
                            sol.fit_px, sol.residual_p95_px
                        );
                        println!(
                            "Time:     {} ms ({} candidate(s) tried)",
                            sol.elapsed_ms, sol.tried
                        );
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(fail) => {
                        println!(
                            "Not solved: {} (best {} matches, log-odds {:.1}, {} tried, {} ms)",
                            fail.reason,
                            fail.best_matches,
                            fail.best_log_odds,
                            fail.tried,
                            fail.elapsed_ms
                        );
                        Ok(ExitCode::from(1))
                    }
                }
            }
        }
        Commands::GenDemo {
            output,
            frames,
            width,
            height,
        } => {
            std::fs::create_dir_all(&output)?;
            let cfg = SyntheticSceneConfig {
                width,
                height,
                num_frames: frames,
                satellite_frame: Some(frames / 2),
                ..Default::default()
            };
            println!(
                "Generating {} synthetic night-sky frames ({}x{}) in {}...",
                frames,
                width,
                height,
                output.display()
            );
            let seq = generate_synthetic_sequence(&cfg);
            for (i, img) in seq.frames.iter().enumerate() {
                let path = output.join(format!("frame_{:04}.tif", i + 1));
                save_image(img, &path, OutputFormat::Tiff16, OutputGamma::Srgb, 0.0)?;
            }
            let mask_path = output.join("sky_mask.png");
            seq.ground_truth_mask.save_png(&mask_path)?;
            println!(
                "Done! Frames saved in {} (sky mask: {}).",
                output.display(),
                mask_path.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::Info {
            input,
            focal_length,
            pixel_pitch,
        } => {
            let frames = discover_frames_in_dir(&input)?;
            if frames.is_empty() {
                return Err(tlstack_core::TlError::InvalidConfig(format!(
                    "No supported frames found in {}",
                    input.display()
                )));
            }
            let metas: Vec<FrameMeta> = frames
                .iter()
                .map(|p| read_frame_meta(p).unwrap_or_default())
                .collect();
            let first = &metas[0];
            let text = |v: &Option<String>| v.clone().unwrap_or_else(|| "unknown".into());
            println!("Frames:   {}", frames.len());
            println!("Camera:   {} {}", text(&first.make), text(&first.model));
            println!("Lens:     {}", text(&first.lens));
            println!(
                "Exposure: {} s | f/{} | ISO {} | {} mm",
                first.exposure_time_s.map_or("?".into(), |v| format!("{v}")),
                first.f_number.map_or("?".into(), |v| format!("{v}")),
                first.iso.map_or("?".into(), |v| v.to_string()),
                first.focal_length_mm.map_or("?".into(), |v| format!("{v}")),
            );
            let (width, height) = decode_frame(&frames[0], InputColorSpace::Srgb)?.dimensions();
            let manual = OpticsOverride {
                focal_length_mm: focal_length,
                pixel_pitch_um: pixel_pitch,
            };
            match resolve_optics(first, &manual, width, height) {
                Some(o) => println!(
                    "Optics:   {:.1} mm ({:?}) | pixel pitch {:.2} um ({:?}) | {:.1} arcsec/px | FOV {:.1} x {:.1} deg",
                    o.focal_length_mm,
                    o.focal_source,
                    o.pixel_pitch_um,
                    o.pitch_source,
                    o.plate_scale_arcsec_px,
                    o.fov_deg.0,
                    o.fov_deg.1
                ),
                None => println!(
                    "Optics:   unknown (pass --focal-length and/or --pixel-pitch to compute plate scale)"
                ),
            }
            let evs: Vec<f32> = relative_ev(&metas).into_iter().flatten().collect();
            if evs.len() >= 2 {
                let (lo, hi) = evs
                    .iter()
                    .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
                println!(
                    "EV_meta:  {:+.2} .. {:+.2} stops relative to the first frame ({} of {} frames carry exposure data)",
                    lo,
                    hi,
                    evs.len(),
                    metas.len()
                );
            } else {
                println!("EV_meta:  no exposure metadata");
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Stack {
            input,
            output,
            preset,
            save_preset,
            window,
            stride,
            edge,
            mode,
            kappa,
            ground,
            mask,
            horizon,
            feather,
            no_local_mesh,
            darks,
            flats,
            hot_pixel,
            input_color,
            format,
            gamma,
            exposure,
            prefix,
            video,
            ffmpeg,
            fps,
            codec,
            video_resolution,
            video_aspect,
            video_fit,
            video_quality,
            no_sequence,
            meteor_tiff,
            keep_meteors,
            meteor_sensitivity,
            meteor_align,
            meteor_ref_frame,
            meteor_only,
            rotate,
            flip_h,
            flip_v,
            watermark,
            watermark_preset,
            watermark_scale,
            watermark_opacity,
            watermark_anchor,
            profile,
            threads,
            compute,
            no_passthrough,
            passthrough_mode,
            min_stars,
            anti_flicker,
            flicker_strength,
            flicker_radius,
            star_saturation,
            star_reduction,
            star_color_calibration,
            star_color,
            chroma_denoise,
            plate_solve,
            catalog,
            focal_length,
            pixel_pitch,
            rc,
            dev,
        } => {
            let mut active_preset = match preset {
                Some(ref p) => StackPreset::load_from_file(p)?,
                None => StackPreset::default(),
            };
            check_single_image_options(
                active_preset.output_mode == OutputMode::SingleImage,
                &[
                    ("--window", window.is_some()),
                    ("--stride", stride.is_some()),
                    ("--edge", edge.is_some()),
                    ("--video", video.is_some()),
                    ("--meteor-tiff", meteor_tiff.is_some()),
                    ("--meteor-only", meteor_only),
                    ("--keep-meteors", keep_meteors),
                    ("--anti-flicker", anti_flicker),
                ],
            )?;

            if let Some(w) = window {
                active_preset.window_size = w;
            }
            if let Some(s) = stride {
                active_preset.stride = s;
            }
            if let Some(e) = edge {
                active_preset.edge_handling = match e {
                    EdgeArg::Full => EdgeHandling::FullWindowsOnly,
                    EdgeArg::Keep => EdgeHandling::KeepFrameCount,
                };
            }
            if let Some(m) = mode {
                active_preset.stack_mode = match m {
                    ModeArg::Sigma => PresetStackMode::KappaSigma,
                    ModeArg::Mean => PresetStackMode::Mean,
                    ModeArg::Median => PresetStackMode::Median,
                };
            }
            if let Some(k) = kappa {
                active_preset.kappa = k;
            }
            if let Some(g) = ground {
                active_preset.ground_mode = match g {
                    GroundArg::Window => GroundMode::WindowStack,
                    GroundArg::Reference => GroundMode::ReferenceOnly,
                    GroundArg::AllSky => GroundMode::AllSky,
                };
            }
            if let Some(f) = feather {
                active_preset.mask_feather_px = f;
            }
            if no_local_mesh {
                active_preset.enable_local_mesh = false;
            }
            if let Some(hp) = hot_pixel {
                if hp > 0.0 {
                    active_preset.enable_hot_pixel = true;
                    active_preset.hot_pixel_sigma = hp;
                } else {
                    active_preset.enable_hot_pixel = false;
                }
            }
            if let Some(ic) = input_color {
                active_preset.input_color = match ic {
                    InputColorArg::Srgb => InputColorSpace::Srgb,
                    InputColorArg::Linear => InputColorSpace::Linear,
                };
            }
            if let Some(fmt) = format {
                active_preset.output_format = match fmt {
                    FormatArg::Tiff16 => OutputFormat::Tiff16,
                    FormatArg::Png16 => OutputFormat::Png16,
                    FormatArg::Jpeg8 => OutputFormat::Jpeg8,
                    FormatArg::Fits32 => OutputFormat::Fits32,
                };
            }
            if let Some(gm) = gamma {
                active_preset.output_gamma = match gm {
                    GammaArg::Srgb => OutputGamma::Srgb,
                    GammaArg::Rec709 => OutputGamma::Rec709,
                    GammaArg::Linear => OutputGamma::Linear,
                };
            }
            if let Some(ev) = exposure {
                active_preset.exposure_stops = ev;
            }
            if let Some(pref) = prefix {
                active_preset.output_prefix = pref;
            }
            if no_sequence || meteor_only {
                active_preset.write_sequence = false;
            }
            if meteor_only {
                // The preset may ask for a video, which needs every stacked frame.
                active_preset.enable_video = false;
            }
            if let Some(ms) = meteor_sensitivity {
                active_preset.meteor_sensitivity = match ms {
                    MeteorSensitivityArg::Low => MeteorSensitivity::Low,
                    MeteorSensitivityArg::Medium => MeteorSensitivity::Medium,
                    MeteorSensitivityArg::High => MeteorSensitivity::High,
                };
            }
            if keep_meteors {
                active_preset.keep_meteors = true;
                if let Some(problem) = active_preset.to_stack_config(None).keep_meteors_problem() {
                    return Err(TlError::InvalidConfig(format!("--keep-meteors: {problem}")));
                }
            }
            if let Some(ma) = meteor_align {
                active_preset.meteor_align_to_ref = matches!(ma, MeteorAlignArg::Reference);
            }
            if meteor_only && meteor_tiff.is_none() {
                active_preset.enable_meteor_tiff = true;
            }
            if let Some(ref mpath) = meteor_tiff {
                active_preset.enable_meteor_tiff = true;
                active_preset.meteor_filename = mpath.to_string_lossy().into_owned();
            }
            if meteor_ref_frame.is_some() && !active_preset.meteor_align_to_ref {
                eprintln!(
                    "Warning: --meteor-ref-frame is ignored unless --meteor-align=reference is set."
                );
            }
            if let Some(f) = fps {
                active_preset.video_fps = f;
            }
            if let Some(c) = codec {
                active_preset.video_codec = match c {
                    CodecArg::H264 => VideoCodec::H264Mp4,
                    CodecArg::Hevc10 => VideoCodec::Hevc10Mp4,
                    CodecArg::Prores => VideoCodec::ProRes422Hq,
                };
            }
            if let Some(ref res_str) = video_resolution {
                active_preset.video_resolution =
                    VideoResolution::parse_str(res_str).ok_or_else(|| {
                        tlstack_core::TlError::InvalidConfig(format!(
                            "Invalid --video-resolution '{res_str}' (use original, 4k, 1440p, 1080p, or WxH)"
                        ))
                    })?;
            }
            if let Some(ref asp_str) = video_aspect {
                active_preset.video_aspect = VideoAspect::parse_str(asp_str).ok_or_else(|| {
                    tlstack_core::TlError::InvalidConfig(format!(
                        "Invalid --video-aspect '{asp_str}' (use original, 16:9, 9:16, or 4:5)"
                    ))
                })?;
            }
            if let Some(vf) = video_fit {
                active_preset.video_fit_mode = match vf {
                    VideoFitArg::Crop => VideoFitMode::Crop,
                    VideoFitArg::Fit => VideoFitMode::Fit,
                };
            }
            if let Some(vq) = video_quality {
                active_preset.video_quality = match vq {
                    VideoQualityArg::Balanced => VideoQuality::Balanced,
                    VideoQualityArg::High => VideoQuality::High,
                    VideoQualityArg::Archival => VideoQuality::Archival,
                };
            }
            if let Some(ref vpath) = video {
                active_preset.enable_video = true;
                if let Some(fname) = vpath.file_name().and_then(|s| s.to_str()) {
                    active_preset.video_filename = fname.to_string();
                }
            }

            if let Some(deg) = rotate {
                if !matches!(deg, 0 | 90 | 180 | 270) {
                    return Err(tlstack_core::TlError::InvalidConfig(format!(
                        "--rotate must be 0, 90, 180, or 270 (got {deg})"
                    )));
                }
                active_preset.orientation = Orientation::from_degrees_and_flips(
                    deg,
                    active_preset.orientation.flip_h,
                    active_preset.orientation.flip_v,
                );
            }
            if flip_h {
                active_preset.orientation.flip_h = true;
            }
            if flip_v {
                active_preset.orientation.flip_v = true;
            }
            if let Some(ref wp_name) = watermark_preset {
                let loaded = load_watermark_preset(wp_name)?;
                active_preset.watermark = loaded.config;
                active_preset.watermark.enabled = true;
            }
            if let Some(ref wm_path) = watermark {
                active_preset.watermark.enabled = true;
                active_preset.watermark.image_path = Some(wm_path.clone());
            }
            if let Some(ws) = watermark_scale {
                active_preset.watermark.scale_pct = ws.clamp(1.0, 100.0);
            }
            if let Some(wo) = watermark_opacity {
                active_preset.watermark.opacity = wo.clamp(0.0, 1.0);
            }
            if let Some(ref wa) = watermark_anchor {
                let parsed = WatermarkAnchor::parse(wa).ok_or_else(|| {
                    tlstack_core::TlError::InvalidConfig(format!(
                        "Unknown --watermark-anchor '{wa}' (use tl/tc/tr/ml/center/mr/bl/bc/br)"
                    ))
                })?;
                active_preset.watermark.anchor = parsed;
            }

            if no_passthrough {
                active_preset.passthrough.enabled = false;
            }
            if let Some(mode) = passthrough_mode {
                active_preset.passthrough.mode = match mode {
                    PassthroughArg::Reference => PassthroughMode::ReferenceOnly,
                    PassthroughArg::Blend => PassthroughMode::UnalignedBlend,
                };
            }
            if let Some(n) = min_stars {
                active_preset.passthrough.min_stars = n;
            }
            if anti_flicker {
                active_preset.flicker.enabled = true;
            }
            if let Some(v) = flicker_strength {
                active_preset.flicker.strength = v.clamp(0.0, 1.0);
            }
            if let Some(r) = flicker_radius {
                active_preset.flicker.radius_frames = r.clamp(1, 120);
            }
            if let Some(v) = star_saturation {
                active_preset.astro.star_saturation_enabled = true;
                active_preset.astro.star_saturation = v.clamp(0.0, 4.0);
            }
            if let Some(v) = dev.star_shape {
                active_preset.astro.star_shape_enabled = true;
                active_preset.astro.star_shape_strength = v.clamp(0.0, 1.0);
            }
            if dev.star_shape_threshold.is_some() {
                eprintln!("Warning: --star-shape-threshold no longer does anything; the correction finds smeared stars itself.");
            }
            if let Some(v) = star_reduction {
                active_preset.astro.star_reduction_enabled = true;
                active_preset.astro.star_reduction_strength = v.clamp(0.0, 1.0);
            }
            if star_color_calibration {
                active_preset.astro.color_calibration_enabled = true;
                active_preset.astro.star_color_mode = StarColorMode::CatalogFree;
            }
            if let Some(mode) = star_color {
                active_preset.astro.color_calibration_enabled = true;
                active_preset.astro.star_color_mode = mode.into();
            }
            if let Some(v) = chroma_denoise {
                active_preset.astro.chroma_denoise_enabled = true;
                active_preset.astro.chroma_denoise_strength = v.clamp(0.0, 1.0);
            }
            for tool in rc.apply_to(&mut active_preset.rc_astro) {
                println!("RC Astro: the preset asks for {tool}; left out without its option");
            }

            dev.apply_to(&mut active_preset.develop);
            if dev.holy_grail {
                active_preset.exif_compensation = true;
            }

            if let Some(save_path) = save_preset {
                active_preset.save_to_file(&save_path)?;
                println!("Saved preset to {}", save_path.display());
            }

            let mut cfg = active_preset.to_stack_config(Some(&output));
            if let Some(prof) = profile {
                cfg.compute.profile = match prof {
                    ProfileArg::Eco => PerformanceProfile::Eco,
                    ProfileArg::Balanced => PerformanceProfile::Balanced,
                    ProfileArg::Max => PerformanceProfile::Max,
                };
            }
            if let Some(t) = threads {
                cfg.compute.manual_threads = Some(t.max(1));
            }
            if let Some(c) = compute {
                cfg.compute.compute_mode = match c {
                    ComputeArg::Cpu => ComputeMode::Cpu,
                    ComputeArg::Gpu => ComputeMode::Gpu,
                    ComputeArg::Auto => ComputeMode::AutoFastest,
                };
            }
            if let Some(vpath) = video {
                cfg.video_export = Some(VideoExportConfig {
                    output_path: vpath,
                    fps: active_preset.video_fps.max(1),
                    codec: active_preset.video_codec,
                    resolution: active_preset.video_resolution,
                    aspect: active_preset.video_aspect,
                    fit_mode: active_preset.video_fit_mode,
                    quality: active_preset.video_quality,
                });
            }
            if let Some(mpath) = meteor_tiff {
                let resolved = if mpath.is_absolute() {
                    mpath
                } else {
                    output.join(mpath)
                };
                cfg.meteor_export = Some(MeteorExportConfig {
                    output_path: resolved,
                    sensitivity: active_preset.meteor_sensitivity,
                    coord_mode: if active_preset.meteor_align_to_ref {
                        MeteorCoordMode::AlignedToReference {
                            ref_frame_index: meteor_ref_frame,
                        }
                    } else {
                        MeteorCoordMode::Original
                    },
                });
            } else if let Some(ref mut mcfg) = cfg.meteor_export {
                if let Some(idx) = meteor_ref_frame {
                    if matches!(mcfg.coord_mode, MeteorCoordMode::AlignedToReference { .. }) {
                        mcfg.coord_mode = MeteorCoordMode::AlignedToReference {
                            ref_frame_index: Some(idx),
                        };
                    }
                }
            }

            if let Some(problem) = cfg.keep_meteors.filter(|_| !meteor_only).and_then(|_| cfg.keep_meteors_problem()) {
                eprintln!("Warning: the preset asks to keep meteors, which is left out. {problem}");
            }

            cfg.ffmpeg_exe = ffmpeg;
            cfg.video_program().map_err(|e| {
                TlError::InvalidConfig(format!("{e}. Install it, or give its path with --ffmpeg."))
            })?;

            let frames = discover_frames_in_dir(&input)?;
            if frames.is_empty() {
                return Err(tlstack_core::TlError::InvalidConfig(format!(
                    "No supported RAW/FITS/TIFF/PNG/JPEG images found in {}",
                    input.display()
                )));
            }

            let dark_paths = calibration_frames("--darks", darks.as_deref())?;
            let flat_paths = calibration_frames("--flats", flats.as_deref())?;

            // Develop sidecars. Order: preset, then the sequence's .tlstack.xml, then
            // imported .xmp values, then anything given on the command line.
            let sidecar_file = match (&dev.sidecar, dev.no_sidecar) {
                (Some(path), _) => Some(path.clone()),
                (None, false) => Some(tlstack_core::sidecar_path_for_dir(&input)).filter(|p| p.is_file()),
                (None, true) => None,
            };
            if let Some(path) = sidecar_file {
                let side = Sidecar::load(&path)?;
                println!(
                    "Sidecar:  {} (develop {}, {} keyframe(s), {} mask layer(s){})",
                    path.display(),
                    if side.develop.enabled { "on" } else { "off" },
                    side.keyframes.keyframes.len(),
                    side.masks.layers.len(),
                    if side.masks.enabled { "" } else { ", masks off" }
                );
                cfg.develop = side.develop;
                cfg.keyframes = side.keyframes;
                cfg.masks = side.masks;
                cfg.crop = side.crop;
            }
            if dev.import_xmp {
                match import_xmp_sequence(&frames, &cfg.develop)? {
                    Some(import) => {
                        println!(
                            "XMP:      read {} sidecar(s), {} keyframe(s); white balance is approximate",
                            import.files_read,
                            import.keyframes.len()
                        );
                        cfg.develop = import.develop;
                        if !import.keyframes.is_empty() {
                            cfg.keyframes.keyframes = import.keyframes;
                        }
                    }
                    None => println!("XMP:      no .xmp sidecars with develop settings next to the frames"),
                }
            }
            dev.apply_to(&mut cfg.develop);
            dev.check(&cfg.develop)?;
            if dev.holy_grail {
                cfg.keyframes.exif_compensation = true;
            }
            if cfg.keyframes.exif_compensation {
                let steps = count_exif_steps(&relative_ev(&read_sequence_meta(&frames)));
                println!("Holy Grail: {steps} exposure step(s) found in the metadata");
            }
            if let Some(arg) = dev.crop {
                cfg.crop = match arg {
                    CropArg::None => Crop::default(),
                    _ => {
                        let sensor = decode_frame(&frames[0], cfg.input_color)?.dimensions();
                        let crop = arg.to_crop(sensor, cfg.orientation)?;
                        if let Some(p) = crop.pixels(sensor, cfg.orientation) {
                            println!("Crop:     {} x {} px at {},{}", p.w, p.h, p.x, p.y);
                        }
                        crop
                    }
                };
            }
            if dev.save_sidecar {
                let side = Sidecar {
                    develop: cfg.develop.clone(),
                    keyframes: cfg.keyframes.clone(),
                    masks: cfg.masks.clone(),
                    crop: cfg.crop,
                };
                println!("Saved sidecar to {}", side.save_for_dir(&input)?.display());
            }
            cfg.rc_astro_exe = rc.program()?;
            let photometric = cfg.astro.wants_plate_solution();
            let solve_options = catalog.is_some() || focal_length.is_some() || pixel_pitch.is_some();
            check_solve_options(plate_solve || photometric, solve_options)?;
            if plate_solve || photometric {
                let cat = open_catalog(catalog.as_deref())?;
                println!("Star catalog: {} ({} stars)", cat.version, cat.stars.len());
                cfg.plate_solve = Some(PlateSolveConfig {
                    catalog: Arc::new(cat),
                    optics: OpticsOverride {
                        focal_length_mm: focal_length,
                        pixel_pitch_um: pixel_pitch,
                    },
                    budget: Duration::from_secs_f64(BUDGET_SECONDS),
                    every_window: plate_solve,
                });
            }
            let sky_mask = if let Some(mpath) = mask {
                Some(SkyMask::load_png(&mpath)?)
            } else if let Some(hfrac) = horizon {
                let hfrac = hfrac.clamp(0.05, 0.98);
                let y = hfrac * 1000.0;
                Some(SkyMask::from_horizon_line(1000, 1000, y, y, 2.0))
            } else {
                None
            };

            println!(
                "Timelapse Stacker: {} input frames | window={} stride={} | local_mesh={}",
                frames.len(),
                cfg.window_size,
                cfg.stride,
                cfg.align.enable_local_mesh
            );

            let pb = ProgressBar::new(frames.len() as u64);
            pb.set_style(
                ProgressStyle::with_template(
                    "{spinner:.green} [{elapsed_precise}] [{bar:32.cyan/blue}] {pos}/{len} ({eta}) {msg}",
                )
                .unwrap()
                .progress_chars("#>-"),
            );

            if cfg.writes_among_sources(&frames, &output) {
                eprintln!(
                    "Warning: the output folder is the folder of the photos. The next run would take the stacked frames for photos. Choose another --output folder."
                );
            }

            let report = process_sequence(
                &frames,
                &output,
                sky_mask.as_ref(),
                &dark_paths,
                &flat_paths,
                &cfg,
                None,
                |prog| {
                    pb.set_length(prog.total_outputs as u64);
                    pb.set_position(prog.completed_outputs as u64);
                    let ram_part = prog
                        .rss_mb
                        .map(|mb| format!(" | RAM {:.0}MB", mb))
                        .unwrap_or_default();
                    if prog.alignment_failures > 0 {
                        pb.set_message(format!(
                            "{} | stars={} rms={:.2}px | skipped={}{}",
                            prog.current_frame_name,
                            prog.matched_stars,
                            prog.rms_error_px,
                            prog.alignment_failures,
                            ram_part
                        ));
                    } else {
                        pb.set_message(format!(
                            "{} | stars={} rms={:.2}px{}",
                            prog.current_frame_name, prog.matched_stars, prog.rms_error_px, ram_part
                        ));
                    }
                },
            )?;
            pb.finish_with_message("Complete!");

            let peak_ram = report
                .peak_rss_mb
                .map(|mb| format!(" | peak RAM={:.0} MB", mb))
                .unwrap_or_default();
            println!(
                "Finished {} output frames in {:.2}s ({:.2} frames/s) | backend={} | avg stars={:.1}, avg RMS={:.2}px | skipped={}{}",
                report.output_frames,
                report.elapsed_secs,
                report.output_frames as f64 / report.elapsed_secs.max(1e-6),
                report.compute_backend_used,
                report.avg_matched_stars,
                report.avg_rms_error_px,
                report.alignment_failures,
                peak_ram
            );
            let t = report.stage_timings;
            println!(
                "Timings: cal_masters={:.2}s | decode+cal={:.2}s | demosaic={:.2}s | stars={:.2}s | align={:.2}s | stack={:.2}s | write={:.2}s | meteor={:.2}s",
                t.calibration_masters_secs,
                t.decode_calibrate_secs,
                t.demosaic_secs,
                t.star_detect_secs,
                t.align_secs,
                t.stack_secs,
                t.write_secs,
                t.meteor_detect_secs
            );
            if t.flicker_measure_secs > 0.0 || t.astro_secs > 0.0 {
                println!(
                    "         anti-flicker pass={:.2}s | astro={:.2}s",
                    t.flicker_measure_secs, t.astro_secs
                );
            }
            if t.star_correct_secs > 0.0 {
                println!(
                    "         star shapes={:.2}s, before the first frame={:.2}s",
                    t.star_correct_secs, t.star_prepare_secs
                );
            }
            if t.rc_astro_secs > 0.0 {
                println!("         RC Astro={:.2}s", t.rc_astro_secs);
            }
            if t.develop_secs > 0.0 || t.masks_secs > 0.0 {
                println!("         develop={:.2}s, masks={:.2}s", t.develop_secs, t.masks_secs);
            }
            if report.exif_compensated_frames > 0 {
                println!(
                    "Holy Grail: brightness of {} input frame(s) ramped to remove exposure steps.",
                    report.exif_compensated_frames
                );
            }
            for name in &report.unmatched_keyframes {
                println!("Warning: keyframe '{name}' names a frame that is not in this sequence; ignored.");
            }
            if report.passthrough_frames > 0 {
                println!(
                    "Passthrough: {} starless output frame(s) were passed through without alignment.",
                    report.passthrough_frames
                );
            }
            if let Some(mr) = &report.meteor_report {
                if let Some(out_tif) = &mr.output_path {
                    println!(
                        "Meteor TIFF: {} ({} layers: {} Meteor, {} Plane?, {} Sat? across {} frames)",
                        out_tif.display(),
                        mr.layers_written,
                        mr.meteor_count,
                        mr.plane_count,
                        mr.satellite_count,
                        mr.scanned_frames
                    );
                } else {
                    println!("Meteor scan: {}; no TIFF written.", mr.nothing_written());
                }
            }
            if let Some(kept) = &report.kept_meteors {
                println!("{kept}");
                if !kept.frames.is_empty() {
                    println!("         {}", kept.frames.join(", "));
                }
            }
            if let Some(note) = &report.scan_mask_note {
                eprintln!("Warning: {note}");
            }
            if let Some(warn) = &report.gpu_fallback_warning {
                eprintln!("Warning: {warn}");
            }
            if report.alignment_failures > 0 {
                eprintln!(
                    "Warning: {} neighbor frame comparison(s) failed star alignment and were excluded from stacking.",
                    report.alignment_failures
                );
            }
            match &report.star_correction {
                Some(stars) if stars.skipped.is_some() => eprintln!("Warning: {stars}"),
                Some(stars) => println!("{stars}"),
                None => {}
            }
            if photometric {
                println!("{}", format_star_colors(&report.star_colors));
            }
            if plate_solve {
                let mut ok_count = 0usize;
                for ws in &report.plate_solutions {
                    if ws.result.is_ok() {
                        ok_count += 1;
                    }
                    println!("{}", format_window_solve(ws));
                }
                println!(
                    "Plate solve: {}/{} windows solved in {:.2}s",
                    ok_count,
                    report.plate_solutions.len(),
                    t.plate_solve_secs
                );
                let json_path = output.join("plate_solve.json");
                let json_text = serde_json::to_string_pretty(&report.plate_solutions)
                    .map_err(|e| TlError::InvalidConfig(e.to_string()))?;
                std::fs::create_dir_all(&output)?;
                std::fs::write(&json_path, json_text)?;
                println!("Plate solve report: {}", json_path.display());
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tlstack_core::platesolve::SolveFailure;

    fn rc_args(args: &[&str]) -> Result<RcAstroArgs, clap::Error> {
        let base = ["tlstack", "stack", "-i", "in"];
        let tail = ["-o", "out"];
        match Cli::try_parse_from(base.iter().chain(args).chain(&tail))?.command {
            Commands::Stack { rc, .. } => Ok(rc),
            _ => unreachable!(),
        }
    }

    #[test]
    fn the_old_star_shape_threshold_is_accepted_but_hidden() {
        use clap::CommandFactory;
        let args = ["tlstack", "stack", "-i", "in", "-o", "out", "--star-shape", "0.7", "--star-shape-threshold", "0.2"];
        assert!(Cli::try_parse_from(args).is_ok());
        let help = Cli::command().find_subcommand_mut("stack").unwrap().render_long_help().to_string();
        assert!(help.contains("--star-shape ") && !help.contains("--star-shape-threshold"));
    }

    #[test]
    fn rc_astro_flags_choose_the_tools() {
        let resolve = |args: &[&str], mut s: RcAstroSettings| {
            let left_out = rc_args(args).unwrap().apply_to(&mut s).len();
            (s, left_out)
        };
        let off = RcAstroSettings::default();
        assert_eq!(resolve(&[], off), (off, 0));
        assert!(rc_args(&[]).unwrap().program().unwrap().is_none(), "nothing is looked for");

        let (s, _) = resolve(&["--bxt"], off);
        assert_eq!((s.bxt_enabled, s.bxt_sharpen, s.nxt_enabled), (true, 0.25, false));
        let (s, _) = resolve(&["--bxt", "0", "--nxt", "0.5", "--nxt-color", "3"], off);
        assert_eq!((s.bxt_enabled, s.bxt_sharpen), (true, 0.0));
        assert_eq!((s.nxt_enabled, s.nxt_denoise, s.nxt_color), (true, 0.5, 1.0));
        assert!(rc_args(&["--nxt-color", "0.5"]).is_err(), "needs --nxt");

        let preset = RcAstroSettings { bxt_enabled: true, nxt_enabled: true, nxt_denoise: 0.3, ..off };
        assert_eq!(resolve(&[], preset), (preset, 2), "a preset alone starts nothing");
        let (s, left_out) = resolve(&["--nxt"], preset);
        assert_eq!((s.bxt_enabled, s.nxt_enabled, s.nxt_denoise, left_out), (false, true, 0.3, 1));

        let missing = rc_args(&["--nxt", "--rc-astro", "no/such/file"]).unwrap();
        assert!(missing.program().is_err());
    }

    #[test]
    fn cli_parses_catalog_solve_and_stack_plate_solve() {
        assert!(
            Cli::try_parse_from(["tlstack", "catalog", "download", "--accept-data-licence"])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from(["tlstack", "catalog", "status", "--catalog", "c"]).is_ok()
        );
        assert!(Cli::try_parse_from(["tlstack", "catalog", "verify"]).is_ok());
        assert!(Cli::try_parse_from(["tlstack", "solve", "-i", "x.nef", "--json"]).is_ok());
        assert!(Cli::try_parse_from([
            "tlstack",
            "solve",
            "-i",
            "d",
            "--focal-length",
            "24",
            "--pixel-pitch",
            "3.9",
        ])
        .is_ok());
        let parsed = Cli::try_parse_from([
            "tlstack",
            "stack",
            "-i",
            "in",
            "-o",
            "out",
            "--plate-solve",
            "--catalog",
            "c",
        ])
        .unwrap();
        match parsed.command {
            Commands::Stack {
                plate_solve,
                catalog,
                ..
            } => {
                assert!(plate_solve);
                assert_eq!(catalog, Some(PathBuf::from("c")));
            }
            _ => panic!("expected Stack command"),
        }
        assert!(check_solve_options(false, true).is_err());
        assert!(check_solve_options(true, true).is_ok() && check_solve_options(false, false).is_ok());
        let photometric =
            ["tlstack", "stack", "-i", "in", "-o", "out", "--star-color", "photometric", "--catalog", "c"];
        match Cli::try_parse_from(photometric).unwrap().command {
            Commands::Stack { star_color, .. } => assert_eq!(star_color, Some(StarColorArg::Photometric)),
            _ => panic!("expected Stack command"),
        }
    }

    #[test]
    fn format_ra_and_dec_cases() {
        assert_eq!(format_ra(83.8221), "05h35m17.3s");
        assert_eq!(format_ra(359.99999), "00h00m00.0s");
        assert_eq!(format_ra(0.0), "00h00m00.0s");
        assert_eq!(format_dec(-5.3911), "-05°23′28″");
        assert_eq!(format_dec(89.9999), "+90°00′00″");
        assert_eq!(format_dec(-0.0001), "+00°00′00″");
        assert_eq!(format_dec(0.0), "+00°00′00″");
        assert!(format_dec(f64::NAN).contains('?'));
    }

    #[test]
    fn is_yes_cases() {
        assert!(is_yes("y\n"));
        assert!(is_yes(" YES "));
        assert!(!is_yes(""));
        assert!(!is_yes("n"));
        assert!(!is_yes("yess"));
    }

    #[test]
    fn catalog_dir_configured_does_not_fall_back() {
        let dir = std::env::temp_dir().join(format!("tlstack_cli_cat_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(catalog_dir(Some(&dir)), None);
        std::fs::write(dir.join("manifest.json"), "").unwrap();
        assert_eq!(catalog_dir(Some(&dir)), Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn options_that_contradict_each_other_are_refused() {
        let parse = |extra: &[&str]| {
            Cli::try_parse_from(["tlstack", "stack", "-i", "in", "-o", "out"].iter().chain(extra))
        };
        for pair in [
            ["--meteor-only", "--video=a.mp4"],
            ["--mask=m.png", "--horizon=0.6"],
            ["--sidecar=s.xml", "--no-sidecar"],
        ] {
            assert!(parse(&pair).is_err(), "{pair:?}");
            assert!(parse(&pair[..1]).is_ok() && parse(&pair[1..]).is_ok(), "{pair:?}");
        }
        assert!(parse(&["--exposure", "-1.5"]).is_ok());
    }

    /// The preset that `stack` makes of `preset` and the options `extra`, or its error.
    fn resolved(tag: &str, preset: &StackPreset, extra: &[&str]) -> Result<StackPreset, String> {
        let dir = std::env::temp_dir().join(format!("tlstack_cli_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let (from, to) = (path("from.toml"), path("to.toml"));
        preset.save_to_file(Path::new(&from)).unwrap();
        let (input, output) = (path(""), path("out"));
        let args = ["tlstack", "stack", "-i", &input, "-o", &output, "--preset", &from, "--save-preset", &to];
        // There are no frames: it stops after the preset is saved.
        let error = run(Cli::try_parse_from(args.iter().chain(extra)).unwrap()).unwrap_err().to_string();
        let saved = StackPreset::load_from_file(Path::new(&to));
        let _ = std::fs::remove_dir_all(&dir);
        saved.map_err(|_| error)
    }

    #[test]
    fn sky_black_without_a_sky_level_is_an_error() {
        let run_with = |extra: &[&str], saved_level: f32| {
            let args = ["tlstack", "stack", "-i", "in", "-o", "out"];
            let Commands::Stack { dev, .. } = Cli::try_parse_from(args.iter().chain(extra)).unwrap().command else {
                unreachable!()
            };
            let mut develop = DevelopConfig { sky_level: saved_level, ..Default::default() };
            dev.apply_to(&mut develop);
            dev.check(&develop).map(|_| develop).map_err(|e| e.to_string())
        };
        let black = ["--dev-stretch", "40", "--dev-sky-black", "95"];
        assert!(run_with(&black, 0.0).unwrap_err().contains("--dev-sky-level"));
        let got = run_with(&black, 0.004).unwrap();
        assert!(got.enabled && (got.stretch, got.sky_black, got.sky_level) == (40.0, 80.0, 0.004));
        let given = [&black[..], &["--dev-sky-level", "0.003"]].concat();
        assert_eq!(run_with(&given, 0.0).unwrap().sky_level, 0.003);
        assert!(run_with(&black[..2], 0.0).is_ok());
    }

    #[test]
    fn flip_options_switch_on_what_the_preset_may_have_on_already() {
        for on in [false, true] {
            let mut preset = StackPreset::default();
            (preset.orientation.flip_h, preset.orientation.flip_v) = (on, on);
            let got = resolved("flip", &preset, &["--flip-h"]).unwrap().orientation;
            assert_eq!((got.flip_h, got.flip_v), (true, on));
            let got = resolved("flip", &preset, &["--flip-v"]).unwrap().orientation;
            assert_eq!((got.flip_h, got.flip_v), (on, true));
        }
    }

    #[test]
    fn meteor_only_leaves_out_the_video_of_the_preset() {
        let preset = StackPreset { enable_video: true, ..Default::default() };
        assert!(resolved("meteor", &preset, &[]).unwrap().enable_video);
        let got = resolved("meteor", &preset, &["--meteor-only"]).unwrap();
        assert!(!got.enable_video && !got.write_sequence && got.enable_meteor_tiff);
    }

    #[test]
    fn keep_meteors_is_refused_where_it_cannot_work() {
        let preset = StackPreset { window_size: 5, meteor_sensitivity: MeteorSensitivity::Low, ..Default::default() };
        let got = resolved("keep", &preset, &["--keep-meteors"]).unwrap();
        assert_eq!((got.keep_meteors, got.meteor_sensitivity), (true, MeteorSensitivity::Low));
        for (options, why) in [(&["--mode", "mean"][..], "Mean"), (&["--window", "2"][..], "at least 3 frames")] {
            let error = resolved("keep", &preset, &[&["--keep-meteors"], options].concat()).unwrap_err();
            assert!(error.contains("--keep-meteors") && error.contains(why), "{error}");
        }
        let single = StackPreset { output_mode: OutputMode::SingleImage, ..preset.clone() };
        assert!(resolved("keep", &single, &["--keep-meteors"]).unwrap_err().contains("--keep-meteors"));
        // A preset that asks for it does not stop the run.
        let kept = StackPreset { keep_meteors: true, ..preset };
        assert!(resolved("keep", &kept, &["--mode", "mean"]).unwrap().keep_meteors);
    }

    #[test]
    fn a_video_without_ffmpeg_stops_at_once() {
        let args = ["tlstack", "stack", "-i", "no_dir", "-o", "out", "--ffmpeg", "no/such/file"];
        let error = |extra: &[&str]| {
            run(Cli::try_parse_from(args.iter().chain(extra)).unwrap()).unwrap_err().to_string()
        };
        assert!(error(&["--video=a.mp4"]).contains("--ffmpeg"));
        assert!(!error(&[]).contains("--ffmpeg"), "nothing to encode");
    }

    #[test]
    fn a_single_image_preset_refuses_timelapse_options() {
        let preset = StackPreset { output_mode: OutputMode::SingleImage, ..Default::default() };
        assert!(resolved("single", &preset, &["--kappa", "3", "--format", "png16"]).is_ok());
        let error = resolved("single", &preset, &["--window", "5", "--anti-flicker"]).unwrap_err();
        assert!(error.contains("--window, --anti-flicker would"), "{error}");
        for option in ["--stride=2", "--edge=keep", "--video=a.mp4", "--meteor-tiff", "--meteor-only"] {
            let error = resolved("single", &preset, &[option]).unwrap_err();
            assert!(error.contains(option.split('=').next().unwrap()), "{error}");
            assert!(resolved("single", &StackPreset::default(), &[option]).is_ok(), "{option}");
        }
    }

    #[test]
    fn a_calibration_folder_without_frames_is_an_error() {
        let dir = std::env::temp_dir().join(format!("tlstack_cli_calibration_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(calibration_frames("--darks", None).unwrap().is_empty());

        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let empty = calibration_frames("--darks", Some(&dir)).unwrap_err().to_string();
        assert!(empty.contains("--darks") && empty.contains(&dir.display().to_string()), "{empty}");
        let missing = calibration_frames("--flats", Some(&dir.join("typo"))).unwrap_err().to_string();
        assert!(missing.contains("--flats") && missing.contains("typo"), "{missing}");

        std::fs::write(dir.join("dark_1.tif"), "").unwrap();
        assert_eq!(calibration_frames("--darks", Some(&dir)).unwrap(), [dir.join("dark_1.tif")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_window_solve_error() {
        let ws = WindowSolve {
            output_index: 1,
            center_frame: "f001.nef".into(),
            result: Err(SolveFailure {
                reason: "too few stars".into(),
                best_matches: 0,
                best_log_odds: 0.0,
                tried: 0,
                elapsed_ms: 0,
            }),
        };
        assert!(format_window_solve(&ws).contains("not solved (too few stars)"));
    }

    #[test]
    fn fits32_format_is_accepted() {
        assert!(matches!(FormatArg::from_str("fits32", true), Ok(FormatArg::Fits32)));
    }

    #[test]
    fn crop_argument() {
        use tlstack_core::PxRect;
        assert_eq!("16:9".parse(), Ok(CropArg::Ratio(16, 9)));
        assert_eq!("10,20,300,200".parse(), Ok(CropArg::Pixels(10, 20, 300, 200)));
        assert_eq!("none".parse(), Ok(CropArg::None));
        for bad in ["", "16:0", "1,2,3", "0,0,0,5", "a:b"] {
            assert!(bad.parse::<CropArg>().is_err(), "{bad}");
        }
        let sensor = (6000, 4000);
        let turned = Orientation::from_degrees_and_flips(90, false, false);
        let px = |arg: CropArg| arg.to_crop(sensor, turned).unwrap().pixels(sensor, turned);
        assert_eq!(px(CropArg::Pixels(10, 20, 300, 200)), Some(PxRect { x: 10, y: 20, w: 300, h: 200 }));
        assert_eq!(px(CropArg::Ratio(4, 5)), Some(PxRect { x: 0, y: 500, w: 4000, h: 5000 }));
        assert_eq!(px(CropArg::None), None);
        // The turned frame is 4000 px wide.
        assert!(CropArg::Pixels(3900, 0, 200, 200).to_crop(sensor, turned).is_err());
        assert!(CropArg::Pixels(u32::MAX, 0, 200, 200).to_crop(sensor, turned).is_err());
        assert!(CropArg::Pixels(0, 0, 32, 200).to_crop(sensor, turned).is_err(), "below the smallest crop");
    }

    #[test]
    fn stack_refuses_to_overwrite_source_photos() {
        let dir = std::env::temp_dir().join(format!("tlstack_cli_no_overwrite_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = LinearImage::new_zeroed(64, 48);
        let mut paths = Vec::new();
        let mut before = Vec::new();
        for i in 0..3 {
            let p = dir.join(format!("IMG_{:05}.tif", i + 1));
            save_image(&img, &p, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
            before.push(std::fs::read(&p).unwrap());
            paths.push(p);
        }
        let d = dir.to_string_lossy().into_owned();
        let err = run(Cli::try_parse_from(["tlstack", "stack", "-i", &d, "-o", &d, "--prefix", "IMG_"]).unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("source photo"), "{err}");
        for (p, bytes) in paths.iter().zip(&before) {
            assert_eq!(&std::fs::read(p).unwrap(), bytes);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
