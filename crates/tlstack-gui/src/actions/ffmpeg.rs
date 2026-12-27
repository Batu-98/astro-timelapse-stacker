//! The ffmpeg program that writes videos: looking for it, installing it, and what a run does
//! without it.

use crate::prelude::*;
use tlstack_core::catalog_download::DownloadProgress;
use tlstack_core::ffmpeg::{install_ffmpeg, FfmpegSource};
use tlstack_core::{find_ffmpeg, probe_ffmpeg, user_ffmpeg_dir};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Where to get ffmpeg from, for messages.
pub(crate) const FFMPEG_HINT: &str = "Install or choose it in Settings ▸ Video export (FFmpeg).";

#[derive(Clone, Debug)]
pub(crate) enum FfmpegStatus {
    Checking,
    Missing,
    Ready { version: String, path: PathBuf },
    Downloading(DownloadProgress),
    Failed(String),
}

impl TlStackApp {
    pub(crate) fn is_ffmpeg_downloading(&self) -> bool {
        matches!(self.ffmpeg_status, FfmpegStatus::Downloading(_))
    }

    /// No usable ffmpeg, and none on its way.
    pub(crate) fn ffmpeg_needs_install(&self) -> bool {
        matches!(self.ffmpeg_status, FfmpegStatus::Missing | FfmpegStatus::Failed(_))
    }

    /// Look for the program and ask for its version, in the background.
    pub(crate) fn start_ffmpeg_check(&mut self) {
        if self.is_ffmpeg_downloading() {
            return;
        }
        self.ffmpeg_check_gen = self.ffmpeg_check_gen.wrapping_add(1);
        self.ffmpeg_status = FfmpegStatus::Checking;
        let (gen, custom, tx) = (self.ffmpeg_check_gen, self.ffmpeg_path.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let status = match find_ffmpeg(custom.as_deref()) {
                None => FfmpegStatus::Missing,
                Some(path) => match probe_ffmpeg(&path) {
                    Ok(version) => FfmpegStatus::Ready { version, path },
                    Err(e) => FfmpegStatus::Failed(e.to_string()),
                },
            };
            let _ = tx.send(WorkerMsg::FfmpegChecked { gen, status });
        });
    }

    /// Results of an earlier check (another path, a download since) are dropped.
    pub(crate) fn handle_ffmpeg_checked(&mut self, gen: u64, status: FfmpegStatus) {
        if gen == self.ffmpeg_check_gen {
            self.ffmpeg_status = status;
        }
    }

    pub(crate) fn start_ffmpeg_install(&mut self) {
        if let Some(source) = FfmpegSource::for_this_system() {
            self.start_ffmpeg_install_with(source, user_ffmpeg_dir());
        }
    }

    pub(crate) fn start_ffmpeg_install_with(&mut self, source: FfmpegSource, target: PathBuf) {
        // A run may be using the program that would be replaced.
        if self.is_ffmpeg_downloading() || self.is_batch_running {
            return;
        }
        self.ffmpeg_check_gen = self.ffmpeg_check_gen.wrapping_add(1);
        self.ffmpeg_status =
            FfmpegStatus::Downloading(DownloadProgress { done_bytes: 0, total_bytes: 0, file: source.file.clone() });
        let cancel = Arc::new(AtomicBool::new(false));
        self.ffmpeg_cancel = Some(Arc::clone(&cancel));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let result = install_ffmpeg(&source, &target, &cancel, &mut |p| {
                let complete = p.total_bytes > 0 && p.done_bytes == p.total_bytes;
                if complete || last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    let _ = tx.send(WorkerMsg::FfmpegProgress(p));
                }
            });
            let _ = tx.send(WorkerMsg::FfmpegInstalled(result.map_err(|e| e.to_string())));
        });
    }

    pub(crate) fn cancel_ffmpeg_install(&self) {
        if let Some(flag) = &self.ffmpeg_cancel {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn handle_ffmpeg_progress(&mut self, progress: DownloadProgress) {
        if self.is_ffmpeg_downloading() {
            self.ffmpeg_status = FfmpegStatus::Downloading(progress);
        }
    }

    pub(crate) fn handle_ffmpeg_installed(&mut self, result: Result<PathBuf, String>) {
        self.ffmpeg_cancel = None;
        match result {
            Ok(_) => {
                self.ffmpeg_path = None;
                self.ffmpeg_status = FfmpegStatus::Checking;
                self.notify(ToastKind::Success, "FFmpeg installed.");
                self.start_ffmpeg_check();
            }
            Err(e) => {
                self.ffmpeg_status = FfmpegStatus::Failed(e.clone());
                self.notify(ToastKind::Error, format!("FFmpeg: {e}"));
            }
        }
    }

    /// Before a run: turn the video off when ffmpeg is missing and something else is written.
    /// `None` when the video is the only output, so that the run must not start.
    pub(crate) fn settle_video(&mut self, cfg: &mut StackConfig) -> Option<bool> {
        let left_out = cfg.leave_out_video_without_ffmpeg().ok();
        // A download goes on, with its progress and Cancel.
        if left_out != Some(false) && !self.is_ffmpeg_downloading() {
            self.ffmpeg_check_gen = self.ffmpeg_check_gen.wrapping_add(1);
            self.ffmpeg_status = FfmpegStatus::Missing;
        }
        left_out
    }

    /// Say why nothing starts, and open the place to change it.
    pub(crate) fn refuse_without_ffmpeg(&mut self) {
        self.show_settings = true;
        self.notify(ToastKind::Warning, format!("The video needs FFmpeg, which was not found. {FFMPEG_HINT}"));
    }
}
