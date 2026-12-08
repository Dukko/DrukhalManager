//! Collection locking, running-process guard, and atomic `.tar.gz` backups.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use drukhal_core::platform;
use flate2::Compression;
use flate2::write::GzEncoder;

/// Advisory exclusive lock held while mutating a collection or its patch.
pub struct CollectionLock {
    _file: File,
    path: PathBuf,
}

impl Drop for CollectionLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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

    let file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&lock_path)?;
    file.try_lock().map_err(|e| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Collection `{collection_folder}` is locked by another process ({e})"),
        )
    })?;

    Ok(CollectionLock { _file: file, path: lock_path })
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

/// Creates a timestamped `.tar.gz` backup of `patch_root` in `backup_dir` atomically.
pub fn backup_patch_tarball(patch_root: &Path, folder: &str, backup_dir: &Path) -> io::Result<Option<PathBuf>> {
    if !patch_root.is_dir() {
        return Ok(None);
    }
    std::fs::create_dir_all(backup_dir)?;
    let dest = planned_backup_path(backup_dir, folder);
    let tmp = dest.with_extension("gz.tmp");
    let _ = std::fs::remove_file(&tmp);

    {
        let file = File::create(&tmp)?;
        let gz = GzEncoder::new(file, Compression::default());
        let mut tar = TarWriter::new(gz);
        tar.add_dir_recursive(patch_root, Path::new(folder))?;
        let mut gz = tar.finish()?;
        gz.try_finish()?;
        gz.get_mut().sync_all()?;
    }

    platform::rename(&tmp, &dest)?;
    Ok(Some(dest))
}

/// Moves a file from `src` to `dst`, falling back to atomic copy+rename+remove
/// if `src` and `dst` are on different filesystems.
pub fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match platform::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            let tmp = dst.with_extension("dmctl-tmp");
            std::fs::copy(src, &tmp)?;
            platform::rename(&tmp, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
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
        let (prefix, short_name) = split_tar_name(name)?;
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
        if !prefix.is_empty() {
            hdr[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        }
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

fn split_tar_name(name: &str) -> io::Result<(String, String)> {
    if name.len() <= 100 {
        return Ok((String::new(), name.to_owned()));
    }
    // Find a '/' split where prefix <= 155 and suffix <= 100.
    for (idx, _) in name.match_indices('/') {
        let prefix = &name[..idx];
        let rest = &name[idx + 1..];
        if !prefix.is_empty() && prefix.len() <= 155 && !rest.is_empty() && rest.len() <= 100 {
            return Ok((prefix.to_owned(), rest.to_owned()));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("Archive path too long for ustar header: {name}"),
    ))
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
    use std::io::Read;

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
        assert_eq!(&raw_tar[257..262], b"ustar");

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
        let err = acquire_lock_in_dir(&lock_dir, "test_col").err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        drop(held);

        // Once released, acquiring succeeds again.
        let reacquired = acquire_lock_in_dir(&lock_dir, "test_col").unwrap();
        drop(reacquired);
        let _ = std::fs::remove_dir_all(&lock_dir);
    }
}
