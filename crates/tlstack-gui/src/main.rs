#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app;
pub(crate) mod panels;
mod prelude;
mod shortcuts;
mod state;
mod ui;
mod util;
mod worker;

use crate::prelude::*;

fn main() -> eframe::Result<()> {
    tlstack_core::init_stderr_logger();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Timelapse Stacker — Night Sky Astro Stacker")
            .with_inner_size([1320.0, 840.0])
            .with_min_inner_size([960.0, 620.0])
            .with_icon(app_icon())
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "Timelapse Stacker",
        options,
        Box::new(|cc| Ok(Box::new(TlStackApp::new(cc)))),
    )
}

/// Window and taskbar icon: a blue star on a dark tile (256 x 256 raw RGBA, see `assets/icon.png`).
fn app_icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../assets/icon-256.rgba").to_vec(),
        width: 256,
        height: 256,
    }
}
