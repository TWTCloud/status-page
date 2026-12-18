use crate::backup::{self, BackupSettings, S3Settings};
use crate::error::{Context, Error, Result};
use crate::http::admin::mail::{SmtpSettings, SmtpTransport};
use crate::monitor::valid_web_url;
use crate::public_snapshot::S3SnapshotStorage;
use ipnet::IpNet;
use one_auth::AuthSettings;
use rusty_s3::{Bucket, UrlStyle};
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
    /// Ordinary public status origin. Older settings use public_url.
    #[serde(default)]
    pub public_origin: Option<Url>,
    /// Origin that hosts the status page files when they are deployed away
    /// from the public origin, which then serves only the public data.
    #[serde(default)]
    pub shell_origin: Option<Url>,
    /// Private, independently provisioned public snapshot storage.
    #[serde(default)]
    pub snapshot: Option<SnapshotSettings>,
    #[serde(default)]
    pub backup: Option<BackupSettings>,
    pub secret_key_file: PathBuf,
    #[serde(default)]
    pub trusted_proxies: Vec<IpNet>,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub smtp: Option<SmtpSettings>,
    #[serde(default)]
    pub telegram_api: Option<Url>,
    /// Sign-in through identity providers and trusted proxies, under one-auth's names. Without
    /// this block, the `AUTH_*` environment variables give the same settings.
    #[serde(default)]
    pub auth: Option<AuthSettings>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    SelfHosted,
    Hosted,
}

impl Settings {
    pub fn smtp_transport(&self) -> Result<Option<SmtpTransport>> {
        self.smtp.as_ref().map(SmtpSettings::validate).transpose()
    }

    /// The `auth` block of the settings file, or else the `AUTH_*` environment variables. Both at
    /// once are refused: one of them would be silently ignored.
    pub fn auth_settings(&self) -> Result<AuthSettings> {
        self.auth_settings_with(|name| std::env::var(name).ok(), std::env::vars().map(|(name, _)| name))
    }

    fn auth_settings_with(
        &self,
        var: impl Fn(&str) -> Option<String>,
        names: impl IntoIterator<Item = String>,
    ) -> Result<AuthSettings> {
        // Only the variables one-auth reads: another program's AUTH_TOKEN is no conflict.
        let one_auth = |name: &str| {
            ["AUTH_OIDC_", "AUTH_PROXY_", "AUTH_LOCAL_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        };
        let from_environment = names.into_iter().any(|name| one_auth(&name));
        match &self.auth {
            Some(_) if from_environment => Err(Error::Code(
                "authentication settings are both in the settings file and in AUTH_* variables",
            )),
            Some(settings) => Ok(settings.clone()),
            None => AuthSettings::from_vars(var).map_err(|error| {
                // one-auth names the variable at fault and never prints a secret.
                tracing::error!(event = "auth_settings", error = %error);
                Error::Code("invalid AUTH_* settings")
            }),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotSettings {
    pub s3: S3Settings,
}

impl SnapshotSettings {
    pub fn storage(&self, backup_bucket: Option<&str>) -> Result<S3SnapshotStorage> {
        let s3 = &self.s3;
        let endpoint = &s3.endpoint;
        if !is_http_origin(endpoint) || endpoint.scheme() != "https" {
            return Err(Error::Code("invalid public snapshot S3 origin"));
        }
        let credentials_file = s3
            .credentials_file
            .as_deref()
            .ok_or(Error::Code("public snapshots require a separate S3 credentials file"))?;
        let bucket = Bucket::new(endpoint.clone(), UrlStyle::Path, s3.bucket.clone(), s3.region.clone())
            .or_code("invalid public snapshot storage bucket")?;
        S3SnapshotStorage::new(
            bucket,
            backup::load_credentials(Some(credentials_file))?,
            &s3.instance,
            backup_bucket,
        )
    }
}

impl Settings {
    pub fn status_origin(&self) -> &Url {
        self.public_origin.as_ref().unwrap_or(&self.public_url)
    }

    pub fn snapshot_bucket(&self) -> Option<&str> {
        self.snapshot.as_ref().map(|settings| settings.s3.bucket.as_str())
    }

    pub fn backup_bucket(&self) -> Option<&str> {
        self.backup.as_ref().map(|settings| settings.s3.bucket.as_str())
    }
}

fn is_http_origin(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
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
    if settings.public_origin.as_ref().is_some_and(|url| !is_http_origin(url)) {
        return Err(Error::Code("invalid public_origin"));
    }
    if let Some(shell) = &settings.shell_origin {
        // On the same host, an HTTPS upgrade or a proxy that forwards both
        // schemes would send the page's HTML back to its own redirect.
        if !is_http_origin(shell) || shell.host() == settings.status_origin().host() {
            return Err(Error::Code("invalid shell_origin"));
        }
    }
    if let Some(snapshot) = &settings.snapshot {
        if snapshot.s3.endpoint.scheme() != "https" || !is_http_origin(&snapshot.s3.endpoint) {
            return Err(Error::Code("invalid public snapshot S3 origin"));
        }
        if snapshot.s3.credentials_file.is_none() {
            return Err(Error::Code("public snapshots require a separate S3 credentials file"));
        }
    }
    if let Some(backup) = &settings.backup {
        if settings.snapshot_bucket() == Some(backup.s3.bucket.as_str()) {
            return Err(Error::Code(
                "database backups and public snapshots require separate buckets",
            ));
        }
        if backup.interval_seconds == 0 || backup.retain == 0 {
            return Err(Error::Code("backup interval and retention must be positive"));
        }
    }
    if settings.data_dir.as_os_str().is_empty() || settings.secret_key_file.as_os_str().is_empty() {
        return Err(Error::Code("settings paths must not be empty"));
    }
    if settings
        .telegram_api
        .as_ref()
        .is_some_and(|url| !valid_web_url(url) || url.query().is_some())
    {
        return Err(Error::Code("invalid Telegram API base URL"));
    }
    if !matches!(
        settings.log_level.as_str(),
        "error" | "warn" | "info" | "debug" | "trace"
    ) {
        return Err(Error::Code("invalid log_level"));
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(auth: Option<serde_json::Value>) -> Settings {
        let mut document = json!({
            "listen": "127.0.0.1:8787", "data_dir": "/tmp/data", "public_url": "https://status.example.com",
            "secret_key_file": "/tmp/key",
        });
        if let Some(auth) = auth {
            document["auth"] = auth;
        }
        serde_json::from_value(document).unwrap()
    }

    fn variables(pairs: &'static [(&'static str, &'static str)]) -> (impl Fn(&str) -> Option<String>, Vec<String>) {
        let var = |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        };
        (var, pairs.iter().map(|(name, _)| (*name).to_owned()).collect())
    }

    #[test]
    fn auth_comes_from_the_file_or_the_variables_never_both() {
        let file = settings(Some(json!({"local": {"enabled": false}})));
        let (var, names) = variables(&[]);
        assert!(!file.auth_settings_with(var, names).unwrap().local.enabled);

        let (var, names) = variables(&[("AUTH_LOCAL_ENABLED", "false")]);
        assert!(!settings(None).auth_settings_with(var, names).unwrap().local.enabled);

        let (var, names) = variables(&[("AUTH_LOCAL_ENABLED", "true")]);
        assert!(file.auth_settings_with(var, names).is_err());

        let (var, names) = variables(&[("AUTH_TOKEN", "unrelated")]);
        assert!(file.auth_settings_with(var, names).is_ok());

        let (var, names) = variables(&[]);
        assert_eq!(
            settings(None).auth_settings_with(var, names).unwrap(),
            AuthSettings::default()
        );

        let (var, names) = variables(&[("AUTH_OIDC_PROVIDERS", "keycloak")]);
        assert!(
            settings(None).auth_settings_with(var, names).is_err(),
            "a provider needs its client ID"
        );
    }
}
