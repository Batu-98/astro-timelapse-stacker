//! *Keep meteors*: the light that the preview adds, and the sky mask found for the scan.

use crate::prelude::*;

/// What a found scan mask was made from. It is right for these frames only.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScanFrames {
    frames: Vec<PathBuf>,
    input_color: InputColorSpace,
    orientation: Orientation,
}

impl TlStackApp {
    /// Why meteors cannot be kept with the settings shown; `None` when they can.
    pub(crate) fn keep_meteors_problem(&self) -> Option<&'static str> {
        self.to_stack_preset().to_stack_config(None).keep_meteors_problem()
    }

    /// The sensitivity when meteors are kept.
    pub(crate) fn keep_meteors_in_use(&self) -> Option<MeteorSensitivity> {
        let on = self.cfg.keep_meteors.is_some() && self.keep_meteors_problem().is_none();
        on.then_some(self.meteor_sensitivity)
    }

    /// The settings of a preview of `count` frames, and the sensitivity when it keeps meteors.
    pub(crate) fn preview_config(&self, count: usize) -> (StackConfig, Option<MeteorSensitivity>) {
        let mut cfg = self.build_effective_config();
        cfg.window_size = count;
        // What the settings leave out is not searched for, however many frames the preview has.
        cfg.keep_meteors = self.keep_meteors_in_use();
        let keeps = cfg.keep_meteors.filter(|_| cfg.keep_meteors_problem().is_none());
        (cfg, keeps)
    }

    /// The light of the meteors that belongs into the stacked preview.
    pub(crate) fn shown_meteors(&self) -> Option<Arc<MeteorLight>> {
        self.preview_meteors.clone().filter(|_| self.keep_meteors_in_use().is_some())
    }

    /// The preview was made without the meteors that are wanted now, or with another sensitivity.
    pub(crate) fn meteor_preview_outdated(&self) -> bool {
        let wanted = self.preview_config(self.preview_count()).1;
        self.stacked_preview.is_some() && wanted.is_some() && wanted != self.preview_keeps
    }

    /// Show or hide the meteors as soon as they are switched on or off.
    pub(crate) fn redraw_when_meteors_switch(&mut self) {
        let shown = self.shown_meteors().is_some();
        if std::mem::replace(&mut self.meteors_shown, shown) != shown && self.stacked_preview.is_some() {
            self.schedule_preview_refresh();
        }
    }

    pub(crate) fn scan_frames(&self, frames: &[PathBuf]) -> ScanFrames {
        ScanFrames { frames: frames.to_vec(), input_color: self.cfg.input_color, orientation: self.cfg.orientation }
    }

    /// The scan mask that a preview of the same frames has found.
    pub(crate) fn scan_mask_for(&self, frames: &[PathBuf]) -> Option<Arc<ScanMask>> {
        let (of, mask) = self.found_scan_mask.as_ref()?;
        (*of == self.scan_frames(frames)).then(|| Arc::clone(mask))
    }
}
