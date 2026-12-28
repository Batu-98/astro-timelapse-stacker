use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::widgets::*;

impl TlStackApp {
    pub(crate) fn section_window(&mut self, ui: &mut egui::Ui) {
        let single = self.output_mode == OutputMode::SingleImage;
        if single {
            info_box(ui, ph::INFO, "Single image uses all included frames. These settings only affect the preview.");
        }
        slider_row(
            ui,
            "Frames per stack (N)",
            &mut self.cfg.window_size,
            1..=15,
            "",
            Some("Number of consecutive frames combined into each output frame (higher = lower noise, 1 = no stacking)"),
        );
        let max_stride = self.cfg.window_size.max(1);
        if self.cfg.stride > max_stride {
            self.cfg.stride = max_stride;
        }
        slider_row(
            ui,
            "Stride",
            &mut self.cfg.stride,
            1..=max_stride,
            "",
            Some("Step between consecutive windows: 1 = smooth sliding window, N = non-overlapping blocks"),
        );

        ui.label(egui::RichText::new("Mode").weak());
        // 1 = sliding, 2 = blocks, 0 = custom stride (neither segment highlighted)
        let mut mode: u8 = if self.cfg.stride == 1 {
            1
        } else if self.cfg.stride == self.cfg.window_size {
            2
        } else {
            0
        };
        if segmented(ui, &mut mode, &[(1, "Sliding (1)"), (2, "Blocks (N)")]).changed() {
            self.cfg.stride = if mode == 1 { 1 } else { self.cfg.window_size };
        }

        ui.label(egui::RichText::new("Sequence edges").weak());
        segmented(
            ui,
            &mut self.cfg.edge_handling,
            &[(EdgeHandling::FullWindowsOnly, "Full windows only"), (EdgeHandling::KeepFrameCount, "Keep frame count")],
        );

        let active = self.enabled_frame_count();
        if active > 0 && !single {
            match plan_windows(active, self.cfg.window_size, self.cfg.stride, self.cfg.edge_handling) {
                Ok(w) => {
                    let secs = w.len() as f32 / self.video_fps.max(1) as f32;
                    let noise = match self.cfg.window_size {
                        1 => "No stacking, so noise is unchanged.".to_string(),
                        n => format!("Noise about {:.2}x lower.", (n as f32).sqrt()),
                    };
                    info_box(
                        ui,
                        ph::INFO,
                        format!(
                            "{active} enabled frames {} {} output frames, about {secs:.1} s at {} fps. {noise}",
                            ph::ARROW_RIGHT,
                            w.len(),
                            self.video_fps
                        ),
                    );
                }
                Err(_) => info_box(
                    ui,
                    ph::WARNING,
                    format!("Need at least {} enabled frames (currently {active}).", self.cfg.window_size),
                ),
            }
        }
    }
}
