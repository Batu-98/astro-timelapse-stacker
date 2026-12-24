//! Dark / light palettes, typography and spacing for the whole app.

use crate::prelude::*;
use egui::{Color32, CornerRadius, FontId, Stroke, TextStyle, Visuals};

/// User-facing theme preference, persisted across sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) enum ThemeChoice {
    #[default]
    System,
    Dark,
    Light,
}

impl From<ThemeChoice> for egui::ThemePreference {
    fn from(c: ThemeChoice) -> Self {
        match c {
            ThemeChoice::System => egui::ThemePreference::System,
            ThemeChoice::Dark => egui::ThemePreference::Dark,
            ThemeChoice::Light => egui::ThemePreference::Light,
        }
    }
}

/// Background of the image preview area; dark in both themes so photo colours read correctly.
pub(crate) const CANVAS_BG: Color32 = Color32::from_rgb(7, 8, 12);

/// Semantic colours that egui's `Visuals` has no slot for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Palette {
    pub(crate) accent: Color32,
    pub(crate) accent_weak: Color32,
    pub(crate) ok: Color32,
    pub(crate) warn: Color32,
    pub(crate) error: Color32,
    pub(crate) text: Color32,
    pub(crate) muted: Color32,
    pub(crate) faint: Color32,
    pub(crate) field: Color32,
    pub(crate) card: Color32,
    pub(crate) line: Color32,
}

const DARK: Palette = Palette {
    accent: Color32::from_rgb(0x5B, 0x8C, 0xFF),
    accent_weak: Color32::from_rgb(0x2D, 0x4A, 0x8C),
    ok: Color32::from_rgb(0x4C, 0xC3, 0x8A),
    warn: Color32::from_rgb(0xF0, 0xB4, 0x4C),
    error: Color32::from_rgb(0xEF, 0x5B, 0x5B),
    text: Color32::from_rgb(0xDD, 0xE2, 0xEE),
    muted: Color32::from_rgb(0x8A, 0x92, 0xA8),
    faint: Color32::from_rgb(0x7D, 0x86, 0xA0),
    field: Color32::from_rgb(0x0E, 0x10, 0x16),
    card: Color32::from_rgb(0x1B, 0x1F, 0x2A),
    line: Color32::from_rgb(0x27, 0x2C, 0x39),
};

const LIGHT: Palette = Palette {
    accent: Color32::from_rgb(0x2F, 0x63, 0xE0),
    accent_weak: Color32::from_rgb(0xD9, 0xE4, 0xFF),
    ok: Color32::from_rgb(0x1F, 0x9D, 0x63),
    warn: Color32::from_rgb(0xC9, 0x86, 0x12),
    error: Color32::from_rgb(0xD9, 0x3D, 0x3D),
    text: Color32::from_rgb(0x1D, 0x22, 0x30),
    muted: Color32::from_rgb(0x5D, 0x65, 0x79),
    faint: Color32::from_rgb(0x65, 0x6D, 0x82),
    field: Color32::from_rgb(0xEE, 0xF0, 0xF5),
    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    line: Color32::from_rgb(0xDC, 0xDF, 0xE7),
};

/// Palette matching the given visuals (chosen by `dark_mode`).
pub(crate) fn palette(v: &Visuals) -> Palette {
    if v.dark_mode {
        DARK
    } else {
        LIGHT
    }
}

fn build_visuals(mut v: Visuals, p: Palette, panel: Color32, window_bg: Color32, hover: Color32) -> Visuals {
    v.panel_fill = panel;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0_f32, p.line);
    v.extreme_bg_color = p.field;
    v.faint_bg_color = window_bg;
    v.code_bg_color = p.field;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.override_text_color = None;
    v.window_corner_radius = CornerRadius::same(9);
    v.menu_corner_radius = CornerRadius::same(9);
    v.selection.bg_fill = p.accent_weak;
    v.selection.stroke = Stroke::new(1.0_f32, if v.dark_mode { Color32::WHITE } else { p.accent });
    v.slider_trailing_fill = true;

    let r = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = panel;
    w.noninteractive.weak_bg_fill = panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.noninteractive.corner_radius = r;

    w.inactive.bg_fill = p.field;
    w.inactive.weak_bg_fill = p.card;
    w.inactive.bg_stroke = Stroke::new(1.0_f32, p.line);
    w.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.inactive.corner_radius = r;

    w.hovered.bg_fill = hover;
    w.hovered.weak_bg_fill = hover;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent.gamma_multiply(0.6));
    w.hovered.fg_stroke = Stroke::new(1.5_f32, p.text);
    w.hovered.corner_radius = r;

    w.active.bg_fill = p.accent_weak;
    w.active.weak_bg_fill = p.accent_weak;
    w.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    w.active.fg_stroke = Stroke::new(1.5_f32, p.text);
    w.active.corner_radius = r;

    w.open.bg_fill = p.card;
    w.open.weak_bg_fill = p.card;
    w.open.bg_stroke = Stroke::new(1.0_f32, p.line);
    w.open.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.open.corner_radius = r;
    v
}

pub(crate) fn dark_visuals() -> Visuals {
    build_visuals(
        Visuals::dark(),
        DARK,
        Color32::from_rgb(0x16, 0x19, 0x22),
        Color32::from_rgb(0x12, 0x14, 0x1B),
        Color32::from_rgb(0x22, 0x28, 0x38),
    )
}

pub(crate) fn light_visuals() -> Visuals {
    build_visuals(
        Visuals::light(),
        LIGHT,
        Color32::from_rgb(0xF7, 0xF8, 0xFB),
        Color32::from_rgb(0xEC, 0xEE, 0xF3),
        Color32::from_rgb(0xE8, 0xEB, 0xF2),
    )
}

fn style_tweaks(style: &mut egui::Style) {
    use egui::FontFamily::{Monospace, Proportional};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(17.0, Proportional)),
        (TextStyle::Body, FontId::new(14.0, Proportional)),
        (TextStyle::Button, FontId::new(14.0, Proportional)),
        (TextStyle::Small, FontId::new(12.0, Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, Monospace)),
    ]
    .into();
    let s = &mut style.spacing;
    s.item_spacing = egui::vec2(8.0, 7.0);
    s.button_padding = egui::vec2(10.0, 5.0);
    s.interact_size.y = 26.0;
    s.slider_width = 220.0;
    s.menu_margin = egui::Margin::same(6);
    style.interaction.selectable_labels = false;
}

/// Installs both palettes and the typography, then selects `choice`.
pub(crate) fn install(ctx: &egui::Context, choice: ThemeChoice) {
    ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
    ctx.set_visuals_of(egui::Theme::Light, light_visuals());
    ctx.all_styles_mut(style_tweaks);
    ctx.set_theme(egui::ThemePreference::from(choice));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_differ_by_mode() {
        assert!(dark_visuals().dark_mode && !light_visuals().dark_mode);
        assert_ne!(palette(&dark_visuals()).accent, palette(&light_visuals()).accent);
    }

    fn relative_luminance(c: Color32) -> f64 {
        let lin = |ch: u8| {
            let s = ch as f64 / 255.0;
            if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn faint_text_meets_wcag_aa_contrast() {
        for (name, v) in [("dark", dark_visuals()), ("light", light_visuals())] {
            let p = palette(&v);
            for (bg_name, bg) in [("card", p.card), ("field", p.field), ("panel_fill", v.panel_fill)] {
                let ratio = contrast_ratio(p.faint, bg);
                assert!(ratio >= 4.5, "{name}: faint on {bg_name} contrast is {ratio:.2} (< 4.5)");
            }
        }
    }
}
