//! Proxy-only LRU `StageCache` (`<= 1600 px`) and resolution-proportional `ScaledRadius`.
//!
//! Architectural invariant: `StageCache` is strictly for interactive Proxy previews.
//! Full-resolution batch exports always stream through the Ring Buffer without intermediate copies.

use crate::image_buf::LinearImage;
use rayon::prelude::*;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Hard upper bound on Proxy longest edge accepted by `StageCache`.
pub const MAX_PROXY_DIM: u32 = 1600;

/// Resolution-proportional spatial radius so Proxy (`<= 1600 px`) and Full-Res Export (`6000+ px`)
/// produce visually identical feathering, clarity, star reduction, and denoising.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaledRadius {
    /// Radius expressed as a fraction of the image's shortest edge (`min(width, height)`).
    norm_of_short_edge: f32,
}

impl ScaledRadius {
    /// Reference short-edge dimension (in pixels) used when converting pixel-denominated sliders.
    pub const DEFAULT_REF_DIM: f32 = 1600.0;

    /// Construct directly from a normalized fraction of `min(width, height)`.
    pub fn from_norm(norm_of_short_edge: f32) -> Self {
        Self {
            norm_of_short_edge: norm_of_short_edge.max(0.0),
        }
    }

    /// Construct from a pixel radius authored at `ref_dim` (e.g. `1600.0`).
    pub fn from_px_at_ref(px: f32, ref_dim: f32) -> Self {
        let denom = ref_dim.max(1.0);
        Self {
            norm_of_short_edge: (px / denom).max(0.0),
        }
    }

    /// Normalized fraction of the image short edge.
    pub fn norm(self) -> f32 {
        self.norm_of_short_edge
    }

    /// Concrete pixel radius for an image of dimensions `(width, height)`.
    pub fn px_for(self, width: u32, height: u32) -> f32 {
        let short_edge = width.min(height).max(1) as f32;
        self.norm_of_short_edge * short_edge
    }
}

/// Downsample a `LinearImage` so its longest edge is at most `max_dim` (clamped to `64..=1600`),
/// using area-averaged box/bilinear filtering for crisp, alias-free previews.
pub fn downsample_proxy(img: &LinearImage, max_dim: u32) -> LinearImage {
    downsample_to(img, max_dim.clamp(64, MAX_PROXY_DIM))
}

/// [`downsample_proxy`] to any size: the longest edge becomes at most `cap`.
pub fn downsample_to(img: &LinearImage, cap: u32) -> LinearImage {
    let cap = cap.max(1);
    let long_edge = img.width.max(img.height);
    if long_edge <= cap || img.width == 0 || img.height == 0 {
        return img.clone();
    }
    let scale = cap as f64 / long_edge as f64;
    let dst_w = ((img.width as f64 * scale).round() as u32).max(1);
    let dst_h = ((img.height as f64 * scale).round() as u32).max(1);

    let mut out = LinearImage::new_zeroed(dst_w, dst_h);
    let src_w = img.width as usize;
    let src_h = img.height as usize;
    let dst_w_usize = dst_w as usize;
    let sx_ratio = img.width as f64 / dst_w as f64;
    let sy_ratio = img.height as f64 / dst_h as f64;

    out.data
        .par_chunks_exact_mut(dst_w_usize * 3)
        .enumerate()
        .for_each(|(dy, dst_row)| {
            let y0_f = dy as f64 * sy_ratio;
            let y1_f = ((dy + 1) as f64 * sy_ratio).min(src_h as f64);
            let y0 = (y0_f.floor() as usize).min(src_h - 1);
            let y1 = (y1_f.ceil() as usize).clamp(y0 + 1, src_h);

            for dx in 0..dst_w_usize {
                let x0_f = dx as f64 * sx_ratio;
                let x1_f = ((dx + 1) as f64 * sx_ratio).min(src_w as f64);
                let x0 = (x0_f.floor() as usize).min(src_w - 1);
                let x1 = (x1_f.ceil() as usize).clamp(x0 + 1, src_w);

                let mut sr = 0.0f64;
                let mut sg = 0.0f64;
                let mut sb = 0.0f64;
                let mut count = 0.0f64;
                for sy in y0..y1 {
                    let row_base = sy * src_w * 3;
                    for sx in x0..x1 {
                        let i = row_base + sx * 3;
                        sr += img.data[i] as f64;
                        sg += img.data[i + 1] as f64;
                        sb += img.data[i + 2] as f64;
                        count += 1.0;
                    }
                }
                let inv = if count > 0.0 { 1.0 / count } else { 0.0 };
                let di = dx * 3;
                dst_row[di] = (sr * inv).round().clamp(0.0, 65535.0) as u16;
                dst_row[di + 1] = (sg * inv).round().clamp(0.0, 65535.0) as u16;
                dst_row[di + 2] = (sb * inv).round().clamp(0.0, 65535.0) as u16;
            }
        });
    out
}

/// Pipeline stages eligible for Proxy caching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StageId {
    DecodedProxy,
    StackedProxy,
    OrientedProxy,
    /// Stacked proxy after the astro stage (keyed on the astro settings and the sky mask).
    AstroProxy,
}

/// Telemetry counters for the interactive Proxy `StageCache`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
    pub bytes_used: usize,
    pub budget_bytes: usize,
}

struct CacheEntry {
    image: Arc<LinearImage>,
    bytes: usize,
    last_used_tick: u64,
}

/// Compute a fast 64-bit hash key for stage parameters.
pub fn hash_stage_key<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Bounded-memory LRU cache strictly for interactive Proxy images (`<= 1600 px`).
pub struct StageCache {
    budget_bytes: usize,
    bytes_used: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    map: HashMap<(StageId, u64), CacheEntry>,
}

impl StageCache {
    pub fn new(budget_mb: usize) -> Self {
        Self {
            budget_bytes: budget_mb.clamp(1, 2048) * 1024 * 1024,
            bytes_used: 0,
            tick: 0,
            hits: 0,
            misses: 0,
            map: HashMap::new(),
        }
    }

    pub fn set_budget_mb(&mut self, budget_mb: usize) {
        self.budget_bytes = budget_mb.clamp(1, 2048) * 1024 * 1024;
        self.evict_to_budget();
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes_used = 0;
    }

    pub fn stats(&self) -> StageCacheStats {
        StageCacheStats {
            hits: self.hits,
            misses: self.misses,
            entries: self.map.len(),
            bytes_used: self.bytes_used,
            budget_bytes: self.budget_bytes,
        }
    }

    /// Look up a cached Proxy image by `(stage, key_hash)`.
    pub fn get(&mut self, stage: StageId, key_hash: u64) -> Option<Arc<LinearImage>> {
        self.tick = self.tick.wrapping_add(1);
        if let Some(entry) = self.map.get_mut(&(stage, key_hash)) {
            entry.last_used_tick = self.tick;
            self.hits += 1;
            Some(Arc::clone(&entry.image))
        } else {
            self.misses += 1;
            None
        }
    }

    /// Insert a Proxy image into the cache. Images exceeding `MAX_PROXY_DIM` (1600 px) are
    /// silently rejected to enforce the Proxy-only memory invariant.
    pub fn insert(&mut self, stage: StageId, key_hash: u64, image: Arc<LinearImage>) -> bool {
        if image.width.max(image.height) > MAX_PROXY_DIM {
            log::warn!(
                "StageCache rejected non-proxy image {}x{} (limit {} px)",
                image.width,
                image.height,
                MAX_PROXY_DIM
            );
            return false;
        }
        let bytes = image.data.len() * std::mem::size_of::<u16>();
        if bytes > self.budget_bytes {
            return false;
        }
        self.tick = self.tick.wrapping_add(1);
        if let Some(old) = self.map.remove(&(stage, key_hash)) {
            self.bytes_used = self.bytes_used.saturating_sub(old.bytes);
        }
        self.bytes_used += bytes;
        self.map.insert(
            (stage, key_hash),
            CacheEntry {
                image,
                bytes,
                last_used_tick: self.tick,
            },
        );
        self.evict_to_budget();
        true
    }

    fn evict_to_budget(&mut self) {
        while self.bytes_used > self.budget_bytes && !self.map.is_empty() {
            let oldest_key = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.last_used_tick)
                .map(|(&k, _)| k);
            if let Some(k) = oldest_key {
                if let Some(removed) = self.map.remove(&k) {
                    self.bytes_used = self.bytes_used.saturating_sub(removed.bytes);
                }
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_radius_matches_proxy_and_full_res_proportionally() {
        let r = ScaledRadius::from_px_at_ref(8.0, 1600.0);
        // Proxy 1200x800 (short edge 800) -> 4.0 px
        assert!((r.px_for(1200, 800) - 4.0).abs() < 1e-5);
        // Export 6000x4000 (short edge 4000) -> 20.0 px (exact 5x scale ratio)
        assert!((r.px_for(6000, 4000) - 20.0).abs() < 1e-5);
        assert!((r.px_for(6000, 4000) / r.px_for(1200, 800) - 5.0).abs() < 1e-5);
    }

    #[test]
    fn stage_cache_hits_on_upstream_and_evicts_lru() {
        // 1 MB budget: each 300x200 RGB16 proxy is 300*200*3*2 = 360 KB (~2 fit in 1 MB)
        let mut cache = StageCache::new(1);
        let k1 = hash_stage_key(&("frame1", 1u32));
        let k2 = hash_stage_key(&("frame2", 2u32));
        let k3 = hash_stage_key(&("frame3", 3u32));

        let img1 = Arc::new(LinearImage::new_zeroed(300, 200));
        let img2 = Arc::new(LinearImage::new_zeroed(300, 200));
        let img3 = Arc::new(LinearImage::new_zeroed(300, 200));

        assert!(cache.insert(StageId::StackedProxy, k1, img1));
        assert!(cache.insert(StageId::StackedProxy, k2, img2));
        // Touch k1 so k2 becomes least-recently used
        assert!(cache.get(StageId::StackedProxy, k1).is_some());
        assert_eq!(cache.stats().hits, 1);

        // Inserting k3 should evict k2 and keep k1
        assert!(cache.insert(StageId::StackedProxy, k3, img3));
        assert!(cache.get(StageId::StackedProxy, k1).is_some());
        assert!(cache.get(StageId::StackedProxy, k2).is_none());
        assert!(cache.get(StageId::StackedProxy, k3).is_some());
    }

    #[test]
    fn stage_cache_rejects_full_resolution_images() {
        let mut cache = StageCache::new(64);
        let big = Arc::new(LinearImage::new_zeroed(2000, 1200));
        assert!(!cache.insert(StageId::DecodedProxy, 42, big));
        assert_eq!(cache.stats().entries, 0);
    }

    #[test]
    fn downsample_proxy_preserves_aspect_and_caps_dimension() {
        let mut src = LinearImage::new_zeroed(3000, 2000);
        src.data.fill(32000);
        let proxy = downsample_proxy(&src, 1200);
        assert_eq!(proxy.width, 1200);
        assert_eq!(proxy.height, 800);
        assert_eq!(proxy.data[0], 32000);
    }
}
