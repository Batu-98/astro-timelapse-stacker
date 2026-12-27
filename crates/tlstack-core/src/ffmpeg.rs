//! Finding, checking and installing the `ffmpeg` program that writes videos. It is not part of
//! this program: the user has it already, or lets the app download a published build.

use crate::error::{Result, TlError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
/// The first start can be slow while a virus scanner looks at the file.
const PROBE_LIMIT: Duration = Duration::from_secs(30);

fn exe_name() -> String {
    format!("ffmpeg{}", std::env::consts::EXE_SUFFIX)
}

/// Where the app installs its own copy.
pub fn user_ffmpeg_dir() -> PathBuf {
    crate::catalog::user_catalog_dir().with_file_name("ffmpeg")
}

/// The program a video is written with. A chosen file is used or nothing is. Otherwise: the copy
/// that the app installed, one next to this program, `PATH`, and the folder of WinGet, which a
/// program that was already running does not have in its `PATH`.
pub fn find_ffmpeg(custom: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = custom {
        return path.is_file().then(|| path.to_path_buf());
    }
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let winget = std::env::var_os("LOCALAPPDATA")
        .filter(|_| cfg!(windows))
        .map(|p| Path::new(&p).join("Microsoft").join("WinGet").join("Links"));
    std::iter::once(user_ffmpeg_dir())
        .chain(beside)
        .chain(on_path)
        .chain(winget)
        .map(|dir| dir.join(exe_name()))
        .find(|p| p.is_file())
}

/// A command that opens no console window of its own.
pub(crate) fn quiet_command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Start the program once and return its version.
pub fn probe_ffmpeg(exe: &Path) -> Result<String> {
    let err = |what: String| TlError::Ffmpeg(format!("{}: {what}", exe.display()));
    let mut child = quiet_command(exe)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| err(format!("cannot be started ({e})")))?;
    let mut pipe = child.stdout.take().expect("stdout is piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < PROBE_LIMIT => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err("does not answer".into()));
            }
        }
    }
    parse_version(&reader.join().unwrap_or_default()).ok_or_else(|| err("is not ffmpeg".into()))
}

fn parse_version(answer: &str) -> Option<String> {
    let rest = answer.strip_prefix("ffmpeg version ")?;
    rest.split_whitespace().next().map(str::to_string)
}

#[cfg(feature = "catalog-download")]
pub use install::{install_ffmpeg, FfmpegSource};

#[cfg(feature = "catalog-download")]
mod install {
    use super::exe_name;
    use crate::catalog_download::{
        fetch_file, install_directory, new_agent, remove_path_if_exists, sibling_with_suffix,
        verify_sha256, DownloadError, DownloadProgress,
    };
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;

    /// One published build: a zip with `<folder>/bin/ffmpeg` and `<folder>/LICENSE` in it.
    pub struct FfmpegSource {
        /// Address of the folder, with a `/` at the end.
        pub base_url: String,
        pub file: String,
        pub sha256: String,
        /// Shown before the download.
        pub summary: &'static str,
    }

    impl FfmpegSource {
        /// The build for this computer; `None` where the system's package manager has to do it.
        pub fn for_this_system() -> Option<Self> {
            cfg!(all(windows, target_arch = "x86_64")).then(|| Self {
                base_url: "https://github.com/GyanD/codexffmpeg/releases/download/9.1/".into(),
                file: "ffmpeg-9.1-essentials_build.zip".into(),
                sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd".into(),
                summary: "FFmpeg 9.1, about 114 MB, from gyan.dev on GitHub. \
                          FFmpeg is a separate program under the GPL v3.",
            })
        }
    }

    /// Download the build and put the program and its licence into `target`. What was there stays
    /// until the new files are complete. Returns the path of the program.
    pub fn install_ffmpeg(
        source: &FfmpegSource,
        target: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<PathBuf, DownloadError> {
        let partial = sibling_with_suffix(target, ".partial")?;
        let old = sibling_with_suffix(target, ".old")?;
        remove_path_if_exists(&partial)?;
        std::fs::create_dir_all(&partial)?;
        let result = (|| {
            let zip = partial.join("download.zip");
            fetch_file(
                &new_agent(),
                &source.base_url,
                &source.file,
                &zip,
                cancel,
                &mut 0,
                &mut 0,
                progress,
            )
            .map_err(|e| match e {
                DownloadError::NotPublished => DownloadError::Http(404),
                e => e,
            })?;
            verify_sha256(&zip, &source.file, &source.sha256)?;
            extract(&zip, &format!("/bin/{}", exe_name()), &partial.join(exe_name()))?;
            extract(&zip, "/LICENSE", &partial.join("LICENSE"))?;
            std::fs::remove_file(&zip)?;
            install_directory(&partial, target, &old)?;
            Ok(target.join(exe_name()))
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&partial);
        }
        result
    }

    /// Write the file whose name ends in `suffix` to `dest`. Reads plain zip files (no zip64, no
    /// encryption), which is enough for archives with a known checksum.
    pub(super) fn extract(zip: &Path, suffix: &str, dest: &Path) -> Result<(), DownloadError> {
        const END_LEN: usize = 22;
        let bad = |what: &str| DownloadError::Archive(what.to_string());
        let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]) as usize;
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64;

        let mut file = File::open(zip)?;
        // The end record is followed only by a comment of up to 64 KB.
        let len = file.metadata()?.len();
        let tail_start = len.saturating_sub((END_LEN + u16::MAX as usize) as u64);
        file.seek(SeekFrom::Start(tail_start))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        let end = tail
            .windows(END_LEN)
            .rposition(|w| w.starts_with(b"PK\x05\x06"))
            .map(|at| &tail[at..])
            .ok_or_else(|| bad("it is not a zip file"))?;
        let (dir_len, dir_start) = (u32_at(end, 12), u32_at(end, 16));

        file.seek(SeekFrom::Start(dir_start))?;
        let mut dir = Vec::new();
        file.by_ref().take(dir_len).read_to_end(&mut dir)?;
        let mut rest = &dir[..];
        while rest.len() >= 46 && rest.starts_with(b"PK\x01\x02") {
            let name_end = 46 + u16_at(rest, 28);
            let next = name_end + u16_at(rest, 30) + u16_at(rest, 32);
            if rest.len() < next {
                break;
            }
            if !rest[46..name_end].ends_with(suffix.as_bytes()) {
                rest = &rest[next..];
                continue;
            }
            let (method, packed, size) = (u16_at(rest, 10), u32_at(rest, 20), u32_at(rest, 24));
            let start = u32_at(rest, 42);
            let mut local = [0u8; 30];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(&mut local)?;
            file.seek(SeekFrom::Current((u16_at(&local, 26) + u16_at(&local, 28)) as i64))?;
            let data = file.take(packed);
            let mut out = File::create(dest)?;
            let written = match method {
                0 => std::io::copy(&mut { data }, &mut out)?,
                8 => std::io::copy(&mut flate2::read::DeflateDecoder::new(data), &mut out)?,
                _ => return Err(bad("unknown compression")),
            };
            return if written == size { Ok(()) } else { Err(bad("a file in it is cut off")) };
        }
        Err(bad(&format!("{} is not in it", suffix.trim_start_matches('/'))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_program_is_used_or_nothing() {
        let dir = std::env::temp_dir().join("tlstack_ffmpeg_find");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("my-ffmpeg");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(find_ffmpeg(Some(&file)), Some(file.clone()));
        assert_eq!(find_ffmpeg(Some(&dir.join("gone"))), None, "no silent fallback");
        assert!(probe_ffmpeg(&file).is_err(), "not a program");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_comes_from_the_first_line() {
        let answer = "ffmpeg version 9.1-essentials_build-www.gyan.dev Copyright (c) 2000\nbuilt with gcc";
        assert_eq!(parse_version(answer).as_deref(), Some("9.1-essentials_build-www.gyan.dev"));
        assert_eq!(parse_version("ffprobe version 9.1"), None);
    }

    #[cfg(feature = "catalog-download")]
    mod install {
        use super::super::*;
        use crate::catalog::sha256_file;
        use crate::catalog_download::DownloadError;
        use std::io::{BufRead, BufReader, Write};
        use std::sync::atomic::AtomicBool;

        /// A zip with one deflated and one stored file, and extra fields in the local headers.
        fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
            let (mut out, mut dir) = (Vec::new(), Vec::new());
            for (name, data, deflate) in files {
                let packed = if *deflate {
                    let mut e = flate2::write::DeflateEncoder::new(Vec::new(), Default::default());
                    e.write_all(data).unwrap();
                    e.finish().unwrap()
                } else {
                    data.to_vec()
                };
                let start = out.len() as u32;
                let method = if *deflate { 8u16 } else { 0 };
                let mut common = Vec::new();
                for v in [20u16, 0, method, 0, 0] {
                    common.extend(v.to_le_bytes());
                }
                for v in [0u32, packed.len() as u32, data.len() as u32] {
                    common.extend(v.to_le_bytes());
                }
                common.extend((name.len() as u16).to_le_bytes());
                out.extend(b"PK\x03\x04");
                out.extend(&common);
                out.extend(4u16.to_le_bytes());
                out.extend(name.as_bytes());
                out.extend([0; 4]);
                out.extend(&packed);
                dir.extend(b"PK\x01\x02\x14\x00");
                dir.extend(&common);
                dir.extend([0; 12]);
                dir.extend(start.to_le_bytes());
                dir.extend(name.as_bytes());
            }
            let dir_start = out.len() as u32;
            out.extend(&dir);
            out.extend(b"PK\x05\x06\0\0\0\0");
            out.extend([files.len() as u16; 2].iter().flat_map(|v| v.to_le_bytes()));
            out.extend((dir.len() as u32).to_le_bytes());
            out.extend(dir_start.to_le_bytes());
            out.extend(3u16.to_le_bytes());
            out.extend(b"end");
            out
        }

        /// Answer one request with `body`.
        fn serve_once(body: Vec<u8>) -> String {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
            url
        }

        fn install(tag: &str, body: Vec<u8>, sha256: Option<&str>) -> (std::result::Result<PathBuf, DownloadError>, PathBuf) {
            let root = std::env::temp_dir().join(format!("tlstack_ffmpeg_{tag}"));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("ffmpeg")).unwrap();
            std::fs::write(root.join("ffmpeg").join("before"), b"old").unwrap();
            let copy = root.join("copy.zip");
            std::fs::write(&copy, &body).unwrap();
            let source = FfmpegSource {
                base_url: serve_once(body),
                file: "build.zip".into(),
                sha256: sha256.map_or_else(|| sha256_file(&copy).unwrap(), str::to_string),
                summary: "",
            };
            let res = install_ffmpeg(&source, &root.join("ffmpeg"), &AtomicBool::new(false), &mut |_| {});
            assert!(!root.join("ffmpeg.partial").exists());
            (res, root)
        }

        #[test]
        fn installs_the_program_and_its_licence() {
            let program = b"program ".repeat(5000);
            let exe = format!("ffmpeg-x/bin/{}", exe_name());
            let body = zip(&[
                ("ffmpeg-x/LICENSE", b"GPL", false),
                ("ffmpeg-x/bin/ffplay", b"no", false),
                (&exe, &program, true),
            ]);
            let (res, root) = install("ok", body, None);
            let path = res.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), program);
            let mut files: Vec<String> =
                std::fs::read_dir(root.join("ffmpeg")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            files.sort();
            assert_eq!(files, ["LICENSE".to_string(), exe_name()], "nothing else is kept");
            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn a_bad_download_keeps_what_was_installed() {
            let body = zip(&[("ffmpeg-x/LICENSE", b"GPL", false)]);
            let (res, root) = install("missing", body.clone(), None);
            assert!(matches!(res, Err(DownloadError::Archive(_))), "{res:?}");
            assert!(root.join("ffmpeg").join("before").is_file());
            let (res, root2) = install("checksum", body, Some("00"));
            assert!(matches!(res, Err(DownloadError::Checksum(_))), "{res:?}");
            assert!(root2.join("ffmpeg").join("before").is_file());
            let (res, root3) = install("nozip", b"hello".to_vec(), None);
            assert!(matches!(res, Err(DownloadError::Archive(_))), "{res:?}");
            for r in [root, root2, root3] {
                let _ = std::fs::remove_dir_all(r);
            }
        }

        /// The real build, 114 MB: `cargo test -p tlstack-core real_build -- --ignored`
        #[test]
        #[ignore = "downloads the published build"]
        fn the_real_build_installs_and_answers() {
            let Some(source) = FfmpegSource::for_this_system() else { return };
            let dir = std::env::temp_dir().join("tlstack_ffmpeg_real").join("ffmpeg");
            let exe = install_ffmpeg(&source, &dir, &AtomicBool::new(false), &mut |_| {}).unwrap();
            assert!(probe_ffmpeg(&exe).unwrap().starts_with("9.1"));
        }
    }
}
