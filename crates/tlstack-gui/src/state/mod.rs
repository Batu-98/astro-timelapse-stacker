use crate::prelude::*;

mod recent;
pub(crate) use recent::*;

/// Schema version of `PersistedGuiState` used for one-time setting migrations.
/// - `0`: pre-v0.5.0 state (where hidden `compute_mode` defaulted to `Cpu`).
/// - `1`: v0.5.0+ state (`AutoFastest` default; explicit `Cpu` choices are preserved).
pub(crate) const CURRENT_SETTINGS_VERSION: u32 = 1;

/// How the sky / ground mask is shown and painted (Program Settings).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MaskOverlayStyle {
    /// Strength of the tint over the photo, in percent (`0` hides it, `100` covers it).
    pub(crate) opacity_pct: f32,
    /// Tint colour (sRGB).
    pub(crate) color: [u8; 3],
    /// Tint and paint the ground instead of the sky.
    pub(crate) paint_ground: bool,
}

impl Default for MaskOverlayStyle {
    fn default() -> Self {
        Self { opacity_pct: 14.0, color: [56, 189, 248], paint_ground: false }
    }
}

impl MaskOverlayStyle {
    /// Alpha (`0..=255`) of the tint where the highlighted region is fully covered.
    pub(crate) fn max_alpha(&self) -> f32 {
        self.opacity_pct.clamp(0.0, 100.0) * 2.55
    }

    /// Mask weight (`0..=1`) of the region that is highlighted and painted: sky, or ground
    /// when `paint_ground` is on.
    pub(crate) fn highlighted(&self, sky_alpha: f32) -> f32 {
        if self.paint_ground {
            1.0 - sky_alpha
        } else {
            sky_alpha
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersistedGuiState {
    pub(crate) settings_version: u32,
    pub(crate) preset: StackPreset,
    pub(crate) preview_exposure: f32,
    pub(crate) show_stars_overlay: bool,
    pub(crate) show_mask_overlay: bool,
    pub(crate) mask_overlay: MaskOverlayStyle,
    pub(crate) show_frames_panel: bool,
    pub(crate) meteor_use_current_ref: bool,
    pub(crate) brush_radius_norm: f32,
    pub(crate) last_input_dir: Option<PathBuf>,
    pub(crate) last_output_dir: Option<PathBuf>,
    pub(crate) last_dark_dir: Option<PathBuf>,
    pub(crate) last_flat_dir: Option<PathBuf>,
    pub(crate) theme: crate::ui::theme::ThemeChoice,
    pub(crate) open_section: Option<crate::panels::sidebar::Section>,
    pub(crate) recent: RecentList,
    /// Preset the settings were last applied from, so the "modified" mark survives a restart.
    pub(crate) baseline_preset: Option<StackPreset>,
    /// Performance profile, thread override, proxy size and StageCache budget.
    pub(crate) compute: ComputeSettings,
    /// Automatic debounced proxy preview updates when controls change.
    pub(crate) auto_preview: bool,
    /// Manual focal length / pixel pitch for lenses and cameras that report none.
    pub(crate) optics_override: OpticsOverride,
    /// Session-local non-destructive orientation preserved across restarts, preset changes, and Reset.
    pub(crate) orientation: Orientation,
    /// Session-local watermark settings preserved across restarts, preset changes, and Reset.
    pub(crate) watermark: WatermarkConfig,
    /// User-chosen star catalog folder (`None` = automatic lookup).
    #[serde(default)]
    pub(crate) catalog_path: Option<PathBuf>,
    /// Whether the user accepted the star catalog data licence dialog.
    #[serde(default)]
    pub(crate) catalog_licence_accepted: bool,
    /// The user answered the offer to download the star catalog; it is made only once.
    #[serde(default)]
    pub(crate) catalog_offer_answered: bool,
    /// Allow the user's own RC Astro tools. Off by default, also when they are installed.
    #[serde(default)]
    pub(crate) rc_astro_on: bool,
    /// User-chosen `rc-astro` program (`None` = automatic lookup).
    #[serde(default)]
    pub(crate) rc_astro_path: Option<PathBuf>,
    /// User-chosen `ffmpeg` program (`None` = automatic lookup).
    #[serde(default)]
    pub(crate) ffmpeg_path: Option<PathBuf>,
}

impl Default for PersistedGuiState {
    fn default() -> Self {
        Self {
            settings_version: 0,
            preset: StackPreset::default(),
            preview_exposure: 0.0,
            show_stars_overlay: false,
            show_mask_overlay: true,
            mask_overlay: MaskOverlayStyle::default(),
            show_frames_panel: true,
            meteor_use_current_ref: false,
            brush_radius_norm: 0.05,
            last_input_dir: None,
            last_output_dir: None,
            last_dark_dir: None,
            last_flat_dir: None,
            theme: crate::ui::theme::ThemeChoice::System,
            open_section: Some(crate::panels::sidebar::Section::Sequence),
            recent: RecentList::default(),
            baseline_preset: None,
            compute: ComputeSettings::default(),
            auto_preview: true,
            optics_override: OpticsOverride::default(),
            orientation: Orientation::IDENTITY,
            watermark: WatermarkConfig::default(),
            catalog_path: None,
            catalog_licence_accepted: false,
            catalog_offer_answered: false,
            rc_astro_on: false,
            rc_astro_path: None,
            ffmpeg_path: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewViewMode {
    Original,
    Split,
    Stacked,
}

#[derive(Clone)]
pub(crate) struct BatchJob {
    pub(crate) label: String,
    pub(crate) input_dir: PathBuf,
    pub(crate) input_frames: Vec<PathBuf>,
    pub(crate) output_dir: PathBuf,
    pub(crate) dark_frames: Vec<PathBuf>,
    pub(crate) flat_frames: Vec<PathBuf>,
    pub(crate) sky_mask: Option<SkyMask>,
    pub(crate) cfg: StackConfig,
}

pub(crate) struct QueueSummary {
    pub(crate) jobs_completed: usize,
    pub(crate) total_output_frames: usize,
    pub(crate) total_meteor_layers: usize,
    pub(crate) elapsed_secs: f64,
    pub(crate) alignment_failures: usize,
    pub(crate) peak_rss_mb: Option<f64>,
    /// Jobs left out because they did not fit in memory: one line each.
    pub(crate) skipped: Vec<String>,
    /// Single images whose reference frame had too few stars to align the others, and jobs whose
    /// star shapes could not be corrected: one line each.
    pub(crate) remarks: Vec<String>,
}

/// Files that the run the user asked for would write over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OverwriteQuestion {
    /// Every file at risk, in the order they are written.
    pub(crate) files: Vec<PathBuf>,
    /// How many of them exist now, and how many are written by more than one queued job.
    pub(crate) existing: usize,
    pub(crate) shared: usize,
    /// The question is about the queue, not the current sequence.
    pub(crate) queue: bool,
}

/// A single image stack that needs more memory than is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryShortfall {
    pub(crate) frames: usize,
    pub(crate) required_mb: u64,
    pub(crate) available_mb: u64,
    /// Temporary disk space for processing in parts, and what the output drive has.
    pub(crate) disk_mb: u64,
    pub(crate) free_disk_mb: Option<u64>,
    /// What the user was about to do.
    pub(crate) then: AfterMemoryDialog,
}

impl MemoryShortfall {
    pub(crate) fn can_process_in_parts(&self) -> bool {
        fits_on_disk(self.disk_mb << 20, self.free_disk_mb.map(|mb| mb << 20))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterMemoryDialog {
    Run,
    Queue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CanvasTool {
    Pan,
    PaintSky,
    EraseGround,
    HorizonLine,
    /// Dragging on the image edits the selected mask layer (radial handles or brush).
    EditLayer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StackModeChoice {
    KappaSigma,
    Mean,
    Median,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::ThemeChoice;

    #[test]
    fn persisted_state_without_new_fields_deserializes() {
        let old = r#"{"preview_exposure":0.5,"show_mask_overlay":false}"#;
        let s: PersistedGuiState = serde_json::from_str(old).unwrap();
        assert_eq!(s.theme, ThemeChoice::System);
        assert_eq!(s.preview_exposure, 0.5);
        assert!(!s.show_mask_overlay);
        assert_eq!(s.settings_version, 0);
    }
}

#[cfg(test)]
mod overlay_style_tests {
    use super::*;

    #[test]
    fn overlay_defaults_are_faint_and_old_state_loads() {
        let s = MaskOverlayStyle::default();
        assert!(s.max_alpha() < 40.0, "the default tint must leave the photo visible");
        assert!(!s.paint_ground);
        // State saved before the setting existed has no `mask_overlay` key.
        let old: PersistedGuiState = serde_json::from_str("{\"show_mask_overlay\":true}").unwrap();
        assert_eq!(old.mask_overlay, s);
    }

    #[test]
    fn swapping_highlights_the_ground() {
        let mut s = MaskOverlayStyle::default();
        assert_eq!(s.highlighted(0.8), 0.8);
        s.paint_ground = true;
        assert!((s.highlighted(0.8) - 0.2).abs() < 1e-6);
        s.opacity_pct = 250.0;
        assert_eq!(s.max_alpha(), 255.0);
    }
}
