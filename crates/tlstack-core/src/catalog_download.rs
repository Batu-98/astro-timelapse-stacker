//! In-app downloader for AstroMosaic's star catalog component with SHA-256 verification.
//!
//! Fetches `manifest.json`, `LICENSE-DATA.txt`, and every file listed in the manifest from
//! a release URL into a sibling `.partial` directory, verifies checksums and catalog layout,
//! and atomically replaces the target directory.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::catalog::{is_plain_file_name, sha256_file, CatalogError, StarCatalog};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const READ_CHUNK_SIZE: usize = 64 * 1024;
const MANIFEST_FILE: &str = "manifest.json";
const LICENCE_FILE: &str = "LICENSE-DATA.txt";

pub struct CatalogSource {
    pub base_url: String,
    pub manifest_sha256: String,
    pub licence_sha256: String,
}

impl Default for CatalogSource {
    fn default() -> Self {
        Self {
            base_url: "https://github.com/Batu-98/astro-timelapse-stacker/releases/download/catalog-v1/"
                .to_string(),
            manifest_sha256: "1094d538843a4c957db74d17a86ade6fc3663d20a6a2275be169e71d13597a03"
                .to_string(),
            licence_sha256: "113a14960fc716f17d227fcc5eef47d5760d39d67e5bc6e760dc6ec49eecccac"
                .to_string(),
        }
    }
}

pub const DATA_LICENCE_SUMMARY: &str =
    "The star data in this folder are derived from ESA Gaia DR4 and the Hipparcos new reduction,\n\
distributed by the ESA Gaia archive under the CC BY-NC 3.0 IGO license\n\
(https://creativecommons.org/licenses/by-nc/3.0/igo/). Credit: ESA, Gaia DPAC.\n\
They are not covered by this program's MIT licence. Commercial use needs permission from ESA\n\
(data.licences@esa.int). https://www.cosmos.esa.int/web/gaia-users/license";

#[derive(Clone, Debug)]
pub struct DownloadProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub file: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(
        "The star catalog release was not found on GitHub. Download the files by hand or try again later."
    )]
    NotPublished,
    #[error("The download server answered HTTP {0}.")]
    Http(u16),
    #[error("Network error: {0}. Check the connection and try again.")]
    Network(String),
    #[error("The downloaded file {0} does not match its checksum. Try again.")]
    Checksum(String),
    #[error("Could not write the files: {0}")]
    Io(#[from] std::io::Error),
    #[error("Download cancelled.")]
    Cancelled,
    #[error("The downloaded archive cannot be used: {0}")]
    Archive(String),
    #[error("The downloaded catalog is not valid: {0}")]
    Catalog(#[from] CatalogError),
}

pub fn download_catalog(
    source: &CatalogSource,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<PathBuf, DownloadError> {
    let partial = sibling_with_suffix(target, ".partial")?;
    let old = sibling_with_suffix(target, ".old")?;

    remove_path_if_exists(&partial)?;
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir_all(&partial)?;

    let result = download_and_install(source, target, &partial, &old, cancel, progress);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&partial);
    }
    result
}

fn download_and_install(
    source: &CatalogSource,
    target: &Path,
    partial: &Path,
    old: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<PathBuf, DownloadError> {
    let agent = new_agent();

    let mut done_bytes = 0u64;
    let mut total_bytes = 0u64;

    let manifest_path = partial.join(MANIFEST_FILE);
    fetch_file(
        &agent,
        &source.base_url,
        MANIFEST_FILE,
        &manifest_path,
        cancel,
        &mut done_bytes,
        &mut total_bytes,
        progress,
    )?;
    verify_sha256(&manifest_path, MANIFEST_FILE, &source.manifest_sha256)?;

    let files = parse_manifest_files(&manifest_path)?;

    let licence_path = partial.join(LICENCE_FILE);
    fetch_file(
        &agent,
        &source.base_url,
        LICENCE_FILE,
        &licence_path,
        cancel,
        &mut done_bytes,
        &mut total_bytes,
        progress,
    )?;
    verify_sha256(&licence_path, LICENCE_FILE, &source.licence_sha256)?;
    if let Some(expected_in_manifest) = files.get(LICENCE_FILE) {
        if expected_in_manifest != &source.licence_sha256 {
            return Err(DownloadError::Checksum(LICENCE_FILE.to_string()));
        }
    }

    for (name, expected_hash) in &files {
        if name == LICENCE_FILE {
            continue;
        }
        let dest = partial.join(name);
        fetch_file(
            &agent,
            &source.base_url,
            name,
            &dest,
            cancel,
            &mut done_bytes,
            &mut total_bytes,
            progress,
        )?;
        verify_sha256(&dest, name, expected_hash)?;
    }

    StarCatalog::open(partial, true)?;
    install_directory(partial, target, old)?;
    Ok(target.to_path_buf())
}

pub(crate) fn new_agent() -> ureq::Agent {
    new_agent_with_timeouts(CONNECT_TIMEOUT, READ_TIMEOUT)
}

fn new_agent_with_timeouts(connect: Duration, read: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_resolve(Some(connect))
        .timeout_connect(Some(connect))
        .timeout_send_request(Some(connect))
        .timeout_recv_response(Some(read))
        .timeout_per_read(Some(read))
        .build()
        .into()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_file(
    agent: &ureq::Agent,
    base_url: &str,
    name: &str,
    dest: &Path,
    cancel: &AtomicBool,
    done_bytes: &mut u64,
    total_bytes: &mut u64,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), DownloadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let url = format!("{base_url}{name}");
    let response = agent.get(&url).call().map_err(|e| {
        if cancel.load(Ordering::Relaxed) {
            DownloadError::Cancelled
        } else {
            DownloadError::Network(e.to_string())
        }
    })?;

    let status = response.status().as_u16();
    if status == 404 {
        return Err(DownloadError::NotPublished);
    }
    if !(200..300).contains(&status) {
        return Err(DownloadError::Http(status));
    }

    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    if let Some(len) = content_length {
        *total_bytes = total_bytes.saturating_add(len);
    }

    let mut reader = response.into_body().into_reader();
    let mut file = std::fs::File::create(dest)?;
    let mut buf = vec![0u8; READ_CHUNK_SIZE];
    let mut file_bytes = 0u64;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Cancelled);
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                file.write_all(&buf[..n])?;
                file_bytes = file_bytes.saturating_add(n as u64);
                *done_bytes = done_bytes.saturating_add(n as u64);
                progress(DownloadProgress {
                    done_bytes: *done_bytes,
                    total_bytes: *total_bytes,
                    file: name.to_string(),
                });
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(if cancel.load(Ordering::Relaxed) {
                    DownloadError::Cancelled
                } else {
                    DownloadError::Network(e.to_string())
                });
            }
        }
    }

    file.flush()?;
    drop(file);

    if let Some(expected_len) = content_length {
        if file_bytes < expected_len {
            return Err(DownloadError::Network("connection closed early".to_string()));
        }
    }

    progress(DownloadProgress {
        done_bytes: *done_bytes,
        total_bytes: *total_bytes,
        file: name.to_string(),
    });
    Ok(())
}

fn parse_manifest_files(manifest_path: &Path) -> Result<BTreeMap<String, String>, DownloadError> {
    let text = std::fs::read_to_string(manifest_path)?;
    let manifest: Value = serde_json::from_str(&text)
        .map_err(|e| CatalogError::Manifest(format!("invalid JSON: {e}")))?;
    let files_obj = manifest
        .as_object()
        .and_then(|obj| obj.get("files"))
        .and_then(Value::as_object)
        .ok_or_else(|| CatalogError::Manifest("missing 'files' object".to_string()))?;

    let mut files = BTreeMap::new();
    for (name, val) in files_obj {
        if !is_plain_file_name(name) {
            return Err(CatalogError::Manifest(format!(
                "file name '{name}' is not a plain file name"
            ))
            .into());
        }
        let hash = val
            .as_str()
            .ok_or_else(|| {
                CatalogError::Manifest(format!("checksum for '{name}' is not a string"))
            })?;
        files.insert(name.clone(), hash.to_string());
    }
    Ok(files)
}

pub(crate) fn verify_sha256(path: &Path, name: &str, expected: &str) -> Result<(), DownloadError> {
    let actual = sha256_file(path)?;
    if actual != expected {
        return Err(DownloadError::Checksum(name.to_string()));
    }
    Ok(())
}

pub(crate) fn install_directory(partial: &Path, target: &Path, old: &Path) -> Result<(), DownloadError> {
    let moved_old = if target.exists() {
        remove_path_if_exists(old)?;
        std::fs::rename(target, old)?;
        true
    } else {
        false
    };

    if let Err(err) = std::fs::rename(partial, target) {
        if moved_old {
            let _ = std::fs::rename(old, target);
        }
        return Err(DownloadError::Io(err));
    }

    if moved_old {
        let _ = remove_path_if_exists(old);
    }
    Ok(())
}

pub(crate) fn sibling_with_suffix(target: &Path, suffix: &str) -> Result<PathBuf, DownloadError> {
    let file_name = target.file_name().ok_or_else(|| {
        std::io::Error::new(ErrorKind::InvalidInput, "target path has no file name")
    })?;
    let mut name = OsString::from(file_name);
    name.push(suffix);
    Ok(match target.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    })
}

pub(crate) fn remove_path_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::write_component;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::net::{Shutdown, TcpListener};
    use std::sync::Arc;
    use std::thread::JoinHandle;

    #[derive(Clone)]
    enum ServerBehaviour {
        Normal,
        Corrupt(String),
        DropAfter(String, usize),
        StallAfter(String, usize, Arc<AtomicBool>),
        NotFoundAll,
    }

    struct TestServer {
        port: u16,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(files: HashMap<String, Vec<u8>>, behaviour: ServerBehaviour) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);

            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut request_line = String::new();
                            if reader.read_line(&mut request_line).is_err() {
                                continue;
                            }
                            let mut header = String::new();
                            loop {
                                header.clear();
                                match reader.read_line(&mut header) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) if header == "\r\n" || header == "\n" => break,
                                    Ok(_) => {}
                                }
                            }
                            let path = request_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .trim_start_matches('/');

                            let response_entry = match &behaviour {
                                ServerBehaviour::NotFoundAll => None,
                                _ => files.get(path),
                            };

                            if let Some(original) = response_entry {
                                let mut body = original.clone();
                                let full_len = body.len();
                                let send_len = match &behaviour {
                                    ServerBehaviour::Corrupt(name) if name == path => {
                                        if let Some(first) = body.first_mut() {
                                            *first ^= 0xFF;
                                        }
                                        full_len
                                    }
                                    ServerBehaviour::DropAfter(name, n) if name == path => {
                                        (*n).min(full_len)
                                    }
                                    ServerBehaviour::StallAfter(name, n, _) if name == path => {
                                        (*n).min(full_len)
                                    }
                                    _ => full_len,
                                };
                                let headers = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(headers.as_bytes());
                                let _ = stream.write_all(&body[..send_len]);
                                let _ = stream.flush();
                                if let ServerBehaviour::StallAfter(name, _, release) = &behaviour {
                                    if name == path {
                                        let deadline =
                                            std::time::Instant::now() + Duration::from_secs(5);
                                        while !release.load(Ordering::Relaxed)
                                            && !stop_flag.load(Ordering::Relaxed)
                                            && std::time::Instant::now() < deadline
                                        {
                                            std::thread::sleep(Duration::from_millis(10));
                                        }
                                    }
                                }
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                            }
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                port,
                stop,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> String {
            format!("http://127.0.0.1:{}/", self.port)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "tlstack_dl_{name}_{}_{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^ (z >> 31)
        }

        fn next_f64(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }
    }

    struct Fixture {
        _dir: TempDir,
        files: HashMap<String, Vec<u8>>,
        manifest_sha256: String,
        licence_sha256: String,
        total_bytes: u64,
    }

    fn build_fixture(name: &str) -> Fixture {
        let dir = TempDir::new(name);
        let n = 2000;
        let mut rng = SplitMix64(12345);
        let mut vectors = Vec::with_capacity(n);
        let mut mag = Vec::with_capacity(n);
        let mut bp_rp = Vec::with_capacity(n);
        let mut pm_ra = Vec::with_capacity(n);
        let mut pm_dec = Vec::with_capacity(n);
        let mut source = Vec::with_capacity(n);

        for i in 0..n {
            let z = 2.0 * rng.next_f64() - 1.0;
            let phi = 2.0 * std::f64::consts::PI * rng.next_f64();
            let r = (1.0 - z * z).max(0.0).sqrt();
            vectors.push([r * phi.cos(), r * phi.sin(), z]);
            mag.push(1.0 + 8.0 * rng.next_f64());
            bp_rp.push(-0.5 + 3.0 * rng.next_f64());
            pm_ra.push((rng.next_f64() - 0.5) * 100.0);
            pm_dec.push((rng.next_f64() - 0.5) * 100.0);
            source.push((i % 2) as u8);
        }

        write_component(
            dir.path(),
            &vectors,
            &mag,
            &bp_rp,
            &pm_ra,
            &pm_dec,
            &source,
            "test-1",
        )
        .unwrap();
        std::fs::write(dir.path().join(LICENCE_FILE), DATA_LICENCE_SUMMARY).unwrap();

        let manifest_sha256 = sha256_file(&dir.path().join(MANIFEST_FILE)).unwrap();
        let licence_sha256 = sha256_file(&dir.path().join(LICENCE_FILE)).unwrap();

        let mut files = HashMap::new();
        let mut total_bytes = 0u64;
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let file_name = entry.file_name().to_string_lossy().to_string();
            let data = std::fs::read(entry.path()).unwrap();
            total_bytes += data.len() as u64;
            files.insert(file_name, data);
        }

        Fixture {
            _dir: dir,
            files,
            manifest_sha256,
            licence_sha256,
            total_bytes,
        }
    }

    fn source_for(server: &TestServer, fixture: &Fixture) -> CatalogSource {
        CatalogSource {
            base_url: server.base_url(),
            manifest_sha256: fixture.manifest_sha256.clone(),
            licence_sha256: fixture.licence_sha256.clone(),
        }
    }

    #[test]
    fn downloads_and_installs_component() {
        let fixture = build_fixture("ok");
        let server = TestServer::start(fixture.files.clone(), ServerBehaviour::Normal);
        let work = TempDir::new("ok_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let cancel = AtomicBool::new(false);
        let mut last = None;

        let installed =
            download_catalog(&source_for(&server, &fixture), &target, &cancel, &mut |p| {
                last = Some(p);
            })
            .unwrap();

        assert_eq!(installed, target);
        assert!(!partial.exists());
        let cat = StarCatalog::open(&installed, true).unwrap();
        assert_eq!(cat.stars.len(), 2000);
        let last = last.unwrap();
        assert_eq!(last.done_bytes, fixture.total_bytes);
        assert_eq!(last.total_bytes, fixture.total_bytes);
    }

    #[test]
    fn manifest_hash_mismatch_installs_nothing() {
        let fixture = build_fixture("bad_manifest");
        let server = TestServer::start(fixture.files.clone(), ServerBehaviour::Normal);
        let work = TempDir::new("bad_manifest_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let cancel = AtomicBool::new(false);
        let mut src = source_for(&server, &fixture);
        src.manifest_sha256 = "0".repeat(64);

        let err = download_catalog(&src, &target, &cancel, &mut |_| {}).unwrap_err();
        assert!(matches!(err, DownloadError::Checksum(ref f) if f == MANIFEST_FILE));
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn file_hash_mismatch_installs_nothing() {
        let fixture = build_fixture("bad_stars");
        let server = TestServer::start(
            fixture.files.clone(),
            ServerBehaviour::Corrupt("stars.npy".to_string()),
        );
        let work = TempDir::new("bad_stars_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let cancel = AtomicBool::new(false);

        let err =
            download_catalog(&source_for(&server, &fixture), &target, &cancel, &mut |_| {})
                .unwrap_err();
        assert!(matches!(err, DownloadError::Checksum(ref f) if f == "stars.npy"));
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn http_404_reports_not_published() {
        let fixture = build_fixture("not_found");
        let server = TestServer::start(fixture.files.clone(), ServerBehaviour::NotFoundAll);
        let work = TempDir::new("not_found_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let cancel = AtomicBool::new(false);

        let err =
            download_catalog(&source_for(&server, &fixture), &target, &cancel, &mut |_| {})
                .unwrap_err();
        assert!(matches!(err, DownloadError::NotPublished));
        assert!(err.to_string().contains("not found"));
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn dropped_connection_keeps_previous_install() {
        let fixture = build_fixture("drop");
        let work = TempDir::new("drop_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let old = work.path().join("catalog.old");
        let cancel = AtomicBool::new(false);

        let ok_server = TestServer::start(fixture.files.clone(), ServerBehaviour::Normal);
        download_catalog(&source_for(&ok_server, &fixture), &target, &cancel, &mut |_| {})
            .unwrap();
        let before = sha256_file(&target.join(MANIFEST_FILE)).unwrap();

        let drop_server = TestServer::start(
            fixture.files.clone(),
            ServerBehaviour::DropAfter("quads-0.npy".to_string(), 16),
        );
        let err = download_catalog(
            &source_for(&drop_server, &fixture),
            &target,
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();

        assert!(matches!(err, DownloadError::Network(_)));
        let after = sha256_file(&target.join(MANIFEST_FILE)).unwrap();
        assert_eq!(before, after);
        assert!(!partial.exists());
        assert!(!old.exists());
    }

    #[test]
    fn manifest_with_path_traversal_is_refused() {
        let work = TempDir::new("traversal_target");
        let manifest_path = work.path().join(MANIFEST_FILE);
        let manifest_json = serde_json::json!({
            "format": "astromosaic-star-catalog-1",
            "files": {
                "../evil.npy": "0".repeat(64)
            }
        })
        .to_string();
        std::fs::write(&manifest_path, &manifest_json).unwrap();
        let manifest_sha = sha256_file(&manifest_path).unwrap();

        let mut files = HashMap::new();
        files.insert(MANIFEST_FILE.to_string(), manifest_json.into_bytes());
        let server = TestServer::start(files, ServerBehaviour::Normal);

        let target = work.path().join("sub").join("catalog");
        let partial = work.path().join("sub").join("catalog.partial");
        let evil = work.path().join("sub").join("evil.npy");
        let cancel = AtomicBool::new(false);
        let src = CatalogSource {
            base_url: server.base_url(),
            manifest_sha256: manifest_sha,
            licence_sha256: "0".repeat(64),
        };

        let err = download_catalog(&src, &target, &cancel, &mut |_| {}).unwrap_err();
        assert!(matches!(err, DownloadError::Catalog(CatalogError::Manifest(_))));
        assert!(!evil.exists());
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn cancel_stops_and_cleans_up() {
        let fixture = build_fixture("cancel");
        let server = TestServer::start(fixture.files.clone(), ServerBehaviour::Normal);
        let work = TempDir::new("cancel_target");
        let target = work.path().join("catalog");
        let partial = work.path().join("catalog.partial");
        let cancel = AtomicBool::new(false);

        let err = download_catalog(
            &source_for(&server, &fixture),
            &target,
            &cancel,
            &mut |p| {
                if p.file != MANIFEST_FILE {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();

        assert!(matches!(err, DownloadError::Cancelled));
        assert!(!target.exists());
        assert!(!partial.exists());
    }

    #[test]
    fn stalled_download_times_out_and_cancels() {
        let mut files = HashMap::new();
        files.insert("big.bin".to_string(), vec![42u8; 4096]);
        let release = Arc::new(AtomicBool::new(false));
        let server = TestServer::start(
            files,
            ServerBehaviour::StallAfter("big.bin".to_string(), 16, Arc::clone(&release)),
        );
        let work = TempDir::new("stall");
        let agent = new_agent_with_timeouts(Duration::from_secs(2), Duration::from_millis(200));

        let err = fetch_file(
            &agent,
            &server.base_url(),
            "big.bin",
            &work.path().join("a.bin"),
            &AtomicBool::new(false),
            &mut 0,
            &mut 0,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, DownloadError::Network(_)), "{err:?}");

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let err = fetch_file(
            &agent,
            &server.base_url(),
            "big.bin",
            &work.path().join("b.bin"),
            &cancel,
            &mut 0,
            &mut 0,
            &mut |_| {},
        )
        .unwrap_err();
        canceller.join().unwrap();
        release.store(true, Ordering::Relaxed);
        assert!(matches!(err, DownloadError::Cancelled), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
