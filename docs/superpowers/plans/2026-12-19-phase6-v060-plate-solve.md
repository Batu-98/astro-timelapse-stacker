# Phase 6 v0.6.0 — Star Catalog, In-App Download and Plate Solver Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Read AstroMosaic's Gaia catalog, let the user download it from inside the program, and blind/hinted plate-solve each stacked window, reported through the CLI.

**Architecture:** Four new `tlstack-core` modules (`star_patterns`, `catalog`, `catalog_download`, `platesolve`) mirror AstroMosaic R8 (`star_patterns.py`, `star_catalog.py`, `pattern_anchor.py`) in fresh Rust. The pipeline solves each window's stacked linear image right before the astro stage when `StackConfig.plate_solve` is set; nothing else in the pipeline changes. CLI gets `catalog` and `solve` subcommands and `stack --plate-solve`; the GUI gets only a "Star catalog" section in Settings.

**Tech Stack:** Rust 2021, `nalgebra` (SVD for Kabsch), `rayon`, `serde_json`; new: `sha2`, `ureq` (rustls TLS) behind a default-on `catalog-download` feature.

**Spec:** [docs/superpowers/specs/2026-12-19-phase6-plate-solve-design.md](../specs/2026-12-19-phase6-plate-solve-design.md) — v0.6.0 scope only (§5.1, §5.2, §5.3, the solve half of §5.4, §6 except colour). Photometric colour, Moon/planet masking and proper-motion-by-capture-date are v0.6.x and **not** in this plan.

**Reference sources (read-only):** AstroMosaic Python at `C:\Software\AstroMosaic_v1\src\astromosaic\` (`astrometry/star_patterns.py`, `astrometry/star_catalog.py`, `alignment/pattern_anchor.py`, `geometry/camera.py` for `fit_rotation`). Real catalog: `C:\Software\AstroMosaic_v1\.tooling\r8-catalog\catalog\`. Python with numpy/scipy for fixtures: `C:\Software\AstroMosaic_v1\.venv\Scripts\python.exe`.

## Global Constraints

- Code is MIT; implement fresh from the method. Copy nothing from SetiAstro. Credit tetra3 (Apache-2.0) and astrometry.net (Lang et al. 2010) in module docs.
- Catalog format string `astromosaic-star-catalog-1`, version `dr4-g10-1`, epoch 2017.5; record layouts exactly as spec §5.1.
- Compiled-in source: base URL `https://github.com/Batu-98/astro-timelapse-stacker/releases/download/catalog-v1/`, `manifest.json` SHA-256 `1094d538843a4c957db74d17a86ade6fc3663d20a6a2275be169e71d13597a03`, `LICENSE-DATA.txt` SHA-256 `c61a5d1dda536a719d2b7016da2596842654a91f6d8b5b7face3be793b60dc56`. (This replaces spec §5.2's "build-time environment variables": the files exist, so the real hashes are constants; tests pass their own `CatalogSource`.)
- Solver constants (spec §5.3, from `pattern_anchor.py`): `ACCEPT_LOG_ODDS = ln(1e9)`, `MIN_MATCHES = 8`, `CODE_TOLERANCE = 0.025`, `ARC_TOLERANCE = 0.05`, `ZONE = 0.6`, `HORIZON_DEG = 5.0`, `TEST_STARS = 150`, `QUADS_PER_BAND = 3000`, `BUDGET_SECONDS = 10.0`, `MATCH_PX = 5.0`, `MATCH_GROWTH = 0.015`, `INNER_STARS = 3`, `MAX_FIT_PX = 8.0`. Never loosen any of them to raise the solve rate.
- No network access unless the user starts a download. No telemetry, no update check.
- With `plate_solve` unset (default) CPU output stays bit-identical to v0.5.3.
- Catalog loading, downloading and solving never run on the GUI thread.
- New persisted GUI fields use `#[serde(default)]`.
- Gates before every commit: `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`, `cargo test --release --workspace --locked`. After a dependency change: `python tools/third_party_notices.py` then `--check` reports "up to date".
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Catalog folder from an older/newer builder or hand-edited manifest** (unknown `format`, missing file, extra file, truncated `.npy`): expect a `CatalogError` naming the file, never a panic or an out-of-bounds index. → Task 2 tests `rejects_*`.
2. **Download interrupted, cancelled, or a server returning HTML/404 instead of the file** (GitHub returns 404 until `catalog-v1` exists): expect the previous install untouched, the temp folder removed, and a message that says the catalog release was not found. → Task 3 tests.
3. **Frames with no SkyMask, an all-ground mask, or a cloudy window with < 8 usable stars**: expect "too few stars" result, no panic, the run continues. → Task 4 test `too_few_stars_is_a_clean_failure`, Task 5 test `cloudy_window_does_not_stop_the_run`.
4. **Missing or wrong focal length** (Canon 6D: none in EXIF; zoom lenses a few % off; manual `--focal-length` given): sweep finds it; a manual value is used as the first guess. → Task 4 tests `solves_with_6pct_focal_error_via_sweep`, `solves_without_focal_length`.
5. **Hinted solve across a long gap** (stride > 1, dropped frames, timestamps missing or non-monotonic): falls back to a blind solve, never accepts a stale pose. → Task 5 test `hint_failure_falls_back_to_blind`.

---

### Task 1: Star patterns (`star_patterns.rs`) and a static k-d tree

**Files:**
- Create: `crates/tlstack-core/src/kdtree.rs`, `crates/tlstack-core/src/star_patterns.rs`
- Create: `crates/tlstack-core/tests/data/quad_fixture.json`, `tools/make_quad_fixture.py`
- Modify: `crates/tlstack-core/src/lib.rs` (add `pub mod kdtree; pub mod star_patterns;`)

**Interfaces:**
- Produces (`kdtree`): `pub struct KdTree<const D: usize>`; `KdTree::new(points: Vec<[f64; D]>) -> Self`; `fn within(&self, p: &[f64; D], r: f64) -> Vec<usize>` (Euclidean, sorted ascending); `fn nearest(&self, p: &[f64; D], max_dist: f64) -> Option<(usize, f64)>`; `fn len(&self) -> usize`.
- Produces (`star_patterns`): `pub struct QuadBand { pub low: f64, pub high: f64 }` with `fn radius(&self) -> f64 { self.high / 4.0 }`; `pub const QUAD_BANDS_DEG: [(f64, f64); 6] = [(3.2,5.1),(5.1,8.2),(8.2,13.1),(13.1,21.0),(21.0,33.6),(33.6,53.7)]`; `pub fn quad_bands() -> [QuadBand; 6]` (radians); `pub fn chord(angle: f64) -> f64`; `pub fn local_maxima(vectors: &[[f64;3]], rank: &[usize], radius: f64) -> Vec<usize>`; `pub fn quad_code(v: &[[f64;3];4]) -> Option<([f64;4], [usize;4])>`; `pub struct Quads { pub stars: Vec<[u32;4]>, pub codes: Vec<[f64;4]>, pub arcs: Vec<f64> }`; `pub fn build_quads(vectors: &[[f64;3]], pattern: &[usize], band: &QuadBand, allowed: Option<&[bool]>, limit: Option<usize>) -> Quads`.

- [ ] **Step 1: Generate the Python fixture.** Write `tools/make_quad_fixture.py` that seeds `numpy.random.default_rng(7)`, draws 60 unit vectors within 25° of `(0.3, -0.5, 0.81)` (normalised), ranks them by index, and writes JSON with: `vectors`, `local_maxima` for band 2 radius, `build_quads(..., QUAD_BANDS[2], limit=200)` → `stars`/`codes`/`arcs`, and `quad_code` for the first 20 consecutive 4-tuples. Run it with the AstroMosaic venv (`PYTHONPATH=C:\Software\AstroMosaic_v1\src`), output to `crates/tlstack-core/tests/data/quad_fixture.json`.

- [ ] **Step 2: Write failing tests** in `star_patterns.rs` `mod tests`:
  - `quad_code_matches_python_fixture` — every fixture tuple: same `Some/None`, same order, code within `1e-9`.
  - `build_quads_matches_python_fixture` — same quad list in the same order, codes within `1e-9`, arcs within `1e-12`.
  - `local_maxima_matches_python_fixture`.
  - `quad_code_is_rotation_invariant` — apply a random rotation to 4 vectors; code within `1e-9`, order identical.
  - `quad_code_rejects_far_hemisphere_and_outside_circle`.
  - In `kdtree.rs`: `within_matches_brute_force` (2,000 random 4-D points, 50 queries, r = 0.025 and 0.3) and `nearest_matches_brute_force`.

- [ ] **Step 3: Run** `cargo test --release -p tlstack-core star_patterns kdtree` → FAIL (not defined).

- [ ] **Step 4: Implement.** `kdtree`: median split on the widest axis, indices only, iterative search. `star_patterns`: follow `star_patterns.py` line for line in semantics: A,B = argmin of the dot-product matrix with diagonal set to 2.0 (ties → first in row-major order, as `np.argmin`); tangent plane helper `(1,0,0)` if `|c.x| < 0.9` else `(0,1,0)`; swap rule `w_c.re + w_d.re > 1`; C/D order by real part; pairs from a 3-D `KdTree` over `vectors[pattern]` within `chord(band.high)`, filtered `arc >= band.low`, sorted by `(i+j, min(i,j))`; inner stars = sorted `within(middle, chord(half))` minus A,B, first `INNER_STARS`; C–D combos in `itertools.combinations` order.

- [ ] **Step 5: Run tests** → PASS. Run the clippy gates.

- [ ] **Step 6: Commit** `feat(core): star patterns and k-d tree for plate solving`.

### Task 2: Catalog reader and test-catalog writer (`catalog.rs`)

**Files:**
- Create: `crates/tlstack-core/src/catalog.rs`, `crates/tlstack-core/src/npy.rs`
- Modify: `crates/tlstack-core/src/lib.rs`, `crates/tlstack-core/src/error.rs` (if a new variant fits the existing style; otherwise `CatalogError` stays local), `Cargo.toml` (workspace `sha2 = "0.10"`), `crates/tlstack-core/Cargo.toml`

**Interfaces:**
- Consumes: Task 1 `quad_bands`, `local_maxima`, `build_quads`, `KdTree<4>`.
- Produces:
  - `pub const CATALOG_FORMAT: &str = "astromosaic-star-catalog-1"`, `pub const CATALOG_ENV: &str = "TLSTACK_STAR_CATALOG"`, `pub const MISSING_COLOR: i8 = -128`.
  - `#[derive(Clone, Copy)] pub struct CatalogStar { pub xyz: [f32;3], pub mag_milli: i16, pub bp_rp: i8, pub pm_ra: i16, pub pm_dec: i16, pub source: u8 }`.
  - `pub struct StarCatalog { pub directory: PathBuf, pub version: String, pub epoch: f64, pub stars: Vec<CatalogStar>, pub cells: Vec<i64>, pub quads: Vec<CatalogQuads> }` with `pub struct CatalogQuads { pub stars: Vec<[i32;4]>, pub codes: Vec<[f32;4]>, pub arcs: Vec<f32> }`.
  - `#[derive(Debug, thiserror::Error)] pub enum CatalogError { Missing(PathBuf), Manifest(String), Checksum(String /*file*/), Layout(String) , Io(std::io::Error)}`.
  - `impl StarCatalog { pub fn open(dir: &Path, verify: bool) -> Result<Self, CatalogError>; pub fn code_tree(&self, band: usize) -> &KdTree<4> /* OnceLock per band */; pub fn vector(&self, i: usize, epoch: Option<f64>) -> [f64;3]; pub fn magnitude(&self, i: usize) -> f64; pub fn cone(&self, center: [f64;3], radius: f64, brightest: Option<usize>) -> Vec<usize>; }`
  - `pub fn find_catalog(configured: Option<&Path>) -> Option<PathBuf>` — order: configured → `$TLSTACK_STAR_CATALOG` → `<exe dir>/catalog` → `user_catalog_dir()`; a place counts when it holds `manifest.json`.
  - `pub fn user_catalog_dir() -> PathBuf` — `%LOCALAPPDATA%\AstroTimelapseStacker\catalog` on Windows, `$XDG_DATA_HOME|~/.local/share/AstroTimelapseStacker/catalog` elsewhere (same fallback style as `watermark::watermark_presets_dir`).
  - `pub fn write_component(dir: &Path, vectors: &[[f64;3]], mag: &[f64], bp_rp: &[f64] /*NaN = missing*/, pm_ra: &[f64], pm_dec: &[f64], source: &[u8], version: &str) -> std::io::Result<()>` — writes the same files and manifest (with SHA-256 per file) as `star_catalog.write_component` + the builder; used by tests and the synthetic solver tests.
  - `pub fn sha256_file(path: &Path) -> std::io::Result<String>` (lower-case hex).
  - `npy`: `pub fn read_npy(bytes: &[u8]) -> Result<(String /*descr*/, Vec<usize> /*shape*/, &[u8] /*data*/), String>`; `pub fn write_npy(path, descr: &str, shape: &[usize], data: &[u8])`. Accept versions 1.0 and 2.0, `fortran_order: False` only.

- [ ] **Step 1: Write failing tests** (`catalog.rs` `mod tests`, temp dirs under `std::env::temp_dir()`):
  - `round_trip_synthetic_component` — 5,000 random stars written then opened with `verify = true`; star count, epoch 2017.5, a cone of 10° returns exactly the brute-force set, brightest first.
  - `cell_scheme_matches_python` — `CELL_COUNT` equals Python's value (compute in Task 1's fixture script and add to the fixture JSON: `cell_count`, and `cell_index` of 20 fixed RA/Dec pairs).
  - `proper_motion_moves_star` — a star with `pm_dec = 1000` mas/yr moved to epoch 2027.5 is 10″ north (within 1e-3″).
  - `rejects_wrong_format`, `rejects_missing_file`, `rejects_checksum_mismatch` (flip one byte in `stars.npy`), `rejects_wrong_descr`, `rejects_truncated_npy`, `rejects_cells_not_matching_stars`, `rejects_quad_index_out_of_range` — each returns the matching `CatalogError` variant and names the file.
  - `find_catalog_prefers_configured_then_env`.
  - `#[ignore] real_catalog_opens_and_codes_match` — opens `$TLSTACK_STAR_CATALOG` (set to the real catalog path), checks version `dr4-g10-1`, 474,790 stars, and for 500 random stored quads per band recomputes `quad_code` from the stored star vectors (epoch 2017.5): stored order is canonical and codes within `1e-5`.

- [ ] **Step 2: Run** → FAIL.

- [ ] **Step 3: Implement.** Read each file once into memory (`std::fs::read`), parse with `npy`, check `descr` strings exactly: stars `[('x', '<f4'), ('y', '<f4'), ('z', '<f4'), ('mag', '<i2'), ('bp_rp', '|i1'), ('pm_ra', '<i2'), ('pm_dec', '<i2'), ('source', '|u1')]` (20-byte packed records), cells `<i8`, quads `[('stars', '<i4', (4,)), ('code', '<f4', (4,)), ('arc', '<f4')]` (36 bytes). Run the Python reader's checks (spec §5.1). Cone: cells from `cone_cells(ra, dec, radius_deg + 1.0)` as in `star_catalog.py`, then the exact dot test, then stable sort by `mag_milli`. Proper motion as `unit_from_records`.

- [ ] **Step 4: Run tests** (and the ignored one with `TLSTACK_STAR_CATALOG=C:\Software\AstroMosaic_v1\.tooling\r8-catalog\catalog cargo test --release -p tlstack-core real_catalog -- --ignored`) → PASS. Regenerate notices; gates.

- [ ] **Step 5: Commit** `feat(core): read the AstroMosaic star catalog component`.

### Task 3: In-app download (`catalog_download.rs`)

**Files:**
- Create: `crates/tlstack-core/src/catalog_download.rs`
- Modify: `Cargo.toml` (workspace `ureq = { version = "3", default-features = false, features = ["rustls"] }` — or the 2.x equivalent if 3 does not build on the workspace MSRV), `crates/tlstack-core/Cargo.toml` (`[features] default = ["gpu", "catalog-download"]`, `catalog-download = ["dep:ureq"]`), `crates/tlstack-core/src/lib.rs` (`#[cfg(feature = "catalog-download")] pub mod catalog_download;`), `THIRD_PARTY_NOTICES.md` (regenerated), `.github/workflows/*` only if the no-default-features job needs the flag list updated.

**Interfaces:**
- Consumes: Task 2 `sha256_file`, `StarCatalog::open`, `user_catalog_dir`.
- Produces:
  - `pub struct CatalogSource { pub base_url: String, pub manifest_sha256: String, pub licence_sha256: String }`; `impl Default` → Global Constraints values.
  - `pub const DATA_LICENCE_SUMMARY: &str` — the text shown before downloading: the four lines of `LICENSE-DATA.txt` with "AstroMosaic's GPL licence" replaced by "this program's MIT licence".
  - `pub struct DownloadProgress { pub done_bytes: u64, pub total_bytes: u64, pub file: String }`.
  - `pub enum DownloadError { NotPublished /*HTTP 404*/, Http(u16), Network(String), Checksum(String), Io(std::io::Error), Cancelled, Catalog(CatalogError) }` with `Display` messages a user can act on (NotPublished: "The star catalog release was not found on GitHub. Download the files by hand or try again later.").
  - `pub fn download_catalog(source: &CatalogSource, target: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(DownloadProgress)) -> Result<PathBuf, DownloadError>`.

- [ ] **Step 1: Write failing tests** using an in-test HTTP/1.1 server on `127.0.0.1:0` (std `TcpListener` in a thread, serving a synthetic component written by Task 2's `write_component` plus a `LICENSE-DATA.txt`; source hashes computed from those files):
  - `downloads_and_installs_component` — result opens with `StarCatalog::open(_, true)`; the last progress report has `done_bytes == total_bytes ==` the sum of all served file sizes.
  - `manifest_hash_mismatch_installs_nothing` — `target` absent afterwards, no `*.partial` dir left.
  - `file_hash_mismatch_installs_nothing` — server corrupts `stars.npy`.
  - `http_404_reports_not_published`.
  - `dropped_connection_keeps_previous_install` — an existing valid install at `target` is unchanged (hash of its manifest equal before/after).
  - `cancel_stops_and_cleans_up` — cancel flag set from the progress callback after the first file.

- [ ] **Step 2: Run** → FAIL.

- [ ] **Step 3: Implement.** Fetch `manifest.json`, check SHA-256 against `source.manifest_sha256`, parse `files`; fetch `LICENSE-DATA.txt` (check `licence_sha256`) and each listed file into `<target>.partial/`, streaming with a 64 KiB buffer, checking `cancel` between chunks and SHA-256 after each file. Then `StarCatalog::open(partial, true)`; on success move any existing `target` to `<target>.old`, rename `partial` → `target`, delete `.old`; on any error delete `partial` and restore `.old`. The manifest lists no sizes, so `total_bytes` is the running sum of each response's `Content-Length` (0 when a server omits it; callers then show per-file progress).

- [ ] **Step 4: Run tests** → PASS. `cargo clippy -p tlstack-core --no-default-features ...` must still pass (module compiled out). Notices regenerated; gates.

- [ ] **Step 5: Commit** `feat(core): download the star catalog with checksum verification`.

### Task 4: Plate solver (`platesolve.rs`)

**Files:**
- Create: `crates/tlstack-core/src/platesolve.rs`, `crates/tlstack-core/src/platesolve/synthetic.rs` (test-only helpers, `#[cfg(test)]` or `pub mod testing` if Task 5 needs them)
- Modify: `crates/tlstack-core/src/lib.rs`

**Interfaces:**
- Consumes: Task 1, Task 2; `stars::{Star, detect_stars, StarDetectConfig}`; `image_buf::{LinearImage, SkyMask}`.
- Produces:
  - `pub struct SolveCamera { pub width: u32, pub height: u32, pub focal_px: f64, pub k1: f64 }` — principal point `((w-1)/2, (h-1)/2)`; `fn ray(&self, x: f64, y: f64) -> [f64;3]` = normalised `((x-cx)/f, (y-cy)/f, 1)` (x right, y down, z forward: right-handed; `k1` divides the radius by `1 + k1·r²` in normalised coordinates); `fn project(&self, v: [f64;3]) -> Option<(f64, f64)>`.
  - `pub fn focal_px(focal_mm: f64, pitch_um: f64) -> f64 { focal_mm / pitch_um * 1000.0 }`.
  - `pub struct SolveInput<'a> { pub stars: &'a [Star], pub width: u32, pub height: u32, pub mask: Option<&'a SkyMask>, pub focal_px: Option<f64>, pub pitch_um: Option<f64>, pub epoch: Option<f64> }`.
  - `pub struct SolveOptions { pub budget: Duration /*10 s*/, pub focal_sweep: FocalSweep, pub hint: Option<Matrix3<f64>> }`; `pub enum FocalSweep { Off, Auto /*sweep only when focal_px is None or the first try fails*/ }`.
  - `#[derive(Clone, Debug, Serialize)] pub struct PlateSolution { pub rotation: [[f64;3];3] /*camera → ICRS*/, pub focal_px: f64, pub k1: f64, pub center_ra_deg: f64, pub center_dec_deg: f64, pub roll_deg: f64, pub fov_deg: (f64, f64), pub matched: usize, pub log_odds: f64, pub fit_px: f64, pub residual_p95_px: f64, pub catalog_version: String, pub hinted: bool, pub elapsed_ms: u64 }`.
  - `#[derive(Clone, Debug, Serialize)] pub struct SolveFailure { pub reason: String, pub best_matches: usize, pub best_log_odds: f64, pub tried: usize, pub elapsed_ms: u64 }`.
  - `pub fn solve(input: &SolveInput, catalog: &StarCatalog, opts: &SolveOptions) -> Result<PlateSolution, SolveFailure>`.
  - `pub fn detect_for_solve(img: &LinearImage, mask: Option<&SkyMask>) -> Vec<Star>` — `detect_stars` with `max_stars: 1000`, sorted by flux descending.
  - `pub fn fit_rotation(image: &[[f64;3]], sky: &[[f64;3]]) -> (Matrix3<f64>, f64 /*rms rad*/)` — Kabsch via `nalgebra` SVD, with the determinant sign correction (proper rotation), as `geometry/camera.py::fit_rotation`.
  - `pub fn poisson_log_sf(k_minus_1: i64, lambda: f64) -> f64` — `ln P(X > k-1)`, stable for k ≤ 1000 (sum of terms in log space from k upward until terms < 1e-17 of the total).

- [ ] **Step 1: Write failing tests.** A synthetic sky helper builds a test catalog with `write_component` (40,000 stars, magnitudes 1–10 with a realistic count-vs-magnitude slope, random BP−RP, `QUAD_BANDS` tables built by Task 2's writer) and projects it through a known `SolveCamera` + rotation to `Vec<Star>` (flux from magnitude, Gaussian centroid noise 0.3 px, 10 % random extra stars, 10 % catalog stars dropped):
  - `solves_synthetic_24mm_field` — 6000×4000, pitch 5.94 µm, 24 mm: rotation within 0.05° (angle of `R_true^T·R`), `matched ≥ 30`, `log_odds ≥ ln(1e9)`, `fit_px < 1.0`.
  - `solves_synthetic_50mm_field` — same at 50 mm.
  - `mirrored_field_is_not_solved` — x → w-1-x on the stars.
  - `solves_with_4pct_focal_error` — `focal_px` given 4 % high, `FocalSweep::Off`.
  - `solves_with_6pct_focal_error_via_sweep` — 6 % high, `FocalSweep::Off` fails, `Auto` solves; solved focal within 1 % of truth.
  - `solves_without_focal_length` — `focal_px: None`, `pitch_um: Some(6.55)`, true focal 35 mm on 5472×3648; `Auto` solves; focal within 1 %.
  - `hinted_solve_skips_patterns` — hint = truth rotated 0.1° about z; `hinted == true`, `tried == 1` reported through the solution path, `elapsed_ms` < blind case.
  - `too_few_stars_is_a_clean_failure` — 5 stars → `Err` with reason containing "Too few stars".
  - `ground_boundary_excludes_pattern_stars` — mask with bottom 40 % ground: no star within `5° · focal_px` of ground is used for patterns (expose a `pub(crate) fn pattern_zone(...) -> Vec<bool>` and assert on it).
  - `random_fields_are_never_accepted_synthetic` — 200 fields of uniformly random positions/fluxes against the synthetic catalog, `rayon` in parallel: 0 accepted.
  - `poisson_log_sf_matches_reference` — values from `scipy.stats.poisson.logsf` added to the fixture JSON by Task 1's script for (k, λ) ∈ {(1,0.5),(8,0.3),(30,2.0),(150,5.0)} within 1e-9 relative.
  - `#[ignore] random_fields_are_never_accepted_real_catalog` — 1,000 fields (500 uniform random, 500 real-looking: a solved TL01 star list with positions shuffled) against the real catalog: 0 accepted. Prints total runtime.

- [ ] **Step 2: Run** → FAIL.

- [ ] **Step 3: Implement** `solve` following `pattern_anchor.py` (`_panel`, `_score`, `_refine`, `_candidate`, `pattern_anchor`) with these Rust-specific decisions:
  - Zone: radius ≤ `ZONE` × half-diagonal; when a mask exists, downsample it to 16-px cells (cell is sky when mean alpha ≥ 0.5), compute each sky cell's distance to the nearest ground cell (exact Euclidean, brute force over the boundary cells is fine at this size), and require `distance_px ≥ HORIZON_DEG.to_radians() · focal_px`.
  - Scoring: catalog cone as in `_score`; nearest-neighbour matching by brute force (≤150 × ≤450); `given = 4` in blind mode; `expected` and Poisson log-odds exactly as `_score`.
  - Refine: two rounds at scale 1.0 then 0.5, as `_refine`.
  - Accept: `matches ≥ MIN_MATCHES && log_odds ≥ ACCEPT_LOG_ODDS && fit_px ≤ MAX_FIT_PX` (`fit_px` over the central crop as `_candidate`; take AstroMosaic's `central_crop` definition from `alignment/anchors.py`). `residual_p95_px` over all matches.
  - Rotation dedupe: skip a candidate within 0.5° of one already scored (`trace(R·Sᵀ) > 1 + 2cos 0.5°`).
  - Focal sweep (`Auto`, when `focal_px` is None or a first pass at the given focal fails): try focal lengths `f_k = f_0 · 1.25^k` for k = 0, ±1, ±2, … covering 10–135 mm equivalent at the given pitch (f_0 = given focal or 24 mm), nearest first. In sweep passes the arc test is replaced by `|ratio − 1| ≤ 0.125` and each candidate rebuilds the rays at `f_k · ratio` (ratio = catalog arc / image arc) before `_score`. The 10 s budget covers the whole sweep.
  - Hint: verification + refine only (as `rotation is not None` branch); on failure return `Err` with reason "hint did not verify" (the caller decides on a blind retry).
  - Output `center_ra/dec` from `R · (0,0,1)`; `roll_deg` = angle of the camera's −y axis (up) from celestial north, east positive; `fov_deg` from the solved focal.

- [ ] **Step 4: Run tests** → PASS; gates.

- [ ] **Step 5: Commit** `feat(core): blind and hinted plate solving with focal sweep`.

### Task 5: Solve every window in the pipeline

**Files:**
- Modify: `crates/tlstack-core/src/pipeline.rs`
- Test: `crates/tlstack-core/tests/integration_tests.rs`

**Interfaces:**
- Consumes: Task 4 `solve`, `detect_for_solve`, `PlateSolution`, `SolveFailure`; `exif::{read_frame_meta, resolve_optics, OpticsOverride}`.
- Produces:
  - `StackConfig.plate_solve: Option<PlateSolveConfig>` (`#[serde(skip)]` if `StackConfig` is serialised; default `None`).
  - `pub struct PlateSolveConfig { pub catalog: Arc<StarCatalog>, pub optics: OpticsOverride, pub budget: Duration }`.
  - `pub struct WindowSolve { pub output_index: usize, pub center_frame: String, pub result: Result<PlateSolution, SolveFailure> }` (`Serialize`).
  - `RunReport.plate_solutions: Vec<WindowSolve>` (empty when off).

- [ ] **Step 0: Record the baseline.** Before editing `pipeline.rs`, run the existing `synthetic.rs` demo sequence through `process_sequence` with the current code and store the SHA-256 of every output TIFF in `crates/tlstack-core/tests/data/plate_solve_off_baseline.json`.

- [ ] **Step 1: Write failing tests** (integration; `synthetic.rs` frames are not catalog-based, so build a 10-frame synthetic TIFF sequence by rendering Task 4's projected catalog stars as Gaussians into 1200×800 `LinearImage`s, mild radial distortion `k1 = -0.02`, the camera rotating at the sidereal rate between frames 30 s apart (timestamps written as `DateTimeOriginal`), `focal_px` given through `optics`):
  - `plate_solve_off_is_bit_identical` — the demo sequence with `plate_solve: None` reproduces every hash in the Step 0 baseline.
  - `every_window_gets_a_solution` — first window `hinted == false`, the rest `hinted == true`, each rotation within 0.1° of truth, `fit_px < 1.0` (spec §6 synthetic criterion).
  - `hint_failure_falls_back_to_blind` — one frame's timestamp set 2 h off: that window is still solved, `hinted == false`.
  - `cloudy_window_does_not_stop_the_run` — one window with all stars removed: its `result` is `Err`, the run completes and the next window solves blind.

- [ ] **Step 2: Run** → FAIL.

- [ ] **Step 3: Implement.** In `process_sequence_with_masters`, when `cfg.plate_solve` is set: read `FrameMeta` of each window's centre frame once up front (`read_frame_meta`, errors → `None` fields), resolve optics once from the first frame with `cfg.plate_solve.optics`; in the window loop, right before the astro stage, run `detect_for_solve(&stacked, prepared_mask)` then `solve`. Hint = previous solved rotation advanced by Earth's rotation: `Rz(ω·Δt) · R_prev` with `ω = 7.292_115e-5` rad/s and Δt from the two centre frames' `DateTimeOriginal` (no hint when either is missing or Δt ≤ 0 or Δt > 600 s). If the hinted solve fails, solve blind once. Timing goes to a new `StageTimings.plate_solve_secs`.

- [ ] **Step 4: Run tests** → PASS; gates.

- [ ] **Step 5: Commit** `feat(core): plate-solve each stacked window`.

### Task 6: CLI — `catalog`, `solve`, `stack --plate-solve`

**Files:**
- Modify: `crates/tlstack-cli/src/main.rs`, `crates/tlstack-cli/Cargo.toml` (`serde_json` for `--json`)

**Interfaces:**
- Consumes: Tasks 2–5.
- Produces (user-facing):
  - `tlstack catalog status [--catalog <dir>]` → prints `Star catalog: <version> at <path> (verified)` / `not installed (searched: …)` / `corrupt: <reason>`; exit 0 / 1 / 2.
  - `tlstack catalog download [--accept-data-licence]` → prints `DATA_LICENCE_SUMMARY`, asks `Accept? [y/N]` on stdin unless the flag is given, shows an `indicatif` bar, installs into `user_catalog_dir()`.
  - `tlstack catalog verify [--catalog <dir>]` → full SHA-256 check.
  - `tlstack solve -i <frame-or-dir> [--focal-length mm] [--pixel-pitch um] [--catalog dir] [--json]` → for a directory, solves the middle frame; prints centre RA/Dec (h m s / ° ′ ″), roll, FOV, focal, matched, log-odds, fit/P95 px, time; `--json` prints `PlateSolution`/`SolveFailure`.
  - `tlstack stack ... --plate-solve [--catalog dir]` → loads the catalog (error and exit if missing: "Star catalog not found. Run `tlstack catalog download`."), prints one line per window, writes `<output>/plate_solve.json` (array of `WindowSolve`).

- [ ] **Step 1: Write failing tests** as a `#[cfg(test)] mod tests` in `main.rs` (the CLI has no test files today): `Cli::try_parse_from` accepts `["tlstack","catalog","download","--accept-data-licence"]`, `["tlstack","solve","-i","x.nef","--json"]` and `stack ... --plate-solve`; `format_ra(83.8221) == "05h35m17.3s"`; `format_dec(-5.3911) == "-05°23′28″"`; `format_dec(89.9999) == "+89°59′60″"` is **not** acceptable — expect `"+90°00′00″"` (carry rounding).
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → PASS; gates.
- [ ] **Step 5: Commit** `feat(cli): catalog and solve commands, stack --plate-solve`.

### Task 7: GUI — "Star catalog" section in Settings

**Files:**
- Modify: `crates/tlstack-gui/src/panels/settings_window.rs`, `crates/tlstack-gui/src/state/mod.rs`, `crates/tlstack-gui/src/app.rs`, `crates/tlstack-gui/src/actions/mod.rs`
- Create: `crates/tlstack-gui/src/actions/catalog.rs`

**Interfaces:**
- Consumes: Tasks 2–3.
- Produces: `PersistedGuiState.catalog_path: Option<PathBuf>`, `PersistedGuiState.catalog_licence_accepted: bool` (both `#[serde(default)]`); app state `catalog_status: CatalogStatus` with `enum CatalogStatus { Checking, Missing, Ready { version: String, path: PathBuf }, Corrupt(String), Downloading(DownloadProgress), Failed(String) }`.

- [ ] **Step 1: Write failing tests** in `actions/tests.rs`: `old_state_without_catalog_fields_loads`, `catalog_check_runs_off_the_ui_thread` (status is `Checking` right after the call, becomes `Ready` for a synthetic component within 5 s of polling), `download_failure_sets_failed_and_keeps_ready_install`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** with the existing `std::thread::spawn` + `mpsc` pattern of `actions/runs.rs`. Settings section "Star catalog": status line, path with a folder picker (`rfd`) and "Use default" button, **Download** button (label **Re-download** when Ready). First click opens a modal with `DATA_LICENCE_SUMMARY`, "Accept and download" / "Cancel"; acceptance is stored so later downloads skip the dialog. During download: progress bar (per-file when total unknown) and Cancel. Status is checked on startup in the background (verify = true).
- [ ] **Step 4: Run** → PASS; gates. Manually open the GUI and check the section in dark and light themes (screenshot to the scratchpad); note in the commit message whether this was done.
- [ ] **Step 5: Commit** `feat(gui): star catalog status and download in Settings`.

### Task 8: Real-data acceptance and documentation

**Files:**
- Create: `crates/tlstack-core/tests/plate_solve_real.rs` (all `#[ignore]`)
- Modify: `docs/superpowers/specs/2026-12-19-phase6-plate-solve-design.md` (new §8 "As implemented" with the measured results), `THIRD_PARTY_NOTICES.md` (catalog note: optional, separately licensed, CC BY-NC 3.0 IGO, "ESA, Gaia DPAC", tetra3/astrometry.net credit), `README.md` (how to install the catalog), `CHANGELOG.md` (Unreleased).

- [ ] **Step 1: Write the ignored tests** (`TLSTACK_STAR_CATALOG` must be set; each skips with a message if the folder is absent):
  - `tl01_reference_solves` — `tests/TL01` middle frame: solved, `residual_p95_px < 2.0`, elapsed < 10 s.
  - `z6_kartal_solves`, `z6_topuklu_solves` — window 0 of `C:\Astro\2026-08-12_Denizli\{z6_kartal,Z6_topuklu}` stacked with `-n 5`: solved, P95 < 2 px, < 10 s; then 20 consecutive windows all solved, hinted ones < 1 s each.
  - `canon_6d_solves_with_manual_focal` (`--focal-length 35`) and `canon_6d_solves_by_sweep` (no focal): solved; sweep focal within 3 % of 35 mm.
  - `median_blind_solve_under_3s` — median over the five blind solves above < 3 s.
- [ ] **Step 2: Run** `TLSTACK_STAR_CATALOG=C:\Software\AstroMosaic_v1\.tooling\r8-catalog\catalog cargo test --release -p tlstack-core --test plate_solve_real -- --ignored --nocapture` and the real-catalog false-positive test from Task 4. If a sequence fails, investigate (superpowers:systematic-debugging) — do **not** change the Global Constraints thresholds; if the refit of focal/`k1` (spec §5.3 step 6) is needed, it is a separate, measured commit with before/after numbers.
- [ ] **Step 3: Record** every number (solve rate, P95, times, false positives, machine) in the spec's new §8; update README/CHANGELOG/notices; `python tools/third_party_notices.py --check` → up to date.
- [ ] **Step 4: Commit** `test: real-data plate-solve acceptance; docs for the star catalog`.

### Task 9: Publish `catalog-v1` and release v0.6.0 (maintainer go-ahead required)

- [ ] **Step 1: Stop and ask the maintainer** for explicit approval to create the public release `catalog-v1` in `Batu-98/astro-timelapse-stacker` with the 10 files of `C:\Software\AstroMosaic_v1\.tooling\r8-catalog\catalog\` (not marked latest, notes stating CC BY-NC 3.0 IGO and "ESA, Gaia DPAC"). Do nothing public before the yes.
- [ ] **Step 2:** After the yes: `gh release create catalog-v1 --latest=false --title "Star catalog dr4-g10-1 (Gaia DR4 G<10, CC BY-NC 3.0 IGO)" --notes-file <notes> <10 files>`; then `tlstack catalog download --accept-data-licence` into a fresh temp `LOCALAPPDATA` and `tlstack catalog verify` → verified.
- [ ] **Step 3:** Version bump to 0.6.0 (`Cargo.toml`, `Cargo.lock`), CHANGELOG, README release history, ROADMAP "Current Base" and Phase 6 status ("v0.6.0 shipped: catalog + solver; v0.6.x: propagation, colour"), all gates, release zip + `SHA256SUMS.txt` as for v0.5.3. **Ask the maintainer again** before pushing the tag and creating the v0.6.0 release.
