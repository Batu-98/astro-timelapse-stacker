//! Debug-only widget gallery (Ctrl+Shift+G) for checking the widget kit in both themes.

use crate::prelude::*;
use crate::ui::icons::ph;
use crate::ui::widgets::*;

#[derive(Clone)]
struct GalleryState {
    open: bool,
    on: bool,
    seg: u8,
    n: u32,
    ev: f32,
}

impl Default for GalleryState {
    fn default() -> Self {
        Self { open: std::env::var_os("TLSTACK_GALLERY").is_some(), on: true, seg: 0, n: 5, ev: 0.0 }
    }
}

pub(crate) fn show(ctx: &egui::Context) {
    let id = egui::Id::new("widget_gallery");
    let mut st: GalleryState = ctx.data_mut(|d| d.get_temp(id).unwrap_or_default());
    if ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::G)) {
        st.open = !st.open;
    }
    let mut open = st.open;
    egui::Window::new("Widget gallery").open(&mut open).default_width(320.0).show(ctx, |ui| {
        toggle_row(ui, "Hot-pixel removal", &mut st.on);
        segmented(ui, &mut st.seg, &[(0, "Kappa-Sigma"), (1, "Mean"), (2, "Median")]);
        slider_row(ui, "Frames per stack (N)", &mut st.n, 2..=15, "", None);
        slider_row(ui, "Output EV", &mut st.ev, -3.0..=3.0, " EV", Some("Exposure applied to saved frames"));
        sub_header(ui, "Calibration");
        info_box(ui, ph::INFO, format!("300 enabled frames {} 296 output frames, about 12.3 s at 24 fps", ph::ARROW_RIGHT));
        path_chip(ui, ph::FOLDER_OPEN, Some(Path::new(r"G:\Astro\2026-08 Kaz Daglari\very long folder name\TL01")), "No folder", Some(300));
        path_chip(ui, ph::EXPORT, None, "No output folder", None);
        ui.horizontal(|ui| {
            icon_button(ui, ph::HAND, "Pan (P)", false);
            icon_button(ui, ph::PAINT_BRUSH, "Paint sky (B)", true);
            primary_button(ui, ph::PLAY, "Start Stacking", true);
        });
    });
    st.open = open;
    ctx.data_mut(|d| d.insert_temp(id, st));
}
