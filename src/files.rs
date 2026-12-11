//! File permissions for local application data.

use crate::error::{Context, Error, Result};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

pub(crate) fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(Error::Code("cannot create data directory")),
    }
    let metadata = fs::symlink_metadata(path).or_code("cannot inspect data directory")?;
    if !metadata.is_dir() || metadata.mode() & 0o777 != 0o700 || metadata.uid() != uid() {
        return Err(Error::Code("data directory must be owned by this user with mode 0700"));
    }
    Ok(())
}

pub(crate) fn open_private(path: &Path, create: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .or_code("cannot open private file")?;
    let metadata = file.metadata().or_code("cannot inspect private file")?;
    let trusted_owner = metadata.uid() == uid() || (!create && metadata.uid() == 0);
    if !metadata.is_file() || metadata.mode() & 0o077 != 0 || !trusted_owner {
        return Err(Error::Code("file must be private"));
    }
    Ok(file)
}
