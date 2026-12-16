//! Phosphor icon font (Regular variant) and small helpers for icon + text labels.

use crate::prelude::*;

pub(crate) use egui_phosphor::regular as ph;

/// Registers the Phosphor icon glyphs as a fallback of the proportional font family.
pub(crate) fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

/// `"{icon}  {text}"`: an icon glyph followed by a label.
pub(crate) fn label(icon: &str, text: &str) -> String {
    format!("{icon}  {text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_puts_icon_first() {
        assert_eq!(label("X", "Fit"), "X  Fit");
    }
}
