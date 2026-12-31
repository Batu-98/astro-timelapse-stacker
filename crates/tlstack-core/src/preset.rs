use crate::align::AlignConfig;
use crate::astro::AstroConfig;
use crate::rc_astro::RcAstroSettings;
use crate::develop::DevelopConfig;
use crate::keyframes::KeyframeConfig;
use crate::flicker::FlickerConfig;
use crate::compute::ComputeSettings;
use crate::error::{Result, TlError};
use crate::io::{
    InputColorSpace, OutputFormat, OutputGamma, VideoAspect, VideoCodec, VideoFitMode,
    VideoQuality, VideoResolution,
};
use crate::meteor::{MeteorCoordMode, MeteorExportConfig, MeteorSensitivity};
use crate::pipeline::{EdgeHandling, PassthroughConfig, StackConfig, VideoExportConfig};
use crate::single_image::{SingleImageConfig, DEFAULT_SINGLE_IMAGE_STEM};
use crate::stack::{GroundMode, StackMode, StackParams};
use crate::stars::StarDetectConfig;
use crate::transform::Orientation;
use crate::watermark::WatermarkConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Result of loading a preset TOML file with explicit-field presence metadata.
#[derive(Clone, Debug)]
pub struct LoadedPresetFile {
    pub preset: StackPreset,
    pub has_orientation: bool,
    pub has_watermark: bool,
    pub has_develop: bool,
}

/// Flat representation of `StackMode` for safe TOML serialization without sub-tables.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PresetStackMode {
    #[default]
    KappaSigma,
    Mean,
    Median,
}

/// What a run produces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputMode {
    /// One output per window: image sequence, video and meteor layers.
    #[default]
    Timelapse,
    /// One image stacked from every frame.
    SingleImage,
}

/// Flat, human-editable TOML preset storing all `StackConfig` & video export settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackPreset {
    pub name: String,
    pub window_size: usize,
    pub stride: usize,
    pub edge_handling: EdgeHandling,
    pub stack_mode: PresetStackMode,
    pub kappa: f32,
    pub ground_mode: GroundMode,
    pub bright_outlier_guard_n2: bool,
    pub normalize_sky_brightness: bool,
    pub mask_feather_px: f32,
    pub enable_local_mesh: bool,
    pub ransac_inlier_px: f32,
    pub mesh_inlier_px: f32,
    pub mesh_cols: usize,
    pub mesh_rows: usize,
    pub star_threshold_sigma: f32,
    pub star_max_stars: usize,
    pub star_min_mask_alpha: f32,
    pub enable_hot_pixel: bool,
    pub hot_pixel_sigma: f32,
    pub input_color: InputColorSpace,
    pub output_format: OutputFormat,
    pub output_gamma: OutputGamma,
    pub exposure_stops: f32,
    pub output_mode: OutputMode,
    pub single_image_filename: String,
    pub write_sequence: bool,
    pub output_prefix: String,
    pub enable_video: bool,
    pub video_codec: VideoCodec,
    pub video_fps: u32,
    pub video_filename: String,
    pub video_aspect: VideoAspect,
    pub video_fit_mode: VideoFitMode,
    pub video_quality: VideoQuality,
    pub enable_meteor_tiff: bool,
    pub meteor_sensitivity: MeteorSensitivity,
    /// Add each meteor back to one stacked frame, found with `meteor_sensitivity`.
    pub keep_meteors: bool,
    pub meteor_align_to_ref: bool,
    pub meteor_filename: String,
    pub orientation: Orientation,
    pub watermark: WatermarkConfig,
    pub passthrough: PassthroughConfig,
    pub flicker: FlickerConfig,
    pub astro: AstroConfig,
    pub develop: DevelopConfig,
    /// The program itself is a setting of the computer and not part of a preset.
    pub rc_astro: RcAstroSettings,
    /// Spread metadata exposure steps into ramps (Holy Grail). Keyframes themselves belong
    /// to one sequence and live in its `.tlstack.xml` sidecar, not in a preset.
    pub exif_compensation: bool,
    /// Video resolution preset (placed after scalar fields so `Custom { width, height }`
    /// serializes cleanly as a TOML table).
    pub video_resolution: VideoResolution,
}

impl Default for StackPreset {
    fn default() -> Self {
        let cfg = StackConfig::default();
        Self::from_stack_config("Default", &cfg)
    }
}

impl StackPreset {
    /// Convert a `StackConfig` into a flat `StackPreset`.
    pub fn from_stack_config(name: impl Into<String>, cfg: &StackConfig) -> Self {
        let (stack_mode, kappa) = match cfg.stack.mode {
            StackMode::KappaSigma { kappa } => (PresetStackMode::KappaSigma, kappa),
            StackMode::Mean => (PresetStackMode::Mean, 2.5),
            StackMode::Median => (PresetStackMode::Median, 2.5),
        };
        let (enable_hot_pixel, hot_pixel_sigma) = match cfg.hot_pixel_sigma {
            Some(s) if s > 0.0 => (true, s),
            _ => (false, 5.0),
        };
        let (
            enable_video,
            video_codec,
            video_fps,
            video_filename,
            video_resolution,
            video_aspect,
            video_fit_mode,
            video_quality,
        ) = match &cfg.video_export {
            Some(v) => {
                let fname = v
                    .output_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("timelapse_stacked.mp4")
                    .to_string();
                (
                    true,
                    v.codec,
                    v.fps.max(1),
                    fname,
                    v.resolution,
                    v.aspect,
                    v.fit_mode,
                    v.quality,
                )
            }
            None => (
                false,
                VideoCodec::H264Mp4,
                24,
                "timelapse_stacked.mp4".to_string(),
                VideoResolution::Original,
                VideoAspect::Original,
                VideoFitMode::Crop,
                VideoQuality::High,
            ),
        };
        let (enable_meteor_tiff, meteor_sensitivity, meteor_align_to_ref, meteor_filename) =
            match &cfg.meteor_export {
                Some(m) => {
                    let fname = m
                        .output_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("meteors_layers.tif")
                        .to_string();
                    let align_ref = matches!(m.coord_mode, MeteorCoordMode::AlignedToReference { .. });
                    (true, m.sensitivity, align_ref, fname)
                }
                None => (
                    false,
                    cfg.keep_meteors.unwrap_or_default(),
                    false,
                    "meteors_layers.tif".to_string(),
                ),
            };
        Self {
            name: name.into(),
            window_size: cfg.window_size,
            stride: cfg.stride,
            edge_handling: cfg.edge_handling,
            stack_mode,
            kappa,
            ground_mode: cfg.stack.ground_mode,
            bright_outlier_guard_n2: cfg.stack.bright_outlier_guard_n2,
            normalize_sky_brightness: cfg.stack.normalize_sky_brightness,
            mask_feather_px: cfg.mask_feather_px,
            enable_local_mesh: cfg.align.enable_local_mesh,
            ransac_inlier_px: cfg.align.ransac_inlier_px,
            mesh_inlier_px: cfg.align.mesh_inlier_px,
            mesh_cols: cfg.align.mesh_cols,
            mesh_rows: cfg.align.mesh_rows,
            star_threshold_sigma: cfg.star_detect.threshold_sigma,
            star_max_stars: cfg.star_detect.max_stars,
            star_min_mask_alpha: cfg.star_detect.min_mask_alpha,
            enable_hot_pixel,
            hot_pixel_sigma,
            input_color: cfg.input_color,
            output_format: cfg.output_format,
            output_gamma: cfg.output_gamma,
            exposure_stops: cfg.exposure_stops,
            output_mode: match cfg.single_image {
                Some(_) => OutputMode::SingleImage,
                None => OutputMode::Timelapse,
            },
            single_image_filename: cfg
                .single_image
                .as_ref()
                .map_or(DEFAULT_SINGLE_IMAGE_STEM, |s| s.file_stem.as_str())
                .to_string(),
            write_sequence: cfg.write_sequence,
            output_prefix: cfg.output_prefix.clone(),
            enable_video,
            video_codec,
            video_fps,
            video_filename,
            video_aspect,
            video_fit_mode,
            video_quality,
            enable_meteor_tiff,
            meteor_sensitivity,
            keep_meteors: cfg.keep_meteors.is_some(),
            meteor_align_to_ref,
            meteor_filename,
            orientation: cfg.orientation,
            watermark: cfg.watermark.clone(),
            passthrough: cfg.passthrough,
            flicker: cfg.flicker,
            astro: cfg.astro,
            rc_astro: cfg.rc_astro,
            develop: cfg.develop.clone(),
            exif_compensation: cfg.keyframes.exif_compensation,
            video_resolution,
        }
    }

    /// Resolve this preset into a `StackConfig`, placing any enabled video inside `output_dir`
    /// (unless `video_filename` is already an absolute path).
    pub fn to_stack_config(&self, output_dir: Option<&Path>) -> StackConfig {
        let mode = match self.stack_mode {
            PresetStackMode::KappaSigma => StackMode::KappaSigma { kappa: self.kappa },
            PresetStackMode::Mean => StackMode::Mean,
            PresetStackMode::Median => StackMode::Median,
        };
        let video_export = if self.enable_video {
            let mut raw_name = self.video_filename.trim().to_string();
            if raw_name.is_empty() {
                raw_name = "timelapse_stacked.mp4".to_string();
            }
            if self.video_codec == VideoCodec::ProRes422Hq && !raw_name.ends_with(".mov") {
                raw_name = format!("{}.mov", raw_name.trim_end_matches(".mp4"));
            }
            let p = PathBuf::from(&raw_name);
            let resolved_path = if p.is_absolute() {
                Some(p)
            } else {
                output_dir.map(|dir| dir.join(p))
            };
            resolved_path.map(|output_path| VideoExportConfig {
                output_path,
                fps: self.video_fps.max(1),
                codec: self.video_codec,
                resolution: self.video_resolution,
                aspect: self.video_aspect,
                fit_mode: self.video_fit_mode,
                quality: self.video_quality,
            })
        } else {
            None
        };

        let meteor_export = if self.enable_meteor_tiff {
            let mut raw_name = self.meteor_filename.trim().to_string();
            if raw_name.is_empty() {
                raw_name = "meteors_layers.tif".to_string();
            }
            let lower = raw_name.to_ascii_lowercase();
            if !lower.ends_with(".tif") && !lower.ends_with(".tiff") {
                raw_name.push_str(".tif");
            }
            let p = PathBuf::from(&raw_name);
            let resolved_path = if p.is_absolute() {
                Some(p)
            } else {
                output_dir.map(|dir| dir.join(p))
            };
            resolved_path.map(|output_path| MeteorExportConfig {
                output_path,
                sensitivity: self.meteor_sensitivity,
                coord_mode: if self.meteor_align_to_ref {
                    MeteorCoordMode::AlignedToReference {
                        ref_frame_index: None,
                    }
                } else {
                    MeteorCoordMode::Original
                },
            })
        } else {
            None
        };

        StackConfig {
            window_size: self.window_size,
            stride: self.stride,
            edge_handling: self.edge_handling,
            align: AlignConfig {
                enable_local_mesh: self.enable_local_mesh,
                ransac_inlier_px: self.ransac_inlier_px,
                mesh_inlier_px: self.mesh_inlier_px,
                mesh_cols: self.mesh_cols,
                mesh_rows: self.mesh_rows,
            },
            star_detect: StarDetectConfig {
                threshold_sigma: self.star_threshold_sigma,
                max_stars: self.star_max_stars,
                min_mask_alpha: self.star_min_mask_alpha,
            },
            stack: StackParams {
                mode,
                ground_mode: self.ground_mode,
                bright_outlier_guard_n2: self.bright_outlier_guard_n2,
                normalize_sky_brightness: self.normalize_sky_brightness,
                match_reference: false,
            },
            mask_feather_px: self.mask_feather_px,
            hot_pixel_sigma: if self.enable_hot_pixel && self.hot_pixel_sigma > 0.0 {
                Some(self.hot_pixel_sigma)
            } else {
                None
            },
            input_color: self.input_color,
            output_format: self.output_format,
            output_gamma: self.output_gamma,
            exposure_stops: self.exposure_stops,
            write_sequence: self.write_sequence,
            output_prefix: self.output_prefix.clone(),
            video_export,
            meteor_export,
            keep_meteors: self.keep_meteors.then_some(self.meteor_sensitivity),
            found_scan_mask: None,
            single_image: (self.output_mode == OutputMode::SingleImage).then(|| {
                SingleImageConfig {
                    ref_index: None,
                    file_stem: self.single_image_filename.clone(),
                    allow_parts: false,
                }
            }),
            orientation: self.orientation,
            watermark: self.watermark.clone(),
            compute: ComputeSettings::default(),
            passthrough: self.passthrough,
            flicker: self.flicker,
            astro: self.astro,
            develop: self.develop.clone(),
            keyframes: KeyframeConfig {
                exif_compensation: self.exif_compensation,
                keyframes: Vec::new(),
            },
            // Mask layers belong to a sequence and live in its sidecar.
            masks: crate::masks::MaskStack::default(),
            crop: Default::default(),
            plate_solve: None,
            rc_astro: self.rc_astro,
            rc_astro_exe: None,
            ffmpeg_exe: None,
        }
    }

    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self)
            .map_err(|e| TlError::InvalidConfig(format!("Failed to serialize preset TOML: {e}")))
    }

    pub fn from_toml_str(s: &str) -> Result<Self> {
        toml::from_str(s)
            .map_err(|e| TlError::InvalidConfig(format!("Failed to parse preset TOML: {e}")))
    }

    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let body = self.to_toml_string()?;
        std::fs::write(path, body)?;
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Self> {
        let body = std::fs::read_to_string(path)?;
        Self::from_toml_str(&body)
    }

    /// Load a preset TOML file and also report whether `orientation` and `watermark`
    /// were explicitly present in the file (so GUI preset loading only overwrites them when set).
    pub fn load_from_file_detailed(path: &Path) -> Result<LoadedPresetFile> {
        let body = std::fs::read_to_string(path)?;
        let raw: toml::Value = toml::from_str(&body)
            .map_err(|e| TlError::InvalidConfig(format!("Failed to parse preset TOML: {e}")))?;
        let has_orientation = raw.get("orientation").is_some();
        let has_watermark = raw.get("watermark").is_some();
        let has_develop = raw.get("develop").is_some() || raw.get("exif_compensation").is_some();
        let preset = Self::from_toml_str(&body)?;
        Ok(LoadedPresetFile {
            preset,
            has_orientation,
            has_watermark,
            has_develop,
        })
    }

    /// Compare two presets on stacking/output settings only, ignoring session-local
    /// `orientation` and `watermark` so rotating or toggling a watermark does not mark
    /// the selected stacking preset as modified.
    pub fn same_stacking_settings(&self, other: &Self) -> bool {
        let mut a = self.clone();
        let mut b = other.clone();
        a.orientation = Orientation::IDENTITY;
        b.orientation = Orientation::IDENTITY;
        a.watermark = WatermarkConfig::default();
        b.watermark = WatermarkConfig::default();
        // The develop look belongs to a sequence (it lives in the sidecar), like orientation.
        a.develop = DevelopConfig::default();
        b.develop = DevelopConfig::default();
        a.exif_compensation = false;
        b.exif_compensation = false;
        a == b
    }

    /// Built-in presets tailored for common night-sky timelapse workflows.
    pub fn builtin_presets() -> Vec<StackPreset> {
        vec![
            StackPreset {
                name: "Milky Way Smooth (N=5, Sigma)".to_string(),
                window_size: 5,
                stride: 1,
                stack_mode: PresetStackMode::KappaSigma,
                kappa: 2.5,
                ground_mode: GroundMode::WindowStack,
                ..Default::default()
            },
            StackPreset {
                name: "Fast 2-Frame Clean (N=2, Mean)".to_string(),
                window_size: 2,
                stride: 1,
                stack_mode: PresetStackMode::Mean,
                ground_mode: GroundMode::WindowStack,
                ..Default::default()
            },
            StackPreset {
                name: "Windy Foreground (N=5, Ref Ground)".to_string(),
                window_size: 5,
                stride: 1,
                stack_mode: PresetStackMode::KappaSigma,
                kappa: 2.5,
                ground_mode: GroundMode::ReferenceOnly,
                ..Default::default()
            },
            StackPreset {
                name: "10-bit HEVC Video Only (N=5)".to_string(),
                window_size: 5,
                stride: 1,
                stack_mode: PresetStackMode::KappaSigma,
                kappa: 2.5,
                ground_mode: GroundMode::WindowStack,
                output_gamma: OutputGamma::Rec709,
                write_sequence: false,
                enable_video: true,
                video_codec: VideoCodec::Hevc10Mp4,
                video_fps: 24,
                video_filename: "timelapse_stacked.mp4".to_string(),
                ..Default::default()
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_preset_loads_as_timelapse() {
        let old = StackPreset::from_toml_str("name = \"Old\"\nwindow_size = 5").unwrap();
        assert_eq!(old.output_mode, OutputMode::Timelapse);
        assert_eq!(old.single_image_filename, "stack_single");
        assert!(old.to_stack_config(None).single_image.is_none());
        assert!(!old.rc_astro.is_active() && old.to_stack_config(None).rc_astro_exe.is_none());
    }

    #[test]
    fn old_presets_with_a_threshold_still_load() {
        let old = "name = \"Old\"\n[astro]\nstar_shape_enabled = true\nstar_shape_strength = 0.8\nstar_shape_threshold = 0.15";
        let old = StackPreset::from_toml_str(old).unwrap();
        assert!(old.astro.star_shape_enabled);
        assert_eq!(old.astro.star_shape_strength, 0.8, "the saved strength is kept");
        assert_eq!(StackPreset::default().astro.star_shape_strength, 1.0);
    }

    #[test]
    fn single_image_preset_round_trip() {
        let preset = StackPreset {
            output_mode: OutputMode::SingleImage,
            single_image_filename: "milky way.tif".into(),
            enable_video: true,
            video_resolution: VideoResolution::Custom { width: 640, height: 480 },
            rc_astro: RcAstroSettings { nxt_enabled: true, nxt_denoise: 0.4, ..Default::default() },
            ..Default::default()
        };
        let toml = preset.to_toml_string().unwrap();
        assert_eq!(StackPreset::from_toml_str(&toml).unwrap(), preset);

        let cfg = preset.to_stack_config(Some(Path::new("/tmp/out")));
        let single = cfg.single_image.clone().expect("single image mode");
        assert_eq!((single.ref_index, single.file_stem.as_str()), (None, "milky way.tif"));
        assert!(cfg.video_export.is_some(), "timelapse outputs keep their settings");
        let back = StackPreset::from_stack_config("x", &cfg);
        assert_eq!(back.output_mode, OutputMode::SingleImage);
        assert_eq!(back.single_image_filename, "milky way.tif");
    }

    #[test]
    fn keep_meteors_goes_through_a_preset_with_its_sensitivity() {
        for enable_meteor_tiff in [false, true] {
            let preset = StackPreset {
                keep_meteors: true,
                meteor_sensitivity: MeteorSensitivity::High,
                enable_meteor_tiff,
                ..Default::default()
            };
            let toml = preset.to_toml_string().unwrap();
            assert_eq!(StackPreset::from_toml_str(&toml).unwrap(), preset);
            let cfg = preset.to_stack_config(Some(Path::new("/tmp/out")));
            assert_eq!(cfg.keep_meteors, Some(MeteorSensitivity::High));
            let back = StackPreset::from_stack_config("x", &cfg);
            assert_eq!((back.keep_meteors, back.meteor_sensitivity), (true, MeteorSensitivity::High));
        }
    }

    #[test]
    fn test_preset_toml_roundtrip_and_partial_defaults() {
        let presets = StackPreset::builtin_presets();
        assert_eq!(presets.len(), 4);
        for p in &presets {
            let s = p.to_toml_string().expect("serialize preset");
            let parsed = StackPreset::from_toml_str(&s).expect("parse preset");
            assert_eq!(p, &parsed);
        }

        let partial = r#"
            name = "Custom Night"
            window_size = 7
            enable_video = true
            video_codec = "ProRes422Hq"
            enable_meteor_tiff = true
            meteor_sensitivity = "High"
            meteor_align_to_ref = true
            meteor_filename = "perseids.tif"
        "#;
        let parsed = StackPreset::from_toml_str(partial).expect("parse partial TOML");
        assert_eq!(parsed.name, "Custom Night");
        assert_eq!(parsed.window_size, 7);
        assert_eq!(parsed.stride, 1);
        let cfg = parsed.to_stack_config(Some(Path::new("/tmp/out")));
        assert_eq!(cfg.window_size, 7);
        let v = cfg.video_export.expect("video enabled");
        assert!(v.output_path.ends_with("timelapse_stacked.mov"));
        let m = cfg.meteor_export.expect("meteor enabled");
        assert!(m.output_path.ends_with("perseids.tif"));
        assert_eq!(m.sensitivity, MeteorSensitivity::High);
        assert!(!parsed.keep_meteors && cfg.keep_meteors.is_none(), "older presets do not have it");
        assert!(matches!(
            m.coord_mode,
            MeteorCoordMode::AlignedToReference { ref_frame_index: None }
        ));

        // Verify custom video resolution, aspect, fit, and quality round-trip cleanly in TOML.
        let custom_vid = StackPreset {
            enable_video: true,
            video_resolution: VideoResolution::Custom {
                width: 1920,
                height: 1200,
            },
            video_aspect: VideoAspect::Vertical9x16,
            video_fit_mode: VideoFitMode::Fit,
            video_quality: VideoQuality::Archival,
            ..Default::default()
        };
        let toml_s = custom_vid.to_toml_string().expect("serialize custom video preset");
        let parsed_custom = StackPreset::from_toml_str(&toml_s).expect("parse custom video preset");
        assert_eq!(custom_vid, parsed_custom);
    }
}
