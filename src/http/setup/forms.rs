use super::Step;
use crate::crypto::Secret;
use crate::error::{invalid, Result};
use crate::http::admin::mail::SmtpTls;
use crate::platform_settings::{PlatformOidc, PlatformSmtp};
use ipnet::IpNet;
use serde::Deserialize;
use std::collections::BTreeMap;
use url::Url;

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Intent {
    #[default]
    Continue,
    Back,
    Skip,
    TestSmtp,
    Edit,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SetupForm {
    pub step: Step,
    pub intent: Intent,
    pub edit_step: Option<Step>,
    pub csrf_token: String,
    pub code: Option<Secret>,
    pub lang: String,
    pub public_url: String,
    pub trusted_proxies: String,
    pub email: String,
    pub password: Option<Secret>,
    pub time_zone: String,
    pub organisation: String,
    pub smtp_host: String,
    pub smtp_port: String,
    pub smtp_tls: SmtpTls,
    pub smtp_from: String,
    pub smtp_username: String,
    pub smtp_password: Option<Secret>,
    pub telegram_token: Option<Secret>,
    pub telegram_chat: Option<Secret>,
    pub oidc_name: String,
    pub oidc_issuer: String,
    pub oidc_client_id: String,
    pub oidc_client_secret: Option<Secret>,
    pub oidc_label: String,
    pub monitor_name: String,
    pub monitor_url: String,
    pub page_title: String,
    pub page_slug: String,
    pub publish_page: bool,
}

impl SetupForm {
    pub fn connection(&self) -> Result<(Url, Vec<IpNet>)> {
        let url = Url::parse(self.public_url.trim()).map_err(|_| invalid("public_url"))?;
        let proxies = self
            .trusted_proxies
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|value| !value.is_empty())
            .map(|value| value.parse().map_err(|_| invalid("trusted_proxies")))
            .collect::<Result<Vec<_>>>()?;
        if proxies.len() > 64 {
            return Err(invalid("trusted_proxies"));
        }
        Ok((url, proxies))
    }

    pub fn smtp(&mut self, current: Option<&PlatformSmtp>) -> Result<PlatformSmtp> {
        let host = self.smtp_host.trim();
        let username = nonempty(&self.smtp_username);
        let previous = current.filter(|smtp| smtp.host == host && smtp.username == username);
        let smtp = PlatformSmtp {
            host: host.into(),
            port: nonempty(&self.smtp_port)
                .map(|port| port.parse().map_err(|_| invalid("smtp_port")))
                .transpose()?,
            tls: self.smtp_tls,
            from: self.smtp_from.trim().into(),
            username,
            password: take_secret(&mut self.smtp_password).or_else(|| previous.and_then(|smtp| smtp.password.clone())),
        };
        Ok(smtp)
    }

    pub fn oidc(&mut self, current: Option<&PlatformOidc>) -> Result<PlatformOidc> {
        let name = self.oidc_name.trim();
        let issuer = Url::parse(self.oidc_issuer.trim()).map_err(|_| invalid("oidc_issuer"))?;
        let client_id = self.oidc_client_id.trim();
        let previous = current.filter(|oidc| oidc.name == name && oidc.issuer == issuer && oidc.client_id == client_id);
        let oidc = PlatformOidc {
            name: name.into(),
            issuer,
            client_id: client_id.into(),
            label: nonempty(&self.oidc_label),
            client_secret: take_secret(&mut self.oidc_client_secret)
                .or_else(|| previous.map(|oidc| oidc.client_secret.clone()))
                .ok_or_else(|| invalid("oidc_client_secret"))?,
        };
        Ok(oidc)
    }

    /// Redisplay submitted values after a validation error. Credentials are excluded.
    pub fn visible_values(&self) -> BTreeMap<&'static str, String> {
        let public_url = display_url(&self.public_url);
        let issuer = display_url(&self.oidc_issuer);
        let monitor_url = display_url(&self.monitor_url);
        let values: &[(&'static str, &str)] = match self.step {
            Step::Code => &[("lang", &self.lang)],
            Step::Connection => &[("public_url", &public_url), ("trusted_proxies", &self.trusted_proxies)],
            Step::Account => &[("email", &self.email), ("time_zone", &self.time_zone)],
            Step::Organisation => &[("organisation", &self.organisation)],
            Step::Smtp => &[
                ("smtp_host", &self.smtp_host),
                ("smtp_port", &self.smtp_port),
                ("smtp_tls", smtp_tls(self.smtp_tls)),
                ("smtp_from", &self.smtp_from),
                ("smtp_username", &self.smtp_username),
            ],
            Step::Oidc => &[
                ("oidc_name", &self.oidc_name),
                ("oidc_issuer", &issuer),
                ("oidc_client_id", &self.oidc_client_id),
                ("oidc_label", &self.oidc_label),
            ],
            Step::Monitor => &[("monitor_name", &self.monitor_name), ("monitor_url", &monitor_url)],
            Step::Page => &[
                ("page_title", &self.page_title),
                ("page_slug", &self.page_slug),
                ("publish_page", if self.publish_page { "true" } else { "false" }),
            ],
            Step::Telegram | Step::Review => &[],
        };
        values
            .iter()
            .map(|(field, value)| (*field, (*value).to_owned()))
            .collect()
    }
}

fn display_url(value: &str) -> String {
    let Ok(mut url) = Url::parse(value.trim()) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    let _ = url.set_password(None);
    let _ = url.set_username("");
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

pub(super) fn take_secret(value: &mut Option<Secret>) -> Option<Secret> {
    value.take().filter(|secret| !secret.expose().is_empty())
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub(super) fn smtp_tls(tls: SmtpTls) -> &'static str {
    match tls {
        SmtpTls::StartTls => "starttls",
        SmtpTls::Implicit => "implicit",
    }
}
