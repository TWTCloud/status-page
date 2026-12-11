//! Where the configuration comes from. Today: a private JSON file. A future
//! database or API source only has to produce the same validated `Config`.

use crate::config::Config;
use crate::error::{Context, Result};
use crate::files;
use std::path::Path;

pub const CONFIG_LIMIT: u64 = 262_144;

pub fn from_json(raw: &[u8]) -> Result<Config> {
    let config: Config = serde_json::from_slice(raw).or_code("invalid configuration")?;
    config.validate()?;
    Ok(config)
}

/// The file must be private (see `files::read_private`).
pub fn load_file(path: &Path) -> Result<Config> {
    from_json(&files::read_private(path, CONFIG_LIMIT)?)
}
