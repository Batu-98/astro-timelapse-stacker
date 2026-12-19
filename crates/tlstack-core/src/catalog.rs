//! Reader, validator, and synthetic writer for AstroMosaic's star catalog component.
//!
//! Component layout (`astromosaic-star-catalog-1`, reference epoch 2017.5):
//! `manifest.json`, `stars.npy`, `cells.npy`, and `quads-0.npy`..`quads-5.npy`.
//! Catalog data is licensed under CC BY-NC 3.0 IGO ("ESA, Gaia DPAC"), separate from
//! this program's MIT-licensed code.
//!
//! Method ported fresh from AstroMosaic R8.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::kdtree::KdTree;
use crate::npy::{read_npy, write_npy};
use crate::star_patterns::{build_quads, local_maxima, quad_bands};

pub const CATALOG_FORMAT: &str = "astromosaic-star-catalog-1";
pub const CATALOG_ENV: &str = "TLSTACK_STAR_CATALOG";
pub const MISSING_COLOR: i8 = -128;
pub const STAR_DESCR: &str = "[('x', '<f4'), ('y', '<f4'), ('z', '<f4'), ('mag', '<i2'), ('bp_rp', '|i1'), ('pm_ra', '<i2'), ('pm_dec', '<i2'), ('source', '|u1')]";
pub const CELLS_DESCR: &str = "'<i8'";
pub const QUAD_DESCR: &str = "[('stars', '<i4', (4,)), ('code', '<f4', (4,)), ('arc', '<f4')]";
pub const CELL_COUNT: usize = 41252;

const DEFAULT_EPOCH: f64 = 2017.5;
const STAR_RECORD_SIZE: usize = 20;
const QUAD_RECORD_SIZE: usize = 36;
const BAND_COUNT: usize = 180;
const QUAD_TABLE_COUNT: usize = 6;
const REQUIRED_FILES: [&str; 8] = [
    "stars.npy",
    "cells.npy",
    "quads-0.npy",
    "quads-1.npy",
    "quads-2.npy",
    "quads-3.npy",
    "quads-4.npy",
    "quads-5.npy",
];

#[derive(Clone, Copy, Debug)]
pub struct CatalogStar {
    pub xyz: [f32; 3],
    pub mag_milli: i16,
    pub bp_rp: i8,
    pub pm_ra: i16,
    pub pm_dec: i16,
    pub source: u8,
}

#[derive(Clone, Debug, Default)]
pub struct CatalogQuads {
    pub stars: Vec<[i32; 4]>,
    pub codes: Vec<[f32; 4]>,
    pub arcs: Vec<f32>,
}

pub struct StarCatalog {
    pub directory: PathBuf,
    pub version: String,
    pub epoch: f64,
    pub stars: Vec<CatalogStar>,
    pub cells: Vec<i64>,
    pub quads: Vec<CatalogQuads>,
    trees: [OnceLock<KdTree<4>>; QUAD_TABLE_COUNT],
}

impl std::fmt::Debug for StarCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StarCatalog")
            .field("directory", &self.directory)
            .field("version", &self.version)
            .field("stars", &self.stars.len())
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("Star catalog not found: {0}")]
    Missing(PathBuf),
    #[error("Star catalog manifest: {0}")]
    Manifest(String),
    #[error("Star catalog file {0} does not match its checksum")]
    Checksum(String),
    #[error("Star catalog layout: {0}")]
    Layout(String),
    #[error("Star catalog I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl StarCatalog {
    pub fn open(dir: &Path, verify: bool) -> Result<Self, CatalogError> {
        let manifest_path = dir.join("manifest.json");
        if !manifest_path.is_file() {
            return Err(CatalogError::Missing(manifest_path));
        }
        let manifest_text = std::fs::read_to_string(&manifest_path)?;
        let manifest: Value = serde_json::from_str(&manifest_text)
            .map_err(|e| CatalogError::Manifest(format!("invalid JSON: {e}")))?;
        let obj = manifest
            .as_object()
            .ok_or_else(|| CatalogError::Manifest("expected JSON object".to_string()))?;
        let format = obj.get("format").and_then(Value::as_str);
        if format != Some(CATALOG_FORMAT) {
            return Err(CatalogError::Manifest(format!(
                "unsupported format: {}",
                format.unwrap_or("<missing>")
            )));
        }
        let files = obj
            .get("files")
            .and_then(Value::as_object)
            .ok_or_else(|| CatalogError::Manifest("missing 'files' object".to_string()))?;
        for name in REQUIRED_FILES {
            if !files.contains_key(name) {
                return Err(CatalogError::Manifest(format!(
                    "missing required file entry '{name}'"
                )));
            }
        }
        let epoch = match obj.get("epoch") {
            None => DEFAULT_EPOCH,
            Some(v) => {
                let e = v
                    .as_f64()
                    .ok_or_else(|| CatalogError::Manifest("epoch is not numeric".to_string()))?;
                if !e.is_finite() {
                    return Err(CatalogError::Manifest("epoch is not finite".to_string()));
                }
                e
            }
        };
        let version = obj
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        for (name, expected_val) in files {
            if !is_plain_file_name(name) {
                return Err(CatalogError::Manifest(format!(
                    "file name '{name}' is not a plain file name"
                )));
            }
            let file_path = dir.join(name);
            if !file_path.is_file() {
                return Err(CatalogError::Missing(file_path));
            }
            if verify {
                let expected = expected_val.as_str().ok_or_else(|| {
                    CatalogError::Manifest(format!("checksum for '{name}' is not a string"))
                })?;
                let actual = sha256_file(&file_path)?;
                if actual != expected {
                    return Err(CatalogError::Checksum(name.clone()));
                }
            }
        }

        let stars = load_stars(&dir.join("stars.npy"))?;
        let cells = load_cells(&dir.join("cells.npy"), stars.len())?;
        let mut quads = Vec::with_capacity(QUAD_TABLE_COUNT);
        for band_idx in 0..QUAD_TABLE_COUNT {
            let name = format!("quads-{band_idx}.npy");
            quads.push(load_quads(&dir.join(&name), &name, stars.len())?);
        }

        Ok(Self {
            directory: dir.to_path_buf(),
            version,
            epoch,
            stars,
            cells,
            quads,
            trees: std::array::from_fn(|_| OnceLock::new()),
        })
    }

    pub fn code_tree(&self, band: usize) -> &KdTree<4> {
        self.trees[band].get_or_init(|| {
            let pts: Vec<[f64; 4]> = self.quads[band]
                .codes
                .iter()
                .map(|c| [c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64])
                .collect();
            KdTree::new(pts)
        })
    }

    pub fn vector(&self, i: usize, epoch: Option<f64>) -> [f64; 3] {
        let s = self.stars[i];
        let v = normalize([s.xyz[0] as f64, s.xyz[1] as f64, s.xyz[2] as f64])
            .unwrap_or([0.0, 0.0, 0.0]);
        let Some(ep) = epoch else {
            return v;
        };
        if ep == self.epoch {
            return v;
        }
        let years = ep - self.epoch;
        let east = normalize([-v[1], v[0], 0.0]).unwrap_or([0.0, 0.0, 0.0]);
        let north = cross(v, east);
        let mas = (1.0_f64 / 3.6e6).to_radians();
        let pm_r = s.pm_ra as f64;
        let pm_d = s.pm_dec as f64;
        let moved = [
            v[0] + years * mas * (pm_r * east[0] + pm_d * north[0]),
            v[1] + years * mas * (pm_r * east[1] + pm_d * north[1]),
            v[2] + years * mas * (pm_r * east[2] + pm_d * north[2]),
        ];
        normalize(moved).unwrap_or(v)
    }

    pub fn magnitude(&self, i: usize) -> f64 {
        self.stars[i].mag_milli as f64 / 1000.0
    }

    pub fn cone(&self, center: [f64; 3], radius: f64, brightest: Option<usize>) -> Vec<usize> {
        let ra = center[1].atan2(center[0]).to_degrees().rem_euclid(360.0);
        let dec = center[2].clamp(-1.0, 1.0).asin().to_degrees();
        let cells = cone_cells(ra, dec, radius.to_degrees() + 1.0);
        let cos_r = radius.cos();
        let mut out = Vec::new();
        for cell in cells {
            let start = self.cells[cell] as usize;
            let end = self.cells[cell + 1] as usize;
            for (i, s) in self.stars.iter().enumerate().take(end).skip(start) {
                let x = s.xyz[0] as f64;
                let y = s.xyz[1] as f64;
                let z = s.xyz[2] as f64;
                let norm = (x * x + y * y + z * z).sqrt();
                let dot_val = x * center[0] + y * center[1] + z * center[2];
                if dot_val >= cos_r * norm {
                    out.push(i);
                }
            }
        }
        out.sort_by_key(|&i| self.stars[i].mag_milli);
        if let Some(limit) = brightest {
            out.truncate(limit);
        }
        out
    }
}

pub fn band_cells(band: usize) -> usize {
    let middle = (-90.0 + (band as f64 + 0.5)).to_radians();
    let count = (360.0 * middle.cos()).round_ties_even() as isize;
    count.max(1) as usize
}

fn cell_firsts() -> &'static [usize; BAND_COUNT + 1] {
    static FIRST: OnceLock<[usize; BAND_COUNT + 1]> = OnceLock::new();
    FIRST.get_or_init(|| {
        let mut table = [0usize; BAND_COUNT + 1];
        for band in 0..BAND_COUNT {
            table[band + 1] = table[band] + band_cells(band);
        }
        table
    })
}

pub fn cell_index(ra_deg: f64, dec_deg: f64) -> usize {
    let band = (dec_deg + 90.0).floor().clamp(0.0, (BAND_COUNT - 1) as f64) as usize;
    let count = band_cells(band);
    let ra_norm = ra_deg.rem_euclid(360.0);
    let cell = ((ra_norm / 360.0) * count as f64).floor() as usize;
    let cell = cell.min(count - 1);
    cell_firsts()[band] + cell
}

pub fn cone_cells(ra_deg: f64, dec_deg: f64, radius_deg: f64) -> Vec<usize> {
    let low = (dec_deg - radius_deg).max(-90.0);
    let high = (dec_deg + radius_deg).min(90.0);
    let whole = low <= -90.0 || high >= 90.0;
    let reach = if whole {
        180.0
    } else {
        (radius_deg.to_radians().sin() / dec_deg.to_radians().cos())
            .clamp(-1.0, 1.0)
            .asin()
            .to_degrees()
    };
    let firsts = cell_firsts();
    let b_start = (low + 90.0).floor().clamp(0.0, (BAND_COUNT - 1) as f64) as usize;
    let b_end = (high + 90.0).floor().clamp(0.0, (BAND_COUNT - 1) as f64) as usize;
    let mut out = Vec::new();
    for (band, &first) in firsts.iter().enumerate().take(b_end + 1).skip(b_start) {
        let count = band_cells(band);
        let half = reach + 360.0 / count as f64;
        if half >= 180.0 {
            out.extend(first..first + count);
        } else {
            let start = ((ra_deg - half) / 360.0 * count as f64).floor() as i64;
            let stop = ((ra_deg + half) / 360.0 * count as f64).ceil() as i64;
            for c in start..=stop {
                out.push(first + c.rem_euclid(count as i64) as usize);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// True when `name` is a single normal path component (no separators, `..`, roots or prefixes).
/// Manifest file names are joined onto the catalog folder, so anything else is refused.
pub fn is_plain_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) && !name.contains(['/', '\\', ':'])
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

pub fn user_catalog_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            return PathBuf::from(local)
                .join("AstroTimelapseStacker")
                .join("catalog");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            return PathBuf::from(xdg)
                .join("AstroTimelapseStacker")
                .join("catalog");
        }
        if let Some(home) = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("AstroTimelapseStacker")
                .join("catalog");
        }
    }
    PathBuf::from("catalog")
}

pub fn find_catalog(configured: Option<&Path>) -> Option<PathBuf> {
    let env_dir = std::env::var(CATALOG_ENV).ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    find_catalog_in(configured, env_dir, exe_dir, user_catalog_dir())
}

fn find_catalog_in(
    configured: Option<&Path>,
    env: Option<String>,
    exe_dir: Option<PathBuf>,
    user: PathBuf,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(cfg) = configured {
        candidates.push(cfg.to_path_buf());
    }
    if let Some(val) = env.filter(|s| !s.trim().is_empty()) {
        candidates.push(PathBuf::from(val));
    }
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("catalog"));
    }
    candidates.push(user);
    candidates
        .into_iter()
        .find(|dir| dir.join("manifest.json").is_file())
}

#[allow(clippy::too_many_arguments)]
pub fn write_component(
    dir: &Path,
    vectors: &[[f64; 3]],
    mag: &[f64],
    bp_rp: &[f64],
    pm_ra: &[f64],
    pm_dec: &[f64],
    source: &[u8],
    version: &str,
) -> std::io::Result<()> {
    let n = vectors.len();
    if [mag.len(), bp_rp.len(), pm_ra.len(), pm_dec.len(), source.len()]
        .iter()
        .any(|&len| len != n)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "write_component: all star columns must have the same length",
        ));
    }
    std::fs::create_dir_all(dir)?;

    let mut cells_of = Vec::with_capacity(n);
    let mut mag_keys = Vec::with_capacity(n);
    let mut ra_keys = Vec::with_capacity(n);
    let mut dec_keys = Vec::with_capacity(n);
    for (i, v) in vectors.iter().enumerate() {
        let ra = v[1].atan2(v[0]).to_degrees().rem_euclid(360.0);
        let dec = v[2].clamp(-1.0, 1.0).asin().to_degrees();
        cells_of.push(cell_index(ra, dec));
        mag_keys.push((mag[i] * 1000.0).round_ties_even() as i64);
        ra_keys.push((ra * 1e7).round_ties_even() as i64);
        dec_keys.push((dec * 1e7).round_ties_even() as i64);
    }

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (cells_of[i], mag_keys[i], ra_keys[i], dec_keys[i]));

    let mut star_bytes = Vec::with_capacity(n * STAR_RECORD_SIZE);
    let mut sorted_cells = Vec::with_capacity(n);
    let mut stored = Vec::with_capacity(n);
    let mut stored_mag = Vec::with_capacity(n);

    for &i in &order {
        let v = vectors[i];
        let xf = v[0] as f32;
        let yf = v[1] as f32;
        let zf = v[2] as f32;
        let mm = mag_keys[i].clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let c = bp_rp[i];
        let color = if !c.is_finite() {
            MISSING_COLOR
        } else {
            (c * 20.0).round_ties_even().clamp(-127.0, 127.0) as i8
        };
        let pr = if pm_ra[i].is_finite() {
            pm_ra[i].round_ties_even().clamp(-32767.0, 32767.0) as i16
        } else {
            0
        };
        let pd = if pm_dec[i].is_finite() {
            pm_dec[i].round_ties_even().clamp(-32767.0, 32767.0) as i16
        } else {
            0
        };
        star_bytes.extend_from_slice(&xf.to_le_bytes());
        star_bytes.extend_from_slice(&yf.to_le_bytes());
        star_bytes.extend_from_slice(&zf.to_le_bytes());
        star_bytes.extend_from_slice(&mm.to_le_bytes());
        star_bytes.push(color as u8);
        star_bytes.extend_from_slice(&pr.to_le_bytes());
        star_bytes.extend_from_slice(&pd.to_le_bytes());
        star_bytes.push(source[i]);

        sorted_cells.push(cells_of[i]);
        stored.push(normalize([xf as f64, yf as f64, zf as f64]).unwrap_or([0.0, 0.0, 0.0]));
        stored_mag.push(mm);
    }

    write_npy(&dir.join("stars.npy"), STAR_DESCR, &[n], &star_bytes)?;

    let mut cell_bytes = Vec::with_capacity((CELL_COUNT + 1) * 8);
    for k in 0..=CELL_COUNT {
        let off = sorted_cells.partition_point(|&c| c < k) as i64;
        cell_bytes.extend_from_slice(&off.to_le_bytes());
    }
    write_npy(
        &dir.join("cells.npy"),
        CELLS_DESCR,
        &[CELL_COUNT + 1],
        &cell_bytes,
    )?;

    let mut by_brightness: Vec<usize> = (0..n).collect();
    by_brightness.sort_by_key(|&i| stored_mag[i]);

    for (band_idx, band) in quad_bands().iter().enumerate() {
        let radius = band.radius();
        let wanted = ((3.0 * 4.0 * std::f64::consts::PI / (radius * radius)).floor() as usize).min(n);
        let brightest = &by_brightness[..wanted];
        let bright_vecs: Vec<[f64; 3]> = brightest.iter().map(|&i| stored[i]).collect();
        let ranks: Vec<usize> = (0..wanted).collect();
        let pattern: Vec<usize> = local_maxima(&bright_vecs, &ranks, radius)
            .into_iter()
            .map(|j| brightest[j])
            .collect();
        let quads = build_quads(&stored, &pattern, band, None, None);
        let mut qbytes = Vec::with_capacity(quads.stars.len() * QUAD_RECORD_SIZE);
        for q in 0..quads.stars.len() {
            for &s in &quads.stars[q] {
                qbytes.extend_from_slice(&(s as i32).to_le_bytes());
            }
            for &c in &quads.codes[q] {
                qbytes.extend_from_slice(&(c as f32).to_le_bytes());
            }
            qbytes.extend_from_slice(&(quads.arcs[q] as f32).to_le_bytes());
        }
        let name = format!("quads-{band_idx}.npy");
        write_npy(&dir.join(name), QUAD_DESCR, &[quads.stars.len()], &qbytes)?;
    }

    let mut files_map = Map::new();
    for name in REQUIRED_FILES {
        let hash = sha256_file(&dir.join(name))?;
        files_map.insert(name.to_string(), Value::String(hash));
    }
    let manifest = json!({
        "format": CATALOG_FORMAT,
        "version": version,
        "epoch": DEFAULT_EPOCH,
        "license": "CC BY-NC 3.0 IGO",
        "credit": "ESA, Gaia DPAC",
        "stars": n,
        "files": Value::Object(files_map),
    });
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(dir.join("manifest.json"), text)?;
    Ok(())
}

fn load_stars(path: &Path) -> Result<Vec<CatalogStar>, CatalogError> {
    let bytes = std::fs::read(path)?;
    let arr = read_npy(&bytes).map_err(|e| CatalogError::Layout(format!("stars.npy: {e}")))?;
    if arr.descr != STAR_DESCR {
        return Err(CatalogError::Layout("stars.npy: unexpected dtype".to_string()));
    }
    if arr.shape.len() != 1 {
        return Err(CatalogError::Layout("stars.npy: expected 1-D array".to_string()));
    }
    let n = arr.shape[0];
    let expected = n
        .checked_mul(STAR_RECORD_SIZE)
        .ok_or_else(|| CatalogError::Layout("stars.npy: size overflow".to_string()))?;
    if arr.data.len() != expected {
        return Err(CatalogError::Layout(
            "stars.npy: truncated or unexpected data length".to_string(),
        ));
    }
    let mut stars = Vec::with_capacity(n);
    for rec in arr.data.as_chunks::<STAR_RECORD_SIZE>().0 {
        let x = f32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
        let y = f32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
        let z = f32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let mag_milli = i16::from_le_bytes([rec[12], rec[13]]);
        let bp_rp = rec[14] as i8;
        let pm_ra = i16::from_le_bytes([rec[15], rec[16]]);
        let pm_dec = i16::from_le_bytes([rec[17], rec[18]]);
        let source = rec[19];
        stars.push(CatalogStar {
            xyz: [x, y, z],
            mag_milli,
            bp_rp,
            pm_ra,
            pm_dec,
            source,
        });
    }
    Ok(stars)
}

fn load_cells(path: &Path, star_count: usize) -> Result<Vec<i64>, CatalogError> {
    let bytes = std::fs::read(path)?;
    let arr = read_npy(&bytes).map_err(|e| CatalogError::Layout(format!("cells.npy: {e}")))?;
    if arr.descr != CELLS_DESCR {
        return Err(CatalogError::Layout("cells.npy: unexpected dtype".to_string()));
    }
    if arr.shape != [CELL_COUNT + 1] {
        return Err(CatalogError::Layout(
            "cells.npy: unexpected shape".to_string(),
        ));
    }
    let expected = (CELL_COUNT + 1) * 8;
    if arr.data.len() != expected {
        return Err(CatalogError::Layout(
            "cells.npy: truncated or unexpected data length".to_string(),
        ));
    }
    let mut cells = Vec::with_capacity(CELL_COUNT + 1);
    for chunk in arr.data.as_chunks::<8>().0 {
        cells.push(i64::from_le_bytes(*chunk));
    }
    if cells[0] != 0 || cells[CELL_COUNT] != star_count as i64 {
        return Err(CatalogError::Layout(
            "cells.npy: offsets do not match star count".to_string(),
        ));
    }
    if cells.windows(2).any(|w| w[0] > w[1]) {
        return Err(CatalogError::Layout(
            "cells.npy: offsets are not non-decreasing".to_string(),
        ));
    }
    Ok(cells)
}

fn load_quads(path: &Path, name: &str, star_count: usize) -> Result<CatalogQuads, CatalogError> {
    let bytes = std::fs::read(path)?;
    let arr = read_npy(&bytes).map_err(|e| CatalogError::Layout(format!("{name}: {e}")))?;
    if arr.descr != QUAD_DESCR {
        return Err(CatalogError::Layout(format!("{name}: unexpected dtype")));
    }
    if arr.shape.len() != 1 {
        return Err(CatalogError::Layout(format!("{name}: expected 1-D array")));
    }
    let n = arr.shape[0];
    let expected = n
        .checked_mul(QUAD_RECORD_SIZE)
        .ok_or_else(|| CatalogError::Layout(format!("{name}: size overflow")))?;
    if arr.data.len() != expected {
        return Err(CatalogError::Layout(format!(
            "{name}: truncated or unexpected data length"
        )));
    }
    let mut stars = Vec::with_capacity(n);
    let mut codes = Vec::with_capacity(n);
    let mut arcs = Vec::with_capacity(n);
    for rec in arr.data.as_chunks::<QUAD_RECORD_SIZE>().0 {
        let s = [
            i32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]),
            i32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]),
            i32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]),
            i32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]),
        ];
        if s.iter().any(|&idx| idx < 0 || idx as usize >= star_count) {
            return Err(CatalogError::Layout(format!(
                "{name}: refers to missing stars"
            )));
        }
        let c = [
            f32::from_le_bytes([rec[16], rec[17], rec[18], rec[19]]),
            f32::from_le_bytes([rec[20], rec[21], rec[22], rec[23]]),
            f32::from_le_bytes([rec[24], rec[25], rec[26], rec[27]]),
            f32::from_le_bytes([rec[28], rec[29], rec[30], rec[31]]),
        ];
        let arc = f32::from_le_bytes([rec[32], rec[33], rec[34], rec[35]]);
        stars.push(s);
        codes.push(c);
        arcs.push(arc);
    }
    Ok(CatalogQuads { stars, codes, arcs })
}

#[inline]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let n = dot(v, v).sqrt();
    if n == 0.0 || !n.is_finite() {
        None
    } else {
        Some([v[0] / n, v[1] / n, v[2] / n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::star_patterns::quad_code;

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        }

        fn next_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "tlstack_cat_{name}_{}_{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct SyntheticStars {
        vectors: Vec<[f64; 3]>,
        mag: Vec<f64>,
        bp_rp: Vec<f64>,
        pm_ra: Vec<f64>,
        pm_dec: Vec<f64>,
        source: Vec<u8>,
    }

    fn random_stars(seed: u64, n: usize) -> SyntheticStars {
        let mut rng = SplitMix64(seed);
        let mut vectors = Vec::with_capacity(n);
        let mut mag = Vec::with_capacity(n);
        let mut bp_rp = Vec::with_capacity(n);
        let mut pm_ra = Vec::with_capacity(n);
        let mut pm_dec = Vec::with_capacity(n);
        let mut source = Vec::with_capacity(n);
        for i in 0..n {
            let z = 2.0 * rng.next_f64() - 1.0;
            let phi = 2.0 * std::f64::consts::PI * rng.next_f64();
            let r = (1.0 - z * z).max(0.0).sqrt();
            vectors.push([r * phi.cos(), r * phi.sin(), z]);
            mag.push(1.0 + 9.0 * rng.next_f64());
            bp_rp.push(if i % 13 == 0 {
                f64::NAN
            } else {
                -0.5 + 3.5 * rng.next_f64()
            });
            pm_ra.push((rng.next_f64() - 0.5) * 200.0);
            pm_dec.push((rng.next_f64() - 0.5) * 200.0);
            source.push((i % 3) as u8);
        }
        SyntheticStars {
            vectors,
            mag,
            bp_rp,
            pm_ra,
            pm_dec,
            source,
        }
    }

    fn write_synthetic(dir: &Path, seed: u64, n: usize) {
        let s = random_stars(seed, n);
        write_component(
            dir, &s.vectors, &s.mag, &s.bp_rp, &s.pm_ra, &s.pm_dec, &s.source, "synth-1",
        )
        .unwrap();
    }

    #[test]
    fn round_trip_synthetic_component() {
        let tmp = TempDir::new("rt");
        write_synthetic(tmp.path(), 42, 5000);
        let cat = StarCatalog::open(tmp.path(), true).unwrap();
        assert_eq!(cat.stars.len(), 5000);
        assert_eq!(cat.epoch, 2017.5);
        assert_eq!(cat.version, "synth-1");

        let center = normalize([0.4, -0.5, 0.7]).unwrap();
        let radius = 10.0_f64.to_radians();
        let got = cat.cone(center, radius, None);

        let cos_r = radius.cos();
        let mut expected: Vec<usize> = (0..cat.stars.len())
            .filter(|&i| {
                let s = cat.stars[i];
                let x = s.xyz[0] as f64;
                let y = s.xyz[1] as f64;
                let z = s.xyz[2] as f64;
                let norm = (x * x + y * y + z * z).sqrt();
                x * center[0] + y * center[1] + z * center[2] >= cos_r * norm
            })
            .collect();
        expected.sort_by_key(|&i| cat.stars[i].mag_milli);
        assert_eq!(got, expected);
        assert!(got
            .windows(2)
            .all(|w| cat.stars[w[0]].mag_milli <= cat.stars[w[1]].mag_milli));

        let top5 = cat.cone(center, radius, Some(5));
        assert_eq!(top5.len(), 5.min(got.len()));
        assert_eq!(top5.as_slice(), &got[..top5.len()]);
    }

    #[test]
    fn cell_scheme_matches_python() {
        assert_eq!(cell_firsts()[BAND_COUNT], CELL_COUNT);
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/quad_fixture.json"
        ))
        .unwrap();
        let fixture: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(CELL_COUNT, fixture["cell_count"].as_u64().unwrap() as usize);
        for entry in fixture["cell_index"].as_array().unwrap() {
            let ra = entry["ra"].as_f64().unwrap();
            let dec = entry["dec"].as_f64().unwrap();
            let expected = entry["cell"].as_u64().unwrap() as usize;
            assert_eq!(cell_index(ra, dec), expected, "ra={ra} dec={dec}");
        }
    }

    #[test]
    fn cone_cells_cover_brute_force() {
        let centers = [
            (359.5_f64, 0.0_f64, 2.5_f64),
            (10.0, 88.5, 3.0),
            (180.0, -89.0, 2.0),
            (120.0, 35.0, 4.0),
        ];
        for (ra0, dec0, r_deg) in centers {
            let covered = cone_cells(ra0, dec0, r_deg);
            let r_rad = r_deg.to_radians();
            let c_dec = dec0.to_radians();
            let c_ra = ra0.to_radians();
            let center = [c_dec.cos() * c_ra.cos(), c_dec.cos() * c_ra.sin(), c_dec.sin()];
            let cos_r = r_rad.cos();
            for dec_i in -90..=90 {
                let dec = dec_i as f64;
                if (dec - dec0).abs() > r_deg + 1.0 {
                    continue;
                }
                let dec_r = dec.to_radians();
                for ra_step in 0..720 {
                    let ra = ra_step as f64 * 0.5;
                    let ra_r = ra.to_radians();
                    let p = [dec_r.cos() * ra_r.cos(), dec_r.cos() * ra_r.sin(), dec_r.sin()];
                    if dot(p, center) >= cos_r {
                        let cell = cell_index(ra, dec);
                        assert!(
                            covered.binary_search(&cell).is_ok(),
                            "missing cell {cell} for ra={ra} dec={dec} around ({ra0},{dec0}) r={r_deg}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn proper_motion_moves_star() {
        let tmp = TempDir::new("pm");
        write_component(
            tmp.path(),
            &[[1.0, 0.0, 0.0]],
            &[3.0],
            &[0.5],
            &[0.0],
            &[1000.0],
            &[0],
            "pm-1",
        )
        .unwrap();
        let cat = StarCatalog::open(tmp.path(), true).unwrap();
        let v0 = cat.vector(0, None);
        let v1 = cat.vector(0, Some(2027.5));
        let angle_arcsec = dot(v0, v1).clamp(-1.0, 1.0).acos().to_degrees() * 3600.0;
        assert!((angle_arcsec - 10.0).abs() < 1e-3, "angle={angle_arcsec}");
        assert!(v1[2] > v0[2]);
    }

    #[test]
    fn plain_file_names_only() {
        assert!(is_plain_file_name("stars.npy"));
        assert!(is_plain_file_name("LICENSE-DATA.txt"));
        for bad in ["../x", "a/b", "a\\b", "C:\\x", "/etc/passwd", "..", ".", "", "C:x"] {
            assert!(!is_plain_file_name(bad), "{bad}");
        }
    }

    #[test]
    fn rejects_wrong_format() {
        let tmp = TempDir::new("fmt");
        write_synthetic(tmp.path(), 1, 20);
        let path = tmp.path().join("manifest.json");
        let mut m: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        m["format"] = Value::String("wrong-format".to_string());
        std::fs::write(&path, serde_json::to_string_pretty(&m).unwrap()).unwrap();
        assert!(matches!(
            StarCatalog::open(tmp.path(), false),
            Err(CatalogError::Manifest(_))
        ));
    }

    #[test]
    fn rejects_missing_file() {
        let tmp = TempDir::new("miss");
        write_synthetic(tmp.path(), 2, 20);
        std::fs::remove_file(tmp.path().join("quads-3.npy")).unwrap();
        match StarCatalog::open(tmp.path(), false) {
            Err(CatalogError::Missing(p)) => assert!(p.ends_with("quads-3.npy")),
            Err(e) => panic!("expected Missing, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn rejects_checksum_mismatch() {
        let tmp = TempDir::new("csum");
        write_synthetic(tmp.path(), 3, 20);
        let sp = tmp.path().join("stars.npy");
        let mut bytes = std::fs::read(&sp).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&sp, bytes).unwrap();
        match StarCatalog::open(tmp.path(), true) {
            Err(CatalogError::Checksum(name)) => assert_eq!(name, "stars.npy"),
            Err(e) => panic!("expected Checksum, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn rejects_wrong_descr() {
        let tmp = TempDir::new("descr");
        write_synthetic(tmp.path(), 4, 20);
        let data = vec![0u8; (CELL_COUNT + 1) * 4];
        write_npy(&tmp.path().join("cells.npy"), "'<i4'", &[CELL_COUNT + 1], &data).unwrap();
        match StarCatalog::open(tmp.path(), false) {
            Err(CatalogError::Layout(msg)) => assert!(msg.contains("cells.npy")),
            Err(e) => panic!("expected Layout, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn rejects_truncated_npy() {
        let tmp = TempDir::new("trunc");
        write_synthetic(tmp.path(), 5, 20);
        let sp = tmp.path().join("stars.npy");
        let mut bytes = std::fs::read(&sp).unwrap();
        bytes.truncate(bytes.len() - 7);
        std::fs::write(&sp, bytes).unwrap();
        match StarCatalog::open(tmp.path(), false) {
            Err(CatalogError::Layout(msg)) => assert!(msg.contains("stars.npy")),
            Err(e) => panic!("expected Layout, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn rejects_cells_not_matching_stars() {
        let tmp = TempDir::new("cells");
        write_synthetic(tmp.path(), 6, 20);
        let cp = tmp.path().join("cells.npy");
        let bytes = std::fs::read(&cp).unwrap();
        let arr = read_npy(&bytes).unwrap();
        let mut data = arr.data.to_vec();
        let start = CELL_COUNT * 8;
        let last_val = i64::from_le_bytes(data[start..start + 8].try_into().unwrap()) + 1;
        data[start..start + 8].copy_from_slice(&last_val.to_le_bytes());
        write_npy(&cp, CELLS_DESCR, &[CELL_COUNT + 1], &data).unwrap();
        match StarCatalog::open(tmp.path(), false) {
            Err(CatalogError::Layout(msg)) => assert!(msg.contains("cells.npy")),
            Err(e) => panic!("expected Layout, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn rejects_quad_index_out_of_range() {
        let tmp = TempDir::new("qidx");
        write_synthetic(tmp.path(), 7, 20);
        let qp = tmp.path().join("quads-0.npy");
        let mut data = vec![0u8; QUAD_RECORD_SIZE];
        data[0..4].copy_from_slice(&(20i32).to_le_bytes());
        write_npy(&qp, QUAD_DESCR, &[1], &data).unwrap();
        match StarCatalog::open(tmp.path(), false) {
            Err(CatalogError::Layout(msg)) => assert!(msg.contains("quads-0.npy")),
            Err(e) => panic!("expected Layout, got {e:?}"),
            Ok(_) => panic!("expected error"),
        }
    }

    #[test]
    fn find_catalog_prefers_configured_then_env() {
        let cfg = TempDir::new("find_cfg");
        let env_d = TempDir::new("find_env");
        let exe_d = TempDir::new("find_exe");
        let user_d = TempDir::new("find_user");
        let empty = TempDir::new("find_empty");
        std::fs::write(cfg.path().join("manifest.json"), "{}").unwrap();
        std::fs::write(env_d.path().join("manifest.json"), "{}").unwrap();
        let exe_cat = exe_d.path().join("catalog");
        std::fs::create_dir_all(&exe_cat).unwrap();
        std::fs::write(exe_cat.join("manifest.json"), "{}").unwrap();
        std::fs::write(user_d.path().join("manifest.json"), "{}").unwrap();

        assert_eq!(
            find_catalog_in(
                Some(cfg.path()),
                Some(env_d.path().to_string_lossy().into_owned()),
                Some(exe_d.path().to_path_buf()),
                user_d.path().to_path_buf()
            ),
            Some(cfg.path().to_path_buf())
        );
        assert_eq!(
            find_catalog_in(
                Some(empty.path()),
                Some(env_d.path().to_string_lossy().into_owned()),
                Some(exe_d.path().to_path_buf()),
                user_d.path().to_path_buf()
            ),
            Some(env_d.path().to_path_buf())
        );
        assert_eq!(
            find_catalog_in(
                None,
                Some(env_d.path().to_string_lossy().into_owned()),
                Some(exe_d.path().to_path_buf()),
                user_d.path().to_path_buf()
            ),
            Some(env_d.path().to_path_buf())
        );
        assert_eq!(
            find_catalog_in(
                None,
                Some(empty.path().to_string_lossy().into_owned()),
                Some(exe_d.path().to_path_buf()),
                user_d.path().to_path_buf()
            ),
            Some(exe_cat)
        );
        assert_eq!(
            find_catalog_in(None, None, None, user_d.path().to_path_buf()),
            Some(user_d.path().to_path_buf())
        );
    }

    #[test]
    #[ignore]
    fn real_catalog_opens_and_codes_match() {
        let Ok(dir) = std::env::var(CATALOG_ENV) else {
            eprintln!("skipping real_catalog_opens_and_codes_match: {CATALOG_ENV} not set");
            return;
        };
        let cat = StarCatalog::open(Path::new(&dir), true).unwrap();
        assert_eq!(cat.version, "dr4-g10-1");
        assert_eq!(cat.stars.len(), 474_790);
        for band in 0..QUAD_TABLE_COUNT {
            let q = &cat.quads[band];
            let count = q.stars.len();
            let samples = count.min(500);
            for s in 0..samples {
                let idx = if samples <= 1 {
                    0
                } else {
                    s * (count - 1) / (samples - 1)
                };
                let ids = q.stars[idx];
                let vecs = ids.map(|id| cat.vector(id as usize, None));
                let (code, order) = quad_code(&vecs).expect("quad_code returned None");
                assert_eq!(order, [0, 1, 2, 3], "band={band} idx={idx}");
                for c in 0..4 {
                    let diff = (code[c] - q.codes[idx][c] as f64).abs();
                    assert!(diff < 1e-5, "band={band} idx={idx} c={c} diff={diff}");
                }
            }
        }
    }
}
