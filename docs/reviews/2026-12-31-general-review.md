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
- **Why:** the guard exists only in the GUI, in `may_write` ([runs.rs](../../crates/tlstack-gui/src/actions/runs.rs#L381)). That the command line replaces older *output* files is documented; replacing *source* files breaks the rule "Zero Source File Mutation" ([ROADMAP_PLAN.md §14](../../ROADMAP_PLAN.md#14-engineering-rules-and-quality-gates)).
- **Suggestion:** move the source file check into `tlstack-core`, so that the GUI and the command line both use it.

### 2. One unreadable frame stops the run, and the whole queue (medium)

- **Reproduced:** with frame 7 of 9 cut off, 4 of 7 output frames were written and the run ended with an error that names the file.
- **Read:** in the GUI queue the same error also drops all jobs after it ([runs.rs](../../crates/tlstack-gui/src/actions/runs.rs#L870)). Only jobs that lack memory or disk space are skipped.
- **Suggestion:** let the queue report the failed job and go on with the next one. Stopping a single run at once is a fair choice; leaving out unreadable frames could be an option.

### 3. Output in the input folder becomes input of the next run (medium)

- **Reproduced:** with the same input and output folder and the default prefix, the first run read 9 frames and the second one 16, because `stacked_*.tif` counted as photos.
- **Suggestion:** warn when both folders are the same. The check for finding 1 can cover this too.

### 4. A stalled download cannot be cancelled (medium)

- **Read:** only the connection has a time limit ([catalog_download.rs](../../crates/tlstack-core/src/catalog_download.rs#L172)). *Cancel* is checked between two reads, so when the server stops sending, the read waits and *Cancel* has no effect. The star catalog and FFmpeg downloads share this code.
- **Suggestion:** give the download a time limit that also ends a waiting read.

### 5. CI covers Windows only (medium)

- **Read:** the code has branches for Linux and macOS, but [ci.yml](../../.github/workflows/ci.yml#L21) builds and tests on `windows-latest` only.
- **Suggestion:** add at least a build and the core tests on Linux and macOS.

### 6. Manual checks for Crop, Stretch and Dehaze are open (medium)

- **Read:** all three are under *Unreleased* in the changelog, and their entries in the [manual checklist](../manual-test-checklist.md) are not ticked.
- **Suggestion:** finish them before the release is tagged.

### 7. Very long functions (low)

`process_sequence_with_masters` has 965 lines ([pipeline.rs](../../crates/tlstack-core/src/pipeline.rs#L920)) and `run` has 958 ([main.rs](../../crates/tlstack-cli/src/main.rs#L970)). Splitting them by stage and by command would make changes safer.

### 8. A cancelled run can leave a short video under its normal name (low)

**Read:** when a run is cancelled, the video writer closes its input and waits for FFmpeg ([io.rs](../../crates/tlstack-core/src/io.rs#L1485)), which can then finish a playable but incomplete file. Write to a temporary name and rename it at the end.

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

## Suggested Order

1. Findings 1 and 3 together, with one folder and file check in `tlstack-core`.
2. The queue part of finding 2, then finding 4.
3. Finding 6 before the next release, and finding 5 after it.
