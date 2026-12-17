# Hardening Plan (v0.5.0 → before Phase 6)

Phases 0–5 are done. This is a short round to close the gaps on the verification side
before Phase 6 (catalogue + plate solving) starts. The status column is updated as each
step finishes.

| # | Step | Depends on | Status |
| :-: | :--- | :--- | :--- |
| 1 | CI workflow | — | Done; green in PR #14 (about 14–16 min per run) |
| 2 | Licence hygiene (`THIRD_PARTY_NOTICES`, Gaia check) | — | Done |
| 3 | Manual GUI session | Maintainer + a real sequence | Waiting |
| 4 | Real data (`tests/TL01`, Lightroom `.xmp`) | Maintainer's files | Done (2026-12-17) |
| 5 | Parallelise the astro stage on CPU (optional) | Step 4 | Done (2026-12-17); not committed yet |
| 6 | Split `actions.rs` | — | Done |

## 1. CI

`.github/workflows/ci.yml`, on `windows-latest`, for every PR and every push to `main`:

- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo clippy -p tlstack-core --no-default-features --all-targets --locked -- -D warnings`
- `cargo test --release --workspace --locked`
- `cargo build --release --workspace --locked`
- `python tools/third_party_notices.py --check`

### What runs in CI and what does not

| Group | In CI | Why |
| :--- | :--- | :--- |
| Clippy (both forms) and the release build | Yes | Fast, deterministic |
| Unit, integration and GUI tests | Yes | Synthetic data, no display needed |
| Real NEF tests on `tests/TL01` (3 tests) | No | ~596 MB of data is not in the repository; `#[ignore]` |
| Interactive-speed budgets (e.g. slider < 40 ms) | Measured, not enforced | Timing is uneven on shared runners; with `CI` set the times are only printed |
| GPU parity tests | Skipped | The runner has no real GPU; its software adapter is rejected, so the tests return early |
| TL01 speed comparison, manual GUI session | No | Depend on hardware and a person; done locally at the end of a phase |

CI answers "did the code break". "Is it right and fast on real data" stays with the
local end-of-phase check.

The Rust version is pinned in the workflow (1.100.1). A new stable release can bring new
clippy lints, so the version is raised deliberately, together with any lint fixes.

**GPU tests on the runner (CI run 2, 2026-12-17):** skipped. The hosted Windows runner
only offers the software adapter "Microsoft Basic Render Driver", which the probe
rejects, so every GPU parity test returns early and passes without comparing anything.
CI therefore proves the CPU path and the forced-fallback path only. GPU parity must be
run on a machine with a real GPU before each release (on the development machine the
tests run on an NVIDIA RTX A3000 through Vulkan). The step "GPU adapter used by the
tests" prints this in every run.

**Done when:** every PR against `main` shows a green or red check.

## 2. Licence hygiene

- `THIRD_PARTY_NOTICES.md` is generated from `Cargo.lock` by
  `tools/third_party_notices.py`; CI checks that it is current. Re-run the script when
  dependencies change.
- Summary of the 477 crates: all under permissive licences (MIT, Apache-2.0, BSD, Zlib,
  Unicode-3.0 and similar), with one exception, `rawler` (LGPL-2.1). Approach to its
  relinking condition: the whole application source is public and rebuilds with
  `cargo build`. **To do:** binary release packages must include the LGPL-2.1 text and
  `THIRD_PARTY_NOTICES.md` (there is no release packaging step yet).
- **Gaia data licence checked (2026-12-17, ESA pages):** CC BY-NC 3.0 IGO, credit line
  "ESA, Gaia DPAC". ESA's terms require asking `data.licences@esa.int` for authorisation
  before any use that directly or indirectly generates a financial gain.
  - Sources: <https://www.cosmos.esa.int/web/gaia-users/license>,
    <https://www.cosmos.esa.int/web/esdc/terms-and-conditions>
  - **Decision (2026-12-17):** the project has no commercial goal; it stays open source
    and free. The catalogue can therefore be distributed as a separate data component
    without a separate authorisation from ESA.
  - **The one thing to watch:** the code is MIT, so others may use it commercially; the
    catalogue may not be used that way. The two are kept apart: the catalogue lives in
    its own folder with its own licence text and credit, and `THIRD_PARTY_NOTICES` and
    the release notes state that it is not covered by the MIT licence. This is not
    legal advice.

## 3. Manual GUI session

With a real sequence, following a written checklist ([manual-test-checklist.md](manual-test-checklist.md), reused at the end of every phase):

- The four mask types; radial handles; brush, eraser, undo / redo
- Mask position on a rotated and a mirrored frame
- Sidecar save / load; layers cleared when another folder is opened
- Star shape correction: effect in the full-size export
- Compute mode (CPU / GPU / Auto) and the warning when no GPU is available
- Video export options (resolution, aspect ratio, crop)

Bugs found go into a separate fix PR.

**Done when:** the checklist is ticked from top to bottom, with no open bug left or each
one filed as an issue.

## 4. Real data

- Put `tests/TL01` (24 MP D5300 NEF, ~596 MB) on the development machine: re-run the 3
  `#[ignore]` tests and the Phase 5 speed table.
- A few `.xmp` files exported by Lightroom: the import check still open from Phase 3.

**Result (2026-12-17, RTX 4070 / Vulkan):** the 3 `#[ignore]` NEF tests pass (D5300, 24 mm, ISO 3200, 10 s; smoke 3.02 s, W=5 benchmark 4.28 s, peak RAM 1756 MB). Automated pre-flight (both clippy forms, full test suite, notices check, GPU adapter report) is clean. `tlstack stack -i tests/TL01 -n 5 --horizon 0.8 --profile max`, 20 frames → 16 outputs, **no develop sidecar and no mask layers**, so it is not the same workload as the Phase 5 table:

| | CPU | GPU |
| :--- | :-: | :-: |
| End-to-end | 20.42 s | 15.46 s |
| `stack` stage | 9.22 s | 5.16 s |
| Peak RAM | 1080 MB | 1583 MB |

**Lightroom `.xmp` import (2026-12-17):** 58 real sidecars (Nikon Z6_2 NEFs, folder `Z6_topuklu`); 6 frame+`.xmp` pairs were copied to a scratch folder and run with `--import-xmp --save-sidecar`. It read 6 sidecars, 0 keyframes (the 6 were identical), and the run finished. `Exposure2012 +0.95` became `exposure=0.95`; `Temperature 4350` / `Tint +7` became `temperature=-32.04` / `tint=4.67` (the tool itself reports white balance as approximate); the 16-point tone curve was imported as the RGB curve. The 58 source `.xmp` files were unchanged afterwards (content hash and mtimes identical). Not covered: keyframes from differing sidecars, and a visual comparison against Lightroom.

No regression is visible, but a like-for-like comparison against the Phase 5 table needs the original develop + 2 mask sidecar. The older note about an RTX A3000 in §1 does not match this machine (RTX 4070).

## 5. Parallelise the astro stage on CPU (optional)

In the Phase 5 measurement, with the astro tools on, about 45 % of the time is spent in
this stage, on the CPU.

- Profile first: find which tool takes the time, and parallelise only the most expensive.
- The output must stay bit-identical ([ROADMAP_PLAN.md §14](../ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates)).
- Cannot be measured meaningfully without TL01; depends on step 4.

**Result (2026-12-17, TL01 frame, 6000×4000, all five tools on, CPU):** profiling found
two tools that ran on one thread and dominated the stage: star colour gain (~0.5 s per
frame, ~12,900 star discs) and star shape correction (~0.45 s). Detection, measuring and
chroma denoise were already cheap or parallel.

- **Colour gain** (`astro.rs`): the frame is cut into bands of 64 rows; each band visits
  its own stars in the original order and writes only its own rows, so every pixel sees
  the same stars in the same order as before.
- **Shape correction** (`star_shape.rs`): stars are taken in batches of 256, measured in
  parallel, then written in order. A star whose measured area touches a correction
  written earlier in the same batch is measured again on the updated image.
- Per frame: colour gain 0.49 → 0.07 s, shape 0.45 → 0.11 s, all tools 1.25 → 0.52 s.
- **Bit-identical:** 18 combinations (3 frames × 3 settings × with / without sky mask,
  including a low threshold that corrects many stars) and the 16 TIFF outputs of a full
  `tlstack stack` run with every astro tool on have the same hashes before and after.
- The old and new full runs were timed on a busy machine (every stage was slower in the
  old run), so the end-to-end figure (astro 61 s → 11 s) is only indicative; the
  per-frame numbers above were measured back to back.


## 6. Split `actions.rs`

Done. The ~2,850-line file was split into the `actions/` folder with no behaviour change:

| File | Contents | Lines |
| :--- | :--- | :-: |
| `mod.rs` | Settings, presets, dialogs, toasts, session, frame navigation | ~490 |
| `runs.rs` | Folder loading, calibration masters, preview and batch runs, queue | ~680 |
| `preview.rs` | Proxies, the astro / develop / mask stages, textures | ~520 |
| `sidecar.rs` | Keyframes, the sidecar file, XMP import | ~200 |
| `tests.rs` | Tests of this module | ~985 |

The only code change is visibility: private functions called across the new modules
became `pub(super)`.

## Order

1 → 2 → 3 → 4 → 5 → 6. The first two wait for nobody; 3 and 4 depend on the maintainer's
time and files.
