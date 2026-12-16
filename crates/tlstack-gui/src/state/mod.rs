use crate::prelude::*;

mod recent;
pub(crate) use recent::*;

/// Schema version of `PersistedGuiState` used for one-time setting migrations.
/// - `0`: pre-v0.5.0 state (where hidden `compute_mode` defaulted to `Cpu`).
/// - `1`: v0.5.0+ state (`AutoFastest` default; explicit `Cpu` choices are preserved).
pub(crate) const CURRENT_SETTINGS_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersistedGuiState {
    pub(crate) settings_version: u32,
    pub(crate) preset: StackPreset,
    pub(crate) preview_exposure: f32,
    pub(crate) show_stars_overlay: bool,
    pub(crate) show_mask_overlay: bool,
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
}

impl Default for PersistedGuiState {
    fn default() -> Self {
        Self {
            settings_version: 0,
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
            theme: crate::ui::theme::ThemeChoice::System,
            open_section: Some(crate::panels::sidebar::Section::Sequence),
            recent: RecentList::default(),
            baseline_preset: None,
            compute: ComputeSettings::default(),
            auto_preview: true,
            optics_override: OpticsOverride::default(),
            orientation: Orientation::IDENTITY,
            watermark: WatermarkConfig::default(),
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
