use super::archive::{file_checksum, prepare_database, valid_checksum, MAX_DATABASE_BYTES};
use super::S3Storage;
use crate::crypto::Key;
use crate::error::{Context, Error, Result};
use crate::files;
use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;

const DB_NAME: &str = "status-page.sqlite3";
const SIDECARS: [&str; 3] = [
    "status-page.sqlite3-wal",
    "status-page.sqlite3-shm",
    "status-page.sqlite3-journal",
];

/// Keep this guard alive while any Store user from this entry point can access the database.
/// Every server and database-opening CLI command takes it before calling Store::open.
#[must_use = "keep the database guard for the lifetime of the database users"]
pub struct DatabaseGuard {
    _lock: File,
}

pub fn lock_database(data_dir: &Path) -> Result<DatabaseGuard> {
    files::private_dir(data_dir)?;
    let lock = files::open_private(&data_dir.join(".database-lock"), true)?;
    lock.try_lock_shared()
        .or_code("database is locked for offline restore")?;
    Ok(DatabaseGuard { _lock: lock })
}

pub enum RestoreSource<'a> {
    File { path: &'a Path, sha256: &'a str },
    Object { storage: &'a S3Storage, key: &'a str },
}

#[derive(Debug)]
pub struct RestoreReport {
    pub safety_copy: Option<PathBuf>,
    /// Whether the directory sync after the atomic rename succeeded.
    pub directory_synced: bool,
}

/// Replace an offline database. Supply the latest schema version embedded in Store's migrations.
pub async fn restore(
    data_dir: &Path,
    key_file: &Path,
    latest_schema: u32,
    source: RestoreSource<'_>,
) -> Result<RestoreReport> {
    files::private_dir(data_dir)?;
    let database_lock = files::open_private(&data_dir.join(".database-lock"), true)?;
    database_lock
        .try_lock()
        .or_code("database is in use, stop the service before restoring")?;
    let migration_lock = files::open_private(&data_dir.join(".migration-lock"), true)?;
    migration_lock.try_lock().or_code("database migration is in progress")?;
    let key = Key::load(key_file)?;
    let stage = tempfile::tempdir_in(data_dir).or_code("cannot create private restore directory")?;
    let input = match source {
        RestoreSource::File { path, sha256 } => {
            if !valid_checksum(sha256) {
                return Err(Error::Code("invalid restore checksum"));
            }
            let path = path.to_owned();
            let sha256 = sha256.to_owned();
            let dir = stage.path().to_owned();
            tokio::task::spawn_blocking(move || stage_local(&dir, &path, &sha256))
                .await
                .or_code("local restore staging task failed")??
        }
        RestoreSource::Object { storage, key } => {
            let input = NamedTempFile::new_in(stage.path()).or_code("cannot create private restore file")?;
            let file = input.reopen().or_code("cannot open private restore file")?;
            let mut output = tokio::fs::File::from_std(file);
            storage.download_verified(key, &mut output).await?;
            input
        }
    };
    let data_dir = data_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        // Hold both locks and the staging directory even if the caller is cancelled.
        let _guards = (database_lock, migration_lock, stage);
        let staged = prepare_database(input, &key, latest_schema)?;
        install(&data_dir, staged)
    })
    .await
    .or_code("restore installation task failed")?
}

fn stage_local(directory: &Path, path: &Path, expected: &str) -> Result<NamedTempFile> {
    let source = files::open_private(path, false)?;
    let mut stage = NamedTempFile::new_in(directory).or_code("cannot create private restore file")?;
    let size =
        io::copy(&mut source.take(MAX_DATABASE_BYTES + 1), stage.as_file_mut()).or_code("cannot stage restore file")?;
    if size > MAX_DATABASE_BYTES {
        return Err(Error::Code("restore file exceeds size limit"));
    }
    if file_checksum(stage.as_file_mut())? != expected {
        return Err(Error::Code("restore checksum mismatch"));
    }
    Ok(stage)
}

fn install(data_dir: &Path, staged: NamedTempFile) -> Result<RestoreReport> {
    let directory = File::open(data_dir).or_code("cannot open data directory")?;
    let path = data_dir.join(DB_NAME);
    let mut existing = match fs::symlink_metadata(&path) {
        Ok(info) if info.is_file() && info.mode() & 0o077 == 0 && info.uid() == files::uid() => {
            check_sidecars(data_dir, true)?;
            let connection = lock_live_database(&path)?;
            let file = files::open_private(&path, false)?;
            Some(OfflineDatabase {
                _connection: connection,
                file,
            })
        }
        Ok(_) => return Err(Error::Code("active database file must be private")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(Error::Code("cannot inspect active database")),
    };
    check_sidecars(data_dir, false)?;
    let safety_copy = if let Some(database) = existing.as_mut() {
        Some(save_previous(&mut database.file, data_dir)?)
    } else {
        None
    };
    directory.sync_all().or_code("cannot sync pre-restore data directory")?;
    staged
        .persist(&path)
        .or_code("cannot atomically replace SQLite database")?;
    // The rename is the commit point. If syncing it fails, report the installed file and safety copy.
    let directory_synced = directory.sync_all().is_ok();
    drop(existing);
    Ok(RestoreReport {
        safety_copy,
        directory_synced,
    })
}

struct OfflineDatabase {
    // Drop the SQLite connection first. Closing another descriptor to the same file can release
    // SQLite's process-scoped advisory locks on Unix.
    _connection: Connection,
    file: File,
}

fn lock_live_database(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.busy_timeout(Duration::ZERO)?;
    // Let SQLite recover committed WAL pages and remove the transition journal in normal locking mode.
    connection
        .query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))
        .or_code("database is in use or its WAL cannot be checkpointed")?;
    connection
        .execute_batch("BEGIN EXCLUSIVE")
        .or_code("database is in use")?;
    let mode: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if mode != "delete" {
        return Err(Error::Code("database is in use or its WAL cannot be checkpointed"));
    }
    Ok(connection)
}

fn check_sidecars(directory: &Path, before_recovery: bool) -> Result<()> {
    for name in SIDECARS {
        match fs::symlink_metadata(directory.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(info) if before_recovery && info.is_file() => {}
            Ok(_) if before_recovery => return Err(Error::Code("invalid SQLite sidecar")),
            Ok(_) => return Err(Error::Code("SQLite sidecar remains after offline recovery")),
            Err(_) => return Err(Error::Code("cannot inspect SQLite sidecar")),
        }
    }
    Ok(())
}

fn save_previous(source: &mut File, directory: &Path) -> Result<PathBuf> {
    let mut copy = tempfile::Builder::new()
        .prefix("before-restore-")
        .suffix(".sqlite3")
        .tempfile_in(directory)
        .or_code("cannot create pre-restore copy")?;
    io::copy(source, copy.as_file_mut()).or_code("cannot save pre-restore copy")?;
    copy.as_file().sync_all().or_code("cannot sync pre-restore copy")?;
    let (_, path) = copy.keep().or_code("cannot keep pre-restore copy")?;
    Ok(path)
}
