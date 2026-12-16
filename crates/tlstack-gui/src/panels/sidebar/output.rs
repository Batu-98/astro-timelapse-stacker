use crate::prelude::*;
use crate::ui::icons::{label, ph};
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_output(&mut self, ui: &mut egui::Ui) {
        toggle_row(ui, "Write image sequence", &mut self.cfg.write_sequence);
        if self.cfg.write_sequence {
            segmented(
                ui,
                &mut self.cfg.output_format,
                &[(OutputFormat::Tiff16, "TIFF 16"), (OutputFormat::Png16, "PNG 16"), (OutputFormat::Jpeg8, "JPEG")],
            );
        }
        ui.label(egui::RichText::new("Output gamma").weak());
        segmented(
            ui,
            &mut self.cfg.output_gamma,
            &[(OutputGamma::Srgb, "sRGB"), (OutputGamma::Rec709, "Rec.709"), (OutputGamma::Linear, "Linear")],
        );
        slider_row(
            ui,
            "Output EV",
            &mut self.cfg.exposure_stops,
            -2.0..=3.0,
            " EV",
            Some("Exposure applied to saved frames and video (does not change the preview's View EV)"),
        );

        sub_header(ui, "Video");
        toggle_row(ui, "Export video with FFmpeg", &mut self.enable_video)
            .on_hover_text("Streams frames straight into ffmpeg (must be on PATH)");
        if self.enable_video {
            segmented(
                ui,
                &mut self.video_codec,
                &[
                    (VideoCodec::H264Mp4, "H.264"),
                    (VideoCodec::Hevc10Mp4, "HEVC 10b"),
                    (VideoCodec::ProRes422Hq, "ProRes"),
                ],
            );
            slider_row(ui, "Frame rate", &mut self.video_fps, 1..=120, " fps", None);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("File").weak());
                ui.add(egui::TextEdit::singleline(&mut self.video_filename).desired_width(f32::INFINITY));
            });
        }

        ui.add_space(4.0);
        egui::CollapsingHeader::new(label(ph::SLIDERS_HORIZONTAL, "Advanced"))
            .id_salt("output_advanced")
            .default_open(self.enable_meteor_tiff)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Input gamma (non-RAW files)").weak());
                segmented(
                    ui,
                    &mut self.cfg.input_color,
                    &[(InputColorSpace::Srgb, "sRGB"), (InputColorSpace::Linear, "Linear")],
                );

                sub_header(ui, "Meteor trails");
                toggle_row(ui, "Layered TIFF of meteor frames", &mut self.enable_meteor_tiff).on_hover_text(
                    "Detect bright linear trails across all frames and save ONLY frames with trails as transparent 16-bit RGBA Photoshop layers (Tag 37724 / Lr16). Planes/satellites are tagged in layer names without deletion. Works alone even if 'Write image sequence' is off.",
                );
                if self.enable_meteor_tiff {
                    ui.label(egui::RichText::new("Sensitivity").weak());
                    segmented(
                        ui,
                        &mut self.meteor_sensitivity,
                        &[
                            (MeteorSensitivity::Low, "Low"),
                            (MeteorSensitivity::Medium, "Medium"),
                            (MeteorSensitivity::High, "High"),
                        ],
                    );
                    ui.label(egui::RichText::new("Coordinates").weak());
                    segmented(ui, &mut self.meteor_align_to_ref, &[(false, "Original"), (true, "Align to ref")])
                        .on_hover_text("Original keeps each meteor where it was captured; Align to ref star-aligns all layers onto one reference frame (radiant composite).");
                    if self.meteor_align_to_ref {
                        let ref_desc = if self.meteor_use_current_ref {
                            format!("Current preview frame (#{})", self.current_frame_idx + 1)
                        } else {
                            "Auto (middle frame)".to_string()
                        };
                        toggle_row(ui, "Use preview frame as anchor", &mut self.meteor_use_current_ref)
                            .on_hover_text(format!("Anchor reference frame: {ref_desc}"));
                    }
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("TIFF").weak());
                        ui.add(egui::TextEdit::singleline(&mut self.meteor_filename).desired_width(f32::INFINITY));
                    });
                }
            });
    }
}
