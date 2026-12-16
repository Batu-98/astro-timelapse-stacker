//! Resource control (`PerformanceProfile`, thread pool budgeting, proxy cache limits)
//! and future-ready compute backend abstraction (`ComputeMode`).

use serde::{Deserialize, Serialize};

/// Preset CPU utilization profiles controlling worker thread count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PerformanceProfile {
    /// ~40% of logical CPU cores — keeps the desktop responsive during long stacks.
    Eco,
    /// ~75% of logical CPU cores — strong speed while leaving headroom for UI & OS.
    #[default]
    Balanced,
    /// 100% of logical CPU cores — maximum throughput for dedicated batch runs.
    Max,
}

impl PerformanceProfile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Eco => "Eco (40%)",
            Self::Balanced => "Balanced (75%)",
            Self::Max => "Max (100%)",
        }
    }
}

/// Compute backend selection (`CPU`, `GPU`, or `AutoFastest` which keeps interactive proxies
/// `<= 2 MP` on CPU and accelerates full-resolution Refresh & Batch Export on GPU).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComputeMode {
    Cpu,
    Gpu,
    #[default]
    AutoFastest,
}

/// Runtime resource and proxy preview settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputeSettings {
    pub profile: PerformanceProfile,
    /// Optional manual thread count override (`None` = use `profile`).
    pub manual_threads: Option<usize>,
    /// Memory budget for the interactive Proxy `StageCache` in megabytes (never used for full-res export).
    pub cache_budget_mb: usize,
    /// Maximum longest-edge pixel dimension for interactive Proxy previews (`600..=1600`).
    pub proxy_max_dim: u32,
    /// Compute backend mode (`CPU`, `GPU`, or `AutoFastest`).
    pub compute_mode: ComputeMode,
}

impl Default for ComputeSettings {
    fn default() -> Self {
        Self {
            profile: PerformanceProfile::Balanced,
            manual_threads: None,
            cache_budget_mb: 256,
            proxy_max_dim: 1400,
            compute_mode: ComputeMode::AutoFastest,
        }
    }
}

impl ComputeSettings {
    /// Logical CPU cores detected on this host (at least 1).
    pub fn available_cores() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .max(1)
    }

    /// Resolve the effective worker thread count for a given host core count.
    pub fn effective_threads_for_cores(&self, total_cores: usize) -> usize {
        let cores = total_cores.max(1);
        if let Some(manual) = self.manual_threads {
            return manual.clamp(1, cores);
        }
        let pct = match self.profile {
            PerformanceProfile::Eco => 40,
            PerformanceProfile::Balanced => 75,
            PerformanceProfile::Max => 100,
        };
        ((cores * pct) / 100).max(1)
    }

    /// Effective worker thread count on this machine.
    pub fn effective_threads(&self) -> usize {
        self.effective_threads_for_cores(Self::available_cores())
    }

    /// Clamped proxy longest-edge dimension (`600..=1600`).
    pub fn effective_proxy_max_dim(&self) -> u32 {
        self.proxy_max_dim.clamp(600, 1600)
    }

    /// Clamped proxy cache budget in megabytes (`32..=2048`).
    pub fn effective_cache_budget_mb(&self) -> usize {
        self.cache_budget_mb.clamp(32, 2048)
    }

    /// Build a reusable `rayon::ThreadPool` sized according to `effective_threads()`.
    pub fn build_pool(&self) -> Option<rayon::ThreadPool> {
        let threads = self.effective_threads();
        match rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("tlstack-worker-{i}"))
            .build()
        {
            Ok(pool) => Some(pool),
            Err(e) => {
                log::warn!("Failed to build scoped rayon pool ({threads} threads): {e}; using global pool");
                None
            }
        }
    }

    /// Run a closure inside a dedicated `rayon` thread pool sized according to `effective_threads()`.
    /// Falls back to direct execution if thread-pool creation fails.
    pub fn run_in_pool<R: Send, F: FnOnce() -> R + Send>(&self, f: F) -> R {
        if let Some(pool) = self.build_pool() {
            pool.install(f)
        } else {
            f()
        }
    }
}

/// Run `f` inside `pool` if `Some`, otherwise directly on the current/global rayon pool.
pub fn install_or_run<R: Send, F: FnOnce() -> R + Send>(
    pool: Option<&rayon::ThreadPool>,
    f: F,
) -> R {
    if let Some(p) = pool {
        p.install(f)
    } else {
        f()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_thread_counts_scale_correctly() {
        let mut s = ComputeSettings {
            profile: PerformanceProfile::Eco,
            manual_threads: None,
            ..Default::default()
        };
        assert_eq!(s.effective_threads_for_cores(16), 6);
        assert_eq!(s.effective_threads_for_cores(1), 1);

        s.profile = PerformanceProfile::Balanced;
        assert_eq!(s.effective_threads_for_cores(16), 12);

        s.profile = PerformanceProfile::Max;
        assert_eq!(s.effective_threads_for_cores(16), 16);

        s.manual_threads = Some(5);
        assert_eq!(s.effective_threads_for_cores(16), 5);
        s.manual_threads = Some(999);
        assert_eq!(s.effective_threads_for_cores(16), 16);
        s.manual_threads = Some(0);
        assert_eq!(s.effective_threads_for_cores(16), 1);
    }

    #[test]
    fn run_in_pool_executes_with_bounded_threads() {
        let s = ComputeSettings {
            manual_threads: Some(2),
            ..Default::default()
        };
        let actual = s.run_in_pool(rayon::current_num_threads);
        assert_eq!(actual, 2);
    }
}
