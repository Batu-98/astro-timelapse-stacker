use crate::prelude::*;

pub(crate) enum WorkerMsg {
    FrameLoaded {
        session_id: u64,
        index: usize,
        image: LinearImage,
    },
    MastersBuilt {
        dark_key: Option<(Vec<PathBuf>, InputColorSpace)>,
        dark: Option<Arc<MasterDark>>,
        flat_key: Option<(Vec<PathBuf>, InputColorSpace)>,
        flat: Option<Arc<MasterFlat>>,
    },
    PreviewDone {
        session_id: u64,
        /// The frame that was on screen when the preview started.
        index: usize,
        input_color: InputColorSpace,
        result: Result<PreviewResult, String>,
    },
    BatchProgress(ProgressUpdate),
    /// A single image run needs more RAM than was free when it started.
    MemoryShort {
        frames: usize,
        required_mb: u64,
        available_mb: u64,
    },
    BatchDone {
        output_dir: PathBuf,
        result: Box<Result<RunReport, String>>,
    },
    QueueProgress {
        job_idx: usize,
        job_count: usize,
        job_label: String,
        update: ProgressUpdate,
    },
    QueueDone(Result<QueueSummary, String>),
    DemoGenerated(Result<PathBuf, String>),
    GpuInfoProbed(GpuDeviceInfo),
    CatalogChecked {
        gen: u64,
        status: crate::actions::CatalogStatus,
    },
    RcAstroChecked {
        gen: u64,
        status: crate::actions::RcAstroStatus,
    },
    CatalogProgress(tlstack_core::catalog_download::DownloadProgress),
    CatalogDownloaded(Result<PathBuf, String>),
    FfmpegChecked {
        gen: u64,
        status: crate::actions::FfmpegStatus,
    },
    FfmpegProgress(tlstack_core::catalog_download::DownloadProgress),
    FfmpegInstalled(Result<PathBuf, String>),
    MaskProgress {
        search: Arc<AtomicBool>,
        done: usize,
        total: usize,
    },
    MaskFound {
        search: Arc<AtomicBool>,
        result: Result<AutoMask, String>,
    },
    Error(String),
}

pub(crate) struct FrameLoadSlot {
    pub(crate) pending: Option<(u64, usize, PathBuf, InputColorSpace, ComputeSettings)>,
    pub(crate) shutdown: bool,
}

impl TlStackApp {
    pub(crate) fn spawn_frame_loader_worker(
        slot: Arc<(Mutex<FrameLoadSlot>, Condvar)>,
        tx: mpsc::Sender<WorkerMsg>,
    ) {
        std::thread::spawn(move || {
            let (lock, cvar) = &*slot;
            loop {
                let req = {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    while guard.pending.is_none() && !guard.shutdown {
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                    if guard.shutdown {
                        return;
                    }
                    guard.pending.take()
                };
                let Some((session_id, idx, path, input_color, compute)) = req else {
                    continue;
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // Decode + demosaic inside the bounded pool so Settings ▸ CPU profile applies here too.
                    compute.run_in_pool(|| {
                        decode_frame(&path, input_color).map(|dec| match dec {
                            DecodedFrame::Bayer(b) => tlstack_core::demosaic::demosaic_bayer(&b),
                            DecodedFrame::LinearRgb(img) => img,
                        })
                    })
                }));
                match outcome {
                    Ok(Ok(image)) => {
                        let _ = tx.send(WorkerMsg::FrameLoaded {
                            session_id,
                            index: idx,
                            image,
                        });
                    }
                    Ok(Err(e)) => {
                        let _ = tx.send(WorkerMsg::Error(format!("Frame decode failed: {e}")));
                    }
                    Err(p) => {
                        let _ = tx.send(WorkerMsg::Error(format!(
                            "Frame decode panicked: {}",
                            panic_payload_to_string(p)
                        )));
                    }
                }
            }
        });
    }

    pub(crate) fn poll_messages(&mut self, ctx: &egui::Context) {
        self.drop_outdated_mask_search();
        let mut got_any = false;
        while let Ok(msg) = self.rx.try_recv() {
            got_any = true;
            match msg {
                WorkerMsg::FrameLoaded {
                    session_id,
                    index,
                    image,
                } => {
                    if session_id == self.session_id && index == self.current_frame_idx {
                        self.is_loading_frame = false;
                        self.current_image = Some(image);
                        self.current_image_gen = self.current_image_gen.wrapping_add(1);
                        self.ensure_mask_initialized();
                        self.textures_dirty = true;
                    }
                }
                WorkerMsg::MastersBuilt {
                    dark_key,
                    dark,
                    flat_key,
                    flat,
                } => {
                    if dark_key.is_some() {
                        self.cached_dark_key = dark_key;
                        self.cached_master_dark = dark;
                    }
                    if flat_key.is_some() {
                        self.cached_flat_key = flat_key;
                        self.cached_master_flat = flat;
                    }
                }
                WorkerMsg::PreviewDone {
                    session_id,
                    index,
                    input_color,
                    result: Ok(res),
                } => {
                    self.is_previewing = false;
                    if session_id != self.session_id {
                        continue;
                    }
                    // Another frame is on screen by now; its picture must stay.
                    if index != self.current_frame_idx {
                        self.notify(ToastKind::Info, format!(
                            "Preview of frame {} finished, but another frame is shown now. Click Preview to stack this one.",
                            index + 1
                        ));
                        continue;
                    }
                    if input_color != self.cfg.input_color && self.input_color_matters() {
                        self.notify(
                            ToastKind::Info,
                            "The preview finished with the old input gamma. Click Preview to stack it again.",
                        );
                        continue;
                    }
                    self.current_image = Some(res.reference_image);
                    self.current_image_gen = self.current_image_gen.wrapping_add(1);
                    self.stacked_preview = Some(res.stacked_image);
                    self.corrected_preview = res.corrected_image.map(Arc::new);
                    self.preview_star_correction = res.star_correction;
                    self.preview_rc_astro = self.preview_rc_astro_pending;
                    self.preview_meteors = res.meteors;
                    self.preview_keeps = self.preview_keeps_pending;
                    self.meteors_shown = self.shown_meteors().is_some();
                    let mut scan_note = None;
                    if let (Some(frames), Some(mask)) = (self.scan_frames_pending.take(), res.scan_mask) {
                        scan_note = mask.note.clone();
                        self.found_scan_mask = Some((frames, mask));
                    }
                    self.star_color_refs = res.star_color_refs;
                    self.stacked_preview_gen = self.stacked_preview_gen.wrapping_add(1);
                    if self.sky_level_stale {
                        self.update_sky_level();
                    }
                    self.preview_stars = res.reference_stars;
                    self.view_mode = PreviewViewMode::Split;
                    self.textures_dirty = true;
                    let kind = if res.alignment_failures > 0 { ToastKind::Warning } else { ToastKind::Success };
                    self.preview_stats = if res.passthrough {
                        format!(
                            "Preview ready in {:.2}s | starless frame ({} stars): passed through without alignment",
                            res.elapsed_secs,
                            self.preview_stars.len()
                        )
                    } else if res.alignment_failures > 0 {
                        format!(
                            "Preview ready in {:.2}s | {} matched stars | RMS {:.2}px | skipped {} unaligned",
                            res.elapsed_secs, res.avg_inliers, res.avg_rms_px, res.alignment_failures
                        )
                    } else {
                        format!(
                            "Preview ready in {:.2}s | {} matched stars | RMS {:.2}px",
                            res.elapsed_secs, res.avg_inliers, res.avg_rms_px
                        )
                    };
                    self.notify(kind, self.preview_stats.clone());
                    if let Some(note) = scan_note {
                        self.notify(ToastKind::Warning, note);
                    }
                    if let Some(warn) = res.gpu_fallback_warning {
                        self.notify(ToastKind::Warning, warn);
                    }
                }
                WorkerMsg::PreviewDone {
                    session_id,
                    result: Err(e),
                    ..
                } => {
                    self.is_previewing = false;
                    if session_id == self.session_id {
                        self.notify(ToastKind::Error, format!("Preview error: {e}"));
                    }
                }
                WorkerMsg::BatchProgress(p) => {
                    let eta_part = p
                        .eta_secs
                        .filter(|e| *e > 0.5)
                        .map(|e| format!(" | ETA {}", format_eta(e)))
                        .unwrap_or_default();
                    let ram_part = p
                        .rss_mb
                        .map(|mb| format!(" | RAM {:.0}MB", mb))
                        .unwrap_or_default();
                    if let (Some(rss), Some(peak)) = (p.rss_mb, p.peak_rss_mb) {
                        self.cached_mem = Some(ProcessMemoryMb {
                            rss_mb: rss,
                            peak_rss_mb: peak,
                        });
                    }
                    let skip_part = if p.alignment_failures > 0 {
                        format!(" | skipped={}", p.alignment_failures)
                    } else {
                        String::new()
                    };
                    self.status_line = format!(
                        "{} — {} | {:.2} fps{}{} | stars={} rms={:.2}px{}",
                        p.stage,
                        p.current_frame_name,
                        p.frames_per_sec,
                        eta_part,
                        ram_part,
                        p.matched_stars,
                        p.rms_error_px,
                        skip_part
                    );
                    self.queue_progress_frac = None;
                    self.progress = Some(p);
                }
                WorkerMsg::MemoryShort { frames, required_mb, available_mb } => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    self.status_line.clear();
                    let disk_mb = self.current_image.as_ref().map_or(required_mb, |img| {
                        single_image_disk_bytes(frames, img.width, img.height) >> 20
                    });
                    self.ask_about_memory(MemoryShortfall {
                        frames,
                        required_mb,
                        available_mb,
                        disk_mb,
                        free_disk_mb: None,
                        then: AfterMemoryDialog::Run,
                    });
                }
                WorkerMsg::BatchDone { output_dir, result } => match *result {
                    Ok(report) => {
                        self.is_batch_running = false;
                        self.cancel_flag = None;
                        self.progress = None;
                        self.queue_progress_frac = None;
                        let peak_part = report
                            .peak_rss_mb
                            .map(|mb| format!(" | peak {:.0} MB", mb))
                            .unwrap_or_default();
                        let kept_part = report.kept_meteors.as_ref().map(|k| format!(" | {k}")).unwrap_or_default();
                        let meteor_part = match &report.meteor_report {
                            Some(mr) if mr.layers_written > 0 => format!(
                                " | Meteor TIFF: {} layers ({} Meteor, {} Plane?, {} Sat?)",
                                mr.layers_written, mr.meteor_count, mr.plane_count, mr.satellite_count
                            ),
                            Some(mr) => format!(" | Meteor scan: {}", mr.nothing_written()),
                            None => String::new(),
                        } + &kept_part;
                        let summary = if report.frames_combined > 0 {
                            single_image_summary(&report, &peak_part)
                        } else if report.output_frames == 0 && report.meteor_report.is_some() {
                            format!(
                                "Meteor scan done in {:.2}s{}!{}",
                                report.elapsed_secs,
                                peak_part,
                                meteor_part
                            )
                        } else if report.alignment_failures > 0 {
                            format!(
                                "Done! {} stacked frames in {:.2}s ({:.2} fps{}) | avg stars={:.1}, avg RMS={:.2}px | skipped {} unaligned{}",
                                report.output_frames,
                                report.elapsed_secs,
                                report.output_frames as f64 / report.elapsed_secs.max(1e-6),
                                peak_part,
                                report.avg_matched_stars,
                                report.avg_rms_error_px,
                                report.alignment_failures,
                                meteor_part
                            )
                        } else {
                            format!(
                                "Done! {} stacked frames in {:.2}s ({:.2} fps{}) | avg stars={:.1}, avg RMS={:.2}px{}",
                                report.output_frames,
                                report.elapsed_secs,
                                report.output_frames as f64 / report.elapsed_secs.max(1e-6),
                                peak_part,
                                report.avg_matched_stars,
                                report.avg_rms_error_px,
                                meteor_part
                            )
                        };
                        let summary = if report.passthrough_frames > 0 && report.frames_combined == 0 {
                            format!("{summary} | {} starless passed through", report.passthrough_frames)
                        } else {
                            summary
                        };
                        let mut summary = summary + &star_color_summary(&report);
                        if self.video_left_out {
                            summary += " | no video: FFmpeg was not found";
                        }
                        let unaligned_single = report.frames_combined > 0 && report.passthrough_frames > 0;
                        let kind = if report.alignment_failures > 0 || unaligned_single || self.video_left_out {
                            ToastKind::Warning
                        } else {
                            ToastKind::Success
                        };
                        let mut actions = Vec::new();
                        if !output_dir.as_os_str().is_empty() {
                            actions.push(ToastAction::OpenFolder(output_dir));
                        }
                        actions.push(ToastAction::NewSession);
                        self.status_line.clear();
                        self.notify_with(kind, summary, actions);
                        // With BlurXTerminator on, the panel already says that this tool is left out.
                        if let Some(stars) = report.star_correction.filter(|_| !self.rc_astro_in_use().bxt_enabled) {
                            let kind = if stars.skipped.is_some() { ToastKind::Warning } else { ToastKind::Info };
                            self.notify(kind, stars.to_string());
                        }
                        if let Some(note) = report.scan_mask_note {
                            self.notify(ToastKind::Warning, note);
                        }
                        if let Some(warn) = report.gpu_fallback_warning {
                            self.notify(ToastKind::Warning, warn);
                        }
                    }
                    Err(e) => {
                        self.is_batch_running = false;
                        self.cancel_flag = None;
                        self.progress = None;
                        self.queue_progress_frac = None;
                        let msg = format!("Batch stopped: {e}");
                        self.status_line.clear();
                        self.notify(ToastKind::Error, msg);
                    }
                },
                WorkerMsg::QueueProgress {
                    job_idx,
                    job_count,
                    job_label,
                    update,
                } => {
                    let inner = if update.total_outputs > 0 {
                        update.completed_outputs as f32 / update.total_outputs as f32
                    } else {
                        0.0
                    };
                    self.queue_progress_frac =
                        Some(((job_idx as f32) + inner) / (job_count.max(1) as f32));
                    let eta_part = update
                        .eta_secs
                        .filter(|e| *e > 0.5)
                        .map(|e| format!(" | ETA {}", format_eta(e)))
                        .unwrap_or_default();
                    let ram_part = update
                        .rss_mb
                        .map(|mb| format!(" | RAM {:.0}MB", mb))
                        .unwrap_or_default();
                    if let (Some(rss), Some(peak)) = (update.rss_mb, update.peak_rss_mb) {
                        self.cached_mem = Some(ProcessMemoryMb {
                            rss_mb: rss,
                            peak_rss_mb: peak,
                        });
                    }
                    self.status_line = format!(
                        "[Job {}/{}: {}] {} | {:.2} fps{}{} | stars={} rms={:.2}px",
                        job_idx + 1,
                        job_count,
                        job_label,
                        update.current_frame_name,
                        update.frames_per_sec,
                        eta_part,
                        ram_part,
                        update.matched_stars,
                        update.rms_error_px
                    );
                    self.progress = Some(update);
                }
                WorkerMsg::QueueDone(Ok(sum)) => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let peak_part = sum
                        .peak_rss_mb
                        .map(|mb| format!(" | peak {:.0} MB", mb))
                        .unwrap_or_default();
                    let skip_part = if sum.alignment_failures > 0 {
                        format!(" | skipped {} unaligned", sum.alignment_failures)
                    } else {
                        String::new()
                    };
                    let meteor_part = if sum.total_meteor_layers > 0 {
                        format!(" | {} meteor layers", sum.total_meteor_layers)
                    } else {
                        String::new()
                    };
                    let notes: String = (sum.skipped.iter().map(|s| format!("\nNot run: {s}")))
                        .chain(sum.remarks.iter().map(|s| format!("\nCheck {s}")))
                        .collect();
                    let summary = format!(
                        "Queue done! {} job(s), {} frames in {:.2}s ({:.2} fps{}){}{}{notes}",
                        sum.jobs_completed,
                        sum.total_output_frames,
                        sum.elapsed_secs,
                        sum.total_output_frames as f64 / sum.elapsed_secs.max(1e-6),
                        peak_part,
                        skip_part,
                        meteor_part
                    );
                    let kind = if sum.alignment_failures > 0 || !notes.is_empty() {
                        ToastKind::Warning
                    } else {
                        ToastKind::Success
                    };
                    self.status_line.clear();
                    self.notify_with(kind, summary, vec![ToastAction::NewSession]);
                }
                WorkerMsg::QueueDone(Err(e)) => {
                    self.is_batch_running = false;
                    self.cancel_flag = None;
                    self.progress = None;
                    self.queue_progress_frac = None;
                    let msg = format!("Queue stopped: {e}");
                    self.status_line.clear();
                    self.notify(ToastKind::Error, msg);
                }
                WorkerMsg::DemoGenerated(Ok(dir)) => {
                    self.load_input_dir(dir);
                }
                WorkerMsg::DemoGenerated(Err(e)) => {
                    self.notify(ToastKind::Error, format!("Demo generation failed: {e}"));
                }
                WorkerMsg::GpuInfoProbed(info) => {
                    self.cached_gpu_info = Some(info);
                }
                WorkerMsg::CatalogChecked { gen, status } => {
                    self.handle_catalog_checked(gen, status);
                }
                WorkerMsg::RcAstroChecked { gen, status } => self.handle_rc_astro_checked(gen, status),
                WorkerMsg::FfmpegChecked { gen, status } => self.handle_ffmpeg_checked(gen, status),
                WorkerMsg::FfmpegProgress(progress) => self.handle_ffmpeg_progress(progress),
                WorkerMsg::FfmpegInstalled(result) => self.handle_ffmpeg_installed(result),
                WorkerMsg::CatalogProgress(progress) => {
                    self.handle_catalog_progress(progress);
                }
                WorkerMsg::CatalogDownloaded(result) => {
                    self.handle_catalog_downloaded(result);
                }
                WorkerMsg::MaskProgress { search, done, total } => self.handle_mask_progress(&search, done, total),
                WorkerMsg::MaskFound { search, result } => self.handle_mask_found(&search, result),
                WorkerMsg::Error(e) => {
                    self.is_loading_frame = false;
                    self.notify(ToastKind::Error, e);
                }
            }
        }

        if got_any
            || self.is_loading_frame
            || self.is_previewing
            || self.is_batch_running
            || self.catalog_busy()
            || matches!(
                self.ffmpeg_status,
                crate::actions::FfmpegStatus::Checking | crate::actions::FfmpegStatus::Downloading(_)
            )
            || matches!(self.rc_astro_status, crate::actions::RcAstroStatus::Checking)
            || self.mask_search.is_some()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

}

/// Result line of a single image stack: how many frames it holds and where it is.
/// How many frames got their star colours from the catalog; empty when that was not asked for.
fn star_color_summary(report: &RunReport) -> String {
    if report.plate_solutions.is_empty() {
        return String::new();
    }
    let photometric = report
        .star_colors
        .iter()
        .filter(|c| c.result.method == Some(StarColorMode::Photometric))
        .count();
    format!(" | catalog star colours: {photometric} of {} frames", report.star_colors.len())
}

fn single_image_summary(report: &RunReport, peak_part: &str) -> String {
    let (used, total) = (report.frames_combined, report.input_frames);
    let count = if used == total { format!("{total}") } else { format!("{used} of {total}") };
    let file = report
        .output_paths
        .first()
        .and_then(|p| p.file_name())
        .map(|n| format!(" into {}", n.to_string_lossy()))
        .unwrap_or_default();
    let note = if report.passthrough_frames > 0 {
        let what = if used == 1 { "it was saved alone" } else { "the frames were not aligned" };
        format!(" | The reference frame has too few stars, so {what}. Open a clearer frame and run again.")
    } else if used < total {
        format!(" | avg RMS={:.2}px | {} could not be aligned", report.avg_rms_error_px, total - used)
    } else {
        format!(" | avg RMS={:.2}px", report.avg_rms_error_px)
    };
    let parts = if report.in_parts { " | processed in parts" } else { "" };
    format!("Done! {count} frames combined{file} in {:.1}s{peak_part}{parts}{note}", report.elapsed_secs)
}
