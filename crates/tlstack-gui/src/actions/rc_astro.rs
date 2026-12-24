//! The user's own RC Astro tools: the switch in Program Settings, and what a run gets from it.

use crate::prelude::*;
use tlstack_core::{find_rc_astro, probe_rc_astro, RcAstroInfo, RcAstroSettings};

/// State of the program, asked for only while the switch is on.
#[derive(Clone, Debug)]
pub(crate) enum RcAstroStatus {
    Unknown,
    Checking,
    Ready(RcAstroInfo),
    Failed(String),
}

impl RcAstroStatus {
    /// Licences of BXT and NXT. While they are unknown, nothing is held back.
    pub(crate) fn licences(&self) -> (bool, bool) {
        match self {
            RcAstroStatus::Ready(info) => (info.bxt, info.nxt),
            _ => (true, true),
        }
    }
}

impl TlStackApp {
    /// Look for the program and ask for its version and licences, in the background.
    pub(crate) fn start_rc_astro_check(&mut self) {
        self.rc_astro_check_gen = self.rc_astro_check_gen.wrapping_add(1);
        if !self.rc_astro_on {
            self.rc_astro_status = RcAstroStatus::Unknown;
            return;
        }
        self.rc_astro_status = RcAstroStatus::Checking;
        let (gen, custom, tx) = (self.rc_astro_check_gen, self.rc_astro_path.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let status = match find_rc_astro(custom.as_deref()) {
                None => RcAstroStatus::Failed("Not found. Install RC Astro's command line tool, or pick the program.".into()),
                Some(exe) => match probe_rc_astro(&exe) {
                    Ok(info) => RcAstroStatus::Ready(info),
                    Err(e) => RcAstroStatus::Failed(e.to_string()),
                },
            };
            let _ = tx.send(WorkerMsg::RcAstroChecked { gen, status });
        });
    }

    /// Results of an earlier check (another path, switched off since) are dropped.
    pub(crate) fn handle_rc_astro_checked(&mut self, gen: u64, status: RcAstroStatus) {
        if gen == self.rc_astro_check_gen {
            self.rc_astro_status = status;
        }
    }

    /// The program a run uses; `None` while the switch or both tools are off. A program that is
    /// missing is passed on, so the run stops with a message instead of leaving the tools out.
    pub(crate) fn rc_astro_program(&self) -> Option<PathBuf> {
        (self.rc_astro_on && self.cfg.rc_astro.is_active()).then(|| {
            find_rc_astro(self.rc_astro_path.as_deref())
                .or_else(|| self.rc_astro_path.clone())
                .unwrap_or_else(|| PathBuf::from("rc-astro"))
        })
    }

    /// What the tools do now. Strengths of tools that are off do not count.
    pub(crate) fn rc_astro_in_use(&self) -> RcAstroSettings {
        let (set, off) = (self.cfg.rc_astro, RcAstroSettings::default());
        let bxt = self.rc_astro_on && set.bxt_enabled;
        let nxt = self.rc_astro_on && set.nxt_enabled;
        RcAstroSettings {
            bxt_enabled: bxt,
            bxt_sharpen: if bxt { set.bxt_sharpen } else { off.bxt_sharpen },
            nxt_enabled: nxt,
            nxt_denoise: if nxt { set.nxt_denoise } else { off.nxt_denoise },
            nxt_color: if nxt { set.nxt_color } else { off.nxt_color },
        }
    }

    /// The stacked preview was made with other RC Astro settings than those shown now.
    pub(crate) fn rc_astro_preview_outdated(&self) -> bool {
        self.stacked_preview.is_some() && self.preview_rc_astro != self.rc_astro_in_use()
    }

    /// Whether the star shape correction works now. BlurXTerminator does the same itself.
    pub(crate) fn star_shape_in_use(&self) -> bool {
        let astro = &self.cfg.astro;
        astro.star_shape_enabled && astro.star_shape_strength > 1e-3 && !self.rc_astro_in_use().bxt_enabled
    }

    /// The stacked preview was made without the star shape correction that is on now.
    pub(crate) fn star_shape_preview_outdated(&self) -> bool {
        let left_out = self.preview_star_correction.is_none() || self.preview_rc_astro.bxt_enabled;
        self.stacked_preview.is_some() && self.star_shape_in_use() && left_out
    }

    /// Show the other stack when the correction starts or stops to work, whichever switch did it.
    pub(crate) fn redraw_when_star_shape_switches(&mut self) {
        let in_use = self.star_shape_in_use();
        if std::mem::replace(&mut self.star_shape_shown, in_use) != in_use {
            self.schedule_preview_refresh();
        }
    }

    /// Tell the user when a chosen preset wants tools that the switch keeps off.
    pub(crate) fn note_rc_astro_left_out(&mut self) {
        if self.cfg.rc_astro.is_active() && !self.rc_astro_on {
            self.notify(
                ToastKind::Info,
                "This preset uses RC Astro, which is off in Program Settings. It is left out.",
            );
        }
    }
}
