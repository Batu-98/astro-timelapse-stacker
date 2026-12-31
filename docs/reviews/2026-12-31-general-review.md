# General Review: v0.7.1 and Unreleased Changes

**Date:** 2026-12-31 | **Reviewed commit:** `01aaa9e` (`main`) | **Reviewer:** Claude Code

**Verdict:** the project is in good shape and the code quality is high. One problem should be fixed before the next release: in one specific case the command line silently writes over the source photos.

Each finding says how it is known: **reproduced** (run on synthetic data) or **read** (from the code, not run).

## Checks

Run on Windows 11 with Rust 1.100.1.

| Check | Result |
| :--- | :--- |
| `cargo clippy`, default features and core without GPU | No warnings |
| `cargo test --release --workspace --locked` | 598 passed, 0 failed, 23 ignored |
| GPU parity tests | Ran on a real hardware adapter |
| `python tools/third_party_notices.py --check` | Up to date |

## Findings

| # | Severity | Finding | Known by |
| :-: | :--- | :--- | :--- |
| 1 | High | The command line can write over the source photos | Reproduced |
| 2 | Medium | One unreadable frame stops the run, and the whole queue | Reproduced (run), read (queue) |
| 3 | Medium | Output in the input folder becomes input of the next run | Reproduced |
| 4 | Medium | A stalled download cannot be cancelled | Read |
| 5 | Medium | CI covers Windows only | Read |
| 6 | Medium | Manual checks for Crop, Stretch and Dehaze are open | Read |
| 7 | Low | Very long functions | Measured |
| 8 | Low | A cancelled run can leave a short video under its normal name | Read |
| 9 | Low | No `rust-version` in `Cargo.toml` | Read |
| 10 | Low | Stale documents | Read |

### 1. The command line can write over the source photos (high)

- **Reproduced:** nine frames named `IMG_00001.tif` to `IMG_00009.tif`, run with the same folder as `--input` and `--output`, `--window 3` and `--prefix IMG_`. Seven of the nine source files were replaced. The program gave no warning and ended with exit code 0.
- **When:** an input file has the same folder, name and extension as an output file. This needs TIFF, PNG, JPEG or FITS input; camera RAW files are not affected.
- **Why:** the guard exists only in the GUI, in `may_write` ([runs.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-gui/src/actions/runs.rs#L381)). That the command line replaces older *output* files is documented; replacing *source* files breaks the rule "Zero Source File Mutation" ([ROADMAP_PLAN.md §14](../../ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates)).
- **Suggestion:** move the source file check into `tlstack-core`, so that the GUI and the command line both use it.

### 2. One unreadable frame stops the run, and the whole queue (medium)

- **Reproduced:** with frame 7 of 9 cut off, 4 of 7 output frames were written and the run ended with an error that names the file.
- **Read:** in the GUI queue the same error also drops all jobs after it ([runs.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-gui/src/actions/runs.rs#L870)). Only jobs that lack memory or disk space are skipped.
- **Suggestion:** let the queue report the failed job and go on with the next one. Stopping a single run at once is a fair choice; leaving out unreadable frames could be an option.

### 3. Output in the input folder becomes input of the next run (medium)

- **Reproduced:** with the same input and output folder and the default prefix, the first run read 9 frames and the second one 16, because `stacked_*.tif` counted as photos.
- **Suggestion:** warn when both folders are the same. The check for finding 1 can cover this too.

### 4. A stalled download cannot be cancelled (medium)

- **Read:** only the connection has a time limit ([catalog_download.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-core/src/catalog_download.rs#L172)). *Cancel* is checked between two reads, so when the server stops sending, the read waits and *Cancel* has no effect. The star catalog and FFmpeg downloads share this code.
- **Suggestion:** give the download a time limit that also ends a waiting read.

### 5. CI covers Windows only (medium)

- **Read:** the code has branches for Linux and macOS, but [ci.yml](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/.github/workflows/ci.yml#L21) builds and tests on `windows-latest` only.
- **Suggestion:** add at least a build and the core tests on Linux and macOS.

### 6. Manual checks for Crop, Stretch and Dehaze are open (medium)

- **Read:** all three are under *Unreleased* in the changelog, and their entries in the [manual checklist](../manual-test-checklist.md) are not ticked.
- **Suggestion:** finish them before the release is tagged.

### 7. Very long functions (low)

`process_sequence_with_masters` has 965 lines ([pipeline.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-core/src/pipeline.rs#L920)) and `run` has 958 ([main.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-cli/src/main.rs#L970)). Splitting them by stage and by command would make changes safer.

### 8. A cancelled run can leave a short video under its normal name (low)

**Read:** when a run is cancelled, the video writer closes its input and waits for FFmpeg ([io.rs](https://github.com/Batu-98/astro-timelapse-stacker/blob/01aaa9e/crates/tlstack-core/src/io.rs#L1485)), which can then finish a playable but incomplete file. Write to a temporary name and rename it at the end.

### 9. No `rust-version` in `Cargo.toml` (low)

The code uses recent standard library functions such as `as_chunks`. With an older toolchain the build fails with errors that do not name the cause.

### 10. Stale documents (low)

- [docs/README.md](../README.md) says that the changelog ends at `v0.5.0`.
- [hardening-plan.md](../hardening-plan.md) still says "not committed yet" for step 5.

## Strengths

- Downloads are checked against fixed SHA-256 values, and an old install stays until the new one is complete.
- FITS sizes are checked against the file before memory is allocated.
- Panics in the stack and queue workers of the GUI are caught and reported.
- There are only three `unsafe` lines and no open TODO comments.

## Scope and Limits

- **Read closely:** the main pipeline loop, the stacking core, downloads and installation, external programs, and the FITS reader.
- **Not read in detail:** GPU, alignment, plate solving, meteor and star correction code, and most GUI panels.
- **Not judged:** image quality, because most of the ignored tests need real photos or the star catalog; known vulnerabilities in dependencies, because `cargo audit` was not available; and the running GUI, which was not opened.

## Improvement Suggestions

These are ideas, not defects. Nothing here has been built or tried.

### Reliability of long runs

- **Leave out unreadable frames (option):** skip the frame and name it in the summary, instead of stopping a run of 500 frames (finding 2).
- **Resume an interrupted run:** a stopped run starts from the first frame again. The hard part is the state that passes from frame to frame, such as star correction and the smoothing of star colours.
- **Check the disk before a timelapse run:** free disk space is checked only for single images. 500 frames of 24 MP as uncompressed 16-bit TIFF need about 72 GB.

### Reaching users

- **Link the ready-made Windows package in the README:** every release has a Windows zip, but the README only explains how to build from source.
- **Build the packages in CI:** the only workflow is `ci.yml`, which makes no packages. A release workflow could build the zip and its checksums from a tag, with the LGPL-2.1 text that `THIRD_PARTY_NOTICES.md` asks for.
- **Linux and macOS packages:** only after both systems are tested in CI (finding 5).
- **Show results in the README:** it has pictures of the program but none of its output. A short clip or a before / after picture would explain the project faster.

### Easier development

- **Split the two longest functions** (finding 7), best before work on resuming runs starts.
- **A small set of real test photos:** most ignored tests need local photos or the star catalog. A few small RAW frames with a free licence would let some of them run in CI.
- **`cargo audit` in CI:** the lock file has 506 packages, so known vulnerabilities should be watched automatically.

### New features

- **Stretch for sunset and sunrise:** the most valuable candidate, because Holy Grail users need it. It is already an open question in [ROADMAP_PLAN.md §12](../../ROADMAP_PLAN.md#12-open-questions-to-be-decided-later), item 8.
- **Moving crop:** a slow pan or zoom between a first and a last crop, on top of the present crop and keyframes.
- **Colour correction per camera:** would make the Gaia star colours more exact, but needs measurements for each camera.
- **Better left for later:** the H-alpha boost, which can conflict with the "never fabricate data" principle, and writing `.xmp` files, until users ask for it.

## Suggested Order

1. Findings 1 and 3 together, with one folder and file check in `tlstack-core`.
2. The queue part of finding 2, then finding 4.
3. The README link to the Windows package.
4. Finding 6, then the next release.
5. Finding 5 and a release workflow.
6. Splitting the long functions, then Stretch for sunset and sunrise.
