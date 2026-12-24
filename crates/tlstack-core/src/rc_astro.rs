//! RC Astro's BlurXTerminator (BXT) and NoiseXTerminator (NXT), run through the `rc-astro`
//! command line tool that the user installed and licensed. Nothing of RC Astro is shipped here.
//!
//! Each tool is one process per picture; pictures are exchanged as FITS files in a temporary
//! folder. The tool's JSON contains the account's e-mail address and the computer name: only the
//! version, the licence flags and cleaned error messages leave this module.

use crate::error::{Result, TlError};
use crate::fits::{read_fits, write_fits};
use crate::image_buf::{LinearImage, SkyMask};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Oldest JSON format with the event stream this module reads.
const MIN_SCHEMA: u64 = 3;
/// From here on the tool wants to know which program calls it.
const HOST_SCHEMA: u64 = 6;
const EXIT_UNLICENSED: i32 = 77;
const POLL: Duration = Duration::from_millis(50);
/// Asking for version and licences takes about a second.
const PROBE_LIMIT: Duration = Duration::from_secs(60);

/// Which tools run and how strongly. Both are off by default.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RcAstroSettings {
    pub bxt_enabled: bool,
    /// `0.0..=0.7`, for stars and fine detail alike. 0 only corrects star shapes.
    pub bxt_sharpen: f32,
    pub nxt_enabled: bool,
    /// `0.0..=1.0`: brightness noise.
    pub nxt_denoise: f32,
    /// `0.0..=1.0`: colour noise.
    pub nxt_color: f32,
}

impl Default for RcAstroSettings {
    fn default() -> Self {
        Self {
            bxt_enabled: false,
            bxt_sharpen: 0.25,
            nxt_enabled: false,
            nxt_denoise: 0.6,
            nxt_color: 0.9,
        }
    }
}

impl RcAstroSettings {
    pub const MAX_SHARPEN: f32 = 0.7;

    pub fn is_active(&self) -> bool {
        self.bxt_enabled || self.nxt_enabled
    }
}

/// What the installed program can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcAstroInfo {
    pub version: String,
    pub schema: u64,
    /// BlurXTerminator is licensed on this computer.
    pub bxt: bool,
    /// NoiseXTerminator is licensed on this computer.
    pub nxt: bool,
}

fn err(message: impl Into<String>) -> TlError {
    TlError::RcAstro(message.into())
}

/// Look for the program: the chosen file, then `PATH`, then the default folder of its installer.
pub fn find_rc_astro(custom: Option<&Path>) -> Option<PathBuf> {
    let name = format!("rc-astro{}", std::env::consts::EXE_SUFFIX);
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(&name)).collect::<Vec<_>>())
        .unwrap_or_default();
    let installed = std::env::var_os("ProgramFiles")
        .map(|p| Path::new(&p).join("RC-Astro").join("CLI").join(&name));
    custom
        .map(Path::to_path_buf)
        .into_iter()
        .chain(on_path)
        .chain(installed)
        .find(|p| p.is_file())
}

/// Ask the program for its version and licences.
pub fn probe_rc_astro(exe: &Path) -> Result<RcAstroInfo> {
    let mut cmd = Command::new(exe);
    cmd.arg("--json");
    let out = run(cmd, None, Some(PROBE_LIMIT))?;
    let doc: serde_json::Value = serde_json::from_str(&out.stdout)
        .map_err(|_| err(format!("{} did not answer like RC Astro's command line tool", exe.display())))?;
    let schema = doc["schemaVersion"].as_u64().unwrap_or(0);
    if schema < MIN_SCHEMA {
        return Err(err("this version of the RC Astro command line tool is too old, please update it"));
    }
    let licensed = |key: &str| {
        doc["products"].as_array().is_some_and(|products| {
            products
                .iter()
                .any(|p| p["key"] == key && p["license"]["valid"] == true)
        })
    };
    Ok(RcAstroInfo {
        version: clean(doc["cliVersion"].as_str().unwrap_or("unknown version")),
        schema,
        bxt: licensed("bxt"),
        nxt: licensed("nxt"),
    })
}

/// The program, checked and ready to run the chosen tools.
#[derive(Clone, Debug)]
pub struct RcAstro {
    exe: PathBuf,
    schema: u64,
    settings: RcAstroSettings,
}

impl RcAstro {
    /// Check the program and the licences of the tools that `settings` turns on.
    pub fn open(exe: &Path, settings: RcAstroSettings) -> Result<Self> {
        let info = probe_rc_astro(exe)?;
        for (wanted, licensed, name) in [
            (settings.bxt_enabled, info.bxt, "BlurXTerminator"),
            (settings.nxt_enabled, info.nxt, "NoiseXTerminator"),
        ] {
            if wanted && !licensed {
                return Err(unlicensed(name));
            }
        }
        Ok(Self {
            exe: exe.to_path_buf(),
            schema: info.schema,
            settings,
        })
    }

    /// Run BXT, then NXT on a linear picture. BXT changes the sky only (`mask`: 1 = sky, `None` =
    /// all sky) and is left out for `starless` pictures. On an error `img` must not be used.
    pub fn apply(
        &self,
        img: &mut LinearImage,
        mask: Option<&SkyMask>,
        starless: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<()> {
        let s = &self.settings;
        let arg = |v: f32, max: f32| format!("{:.3}", if v.is_finite() { v.clamp(0.0, max) } else { 0.0 });
        if s.bxt_enabled && !starless {
            let v = arg(s.bxt_sharpen, RcAstroSettings::MAX_SHARPEN);
            let sharp = self.run_tool("bxt", &["--ss", &v, "--sn", &v], img, cancel)?;
            match mask {
                Some(m) => blend_sky(img, &sharp, m),
                None => img.data = sharp,
            }
        }
        if s.nxt_enabled {
            let (di, dc) = (arg(s.nxt_denoise, 1.0), arg(s.nxt_color, 1.0));
            img.data = self.run_tool("nxt", &["--di", &di, "--dc", &dc], img, cancel)?;
        }
        Ok(())
    }

    fn run_tool(
        &self,
        tool: &str,
        args: &[&str],
        img: &LinearImage,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u16>> {
        let name = if tool == "bxt" { "BlurXTerminator" } else { "NoiseXTerminator" };
        let temp = TempDir::new().map_err(|e| err(format!("temporary folder: {e}")))?;
        let (input, output) = (temp.0.join("in.fits"), temp.0.join("out.fits"));
        write_fits(&input, img, 1.0, &[]).map_err(|e| err(format!("temporary file: {e}")))?;

        let mut cmd = Command::new(&self.exe);
        cmd.arg(tool).arg(&input).arg("-o").arg(&output).args(args);
        cmd.args(["--json", "--overwrite"]);
        if self.schema >= HOST_SCHEMA {
            cmd.args(["--host", concat!("AstroTimelapseStacker-", env!("CARGO_PKG_VERSION"))]);
        }
        let out = run(cmd, cancel, None)?;
        match out.code {
            Some(0) => {}
            Some(EXIT_UNLICENSED) => return Err(unlicensed(name)),
            code => {
                let code = code.map_or("no exit code".into(), |c| format!("exit code {c}"));
                let detail = last_error(&out.stdout).unwrap_or(code);
                return Err(err(format!("{name} failed: {detail}")));
            }
        }
        if !output.is_file() {
            return Err(err(format!("{name} wrote no picture")));
        }
        let res = read_fits(&output).map_err(|e| err(format!("{name}: {e}")))?;
        if (res.width, res.height) != (img.width, img.height) {
            return Err(err(format!("{name} returned a picture of another size")));
        }
        // Values are 0..1 as sent; the reader's guess of the white level is not used, because one
        // overshooting star would darken the whole picture.
        let plane = res.data.len() / res.planes as usize;
        let mut data = vec![0u16; plane * 3];
        data.par_chunks_exact_mut(3).enumerate().for_each(|(i, px)| {
            for (c, v) in px.iter_mut().enumerate() {
                let src = res.data[i + if res.planes == 3 { c * plane } else { 0 }];
                *v = (src * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16;
            }
        });
        Ok(data)
    }
}

fn unlicensed(name: &str) -> TlError {
    err(format!(
        "{name} is not licensed on this computer. Activate it with RC Astro, or turn it off."
    ))
}

/// Use `sharp` in the sky. The weight starts in the middle of the soft mask edge, so the bright
/// rim that sharpening draws along the ridge stays out.
fn blend_sky(img: &mut LinearImage, sharp: &[u16], mask: &SkyMask) {
    img.data
        .par_chunks_exact_mut(3)
        .zip(sharp.par_chunks_exact(3))
        .zip(&mask.alpha)
        .for_each(|((px, new), a)| {
            let w = (2.0 * a - 1.0).clamp(0.0, 1.0);
            for (v, n) in px.iter_mut().zip(new) {
                *v = (*v as f32 + (*n as f32 - *v as f32) * w).round() as u16;
            }
        });
}

/// Messages of the tool can name the account and the computer: drop every word with an `@` and
/// write "this computer" for a word with the computer's name.
fn clean(message: &str) -> String {
    clean_for(message, &computer_name().unwrap_or_default())
}

fn clean_for(message: &str, computer: &str) -> String {
    /// Windows cuts the name in `COMPUTERNAME` to this length.
    const SHORT_NAME: usize = 15;
    let name = computer.split('.').next().unwrap_or_default().trim().to_lowercase();
    let is_name = |part: &str| {
        let part = part.to_lowercase();
        !name.is_empty() && (part == name || name.chars().count() == SHORT_NAME && part.starts_with(&name))
    };
    let names_computer = |word: &str| {
        word.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).any(is_name)
    };
    let words: Vec<&str> = message
        .split_whitespace()
        .filter(|w| !w.contains('@'))
        .map(|w| if names_computer(w) { "this computer" } else { w })
        .collect();
    words.join(" ")
}

fn computer_name() -> Option<String> {
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let name = name.or_else(|| {
        let out = run(Command::new("hostname"), None, Some(Duration::from_secs(5))).ok()?;
        Some(out.stdout.trim().to_string())
    });
    name
}

fn last_error(events: &str) -> Option<String> {
    events
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|e| e["event"] == "error")
        .and_then(|e| e["message"].as_str().map(clean))
        .filter(|m| !m.is_empty())
}

struct Finished {
    code: Option<i32>,
    stdout: String,
}

/// Run a program without a window, until it ends, `cancel` is set or `limit` has passed.
fn run(mut cmd: Command, cancel: Option<&AtomicBool>, limit: Option<Duration>) -> Result<Finished> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));
    if cancelled() {
        return Err(TlError::Cancelled);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let program = Path::new(cmd.get_program()).display().to_string();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| err(format!("cannot start the RC Astro program {program}: {e}")))?;
    let mut pipe = BufReader::new(child.stdout.take().expect("stdout is piped"));
    // Read all the time: a full pipe would stop the tool.
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        while pipe.by_ref().read_until(b'\n', &mut bytes).is_ok_and(|n| n > 0) {}
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let start = Instant::now();
    let stopped = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(Finished {
                    code: status.code(),
                    stdout: reader.join().unwrap_or_default(),
                });
            }
            Ok(None) if cancelled() => break TlError::Cancelled,
            Ok(None) if limit.is_some_and(|l| start.elapsed() > l) => {
                break err("the RC Astro program does not answer")
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => break err(format!("the RC Astro program: {e}")),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(stopped)
}

/// A new folder in the system's temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!("tlstack_rc_{}_{n}_{nanos}", std::process::id()));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Windows can hold the files for a moment after the tool was stopped.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(POLL);
        }
        log::warn!("Cannot remove the temporary folder {}", self.0.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_do_not_name_the_computer() {
        for (message, computer, want) in [
            ("Not active on DESKTOP-1.", "desktop-1", "Not active on this computer"),
            ("at \\\\Pc\\share, me@Pc", "PC", "at this computer"),
            ("host studio.local is offline", "Studio.home", "host this computer is offline"),
            // A longer word that only starts with the name is another word.
            ("GPU lost, GPU-2 too", "gp", "GPU lost, GPU-2 too"),
            ("on my-long-computer-name now", "MY-LONG-COMPUTE", "on this computer now"),
            ("GPU lost", "", "GPU lost"),
        ] {
            assert_eq!(clean_for(message, computer), want);
        }
    }
}
