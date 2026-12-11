//! Private file checks, exclusive lock and atomic writes.

use crate::error::{fail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

pub fn set_umask(mask: u32) {
    // SAFETY: umask only replaces the process file mode creation mask.
    unsafe {
        libc::umask(mask as libc::mode_t);
    }
}

fn open_nofollow(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .or_code("unreadable file")
}

fn read_bounded(mut file: File, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut data)
        .or_code("unreadable file")?;
    if data.len() as u64 > limit {
        return fail("file too large");
    }
    Ok(data)
}

/// Regular file, not a symlink, at most `limit` bytes, owned by root or by
/// this account, and writable by nobody else.
pub fn read_private(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = open_nofollow(path)?;
    let info = file.metadata().or_code("unreadable file")?;
    if !info.is_file() || info.len() > limit || info.mode() & 0o022 != 0 || (info.uid() != 0 && info.uid() != uid()) {
        return fail("unsafe private file");
    }
    read_bounded(file, limit)
}

/// Same as `read_private`, and also unreadable by group and others.
pub fn read_credential(path: &Path) -> Result<Vec<u8>> {
    let info = fs::symlink_metadata(path).or_code("unreadable credential")?;
    if info.mode() & 0o077 != 0 {
        return fail("credential readable by another user");
    }
    read_private(path, 8192)
}

/// Regular file inside a checked directory, read without following links.
pub fn read_public(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = open_nofollow(path)?;
    let info = file.metadata().or_code("unreadable file")?;
    if !info.is_file() || info.len() > limit {
        return fail("unexpected public file");
    }
    read_bounded(file, limit)
}

fn ensure_dir(path: &Path, mode: u32) -> Result<()> {
    match fs::DirBuilder::new().mode(mode).create(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(mode)).or_code("directory mode")?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return fail("cannot create directory"),
    }
    Ok(())
}

/// Directory owned by this account with exactly mode 0700.
pub fn private_dir(path: &Path) -> Result<()> {
    ensure_dir(path, 0o700)?;
    let info = fs::symlink_metadata(path).or_code("unsafe directory")?;
    if !info.is_dir() || info.mode() & 0o777 != 0o700 || info.uid() != uid() {
        return fail("unsafe state directory");
    }
    Ok(())
}

/// Directory owned by this account and writable by nobody else.
pub fn public_dir(path: &Path, create: bool) -> Result<()> {
    if create {
        ensure_dir(path, 0o755)?;
    }
    let info = fs::symlink_metadata(path).or_code("missing public directory")?;
    if !info.is_dir() || info.mode() & 0o022 != 0 || info.uid() != uid() {
        return fail("unsafe public directory");
    }
    Ok(())
}

pub fn random_hex(bytes: usize) -> Result<String> {
    use aws_lc_rs::rand::SecureRandom;
    let mut buffer = vec![0u8; bytes];
    aws_lc_rs::rand::SystemRandom::new()
        .fill(&mut buffer)
        .or_code("random source")?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir).and_then(|d| d.sync_all()).or_code("directory sync")
}

/// Write to a fresh temporary in the same directory, fsync, set the final
/// mode, then rename over `name`. Readers see the old or the new file only.
pub fn atomic_write(dir: &Path, name: &str, data: &[u8], mode: u32, temp_prefix: &str) -> Result<PathBuf> {
    let temp = dir.join(format!("{temp_prefix}{}", random_hex(8)?));
    let target = dir.join(name);
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .or_code("cannot create temporary")?;
        file.write_all(data).or_code("write failed")?;
        file.sync_all().or_code("sync failed")?;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .or_code("file mode")?;
        drop(file);
        fs::rename(&temp, &target).or_code("rename failed")?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map(|_| target)
}

/// Held for one collection; a second concurrent run fails immediately.
#[derive(Debug)]
pub struct Lock {
    _file: File,
}

impl Lock {
    pub fn acquire(path: &Path) -> Result<Lock> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .or_code("unsafe lock")?;
        let info = file.metadata().or_code("unsafe lock")?;
        if !info.is_file() || info.uid() != uid() || info.mode() & 0o777 != 0o600 {
            return fail("unsafe lock");
        }
        file.try_lock().or_code("collector already running")?;
        Ok(Lock { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn private_file_rules() {
        let dir = temp_dir();
        let file = dir.join("config.json");
        fs::write(&file, b"{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(read_private(&file, 10).unwrap(), b"{}");
        assert!(read_private(&file, 1).is_err());
        assert!(read_credential(&file).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_private(&file, 10).is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_private(&link, 10).is_err());
        assert!(read_public(&link, 10).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn atomic_write_and_lock() {
        let dir = temp_dir();
        atomic_write(&dir, "a.json", b"1", 0o644, ".tmp-").unwrap();
        atomic_write(&dir, "a.json", b"2", 0o644, ".tmp-").unwrap();
        assert_eq!(fs::read(dir.join("a.json")).unwrap(), b"2");
        assert_eq!(fs::metadata(dir.join("a.json")).unwrap().mode() & 0o777, 0o644);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let lock = Lock::acquire(&dir.join(".lock")).unwrap();
        assert_eq!(
            Lock::acquire(&dir.join(".lock")).unwrap_err().code,
            "collector already running"
        );
        drop(lock);
        Lock::acquire(&dir.join(".lock")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_directory_mode_is_exact() {
        let dir = temp_dir();
        let state = dir.join("state");
        private_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(private_dir(&state).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
