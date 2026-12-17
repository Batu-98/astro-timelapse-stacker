# Hardening Plan (v0.5.0 → before Phase 6)

Phases 0–5 are done. This is a short round to close the gaps on the verification side
before Phase 6 (catalogue + plate solving) starts. The status column is updated as each
step finishes.

| # | Step | Depends on | Status |
| :-: | :--- | :--- | :--- |
| 1 | CI workflow | — | Done; green in PR #14 (about 14–16 min per run) |
| 2 | Licence hygiene (`THIRD_PARTY_NOTICES`, Gaia check) | — | Done |
| 3 | Manual GUI session | Maintainer + a real sequence | Waiting |
| 4 | Real data (`tests/TL01`, Lightroom `.xmp`) | Maintainer's files | Waiting |
| 5 | Parallelise the astro stage on CPU (optional) | Step 4 | Waiting |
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

## 5. Parallelise the astro stage on CPU (optional)

In the Phase 5 measurement, with the astro tools on, about 45 % of the time is spent in
this stage, on the CPU.

- Profile first: find which tool takes the time, and parallelise only the most expensive.
- The output must stay bit-identical ([ROADMAP_PLAN.md §14](../ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates)).
- Cannot be measured meaningfully without TL01; depends on step 4.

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
