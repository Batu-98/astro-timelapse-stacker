//! Toast notifications: transient info messages and sticky warnings/errors/results.

use std::path::PathBuf;

use eframe::egui;
use egui::{Align2, CornerRadius, Rect, Stroke, Ui};

use crate::ui::icons::ph;
use crate::ui::theme::palette;

/// Seconds an info/success toast without actions stays on screen.
pub(crate) const INFO_TTL_SECS: f64 = 4.0;
/// Most toasts shown at once.
pub(crate) const MAX_VISIBLE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ToastAction {
    OpenFolder(PathBuf),
    NewSession,
    RemoveRecent(PathBuf),
}

impl ToastAction {
    fn label(&self) -> &'static str {
        match self {
            ToastAction::OpenFolder(_) => "Open folder",
            ToastAction::NewSession => "New session",
            ToastAction::RemoveRecent(_) => "Remove from recent",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
    pub actions: Vec<ToastAction>,
    pub sticky: bool,
    pub created: f64,
}

#[derive(Default)]
pub(crate) struct ToastQueue {
    toasts: Vec<Toast>,
    next_id: u64,
}

impl ToastQueue {
    pub(crate) fn push(&mut self, kind: ToastKind, text: String, actions: Vec<ToastAction>, now: f64) -> u64 {
        let sticky = matches!(kind, ToastKind::Warning | ToastKind::Error) || !actions.is_empty();
        // Same message again: refresh it instead of stacking copies.
        if let Some(pos) = self.toasts.iter().position(|t| t.kind == kind && t.text == text) {
            let mut t = self.toasts.remove(pos);
            t.created = now;
            t.sticky |= sticky;
            for a in actions {
                if !t.actions.contains(&a) {
                    t.actions.push(a);
                }
            }
            let id = t.id;
            self.toasts.push(t);
            return id;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.toasts.push(Toast { id, kind, text, actions, sticky, created: now });
        while self.toasts.len() > MAX_VISIBLE {
            // Oldest non-sticky first, then the oldest sticky message without actions.
            // Run results (toasts with actions) go only if nothing else is left.
            // The toast just pushed (last) is never the one evicted.
            let older = &self.toasts[..self.toasts.len() - 1];
            let idx = older
                .iter()
                .position(|t| !t.sticky)
                .or_else(|| older.iter().position(|t| t.actions.is_empty()))
                .unwrap_or(0);
            self.toasts.remove(idx);
        }
        id
    }

    pub(crate) fn dismiss(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    /// Drops previous run results (toasts carrying actions) when a new session or run starts,
    /// so a stale "New session" link cannot wipe the work that follows.
    pub(crate) fn clear_run_results(&mut self) {
        self.toasts.retain(|t| t.actions.is_empty());
    }

    pub(crate) fn prune(&mut self, now: f64) {
        self.toasts.retain(|t| t.sticky || now - t.created < INFO_TTL_SECS);
    }

    pub(crate) fn visible(&self) -> &[Toast] {
        &self.toasts
    }

    pub(crate) fn has_transient(&self) -> bool {
        self.toasts.iter().any(|t| !t.sticky)
    }
}

/// Draws the toasts stacked bottom-right inside `rect`, newest on top.
/// Returns the action link the user clicked, if any (dismisses that toast too).
pub(crate) fn show_toasts(ui: &mut Ui, queue: &mut ToastQueue, rect: Rect) -> Option<ToastAction> {
    let p = palette(ui.visuals());
    let mut clicked_action = None;
    let mut dismiss = None;
    let width = 340.0_f32.min(rect.width() - 24.0).max(160.0);
    let mut bottom = rect.bottom() - 12.0;
    let ctx = ui.ctx().clone();
    for t in queue.visible().iter() {
        let color = match t.kind {
            ToastKind::Info => p.accent,
            ToastKind::Success => p.ok,
            ToastKind::Warning => p.warn,
            ToastKind::Error => p.error,
        };
        let icon = match t.kind {
            ToastKind::Info => ph::INFO,
            ToastKind::Success => ph::CHECK_CIRCLE,
            ToastKind::Warning => ph::WARNING,
            ToastKind::Error => ph::X_CIRCLE,
        };
        let area = egui::Area::new(egui::Id::new(("toast", t.id)))
            .order(egui::Order::Foreground)
            .pivot(Align2::RIGHT_BOTTOM)
            .fixed_pos(egui::pos2(rect.right() - 12.0, bottom))
            .show(&ctx, |ui| {
                egui::Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.line))
                    .corner_radius(CornerRadius::same(8))
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(egui::Margin { left: 14, right: 8, top: 8, bottom: 8 })
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal_top(|ui| {
                            ui.label(egui::RichText::new(icon).color(color).size(16.0));
                            ui.vertical(|ui| {
                                ui.set_width(width - 56.0);
                                ui.add(egui::Label::new(egui::RichText::new(&t.text).color(p.text)).wrap().selectable(true));
                                if !t.actions.is_empty() {
                                    ui.horizontal(|ui| {
                                        for a in &t.actions {
                                            if ui.link(egui::RichText::new(a.label()).color(p.accent)).clicked() {
                                                clicked_action = Some(a.clone());
                                                dismiss = Some(t.id);
                                            }
                                        }
                                    });
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                if ui
                                    .add(egui::Button::new(egui::RichText::new(ph::X).color(p.muted)).frame(false))
                                    .on_hover_text("Dismiss")
                                    .clicked()
                                {
                                    dismiss = Some(t.id);
                                }
                            });
                        });
                    })
            });
        // Kind stripe on the left edge.
        let r = area.response.rect;
        ui.ctx()
            .layer_painter(area.response.layer_id)
            .rect_filled(Rect::from_min_max(r.left_top() + egui::vec2(0.0, 6.0), egui::pos2(r.left() + 3.0, r.bottom() - 6.0)), CornerRadius::same(2), color);
        bottom = r.top() - 8.0;
    }
    if let Some(id) = dismiss {
        queue.dismiss(id);
    }
    clicked_action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_toast_expires_after_ttl() {
        let mut q = ToastQueue::default();
        q.push(ToastKind::Info, "x".into(), vec![], 0.0);
        q.prune(3.9);
        assert_eq!(q.visible().len(), 1);
        q.prune(4.1);
        assert_eq!(q.visible().len(), 0);
    }

    #[test]
    fn sticky_toasts_never_expire() {
        let mut q = ToastQueue::default();
        q.push(ToastKind::Error, "boom".into(), vec![], 0.0);
        q.push(ToastKind::Success, "done".into(), vec![ToastAction::NewSession], 0.0);
        q.prune(10_000.0);
        assert_eq!(q.visible().len(), 2);
    }

    #[test]
    fn new_info_survives_full_sticky_stack() {
        let mut q = ToastQueue::default();
        for i in 0..MAX_VISIBLE {
            q.push(ToastKind::Error, format!("decode {i}"), vec![], 0.0);
        }
        let saved = q.push(ToastKind::Success, "Saved".into(), vec![], 1.0);
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert!(q.visible().iter().any(|t| t.id == saved));
        assert!(!q.visible().iter().any(|t| t.text == "decode 0"));
    }

    #[test]
    fn overflow_drops_oldest_non_sticky_first() {
        let mut q = ToastQueue::default();
        let e = q.push(ToastKind::Error, "e".into(), vec![], 0.0);
        for i in 0..5 {
            q.push(ToastKind::Info, format!("{i}"), vec![], i as f64);
        }
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert!(q.visible().iter().any(|t| t.id == e));
    }

    #[test]
    fn dismiss_removes_sticky() {
        let mut q = ToastQueue::default();
        let id = q.push(ToastKind::Error, "boom".into(), vec![], 0.0);
        q.dismiss(id);
        assert!(q.visible().is_empty());
    }
    #[test]
    fn overflow_never_evicts_run_results() {
        let mut q = ToastQueue::default();
        let run = q.push(ToastKind::Error, "batch failed".into(), vec![ToastAction::NewSession], 0.0);
        for i in 0..5 {
            q.push(ToastKind::Error, format!("decode {i}"), vec![], i as f64);
        }
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert!(q.visible().iter().any(|t| t.id == run));
    }

    #[test]
    fn duplicate_toast_is_merged() {
        let mut q = ToastQueue::default();
        q.push(ToastKind::Error, "same".into(), vec![], 0.0);
        q.push(ToastKind::Error, "same".into(), vec![], 1.0);
        assert_eq!(q.visible().len(), 1);
    }

    #[test]
    fn clear_run_results_removes_action_toasts() {
        let mut q = ToastQueue::default();
        q.push(ToastKind::Success, "done".into(), vec![ToastAction::NewSession], 0.0);
        let keep = q.push(ToastKind::Error, "other".into(), vec![], 0.0);
        q.clear_run_results();
        assert_eq!(q.visible().len(), 1);
        assert_eq!(q.visible()[0].id, keep);
    }
}
