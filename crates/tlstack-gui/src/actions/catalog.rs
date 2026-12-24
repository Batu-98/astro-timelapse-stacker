//! Background star-catalog verification and in-app download actions.

use crate::prelude::*;
use tlstack_core::catalog::{find_catalog, user_catalog_dir, StarCatalog};
use tlstack_core::platesolve::BUDGET_SECONDS;
use tlstack_core::PlateSolveConfig;
use tlstack_core::catalog_download::{download_catalog, CatalogSource, DownloadProgress};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
pub(crate) enum CatalogStatus {
    Checking,
    Missing,
    Ready { version: String, path: PathBuf, catalog: Arc<StarCatalog> },
    Corrupt(String),
    Downloading(DownloadProgress),
    Failed(String),
}

fn resolve_catalog_dir(configured: Option<&Path>) -> Option<PathBuf> {
    match configured {
        Some(dir) => dir.join("manifest.json").is_file().then(|| dir.to_path_buf()),
        None => find_catalog(None),
    }
}

impl TlStackApp {
    pub(crate) fn catalog_busy(&self) -> bool {
        matches!(
            self.catalog_status,
            CatalogStatus::Checking | CatalogStatus::Downloading(_)
        )
    }

    /// Plate solving for photometric star colour: `None` when the option is off or the star
    /// catalog is not ready, in which case star colour stays catalog-free.
    pub(crate) fn star_color_solve_config(&self) -> Option<PlateSolveConfig> {
        let CatalogStatus::Ready { catalog, .. } = &self.catalog_status else {
            return None;
        };
        self.cfg.astro.wants_plate_solution().then(|| PlateSolveConfig {
            catalog: Arc::clone(catalog),
            optics: self.optics_override,
            budget: Duration::from_secs_f64(BUDGET_SECONDS),
            every_window: false,
        })
    }

    /// Say so when a run is about to start without the star catalog it asks for.
    pub(crate) fn warn_about_missing_catalog(&mut self, cfg: &StackConfig) {
        if cfg.astro.wants_plate_solution() && cfg.plate_solve.is_none() {
            if let Some(problem) = self.star_color_problem() {
                self.notify(ToastKind::Warning, problem);
            }
        }
    }

    /// Why star colours do not come from the catalog although the option is on.
    pub(crate) fn star_color_problem(&self) -> Option<String> {
        if !self.cfg.astro.wants_plate_solution() {
            return None;
        }
        Some(match &self.catalog_status {
            CatalogStatus::Ready { .. } => {
                self.stacked_preview.as_ref()?;
                match &self.star_color_refs {
                    Some(Ok(_)) => return None,
                    Some(Err(reason)) => format!(
                        "This frame has no sky position, so the preview uses the catalog-free colours. {reason} The focal length can be set under Sequence & Calibration."
                    ),
                    None => "Run Preview Window again to see the catalog colours.".into(),
                }
            }
            CatalogStatus::Checking => "The star catalog is being checked. Until then colours are catalog-free.".into(),
            CatalogStatus::Downloading(_) => "The star catalog is downloading. Until then colours are catalog-free.".into(),
            CatalogStatus::Missing | CatalogStatus::Corrupt(_) | CatalogStatus::Failed(_) => {
                "The star catalog is not installed, so colours stay catalog-free. Download it in Settings.".into()
            }
        })
    }

    pub(crate) fn is_catalog_downloading(&self) -> bool {
        matches!(self.catalog_status, CatalogStatus::Downloading(_))
    }

    pub(crate) fn start_catalog_check(&mut self) {
        if self.is_catalog_downloading() {
            return;
        }
        self.catalog_check_gen = self.catalog_check_gen.wrapping_add(1);
        let gen = self.catalog_check_gen;
        self.catalog_status = CatalogStatus::Checking;
        let configured = self.catalog_path.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let status = match resolve_catalog_dir(configured.as_deref()) {
                None => CatalogStatus::Missing,
                Some(dir) => match StarCatalog::open(&dir, true) {
                    Ok(cat) => CatalogStatus::Ready {
                        version: cat.version.clone(),
                        path: dir,
                        catalog: Arc::new(cat),
                    },
                    Err(e) => CatalogStatus::Corrupt(e.to_string()),
                },
            };
            let _ = tx.send(WorkerMsg::CatalogChecked { gen, status });
        });
    }

    pub(crate) fn request_catalog_download(&mut self) {
        if self.catalog_licence_accepted {
            self.start_catalog_download();
        } else {
            self.show_catalog_licence = true;
        }
    }

    pub(crate) fn accept_catalog_licence(&mut self) {
        self.catalog_licence_accepted = true;
        self.show_catalog_licence = false;
        self.start_catalog_download();
    }

    pub(crate) fn start_catalog_download(&mut self) {
        self.start_catalog_download_with(CatalogSource::default(), user_catalog_dir());
    }

    pub(crate) fn start_catalog_download_with(&mut self, source: CatalogSource, target: PathBuf) {
        if self.is_catalog_downloading() {
            return;
        }
        self.catalog_check_gen = self.catalog_check_gen.wrapping_add(1);
        self.catalog_status = CatalogStatus::Downloading(DownloadProgress {
            done_bytes: 0,
            total_bytes: 0,
            file: String::new(),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        self.catalog_cancel = Some(Arc::clone(&cancel));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut last_sent: Option<Instant> = None;
            let result = download_catalog(&source, &target, &cancel, &mut |p| {
                let is_complete = p.total_bytes > 0 && p.done_bytes == p.total_bytes;
                if is_complete || last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    last_sent = Some(Instant::now());
                    let _ = tx.send(WorkerMsg::CatalogProgress(p));
                }
            });
            let _ = tx.send(WorkerMsg::CatalogDownloaded(
                result.map_err(|e| e.to_string()),
            ));
        });
    }

    pub(crate) fn cancel_catalog_download(&self) {
        if let Some(flag) = &self.catalog_cancel {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn handle_catalog_checked(&mut self, gen: u64, status: CatalogStatus) {
        if gen == self.catalog_check_gen && !self.is_catalog_downloading() {
            self.catalog_status = status;
            // Settings shows the download itself.
            self.show_catalog_offer = matches!(self.catalog_status, CatalogStatus::Missing)
                && !self.catalog_offer_answered
                && !self.show_settings;
        }
    }

    /// No usable catalog, and none on its way.
    pub(crate) fn catalog_needs_install(&self) -> bool {
        matches!(
            self.catalog_status,
            CatalogStatus::Missing | CatalogStatus::Corrupt(_) | CatalogStatus::Failed(_)
        )
    }

    /// The user's answer to the one-time offer. A download goes on in Settings, which shows the
    /// data licence and the progress.
    pub(crate) fn answer_catalog_offer(&mut self, download: bool) {
        self.show_catalog_offer = false;
        self.catalog_offer_answered = true;
        if download {
            self.show_settings = true;
            self.request_catalog_download();
        }
    }

    pub(crate) fn handle_catalog_progress(&mut self, progress: DownloadProgress) {
        if self.is_catalog_downloading() {
            self.catalog_status = CatalogStatus::Downloading(progress);
        }
    }

    pub(crate) fn handle_catalog_downloaded(&mut self, result: Result<PathBuf, String>) {
        self.catalog_cancel = None;
        match result {
            Ok(_) => {
                self.catalog_path = None;
                self.notify(ToastKind::Success, "Star catalog installed.");
                self.catalog_status = CatalogStatus::Checking;
                self.start_catalog_check();
            }
            Err(e) => {
                self.catalog_status = CatalogStatus::Failed(e.clone());
                self.notify(ToastKind::Error, e);
            }
        }
    }
}
