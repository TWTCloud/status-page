use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{Context, Error, Result};
use crate::monitor::valid_web_url;
use crate::store::OrgScope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Webhook,
    Discord,
    Email,
    Sms,
    Slack,
    Teams,
    Telegram,
    Ntfy,
    Gotify,
    Pushover,
    Matrix,
    GoogleChat,
    Mattermost,
}

impl Kind {
    pub(crate) const ALL: [Self; 13] = [
        Self::Email,
        Self::Sms,
        Self::Slack,
        Self::Teams,
        Self::Telegram,
        Self::Ntfy,
        Self::Gotify,
        Self::Pushover,
        Self::Matrix,
        Self::GoogleChat,
        Self::Mattermost,
        Self::Webhook,
        Self::Discord,
    ];

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Discord => "discord",
            Self::Email => "email",
            Self::Sms => "sms",
            Self::Slack => "slack",
            Self::Teams => "teams",
            Self::Telegram => "telegram",
            Self::Ntfy => "ntfy",
            Self::Gotify => "gotify",
            Self::Pushover => "pushover",
            Self::Matrix => "matrix",
            Self::GoogleChat => "google_chat",
            Self::Mattermost => "mattermost",
        }
    }

    pub(crate) fn from_code(code: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.code() == code)
            .ok_or(Error::Code("invalid channel type"))
    }

    pub(crate) const fn fields(self) -> &'static [Field] {
        use Field::*;
        match self {
            Self::Webhook | Self::Discord | Self::Slack | Self::Teams | Self::GoogleChat | Self::Mattermost => &[Url],
            Self::Email => &[Recipient],
            Self::Sms => &[SmsContact],
            Self::Telegram => &[BotToken, ChatId],
            Self::Ntfy => &[Server, Topic, Token],
            Self::Gotify => &[Server, AppToken],
            Self::Pushover => &[AppToken, UserKey],
            Self::Matrix => &[Server, AccessToken, RoomId],
        }
    }

    // Preserve the ciphertext plaintext format understood by Phase 1 import.
    const fn uses_legacy_url(self) -> bool {
        matches!(self, Self::Webhook | Self::Discord)
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Field {
    Url,
    Recipient,
    SmsContact,
    BotToken,
    ChatId,
    Server,
    Topic,
    Token,
    AppToken,
    UserKey,
    AccessToken,
    RoomId,
}

impl Field {
    pub(crate) const ALL: [Self; 12] = [
        Self::Url,
        Self::Recipient,
        Self::SmsContact,
        Self::BotToken,
        Self::ChatId,
        Self::Server,
        Self::Topic,
        Self::Token,
        Self::AppToken,
        Self::UserKey,
        Self::AccessToken,
        Self::RoomId,
    ];

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::Recipient => "recipient",
            Self::SmsContact => "sms_contact",
            Self::BotToken => "bot_token",
            Self::ChatId => "chat_id",
            Self::Server => "server",
            Self::Topic => "topic",
            Self::Token => "token",
            Self::AppToken => "app_token",
            Self::UserKey => "user_key",
            Self::AccessToken => "access_token",
            Self::RoomId => "room_id",
        }
    }

    pub(crate) const fn required(self) -> bool {
        !matches!(self, Self::Token)
    }

    pub(crate) fn valid(self, value: &Secret) -> bool {
        let value = value.expose();
        if value.is_empty() || value.len() > 4096 || value.contains(char::is_control) {
            return false;
        }
        match self {
            Self::Url => Url::parse(value).is_ok_and(|url| valid_web_url(&url)),
            Self::Server => Url::parse(value).is_ok_and(|url| valid_web_url(&url) && url.query().is_none()),
            Self::Recipient => value.len() <= 254 && value.parse::<lettre::Address>().is_ok(),
            Self::SmsContact => value.parse::<i64>().is_ok_and(|id| id > 0),
            Self::BotToken => value.split_once(':').is_some_and(|(id, token)| {
                !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) && identifier(token, 128)
            }),
            Self::ChatId => value.strip_prefix('@').map_or_else(
                || value.parse::<i64>().is_ok_and(|id| id != 0),
                |name| identifier(name, 64),
            ),
            Self::Topic => identifier(value, 64),
            Self::Token | Self::AppToken | Self::UserKey | Self::AccessToken => {
                value.bytes().all(|byte| byte.is_ascii_graphic())
            }
            // An alias (`#room:server`) is not accepted by the send endpoint.
            Self::RoomId => {
                value.len() > 1 && value.starts_with('!') && value.bytes().all(|byte| byte.is_ascii_graphic())
            }
        }
    }
}

fn identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[derive(Default, PartialEq, Eq)]
pub(crate) struct Credentials(pub(crate) BTreeMap<Field, Secret>);

impl Credentials {
    pub(crate) fn open(kind: Kind, scope: OrgScope, key: &Key, config: &[u8]) -> Result<Self> {
        let secret = open_with_aad(key, config, &scope.aad(b'n'))?;
        if kind.uses_legacy_url() {
            return Ok(Self(if secret.expose().is_empty() {
                BTreeMap::new()
            } else {
                BTreeMap::from([(Field::Url, secret)])
            }));
        }
        serde_json::from_str(secret.expose())
            .map(Self)
            .or_code("invalid sealed channel configuration")
    }

    pub(crate) fn seal(&self, kind: Kind, scope: OrgScope, key: &Key) -> Result<Vec<u8>> {
        let aad = scope.aad(b'n');
        if kind.uses_legacy_url() {
            return seal_with_aad(key, self.get(Field::Url).map_or("", Secret::expose), &aad);
        }
        let plain: BTreeMap<_, _> = self.0.iter().map(|(field, value)| (field, value.expose())).collect();
        let encoded = Zeroizing::new(serde_json::to_string(&plain).or_code("cannot encode channel configuration")?);
        seal_with_aad(key, &encoded, &aad)
    }

    pub(crate) fn get(&self, field: Field) -> Option<&Secret> {
        self.0.get(&field)
    }

    /// Also true without a server: these credentials then have nowhere new to go.
    pub(crate) fn same_server(&self, prior: &Self) -> bool {
        let address = |credentials: &Self| {
            credentials
                .get(Field::Server)
                .and_then(|url| Url::parse(url.expose()).ok())
        };
        let server = address(self);
        server.is_none() || server == address(prior)
    }
}
