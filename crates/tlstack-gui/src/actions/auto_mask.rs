//! Mask ▸ Find sky: search for the sky mask in the background and offer the result.

use crate::prelude::*;
use tlstack_core::auto_mask::{find_sky_mask, AutoMask, AutoMaskNote};

/// The running search. Its flag also identifies it: messages of an older search are dropped.
pub(crate) struct MaskSearch {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) done: usize,
    pub(crate) total: usize,
    /// How the picture was shown at the start: it decides where the ground is.
    pub(crate) orientation: Orientation,
}

impl TlStackApp {
    /// Search the included frames for the sky.
    pub(crate) fn find_sky(&mut self) {
        if self.mask_search.is_some() || self.is_batch_running || self.is_previewing {
            return;
        }
        let Some(open) = self.reference_enabled_pos() else {
            self.notify(ToastKind::Info, "No frames enabled. Enable frames in the Frames list first.");
            return;
        };
        let frames = self.enabled_frames();
        let cancel = Arc::new(AtomicBool::new(false));
        self.found_mask = None;
        let (orientation, input_color, compute) = (self.cfg.orientation, self.cfg.input_color, self.compute);
        self.mask_search = Some(MaskSearch { cancel: cancel.clone(), done: 0, total: 0, orientation });
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let search = || {
                compute.run_in_pool(|| {
                    find_sky_mask(&frames, open, orientation, input_color, &cancel, |done, total| {
                        let search = cancel.clone();
                        let _ = tx.send(WorkerMsg::MaskProgress { search, done, total });
                    })
                })
            };
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(search)) {
                Ok(found) => found.map_err(|e| e.to_string()),
                Err(p) => Err(panic_payload_to_string(p)),
            };
            let _ = tx.send(WorkerMsg::MaskFound { search: cancel, result });
        });
    }

    /// Stop the search and drop a result that waits for an answer.
    pub(crate) fn cancel_mask_search(&mut self) {
        if let Some(search) = self.mask_search.take() {
            search.cancel.store(true, Ordering::Relaxed);
        }
        self.found_mask = None;
    }

    /// Stop a search whose result no longer fits: the mask is not used any more, or the picture
    /// was turned. Called every frame, so it covers presets and shortcuts too.
    pub(crate) fn drop_outdated_mask_search(&mut self) {
        if self.cfg.stack.ground_mode == GroundMode::AllSky {
            self.cancel_mask_search();
        } else if self.mask_search.as_ref().is_some_and(|s| s.orientation != self.cfg.orientation) {
            self.cancel_mask_search();
            self.notify(ToastKind::Info, "The picture was turned, so the search was stopped. Click Find sky again.");
        }
    }

    /// Whether a search is running; tells the user to wait for it. Work started now would use
    /// the old mask.
    pub(crate) fn mask_search_busy(&mut self) -> bool {
        let busy = self.mask_search.is_some();
        if busy {
            self.notify(ToastKind::Info, "Still finding the sky. Wait for it or cancel it in the Mask card.");
        }
        busy
    }

    fn is_current_search(&self, search: &Arc<AtomicBool>) -> bool {
        self.mask_search.as_ref().is_some_and(|s| Arc::ptr_eq(&s.cancel, search))
    }

    pub(crate) fn handle_mask_progress(&mut self, search: &Arc<AtomicBool>, done: usize, total: usize) {
        if self.is_current_search(search) {
            if let Some(s) = &mut self.mask_search {
                (s.done, s.total) = (done, total);
            }
        }
    }

    pub(crate) fn handle_mask_found(&mut self, search: &Arc<AtomicBool>, result: Result<AutoMask, String>) {
        if !self.is_current_search(search) {
            return;
        }
        self.mask_search = None;
        match result {
            // A mask that was painted or loaded is replaced only when the user says so.
            Ok(found) if self.sky_mask.is_some() && !self.mask_untouched => self.found_mask = Some(found),
            Ok(found) => self.use_found_mask(found),
            Err(e) => self.notify(ToastKind::Error, format!("The mask was not changed. {e}")),
        }
    }

    pub(crate) fn use_found_mask(&mut self, found: AutoMask) {
        self.push_mask_undo();
        self.sky_mask = Some(found.mask);
        self.mask_tex_dirty = true;
        self.show_mask_overlay = true;
        // All sky is the default mask: it still needs painting.
        self.mask_untouched = found.note == Some(AutoMaskNote::AllSky);
        let (kind, text) = match found.note {
            None => (ToastKind::Success, "Sky found. Correct the mask with the brush where needed."),
            Some(AutoMaskNote::FewFrames) => (
                ToastKind::Warning,
                "Sky found from one frame. Check the mask near clouds; 3 or more frames are more reliable.",
            ),
            Some(AutoMaskNote::CameraMoved) => (
                ToastKind::Warning,
                "The camera moved between the frames, so the sky was found from the open frame only. Check the mask.",
            ),
            Some(AutoMaskNote::Unsure) => (
                ToastKind::Warning,
                "Sky found, but the frames do not agree on its edge. Check the mask.",
            ),
            Some(AutoMaskNote::AllSky) => (
                ToastKind::Info,
                "No ground found: the whole picture is sky. If there is ground, paint it with the brush.",
            ),
        };
        self.notify(kind, text);
    }

    /// "Replace the mask?" once a search is done and the user has a mask of their own.
    pub(crate) fn show_found_mask_dialog(&mut self, ctx: &egui::Context) {
        if self.found_mask.is_none() {
            return;
        }
        let (mut replace, mut keep) = (false, false);
        egui::Window::new("Replace the mask?")
            .collapsible(false)
            .resizable(false)
            .default_width(340.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label("The sky was found. Using it replaces your current mask; Undo brings yours back.");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    replace = ui.button("Replace").clicked();
                    keep = ui.button("Keep my mask").clicked();
                });
            });
        if replace {
            if let Some(found) = self.found_mask.take() {
                self.use_found_mask(found);
            }
        } else if keep {
            self.found_mask = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(alpha: f32, note: Option<AutoMaskNote>) -> AutoMask {
        let mut mask = SkyMask::full_sky(8, 8);
        mask.alpha.fill(alpha);
        AutoMask { mask, note }
    }

    /// An app with a search running and `mask` painted (0.25) or untouched.
    fn searching(painted: bool) -> (TlStackApp, Arc<AtomicBool>) {
        let mut app = TlStackApp::new_for_test();
        app.sky_mask = Some(found(if painted { 0.25 } else { 1.0 }, None).mask);
        app.mask_untouched = !painted;
        let cancel = Arc::new(AtomicBool::new(false));
        app.mask_search = Some(MaskSearch { cancel: cancel.clone(), done: 0, total: 0, orientation: app.cfg.orientation });
        (app, cancel)
    }

    fn send(app: &mut TlStackApp, search: &Arc<AtomicBool>, result: Result<AutoMask, String>) {
        app.tx.send(WorkerMsg::MaskFound { search: search.clone(), result }).unwrap();
        app.poll_messages(&egui::Context::default());
    }

    fn alpha(app: &TlStackApp) -> f32 {
        app.sky_mask.as_ref().unwrap().alpha[0]
    }

    #[test]
    fn a_found_mask_replaces_the_default_and_can_be_undone() {
        let (mut app, search) = searching(false);
        app.show_mask_overlay = false;
        send(&mut app, &search, Ok(found(0.5, None)));
        assert_eq!(alpha(&app), 0.5);
        assert!(!app.mask_untouched && app.mask_tex_dirty && app.show_mask_overlay);
        assert!(app.mask_search.is_none() && app.found_mask.is_none());
        app.undo_mask();
        assert_eq!(alpha(&app), 1.0);
        assert!(app.mask_untouched);
    }

    #[test]
    fn a_painted_mask_is_replaced_only_after_a_yes() {
        let (mut app, search) = searching(true);
        send(&mut app, &search, Ok(found(0.5, None)));
        assert_eq!(alpha(&app), 0.25);
        let waiting = app.found_mask.take().expect("asks first");
        app.use_found_mask(waiting);
        assert_eq!(alpha(&app), 0.5);
        app.undo_mask();
        assert_eq!(alpha(&app), 0.25);
    }

    #[test]
    fn doubts_are_shown_and_all_sky_still_counts_as_unpainted() {
        for note in [AutoMaskNote::FewFrames, AutoMaskNote::CameraMoved, AutoMaskNote::Unsure] {
            let (mut app, search) = searching(false);
            send(&mut app, &search, Ok(found(0.5, Some(note))));
            assert!(app.toasts.visible().iter().any(|t| t.kind == ToastKind::Warning), "{note:?}");
            assert!(!app.mask_untouched);
        }
        let (mut app, search) = searching(false);
        send(&mut app, &search, Ok(found(1.0, Some(AutoMaskNote::AllSky))));
        assert!(app.mask_untouched);
    }

    #[test]
    fn a_failed_search_keeps_the_mask() {
        let (mut app, search) = searching(true);
        send(&mut app, &search, Err("no sky".into()));
        assert_eq!(alpha(&app), 0.25);
        assert!(app.mask_search.is_none());
        assert!(app.toasts.visible().iter().any(|t| t.kind == ToastKind::Error));
    }

    #[test]
    fn a_cancelled_search_or_one_of_another_folder_is_dropped() {
        let (mut app, old) = searching(false);
        app.cancel_mask_search();
        assert!(old.load(Ordering::Relaxed));
        let newer = Arc::new(AtomicBool::new(false));
        app.mask_search = Some(MaskSearch { cancel: newer.clone(), done: 3, total: 12, orientation: app.cfg.orientation });
        app.handle_mask_progress(&old, 9, 12);
        send(&mut app, &old, Ok(found(0.5, None)));
        assert_eq!(alpha(&app), 1.0);
        assert_eq!(app.mask_search.as_ref().map(|s| s.done), Some(3));

        app.new_session();
        assert!(newer.load(Ordering::Relaxed) && app.mask_search.is_none());
    }

    fn temp_folder_with_a_frame() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tlstack_find_sky_queue_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), b"x").unwrap();
        dir
    }

    #[test]
    fn a_search_that_no_longer_fits_is_stopped() {
        let ctx = egui::Context::default();
        let (mut app, search) = searching(false);
        app.poll_messages(&ctx);
        assert!(app.mask_search.is_some());
        app.cfg.orientation.rotate_cw();
        app.poll_messages(&ctx);
        assert!(app.mask_search.is_none() && search.load(Ordering::Relaxed));
        assert!(!app.toasts.visible().is_empty(), "says why");

        // The card with Cancel is hidden in All sky mode.
        let (mut app, search) = searching(true);
        app.cfg.stack.ground_mode = GroundMode::AllSky;
        app.poll_messages(&ctx);
        assert!(app.mask_search.is_none() && search.load(Ordering::Relaxed));
        app.found_mask = Some(found(0.5, None));
        app.poll_messages(&ctx);
        assert!(app.found_mask.is_none());
    }

    #[test]
    fn work_that_uses_the_mask_waits_for_the_search() {
        let (mut app, _search) = searching(false);
        app.input_frames = vec![PathBuf::from("a.png"), PathBuf::from("b.png")];
        app.frame_enabled = vec![true; 2];
        app.input_dir = Some(PathBuf::from("in"));
        app.output_dir = Some(PathBuf::from("out"));
        app.request_preview_stack();
        app.start_batch_stack();
        app.add_current_to_queue();
        let folder = temp_folder_with_a_frame();
        app.add_folders_to_queue(vec![folder.clone()]);
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(!app.is_previewing && !app.is_batch_running && app.batch_queue.is_empty());
        app.cancel_mask_search();
        app.add_current_to_queue();
        assert_eq!(app.batch_queue.len(), 1);
        app.mask_search = Some(MaskSearch { cancel: Default::default(), done: 0, total: 0, orientation: app.cfg.orientation });
        app.start_batch_queue();
        assert!(!app.is_batch_running);
    }

    #[test]
    fn the_card_and_the_question_are_drawn() {
        let (mut app, _search) = searching(true);
        app.set_open_section(Some(crate::panels::sidebar::Section::Mask));
        let texts = |app: &mut TlStackApp| {
            let ctx = egui::Context::default();
            crate::ui::icons::install_fonts(&ctx);
            let mut all = String::new();
            for _ in 0..3 {
                let out = ctx.run(egui::RawInput::default(), |ctx| {
                    app.show_sidebar(ctx);
                    app.show_found_mask_dialog(ctx);
                });
                all = out.shapes.iter().map(|s| shape_text(&s.shape)).collect();
            }
            all
        };
        app.mask_search.as_mut().unwrap().total = 12;
        let shown = texts(&mut app);
        assert!(shown.contains("Reading frame 1 of 12") && !shown.contains("Find sky"), "{shown}");
        app.cancel_mask_search();
        assert!(texts(&mut app).contains("Find sky"));
        app.found_mask = Some(found(0.5, None));
        assert!(texts(&mut app).contains("Keep my mask"));
    }

    fn shape_text(shape: &egui::Shape) -> String {
        match shape {
            egui::Shape::Text(t) => format!("{}\n", t.galley.text()),
            egui::Shape::Vec(v) => v.iter().map(shape_text).collect(),
            _ => String::new(),
        }
    }

    #[test]
    fn finds_the_sky_of_files() {
        let dir = std::env::temp_dir().join(format!("tlstack_find_sky_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (360usize, 240usize);
        for k in 0..4usize {
            let mut img = LinearImage::new_zeroed(w as u32, h as u32);
            for (i, px) in img.data.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                px.fill(match y {
                    160.. => 1500 + 900 * ((x / 3 * 7 + y / 3 * 13) % 5) as u16,
                    _ if (x + 9 * k) % 41 == 0 && y % 37 == 0 => 40000,
                    _ => 12000,
                });
            }
            let path = dir.join(format!("f{k}.tif"));
            save_image(&img, &path, OutputFormat::Tiff16, OutputGamma::Linear, 0.0).unwrap();
        }
        let mut app = TlStackApp::new_for_test();
        app.load_input_dir(dir.clone());
        app.cfg.input_color = InputColorSpace::Linear;
        app.find_sky();
        assert!(app.mask_search.is_some());
        let start = Instant::now();
        while app.mask_search.is_some() && start.elapsed() < Duration::from_secs(60) {
            app.poll_messages(&egui::Context::default());
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        let mask = app.sky_mask.as_ref().expect("a mask");
        assert_eq!((mask.width, mask.height), (w as u32, h as u32));
        assert_eq!((mask.get(180, 100), mask.get(180, 200)), (1.0, 0.0));
        assert!(!app.mask_untouched);
    }
}
