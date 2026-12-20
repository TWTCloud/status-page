use super::Step;
use crate::crypto::Secret;
use crate::error::{invalid, Result};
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
    Edit,
    Restart,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Server,
    Collector,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SetupForm {
    pub step: Step,
    pub intent: Intent,
    pub edit_step: Option<Step>,
    pub csrf_token: String,
    pub code: Option<Secret>,
    pub role: Option<Role>,
    pub server_url: String,
    pub pairing_code: Option<Secret>,
    pub lang: String,
    pub public_url: String,
    pub trusted_proxies: String,
    pub email: String,
    pub password: Option<Secret>,
    pub time_zone: String,
    pub organisation: String,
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

    /// Redisplay submitted values after a validation error. Credentials are excluded.
    pub fn visible_values(&self) -> BTreeMap<&'static str, String> {
        let public_url = display_url(&self.public_url);
        let server_url = display_url(&self.server_url);
        let values: &[(&'static str, &str)] = match self.step {
            Step::Code => &[("lang", &self.lang)],
            Step::Collector => &[("server_url", &server_url)],
            Step::Connection => &[("public_url", &public_url), ("trusted_proxies", &self.trusted_proxies)],
            Step::Account => &[("email", &self.email), ("time_zone", &self.time_zone)],
            Step::Organisation => &[("organisation", &self.organisation)],
            Step::Role | Step::Review => &[],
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
