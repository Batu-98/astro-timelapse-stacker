use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_mask(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Ground handling").weak());
        let mode = segmented(
            ui,
            &mut self.cfg.stack.ground_mode,
            &[
                (GroundMode::WindowStack, "Freeze + Stack"),
                (GroundMode::ReferenceOnly, "Ref only"),
                (GroundMode::AllSky, "All sky"),
            ],
        )
        .on_hover_text(
            "Freeze + Stack: stack the foreground without star warping. Ref only: take the foreground from the reference frame (keeps moving lights/water). All sky: no ground mask.",
        );
        if mode.changed() {
            // The astro stage and the sky layers follow the mask, which All sky leaves out.
            self.schedule_preview_refresh();
        }
        if self.cfg.stack.ground_mode == GroundMode::AllSky {
            self.tool = CanvasTool::Pan;
            info_box(ui, ph::INFO, "All-sky mode aligns and stacks the entire frame as sky; no mask is needed.");
            return;
        }

        slider_row(
            ui,
            "Horizon feather",
            &mut self.cfg.mask_feather_px,
            0.0..=40.0,
            " px @1600",
            Some("Proportional Gaussian blur width along the sky/ground boundary (in pixels at 1600 px short edge; scales automatically between Proxy and full-res Export)"),
        );
        info_box(
            ui,
            ph::PAINT_BRUSH,
            "Paint the mask with the tools at the top of the preview. B brush · E erase · H horizon line · [ ] brush size. Tint colour, strength and painting the ground instead of the sky are in Program Settings.",
        );

        sub_header(ui, "Mask");
        self.find_sky_row(ui);
        ui.columns(2, |cols| {
            if cols[0]
                .add_sized([cols[0].available_width(), 26.0], egui::Button::new(label(ph::SQUARE, "Fill sky")))
                .on_hover_text("Mark entire image as sky")
                .clicked()
            {
                self.fill_mask(true);
            }
            if cols[1]
                .add_sized([cols[1].available_width(), 26.0], egui::Button::new(label(ph::TRASH, "Clear (ground)")))
                .on_hover_text("Mark entire image as ground")
                .clicked()
            {
                self.fill_mask(false);
            }
        });
        ui.columns(2, |cols| {
            if cols[0]
                .add_sized([cols[0].available_width(), 26.0], egui::Button::new(label(ph::FOLDER_OPEN, "Load PNG")))
                .on_hover_text("Load grayscale PNG sky mask (white = sky, black = ground)")
                .clicked()
            {
                if let Some(p) = rfd::FileDialog::new().add_filter("PNG", &["png"]).pick_file() {
                    match SkyMask::load_png(&p) {
                        Ok(m) => {
                            self.push_mask_undo();
                            self.sky_mask = Some(m);
                            self.mask_tex_dirty = true;
                            self.mark_mask_edited();
                            self.notify(ToastKind::Success, format!("Loaded sky mask from {}", p.display()));
                        }
                        Err(e) => self.notify(ToastKind::Error, format!("Failed loading sky mask: {e}")),
                    }
                }
            }
            if cols[1]
                .add_enabled_ui(self.sky_mask.is_some(), |ui| {
                    ui.add_sized([ui.available_width(), 26.0], egui::Button::new(label(ph::FLOPPY_DISK, "Save PNG")))
                })
                .inner
                .on_hover_text("Save current sky mask as grayscale PNG")
                .clicked()
            {
                if let Some(m) = &self.sky_mask {
                    if let Some(p) = rfd::FileDialog::new().set_file_name("sky_mask.png").save_file() {
                        match m.save_png(&p) {
                            Ok(()) => self.notify(ToastKind::Success, format!("Saved sky mask to {}", p.display())),
                            Err(e) => self.notify(ToastKind::Error, format!("Failed saving sky mask: {e}")),
                        }
                    }
                }
            }
        });
        toggle_row(ui, "Show mask overlay", &mut self.show_mask_overlay).on_hover_text("Toggle the mask tint (M)");
    }

    /// "Find sky", or its progress while it runs.
    fn find_sky_row(&mut self, ui: &mut egui::Ui) {
        if let Some(search) = &self.mask_search {
            let (done, total) = (search.done, search.total);
            ui.horizontal(|ui| {
                if ui.button(label(ph::STOP, "Cancel")).clicked() {
                    self.cancel_mask_search();
                }
                let text = if done < total { format!("Reading frame {} of {total}", done + 1) } else { "Finding sky…".into() };
                ui.add(
                    egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                        .desired_width(ui.available_width())
                        .text(egui::RichText::new(text).small()),
                );
            });
            return;
        }
        let idle = self.enabled_frame_count() > 0 && !self.is_batch_running && !self.is_previewing;
        let button = egui::Button::new(label(ph::SPARKLE, "Find sky")).min_size(egui::vec2(ui.available_width(), 28.0));
        if ui
            .add_enabled(idle, button)
            .on_hover_text(
                "Find the sky from up to 12 frames of the sequence: the ground stays still, stars and clouds move. \
                 Correct the result with the brush.",
            )
            .on_disabled_hover_text("Needs included frames and no running stack")
            .clicked()
        {
            self.find_sky();
        }
    }
}
