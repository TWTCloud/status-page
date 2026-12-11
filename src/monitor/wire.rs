//! Shared representation of probe settings for files and sealed storage.

use super::{BasicAuth, DnsSpec, HttpSpec, JsonSpec, KeywordSpec, Kind, PingSpec, PortSpec};
use crate::crypto::Secret;
use crate::error::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", content = "spec", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum WireKind<S> {
    Http(HttpSpec<S>),
    Keyword { http: HttpSpec<S>, check: KeywordSpec },
    JsonQuery { http: HttpSpec<S>, check: JsonSpec },
    Dns(DnsSpec),
    Port(PortSpec),
    Ping(PingSpec),
    Push,
    Group,
}

impl From<Kind> for WireKind<Secret> {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Http(http) => Self::Http(http),
            Kind::Keyword(http, check) => Self::Keyword { http, check },
            Kind::JsonQuery(http, check) => Self::JsonQuery { http, check },
            Kind::Dns(dns) => Self::Dns(dns),
            Kind::Port(port) => Self::Port(port),
            Kind::Ping(ping) => Self::Ping(ping),
            Kind::Push => Self::Push,
            Kind::Group => Self::Group,
        }
    }
}

impl From<WireKind<Secret>> for Kind {
    fn from(kind: WireKind<Secret>) -> Self {
        match kind {
            WireKind::Http(http) => Self::Http(http),
            WireKind::Keyword { http, check } => Self::Keyword(http, check),
            WireKind::JsonQuery { http, check } => Self::JsonQuery(http, check),
            WireKind::Dns(dns) => Self::Dns(dns),
            WireKind::Port(port) => Self::Port(port),
            WireKind::Ping(ping) => Self::Ping(ping),
            WireKind::Push => Self::Push,
            WireKind::Group => Self::Group,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum HttpField<'a> {
    Query,
    Header(&'a str),
    Body,
    Username,
    Password,
}

impl<S> WireKind<S> {
    pub(crate) fn map_http<T>(self, mut map: impl FnMut(HttpSpec<S>) -> Result<HttpSpec<T>>) -> Result<WireKind<T>> {
        Ok(match self {
            Self::Http(http) => WireKind::Http(map(http)?),
            Self::Keyword { http, check } => WireKind::Keyword {
                http: map(http)?,
                check,
            },
            Self::JsonQuery { http, check } => WireKind::JsonQuery {
                http: map(http)?,
                check,
            },
            Self::Dns(dns) => WireKind::Dns(dns),
            Self::Port(port) => WireKind::Port(port),
            Self::Ping(ping) => WireKind::Ping(ping),
            Self::Push => WireKind::Push,
            Self::Group => WireKind::Group,
        })
    }
}

impl<S> HttpSpec<S> {
    pub(crate) fn map_secrets<T>(self, mut map: impl FnMut(HttpField<'_>, S) -> Result<T>) -> Result<HttpSpec<T>> {
        let mut headers = std::collections::BTreeMap::new();
        for (name, value) in self.headers {
            let mapped = map(HttpField::Header(&name), value)?;
            headers.insert(name, mapped);
        }
        let basic_auth = match self.basic_auth {
            Some(auth) => Some(BasicAuth {
                username: map(HttpField::Username, auth.username)?,
                password: map(HttpField::Password, auth.password)?,
            }),
            None => None,
        };
        Ok(HttpSpec {
            url: self.url,
            query: self.query.map(|value| map(HttpField::Query, value)).transpose()?,
            method: self.method,
            headers,
            body: self.body.map(|value| map(HttpField::Body, value)).transpose()?,
            basic_auth,
            accepted_status_codes: self.accepted_status_codes,
            max_redirects: self.max_redirects,
            ignore_tls: self.ignore_tls,
        })
    }
}

impl HttpSpec {
    pub(crate) fn secret(&self, field: HttpField<'_>) -> Option<&Secret> {
        match field {
            HttpField::Query => self.query.as_ref(),
            HttpField::Header(name) => self
                .headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, secret)| secret),
            HttpField::Body => self.body.as_ref(),
            HttpField::Username => self.basic_auth.as_ref().map(|auth| &auth.username),
            HttpField::Password => self.basic_auth.as_ref().map(|auth| &auth.password),
        }
    }
}
