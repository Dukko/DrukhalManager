//! Downloading a release file from GitHub and checking it against the
//! checksum published beside it, so a corrupted or incomplete download is
//! never run. The checksum comes from the same place as the file, so it
//! detects damage, not tampering.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use ureq::http::Response;

use super::{Asset, CURRENT};

/// Where release files live: the release page's host and the hosts GitHub
/// redirects a download to.
const HOSTS: [&str; 3] = ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
const MAX_REDIRECTS: usize = 5;
/// A checksum file is one short line.
const MAX_CHECKSUM_BYTES: u64 = 4096;
/// How much more must arrive before the next progress report.
const REPORT_EVERY: u64 = 256 * 1024;
/// The most a download may be when its release doesn't say how big it is.
const MAX_UNSIZED: u64 = 1 << 30;
/// How long a download may go without a byte before it is given up.
const IDLE: Duration = Duration::from_secs(60);
/// How often a waiting download looks at the cancel flag.
const TICK: Duration = Duration::from_millis(200);
/// Download folders younger than this are left alone by [`clean`], so one
/// that another running copy of the app is still filling survives.
const KEEP_RECENT: Duration = Duration::from_secs(60 * 60);

/// A finished download and the checksum it was verified against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    pub file: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    Failed(String),
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Error::Failed(message)
    }
}

/// Whether `url` is an https address on one of the hosts releases are served
/// from. A port or credentials in the address are refused too: they are the
/// way to make another host look like one of these.
pub fn is_allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.contains(['@', ':', '\\']) && HOSTS.iter().any(|host| authority.eq_ignore_ascii_case(host))
}

/// The checksum a `<name>.sha256` file holds for `name`: exactly one line,
/// `<64 lowercase hex>  <name>`, as `sha256sum` writes it.
pub fn parse_checksum(text: &str, name: &str) -> Result<String, String> {
    let bad = || tf!("The checksum file for {name} can't be read", name = name);
    let line = text.trim_end_matches(['\n', '\r']);
    let (hex, listed) = line.split_once("  ").ok_or_else(bad)?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(bad());
    }
    if listed != name {
        return Err(tf!("The checksum file is for {listed}, not {name}", listed = listed, name = name));
    }
    Ok(hex.to_owned())
}

/// Fails unless `actual` (a digest in hex) is the `expected` one.
pub fn verify(actual: &str, expected: &str) -> Result<(), String> {
    if actual.eq_ignore_ascii_case(expected) {
        return Ok(());
    }
    Err(t!(
        "The download doesn't match its checksum, so it was deleted. Try again, or download it from the release page"
    ))
}

/// Copies `from` to `to`, hashing what passes, and gives up when more than
/// `limit` bytes come. `progress` hears of the bytes copied so far every so
/// often; `cancel` is looked at between chunks.
fn copy_hashed(
    from: &mut impl Read,
    to: &mut impl Write,
    total: u64,
    limit: u64,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &AtomicBool,
) -> Result<String, Error> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let (mut received, mut reported) = (0u64, 0u64);
    progress(0, total);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = match from.read(&mut buffer) {
            Ok(n) => n,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
            Err(e) => return Err(Error::Failed(tf!("The download was interrupted: {error}", error = e))),
        };
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > limit {
            return Err(Error::Failed(t!("The download is bigger than the release says, so it was stopped")));
        }
        hasher.update(&buffer[..n]);
        to.write_all(&buffer[..n]).map_err(|e| tf!("Could not save the download: {error}", error = e))?;
        if received - reported >= REPORT_EVERY {
            progress(received, total);
            reported = received;
        }
    }
    to.flush().map_err(|e| tf!("Could not save the download: {error}", error = e))?;
    progress(received, total.max(received));
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn agent() -> ureq::Agent {
    // Redirects are followed by hand, so each hop's host is checked before
    // it is contacted.
    ureq::Agent::config_builder()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // Only a backstop: a download that stalls is given up on much sooner
        // (see `ChannelReader`).
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .build()
        .into()
}

fn open(agent: &ureq::Agent, url: &str) -> Result<Response<ureq::Body>, String> {
    let mut url = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        if !is_allowed(&url) {
            return Err(tf!("Refusing to download from {url}: it isn't a GitHub release address", url = url));
        }
        let response = agent
            .get(&url)
            .header("user-agent", &format!("DrukhalManager/{CURRENT}"))
            .call()
            .map_err(|e| match e {
                ureq::Error::StatusCode(404) => t!("The file isn't on GitHub (404)"),
                e => tf!("Could not download: {error}", error = e),
            })?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| t!("GitHub redirected the download without saying where"))?;
        url = match location.strip_prefix('/') {
            Some(path) => format!("https://github.com/{path}"),
            None => location.to_owned(),
        };
    }
    Err(t!("GitHub redirected the download too many times"))
}

/// The checksum of `asset`, from the `<name>.sha256` file beside it.
fn expected_checksum(agent: &ureq::Agent, asset: &Asset) -> Result<String, String> {
    let url = format!("{}.sha256", asset.url);
    let mut response = match open(agent, &url) {
        Ok(response) => response,
        Err(_) => {
            return Err(t!(
                "This release has no checksum, so it can't be installed from here. Download it from the release page"
            ));
        }
    };
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_CHECKSUM_BYTES)
        .read_to_string()
        .map_err(|e| tf!("Could not read the checksum: {error}", error = e))?;
    parse_checksum(&text, &asset.name)
}

/// Reads a response body on a thread of its own and hands it on in chunks.
/// A read stuck on a dead connection can't be interrupted, but waiting for
/// its chunks can: [`read`](Read::read) gives up after `idle` without data,
/// and as soon as `cancel` is set. The stuck thread is left to finish when
/// its connection times out.
struct ChannelReader<'a> {
    chunks: Receiver<io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    taken: usize,
    idle: Duration,
    cancel: &'a AtomicBool,
}

impl<'a> ChannelReader<'a> {
    fn new(chunks: Receiver<io::Result<Vec<u8>>>, idle: Duration, cancel: &'a AtomicBool) -> Self {
        Self {
            chunks,
            pending: Vec::new(),
            taken: 0,
            idle,
            cancel,
        }
    }

    /// Starts reading `body` and returns the reader of what it yields.
    fn spawn(mut body: impl Read + Send + 'static, idle: Duration, cancel: &'a AtomicBool) -> Self {
        let (sender, chunks) = sync_channel(4);
        std::thread::spawn(move || {
            loop {
                let mut chunk = vec![0u8; 64 * 1024];
                let result = body.read(&mut chunk).map(|n| {
                    chunk.truncate(n);
                    chunk
                });
                let finished = result.as_ref().map_or(true, Vec::is_empty);
                if sender.send(result).is_err() || finished {
                    return;
                }
            }
        });
        Self::new(chunks, idle, cancel)
    }
}

impl Read for ChannelReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.taken == self.pending.len() {
            let mut waited = Duration::ZERO;
            loop {
                if self.cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                match self.chunks.recv_timeout(TICK) {
                    Ok(chunk) => {
                        self.pending = chunk?;
                        self.taken = 0;
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        waited += TICK;
                        if waited >= self.idle {
                            return Err(io::Error::new(io::ErrorKind::TimedOut, t!("nothing arrived for a while")));
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the download stopped")),
                }
            }
        }
        let n = buf.len().min(self.pending.len() - self.taken);
        buf[..n].copy_from_slice(&self.pending[self.taken..self.taken + n]);
        self.taken += n;
        Ok(n)
    }
}

/// Downloads `asset` into a new folder under `dest_dir` and returns the file,
/// once it matches the checksum its release publishes. A file that doesn't,
/// a cancelled or a failed download leaves nothing behind. Blocks, but gives
/// up within moments of `cancel` being set; call off the main thread.
/// `progress` gets the bytes received and the total.
pub fn download(asset: &Asset, dest_dir: &Path, progress: &mut dyn FnMut(u64, u64), cancel: &AtomicBool) -> Result<Downloaded, Error> {
    if Path::new(&asset.name).file_name().is_none_or(|n| n != asset.name.as_str()) {
        return Err(Error::Failed(tf!("{name} isn't a file name", name = &asset.name)));
    }
    let agent = agent();
    // Before the download, so a release without one costs nothing.
    let expected = expected_checksum(&agent, asset)?;
    let response = open(&agent, &asset.url)?;
    let total = if asset.size > 0 {
        asset.size
    } else {
        response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let limit = if asset.size > 0 { asset.size } else { MAX_UNSIZED };

    let dir = dest_dir.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| tf!("Could not make a folder for the download: {error}", error = e))?;
    let file = dir.join(&asset.name);
    let result = std::fs::File::create(&file)
        .map_err(|e| Error::Failed(tf!("Could not save the download: {error}", error = e)))
        .and_then(|mut out| {
            copy_hashed(
                &mut ChannelReader::spawn(response.into_body().into_reader(), IDLE, cancel),
                &mut out,
                total,
                limit,
                progress,
                cancel,
            )
        })
        .and_then(|actual| verify(&actual, &expected).map_err(Error::Failed));
    match result {
        Ok(()) => Ok(Downloaded { file, sha256: expected }),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}

/// Hashes `file` again and fails unless it still matches `expected`: the
/// download sat on disk until the user agreed to install it.
pub fn verify_file(file: &Path, expected: &str) -> Result<(), String> {
    let mut input = std::fs::File::open(file).map_err(|e| tf!("Could not read the download: {error}", error = e))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buffer[..n]),
            Err(e) => return Err(tf!("Could not read the download: {error}", error = e)),
        }
    }
    verify(&hasher.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>(), expected)
}

/// Removes what earlier updates left in `dest_dir`: downloads and unpacked
/// updates older than an hour. The note about the last update and the
/// installer's log stay until they have been read.
pub fn clean(dest_dir: &Path) {
    clean_older_than(dest_dir, KEEP_RECENT);
}

fn clean_older_than(dest_dir: &Path, keep: Duration) {
    let Ok(entries) = std::fs::read_dir(dest_dir) else { return };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_dir()
            || meta
                .modified()
                .ok()
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .is_none_or(|age| age < keep)
        {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_SHA256: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn only_github_release_hosts_over_https_are_allowed() {
        assert!(is_allowed("https://github.com/Dukko/DrukhalManager/releases/download/v1/a.zip"));
        assert!(is_allowed("https://objects.githubusercontent.com/github-production-release-asset/1?X=2"));
        assert!(is_allowed("https://release-assets.githubusercontent.com/github-production-release-asset/1"));
        assert!(!is_allowed("http://github.com/a"));
        assert!(!is_allowed("https://github.com.evil.example/a"));
        assert!(!is_allowed("https://evil.example/github.com/a"));
        assert!(!is_allowed("https://github.com@evil.example/a"));
        assert!(!is_allowed("https://github.com:8443/a"));
        assert!(!is_allowed("https://api.github.com/a"));
        assert!(!is_allowed("ftp://github.com/a"));
    }

    #[test]
    fn reads_the_line_sha256sum_writes() {
        let text = format!("{HELLO_SHA256}  DrukhalManager-windows-x64.zip\n");
        assert_eq!(parse_checksum(&text, "DrukhalManager-windows-x64.zip").unwrap(), HELLO_SHA256);
        assert_eq!(parse_checksum(&format!("{HELLO_SHA256}  a.zip"), "a.zip").unwrap(), HELLO_SHA256);
    }

    #[test]
    fn refuses_anything_but_one_hash_and_the_assets_own_name() {
        assert!(parse_checksum(&format!("{HELLO_SHA256}  other.zip"), "a.zip").is_err());
        assert!(parse_checksum(HELLO_SHA256, "a.zip").is_err(), "a bare hash");
        assert!(parse_checksum(&format!("{HELLO_SHA256} a.zip"), "a.zip").is_err(), "one space");
        assert!(parse_checksum(&format!("{HELLO_SHA256} *a.zip"), "a.zip").is_err());
        assert!(parse_checksum(&format!("{HELLO_SHA256}  a.zip extra"), "a.zip").is_err());
        assert!(parse_checksum(&format!("{HELLO_SHA256}  a.zip\n{HELLO_SHA256}  a.zip\n"), "a.zip").is_err());
        assert!(parse_checksum(&format!("{}  a.zip", HELLO_SHA256.to_uppercase()), "a.zip").is_err());
        assert!(parse_checksum(&format!("{}  a.zip", &HELLO_SHA256[..40]), "a.zip").is_err());
        assert!(parse_checksum("not-hex  a.zip", "a.zip").is_err());
        assert!(parse_checksum("", "a.zip").is_err());
    }

    #[test]
    fn streams_and_hashes_the_data_and_reports_progress() {
        let mut out = Vec::new();
        let mut seen = Vec::new();
        let digest = copy_hashed(
            &mut &b"hello"[..],
            &mut out,
            5,
            5,
            &mut |received, total| seen.push((received, total)),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(out, b"hello");
        assert_eq!(digest, HELLO_SHA256);
        assert_eq!(seen.first(), Some(&(0, 5)));
        assert_eq!(seen.last(), Some(&(5, 5)));
        assert!(verify(&digest, HELLO_SHA256).is_ok());
    }

    #[test]
    fn a_different_digest_fails_verification() {
        assert!(verify(&"0".repeat(64), HELLO_SHA256).is_err());
    }

    #[test]
    fn a_cancelled_copy_stops_before_writing() {
        let mut out = Vec::new();
        let result = copy_hashed(&mut &b"hello"[..], &mut out, 5, 5, &mut |_, _| {}, &AtomicBool::new(true));
        assert_eq!(result, Err(Error::Cancelled));
        assert!(out.is_empty());
    }

    #[test]
    fn a_download_bigger_than_the_release_says_is_stopped() {
        let mut out = Vec::new();
        let result = copy_hashed(&mut &b"hello world"[..], &mut out, 5, 5, &mut |_, _| {}, &AtomicBool::new(false));
        assert!(matches!(result, Err(Error::Failed(_))));
        assert!(out.len() <= 5, "nothing past the limit is written");
    }

    #[test]
    fn a_stalled_download_gives_up_after_the_idle_time() {
        let (_sender, chunks) = sync_channel(1);
        let cancel = AtomicBool::new(false);
        let mut reader = ChannelReader::new(chunks, Duration::from_millis(400), &cancel);
        let result = copy_hashed(&mut reader, &mut Vec::new(), 5, 5, &mut |_, _| {}, &cancel);
        assert!(matches!(result, Err(Error::Failed(_))));
    }

    #[test]
    fn cancelling_a_stalled_download_returns_at_once() {
        let (_sender, chunks) = sync_channel(1);
        let cancel = AtomicBool::new(false);
        let mut reader = ChannelReader::new(chunks, Duration::from_secs(60), &cancel);
        let started = std::time::Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
            });
            let result = copy_hashed(&mut reader, &mut Vec::new(), 5, 5, &mut |_, _| {}, &cancel);
            assert_eq!(result, Err(Error::Cancelled));
        });
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_body_read_on_its_own_thread_arrives_whole() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let cancel = AtomicBool::new(false);
        let mut reader = ChannelReader::spawn(io::Cursor::new(body.clone()), Duration::from_secs(5), &cancel);
        let mut out = Vec::new();
        copy_hashed(&mut reader, &mut out, 0, u64::MAX, &mut |_, _| {}, &cancel).unwrap();
        assert_eq!(out, body);
    }

    #[test]
    fn a_file_changed_after_download_fails_the_recheck() {
        let dir = std::env::temp_dir().join(format!("drukhal-recheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.bin");
        std::fs::write(&file, "hello").unwrap();
        assert!(verify_file(&file, HELLO_SHA256).is_ok());
        std::fs::write(&file, "hellp").unwrap();
        assert!(verify_file(&file, HELLO_SHA256).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleaning_removes_old_download_folders_but_not_recent_ones_or_the_note() {
        let dir = std::env::temp_dir().join(format!("drukhal-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["old", "fresh"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        std::fs::write(dir.join("pending.json"), "{}").unwrap();
        std::fs::write(dir.join("setup.log"), "log").unwrap();
        let hours_ago = SystemTime::now() - Duration::from_secs(3 * 60 * 60);
        std::fs::File::open(dir.join("old")).unwrap().set_modified(hours_ago).unwrap();

        clean(&dir);

        assert!(!dir.join("old").exists());
        assert!(dir.join("fresh").exists());
        assert!(dir.join("pending.json").exists());
        assert!(dir.join("setup.log").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
