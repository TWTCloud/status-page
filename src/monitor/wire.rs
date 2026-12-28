//! Shared representation of probe settings for files and sealed storage.

use super::*;
use crate::crypto::Secret;
use crate::error::Result;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", content = "spec", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum WireKind<S> {
    Http(HttpSpec<S>),
    Keyword {
        http: HttpSpec<S>,
        check: KeywordSpec,
    },
    JsonQuery {
        http: HttpSpec<S>,
        check: JsonSpec,
    },
    Dns(DnsSpec),
    Port(PortSpec),
    Ping(PingSpec),
    Domain(DomainSpec),
    Push,
    Group,
    #[serde(rename = "snmp")]
    Snmp(SnmpSpec<S>),
    #[serde(rename = "mysql")]
    Mysql(MysqlSpec<S>),
    #[serde(rename = "postgres")]
    Postgres(PostgresSpec<S>),
    #[serde(rename = "sqlserver")]
    SqlServer(SqlServerSpec<S>),
    #[serde(rename = "mongodb")]
    Mongodb(MongodbSpec<S>),
    #[serde(rename = "redis")]
    Redis(RedisSpec<S>),
    #[serde(rename = "smtp")]
    Smtp(SmtpSpec),
    #[serde(rename = "grpc-keyword")]
    GrpcKeyword(GrpcKeywordSpec<S>),
    #[serde(rename = "mqtt")]
    Mqtt(MqttSpec<S>),
    #[serde(rename = "rabbitmq")]
    RabbitMq(RabbitMqSpec<S>),
    #[serde(rename = "kafka-producer")]
    KafkaProducer(KafkaProducerSpec<S>),
    #[serde(rename = "radius")]
    Radius(RadiusSpec<S>),
    #[serde(rename = "sip-options")]
    SipOptions(SipOptionsSpec),
    #[serde(rename = "websocket-upgrade")]
    WebSocketUpgrade(WebSocketUpgradeSpec<S>),
    #[serde(rename = "docker")]
    Docker(DockerSpec),
    #[serde(rename = "game-server")]
    GameServer(GameServerSpec),
    #[serde(rename = "tailscale-ping")]
    TailscalePing(TailscalePingSpec),
    #[serde(rename = "globalping")]
    Globalping(GlobalpingSpec<S>),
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
            Kind::Domain(domain) => Self::Domain(domain),
            Kind::Push => Self::Push,
            Kind::Group => Self::Group,
            Kind::Snmp(spec) => Self::Snmp(spec),
            Kind::Mysql(spec) => Self::Mysql(spec),
            Kind::Postgres(spec) => Self::Postgres(spec),
            Kind::SqlServer(spec) => Self::SqlServer(spec),
            Kind::Mongodb(spec) => Self::Mongodb(spec),
            Kind::Redis(spec) => Self::Redis(spec),
            Kind::Smtp(spec) => Self::Smtp(spec),
            Kind::GrpcKeyword(spec) => Self::GrpcKeyword(spec),
            Kind::Mqtt(spec) => Self::Mqtt(spec),
            Kind::RabbitMq(spec) => Self::RabbitMq(spec),
            Kind::KafkaProducer(spec) => Self::KafkaProducer(spec),
            Kind::Radius(spec) => Self::Radius(spec),
            Kind::SipOptions(spec) => Self::SipOptions(spec),
            Kind::WebSocketUpgrade(spec) => Self::WebSocketUpgrade(spec),
            Kind::Docker(spec) => Self::Docker(spec),
            Kind::GameServer(spec) => Self::GameServer(spec),
            Kind::TailscalePing(spec) => Self::TailscalePing(spec),
            Kind::Globalping(spec) => Self::Globalping(spec),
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
            WireKind::Domain(domain) => Self::Domain(domain),
            WireKind::Push => Self::Push,
            WireKind::Group => Self::Group,
            WireKind::Snmp(spec) => Self::Snmp(spec),
            WireKind::Mysql(spec) => Self::Mysql(spec),
            WireKind::Postgres(spec) => Self::Postgres(spec),
            WireKind::SqlServer(spec) => Self::SqlServer(spec),
            WireKind::Mongodb(spec) => Self::Mongodb(spec),
            WireKind::Redis(spec) => Self::Redis(spec),
            WireKind::Smtp(spec) => Self::Smtp(spec),
            WireKind::GrpcKeyword(spec) => Self::GrpcKeyword(spec),
            WireKind::Mqtt(spec) => Self::Mqtt(spec),
            WireKind::RabbitMq(spec) => Self::RabbitMq(spec),
            WireKind::KafkaProducer(spec) => Self::KafkaProducer(spec),
            WireKind::Radius(spec) => Self::Radius(spec),
            WireKind::SipOptions(spec) => Self::SipOptions(spec),
            WireKind::WebSocketUpgrade(spec) => Self::WebSocketUpgrade(spec),
            WireKind::Docker(spec) => Self::Docker(spec),
            WireKind::GameServer(spec) => Self::GameServer(spec),
            WireKind::TailscalePing(spec) => Self::TailscalePing(spec),
            WireKind::Globalping(spec) => Self::Globalping(spec),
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
    ProxyUsername,
    ProxyPassword,
}

impl<S> WireKind<S> {
    pub(crate) fn map_secrets<T>(
        self,
        mut map: impl FnMut(HttpSpec<S>) -> Result<HttpSpec<T>>,
        mut map_phase5: impl FnMut(&'static str, S) -> Result<T>,
    ) -> Result<WireKind<T>> {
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
            Self::Domain(domain) => WireKind::Domain(domain),
            Self::Push => WireKind::Push,
            Self::Group => WireKind::Group,
            Self::Snmp(spec) => WireKind::Snmp(spec.map_secrets(&mut map_phase5)?),
            Self::Mysql(spec) => WireKind::Mysql(spec.map_secrets(&mut map_phase5)?),
            Self::Postgres(spec) => WireKind::Postgres(spec.map_secrets(&mut map_phase5)?),
            Self::SqlServer(spec) => WireKind::SqlServer(spec.map_secrets(&mut map_phase5)?),
            Self::Mongodb(spec) => WireKind::Mongodb(spec.map_secrets(&mut map_phase5)?),
            Self::Redis(spec) => WireKind::Redis(spec.map_secrets(&mut map_phase5)?),
            Self::Smtp(spec) => WireKind::Smtp(spec),
            Self::GrpcKeyword(spec) => WireKind::GrpcKeyword(spec.map_secrets(&mut map_phase5)?),
            Self::Mqtt(spec) => WireKind::Mqtt(spec.map_secrets(&mut map_phase5)?),
            Self::RabbitMq(spec) => WireKind::RabbitMq(spec.map_secrets(&mut map_phase5)?),
            Self::KafkaProducer(spec) => WireKind::KafkaProducer(spec.map_secrets(&mut map_phase5)?),
            Self::Radius(spec) => WireKind::Radius(spec.map_secrets(&mut map_phase5)?),
            Self::SipOptions(spec) => WireKind::SipOptions(spec),
            Self::WebSocketUpgrade(spec) => WireKind::WebSocketUpgrade(spec.map_secrets(&mut map_phase5)?),
            Self::Docker(spec) => WireKind::Docker(spec),
            Self::GameServer(spec) => WireKind::GameServer(spec),
            Self::TailscalePing(spec) => WireKind::TailscalePing(spec),
            Self::Globalping(spec) => WireKind::Globalping(spec.map_secrets(&mut map_phase5)?),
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
        let proxy = self
            .proxy
            .map(|spec| -> Result<_> {
                let auth = spec
                    .auth
                    .map(|auth| -> Result<_> {
                        Ok(BasicAuth {
                            username: map(HttpField::ProxyUsername, auth.username)?,
                            password: map(HttpField::ProxyPassword, auth.password)?,
                        })
                    })
                    .transpose()?;
                Ok(ProxySpec {
                    scheme: spec.scheme,
                    host: spec.host,
                    port: spec.port,
                    auth,
                })
            })
            .transpose()?;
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
            proxy,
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
            HttpField::ProxyUsername => self.proxy.as_ref()?.auth.as_ref().map(|auth| &auth.username),
            HttpField::ProxyPassword => self.proxy.as_ref()?.auth.as_ref().map(|auth| &auth.password),
        }
    }
}

impl Kind {
    pub(crate) fn phase5_secret(&self, field: &str) -> Option<&Secret> {
        match self {
            Self::Snmp(spec) => spec.secret(field),
            Self::Mysql(spec) => spec.secret(field),
            Self::Postgres(spec) => spec.secret(field),
            Self::SqlServer(spec) => spec.secret(field),
            Self::Mongodb(spec) => spec.secret(field),
            Self::Redis(spec) => spec.secret(field),
            Self::GrpcKeyword(spec) => spec.secret(field),
            Self::Mqtt(spec) => spec.secret(field),
            Self::RabbitMq(spec) => spec.secret(field),
            Self::KafkaProducer(spec) => spec.secret(field),
            Self::Radius(spec) => spec.secret(field),
            Self::WebSocketUpgrade(spec) => spec.secret(field),
            Self::Globalping(spec) => spec.secret(field),
            _ => None,
        }
    }
}

impl<S> WireKind<S> {
    pub(crate) fn is_same_phase5_target(&self, prior: &Kind) -> bool {
        match (self, prior) {
            (Self::Snmp(next), Kind::Snmp(prior)) => {
                next.host == prior.host && next.port == prior.port && next.version == prior.version
            }
            (Self::Mysql(next), Kind::Mysql(prior)) => {
                next.host == prior.host
                    && next.port == prior.port
                    && next.database == prior.database
                    && next.tls == prior.tls
            }
            (Self::Postgres(next), Kind::Postgres(prior)) => {
                next.host == prior.host
                    && next.port == prior.port
                    && next.database == prior.database
                    && next.tls == prior.tls
            }
            (Self::SqlServer(next), Kind::SqlServer(prior)) => {
                next.host == prior.host
                    && next.port == prior.port
                    && next.database == prior.database
                    && next.tls == prior.tls
            }
            (Self::Mongodb(next), Kind::Mongodb(prior)) => {
                next.host == prior.host
                    && next.port == prior.port
                    && next.database == prior.database
                    && next.auth_database == prior.auth_database
                    && next.tls == prior.tls
            }
            (Self::Redis(next), Kind::Redis(prior)) => {
                next.host == prior.host && next.port == prior.port && next.tls == prior.tls
            }
            (Self::GrpcKeyword(next), Kind::GrpcKeyword(prior)) => {
                next.address == prior.address
                    && next.tls == prior.tls
                    && next.service == prior.service
                    && next.method == prior.method
            }
            (Self::Mqtt(next), Kind::Mqtt(prior)) => {
                next.host == prior.host && next.port == prior.port && next.tls == prior.tls
            }
            (Self::RabbitMq(next), Kind::RabbitMq(prior)) => {
                next.host == prior.host
                    && next.port == prior.port
                    && next.tls == prior.tls
                    && next.virtual_host == prior.virtual_host
            }
            (Self::KafkaProducer(next), Kind::KafkaProducer(prior)) => {
                next.bootstrap == prior.bootstrap && next.tls == prior.tls
            }
            (Self::Radius(next), Kind::Radius(prior)) => next.host == prior.host && next.port == prior.port,
            (Self::WebSocketUpgrade(next), Kind::WebSocketUpgrade(prior)) => next.url.origin() == prior.url.origin(),
            // The token only ever goes to Globalping, whatever the target.
            (Self::Globalping(_), Kind::Globalping(_)) => true,
            _ => false,
        }
    }

    pub(crate) fn split_websocket_query(&mut self, secret: impl FnOnce(&str) -> S) -> Result<()> {
        if let Self::WebSocketUpgrade(spec) = self {
            if let Some(query) = spec.url.query() {
                if spec.query.is_some() {
                    return Err(crate::error::invalid("query"));
                }
                spec.query = Some(secret(query));
                spec.url.set_query(None);
            }
        }
        Ok(())
    }
}

impl HttpField<'_> {
    pub(crate) fn is_proxy(self) -> bool {
        matches!(self, Self::ProxyUsername | Self::ProxyPassword)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Header(_) => "headers",
            Self::Body => "body",
            Self::Username | Self::Password => "basic_auth",
            Self::ProxyUsername | Self::ProxyPassword => "proxy_auth",
        }
    }
}

impl<S> HttpSpec<S> {
    /// What the saved credentials were entered for. A stricter certificate check changes nothing.
    pub(crate) fn same_route(&self, prior: &HttpSpec) -> bool {
        let direct = self.proxy.is_none() && prior.proxy.is_none();
        self.url.origin() == prior.url.origin()
            && (direct || self.same_proxy(prior))
            && (prior.ignore_tls || !self.ignore_tls)
    }

    /// A shared front end picks the site by this header, whatever the address says.
    pub(crate) fn same_host_header(&self, prior: &HttpSpec, entered: impl Fn(&S) -> Option<&Secret>) -> bool {
        let next = self.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("host"));
        match (
            next.map(|(_, value)| entered(value)),
            prior.secret(HttpField::Header("host")),
        ) {
            (None, None) | (Some(None), Some(_)) => true,
            (Some(Some(next)), Some(prior)) => next == prior,
            _ => false,
        }
    }

    pub(crate) fn same_proxy(&self, prior: &HttpSpec) -> bool {
        self.proxy
            .as_ref()
            .zip(prior.proxy.as_ref())
            .is_some_and(|(next, prior)| {
                next.scheme == prior.scheme && next.host == prior.host && next.port == prior.port
            })
    }
}
