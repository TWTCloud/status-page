//! Browser-managed platform settings and the persistent bootstrap state.

use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{invalid, Context, Error, FieldError, Result};
use crate::http::admin::identity::Providers;
use crate::http::admin::mail::{SmtpSettings, SmtpTls, SmtpTransport};
use crate::store::Store;
use ipnet::IpNet;
use one_auth::settings::{OidcSettings, ProviderKind, ProviderSettings};
use one_auth::AuthSettings;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fmt;
use url::Url;
use zeroize::Zeroizing;

pub(crate) const SCHEMA_VERSION: i64 = 13;
const SMTP_AAD: &[u8] = b"status-page platform settings smtp v1";
const OIDC_AAD: &[u8] = b"status-page platform settings oidc v1";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformSettings {
    /// Optimistic concurrency version used for independent edits in settings forms.
    pub revision: i64,
    pub public_url: Option<Url>,
    pub trusted_proxies: Option<Vec<IpNet>>,
    pub smtp: Option<PlatformSmtp>,
    pub oidc: Option<PlatformOidc>,
    pub telegram_api: Option<Url>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlatformSmtp {
    pub host: String,
    pub port: Option<u16>,
    pub tls: SmtpTls,
    pub from: String,
    pub username: Option<String>,
    pub password: Option<Secret>,
}

impl fmt::Debug for PlatformSmtp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("PlatformSmtp").finish_non_exhaustive()
    }
}

impl PlatformSmtp {
    pub fn transport(&self) -> Result<SmtpTransport> {
        SmtpSettings {
            host: self.host.clone(),
            port: self.port,
            tls: self.tls,
            from: Secret::new(self.from.clone()),
            username: self.username.clone().map(Secret::new),
            password_file: None,
            ca_file: None,
        }
        .transport(self.password.as_ref())
    }

    fn seal(&self, key: &Key) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Document<'a> {
            host: &'a str,
            port: Option<u16>,
            tls: SmtpTls,
            from: &'a str,
            username: Option<&'a str>,
            password: Option<&'a str>,
        }

        seal_document(
            key,
            Document {
                host: &self.host,
                port: self.port,
                tls: self.tls,
                from: &self.from,
                username: self.username.as_deref(),
                password: self.password.as_ref().map(Secret::expose),
            },
            SMTP_AAD,
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlatformOidc {
    pub name: String,
    pub issuer: Url,
    pub client_id: String,
    pub label: Option<String>,
    pub client_secret: Secret,
}

impl PlatformOidc {
    /// Convert to the one-auth model and check the same rules as file-configured providers.
    pub fn auth_settings(&self) -> Result<AuthSettings> {
        let settings = AuthSettings {
            oidc: OidcSettings {
                providers: vec![ProviderSettings {
                    name: self.name.clone(),
                    kind: ProviderKind::Oidc,
                    issuer: Some(self.issuer.to_string()),
                    client_id: self.client_id.clone(),
                    client_secret: Some(one_auth::settings::Secret::new(self.client_secret.expose())),
                    client_secret_file: None,
                    label: self.label.clone(),
                    scopes: None,
                    assume_email_verified: false,
                    groups_claim: None,
                }],
            },
            ..AuthSettings::default()
        };
        Providers::new(&settings).map_err(|_| invalid("oidc"))?;
        Ok(settings)
    }

    fn seal(&self, key: &Key) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Document<'a> {
            name: &'a str,
            issuer: &'a Url,
            client_id: &'a str,
            label: Option<&'a str>,
            client_secret: &'a str,
        }

        seal_document(
            key,
            Document {
                name: &self.name,
                issuer: &self.issuer,
                client_id: &self.client_id,
                label: self.label.as_deref(),
                client_secret: self.client_secret.expose(),
            },
            OIDC_AAD,
        )
    }
}

impl PlatformSettings {
    pub async fn load(store: &Store, key: &Key) -> Result<Self> {
        let key = key.clone();
        store.read(move |conn| Self::load_in(conn, &key)).await
    }

    fn load_in(conn: &Connection, key: &Key) -> Result<Self> {
        let (revision, public_url, trusted_proxies, smtp, oidc, telegram_api) = conn.query_row(
            "SELECT revision, public_url, trusted_proxies, smtp, oidc, telegram_api FROM platform_settings WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, Option<Vec<u8>>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )?;
        let parse_url = |value: String| value.parse::<Url>().or_code("invalid stored platform URL");
        Ok(Self {
            revision,
            public_url: public_url.map(parse_url).transpose()?,
            trusted_proxies: trusted_proxies
                .map(|value| serde_json::from_str(&value).or_code("invalid stored trusted proxies"))
                .transpose()?,
            smtp: smtp.map(|sealed| open_document(key, &sealed, SMTP_AAD)).transpose()?,
            oidc: oidc.map(|sealed| open_document(key, &sealed, OIDC_AAD)).transpose()?,
            telegram_api: telegram_api.map(parse_url).transpose()?,
        })
    }

    pub async fn save(&self, store: &Store, key: &Key) -> Result<()> {
        let (key, requested) = (key.clone(), self.clone());
        store.write(move |tx| requested.save_in(tx, &key)).await
    }

    /// Write a candidate that the caller has resolved and validated.
    pub fn save_in(&self, tx: &Transaction<'_>, key: &Key) -> Result<()> {
        let trusted_proxies = self
            .trusted_proxies
            .as_ref()
            .map(|value| serde_json::to_string(value).or_code("cannot store trusted proxies"))
            .transpose()?;
        let smtp = self.smtp.as_ref().map(|settings| settings.seal(key)).transpose()?;
        let oidc = self.oidc.as_ref().map(|settings| settings.seal(key)).transpose()?;
        let updated = tx.execute(
            "UPDATE platform_settings SET revision = revision + 1, public_url = ?1, trusted_proxies = ?2,
             smtp = ?3, oidc = ?4, telegram_api = ?5 WHERE id = 1 AND revision = ?6",
            params![
                self.public_url.as_ref().map(Url::as_str),
                trusted_proxies,
                smtp,
                oidc,
                self.telegram_api.as_ref().map(Url::as_str),
                self.revision,
            ],
        )?;
        if updated == 0 {
            return Err(Error::Validation(vec![FieldError {
                field: "revision",
                code: "stale",
            }]));
        }
        Ok(())
    }
}

fn seal_document(key: &Key, document: impl Serialize, aad: &[u8]) -> Result<Vec<u8>> {
    let json = Zeroizing::new(serde_json::to_string(&document).or_code("cannot store platform settings")?);
    seal_with_aad(key, &json, aad)
}

fn open_document<T: DeserializeOwned>(key: &Key, sealed: &[u8], aad: &[u8]) -> Result<T> {
    let json = open_with_aad(key, sealed, aad)?;
    serde_json::from_str(json.expose()).or_code("invalid stored platform settings")
}

pub(crate) fn check_backup(conn: &Connection, key: &Key) -> Result<()> {
    PlatformSettings::load_in(conn, key)
        .map(|_| ())
        .or_code("cannot read backup platform settings with the instance key")
}

pub async fn setup_available(store: &Store) -> Result<bool> {
    store.read(setup_available_in).await
}

/// Check again in the writer transaction before creating the first account or settings.
pub fn setup_available_in(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT setup_completed = 0 AND revision = 0 AND NOT EXISTS (SELECT 1 FROM account)
         FROM platform_settings WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

/// Record completion in the transaction that creates the first account.
pub fn complete_setup_in(tx: &Transaction<'_>) -> Result<()> {
    let updated = tx.execute(
        "UPDATE platform_settings SET setup_completed = 1 WHERE id = 1 AND setup_completed = 0",
        [],
    )?;
    if updated != 1 {
        return Err(Error::Code("setup is already complete"));
    }
    tx.execute(
        "INSERT INTO setting (key, value)
         SELECT 'setup_organization_id', CAST(id AS TEXT) FROM organization WHERE slug = 'default'",
        [],
    )?;
    Ok(())
}

pub(crate) fn setup_organisation_in(conn: &Connection) -> Result<Option<i64>> {
    // Older releases initialized the default organisation without recording its ID.
    Ok(conn
        .query_row(
            "SELECT coalesce((SELECT CAST(value AS INTEGER) FROM setting WHERE key = 'setup_organization_id'),
                         (SELECT id FROM organization WHERE slug = 'default'))
         FROM platform_settings WHERE id = 1 AND setup_completed = 1",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}
