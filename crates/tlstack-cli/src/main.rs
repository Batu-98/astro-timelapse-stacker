use clap::{Parser, Subcommand, ValueEnum};
use indicatif::{ProgressBar, ProgressStyle};
use std::path::PathBuf;
use std::process::ExitCode;
use tlstack_core::synthetic::{generate_synthetic_sequence, SyntheticSceneConfig};
use tlstack_core::{
    decode_frame, discover_frames_in_dir, load_watermark_preset, process_sequence,
    count_exif_steps, import_xmp_sequence, read_frame_meta, read_sequence_meta, relative_ev,
    resolve_optics, save_image, ComputeMode, DevelopConfig, EdgeHandling, FrameMeta, Sidecar,
    GroundMode, InputColorSpace, OpticsOverride, PassthroughMode, MeteorCoordMode, MeteorExportConfig, MeteorSensitivity,
    Orientation, OutputFormat, OutputGamma, PerformanceProfile, PresetStackMode, SkyMask,
    StackPreset, VideoAspect, VideoCodec, VideoExportConfig, VideoFitMode, VideoQuality,
    VideoResolution, WatermarkAnchor,
};

/// Develop stage options of `stack`. Any `--dev-*` value switches the stage on.
#[derive(clap::Args, Clone, Debug, Default)]
struct DevelopArgs {
    /// White balance shift -100..100 (positive is warmer)
    #[arg(long, allow_hyphen_values = true)]
    dev_temperature: Option<f32>,
    /// Green / magenta shift -100..100 (positive is more magenta)
    #[arg(long, allow_hyphen_values = true)]
    dev_tint: Option<f32>,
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
    #[arg(long)]
    no_sidecar: bool,

    /// Import Lightroom / Camera Raw .xmp sidecars found next to the frames (read only)
    #[arg(long)]
    import_xmp: bool,

    /// Write the develop settings, keyframes and mask layers in effect to `sequence.tlstack.xml` in the input folder
    #[arg(long)]
    save_sidecar: bool,

    /// Enable star shape correction (round elongated stars) with this strength 0.0..1.0
    #[arg(long)]
    star_shape: Option<f32>,

    /// Ellipticity (1 - short/long axis) from which a star is corrected, 0.05..0.6 [default: 0.15]
    #[arg(long)]
    star_shape_threshold: Option<f32>,
}

impl DevelopArgs {
    /// Copy every value given on the command line into `develop`.
    fn apply_to(&self, develop: &mut DevelopConfig) {
        let limit = |v: f32| v.clamp(-100.0, 100.0);
        type Field<'a> = (Option<f32>, &'a mut f32, fn(f32) -> f32);
        let fields: [Field<'_>; 13] = [
            (self.dev_temperature, &mut develop.temperature, limit),
            (self.dev_tint, &mut develop.tint, limit),
            (self.dev_exposure, &mut develop.exposure, |v| v.clamp(-5.0, 5.0)),
            (self.dev_contrast, &mut develop.contrast, limit),
            (self.dev_highlights, &mut develop.highlights, limit),
            (self.dev_shadows, &mut develop.shadows, limit),
            (self.dev_whites, &mut develop.whites, limit),
            (self.dev_blacks, &mut develop.blacks, limit),
            (self.dev_texture, &mut develop.texture, limit),
            (self.dev_clarity, &mut develop.clarity, limit),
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

        /// Number of consecutive frames to stack per output frame (>= 2, default: 3)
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
        #[arg(long)]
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
        #[arg(long)]
        exposure: Option<f32>,

        /// Output filename prefix (default: stacked_)
        #[arg(long)]
        prefix: Option<String>,

        /// Optional direct FFmpeg video output path (e.g. out.mp4 or out.mov)
        #[arg(long)]
        video: Option<PathBuf>,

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

        /// Meteor trail detection sensitivity (default: medium)
        #[arg(long, value_enum)]
        meteor_sensitivity: Option<MeteorSensitivityArg>,

        /// Coordinate space for extracted meteor layers (default: original)
        #[arg(long, value_enum)]
        meteor_align: Option<MeteorAlignArg>,

        /// 0-based anchor frame index when --meteor-align=reference (default: middle frame)
        #[arg(long)]
        meteor_ref_frame: Option<usize>,

        /// Shorthand: scan for meteor trails without writing stacked sequence frames
        #[arg(long)]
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

        /// Enable chroma denoise with this strength 0.0..1.0
        #[arg(long)]
        chroma_denoise: Option<f32>,

        #[command(flatten)]
        dev: DevelopArgs,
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
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> tlstack_core::Result<()> {
    match cli.command {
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
            Ok(())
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
            Ok(())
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
            fps,
            codec,
            video_resolution,
            video_aspect,
            video_fit,
            video_quality,
            no_sequence,
            meteor_tiff,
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
            chroma_denoise,
            dev,
        } => {
            let mut active_preset = match preset {
                Some(ref p) => StackPreset::load_from_file(p)?,
                None => StackPreset::default(),
            };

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
            if let Some(ms) = meteor_sensitivity {
                active_preset.meteor_sensitivity = match ms {
                    MeteorSensitivityArg::Low => MeteorSensitivity::Low,
                    MeteorSensitivityArg::Medium => MeteorSensitivity::Medium,
                    MeteorSensitivityArg::High => MeteorSensitivity::High,
                };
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
                active_preset.orientation.toggle_flip_h();
            }
            if flip_v {
                active_preset.orientation.toggle_flip_v();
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
            if let Some(v) = dev.star_shape_threshold {
                active_preset.astro.star_shape_threshold = v.clamp(0.05, 0.6);
            }
            if let Some(v) = star_reduction {
                active_preset.astro.star_reduction_enabled = true;
                active_preset.astro.star_reduction_strength = v.clamp(0.0, 1.0);
            }
            if star_color_calibration {
                active_preset.astro.color_calibration_enabled = true;
            }
            if let Some(v) = chroma_denoise {
                active_preset.astro.chroma_denoise_enabled = true;
                active_preset.astro.chroma_denoise_strength = v.clamp(0.0, 1.0);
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

            let frames = discover_frames_in_dir(&input)?;
            if frames.is_empty() {
                return Err(tlstack_core::TlError::InvalidConfig(format!(
                    "No supported RAW/TIFF/PNG/JPEG images found in {}",
                    input.display()
                )));
            }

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
            if dev.holy_grail {
                cfg.keyframes.exif_compensation = true;
            }
            if cfg.keyframes.exif_compensation {
                let steps = count_exif_steps(&relative_ev(&read_sequence_meta(&frames)));
                println!("Holy Grail: {steps} exposure step(s) found in the metadata");
            }
            if dev.save_sidecar {
                let side = Sidecar {
                    develop: cfg.develop.clone(),
                    keyframes: cfg.keyframes.clone(),
                    masks: cfg.masks.clone(),
                };
                println!("Saved sidecar to {}", side.save_for_dir(&input)?.display());
            }
            let dark_paths = match darks {
                Some(d) => discover_frames_in_dir(&d)?,
                None => Vec::new(),
            };
            let flat_paths = match flats {
                Some(f) => discover_frames_in_dir(&f)?,
                None => Vec::new(),
            };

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
                    println!(
                        "Meteor scan: 0 trails detected across {} frames (no TIFF written).",
                        mr.scanned_frames
                    );
                }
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
            Ok(())
        }
    }
}
