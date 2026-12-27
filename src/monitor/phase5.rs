//! Stored protocol settings are independent of the compiled probe drivers.

pub(crate) mod schema;

use super::{valid_host, BasicAuth, FieldError, Kind};
use crate::crypto::Secret;
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::Url;

macro_rules! spec {
    ($name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty,)* } secrets { $($secret:ident),* }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields, bound(deserialize = "S: Deserialize<'de>"))]
        pub struct $name<S = Secret> {
            $($(#[$attr])* pub $field: $ty,)*
            $(#[serde(skip_serializing_if = "Option::is_none")] pub $secret: Option<S>,)*
        }

        impl<S> $name<S> {
            pub(crate) fn map_secrets<T>(self, mut map: impl FnMut(&'static str, S) -> Result<T>) -> Result<$name<T>> {
                Ok($name {
                    $($field: self.$field,)*
                    $($secret: self.$secret.map(|value| map(stringify!($secret), value)).transpose()?,)*
                })
            }
        }

        impl $name {
            pub(crate) fn secret(&self, field: &str) -> Option<&Secret> {
                match field {
                    $(stringify!($secret) => self.$secret.as_ref(),)*
                    _ => None,
                }
            }
        }
    };
}

macro_rules! ports {
    ($($name:ident = $value:literal),+ $(,)?) => { $(fn $name() -> u16 { $value })+ };
}

ports!(
    snmp_port = 161,
    mysql_port = 3306,
    postgres_port = 5432,
    sqlserver_port = 1433,
    mongodb_port = 27017,
    redis_port = 6379,
    radius_port = 1812
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum TlsMode {
    Plain,
    Verified {
        #[serde(skip_serializing_if = "Option::is_none")]
        ca_pem: Option<String>,
    },
}

impl TlsMode {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }

    pub fn ca_pem(&self) -> Option<&str> {
        match self {
            Self::Plain => None,
            Self::Verified { ca_pem } => ca_pem.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Null,
    Boolean(bool),
    Number(serde_json::Number),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Equality {
    pub column: String,
    pub value: Scalar,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlRead {
    pub relation: String,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub where_equal: Option<Equality>,
}

/// A generated read and its separately bound parameter, when configured.
pub struct SqlStatement<'a> {
    pub sql: String,
    pub parameter: Option<&'a Scalar>,
}

impl SqlRead {
    pub fn statement(&self, dialect: SqlDialect) -> std::result::Result<SqlStatement<'_>, FieldError> {
        let relation = dialect.quote_relation(&self.relation)?;
        let column = dialect.quote_identifier(&self.column)?;
        let select = if dialect == SqlDialect::SqlServer {
            "SELECT TOP (1)"
        } else {
            "SELECT"
        };
        let mut sql = format!("{select} {column} FROM {relation}");
        let mut parameter = None;
        if let Some(filter) = &self.where_equal {
            use std::fmt::Write;
            let column = dialect.quote_identifier(&filter.column)?;
            let placeholder = dialect.parameter();
            match dialect {
                SqlDialect::Mysql => write!(sql, " WHERE {column} <=> {placeholder}"),
                SqlDialect::Postgres => write!(sql, " WHERE {column} IS NOT DISTINCT FROM {placeholder}"),
                SqlDialect::SqlServer => write!(
                    sql,
                    " WHERE {column} = {placeholder} OR ({column} IS NULL AND {placeholder} IS NULL)"
                ),
            }
            .expect("writing to String");
            parameter = Some(&filter.value);
        }
        if dialect != SqlDialect::SqlServer {
            sql.push_str(" LIMIT 1");
        }
        Ok(SqlStatement { sql, parameter })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Mysql,
    Postgres,
    SqlServer,
}

impl SqlDialect {
    pub fn quote_identifier(self, name: &str) -> std::result::Result<String, FieldError> {
        if !identifier(name) {
            return Err(FieldError::invalid("identifier"));
        }
        Ok(match self {
            Self::Mysql => format!("`{name}`"),
            Self::Postgres => format!("\"{name}\""),
            Self::SqlServer => format!("[{name}]"),
        })
    }

    pub fn quote_relation(self, name: &str) -> std::result::Result<String, FieldError> {
        let components: Vec<_> = name.split('.').collect();
        if components.len() > 2 {
            return Err(FieldError::invalid("relation"));
        }
        components
            .into_iter()
            .map(|name| self.quote_identifier(name))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map(|names| names.join("."))
    }

    /// Use the returned placeholder and bind the scalar through the driver.
    pub fn parameter(self) -> &'static str {
        match self {
            Self::Mysql => "?",
            Self::Postgres => "$1",
            Self::SqlServer => "@P1",
        }
    }
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 63
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MongoRead {
    pub collection: String,
    pub where_equal: MongoEquality,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MongoEquality {
    pub field: String,
    pub value: Scalar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnmpVersion {
    V1,
    V2c,
    V3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnmpSecurity {
    NoAuthNoPriv,
    AuthNoPriv,
    AuthPriv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnmpAuth {
    Sha256,
    Sha1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnmpPrivacy {
    Aes128Cfb,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operator", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum SnmpCondition {
    Equals(Scalar),
    Contains(String),
    Lt(serde_json::Number),
    Le(serde_json::Number),
    Gt(serde_json::Number),
    Ge(serde_json::Number),
}

spec!(SnmpSpec {
    host: String,
    #[serde(default = "snmp_port")] port: u16,
    version: SnmpVersion,
    oid: String,
    condition: SnmpCondition,
    #[serde(skip_serializing_if = "Option::is_none")] security: Option<SnmpSecurity>,
    #[serde(skip_serializing_if = "Option::is_none")] auth_protocol: Option<SnmpAuth>,
    #[serde(skip_serializing_if = "Option::is_none")] privacy_protocol: Option<SnmpPrivacy>,
} secrets { community, security_name, auth_passphrase, privacy_passphrase });

macro_rules! sql_spec {
    ($name:ident, $port:literal) => {
        spec!($name {
            host: String,
            #[serde(default = $port)] port: u16,
            database: String,
            tls: TlsMode,
            #[serde(skip_serializing_if = "Option::is_none")] read: Option<SqlRead>,
        } secrets { username, password });
    };
}

sql_spec!(MysqlSpec, "mysql_port");
sql_spec!(PostgresSpec, "postgres_port");
sql_spec!(SqlServerSpec, "sqlserver_port");

spec!(MongodbSpec {
    host: String,
    #[serde(default = "mongodb_port")] port: u16,
    database: String,
    auth_database: String,
    tls: TlsMode,
    #[serde(skip_serializing_if = "Option::is_none")] read: Option<MongoRead>,
} secrets { username, password });

spec!(RedisSpec {
    host: String,
    #[serde(default = "redis_port")] port: u16,
    tls: TlsMode,
    #[serde(default)] database: u32,
    #[serde(skip_serializing_if = "Option::is_none")] key: Option<String>,
} secrets { username, password });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpMode {
    Plain,
    Starttls,
    ImplicitTls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpSpec {
    pub host: String,
    pub port: u16,
    pub tls: SmtpMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
pub enum GrpcSchema {
    DescriptorSet { data: String },
    ProtoFiles { files: BTreeMap<String, String> },
}

spec!(GrpcKeywordSpec {
    address: Endpoint,
    service: String,
    method: String,
    tls: TlsMode,
    schema: GrpcSchema,
    keyword: String,
    #[serde(default)] inverted: bool,
} secrets { request, authorization });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MqttSubscription {
    pub topic: String,
    pub payload: String,
}

spec!(MqttSpec {
    host: String,
    port: u16,
    tls: TlsMode,
    #[serde(skip_serializing_if = "Option::is_none")] subscription: Option<MqttSubscription>,
} secrets { username, password });

spec!(RabbitMqSpec {
    host: String,
    port: u16,
    virtual_host: String,
    tls: TlsMode,
} secrets { username, password });

spec!(KafkaProducerSpec {
    bootstrap: Vec<Endpoint>,
    topic: String,
    partition: u32,
    tls: TlsMode,
} secrets { username, password });

spec!(RadiusSpec {
    host: String,
    #[serde(default = "radius_port")] port: u16,
} secrets { username, password, shared_secret });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SipTransport {
    Udp,
    Tcp,
    Tls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SipOptionsSpec {
    pub uri: Url,
    pub host: String,
    pub port: u16,
    pub transport: SipTransport,
    #[serde(default = "sip_statuses")]
    pub statuses: Vec<u16>,
}

fn sip_statuses() -> Vec<u16> {
    vec![200]
}

spec!(WebSocketUpgradeSpec {
    url: Url,
    #[serde(skip_serializing_if = "Option::is_none")] subprotocol: Option<String>,
} secrets { authorization, query });

impl WebSocketUpgradeSpec {
    pub fn request_url(&self) -> Url {
        let mut url = self.url.clone();
        url.set_query(self.query.as_ref().map(Secret::expose));
        url
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DockerSpec {
    pub container: String,
    /// HTTP(S) address of the Engine API. Without it, the socket the operator declared is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<Url>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameProtocol {
    /// Java Edition status, over TCP.
    Minecraft,
    /// A2S_INFO, over UDP: Source, GoldSource and most games sold on Steam.
    Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameServerSpec {
    pub host: String,
    pub port: u16,
    pub protocol: GameProtocol,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailscalePingSpec {
    pub host: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlobalpingMeasurement {
    Ping,
    Http,
    Dns,
}

spec!(GlobalpingSpec {
    measurement: GlobalpingMeasurement,
    /// URL for `http`, public host name or address otherwise.
    target: String,
    /// Country, city, network or cloud region, in the words of Globalping.
    location: String,
} secrets { token });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyScheme {
    Http,
    Https,
    Socks4,
    Socks4a,
    Socks5,
    #[serde(alias = "socks")]
    Socks5h,
}

impl ProxyScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks4 => "socks4",
            Self::Socks4a => "socks4a",
            Self::Socks5 => "socks5",
            Self::Socks5h => "socks5h",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "S: Deserialize<'de>"))]
pub struct ProxySpec<S = Secret> {
    pub scheme: ProxyScheme,
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<BasicAuth<S>>,
}

pub(super) fn validate_proxy(spec: &ProxySpec, check: &mut impl FnMut(bool, &'static str)) {
    check(valid_host(&spec.host), "proxy_host");
    check(spec.port != 0, "proxy_port");
    if let Some(auth) = &spec.auth {
        let username = auth.username.expose();
        let password = auth.password.expose();
        check(
            !matches!(spec.scheme, ProxyScheme::Socks4 | ProxyScheme::Socks4a)
                && !username.is_empty()
                && !password.is_empty()
                && !username.chars().any(char::is_control)
                && !password.chars().any(char::is_control)
                && (!matches!(spec.scheme, ProxyScheme::Http | ProxyScheme::Https) || !username.contains(':'))
                && (!matches!(spec.scheme, ProxyScheme::Socks5 | ProxyScheme::Socks5h)
                    || (username.len() <= 255 && password.len() <= 255)),
            "proxy_auth",
        );
    }
}

pub(super) fn validate(kind: &Kind, check: &mut impl FnMut(bool, &'static str)) {
    macro_rules! endpoint {
        ($spec:expr) => {{
            check(valid_host(&$spec.host), "host");
            check($spec.port != 0, "port");
        }};
    }
    macro_rules! credentials {
        ($spec:expr, $require_username:expr, $require_password:expr) => {{
            check(secret_valid(&$spec.username, $require_username), "username");
            check(secret_valid(&$spec.password, $require_password), "password");
        }};
    }
    macro_rules! tls {
        ($spec:expr, $required:expr) => {{
            check(!$required || $spec.tls.is_verified(), "tls_mode");
            check(
                $spec.tls.ca_pem().is_none_or(crate::probe::tls::valid_additional_ca),
                "ca_pem",
            );
        }};
    }
    macro_rules! sql {
        ($spec:expr, $dialect:expr, $required:expr) => {{
            endpoint!($spec);
            check(nonempty(&$spec.database, 255), "database");
            credentials!(
                $spec,
                $required || $spec.password.is_some(),
                $required || $spec.username.is_some()
            );
            tls!($spec, $required || $spec.password.is_some());
            if let Some(shape) = &$spec.read {
                check($dialect.quote_relation(&shape.relation).is_ok(), "relation");
                check(identifier(&shape.column), "column");
                if let Some(filter) = &shape.where_equal {
                    check(identifier(&filter.column), "where_column");
                    check(scalar_valid(&filter.value), "where_value");
                }
            }
        }};
    }
    match kind {
        Kind::Snmp(s) => {
            endpoint!(s);
            check(numeric_oid(&s.oid), "oid");
            check(
                match &s.condition {
                    SnmpCondition::Equals(value) => scalar_valid(value),
                    SnmpCondition::Contains(value) => nonempty(value, 4096),
                    _ => true,
                },
                "condition",
            );
            let v3 = s.version == SnmpVersion::V3;
            check(secret_state(&s.community, !v3), "community");
            check(secret_state(&s.security_name, v3), "security_name");
            check(s.security.is_some() == v3, "security");
            let auth = matches!(s.security, Some(SnmpSecurity::AuthNoPriv | SnmpSecurity::AuthPriv));
            let privacy = s.security == Some(SnmpSecurity::AuthPriv);
            check(s.auth_protocol.is_some() == auth, "auth_protocol");
            check(s.privacy_protocol.is_some() == privacy, "privacy_protocol");
            check(passphrase(&s.auth_passphrase, auth), "auth_passphrase");
            check(passphrase(&s.privacy_passphrase, privacy), "privacy_passphrase");
        }
        Kind::Mysql(s) => sql!(s, SqlDialect::Mysql, false),
        Kind::Postgres(s) => sql!(s, SqlDialect::Postgres, false),
        Kind::SqlServer(s) => sql!(s, SqlDialect::SqlServer, true),
        Kind::Mongodb(s) => {
            endpoint!(s);
            credentials!(s, true, true);
            tls!(s, true);
            check(nonempty(&s.database, 255), "database");
            check(nonempty(&s.auth_database, 255), "auth_database");
            if let Some(read) = &s.read {
                check(
                    nonempty(&read.collection, 255) && !read.collection.contains('$'),
                    "collection",
                );
                check(
                    nonempty(&read.where_equal.field, 255)
                        && read
                            .where_equal
                            .field
                            .split('.')
                            .all(|part| !part.is_empty() && !part.contains('$')),
                    "where_field",
                );
                check(scalar_valid(&read.where_equal.value), "where_value");
            }
        }
        Kind::Redis(s) => {
            endpoint!(s);
            credentials!(s, false, s.username.is_some());
            tls!(s, s.password.is_some());
            check(s.key.as_ref().is_none_or(|key| nonempty(key, 4096)), "key");
        }
        Kind::Smtp(s) => endpoint!(s),
        Kind::GrpcKeyword(s) => {
            endpoint!(s.address);
            tls!(s, false);
            check(s.service.split('.').all(identifier), "service");
            check(identifier(&s.method), "grpc_method");
            check(nonempty(&s.keyword, 4096), "keyword");
            check(
                match &s.schema {
                    GrpcSchema::DescriptorSet { data } => {
                        use base64::Engine;
                        nonempty(data, 1024 * 1024) && base64::engine::general_purpose::STANDARD.decode(data).is_ok()
                    }
                    GrpcSchema::ProtoFiles { files } => {
                        !files.is_empty()
                            && files.len() <= 32
                            && files.values().map(String::len).sum::<usize>() <= 256 * 1024
                            && files.keys().all(|path| {
                                path.len() <= 256
                                    && path.ends_with(".proto")
                                    && path.split('/').all(|part| {
                                        !part.is_empty()
                                            && !matches!(part, "." | "..")
                                            && part
                                                .bytes()
                                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                                    })
                            })
                    }
                },
                "schema",
            );
            check(
                s.request.as_ref().is_some_and(|v| {
                    v.expose().len() <= 256 * 1024 && serde_json::from_str::<serde_json::Value>(v.expose()).is_ok()
                }),
                "request",
            );
            check(header(&s.authorization), "authorization");
        }
        Kind::Mqtt(s) => {
            endpoint!(s);
            credentials!(s, s.password.is_some(), false);
            tls!(s, s.username.is_some() || s.password.is_some());
            if let Some(sub) = &s.subscription {
                check(nonempty(&sub.topic, 4096) && !sub.topic.contains(['+', '#']), "topic");
                check(sub.payload.len() <= 65536, "payload");
            }
        }
        Kind::RabbitMq(s) => {
            endpoint!(s);
            credentials!(s, true, true);
            tls!(s, true);
            check(nonempty(&s.virtual_host, 255), "virtual_host");
        }
        Kind::KafkaProducer(s) => {
            check(
                !s.bootstrap.is_empty()
                    && s.bootstrap.len() <= 16
                    && s.bootstrap.iter().all(|peer| valid_host(&peer.host) && peer.port != 0),
                "bootstrap",
            );
            check(
                nonempty(&s.topic, 249)
                    && !matches!(s.topic.as_str(), "." | "..")
                    && s.topic
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
                "topic",
            );
            check(i32::try_from(s.partition).is_ok(), "partition");
            credentials!(s, s.password.is_some(), s.username.is_some());
            tls!(s, s.password.is_some());
        }
        Kind::Radius(s) => {
            endpoint!(s);
            credentials!(s, true, true);
            check(s.username.as_ref().is_some_and(|v| v.expose().len() <= 253), "username");
            check(s.password.as_ref().is_some_and(|v| v.expose().len() <= 128), "password");
            check(secret_valid(&s.shared_secret, true), "shared_secret");
        }
        Kind::SipOptions(s) => {
            endpoint!(s);
            check(
                matches!(s.uri.scheme(), "sip" | "sips")
                    && s.uri.cannot_be_a_base()
                    && s.uri.query().is_none()
                    && s.uri.fragment().is_none()
                    && nonempty(s.uri.path(), 2048)
                    && !s.uri.path().contains(char::is_whitespace)
                    && s.uri.path().split_once('@').is_none_or(|(user, _)| !user.contains(':'))
                    && (s.uri.scheme() != "sips" || s.transport == SipTransport::Tls),
                "sip_uri",
            );
            check(
                !s.statuses.is_empty()
                    && s.statuses.len() <= 64
                    && s.statuses.iter().all(|code| (200..=699).contains(code)),
                "statuses",
            );
        }
        Kind::WebSocketUpgrade(s) => {
            check(
                matches!(s.url.scheme(), "ws" | "wss")
                    && s.url.host().is_some()
                    && s.url.username().is_empty()
                    && s.url.password().is_none()
                    && s.url.query().is_none()
                    && s.url.fragment().is_none(),
                "websocket_url",
            );
            check(header(&s.authorization), "authorization");
            check(secret_valid(&s.query, false), "query");
            check(
                s.subprotocol
                    .as_ref()
                    .is_none_or(|v| v.len() <= 255 && http::HeaderName::try_from(v).is_ok()),
                "subprotocol",
            );
        }
        Kind::GameServer(s) => endpoint!(s),
        Kind::Globalping(s) => {
            check(
                match s.measurement {
                    // Globalping publishes what it measures, and a query can hold a key.
                    GlobalpingMeasurement::Http => {
                        s.target.len() <= 2048
                            && Url::parse(&s.target)
                                .is_ok_and(|url| super::valid_web_url(&url) && url.query().is_none())
                    }
                    GlobalpingMeasurement::Ping | GlobalpingMeasurement::Dns => valid_host(&s.target),
                },
                "target",
            );
            check(
                nonempty(&s.location, 255) && !s.location.trim().is_empty(),
                "probe_location",
            );
            check(header(&s.token), "token");
        }
        Kind::TailscalePing(s) => check(
            valid_host(&s.host)
                && s.host
                    .parse()
                    .map_or(true, crate::probe::tailscale_ping::is_tailscale_address),
            "host",
        ),
        Kind::Docker(s) => {
            check(
                nonempty(&s.container, 255)
                    && s.container.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && s.container
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')),
                "container",
            );
            check(
                s.url
                    .as_ref()
                    .is_none_or(|url| super::valid_web_url(url) && url.query().is_none()),
                "docker_url",
            );
        }
        _ => {}
    }
}

fn nonempty(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.contains('\0')
}

fn scalar_valid(value: &Scalar) -> bool {
    !matches!(value, Scalar::Text(text) if text.len() > 4096)
}

fn secret_valid(value: &Option<Secret>, required: bool) -> bool {
    value.as_ref().map_or(!required, |v| nonempty(v.expose(), 4096))
}

fn secret_state(value: &Option<Secret>, required: bool) -> bool {
    if required {
        secret_valid(value, true)
    } else {
        value.is_none()
    }
}

fn passphrase(value: &Option<Secret>, required: bool) -> bool {
    secret_state(value, required) && value.as_ref().is_none_or(|v| v.expose().len() >= 8)
}

fn header(value: &Option<Secret>) -> bool {
    value
        .as_ref()
        .is_none_or(|v| nonempty(v.expose(), 4096) && http::HeaderValue::from_str(v.expose()).is_ok())
}

fn numeric_oid(oid: &str) -> bool {
    let mut arcs = oid.trim_start_matches('.').split('.');
    let parse_arc = |arc: &str| {
        (!arc.is_empty() && arc.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| arc.parse::<u32>().ok())
            .flatten()
    };
    let first = arcs.next().and_then(parse_arc);
    let second = arcs.next().and_then(parse_arc);
    oid.len() <= 512
        && !oid.starts_with("..")
        && matches!((first, second), (Some(0 | 1), Some(0..=39)) | (Some(2), Some(_)))
        && arcs.enumerate().all(|(index, arc)| {
            index < 126 && !arc.is_empty() && arc.bytes().all(|b| b.is_ascii_digit()) && arc.parse::<u32>().is_ok()
        })
}
