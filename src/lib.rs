//! Multi-tenant status page: a collector (`collect-once`, `collect`), a read-only JSON
//! server (`serve`) and PostgreSQL storage for history.

pub mod clock;
pub mod config;
pub mod db;
pub mod error;
pub mod files;
pub mod probe;
pub mod publish;
pub mod run;
pub mod schedule;
pub mod serve;
pub mod source;
pub mod spool;
pub mod state;
pub mod tls;

#[cfg(test)]
pub mod testutil {
    use crate::config::Config;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};

    /// Private temporary directory (mode 0700), left for the OS to clean.
    pub fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("status-page-test-{}", crate::files::random_hex(8).unwrap()));
        std::fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        path.canonicalize().unwrap()
    }

    /// The example configuration, enabled, with directories under `root`.
    pub fn config(root: &Path) -> Config {
        let mut config = crate::config::tests::example();
        config.enabled = true;
        config.database_cert_sha256 = "a".repeat(64);
        config.state_dir = root.join("state");
        config.public_dir = root.join("public");
        config.validate().unwrap();
        config
    }

    pub fn spool() -> (Config, PathBuf) {
        let root = temp_dir();
        let config = config(&root);
        crate::files::private_dir(&config.state_dir).unwrap();
        crate::files::private_dir(&config.spool_dir()).unwrap();
        let spool = config.spool_dir();
        (config, spool)
    }
}
