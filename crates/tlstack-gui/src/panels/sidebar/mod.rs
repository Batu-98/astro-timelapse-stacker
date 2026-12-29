use crate::prelude::*;

mod align;
mod astro;
pub(crate) mod develop;
pub(crate) mod layers;
mod card;
mod crop;
mod mask;
mod model;
mod output;
mod queue;
mod sequence;
mod window;

pub(crate) use model::{Section, Status};

impl TlStackApp {
    pub(crate) fn show_sidebar(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::same(10));
        egui::SidePanel::left("controls_panel")
            .default_width(340.0)
            .min_width(300.0)
            .resizable(true)
            .frame(frame)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                    for s in Section::ALL {
                        let open = self.open_section == Some(s);
                        let summary = self.section_summary(s);
                        let status = self.section_status(s);
                        let clicked = card::card(ui, open, s, &summary, status, |ui| match s {
                            Section::Sequence => self.section_sequence(ui),
                            Section::Window => self.section_window(ui),
                            Section::Align => self.section_align(ui),
                            Section::Astro => self.section_astro(ui),
                            Section::Mask => self.section_mask(ui),
                            Section::Develop => self.section_develop(ui),
                            Section::Output => self.section_output(ui),
                            Section::Queue => self.section_queue(ui),
                        });
                        if clicked {
                            self.set_open_section(if open { None } else { Some(s) });
                        }
                        ui.add_space(8.0);
                    }
                });
            });
    }
}
