use crate::backup::{self, BackupSettings, S3Settings};
use crate::error::{invalid, Context, Error, Result};
use crate::former_name;
use crate::http::admin::mail::{SmtpSettings, SmtpTransport};
use crate::monitor::valid_web_url;
use crate::page_domains;
use crate::platform_settings::PlatformSettings;
use crate::public_snapshot::S3SnapshotStorage;
use ipnet::IpNet;
use one_auth::AuthSettings;
use rusty_s3::{Bucket, UrlStyle};
use serde::{de::IgnoredAny, Deserialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    pub public_url: Url,
    /// Ordinary public status origin. Older settings use public_url.
    pub public_origin: Option<Url>,
    /// Origin that hosts the status page files when they are deployed away
    /// from the public origin, which then serves only the public data.
    pub shell_origin: Option<Url>,
    /// Private, independently provisioned public snapshot storage.
    pub snapshot: Option<SnapshotSettings>,
    pub backup: Option<BackupSettings>,
    pub secret_key_file: PathBuf,
    pub trusted_proxies: Vec<IpNet>,
    pub log_level: String,
    pub mode: Mode,
    pub smtp: Option<SmtpSettings>,
    pub telegram_api: Option<Url>,
    /// Sign-in through identity providers and trusted proxies, under one-auth's names. Without
    /// this block, the `AUTH_*` environment variables give the same settings.
    pub auth: Option<AuthSettings>,
    /// Lets organisations serve their pages on their own host names.
    pub custom_domains: Option<CustomDomainSettings>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomDomainSettings {
    /// The host name customers point their `CNAME` to.
    pub target: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: ([0, 0, 0, 0], 8787).into(),
            data_dir: PathBuf::from(former_name::DATA_DIR),
            public_url: "https://127.0.0.1:8787".parse().expect("local public origin"),
            public_origin: None,
            shell_origin: None,
            snapshot: None,
            backup: None,
            secret_key_file: Path::new(former_name::DATA_DIR).join("instance.key"),
            trusted_proxies: Vec::new(),
            log_level: "info".into(),
            mode: Mode::SelfHosted,
            smtp: None,
            telegram_api: None,
            auth: None,
            custom_domains: None,
        }
    }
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
        self.auth_settings_from(var, configured_auth_environment(names))
    }

    fn auth_settings_from(&self, var: impl Fn(&str) -> Option<String>, from_environment: bool) -> Result<AuthSettings> {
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

fn configured_auth_environment(names: impl IntoIterator<Item = String>) -> bool {
    // Only the variables one-auth reads: another program's AUTH_TOKEN is no conflict.
    names.into_iter().any(|name| {
        ["AUTH_OIDC_", "AUTH_PROXY_", "AUTH_LOCAL_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    })
}

const DEFAULT_FILE: &str = "/etc/twt-status/settings.json";
const FORMER_DEFAULT_FILE: &str = "/etc/status-page/settings.json";
const TRUSTED_PROXIES_ENV: &str = "TWT_STATUS_TRUSTED_PROXIES";
const CUSTOM_DOMAINS_TARGET_ENV: &str = "TWT_STATUS_CUSTOM_DOMAINS_TARGET";
const INVALID_CUSTOM_DOMAINS: Error = Error::Code("invalid custom domain target (expected a host name)");
const INVALID_TRUSTED_PROXIES_ENV: Error =
    Error::Code("invalid TWT_STATUS_TRUSTED_PROXIES (expected comma-separated CIDR ranges)");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSource {
    Default,
    Database,
    File,
    Environment,
}

impl SettingSource {
    pub fn is_locked(self) -> bool {
        matches!(self, Self::File | Self::Environment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingSources {
    pub public_url: SettingSource,
    pub trusted_proxies: SettingSource,
    pub smtp: SettingSource,
    pub oidc: SettingSource,
    pub telegram_api: SettingSource,
}

pub struct EffectiveSettings {
    pub settings: Settings,
    pub smtp: Option<SmtpTransport>,
    pub auth: AuthSettings,
    pub sources: SettingSources,
}

/// Startup configuration and the exact keys supplied in the file, including explicit nulls.
#[derive(Clone, Default)]
pub struct SettingsSource {
    settings: Settings,
    file_keys: Option<BTreeSet<String>>,
    trusted_proxies_from_environment: bool,
}

impl SettingsSource {
    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        let mut source = Self::load_path(
            explicit_path.unwrap_or(Path::new(DEFAULT_FILE)),
            explicit_path.is_some(),
        )?;
        if explicit_path.is_none() && !source.file_present() {
            source = Self::load_path(Path::new(FORMER_DEFAULT_FILE), false)?;
        }
        let settings = &mut source.settings;
        settings.data_dir = former_name::settle(&settings.data_dir);
        settings.secret_key_file = former_name::settle(&settings.secret_key_file);
        match former_name::var(TRUSTED_PROXIES_ENV) {
            Ok(value) => source.set_environment_trusted_proxies(&value)?,
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => return Err(INVALID_TRUSTED_PROXIES_ENV),
        }
        match former_name::var(CUSTOM_DOMAINS_TARGET_ENV) {
            Ok(target) => source.set_environment_custom_domains(&target)?,
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => return Err(INVALID_CUSTOM_DOMAINS),
        }
        Ok(source)
    }

    fn load_path(path: &Path, explicit: bool) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let settings = parse_settings(&bytes)?;
                let keys: BTreeMap<String, IgnoredAny> =
                    serde_json::from_slice(&bytes).or_code("invalid settings JSON")?;
                Ok(Self {
                    settings,
                    file_keys: Some(keys.into_keys().collect()),
                    trusted_proxies_from_environment: false,
                })
            }
            Err(error)
                if !explicit
                    && error.kind() == ErrorKind::NotFound
                    && std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound) =>
            {
                Ok(Self::default())
            }
            Err(_) => Err(Error::Code("cannot read settings")),
        }
    }

    pub fn base(&self) -> &Settings {
        &self.settings
    }

    /// The launch override, including an explicitly empty list.
    pub fn environment_trusted_proxies(&self) -> Option<&[IpNet]> {
        self.trusted_proxies_from_environment
            .then_some(self.settings.trusted_proxies.as_slice())
    }

    fn set_environment_trusted_proxies(&mut self, value: &str) -> Result<()> {
        self.settings.trusted_proxies = if value.trim().is_empty() {
            Vec::new()
        } else {
            value
                .split(',')
                .map(|range| range.trim().parse())
                .collect::<std::result::Result<_, _>>()
                .map_err(|_| INVALID_TRUSTED_PROXIES_ENV)?
        };
        self.trusted_proxies_from_environment = true;
        Ok(())
    }

    /// An empty value turns custom domains off.
    fn set_environment_custom_domains(&mut self, target: &str) -> Result<()> {
        let target = target.trim();
        self.settings.custom_domains = (!target.is_empty()).then(|| CustomDomainSettings { target: target.into() });
        validate_custom_domains(&self.settings)
    }

    pub fn file_present(&self) -> bool {
        self.file_keys.is_some()
    }

    /// Old images implicitly mounted the example file even for an already-initialized database.
    pub fn use_legacy_origin(&mut self) {
        if !self.file_present() {
            self.settings.public_url = "https://status.example.com".parse().expect("legacy example origin");
        }
    }

    pub fn resolve(&self, database: &PlatformSettings) -> Result<EffectiveSettings> {
        self.resolve_with(
            database,
            |name| std::env::var(name).ok(),
            std::env::vars().map(|(name, _)| name),
        )
    }

    fn resolve_with(
        &self,
        database: &PlatformSettings,
        var: impl Fn(&str) -> Option<String>,
        names: impl IntoIterator<Item = String>,
    ) -> Result<EffectiveSettings> {
        let mut settings = self.settings.clone();
        let from_environment = configured_auth_environment(names);
        let oidc_source = if from_environment && self.settings.auth.is_none() {
            SettingSource::Environment
        } else {
            self.source("auth", database.oidc.is_some())
        };
        let sources = SettingSources {
            public_url: self.source("public_url", database.public_url.is_some()),
            trusted_proxies: if self.trusted_proxies_from_environment {
                SettingSource::Environment
            } else {
                self.source("trusted_proxies", database.trusted_proxies.is_some())
            },
            smtp: self.source("smtp", database.smtp.is_some()),
            oidc: oidc_source,
            telegram_api: self.source("telegram_api", database.telegram_api.is_some()),
        };
        if let Some(url) = database
            .public_url
            .as_ref()
            .filter(|_| sources.public_url == SettingSource::Database)
        {
            if !is_http_origin(url) || url.scheme() != "https" || url.port() == Some(0) {
                return Err(invalid("public_url"));
            }
            settings.public_url = url.clone();
        }
        // Before the first setup, the only known host is a default: sorting would refuse everyone.
        if sources.public_url == SettingSource::Default {
            settings.custom_domains = None;
        }
        if let Some(proxies) = database
            .trusted_proxies
            .as_ref()
            .filter(|_| sources.trusted_proxies == SettingSource::Database)
        {
            settings.trusted_proxies.clone_from(proxies);
        }
        if let Some(url) = database
            .telegram_api
            .as_ref()
            .filter(|_| sources.telegram_api == SettingSource::Database)
        {
            if url.scheme() != "https" || !valid_web_url(url) || url.query().is_some() || url.port() == Some(0) {
                return Err(invalid("telegram_api"));
            }
            settings.telegram_api = Some(url.clone());
        }
        validate_settings(&settings)?;

        let smtp = match database
            .smtp
            .as_ref()
            .filter(|_| sources.smtp == SettingSource::Database)
        {
            Some(smtp) => Some(smtp.transport()?),
            None => settings.smtp_transport()?,
        };
        let auth = match database
            .oidc
            .as_ref()
            .filter(|_| sources.oidc == SettingSource::Database)
        {
            Some(oidc) => oidc.auth_settings()?,
            None => settings.auth_settings_from(var, from_environment)?,
        };
        Ok(EffectiveSettings {
            settings,
            smtp,
            auth,
            sources,
        })
    }

    fn source(&self, key: &str, stored: bool) -> SettingSource {
        if self.file_keys.as_ref().is_some_and(|keys| keys.contains(key)) {
            SettingSource::File
        } else if stored {
            SettingSource::Database
        } else {
            SettingSource::Default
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

pub fn load_settings(path: &Path) -> Result<Settings> {
    let bytes = std::fs::read(path).or_code("cannot read settings")?;
    parse_settings(&bytes)
}

fn parse_settings(bytes: &[u8]) -> Result<Settings> {
    let settings: Settings = serde_json::from_slice(bytes).or_code("invalid settings JSON")?;
    validate_settings(&settings)?;
    Ok(settings)
}

fn validate_settings(settings: &Settings) -> Result<()> {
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
    validate_custom_domains(settings)?;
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
    Ok(())
}

fn validate_custom_domains(settings: &Settings) -> Result<()> {
    match &settings.custom_domains {
        Some(custom) if page_domains::hostname(&custom.target).is_none() => Err(INVALID_CUSTOM_DOMAINS),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Secret;
    use crate::http::admin::mail::SmtpTls;
    use crate::platform_settings::{PlatformOidc, PlatformSmtp};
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

    #[test]
    fn an_absent_implicit_file_uses_defaults_but_a_broken_path_does_not() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let source = SettingsSource::load_path(&path, false).unwrap();
        assert!(!source.file_present());
        assert_eq!(source.base().public_url.as_str(), "https://127.0.0.1:8787/");
        assert!(SettingsSource::load(Some(&path)).is_err());

        std::os::unix::fs::symlink(directory.path().join("missing"), &path).unwrap();
        assert!(SettingsSource::load_path(&path, false).is_err());
    }

    #[test]
    fn file_values_take_precedence_and_omitted_values_are_resolved_by_field() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(&path, br#"{"trusted_proxies": [], "smtp": null, "auth": null}"#).unwrap();
        let source = SettingsSource::load_path(&path, true).unwrap();
        assert!(source.file_present());
        let database = PlatformSettings {
            public_url: Some("https://status.example.com".parse().unwrap()),
            trusted_proxies: Some(vec!["192.0.2.0/24".parse().unwrap()]),
            smtp: Some(PlatformSmtp {
                host: "mail.example.com".into(),
                port: None,
                tls: SmtpTls::StartTls,
                from: "status@example.com".into(),
                username: None,
                password: None,
            }),
            oidc: Some(PlatformOidc {
                name: "example".into(),
                issuer: "https://auth.example.com/realm".parse().unwrap(),
                client_id: "twt-status".into(),
                client_secret: Secret::new("example-client-secret"),
                label: None,
            }),
            telegram_api: Some("https://bot-api.example.com".parse().unwrap()),
            ..PlatformSettings::default()
        };
        let (var, names) = variables(&[]);
        let active = source.resolve_with(&database, var, names).unwrap();
        assert_eq!(active.settings.public_url, database.public_url.clone().unwrap());
        assert!(active.settings.trusted_proxies.is_empty());
        assert_eq!(active.settings.telegram_api, database.telegram_api);
        assert!(active.smtp.is_none());
        assert!(active.auth.oidc.providers.is_empty());
        assert_eq!(
            active.sources,
            SettingSources {
                public_url: SettingSource::Database,
                trusted_proxies: SettingSource::File,
                smtp: SettingSource::File,
                oidc: SettingSource::File,
                telegram_api: SettingSource::Database,
            }
        );

        std::fs::write(&path, br#"{"public_url": "https://fixed.example.com"}"#).unwrap();
        let source = SettingsSource::load_path(&path, true).unwrap();
        let (var, names) = variables(&[]);
        let active = source.resolve_with(&database, var, names).unwrap();
        assert_eq!(active.settings.public_url.as_str(), "https://fixed.example.com/");
        assert_eq!(active.sources.public_url, SettingSource::File);
        assert_eq!(
            active.settings.trusted_proxies,
            database.trusted_proxies.clone().unwrap()
        );
        assert!(active.smtp.is_some());
        assert_eq!(active.auth.oidc.providers[0].name, "example");

        let (var, names) = variables(&[("AUTH_LOCAL_ENABLED", "false")]);
        let active = source.resolve_with(&database, var, names).unwrap();
        assert_eq!(active.sources.oidc, SettingSource::Environment);
        assert!(active.auth.oidc.providers.is_empty());
        assert!(!active.auth.local.enabled);
    }

    #[test]
    fn the_launch_target_of_custom_domains_overrides_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(&path, br#"{"custom_domains": {"target": "https://pages.example.com"}}"#).unwrap();
        assert!(SettingsSource::load_path(&path, true).is_err());
        std::fs::write(&path, br#"{"custom_domains": {"target": "pages.example.com"}}"#).unwrap();
        let mut source = SettingsSource::load_path(&path, true).unwrap();
        let target = |source: &SettingsSource| {
            source
                .base()
                .custom_domains
                .as_ref()
                .map(|custom| custom.target.clone())
        };
        assert_eq!(target(&source).as_deref(), Some("pages.example.com"));
        source.set_environment_custom_domains("cname.example.net").unwrap();
        assert_eq!(target(&source).as_deref(), Some("cname.example.net"));
        assert!(source.set_environment_custom_domains("192.0.2.1").is_err());
        source.set_environment_custom_domains("").unwrap();
        assert_eq!(target(&source), None);
    }

    #[test]
    fn custom_domains_wait_for_the_public_address() {
        let mut source = SettingsSource::default();
        source.set_environment_custom_domains("pages.example.com").unwrap();
        let on = |database: &PlatformSettings| {
            let effective = source.resolve_with(database, |_| None, []).unwrap();
            effective.settings.custom_domains.is_some()
        };
        assert!(!on(&PlatformSettings::default()));
        assert!(on(&PlatformSettings {
            public_url: Some("https://app.example.com".parse().unwrap()),
            ..PlatformSettings::default()
        }));
    }

    #[test]
    fn startup_trusted_proxies_override_file_and_database() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        std::fs::write(&path, br#"{"trusted_proxies": ["192.0.2.0/24"]}"#).unwrap();
        let mut source = SettingsSource::load_path(&path, true).unwrap();
        let database = PlatformSettings {
            trusted_proxies: Some(vec!["192.0.2.25/32".parse().unwrap()]),
            ..PlatformSettings::default()
        };
        let networks: [IpNet; 2] = ["192.0.2.10/32".parse().unwrap(), "2001:db8::/32".parse().unwrap()];
        assert!(source.environment_trusted_proxies().is_none());
        source
            .set_environment_trusted_proxies(" 192.0.2.10/32 , 2001:db8::/32 ")
            .unwrap();
        assert_eq!(source.environment_trusted_proxies(), Some(networks.as_slice()));
        assert_eq!(source.base().trusted_proxies, networks);
        let (var, names) = variables(&[]);
        let active = source.resolve_with(&database, var, names).unwrap();
        assert_eq!(active.settings.trusted_proxies, networks);
        assert_eq!(active.sources.trusted_proxies, SettingSource::Environment);

        assert!(source.set_environment_trusted_proxies("192.0.2.10").is_err());
        source.set_environment_trusted_proxies("").unwrap();
        assert_eq!(source.environment_trusted_proxies(), Some([].as_slice()));
        let (var, names) = variables(&[]);
        let active = source.resolve_with(&database, var, names).unwrap();
        assert!(active.settings.trusted_proxies.is_empty());
        assert_eq!(active.sources.trusted_proxies, SettingSource::Environment);
    }
}
