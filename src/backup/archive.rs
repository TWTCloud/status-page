use crate::crypto::{self, Key};
use crate::error::{Context, Error, Result};
use crate::store::{OrgScope, Store};
use crate::subscribers::{sms::Gateway, VAPID_KEY_AAD};
use aws_lc_rs::digest::{self, SHA256};
use flate2::bufread::GzDecoder;
use flate2::{Compression, GzBuilder};
use rusqlite::{Connection, OpenFlags};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, TempDir};

pub(super) const MAX_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(super) const MAX_DATABASE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const KEY_PROOF: &str = "status-page database backup v1";
const BACKUP_AAD: &[u8] = b"status-page backup";

pub(super) struct Archive {
    _workspace: TempDir,
    pub path: PathBuf,
    pub size: u64,
    pub checksum: String,
}

impl Archive {
    pub async fn capture(data_dir: &Path, store: &Store, key: &Key) -> Result<Self> {
        let workspace = tempfile::tempdir_in(data_dir).or_code("cannot prepare backup directory")?;
        let snapshot = workspace.path().join("snapshot.sqlite3");
        store.backup(&snapshot).await?;
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            let mut source = File::open(&snapshot).or_code("cannot read SQLite backup")?;
            if source.metadata().or_code("cannot inspect SQLite backup")?.len() > MAX_DATABASE_BYTES {
                return Err(Error::Code("SQLite backup exceeds size limit"));
            }
            check_database(&mut source, &snapshot, &key, u32::MAX)?;
            let archive = NamedTempFile::new_in(workspace.path()).or_code("cannot create compressed backup")?;
            let proof = crypto::seal_with_aad(&key, KEY_PROOF, BACKUP_AAD)?;
            let mut extra = b"SP".to_vec();
            extra.extend_from_slice(&(proof.len() as u16).to_le_bytes());
            extra.extend_from_slice(&proof);
            let mut encoder = GzBuilder::new().extra(extra).write(
                archive.reopen().or_code("cannot open compressed backup")?,
                Compression::fast(),
            );
            io::copy(&mut source, &mut encoder).or_code("cannot compress SQLite backup")?;
            let file = encoder.finish().or_code("cannot finish compressed backup")?;
            let size = file.metadata().or_code("cannot inspect compressed backup")?.len();
            if size > MAX_ARCHIVE_BYTES {
                return Err(Error::Code("compressed backup exceeds size limit"));
            }
            let checksum = file_checksum(&mut archive.reopen().or_code("cannot read compressed backup")?)?;
            let (_, path) = archive.keep().or_code("cannot keep compressed backup")?;
            Ok(Self {
                _workspace: workspace,
                path,
                size,
                checksum,
            })
        })
        .await
        .or_code("backup preparation task failed")?
    }
}

pub(super) fn file_checksum(file: &mut File) -> Result<String> {
    let mut buffer = [0; 64 * 1024];
    let mut digest = digest::Context::new(&SHA256);
    file.rewind().or_code("cannot seek backup file")?;
    loop {
        let size = file.read(&mut buffer).or_code("cannot read backup file")?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
    }
    file.rewind().or_code("cannot seek backup file")?;
    Ok(digest_hex(digest.finish().as_ref()))
}

pub(super) fn digest_hex(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    hex
}

pub(super) fn valid_checksum(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn prepare_database(mut input: NamedTempFile, key: &Key, latest_schema: u32) -> Result<NamedTempFile> {
    let mut file = input.reopen().or_code("cannot open staged restore file")?;
    let mut magic = [0; 2];
    file.read_exact(&mut magic)
        .or_code("cannot read SQLite backup header")?;
    file.rewind().or_code("cannot seek staged restore file")?;
    if magic == [0x1f, 0x8b] {
        if file.metadata().or_code("cannot inspect staged restore file")?.len() > MAX_ARCHIVE_BYTES {
            return Err(Error::Code("compressed backup exceeds size limit"));
        }
        let mut decoder = GzDecoder::new(BufReader::new(file));
        let extra = decoder
            .header()
            .and_then(|header| header.extra())
            .ok_or(Error::Code("invalid compressed SQLite backup"))?;
        let [b'S', b'P', lo, hi, proof @ ..] = extra else {
            return Err(Error::Code("invalid compressed SQLite backup"));
        };
        if usize::from(u16::from_le_bytes([*lo, *hi])) != proof.len() {
            return Err(Error::Code("invalid compressed SQLite backup"));
        }
        let proof = crypto::open_with_aad(key, proof, BACKUP_AAD).or_code("backup does not match the instance key")?;
        if proof.expose() != KEY_PROOF {
            return Err(Error::Code("invalid SQLite backup format"));
        }
        let directory = input.path().parent().expect("temporary file has a parent");
        let mut unpacked = NamedTempFile::new_in(directory).or_code("cannot stage SQLite restore")?;
        let size = io::copy(&mut (&mut decoder).take(MAX_DATABASE_BYTES + 1), unpacked.as_file_mut())
            .or_code("cannot decompress SQLite backup")?;
        if size > MAX_DATABASE_BYTES {
            return Err(Error::Code("SQLite backup exceeds size limit"));
        }
        if !decoder
            .into_inner()
            .fill_buf()
            .or_code("cannot read compressed backup")?
            .is_empty()
        {
            return Err(Error::Code("unexpected trailing data in compressed backup"));
        }
        input = unpacked;
    }
    let path = input.path().to_owned();
    check_database(input.as_file_mut(), &path, key, latest_schema)?;
    // A restore can replay page revisions from an older database image.
    // Rotate the frozen-copy namespace before the restored file becomes active.
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.execute(
        "UPDATE setting SET value = lower(hex(randomblob(16))) WHERE key = 'snapshot_epoch'",
        [],
    )?;
    drop(conn);
    input.as_file().sync_all().or_code("cannot sync restored SQLite file")?;
    Ok(input)
}

fn check_database(file: &mut File, path: &Path, key: &Key, latest_schema: u32) -> Result<()> {
    let mut header = [0; 20];
    file.rewind().or_code("cannot seek SQLite backup")?;
    file.read_exact(&mut header).or_code("invalid SQLite backup header")?;
    file.rewind().or_code("cannot seek SQLite backup")?;
    if &header[..16] != b"SQLite format 3\0" || header[18..] != [1, 1] {
        return Err(Error::Code("SQLite backup must be a standalone database"));
    }
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    let version = connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    if !(1..=i64::from(latest_schema)).contains(&version) {
        return Err(Error::Code("unsupported SQLite backup schema"));
    }
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" || connection.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(Error::Code("SQLite backup integrity check failed"));
    }
    connection.prepare("SELECT key, value FROM setting")?;
    connection.prepare("SELECT id, slug FROM organization")?;
    // Phase 1 binds encrypted monitor specs and notification configuration to their organisation.
    for (query, purpose) in [
        ("SELECT org_id, spec FROM monitor", b'm'),
        ("SELECT org_id, config FROM notification", b'n'),
    ] {
        let mut statement = connection.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let org_id: i64 = row.get(0)?;
            let encrypted: Vec<u8> = row.get(1)?;
            let mut aad = [purpose; 9];
            aad[1..].copy_from_slice(&org_id.to_be_bytes());
            crypto::open_with_aad(key, &encrypted, &aad).or_code("backup does not match the instance key")?;
        }
    }
    if version >= crate::platform_settings::SCHEMA_VERSION {
        crate::platform_settings::check_backup(&connection, key)?;
    }
    if version >= 35 {
        let mut statement = connection.prepare("SELECT private_key FROM browser_push_key")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let encrypted: Vec<u8> = row.get(0)?;
            crypto::open_with_aad(key, &encrypted, VAPID_KEY_AAD).or_code("backup does not match the instance key")?;
        }
    }
    if version >= 36 {
        let mut statement = connection.prepare("SELECT org_id FROM sms_gateway")?;
        for org_id in statement.query_map([], |row| row.get(0))? {
            Gateway::load(&connection, OrgScope { org_id: org_id? }, key)
                .or_code("backup does not match the instance key")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{rand, signature};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    #[tokio::test]
    async fn raw_restore_checks_browser_and_sms_secrets() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let store = Store::open(&data).await.unwrap();
        let raw = directory.path().join("backup.sqlite3");
        store.backup(&raw).await.unwrap();
        let check =
            |path: &Path, key: &Key| check_database(&mut File::open(path).unwrap(), path, key, Store::SCHEMA_VERSION);
        let key = Key::from_bytes(&[1; 32]);
        let wrong_key = Key::from_bytes(&[2; 32]);
        for before in ["before-0035.sqlite3", "before-0036.sqlite3"] {
            check(&data.join(before), &key).unwrap();
        }

        let connection = Connection::open(&raw).unwrap();
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rand::SystemRandom::new(),
        )
        .unwrap();
        let browser = crypto::seal_with_aad(
            &key,
            &URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
            b"page-subscriber:vapid:v1",
        )
        .unwrap();
        connection
            .execute(
                "INSERT INTO browser_push_key (id, private_key) VALUES (1, ?1)",
                [browser],
            )
            .unwrap();
        check(&raw, &key).unwrap();
        let browser = check(&raw, &wrong_key);

        connection.execute("DELETE FROM browser_push_key", []).unwrap();
        let settings = r#"{"url":"https://sms.example/","country_prefixes":["+33"],"daily_limit":5,"recipient_field":"to","message_field":"text","idempotency_header":"idempotency-key"}"#;
        let sms = crypto::seal_with_aad(&key, "SMS secret", b"sms:gateway:v1:1:https://sms.example/").unwrap();
        connection
            .execute(
                "INSERT INTO sms_gateway (org_id, settings, secret) VALUES (1, ?1, ?2)",
                rusqlite::params![settings, sms],
            )
            .unwrap();
        check(&raw, &key).unwrap();
        let sms = check(&raw, &wrong_key);

        let rejected = Err(Error::Code("backup does not match the instance key"));
        assert_eq!(
            (browser, sms),
            (rejected.clone(), rejected),
            "VAPID and SMS respectively"
        );
    }
}
