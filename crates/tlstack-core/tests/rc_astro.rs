//! RC Astro tests that need no RC Astro: started with `TL_FAKE_RC` set, this test program plays
//! the part of the `rc-astro` tool. That is why it has its own `main` (`harness = false`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tlstack_core::fits::{read_fits, write_fits};
use tlstack_core::*;

const MODE: &str = "TL_FAKE_RC";
/// File that gets one line per call of the fake tool.
const LOG: &str = "TL_FAKE_RC_LOG";
const SECRET: &str = "someone@example.com on user@COMPUTER";
/// Name of this computer in the tests.
const HOST: &str = "TestBox-7";

// ---------------------------------------------------------------- the fake tool

fn fake_tool(mode: &str) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let log = std::env::var_os(LOG).map(PathBuf::from).expect("log path");
    let before = std::fs::read_to_string(&log).unwrap_or_default();
    std::fs::write(&log, format!("{before}{}\n", args.join(" "))).unwrap();
    if args == ["--json"] {
        let schema = match mode {
            "old" => 2,
            "schema5" => 5,
            _ => 6,
        };
        let nxt = mode != "no-nxt";
        println!(
            r#"{{"schemaVersion":{schema},"cliVersion":"2.7.0","account":"{SECRET}","products":[
            {{"key":"bxt","license":{{"valid":true,"message":"{SECRET}"}}}},
            {{"key":"nxt","license":{{"valid":{nxt},"message":"{SECRET}"}}}}]}}"#
        );
        return 0;
    }
    let (tool, input, output) = (&args[0], Path::new(&args[1]), Path::new(&args[3]));
    println!(r#"{{"event":"info","topic":"license","message":"{SECRET}"}}"#);
    let earlier_runs = before.lines().filter(|l| *l != "--json").count();
    let fail = || {
        println!(r#"{{"event":"error","message":"GPU lost for {SECRET} today"}}"#);
        1
    };
    match mode {
        "error" => return fail(),
        "error-host" => {
            println!(r#"{{"event":"error","message":"No seat for {} (\\\\{HOST}\\me) left"}}"#, HOST.to_uppercase());
            return 1;
        }
        "error-later" if earlier_runs >= 1 => return fail(),
        "silent-error" => return 5,
        "unlicensed" => return 77,
        "no-output" => return 0,
        "garbage" => {
            std::fs::write(output, b"not a picture").unwrap();
            return 0;
        }
        "hang" => std::thread::sleep(Duration::from_secs(30)),
        // More than a pipe holds.
        "chatty" => (0..20_000).for_each(|i| println!(r#"{{"event":"progress","done":{i}}}"#)),
        _ => {}
    }
    let img = read_fits(input).unwrap();
    let px = img.data.len() / img.planes as usize;
    let mut out = LinearImage::new_zeroed(img.width, img.height);
    for i in 0..px {
        for c in 0..3 {
            let v = img.data[i + if img.planes == 3 { c * px } else { 0 }];
            let v = if tool == "bxt" { v + 0.25 } else { v * 0.5 };
            out.data[i * 3 + c] = (v * 65535.0).round().clamp(0.0, 65535.0) as u16;
        }
    }
    if mode == "size" {
        out = LinearImage::new_zeroed(img.width + 1, img.height);
    }
    write_fits(output, &out, 1.0, &[]).unwrap();
    if mode == "bright-star" {
        // First value of the data, right after the single header block: far above white.
        let mut bytes = std::fs::read(output).unwrap();
        bytes[2880..2884].copy_from_slice(&5.0f32.to_be_bytes());
        std::fs::write(output, bytes).unwrap();
    }
    0
}

// ---------------------------------------------------------------- helpers

/// A folder for one case; also the temporary folder of the code under test.
struct Case {
    dir: PathBuf,
    exe: PathBuf,
}

impl Case {
    fn new(name: &str, mode: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tlstack_rctest_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var(MODE, mode);
        std::env::set_var(LOG, dir.join("calls.txt"));
        std::env::set_var("COMPUTERNAME", HOST);
        Self {
            dir,
            exe: std::env::current_exe().unwrap(),
        }
    }

    fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("calls.txt")).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    /// Calls that worked on a picture.
    fn runs(&self) -> usize {
        self.calls().iter().filter(|c| *c != "--json").count()
    }

    fn open(&self, settings: RcAstroSettings) -> Result<RcAstro> {
        RcAstro::open(&self.exe, settings)
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_folders() -> usize {
    let prefix = format!("tlstack_rc_{}_", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .count()
}

fn nxt() -> RcAstroSettings {
    RcAstroSettings {
        nxt_enabled: true,
        ..Default::default()
    }
}

fn bxt() -> RcAstroSettings {
    RcAstroSettings {
        bxt_enabled: true,
        ..Default::default()
    }
}

fn picture() -> LinearImage {
    let mut img = LinearImage::new_zeroed(6, 4);
    for (i, v) in img.data.iter_mut().enumerate() {
        *v = 1000 + 100 * i as u16;
    }
    img
}

fn message<T: std::fmt::Debug>(r: Result<T>) -> String {
    let text = r.expect_err("must fail").to_string();
    for part in ["@", "example", "COMPUTER", HOST, "TESTBOX"] {
        assert!(!text.contains(part), "leaks private data: {text}");
    }
    text
}

/// Three small PNG frames of a noisy sky.
fn frames(dir: &Path) -> Vec<PathBuf> {
    let dir = dir.join("frames");
    std::fs::create_dir_all(&dir).unwrap();
    (0..3u32)
        .map(|n| {
            let mut img = LinearImage::new_zeroed(64, 48);
            for (i, v) in img.data.iter_mut().enumerate() {
                *v = 8000 + ((i as u32 * 7919 + n * 104_729) % 3000) as u16;
            }
            let path = dir.join(format!("f{n}.png"));
            save_image(&img, &path, OutputFormat::Png16, OutputGamma::Linear, 0.0).unwrap();
            path
        })
        .collect()
}

fn run_config(case: &Case, settings: RcAstroSettings) -> StackConfig {
    let mut cfg = StackConfig {
        window_size: 1,
        output_gamma: OutputGamma::Linear,
        input_color: InputColorSpace::Linear,
        rc_astro: settings,
        rc_astro_exe: Some(case.exe.clone()),
        ..Default::default()
    };
    // Exposure compensation and daylight handling are not the subject here.
    cfg.hot_pixel_sigma = None;
    cfg.passthrough.enabled = false;
    cfg
}

fn export(case: &Case, out: &str, cfg: &StackConfig) -> Result<Vec<Vec<u8>>> {
    let frames = frames(&case.dir);
    let report = process_sequence(&frames, &case.dir.join(out), None, &[], &[], cfg, None, |_| {})?;
    Ok(report.output_paths.iter().map(|p| std::fs::read(p).unwrap()).collect())
}

// ---------------------------------------------------------------- cases

fn probe_reads_version_and_licences() {
    let c = Case::new("probe", "no-nxt");
    let info = probe_rc_astro(&c.exe).unwrap();
    assert_eq!((info.version.as_str(), info.schema, info.bxt, info.nxt), ("2.7.0", 6, true, false));
}

fn unusable_programs_are_refused() {
    let c = Case::new("refused", "old");
    assert!(message(c.open(nxt())).contains("too old"));
    assert!(message(RcAstro::open(&c.dir.join("missing.exe"), nxt())).contains("cannot start"));
    let c = Case::new("licence", "no-nxt");
    assert!(message(c.open(nxt())).contains("NoiseXTerminator is not licensed"));
    assert!(c.open(bxt()).is_ok(), "a tool that is off needs no licence");
}

fn finds_the_chosen_program_first() {
    let c = Case::new("find", "ok");
    assert_eq!(find_rc_astro(Some(&c.exe)).as_ref(), Some(&c.exe));
    assert_ne!(find_rc_astro(Some(&c.dir.join("gone.exe"))), Some(c.dir.join("gone.exe")));
}

fn tools_get_the_right_arguments() {
    let c = Case::new("args", "ok");
    let all = RcAstroSettings {
        bxt_enabled: true,
        bxt_sharpen: 9.0,
        nxt_enabled: true,
        nxt_denoise: 0.6,
        nxt_color: f32::NAN,
    };
    c.open(all).unwrap().apply(&mut picture(), None, false, None).unwrap();
    let calls = c.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    let host = concat!("--json --overwrite --host AstroTimelapseStacker-", env!("CARGO_PKG_VERSION"));
    assert!(calls[1].starts_with("bxt "), "BXT comes first");
    assert!(calls[1].ends_with(&format!("--ss 0.700 --sn 0.700 {host}")), "{}", calls[1]);
    assert!(calls[2].starts_with("nxt "));
    assert!(calls[2].ends_with(&format!("--di 0.600 --dc 0.000 {host}")), "{}", calls[2]);

    let c = Case::new("args5", "schema5");
    c.open(nxt()).unwrap().apply(&mut picture(), None, false, None).unwrap();
    assert!(c.calls()[1].ends_with("--json --overwrite"), "an older tool does not know --host");
}

fn nxt_changes_every_pixel() {
    for mode in ["ok", "chatty"] {
        let c = Case::new("nxt", mode);
        let (before, mut img) = (picture(), picture());
        let ground = SkyMask {
            width: 6,
            height: 4,
            alpha: vec![0.0; 24],
        };
        c.open(nxt()).unwrap().apply(&mut img, Some(&ground), true, None).unwrap();
        for (a, b) in img.data.iter().zip(&before.data) {
            assert!((*a as i32 - *b as i32 / 2).abs() <= 1, "{a} from {b}");
        }
    }
}

fn mono_pictures_keep_three_channels() {
    let c = Case::new("mono", "ok");
    let mut img = LinearImage::new_zeroed(6, 4);
    img.data.fill(2000);
    c.open(nxt()).unwrap().apply(&mut img, None, false, None).unwrap();
    assert_eq!(img.data, vec![1000; 6 * 4 * 3]);
}

fn an_overshooting_star_does_not_darken_the_picture() {
    let c = Case::new("bright", "bright-star");
    let mut img = picture();
    c.open(nxt()).unwrap().apply(&mut img, None, false, None).unwrap();
    assert_eq!(img.data.iter().filter(|v| **v == 65535).count(), 1);
    assert!(img.data.iter().all(|v| *v >= 499));
}

fn bxt_changes_the_sky_only() {
    let c = Case::new("bxt", "ok");
    let (before, mut img) = (picture(), picture());
    let mut alpha = vec![1.0; 24];
    alpha[0] = 0.0;
    alpha[1] = 0.5;
    alpha[2] = 0.75;
    let mask = SkyMask {
        width: 6,
        height: 4,
        alpha,
    };
    let rc = c.open(bxt()).unwrap();
    rc.apply(&mut img, Some(&mask), false, None).unwrap();
    let step = |i: usize| img.data[i * 3] as i32 - before.data[i * 3] as i32;
    assert_eq!((step(0), step(1)), (0, 0), "ground and the middle of the edge stay as they are");
    assert!((step(2) - 8192).abs() <= 2 && (step(3) - 16384).abs() <= 2);

    let mut img = picture();
    rc.apply(&mut img, None, true, None).unwrap();
    assert_eq!(img.data, before.data, "starless pictures are left alone");
    assert_eq!(c.runs(), 1);
}

fn failures_have_a_clear_message() {
    for (mode, text) in [
        ("error", "NoiseXTerminator failed: GPU lost for on today"),
        ("error-host", "NoiseXTerminator failed: No seat for this computer this computer left"),
        ("silent-error", "NoiseXTerminator failed: exit code 5"),
        ("unlicensed", "NoiseXTerminator is not licensed"),
        ("no-output", "wrote no picture"),
        ("garbage", "NoiseXTerminator"),
        ("size", "another size"),
    ] {
        let c = Case::new("fail", mode);
        let res = c.open(nxt()).unwrap().apply(&mut picture(), None, false, None);
        let got = message(res);
        assert!(got.contains(text), "{mode}: {got}");
        assert_eq!(temp_folders(), 0, "{mode}");
    }
}

fn cancel_stops_a_hanging_tool() {
    let c = Case::new("cancel", "hang");
    let rc = c.open(nxt()).unwrap();
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            // Only once the tool really runs.
            while c.runs() == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        let res = rc.apply(&mut picture(), None, false, Some(&cancel));
        assert!(matches!(res, Err(TlError::Cancelled)), "{res:?}");
    });
    let t = Instant::now();
    let res = rc.apply(&mut picture(), None, false, Some(&cancel));
    assert!(matches!(res, Err(TlError::Cancelled)));
    assert!(t.elapsed() < Duration::from_secs(1));
    assert_eq!(c.runs(), 1, "a cancelled run starts nothing");
    assert_eq!(temp_folders(), 0);
}

fn paths_with_spaces_and_other_letters_work() {
    let c = Case::new("path", "ok");
    let dir = c.dir.join("Araç kutusu ş");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(format!("rc-astro{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(&c.exe, &exe).unwrap();
    let mut img = picture();
    RcAstro::open(&exe, nxt()).unwrap().apply(&mut img, None, false, None).unwrap();
    assert_ne!(img.data, picture().data);
}

fn export_runs_the_tools_only_when_asked() {
    let c = Case::new("export", "ok");
    let plain = export(&c, "plain", &run_config(&c, RcAstroSettings::default())).unwrap();
    let mut no_exe = run_config(&c, nxt());
    no_exe.rc_astro_exe = None;
    assert_eq!(export(&c, "no_exe", &no_exe).unwrap(), plain, "without a program nothing changes");
    assert!(c.calls().is_empty(), "and the tool is never started: {:?}", c.calls());

    let cleaned = export(&c, "cleaned", &run_config(&c, nxt())).unwrap();
    assert_eq!(cleaned.len(), 3);
    assert!(cleaned.iter().zip(&plain).all(|(a, b)| a != b));
    assert_eq!(c.calls().len(), 4, "one check, then one call per frame");
}

fn export_stops_at_the_first_failure() {
    let c = Case::new("later", "error-later");
    let got = message(export(&c, "out", &run_config(&c, nxt())));
    assert!(got.contains("f1.png") && got.contains("GPU lost"), "{got}");
    assert_eq!(c.runs(), 2);
    assert_eq!(std::fs::read_dir(c.dir.join("out")).unwrap().count(), 1, "finished frames stay");

    let c = Case::new("early", "no-nxt");
    message(export(&c, "out", &run_config(&c, nxt())));
    assert!(!c.dir.join("out").exists(), "a missing licence is noticed before anything is done");
}

fn preview_and_single_image_use_the_tools() {
    let c = Case::new("preview", "ok");
    let list = frames(&c.dir);
    let show = |cfg: &StackConfig| {
        preview_single_window(&list, 1, None, &[], &[], cfg).unwrap().stacked_image.data
    };
    let plain = show(&run_config(&c, RcAstroSettings::default()));
    let cleaned = show(&run_config(&c, nxt()));
    assert!(plain.iter().zip(&cleaned).all(|(a, b)| (*a as i32 / 2 - *b as i32).abs() <= 1));

    let mut cfg = run_config(&c, nxt());
    cfg.single_image = Some(SingleImageConfig {
        ref_index: None,
        file_stem: "single".into(),
        allow_parts: false,
    });
    let before = c.runs();
    assert_eq!(export(&c, "single", &cfg).unwrap().len(), 1);
    assert_eq!(c.runs(), before + 1, "a single image needs one run");
}

/// BlurXTerminator corrects star shapes itself, so the star shape correction must not even start.
fn bxt_replaces_the_star_shape_correction() {
    let c = Case::new("star_shape", "ok");
    let list = frames(&c.dir);
    let config = |settings| {
        let mut cfg = run_config(&c, settings);
        cfg.astro.star_shape_enabled = true;
        cfg
    };
    let single = |allow_parts| {
        Some(SingleImageConfig { ref_index: None, file_stem: "single".into(), allow_parts })
    };
    let by_bxt = |report: Option<StarCorrectionReport>| {
        let why = report.expect("the correction was asked for").skipped;
        why.is_some_and(|why| why.contains("BlurXTerminator"))
    };
    // Sequence, single image in RAM, single image in parts.
    for (name, single_image) in [("sequence", None), ("ram", single(false)), ("parts", single(true))] {
        let run = |tool: &str, settings| {
            let mut cfg = config(settings);
            cfg.single_image = single_image.clone();
            let (out, mut stages) = (c.dir.join(format!("{name}_{tool}")), Vec::new());
            let mut go = || {
                process_sequence(&list, &out, None, &[], &[], &cfg, None, |p| stages.push(p.stage)).unwrap()
            };
            let report = if name == "parts" { sysinfo::with_free_memory_for_test(0, go) } else { go() };
            assert_eq!(report.in_parts, name == "parts", "{name}");
            let prepared = stages.iter().any(|s| s.contains("lens smear") || s.contains("star correction"));
            (prepared, by_bxt(report.star_correction))
        };
        // A single image learns from its own stack, without a stage before it.
        let prepares = name == "sequence";
        assert_eq!(run("nxt", nxt()), (prepares, false), "{name}: NXT leaves star shapes to the correction");
        assert_eq!(run("bxt", bxt()), (false, true), "{name}");
    }
    let show = |settings| preview_single_window(&list, 1, None, &[], &[], &config(settings)).unwrap();
    assert!(!by_bxt(show(nxt()).star_correction));
    let preview = show(bxt());
    assert!(preview.corrected_image.is_none() && by_bxt(preview.star_correction));
}

fn main() {
    if let Ok(mode) = std::env::var(MODE) {
        std::process::exit(fake_tool(&mode));
    }
    let cases: &[(&str, fn())] = &[
        ("probe_reads_version_and_licences", probe_reads_version_and_licences),
        ("unusable_programs_are_refused", unusable_programs_are_refused),
        ("finds_the_chosen_program_first", finds_the_chosen_program_first),
        ("tools_get_the_right_arguments", tools_get_the_right_arguments),
        ("nxt_changes_every_pixel", nxt_changes_every_pixel),
        ("mono_pictures_keep_three_channels", mono_pictures_keep_three_channels),
        (
            "an_overshooting_star_does_not_darken_the_picture",
            an_overshooting_star_does_not_darken_the_picture,
        ),
        ("bxt_changes_the_sky_only", bxt_changes_the_sky_only),
        ("failures_have_a_clear_message", failures_have_a_clear_message),
        ("cancel_stops_a_hanging_tool", cancel_stops_a_hanging_tool),
        ("paths_with_spaces_and_other_letters_work", paths_with_spaces_and_other_letters_work),
        ("export_runs_the_tools_only_when_asked", export_runs_the_tools_only_when_asked),
        ("export_stops_at_the_first_failure", export_stops_at_the_first_failure),
        ("preview_and_single_image_use_the_tools", preview_and_single_image_use_the_tools),
        ("bxt_replaces_the_star_shape_correction", bxt_replaces_the_star_shape_correction),
    ];
    // Like the usual harness: plain arguments are name filters. One after the other, because the
    // mode of the fake tool is an environment variable.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if args.iter().any(|a| a == "--list") {
        cases.iter().for_each(|(name, _)| println!("{name}: test"));
        return;
    }
    let mut ran = 0;
    for (name, case) in cases {
        if filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())) {
            case();
            println!("test {name} ... ok");
            ran += 1;
        }
    }
    println!("rc_astro: {ran} passed");
}
