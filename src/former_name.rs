//! Releases up to 1.3.0 were named `status-page`. What an operator wrote for them keeps working:
//! environment variables, settings file, directories, image and container names.

use std::env::{self, VarError};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const DATA_DIR: &str = "/var/lib/twt-status";
pub(crate) const FORMER_DATA_DIR: &str = "/var/lib/status-page";

/// A `TWT_STATUS_*` variable, or else the `STATUS_PAGE_*` one it replaces.
pub(crate) fn var(name: &str) -> Result<String, VarError> {
    match env::var(name) {
        Err(VarError::NotPresent) => env::var(former_variable(name)),
        value => value,
    }
}

pub(crate) fn var_os(name: &str) -> Option<OsString> {
    env::var_os(name).or_else(|| env::var_os(former_variable(name)))
}

fn former_variable(name: &str) -> String {
    name.replacen("TWT_STATUS_", "STATUS_PAGE_", 1)
}

/// The name a container created up to 1.3.0 has where this release expects `name`.
pub(crate) fn former_container(name: &str) -> Option<String> {
    name.strip_prefix("twt-status").map(|rest| format!("status-page{rest}"))
}

/// Where a path of the standard data directory really is. Data stays under the name it was first
/// written with, even when the settings give the other one.
pub fn settle(path: &Path) -> PathBuf {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    settle_in(path, Path::new(DATA_DIR), Path::new(FORMER_DATA_DIR), &mounts)
}

fn settle_in(path: &Path, current: &Path, former: &Path, mounts: &str) -> PathBuf {
    let (named, other, rest) = if let Ok(rest) = path.strip_prefix(current) {
        (current, former, rest)
    } else if let Ok(rest) = path.strip_prefix(former) {
        (former, current, rest)
    } else {
        return path.to_owned();
    };
    let directory = if holds_data(named) {
        named
    } else if holds_data(other) {
        other
    } else if is_mounted(former, mounts) {
        // The image declares a volume for the current name, so only a mount of the former one
        // tells what the operator chose.
        former
    } else {
        named
    };
    // Joining an empty rest would add a trailing slash.
    if rest.as_os_str().is_empty() {
        directory.to_owned()
    } else {
        directory.join(rest)
    }
}

fn holds_data(directory: &Path) -> bool {
    ["status-page.sqlite3", "instance.key", "collector.json"]
        .iter()
        .any(|name| directory.join(name).exists())
}

fn is_mounted(directory: &Path, mounts: &str) -> bool {
    mounts
        .lines()
        .any(|line| line.split_ascii_whitespace().nth(4).map(Path::new) == Some(directory))
}

/// The image points `TMPDIR` at its data directory, the only place it can write to when its root is
/// read-only. Call it before any thread starts.
pub fn settle_temporary_files() {
    if env::var_os("TMPDIR").is_some_and(|directory| directory == DATA_DIR) {
        env::set_var("TMPDIR", settle(Path::new(DATA_DIR)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn former_names_follow_the_current_ones() {
        assert_eq!(
            former_variable("TWT_STATUS_TRUSTED_PROXIES"),
            "STATUS_PAGE_TRUSTED_PROXIES"
        );
        assert_eq!(former_container("twt-status").as_deref(), Some("status-page"));
        assert_eq!(
            former_container("twt-status-collector-12").as_deref(),
            Some("status-page-collector-12")
        );
        assert_eq!(former_container("monitoring"), None);
    }

    #[test]
    fn data_stays_where_it_was_written() {
        let root = tempfile::tempdir().unwrap();
        let (current, former) = (root.path().join("twt-status"), root.path().join("status-page"));
        std::fs::create_dir(&current).unwrap();
        std::fs::create_dir(&former).unwrap();
        let mount = |directory: &Path| format!("1 2 0:3 / {} rw - ext4 /dev/sda rw\n", directory.display());
        let settled = |path: &Path, mounts: &str| settle_in(path, &current, &former, mounts);

        // A new installation, with the volume its image declares.
        assert_eq!(settled(&current, &mount(&current)), current);
        // The commands of 1.3.0 on an empty volume.
        let both = mount(&current) + &mount(&former);
        assert_eq!(settled(&current, &both), former);
        assert_eq!(
            settled(&current.join("instance.key"), &both),
            former.join("instance.key")
        );

        // The volume of 1.3.0, still mounted at the former name.
        std::fs::write(former.join("status-page.sqlite3"), "").unwrap();
        assert_eq!(settled(&current, &both), former);
        assert_eq!(settled(&current.join("instance.key"), ""), former.join("instance.key"));

        // The same volume mounted at the current name, with settings that give the former one.
        std::fs::rename(former.join("status-page.sqlite3"), current.join("status-page.sqlite3")).unwrap();
        assert_eq!(settled(&former, &mount(&current)), current);
        assert_eq!(settled(&current, &both), current);

        // Both hold data: the directory the settings give.
        std::fs::write(former.join("instance.key"), "").unwrap();
        assert_eq!(settled(&former, &both), former);
        assert_eq!(settled(&current, &both), current);

        let elsewhere = root.path().join("elsewhere");
        assert_eq!(settled(&elsewhere, &both), elsewhere);
    }
}
