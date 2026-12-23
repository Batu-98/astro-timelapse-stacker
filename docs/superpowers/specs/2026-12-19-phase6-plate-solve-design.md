# Phase 6: star catalog, plate solving and photometric star colour

Date: 2026-12-19. Status: approved by the maintainer on 2026-12-19.
Roadmap entry: [ROADMAP_PLAN.md §9](../../../ROADMAP_PLAN.md). Source method: AstroMosaic R8
([design](https://github.com/Batu-98/AstroMosaic/blob/main/docs/superpowers/specs/2026-12-12-r8-wide-field-catalog-design.md),
[ADR-0043](https://github.com/Batu-98/AstroMosaic/blob/main/docs/adr/0043-wide-field-pattern-anchors.md)).

## 1. Intent

Star colour in a stacked timelapse today comes from one assumption: the median star of a
field is white (`astro.rs::estimate_star_white_balance`). That is a decent guess, but wrong
for fields dominated by red giants or by blue hot stars, and it says nothing about any one
star. With the sky position known, every matched star has a measured colour in Gaia
(`BP−RP`), and the colour cast can be fitted against real data instead of an assumption.

The visible result for the user is **more faithful star colour**. Plate solving (finding
where on the sky the camera points) is the foundation for it; later uses (star labels, a
refraction model, the optional H-alpha mode of roadmap §12) build on the same pieces but are
not part of this phase.

## 2. Goals, non-goals, anti-goals

**Goals**
- A star catalog the user installs from inside the program (one click, licence shown first).
- A blind solver for the wide fields of timelapse lenses (about 14–50 mm), fast and with no
  false solves.
- The solution carried from one reference frame to every frame of a sequence.
- Photometric star colour calibration as an option next to the current catalog-free mode.

**Non-goals (this phase)**
- ASTAP bridge for narrow fields (< 8°). Timelapse lenses do not need it; it can come later.
- Refraction model, star or constellation labels, Gaia XP spectra, sky-map-based nebula boost.
- Writing WCS into output TIFF headers.

**Anti-goals (failure even if it "works")**
- A wrong solve that is accepted. A missed solve is acceptable; a wrong one paints wrong
  colours silently. Verification thresholds are never relaxed to raise the solve rate.
- Fabricated colour. Calibration only changes channel gains on real star light, as today;
  it never paints a catalog colour onto a star.
- Any network access the user did not start. No update check, no telemetry, no automatic
  download.
- Changed output for users who do not turn the feature on. With the catalog absent or the
  option off, CPU output stays bit-identical to v0.5.3.
- A frozen UI while the catalog loads, downloads or a frame solves.

## 3. Constraints

- **Licences.** Code is MIT. AstroMosaic is GPL-3.0-only; the maintainer wrote it and may
  relicense their own code, but this is an original Rust implementation following the same
  method. Nothing from SetiAstro (GPL-3) is copied. tetra3 (Apache-2.0) is credited as prior
  art. Gaia data is CC BY-NC 3.0 IGO, credit "ESA, Gaia DPAC"; it never ships inside the
  program zip.
- **Catalog format** is AstroMosaic's `astromosaic-star-catalog-1`, read unchanged (§5.1).
- **Engineering rules** of roadmap §14 apply: background threads for loading and solving,
  graceful degradation, `#[serde(default)]` for new persisted fields, CPU reference path,
  real-data acceptance plus false-positive tests.

## 4. Approaches considered (catalog format)

| | Approach | Trade-off |
|---|---|---|
| **A (chosen)** | Read AstroMosaic's catalog folder as is (`manifest.json`, `.npy` files). | One catalog serves both programs; the tested, reproducible builder already exists; download needs no zip. Needs a small `.npy` reader and a 4-D k-d tree over pattern codes, built at load. |
| B | Convert to a project-specific single `.bin`. | Simpler install; but two formats to maintain and a converter to test. |
| C | New Rust builder querying the Gaia archive. | Most independent; most work, duplicates a working builder. |

The maintainer chose **A** on 2026-12-19.

Other decisions made with the maintainer on 2026-12-19:
- The catalog is a **separate download, started from inside the program** (§5.2).
- The phase ships in **two releases**: v0.6.0 = catalog + download + solver (checked through
  the CLI); v0.6.x = propagation to all frames + photometric colour + GUI controls for them.

## 5. Design

### 5.1 Catalog reader (`tlstack-core/src/catalog.rs`, v0.6.0)

- Folder layout, record layouts, cell scheme and pattern bands exactly as AstroMosaic's
  `star_catalog.py` and `star_patterns.py`:
  - `stars.npy`: packed 20-byte records `x,y,z: <f4` (unit vector at the catalog epoch),
    `mag: <i2` (millimag G or Hp), `bp_rp: i1` (0.05 mag steps, −128 = missing),
    `pm_ra, pm_dec: <i2` (mas/yr, `pm_ra` already × cos δ), `source: u1` (0 Gaia, 1 Hipparcos).
    Sorted by cell, then brightness.
  - `cells.npy`: `<i8`, `CELL_COUNT + 1` offsets; cells are 1° declination bands split into
    `max(1, round(360·cos δ_mid))` RA cells.
  - `quads-0.npy` … `quads-5.npy`: records `stars: <i4[4]`, `code: <f4[4]`, `arc: <f4`, one
    table per A–B arc band (3.2°–53.7°).
  - `manifest.json`: `format == "astromosaic-star-catalog-1"`, `version`, `epoch` (2017.5),
    `files` → SHA-256 of each file; plus `LICENSE-DATA.txt`.
- `.npy` reader: parse the v1/v2 header, accept only the exact `descr`, shape and
  little-endian layouts above; anything else is a clean `CatalogError`.
- Files are read into memory once (about 12.5 MB; no memory-mapping crate needed). Each
  file's SHA-256 is checked against the manifest on load; a cell index that does not match
  the star count, or a quad pointing past the last star, is rejected (same checks as the
  Python reader).
- Queries: cone search by unit vector and radius, brightest first, optional count limit;
  proper motion applied to a given epoch. A 4-D k-d tree over each band's codes is built
  lazily on first use.
- Search order: path set in Settings → `TLSTACK_STAR_CATALOG` environment variable →
  `catalog/` next to the executable → `<user data dir>/catalog` (where the download goes).
- Loading runs on a background thread; the GUI and the CLI show version, path and
  "verified / missing / corrupt (reason)".

### 5.2 Download from inside the program (v0.6.0)

- **Where:** Settings gets a "Star catalog" section with the status above and a
  **Download** button (later **Update** when a newer catalog version is known to this build).
  CLI: `tlstack catalog status`, `tlstack catalog download`, `tlstack catalog verify`.
- **Licence first:** before the download starts, a dialog shows the CC BY-NC 3.0 IGO summary
  and the credit "ESA, Gaia DPAC". The download starts only after the user accepts. The CLI
  asks the same question on the terminal, or takes `--accept-data-licence`.
- **Source:** only this project's GitHub release `catalog-v1`
  (`https://github.com/Batu-98/astro-timelapse-stacker/releases/download/catalog-v1/<file>`).
  The base URL and the **SHA-256 of `manifest.json`** are compiled into the program. The
  manifest is fetched first and checked; then every file it lists is fetched and checked
  against the manifest's hash.
- **Safety:** files download into a temporary folder next to the target; only when every file
  passes is the folder renamed into place. A failed or cancelled download leaves the previous
  state untouched. A hash mismatch is reported and nothing is installed.
- **UI:** background thread, progress bar (bytes from each response's `Content-Length`; the
  manifest lists no sizes), Cancel button.
- **Offline:** placing the files by hand in any of the search locations works the same.
- **Hashes:** the files already exist, so the real SHA-256 values of `manifest.json` and
  `LICENSE-DATA.txt` are compiled-in constants; tests pass their own source (URL + hashes)
  to the downloader. (Planning update, 2026-12-19: replaces build-time environment variables.)
- **Crate:** `ureq` with `rustls` (no OpenSSL), behind a default-on `catalog-download`
  feature so a build without network code is possible. `THIRD_PARTY_NOTICES.md` regenerated.
- **Publishing:** the files are AstroMosaic's built catalog `dr4-g10-1` (Gaia DR4 G < 10 plus
  Hipparcos, 474,739 Gaia rows, about 13 MB), found at
  `C:\Software\AstroMosaic_v1\.tooling\r8-catalog\catalog\`; every AstroMosaic 0.3.0–0.4.0b3
  package carries the identical `manifest.json`. They are uploaded once to a `catalog-v1`
  release of this repository with `LICENSE-DATA.txt`; the release text states the data
  licence. It is marked as not the latest release so `v*` release detection is unaffected.
  Publishing it is a public action and waits for the maintainer's explicit go-ahead.

### 5.3 Plate solver (`tlstack-core/src/platesolve.rs`, v0.6.0)

The method of AstroMosaic R8 (`pattern_anchor.py`), implemented fresh in Rust. **Where this
section and `pattern_anchor.py` differ, the Python wins** (builder-check call, 2026-12-19): it
is the version validated on real data (5/5, 23/23, 7/7 panels, 0 accepts in 1,000 random
fields). Its constants are the baseline: `ACCEPT_LOG_ODDS = ln(1e9)`, `MIN_MATCHES = 8`,
`CODE_TOLERANCE = 0.025`, `ARC_TOLERANCE = 0.05`, `ZONE = 0.6`, `HORIZON_DEG = 5`,
`TEST_STARS = 150`, `QUADS_PER_BAND = 3000`, `BUDGET_SECONDS = 10`, match radius
`5 px + 0.015 · r` (r = distance from the principal point), band choice as in the Python.
The steps below summarise it:

1. **Rays.** Stars from the existing detector (`stars.rs`) on the frame, inside the SkyMask
   when one exists. Pixel → camera unit ray through a rectilinear model: principal point at the
   image centre, focal length in pixels = `focal_length_mm / pixel_pitch_um × 1000` from
   `exif::resolve_optics`, `k1 = 0` at first.
2. **Pattern stars.** Brightest first, within 60 % of the half-diagonal from the centre, and
   not within about 5° of the SkyMask's ground boundary (refraction).
3. **Patterns.** Four-star patterns from the brightest stars (at most about 2,000 per frame),
   code computed exactly as `star_patterns.py` so it matches the catalog tables; the A–B arc
   selects the band and must agree with the focal length within ±5 %.
4. **Candidates.** Nearest codes in the band's k-d tree → four ray/catalog pairs → rotation by
   Kabsch; mirror solutions (negative determinant) rejected.
5. **Verification.** Catalog stars down to the frame's detection depth are projected through
   the candidate camera; matches within `5 px + 0.015 · r`. Score = log-odds of the match
   count against chance for that star density and radius; the four pattern stars do not
   count. Accept at log-odds ≥ ln(10⁹) with at least 8 matches.
6. **Refit.** Matched stars refit the rotation only, as in the Python; the runtime reject is
   its `fit_px` limit (RMS 8 px). The "P95 < 2 px" of §6 is an acceptance measurement, not a
   runtime threshold. Refitting focal length and `k1` is added only if the real-data
   acceptance needs it, and then as a separate, measured change.
7. **Focal sweep.** When EXIF focal length is missing or a zoom lens may be off by more than
   5 %, focal lengths are tried in steps across a range (the step and range are the builder's
   call, sized to the ±5 % window).
8. **Budget.** Stop at the first accepted candidate or after 10 s per frame. If the reference
   frame does not solve, try the next suitable frames (the builder picks how many and which:
   most stars, least cloud).
9. **Result:** `PlateSolution { rotation (camera→ICRS), focal_px, k1, center RA/Dec, roll,
   field size, matched stars, log-odds, residual RMS and P95, catalog version }`.

v0.6.0 exposes the solver through the CLI only: `tlstack solve <frame>` and a `--plate-solve`
report in the existing run summary (human text and JSON). The GUI shows nothing new in v0.6.0
except the catalog section of Settings.

### 5.4 Propagation to all frames (v0.6.x)

- The pipeline has no sequence-wide reference frame: each output window is aligned to its own
  centre frame (`pipeline.rs`, `plan_windows`), and the astro stage works on that window's
  stacked output. So the solve runs **on each window's stacked output** (better SNR than a raw
  frame, and the same geometry the colour step uses), not on raw frames, and no chain of
  frame-to-frame transforms is used (builder-check call, 2026-12-19):
  - the first window: blind solve (§5.3); if it fails, the next windows are tried blind
    until one solves;
  - every later window: a **hinted solve** seeded with the previous window's rotation (the sky
    turns about 0.25°/min, well inside the match radius between neighbouring windows): no
    pattern search, straight to verification and refit; if it fails, a blind solve;
  - each window is verified on its own, so errors never add up over a long sequence.
  The hinted solve is part of the v0.6.0 solver API; v0.6.0's `--plate-solve` report covers
  every window. A window with no solution keeps the catalog-free colour path.
- Capture time from EXIF `DateTimeOriginal` (with `OffsetTimeOriginal` when present) moves
  catalog stars by proper motion to the capture epoch.
- The Moon and bright planets (Venus, Mars, Jupiter, Saturn) are masked before the refit,
  from a low-precision ephemeris written in Rust (accuracy of about 0.1° is enough). When
  the time zone of the capture is unknown, masking uses a wider radius that covers ±14 h of
  motion for the Moon, or is skipped for the Moon; the builder picks one and records it.

### 5.5 Photometric star colour (v0.6.x)

- A new astro option **"Star colour: Catalog-free / Photometric (Gaia)"**, default
  catalog-free. Photometric falls back to catalog-free per frame when the frame has no
  solution or too few matched stars with `BP−RP`; the report says which path each frame used.
- **White reference: a solar-type (G2V) star is white** (maintainer's choice, 2026-12-19; the
  PixInsight PCC/SPCC convention). Expected colours are black-body ratios relative to a black
  body of the Sun's temperature (about 5,770 K, `BP−RP ≈ 0.82`), so hotter stars come out
  bluish and cooler ones orange, close to today's catalog-free look.
- For each matched, unclipped star with a colour: Gaia `BP−RP` → effective temperature →
  expected `ln(R/G)` and `ln(B/G)` of a black body in the camera's linear sRGB space,
  relative to the G2V reference. The
  measured star ratios (same 5×5 background-subtracted flux as today) minus the expected ones
  give one cast estimate per star; a robust fit (median, or RANSAC when outliers dominate)
  gives the gains.
- The gains go through the same path as today: luminance-normalised, applied only to star
  light above the local background, smoothed over time by `AstroState`.
- No camera spectral response is modelled in this phase; that limit is written in the user
  guide and release notes.

### 5.6 Release packaging

- v0.6.0 notes explain the catalog component, its licence and credit, and how to install it.
- The program zip stays MIT plus the existing notices; `THIRD_PARTY_NOTICES.md` names the
  catalog as an optional, separately licensed download.

## 6. Acceptance

From roadmap §9, made specific:

- **Catalog:** a corrupt or truncated file, a wrong manifest hash and a wrong `.npy` layout
  are each rejected with a clear message; with no catalog the pipeline runs unchanged
  (bit-identical output to v0.5.3).
- **Download:** tested against a local HTTP server in tests: success, hash mismatch, dropped
  connection, cancel. None leaves a half-installed folder.
- **Real data:** blind solve of the first window of each sequence below, hinted solve of the
  rest; catalog match P95 < 2 px; median blind solve < 3 s, max 10 s (RTX 4070 workstation,
  CPU solve). EXIF checked with `tlstack info` on 2026-12-19:
  - `tests/TL01` (D5300, 24 MP);
  - `C:\Astro\2026-08-12_Denizli\z6_kartal` (Z6 II + Sigma 24–35 at 24 mm, FOV 73.6° × 52.9°,
    1,354 frames): the wide-angle case;
  - `C:\Astro\2026-08-12_Denizli\Z6_topuklu` (Z6 II, 50 mm, FOV 39.5° × 26.9°): the narrow end;
  - `C:\Astro\2026-11-08_Gonen\D6-raw` (Canon 6D, no focal length in EXIF; the maintainer says
    the lens is 35 mm, about 54° × 37°): solved twice, once with `--focal-length 35` and once
    blind with the focal sweep alone, which must find about 35 mm. The sweep is therefore
    required in v0.6.0, not optional.
  Every Nikon sequence carries an EXIF focal length (the Sigma 24–35 is a zoom, so its value
  can be a few percent off; the ±5 % arc check and the sweep cover that).
- **No false solves:** 1,000 shuffled or random star fields → 0 accepted.
- **Synthetic:** a 10-frame scene with known pointing and radial distortion → < 1.0 px RMS
  through solve plus propagation; solves within ±5 % focal error, and with the focal sweep
  beyond it.
- **Colour (v0.6.x):** stars with an artificial cast converge to the catalog colours; the
  catalog-free path stays bit-identical.
- **Notices:** licence text and "ESA, Gaia DPAC" credit present in the catalog release and
  the notices.

## 7. Left to the builder

- Module boundaries beyond `catalog.rs` and `platesolve.rs`; k-d tree crate (`kiddo`) or own
  implementation; the user data directory helper already used by the GUI state.
- Focal sweep step/range, fallback reference-frame choice, Moon handling without a time zone
  (each recorded where decided).
- `BP−RP` → temperature relation and black-body → sRGB table (cite the source used).
- Exact CLI flag names and JSON field names, following the existing CLI style.

## 8. As implemented (v0.6.0, measured 2026-12-21)

Machine: Intel Core i5-14600K, 64 GB, RTX 4070 (the solver runs on the CPU), Windows 11,
rustc 1.100.1, `--release`. Catalog: AstroMosaic R8 `dr4-g10-1` (474,790 stars, 13 MB).
Commands: `TLSTACK_STAR_CATALOG=<catalog> cargo test --release -p tlstack-core --test
plate_solve_real -- --ignored --nocapture --test-threads=1` (all `#[ignore]`; each test skips
when its data folder is absent).

### 8.1 Real-data acceptance

Windows are 5-frame stacks (stride 1) solved by the pipeline: window 0 blind, the rest hinted
from the previous window (falling back to blind). P95 is the 95th percentile of the
catalog-match residual over all matches of the accepted solution.

| Sequence | Frames used | Solved | Median P95 | Median fit | Blind (window 0) | Median hinted |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `tests/TL01` (D5300, 24 mm) | all 20 | 16/16 | 0.59 px | 0.29 px | 21 ms | 8 ms |
| `z6_kartal` (Z6 II, Sigma 24-35 at 24 mm, 73.6° × 52.9°) | 24 from index 5 | 20/20 | 0.64 px | 0.61 px | 24 ms | 18 ms |
| `Z6_topuklu` 24 mm timelapse | 24 from index 10 | 20/20 | 1.17 px | 0.53 px | 17 ms | 17 ms |
| `Z6_topuklu` 50 mm frames (single frames, blind) | 2 at 15 s | 2/2 | 1.00, 1.05 px | — | 14-17 ms | — |
| `D6-raw` (Canon 6D, no EXIF focal), `--focal-length 35` | window 0 | 1/1 | 1.33 px | 0.74 px | 28 ms | — |
| `D6-raw`, blind with the focal sweep | window 0 | 1/1 | 1.33 px | 0.74 px | 1,022 ms (691 candidates) | — |

- **Median blind solve** over the five blind cases (TL01, kartal, topuklu, 6D manual, 6D sweep):
  **28 ms** (target < 3 s); the slowest is the 6D focal sweep at 1.0 s (target max 10 s).
- **Every hinted solve** was under 1 s (max 32 ms).
- **False solves:** 1,000 random star fields (150-1,000 stars with a realistic brightness
  spread, 6048 × 4024, at 14/24/35/50 mm, blind with the focal sweep, full 10 s budget,
  `real_catalog_random_fields_never_accepted`): **0 accepted**, 3,537,247 candidates verified,
  292 s with the fields in parallel. The synthetic-catalog test (200 fields) also accepts none.
- **Plate solve off** (default): output bit-identical to v0.5.3
  (`plate_solve_off_is_bit_identical`, hashes recorded before the pipeline change).

### 8.2 Data-set notes found during acceptance

- **Z6_topuklu is two shoots.** Only its first 10 frames are 50 mm (EXIF), and they are test
  shots at 15-90 s, minutes apart, not a timelapse; the timelapse is 24 mm, 8 s, 10 s cadence,
  from frame index 10. The spec's "narrow end" is therefore tested on the two 15 s frames.
  The eight 60-90 s frames are untracked trails of 35-55 px at 50 mm: they are tried and
  reported only (7 solve, P95 1.1-12.8 px; one does not solve). The maintainer accepted this
  scope (two 15 s frames for the 50 mm end; trailed frames reported, not asserted) on
  2026-12-21.
- **z6_kartal starts with 5 setup frames** (ISO 6400, minutes apart). Solved one by one they
  all solve (P95 0.91-1.27 px) but at different pointings, up to 1.5 h in RA and 11° in Dec
  apart, so the camera was re-aimed between them. The two windows centred on SHZ_6226 and
  SHZ_6227 mix those pointings and did not solve; the one centred on SHZ_6228 did (P95 1.40
  px). The timelapse (10 s cadence, fixed pointing) starts at index 5, where the test starts.
- **Canon 6D focal length:** the sweep and the manual `--focal-length 35` solve refit to the
  same focal length to 0.0 % (5,571.3 px = 36.45 mm at the sensor table's 6.54 µm), 4.1 %
  above the nominal 35 mm. The acceptance compares the sweep with the manual solve's refit
  (within 1 %), not with the nominal 35 mm (maintainer's decision, 2026-12-21).

### 8.3 Deviations from §5.3 and the plan

1. **Lens refit (spec §5.3 step 6), added because the real data needed it.** In a blind solve
   the refit runs only after a candidate passed the acceptance test at a fixed lens; in a
   hinted solve it runs on the hint's matches before any acceptance check, and only its result
   is accepted or rejected (it needs at least 60 matches to fit `k1` and the shift; the
   "hint far off does not verify" test covers a wrong hint). The 1,000-field false-solve test
   covers the blind path only. The solver refits the lens from all matches and refines again,
   keeping the result only while the RMS over all matches improves and the candidate still
   passes the acceptance test:
   - focal length and `k1` (division model) by linear least squares; `k1` only with at least
     60 matches (with 20 matches it absorbed a focal error), `|k1| ≤ 0.5`;
   - **principal point:** a shift from the image centre is, to first order, a rotation, so it
     is fitted jointly with a small rotation by Gauss-Newton over (rotation, f, k1, sx, sy),
     with at least 60 matches and a shift of at most 5 % of the shorter side. It was the
     largest single gain (maintainer's decision, 2026-12-21): single-frame P95 TL01 1.83 →
     0.60, Z6 50 mm 1.91 → 1.00, Z6 24 mm kartal 4.88 → 0.69, Canon 6D 1.65 → 1.44 px. A
     shift of 19-45 px was fitted on every camera. A `k2` term was tried and gave nothing.
   - The reported centre RA/Dec is that of the image centre (it differs from the optical
     axis when the principal point is shifted). `PlateSolution` carries `k1` and
     `pp_shift_px`.
2. **Hinted solves start from the previous window's lens** (`SolveOptions::hint_lens`), not
   from `k1 = 0`: at 24 mm the uncorrected distortion moved corner stars by about 170 px.
3. **Focal correction per candidate** is `f / ratio` (the plan's `f · ratio` was inverted).
4. **Focal sweep** always also retries the starting focal length, and the `k = 0` step uses a
   wider arc tolerance of 0.125 (only in the sweep; the default `ARC_TOLERANCE` is unchanged).
5. **Wider centroids for solving:** `detect_for_solve` re-centroids each star in a 15 × 15
   window with a ring background, because the 5 × 5 alignment centroid truncated saturated,
   trailed stars (TL01 fit 1.74 → 0.71 px). The alignment detector is unchanged.
6. **`PlateSolution.tried`** (candidates verified) was added for diagnostics.
7. **Test changes:** synthetic extra stars take their fluxes from the field's own stars; the
   "6 % focal error without the sweep" test became "Auto solves 6 %", and a 20 % test shows
   that the sweep is needed; the hinted-speed test compares the fastest of five runs.
8. **Global Constraints thresholds are unchanged** (`ACCEPT_LOG_ODDS`, `MIN_MATCHES`,
   `CODE_TOLERANCE`, `ARC_TOLERANCE`, `ZONE`, `HORIZON_DEG`, `TEST_STARS`, `QUADS_PER_BAND`,
   `BUDGET_SECONDS`, `MATCH_PX`, `MATCH_GROWTH`, `INNER_STARS`, `MAX_FIT_PX`).
9. **CLI/GUI details:** `catalog status` prints "layout checked" (the full checksum check is
   `catalog verify`); `--catalog` never falls back to another install; a completed GUI
   download switches the catalog folder back to the default location.

### 8.4 Not verified

(The download against the real `catalog-v1` release was verified on 2026-12-21:
`tlstack catalog download --accept-data-licence` into an empty `LOCALAPPDATA`, then
`tlstack catalog verify` reported all checksums verified, 474,790 stars. The published
`LICENSE-DATA.txt` uses this program's wording, so its pinned hash changed from the
AstroMosaic file's.)

- Solving with a SkyMask on real frames: all real tests ran without a mask, and whether their
  frames contain ground was checked only for z6_kartal (none). The mask path is covered by the
  synthetic tests.
- A 50 mm timelapse: the only 50 mm data are the ten Z6_topuklu test shots (§8.2).
- False solves of hinted solves against the real catalog (§8.3.1).

## 9. Photometric star colour as implemented (2026-12-23)

Code: `star_color.rs` (expected colours, matching, fit), `astro.rs` (`StarColorMode`,
`apply_astro_with_refs`), `pipeline.rs` (`WindowStarColor`, `SolveBackoff`).

**Changes to §5.5, made because real frames needed them**

1. **A fitted line instead of the median difference.** Measured colours do not follow black-body
   colours one to one. With the 5 x 5 window the slope of `ln(R/G)` was 0.65-1.10 and that of
   `ln(B/G)` 0.46-0.82, so a median of measured minus expected would depend on the mix of stars
   in the field. The cast is read from a robust line (Theil's incomplete method) at the G2V
   point.
2. **A flux window that grows with the picture.** Lenses spread red and blue light wider than
   green. With 5 x 5 pixels at both sizes, TL01 gave a cast in `ln(R/G)` of -0.10 at full size
   and +0.04 on the 1600 px proxy. The window is now 5 x 5 at 1600 px and the same share of the
   picture at full size (19 x 19 at 6000 px). The catalog-free mode keeps its fixed 5 x 5 window
   and stays bit-identical.
3. **Stars that share light with a catalog neighbour** up to 2.5 mag fainter are left out, as are
   stars outside `BP-RP` -0.04 to 2.50, the range of the temperature table (no B stars).
4. **Failed solves are spaced out.** After a failure that took over 1 s, 1, 3, 7, 15 and then 31
   windows are skipped, unless `--plate-solve` asks for every window.

**Measured casts** (`photometric_star_color_finds_a_known_tint`, single frames)

| Frame | Stars, full size | `ln(R/G)` full / proxy | `ln(B/G)` full / proxy |
|---|---|---|---|
| TL01, D5300 24 mm | 4,105 | +0.031 / +0.039 | -0.080 / -0.083 |
| z6_kartal, Z6 II 24 mm | 2,878 | -0.064 / -0.060 | +0.068 / +0.116 |
| D6-raw, Canon 6D 35 mm | 4,357 | +0.264 / +0.300 | +0.088 / +0.096 |

A tint of 0.85 in red and 0.70 in blue was found again within 0.03 in `ln` on all three. The catalog-free output of 7 TL01 frames (5 windows) is byte-identical to the build before
this change.

**Open:** proper motion to the capture epoch, Moon and planet masking (§5.4), and the camera
response; see ROADMAP §12 item 6.
