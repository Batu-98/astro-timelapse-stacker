# RC Astro: NoiseXTerminator and BlurXTerminator (v0.7.0)

Status: approved by the user on 2026-12-23.

## Intent

Stacks of a few frames stay noisy, and wide lenses smear stars in the corners. Users who own RC Astro's NoiseXTerminator
(NXT) and BlurXTerminator (BXT) can run them inside the export instead of on hundreds of files by hand. The program calls
the `rc-astro` command line tool that the user installed and licensed. This replaces the ONNX modules of roadmap phase 7.

Asked for by the user on 2026-12-23: run right after stacking; off by default in Settings even when RC Astro is found;
include BXT; keep the system as simple and lightweight as possible.

## Approaches

- *Picked:* on each stacked frame, right after stacking. Image sequence, video, single image and queue all get the same
  clean frame, and the star tools measure on less noise. Cost: another export runs the tools again.
- On finished files, as a separate step: less work to build, but the video stays noisy, and the tools would see the
  watermark, the gamma and the raised shadows.
- On the raw frames before stacking: could dim faint stars before the stack brings them out, and a single image would
  need hundreds of runs.
- DeepSNR: made for mono cameras or drizzled colour data. GraXpert: free, but 71-78 s per frame, and it smears rock
  texture more. Neither is part of this work.

## Measured (24 MP, RTX 4070, RC Astro 2.7.0; TL01 and TL02, stacks of 5)

| | NXT (0.6, colour 0.9) | BXT (0.25) |
| :--- | :--- | :--- |
| Time per frame | 9.5 s, of which 1.3 s start-up | 21-22 s |
| Fine noise left | 41-49 % brightness, 11-16 % colour | unchanged |
| Stars | none invented; the faintest lose about 35 % of their height in open sky | area at half height 10 px to 3-5 px; corner smears become points |
| Points without a star in a 31-frame stack | 0 | 2-8 % of detections, nearly all very faint; most in the Milky Way |
| Flicker | background lower at every scale | star flux scatter 2-3 % to 3-4 % in the centre, unchanged in the corner |
| Ground | keeps 76 % of the mid-scale rock texture | bright rim along the ridge |

- 500 frames: about 1 h 20 min with NXT, about 4 h 20 min with both.
- The start-up time is small, so one process per frame is enough. The same NXT input gave the same output twice.
- BXT was measured on 3 consecutive frames only, and a single image was not tested.

## Design

### What the user sees

- **Settings ▸ RC Astro:** one switch, *Use RC Astro*, **off by default**, also when the tool is installed. While it is off,
  the program does not look for the tool or start it. When it is on, one status line shows the version and which of the two
  tools are licensed, or what is wrong. *Browse…* picks the program if it is not found.
- **Astro Settings card:** a group *RC Astro*, visible only when the switch is on:

  ```
  RC Astro
  BlurXTerminator         [ off ]
    Sharpen          ──●───────  0.25
  NoiseXTerminator        [ off ]
    Denoise          ─────●────  0.60
    Colour denoise   ────────●─  0.90
  i  Slow: about 10 s (NXT) and 20 s (BXT) per 24 MP frame on a fast GPU.
  ```

  Both tools start off. *Sharpen* goes from 0 to 0.7 and is used for stars and for fine detail; 0 only corrects star shapes.
  A tool without a licence is greyed out, with the reason. *Chroma denoise* stays as it is.
- **Preview:** *Run Preview Window* runs the tools once at full size. Moving a slider does not start them; a note says
  that the preview has to be run again.
- **Presets** store the tool settings, not the switch or the program path. If a preset wants a tool while the switch is off,
  a notice says that it is left out.
- **CLI:** `--bxt [SHARPEN]`, `--nxt [DENOISE]`, `--nxt-color <V>`, `--rc-astro <PATH>`. The flags are the consent, so the GUI
  switch does not matter here. A preset alone does not start the tools; it prints the same notice.

### Where it runs

Stack → meteor scan → plate solving → **BXT → NXT** → star tools → develop → orientation → watermark → output.

- Meteor detection, meteor layers and plate solving keep using the plain stack.
- The stack is linear at this point, which BXT needs.
- **BXT changes the sky only.** With a sky mask `a` (feathered as for stacking) its weight is `clamp(2a - 1, 0, 1)`: zero at
  the ridge, full inside the sky. Without a mask, or with *All sky*, it covers the whole frame, and the card says that a
  mask protects the ground.
- **NXT covers the whole frame**, ground included.
- Starless frames that pass through (daylight, clouds) skip BXT and still get NXT.
- Single images run the tools once, on the finished stack.

### Parts

- **`tlstack-core/src/rc_astro.rs`**, the only new module, without a new crate:
  - `find(custom)`: the chosen path, then `PATH`, then `%ProgramFiles%\RC-Astro\CLI\rc-astro.exe`.
  - `probe(exe)`: reads `rc-astro --json`. Needs `schemaVersion` 3 or newer. Keeps only the version and whether BXT and NXT
    are licensed.
  - `run(image, tool, cancel)`: writes a float FITS file, runs the tool with `--json`, reads the result back, and checks its
    size. Called once per tool.
- `StackConfig` gets `rc_astro: Option<RcAstroConfig>` (program path and tool settings), filled in like `plate_solve`.
  `None` skips the stage. The export and the preview window call the same function.
- The GUI probes in the background, like the GPU check.
- Values are already in 0..1, so the tool never rescales a frame and cannot cause flicker that way.

### Errors, cancel, files

- Before a run starts, the program and the licences of the chosen tools are checked. A problem stops the run at once with
  a message that says what to do.
- If a tool fails during a run, the run stops and names the frame and the tool's message. Frames without the tools are never
  mixed in. Finished frames stay. In the queue this counts like any other error today.
- Exit code 77 means "not licensed" and gets its own message.
- *Cancel* ends the running tool within a second.
- Temporary files (about 0.6 GB for a 24 MP frame) go into one folder in the system's temporary folder. It is removed after
  success, error and cancel.
- No console window opens on Windows.

### Privacy and licence

- The tool's JSON contains the e-mail address of the RC Astro account and the computer name. Neither is shown, logged or
  stored, and raw tool output is never written to the log.
- Nothing from RC Astro is shipped or downloaded by this program. The tool itself may fetch a model on first use.
- RC Astro asks programs to identify themselves with `--host AstroTimelapseStacker-<version>`; it is sent when the schema is 6
  or newer. It carries no user data, but RC Astro stores it next to the licence activation.
- `THIRD_PARTY_NOTICES.md` and the README say that it is a separate commercial product, not affiliated with this project.

## Not included

GraXpert, DeepSNR, StarXTerminator, an ONNX runtime, a device picker, a cache of processed frames, parallel runs, and the
other BXT and NXT parameters.

## Done when

- With the feature off, output is bit-identical to v0.6.0 and `rc-astro` is never started.
- Tests use a small fake `rc-astro` and cover: licensed and unlicensed, old schema, exit 77, an error in the middle of a run,
  cancel, wrong output size, removal of temporary files, and no e-mail address in errors or log. They need no RC Astro, so
  CI can run them.
- BXT leaves ground pixels unchanged where the mask is ground, and no bright rim shows along the ridge of TL01 at 100 %.
- A real run on TL02 with both tools: sequence, video, preview and one single image. Time per frame is recorded.
- The user looks at BXT flicker in a short video before the release.
- README, changelog, manual checklist and roadmap phase 7 are updated.

## Calls made while writing, open to correction

- One *Sharpen* slider instead of BXT's separate star and detail sliders.
- BXT is skipped on starless frames.
- The card group is hidden while the switch is off.
- A tool failure stops the run instead of falling back to the plain frame.
