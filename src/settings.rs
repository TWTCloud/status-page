use crate::error::{Context, Error, Result};
use ipnet::IpNet;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    pub public_url: Url,
    pub secret_key_file: PathBuf,
    #[serde(default)]
    pub trusted_proxies: Vec<IpNet>,
    #[serde(default = "default_log_level")]
    pub log_level: String,
}

fn default_log_level() -> String {
    "info".into()
}

pub fn load_settings(path: &Path) -> Result<Settings> {
    let bytes = std::fs::read(path).or_code("cannot read settings")?;
    let settings: Settings = serde_json::from_slice(&bytes).or_code("invalid settings JSON")?;
    if !matches!(settings.public_url.scheme(), "http" | "https")
        || settings.public_url.host().is_none()
        || !settings.public_url.username().is_empty()
        || settings.public_url.password().is_some()
    {
        return Err(Error::Code("invalid public_url"));
    }
    if settings.data_dir.as_os_str().is_empty() || settings.secret_key_file.as_os_str().is_empty() {
        return Err(Error::Code("settings paths must not be empty"));
    }
    if !matches!(
        settings.log_level.as_str(),
        "error" | "warn" | "info" | "debug" | "trace"
    ) {
        return Err(Error::Code("invalid log_level"));
    }
    Ok(settings)
}
