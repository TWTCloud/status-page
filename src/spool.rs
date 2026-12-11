//! Bounded local spool of database writes. Each file holds the operations of
//! one tenant for one pass; it is removed only after its transaction commits.

use crate::clock;
use crate::config::{valid_slug, Config};
use crate::error::{fail, Context, Result};
use crate::files;
use crate::state::Op;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const ENTRY_LIMIT: u64 = 65_536;
const HARD_FILES: usize = 1440;
const HARD_BYTES: u64 = 16_777_216;
const PENDING: &str = ".pending-";
const ENTRY_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Entry {
    pub version: u32,
    pub tenant: String,
    pub created_at: String,
    pub id: String,
    pub ops: Vec<Op>,
}

impl Entry {
    pub fn new(tenant: &str, now: i64, ops: Vec<Op>) -> Result<Entry> {
        let hex = files::random_hex(16)?;
        let id = format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        );
        Ok(Entry {
            version: ENTRY_VERSION,
            tenant: tenant.to_owned(),
            created_at: clock::stamp(now),
            id,
            ops,
        })
    }

    pub fn file_name(&self) -> String {
        format!("{}-{}.json", self.created_at.replace(':', ""), self.id)
    }

    fn daily_keys(&self) -> BTreeSet<(&str, i64)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Daily { service, day, .. } => Some((service.as_str(), *day)),
                _ => None,
            })
            .collect()
    }

    /// Daily rows are absolute and merged with GREATEST: a newer entry with
    /// the same keys makes an older entry without transitions redundant.
    fn supersedes(&self, older: &Entry) -> bool {
        older.tenant == self.tenant
            && !older.ops.iter().any(Op::is_transition)
            && older.daily_keys().is_subset(&self.daily_keys())
    }
}

/// `YYYY-MM-DDTHHMMSSZ-xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx.json`
pub fn valid_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    if stem.len() != 18 + 1 + 36 || !stem.is_ascii() || stem.as_bytes()[18] != b'-' {
        return false;
    }
    let (time, id) = (&stem[..18], &stem[19..]);
    let time_ok = time.bytes().enumerate().all(|(i, c)| match i {
        4 | 7 => c == b'-',
        10 => c == b'T',
        17 => c == b'Z',
        _ => c.is_ascii_digit(),
    });
    let id_ok = id.bytes().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => c == b'-',
        _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
    });
    time_ok && id_ok
}

/// Committed entries, oldest first, with their total size. Interrupted
/// temporaries older than two minutes are removed; anything unexpected
/// stops the pass and is kept as evidence.
pub fn inventory(dir: &Path, config: &Config, now: i64) -> Result<(Vec<PathBuf>, u64)> {
    let mut entries = Vec::new();
    let mut total = 0u64;
    for item in fs::read_dir(dir).or_code("unreadable spool")? {
        let item = item.or_code("unreadable spool")?;
        let path = item.path();
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| crate::error::Error::new("unexpected spool file"))?;
        let info = fs::symlink_metadata(&path).or_code("unreadable spool")?;
        let owned =
            info.is_file() && info.uid() == files::uid() && info.mode() & 0o077 == 0 && info.len() <= ENTRY_LIMIT;
        if name.starts_with(PENDING) {
            if !owned {
                return fail("unsafe interrupted enqueue");
            }
            if now - info.mtime() < 120 {
                return fail("recent interrupted enqueue");
            }
            fs::remove_file(&path).or_code("cannot remove temporary")?;
            continue;
        }
        if !owned || !valid_name(&name) {
            return fail("unexpected spool file");
        }
        total += info.len();
        entries.push(path);
        if entries.len() > HARD_FILES || total > HARD_BYTES {
            return fail("hard spool limit");
        }
    }
    if entries.len() > config.spool_files || total > config.spool_bytes {
        return fail("configured spool limit");
    }
    entries.sort();
    Ok((entries, total))
}

pub fn read(path: &Path) -> Result<Entry> {
    let raw = files::read_private(path, ENTRY_LIMIT)?;
    let entry: Entry = serde_json::from_slice(&raw).or_code("corrupt spool entry")?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if entry.version != ENTRY_VERSION
        || !valid_slug(&entry.tenant)
        || clock::parse_stamp(&entry.created_at).is_none()
        || entry.file_name() != name
    {
        return fail("corrupt spool entry");
    }
    Ok(entry)
}

/// Drops entries older than `spool_age_seconds`, at most 256 per pass.
/// This is an explicit retention limit: those writes are lost.
pub fn trim(dir: &Path, config: &Config, now: i64) -> Result<usize> {
    let mut removed = 0;
    for path in inventory(dir, config, now)?.0 {
        if removed == 256 {
            break;
        }
        let created = clock::parse_stamp(&read(&path)?.created_at).or_code("corrupt spool entry")?;
        if now - created > config.spool_age_seconds {
            fs::remove_file(&path).or_code("cannot trim spool")?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn enqueue(dir: &Path, config: &Config, now: i64, entry: &Entry) -> Result<()> {
    let data = serde_json::to_vec(entry).or_code("encode spool entry")?;
    if data.len() as u64 > ENTRY_LIMIT {
        return fail("spool entry too large");
    }
    let (existing, total) = inventory(dir, config, now)?;
    let mut redundant = Vec::new();
    let mut freed = 0;
    for path in existing.iter().rev() {
        if entry.supersedes(&read(path)?) {
            freed += fs::symlink_metadata(path).or_code("unreadable spool")?.len();
            redundant.push(path);
        }
    }
    if existing.len() - redundant.len() + 1 > config.spool_files
        || total - freed + data.len() as u64 > config.spool_bytes
    {
        return fail("spool full");
    }
    files::atomic_write(dir, &entry.file_name(), &data, 0o600, PENDING)?;
    for path in redundant {
        fs::remove_file(path).or_code("cannot compact spool")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    fn daily(service: &str, day: i64, checks: u32) -> Op {
        Op::Daily {
            service: service.into(),
            day,
            checks,
            up_checks: checks,
            unknown_checks: 0,
            down_seconds: 0,
        }
    }

    #[test]
    fn names_and_round_trip() {
        let (config, dir) = testutil::spool();
        let entry = Entry::new("acme", 1_796_990_400, vec![daily("web", 0, 1)]).unwrap();
        assert!(valid_name(&entry.file_name()));
        assert!(!valid_name("2026-12-11T120000Z-zzzz.json"));
        enqueue(&dir, &config, 1_796_990_400, &entry).unwrap();
        let (files, _) = inventory(&dir, &config, 1_796_990_400).unwrap();
        assert_eq!(read(&files[0]).unwrap(), entry);
    }

    #[test]
    fn daily_only_entries_are_compacted_but_transitions_kept() {
        let (config, dir) = testutil::spool();
        let now = 1_796_990_400;
        let open = Entry::new(
            "acme",
            now,
            vec![
                Op::OutageOpen {
                    service: "web".into(),
                    started_at: now,
                },
                daily("web", 0, 1),
            ],
        )
        .unwrap();
        enqueue(&dir, &config, now, &open).unwrap();
        for n in 2..5 {
            enqueue(
                &dir,
                &config,
                now + n,
                &Entry::new("acme", now + n, vec![daily("web", 0, n as u32)]).unwrap(),
            )
            .unwrap();
        }
        enqueue(
            &dir,
            &config,
            now + 5,
            &Entry::new("other", now + 5, vec![daily("web", 0, 1)]).unwrap(),
        )
        .unwrap();
        let (files, _) = inventory(&dir, &config, now + 5).unwrap();
        let tenants: Vec<_> = files
            .iter()
            .map(|p| read(p).unwrap())
            .map(|e| (e.tenant, e.ops.len()))
            .collect();
        assert_eq!(
            tenants,
            [("acme".to_owned(), 2), ("acme".to_owned(), 1), ("other".to_owned(), 1)]
        );
        // A day rollover entry (two days) is not superseded by a one-day entry.
        enqueue(
            &dir,
            &config,
            now + 6,
            &Entry::new("acme", now + 6, vec![daily("web", 0, 9), daily("web", 86_400, 1)]).unwrap(),
        )
        .unwrap();
        enqueue(
            &dir,
            &config,
            now + 7,
            &Entry::new("acme", now + 7, vec![daily("web", 86_400, 2)]).unwrap(),
        )
        .unwrap();
        assert_eq!(inventory(&dir, &config, now + 7).unwrap().0.len(), 4);
    }

    #[test]
    fn capacity_foreign_files_and_pending_temporaries() {
        let (mut config, dir) = testutil::spool();
        config.spool_files = 1;
        let now = 1_796_990_400;
        let open = |t| {
            Entry::new(
                "acme",
                t,
                vec![Op::OutageOpen {
                    service: "web".into(),
                    started_at: t,
                }],
            )
            .unwrap()
        };
        enqueue(&dir, &config, now, &open(now)).unwrap();
        assert_eq!(
            enqueue(&dir, &config, now, &open(now + 1)).unwrap_err().code,
            "spool full"
        );
        let foreign = dir.join("foreign");
        fs::write(&foreign, "keep").unwrap();
        assert!(inventory(&dir, &config, now).is_err());
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "keep");
        fs::remove_file(&foreign).unwrap();
        let pending = dir.join(".pending-x");
        fs::write(&pending, "partial").unwrap();
        fs::set_permissions(&pending, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now as u64);
        fs::File::options()
            .write(true)
            .open(&pending)
            .unwrap()
            .set_modified(at)
            .unwrap();
        assert_eq!(
            inventory(&dir, &config, now).unwrap_err().code,
            "recent interrupted enqueue"
        );
        assert!(inventory(&dir, &config, now + 300).is_ok());
        assert!(!pending.exists());
    }

    #[test]
    fn trim_is_age_based() {
        let (config, dir) = testutil::spool();
        let now = 1_796_990_400;
        enqueue(
            &dir,
            &config,
            now,
            &Entry::new("acme", now - 86_401, vec![daily("web", 0, 1)]).unwrap(),
        )
        .unwrap();
        enqueue(
            &dir,
            &config,
            now,
            &Entry::new("acme", now, vec![daily("api", 0, 1)]).unwrap(),
        )
        .unwrap();
        assert_eq!(trim(&dir, &config, now).unwrap(), 1);
        assert_eq!(inventory(&dir, &config, now).unwrap().0.len(), 1);
    }
}
