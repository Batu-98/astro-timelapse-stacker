//! The `Crop` block of the Photo Adjustments & Masks card.

use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn crop_block(&mut self, ui: &mut egui::Ui) {
        sub_header(ui, "Crop");
        let sensor = self.current_image.as_ref().map(|i| (i.width, i.height));
        let open = self.crop_before.is_some();
        ui.horizontal(|ui| {
            let text = if open { label(ph::CHECK, "Done") } else { label(ph::CROP, "Crop") };
            let button = ui.add_enabled(sensor.is_some(), egui::Button::new(text).selected(open));
            let button = button.on_hover_text(
                "Cut every output to one part of the picture: frames, video and meteor layers. The whole frame is still used for stacking and adjustments (C)",
            );
            if button.clicked() && open {
                self.finish_crop();
            } else if button.clicked() {
                self.open_crop_tool();
            }
            if self.cfg.crop.rect.is_some() && ui.button("Reset").on_hover_text("Use the whole frame again").clicked() {
                self.reset_crop();
            }
            if let Some(sensor) = sensor.filter(|_| open || self.cfg.crop.rect.is_some()) {
                let (w, h) = self.cfg.crop.output_dimensions(sensor, self.cfg.orientation);
                ui.label(egui::RichText::new(format!("{w} × {h} px")).small().weak());
            }
        });
        let Some(sensor) = sensor.filter(|_| self.crop_before.is_some()) else {
            return;
        };

        let o = self.cfg.orientation;
        let mut ratio = self.cfg.crop.ratio;
        ui.label(egui::RichText::new("Aspect ratio").weak());
        segmented(ui, &mut ratio, &[(CropRatio::Free, "Free"), (CropRatio::Original, "Original")]);
        let mut fixed: Vec<(CropRatio, String)> = [(16, 9), (9, 16), (4, 5), (1, 1)]
            .map(|(w, h)| (CropRatio::from_view(w, h, o), format!("{w}:{h}")))
            .to_vec();
        // A swapped or imported ratio gets its own segment, so that the choice is always visible.
        if let CropRatio::Fixed(w, h) = ratio {
            if fixed.iter().all(|(r, _)| *r != ratio) {
                let (w, h) = if o.rotation_quarter_turns % 2 == 1 { (h, w) } else { (w, h) };
                fixed.push((ratio, format!("{w}:{h}")));
            }
        }
        let options: Vec<(CropRatio, &str)> = fixed.iter().map(|(r, text)| (*r, text.as_str())).collect();
        segmented(ui, &mut ratio, &options);
        ui.add_enabled_ui(ratio != CropRatio::Free, |ui| {
            let swap = ui.button(label(ph::SWAP, "Swap width and height"));
            if swap.on_hover_text("Landscape becomes portrait and the other way round").clicked() {
                ratio = ratio.swapped(sensor);
            }
        });
        if ratio != self.cfg.crop.ratio {
            self.set_crop_ratio(ratio);
        }
    }
}
