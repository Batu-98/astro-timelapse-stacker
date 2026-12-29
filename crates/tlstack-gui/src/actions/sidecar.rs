//! Per-sequence adjustments: keyframes, the sidecar file and XMP import.

use crate::prelude::*;

/// What was reset by one click and can be brought back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetKind {
    Adjustments,
    Keyframes,
}

/// Adjustments and keyframes before and after `Reset all` / `Clear all`. Undo is offered only
/// while the current state is still the one after the reset, so it never drops later edits.
#[derive(Clone, Debug)]
pub(crate) struct ResetUndo {
    kind: ResetKind,
    dir: Option<PathBuf>,
    before: (DevelopConfig, Vec<Keyframe>),
    after: (DevelopConfig, Vec<Keyframe>),
}

/// Neutralise the values that follow the scrubber while there are keyframes.
fn blank_keyed(d: &mut DevelopConfig) {
    d.exposure = 0.0;
    d.temperature = 0.0;
    d.tint = 0.0;
    d.curves.rgb = CurvePoints::default();
}

/// Same adjustments and keyframes, apart from values that only follow the scrubber.
fn same_develop(a: &(DevelopConfig, Vec<Keyframe>), b: &(DevelopConfig, Vec<Keyframe>)) -> bool {
    let (mut da, mut db) = (a.0.clone(), b.0.clone());
    if !a.1.is_empty() {
        blank_keyed(&mut da);
        blank_keyed(&mut db);
    }
    a.1 == b.1 && da == db
}

impl TlStackApp {
    /// File name of the frame under the scrubber, as keyframes address it.
    pub(crate) fn current_frame_key(&self) -> Option<String> {
        self.input_frames.get(self.current_frame_idx).map(|p| frame_key(p))
    }

    /// With keyframes present, load the values interpolated for the current frame into the
    /// sliders, so what is shown is what that frame gets on export.
    pub(crate) fn sync_develop_to_frame(&mut self) {
        if self.cfg.keyframes.keyframes.is_empty() {
            return;
        }
        let (resolved, enabled) = self.keyframes_as_exported();
        if resolved.is_empty() {
            return;
        }
        // An excluded frame is not exported; show what its nearest exported neighbour gets.
        let Some(pos) = enabled
            .iter()
            .enumerate()
            .min_by_key(|(_, orig)| orig.abs_diff(self.current_frame_idx))
            .map(|(pos, _)| pos)
        else {
            return;
        };
        let next = resolved.develop_for(&self.cfg.develop, pos);
        if next != self.cfg.develop {
            self.cfg.develop = next;
            self.textures_dirty = true;
        }
    }

    /// Keyframes resolved exactly as a run resolves them: against the enabled frames only,
    /// so excluding frames between two keyframes changes preview and export alike. Returns
    /// the resolved keyframes and the original index of every enabled frame.
    pub(super) fn keyframes_as_exported(&self) -> (tlstack_core::ResolvedKeyframes, Vec<usize>) {
        let enabled: Vec<usize> = (0..self.input_frames.len())
            .filter(|i| self.frame_enabled.get(*i).copied().unwrap_or(true))
            .collect();
        let frames: Vec<PathBuf> = enabled.iter().map(|i| self.input_frames[*i].clone()).collect();
        (self.cfg.keyframes.resolve(&frames), enabled)
    }

    /// Original frame indices that carry a keyframe the export will use (scrubber markers).
    pub(crate) fn keyframe_frame_indices(&self) -> Vec<usize> {
        if self.cfg.keyframes.keyframes.is_empty() {
            return Vec::new();
        }
        let (resolved, enabled) = self.keyframes_as_exported();
        resolved.indices().into_iter().filter_map(|i| enabled.get(i).copied()).collect()
    }

    /// `Reset all`: neutral adjustments and curves. Keyframes are kept and not touched, so
    /// the values they control are re-read from them.
    pub(crate) fn reset_develop(&mut self) {
        let before = self.develop_state();
        self.cfg.develop.reset();
        self.sync_develop_to_frame();
        self.remember_reset(ResetKind::Adjustments, before);
        self.preview_full_res = false;
        self.textures_dirty = true;
    }

    /// `Clear all`: remove every keyframe.
    pub(crate) fn clear_keyframes(&mut self) {
        let before = self.develop_state();
        self.cfg.keyframes.keyframes.clear();
        self.remember_reset(ResetKind::Keyframes, before);
        self.textures_dirty = true;
    }

    fn develop_state(&self) -> (DevelopConfig, Vec<Keyframe>) {
        (self.cfg.develop.clone(), self.cfg.keyframes.keyframes.clone())
    }

    fn remember_reset(&mut self, kind: ResetKind, before: (DevelopConfig, Vec<Keyframe>)) {
        let after = self.develop_state();
        // A second click changes nothing and must not replace the state worth going back to.
        if !same_develop(&before, &after) {
            self.reset_undo = Some(ResetUndo { kind, dir: self.input_dir.clone(), before, after });
        }
    }

    /// The last reset was of this kind and nothing was changed since.
    pub(crate) fn can_undo_reset(&self, kind: ResetKind) -> bool {
        self.reset_undo
            .as_ref()
            .is_some_and(|u| u.kind == kind && u.dir == self.input_dir && same_develop(&u.after, &self.develop_state()))
    }

    /// Bring back what the last `Reset all` / `Clear all` removed.
    pub(crate) fn undo_reset(&mut self) {
        let Some(undo) = self.reset_undo.take() else {
            return;
        };
        (self.cfg.develop, self.cfg.keyframes.keyframes) = undo.before;
        self.sync_develop_to_frame();
        self.preview_full_res = false;
        self.textures_dirty = true;
    }

    /// Pin the keyframed values of the current settings on the current frame.
    pub(crate) fn set_keyframe_here(&mut self) {
        if let Some(name) = self.current_frame_key() {
            let key = Keyframe::capture(&name, &self.cfg.develop);
            self.cfg.keyframes.set(key);
        }
    }

    /// Called after the card changed `cfg.develop` (`before` is the previous value).
    pub(crate) fn on_develop_edited(&mut self, before: &DevelopConfig) {
        // Cheap enough to redraw at once instead of waiting for the debounce.
        self.preview_full_res = false;
        self.textures_dirty = true;
        if self.cfg.develop.dehaze != before.dehaze && self.cfg.develop.sky_level == before.sky_level {
            self.update_sky_level();
        }
        let d = &self.cfg.develop;
        let keyed_changed = d.exposure != before.exposure
            || d.temperature != before.temperature
            || d.tint != before.tint
            || d.curves.rgb != before.curves.rgb;
        if keyed_changed && !self.cfg.keyframes.keyframes.is_empty() {
            self.set_keyframe_here();
        }
    }

    pub(super) fn current_sidecar(&self) -> Sidecar {
        Sidecar {
            develop: self.cfg.develop.clone(),
            keyframes: self.cfg.keyframes.clone(),
            masks: self.cfg.masks.clone(),
            crop: self.cfg.crop,
        }
    }

    /// True when adjustments or keyframes differ from what the sidecar holds. Values that
    /// only follow the scrubber between keyframes do not count as a change.
    pub(crate) fn sidecar_is_unsaved(&self) -> bool {
        let mut now = self.current_sidecar();
        let mut saved = self.sidecar_baseline.clone();
        if !now.keyframes.keyframes.is_empty() {
            blank_keyed(&mut now.develop);
            blank_keyed(&mut saved.develop);
        }
        now != saved
    }

    /// Load `sequence.tlstack.xml` from `dir` if it exists. A sidecar wins over whatever is
    /// set at the moment; without one, a newly opened folder starts with no keyframes.
    pub(crate) fn load_sidecar_for(&mut self, dir: &Path, new_folder: bool) {
        if new_folder {
            self.reset_undo = None;
        }
        // The crop that Esc would bring back belongs to what was open before.
        self.finish_crop();
        match Sidecar::load_for_dir(dir) {
            Ok(Some(side)) => {
                if new_folder || side != self.sidecar_baseline {
                    self.cfg.develop = side.develop.clone();
                    self.cfg.keyframes = side.keyframes.clone();
                    self.cfg.masks = side.masks.clone();
                    self.cfg.crop = side.crop;
                    self.reset_layer_session();
                    self.notify(
                        ToastKind::Info,
                        format!(
                            "Loaded adjustments from {SIDECAR_FILE_NAME} ({} keyframes, {} mask layers)",
                            side.keyframes.keyframes.len(),
                            side.masks.layers.len()
                        ),
                    );
                }
                self.sidecar_baseline = side;
            }
            Ok(None) => {
                if new_folder {
                    // Keyframes, mask layers, the crop and the measured sky belong to the sequence that
                    // was open before.
                    self.cfg.keyframes.keyframes.clear();
                    self.cfg.masks.layers.clear();
                    self.cfg.crop = Crop::default();
                    self.cfg.develop.sky_level = 0.0;
                    self.reset_layer_session();
                    self.sidecar_baseline = self.current_sidecar();
                }
            }
            Err(e) => {
                if new_folder {
                    // Never carry another sequence's keyframes, layers or crop over an unreadable sidecar.
                    self.cfg.keyframes.keyframes.clear();
                    self.cfg.masks.layers.clear();
                    self.cfg.crop = Crop::default();
                    self.cfg.develop.sky_level = 0.0;
                    self.reset_layer_session();
                    self.sidecar_baseline = self.current_sidecar();
                }
                self.notify(
                    ToastKind::Warning,
                    format!("Could not read {SIDECAR_FILE_NAME}: {e}. Saving the sidecar will replace it."),
                );
            }
        }
        self.develop_bases = [None, None];
        self.sky_level_stale = false;
        self.textures_dirty = true;
    }

    /// Write the adjustments and keyframes next to the photos (never into them).
    pub(crate) fn save_sidecar(&mut self) {
        let Some(dir) = self.input_dir.clone() else {
            return;
        };
        let side = self.current_sidecar();
        match side.save_for_dir(&dir) {
            Ok(path) => {
                self.sidecar_baseline = side;
                self.notify(ToastKind::Success, format!("Saved {}", path.display()));
            }
            Err(e) => self.notify(ToastKind::Error, format!("Could not save the sidecar: {e}")),
        }
    }

    /// Import Lightroom / Camera Raw `.xmp` sidecars found next to the frames (read only).
    pub(crate) fn import_xmp(&mut self) {
        match import_xmp_sequence(&self.input_frames, &self.cfg.develop) {
            Ok(Some(import)) => {
                self.cfg.develop = import.develop;
                let keys = import.keyframes.len();
                if keys > 0 {
                    self.cfg.keyframes.keyframes = import.keyframes;
                }
                self.sync_develop_to_frame();
                self.textures_dirty = true;
                self.notify(
                    ToastKind::Success,
                    format!(
                        "Imported {} .xmp file(s), {keys} keyframe(s). White balance is an approximation: check it by eye.",
                        import.files_read
                    ),
                );
            }
            Ok(None) => self.notify(
                ToastKind::Info,
                "No .xmp files with white balance, exposure or tone curve next to these photos",
            ),
            Err(e) => self.notify(ToastKind::Error, format!("XMP import failed: {e}")),
        }
    }
}
