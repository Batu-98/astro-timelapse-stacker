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

const DEFAULT_SIZE: [f32; 2] = [1320.0, 840.0];

/// eframe saves the size of a maximized window as its normal size too. Leaving the maximized state
/// (also by dragging the title bar) then gave a window as large as the screen, with the bottom bar
/// behind the taskbar or outside the screen.
fn restored_window(window: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if window.maximized == Some(true) {
        window.with_inner_size(DEFAULT_SIZE)
    } else {
        window
    }
}

fn main() -> eframe::Result<()> {
    tlstack_core::init_stderr_logger();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Timelapse Stacker — Night Sky Astro Stacker")
            .with_inner_size(DEFAULT_SIZE)
            .with_min_inner_size([960.0, 620.0])
            .with_icon(app_icon())
            .with_drag_and_drop(true),
        window_builder: Some(Box::new(restored_window)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maximized_window_gets_a_normal_size_to_go_back_to() {
        let saved = |maximized| egui::ViewportBuilder::default().with_inner_size([2560.0, 1369.0]).with_maximized(maximized);
        let window = restored_window(saved(true));
        assert_eq!((window.inner_size, window.maximized), (Some(DEFAULT_SIZE.into()), Some(true)));
        assert_eq!(restored_window(saved(false)).inner_size, Some(egui::vec2(2560.0, 1369.0)));
    }
}
