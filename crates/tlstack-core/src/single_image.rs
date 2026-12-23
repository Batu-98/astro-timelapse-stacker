//! One still photo stacked from every selected frame: its settings, memory estimate and file name.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// File name (without extension) used when none is given.
pub const DEFAULT_SINGLE_IMAGE_STEM: &str = "stack_single";

/// Bytes of one decoded pixel (16-bit RGB).
const BYTES_PER_PIXEL: u64 = 6;
/// Frames' worth of extra memory for decoding, the result, the final stages and GPU transfers.
/// Measured with 40 and 150 frames of 24 MP.
const WORKING_FRAMES: u64 = 7;
/// Memory left free for the system and other programs.
const RESERVE_BYTES: u64 = 1 << 30;

/// Settings of a single image stack: all input frames go into one output file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SingleImageConfig {
    /// Input frame the others are aligned to (`None` = middle frame).
    pub ref_index: Option<usize>,
    /// File name without extension, inside the output folder.
    pub file_stem: String,
    /// When RAM is short, stack in parts through a temporary file in the output folder instead
    /// of refusing the run.
    #[serde(default)]
    pub allow_parts: bool,
}

/// Temporary disk space for stacking `frames` frames in parts. Pixels in the soft edge of a sky
/// mask need a little more.
pub fn single_image_disk_bytes(frames: usize, width: u32, height: u32) -> u64 {
    (frames as u64)
        .saturating_mul(BYTES_PER_PIXEL)
        .saturating_mul(width as u64 * height as u64)
}

/// Whether `required` bytes fit on a drive with `available` free bytes, with a reserve to
/// spare. Unknown free space (`None`) counts as enough.
pub fn fits_on_disk(required: u64, available: Option<u64>) -> bool {
    fits_in_memory(required, available)
}

/// Memory needed to stack `frames` frames of `width` x `height` pixels at once.
pub fn single_image_required_bytes(frames: usize, width: u32, height: u32) -> u64 {
    (frames as u64 + WORKING_FRAMES)
        .saturating_mul(BYTES_PER_PIXEL)
        .saturating_mul(width as u64 * height as u64)
}

/// Whether `required` bytes fit into the free memory with a reserve to spare.
/// Unknown free memory (`None`) counts as enough.
pub fn fits_in_memory(required: u64, available: Option<u64>) -> bool {
    available.is_none_or(|free| required <= free.saturating_sub(RESERVE_BYTES))
}

/// Turn what the user typed into a safe file name without folder or image extension.
pub fn sanitize_stem(raw: &str) -> String {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let lower = name.to_ascii_lowercase();
    let base = [".tif", ".tiff", ".png", ".jpg", ".jpeg", ".fits", ".fit", ".fts"]
        .iter()
        .find(|ext| lower.ends_with(**ext))
        .map_or(name, |ext| &name[..name.len() - ext.len()]);
    let clean: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    let clean = clean.trim_matches([' ', '.']);
    if clean.is_empty() {
        DEFAULT_SINGLE_IMAGE_STEM.to_string()
    } else {
        clean.to_string()
    }
}

/// First free path of `stem.ext`, `stem_2.ext`, `stem_3.ext`, ... in `dir`.
pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2u64..)
        .map(|n| dir.join(format!("{stem}_{n}.{ext}")))
        .find(|p| !p.exists())
        .expect("a free number exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_estimate_and_limit() {
        assert_eq!(single_image_required_bytes(20, 6000, 4000), 27 * 6 * 24_000_000);
        assert_eq!(single_image_disk_bytes(20, 6000, 4000), 20 * 6 * 24_000_000);
        const GIB: u64 = 1 << 30;
        assert!(fits_in_memory(3 * GIB, Some(4 * GIB)));
        assert!(!fits_in_memory(3 * GIB + 1, Some(4 * GIB)));
        assert!(!fits_in_memory(1, Some(GIB / 2)), "no underflow below the reserve");
        assert!(fits_in_memory(u64::MAX, None), "unknown free memory skips the check");
    }

    #[test]
    fn stem_is_cleaned() {
        assert_eq!(sanitize_stem("night.tif"), "night");
        assert_eq!(sanitize_stem("night.TIFF"), "night");
        assert_eq!(sanitize_stem("night.fits"), "night");
        assert_eq!(sanitize_stem("m31.v2"), "m31.v2");
        assert_eq!(sanitize_stem("../a/b"), "b");
        assert_eq!(sanitize_stem("a\\b.png"), "b");
        assert_eq!(sanitize_stem("a:b?"), "a_b_");
        assert_eq!(sanitize_stem("  "), "stack_single");
        assert_eq!(sanitize_stem(".."), "stack_single");
        assert_eq!(sanitize_stem(".tif"), "stack_single");
        assert_eq!(sanitize_stem("gökyüzü"), "gökyüzü");
    }

    #[test]
    fn unique_output_path_never_reuses_a_name() {
        let dir = std::env::temp_dir().join("tlstack_test_unique_name");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for want in ["s.tif", "s_2.tif", "s_3.tif"] {
            let got = unique_output_path(&dir, "s", "tif");
            assert_eq!(got, dir.join(want));
            std::fs::write(&got, b"x").unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
