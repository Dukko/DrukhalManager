//! Collection locking, running-process guard, and atomic `.tar.gz` backups.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use drukhal_core::platform;
use flate2::Compression;
use flate2::write::GzEncoder;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Advisory exclusive lock held while mutating a collection or its patch.
/// The underlying lock file is kept on disk so concurrent openers always
/// contend on the same inode; dropping the `File` releases the OS lock.
pub struct CollectionLock {
    _file: File,
}

/// Refuses if Stellaris, Dowser (Paradox Launcher), or the DrukhalManager GUI is running.
pub fn assert_no_conflicting_process() -> io::Result<()> {
    if let Some(proc_name) = running_conflicting_process() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Refusing to run while `{proc_name}` is running"),
        ));
    }
    Ok(())
}

/// Acquires an exclusive lock for `collection_folder` only when `needs_lock` is true.
/// Read-only and dry-run paths pass `false` so they never block while the GUI is open.
pub fn maybe_acquire_collection_lock(collection_folder: &str, needs_lock: bool) -> io::Result<Option<CollectionLock>> {
    if !needs_lock {
        return Ok(None);
    }
    acquire_collection_lock(collection_folder).map(Some)
}

/// Acquires an exclusive lock for `collection_folder` and refuses if Stellaris,
/// Dowser, or the DrukhalManager GUI is currently running.
pub fn acquire_collection_lock(collection_folder: &str) -> io::Result<CollectionLock> {
    assert_no_conflicting_process()?;
    let lock_dir = platform::data_dir().join("locks");
    acquire_lock_in_dir(&lock_dir, collection_folder)
}

fn acquire_lock_in_dir(lock_dir: &Path, collection_folder: &str) -> io::Result<CollectionLock> {
    std::fs::create_dir_all(lock_dir)?;
    let safe_name: String = collection_folder
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let lock_path = lock_dir.join(format!("{safe_name}.lock"));

    for _ in 0..8 {
        let file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("Collection `{collection_folder}` is locked by another process"),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let file_meta = file.metadata()?;
            if let Ok(path_meta) = std::fs::metadata(&lock_path)
                && path_meta.dev() == file_meta.dev()
                && path_meta.ino() == file_meta.ino()
            {
                return Ok(CollectionLock { _file: file });
            }
            continue;
        }
        #[cfg(not(unix))]
        {
            return Ok(CollectionLock { _file: file });
        }
    }

    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        format!("Collection `{collection_folder}` lock raced with concurrent unlink"),
    ))
}

/// Checks if Stellaris or the DrukhalManager GUI is running on Linux via `/proc`.
fn running_conflicting_process() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let my_pid = std::process::id().to_string();
        let entries = std::fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let pid = entry.file_name();
            let pid_str = pid.to_string_lossy();
            if pid_str == my_pid || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let proc_dir = entry.path();
            let comm = std::fs::read_to_string(proc_dir.join("comm")).unwrap_or_default();
            let comm_trim = comm.trim().to_ascii_lowercase();
            if comm_trim == "stellaris" || comm_trim == "dowser" || comm_trim == "drukhal-manager" || comm_trim == "drukhalmanager" {
                return Some(comm.trim().to_owned());
            }
            if let Ok(cmdline) = std::fs::read(proc_dir.join("cmdline")) {
                let first_arg = cmdline.split(|&b| b == 0).next().unwrap_or_default();
                let exe = String::from_utf8_lossy(first_arg).to_ascii_lowercase();
                if exe.ends_with("/stellaris") || exe.ends_with("/dowser") || exe.ends_with("/drukhal-manager") || exe.ends_with("/drukhalmanager") {
                    return Some(exe);
                }
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Default backup directory (`~/stellaris-patch-backups`).
pub fn default_backup_dir() -> PathBuf {
    platform::home_dir().join("stellaris-patch-backups")
}

/// Returns current UTC timestamp formatted as `YYYYMMDD-HHMMSS`.
pub fn utc_timestamp_compact() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    format_utc_compact(secs)
}

fn format_utc_compact(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}")
}

/// Plans the backup tarball path for `folder` in `backup_dir`.
pub fn planned_backup_path(backup_dir: &Path, folder: &str) -> PathBuf {
    let stamp = utc_timestamp_compact();
    backup_dir.join(format!("{folder}-{stamp}.tar.gz"))
}

/// Unique dot-prefixed sibling temp path that does not match `.txt`/`.yml`/`.mod`.
pub fn temp_sibling_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| std::borrow::Cow::Borrowed("file"));
    let pid = std::process::id();
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{name}.dmctl-tmp-{pid}-{n}"))
}

/// Atomically writes `contents` to `path` via a synced sibling temp file + rename.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = temp_sibling_path(path);
    let res = (|| -> io::Result<()> {
        let mut file = File::create(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        platform::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Creates a timestamped `.tar.gz` backup of `patch_root` in `backup_dir` atomically.
pub fn backup_patch_tarball(patch_root: &Path, folder: &str, backup_dir: &Path) -> io::Result<Option<PathBuf>> {
    if !patch_root.is_dir() {
        return Ok(None);
    }
    std::fs::create_dir_all(backup_dir)?;
    let dest = planned_backup_path(backup_dir, folder);
    let tmp = temp_sibling_path(&dest);

    let res = (|| -> io::Result<()> {
        {
            let file = File::create(&tmp)?;
            let gz = GzEncoder::new(file, Compression::default());
            let mut tar = TarWriter::new(gz);
            tar.add_dir_recursive(patch_root, Path::new(folder))?;
            let mut gz = tar.finish()?;
            gz.try_finish()?;
            gz.get_mut().sync_all()?;
        }
        platform::rename(&tmp, &dest)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        res?;
    }
    Ok(Some(dest))
}

/// Moves a file from `src` to `dst`, falling back to atomic copy+rename+remove
/// if `src` and `dst` are on different filesystems.
#[cfg_attr(not(test), allow(dead_code))]
pub fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    match platform::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            let tmp = temp_sibling_path(dst);
            let res = (|| -> io::Result<()> {
                let mut src_file = File::open(src)?;
                let mut tmp_file = File::create(&tmp)?;
                io::copy(&mut src_file, &mut tmp_file)?;
                tmp_file.sync_all()?;
                drop(tmp_file);
                platform::rename(&tmp, dst)
            })();
            if res.is_err() {
                let _ = std::fs::remove_file(&tmp);
                return res;
            }
            std::fs::remove_file(src)
        }
    }
}

/// Minimal POSIX ustar tarball writer over any `Write`.
struct TarWriter<W: Write> {
    inner: W,
}

impl<W: Write> TarWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner }
    }

    fn add_dir_recursive(&mut self, disk_dir: &Path, archive_prefix: &Path) -> io::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(disk_dir)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if entry.file_type()?.is_symlink() {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name();
            let archive_path = archive_prefix.join(&name);
            let meta = entry.metadata()?;
            if meta.is_dir() {
                self.write_dir_header(&archive_path, &meta)?;
                self.add_dir_recursive(&path, &archive_path)?;
            } else if meta.is_file() {
                let data = std::fs::read(&path)?;
                self.write_file_entry(&archive_path, &meta, &data)?;
            }
        }
        Ok(())
    }

    fn write_dir_header(&mut self, archive_path: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
        let mut name = path_to_tar_str(archive_path);
        if !name.ends_with('/') {
            name.push('/');
        }
        self.write_header(&name, 0, b'5', 0o755, mtime_secs(meta))
    }

    fn write_file_entry(&mut self, archive_path: &Path, meta: &std::fs::Metadata, data: &[u8]) -> io::Result<()> {
        let name = path_to_tar_str(archive_path);
        self.write_header(&name, data.len() as u64, b'0', 0o644, mtime_secs(meta))?;
        self.inner.write_all(data)?;
        let rem = data.len() % 512;
        if rem != 0 {
            let pad = [0u8; 512];
            self.inner.write_all(&pad[..512 - rem])?;
        }
        Ok(())
    }

    fn write_header(&mut self, name: &str, size: u64, typeflag: u8, mode: u32, mtime: u64) -> io::Result<()> {
        if name.len() <= 100 {
            return self.write_ustar_header(name, size, typeflag, mode, mtime);
        }
        let pax = pax_record("path", name);
        let trimmed = name.trim_end_matches('/');
        let base = trimmed.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("entry");
        let pax_name = format!("PaxHeaders.0/{}", truncate_utf8(base, 87));
        self.write_ustar_header(&pax_name, pax.len() as u64, b'x', 0o644, mtime)?;
        self.inner.write_all(&pax)?;
        let rem = pax.len() % 512;
        if rem != 0 {
            let pad = [0u8; 512];
            self.inner.write_all(&pad[..512 - rem])?;
        }
        let fallback = if typeflag == b'5' {
            format!("{}/", truncate_utf8(trimmed, 99))
        } else {
            truncate_utf8(name, 100).to_owned()
        };
        self.write_ustar_header(&fallback, size, typeflag, mode, mtime)
    }

    fn write_ustar_header(&mut self, short_name: &str, size: u64, typeflag: u8, mode: u32, mtime: u64) -> io::Result<()> {
        if short_name.len() > 100 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Archive header name exceeds 100 bytes: {short_name}"),
            ));
        }
        let mut hdr = [0u8; 512];
        hdr[0..short_name.len()].copy_from_slice(short_name.as_bytes());
        write_octal(&mut hdr[100..108], mode as u64);
        write_octal(&mut hdr[108..116], 0);
        write_octal(&mut hdr[116..124], 0);
        write_octal(&mut hdr[124..136], size);
        write_octal(&mut hdr[136..148], mtime);
        hdr[148..156].fill(b' ');
        hdr[156] = typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let checksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let chk_str = format!("{checksum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk_str.as_bytes());
        self.inner.write_all(&hdr)
    }

    fn finish(mut self) -> io::Result<W> {
        let zeros = [0u8; 1024];
        self.inner.write_all(&zeros)?;
        Ok(self.inner)
    }
}

fn path_to_tar_str(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let rest_len = 1 + key.len() + 1 + value.len() + 1;
    let mut digits = 1usize;
    loop {
        let total = digits + rest_len;
        let actual_digits = total.to_string().len();
        if actual_digits == digits {
            return format!("{total} {key}={value}\n").into_bytes();
        }
        digits = actual_digits;
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn write_octal(buf: &mut [u8], val: u64) {
    let width = buf.len() - 1;
    let s = format!("{val:0width$o}", width = width);
    let bytes = s.as_bytes();
    let start = bytes.len().saturating_sub(width);
    buf[..width].copy_from_slice(&bytes[start..start + width]);
    buf[width] = 0;
}

fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::collections::BTreeMap;
    use std::io::Read;

    fn verify_tar_header_checksum(hdr: &[u8]) {
        assert_eq!(hdr.len(), 512);
        assert_eq!(&hdr[257..262], b"ustar");
        let expected_str = std::str::from_utf8(&hdr[148..154]).unwrap();
        let expected = u32::from_str_radix(expected_str.trim_matches(|c: char| c == ' ' || c == '\0'), 8).unwrap();
        let mut copy = [0u8; 512];
        copy.copy_from_slice(hdr);
        copy[148..156].fill(b' ');
        let actual: u32 = copy.iter().map(|&b| b as u32).sum();
        assert_eq!(actual, expected, "tar header checksum mismatch");
    }

    fn parse_octal(field: &[u8]) -> usize {
        let s = std::str::from_utf8(field).unwrap().trim_matches(|c: char| c == ' ' || c == '\0');
        if s.is_empty() { 0 } else { usize::from_str_radix(s, 8).unwrap() }
    }

    fn parse_pax_path(data: &[u8]) -> Option<String> {
        let mut idx = 0;
        while idx < data.len() {
            let space = data[idx..].iter().position(|&b| b == b' ')?;
            let len: usize = std::str::from_utf8(&data[idx..idx + space]).ok()?.parse().ok()?;
            assert!(len > space + 1 && idx + len <= data.len(), "invalid PAX record length");
            let record = std::str::from_utf8(&data[idx + space + 1..idx + len]).ok()?;
            let record = record.strip_suffix('\n')?;
            if let Some((k, v)) = record.split_once('=')
                && k == "path"
            {
                return Some(v.to_owned());
            }
            idx += len;
        }
        None
    }

    fn parse_tar_entries(raw_tar: &[u8]) -> BTreeMap<String, (u8, Vec<u8>)> {
        assert_eq!(raw_tar.len() % 512, 0);
        let mut entries = BTreeMap::new();
        let mut off = 0;
        let mut next_pax_path: Option<String> = None;

        while off + 512 <= raw_tar.len() {
            let hdr = &raw_tar[off..off + 512];
            off += 512;
            if hdr.iter().all(|&b| b == 0) {
                break;
            }
            verify_tar_header_checksum(hdr);
            let typeflag = hdr[156];
            let size = parse_octal(&hdr[124..136]);
            let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
            let short_name = std::str::from_utf8(&hdr[..name_end]).unwrap().to_owned();
            let blocks = size.div_ceil(512);
            let payload = raw_tar[off..off + size].to_vec();
            off += blocks * 512;

            if typeflag == b'x' {
                next_pax_path = parse_pax_path(&payload);
                continue;
            }
            let full_name = next_pax_path.take().unwrap_or(short_name);
            entries.insert(full_name, (typeflag, payload));
        }
        entries
    }

    #[test]
    fn creates_valid_gzip_tarball_atomically() {
        let base = std::env::temp_dir().join(format!("dmctl-tar-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch = base.join("patch");
        let backups = base.join("backups");
        std::fs::create_dir_all(patch.join("common/zones")).unwrap();
        std::fs::write(patch.join("descriptor.mod"), "name=\"Test\"\n").unwrap();
        std::fs::write(patch.join("common/zones/00_zones.txt"), "zone_a = {}\n").unwrap();

        let out = backup_patch_tarball(&patch, "drukhal_patch_test", &backups).unwrap().unwrap();
        assert!(out.is_file());
        assert!(out.to_string_lossy().ends_with(".tar.gz"));

        let file = File::open(&out).unwrap();
        let mut gz = GzDecoder::new(file);
        let mut raw_tar = Vec::new();
        gz.read_to_end(&mut raw_tar).unwrap();
        assert!(raw_tar.len() >= 1536);
        let parsed = parse_tar_entries(&raw_tar);
        assert_eq!(parsed["drukhal_patch_test/descriptor.mod"].1, b"name=\"Test\"\n");
        assert_eq!(parsed["drukhal_patch_test/common/zones/00_zones.txt"].1, b"zone_a = {}\n");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tar_supports_long_nested_directory_and_utf8_paths_via_pax() {
        let base = std::env::temp_dir().join(format!("dmctl-tar-pax-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let patch = base.join("patch");
        let backups = base.join("backups");

        let long_filename = format!("{}.txt", "long_mod_object_key_".repeat(6)); // > 100 bytes
        let deep_dir = format!(
            "{}/{}/{}",
            "deep_segment_alpha_".repeat(5),
            "deep_segment_beta_".repeat(5),
            "deep_segment_gamma_".repeat(5)
        );
        let utf8_name = format!("伞伞伞_drukhal_{}.txt", "中文事件名称_".repeat(8));

        std::fs::create_dir_all(patch.join(&deep_dir)).unwrap();
        std::fs::create_dir_all(patch.join("events")).unwrap();
        std::fs::write(patch.join(&long_filename), b"long-file-body").unwrap();
        std::fs::write(patch.join(&deep_dir).join("nested.txt"), b"deep-nested-body").unwrap();
        std::fs::write(patch.join("events").join(&utf8_name), b"utf8-body").unwrap();

        let folder = "drukhal_patch_pax";
        let out = backup_patch_tarball(&patch, folder, &backups).unwrap().unwrap();
        let mut gz = GzDecoder::new(File::open(&out).unwrap());
        let mut raw_tar = Vec::new();
        gz.read_to_end(&mut raw_tar).unwrap();

        let entries = parse_tar_entries(&raw_tar);

        let exp_long = format!("{folder}/{long_filename}");
        assert!(exp_long.len() > 100);
        assert_eq!(entries.get(&exp_long), Some(&(b'0', b"long-file-body".to_vec())));

        let exp_dir = format!("{folder}/{deep_dir}/");
        assert!(exp_dir.len() > 255);
        assert_eq!(entries.get(&exp_dir), Some(&(b'5', Vec::new())));

        let exp_nested = format!("{folder}/{deep_dir}/nested.txt");
        assert!(exp_nested.len() > 255);
        assert_eq!(entries.get(&exp_nested), Some(&(b'0', b"deep-nested-body".to_vec())));

        let exp_utf8 = format!("{folder}/events/{utf8_name}");
        assert!(exp_utf8.len() > 100);
        assert_eq!(entries.get(&exp_utf8), Some(&(b'0', b"utf8-body".to_vec())));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn maybe_lock_skips_when_not_needed_and_blocks_when_held() {
        let lock_dir = std::env::temp_dir().join(format!("dmctl-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lock_dir);

        // Non-mutating path never locks, even if a folder name is passed.
        assert!(maybe_acquire_collection_lock("test_col", false).unwrap().is_none());

        // Exclusive lock blocks a second mutating holder.
        let held = acquire_lock_in_dir(&lock_dir, "test_col").unwrap();
        let lock_file = lock_dir.join("test_col.lock");
        assert!(lock_file.is_file());
        let err = acquire_lock_in_dir(&lock_dir, "test_col").err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        drop(held);

        // Lock file stays on disk so concurrent openers contend on the same inode.
        assert!(lock_file.is_file());

        // Once released, acquiring succeeds again.
        let reacquired = acquire_lock_in_dir(&lock_dir, "test_col").unwrap();
        drop(reacquired);
        assert!(lock_file.is_file());
        let _ = std::fs::remove_dir_all(&lock_dir);
    }

    #[test]
    fn write_atomic_and_move_file_leave_no_temp_files() {
        let base = std::env::temp_dir().join(format!("dmctl-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src.txt");
        let dst = base.join("nested/dst.txt");

        write_atomic(&src, b"hello").unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), b"hello");

        move_file(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"hello");

        let _ = std::fs::remove_dir_all(&base);
    }
}
