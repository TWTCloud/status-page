use super::{delivery, Followed, Subscribers, CONFIRM_WITHIN};
use crate::clock::DAY;
use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{invalid, Context, Error, Result};
use crate::http::admin::identity::{admit_sms_code, admit_sms_request};
use crate::monitor::valid_web_url;
use crate::public_json::PagePublication;
use crate::store::pages::{decode_enum, subscription_enabled_in, AuditActor, Locale};
use crate::store::public_status::PublishedPage;
use crate::store::quotas::{admit_sms, sms_remaining};
use crate::store::OrgScope;
use crate::target_policy::{is_refused, Targets};
use aws_lc_rs::{constant_time::verify_slices_are_equal, rand};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::header::{HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;
use tracing::instrument::WithSubscriber;
use url::Url;

pub(crate) const LIMIT_EVENT: &str = "sms_limit_reached";

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewaySettings {
    url: Url,
    country_prefixes: Vec<String>,
    daily_limit: u32,
    recipient_field: String,
    message_field: String,
    #[serde(default)]
    extra_fields: Map<String, Value>,
    idempotency_header: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayInput {
    settings: GatewaySettings,
    key: Option<Secret>,
}

#[derive(Serialize)]
pub(crate) struct GatewayView {
    settings: GatewaySettings,
    limit_reached: bool,
}

pub(crate) struct Gateway {
    settings: GatewaySettings,
    key: Secret,
}

impl GatewaySettings {
    fn validate(&self) -> Result<()> {
        if self.url.scheme() != "https" || !valid_web_url(&self.url) || self.url.query().is_some() {
            return Err(invalid("url"));
        }
        if self.daily_limit == 0 {
            return Err(invalid("daily_limit"));
        }
        if self.country_prefixes.is_empty()
            || self.country_prefixes.len() > 250
            || !self.country_prefixes.iter().all(|prefix| digits(prefix, 1, 3))
        {
            return Err(invalid("country_prefixes"));
        }
        if self.recipient_field == self.message_field
            || [&self.recipient_field, &self.message_field]
                .into_iter()
                .any(|field| field.trim().is_empty() || field.len() > 64 || field.contains(char::is_control))
        {
            return Err(invalid("recipient_field"));
        }
        if self.extra_fields.contains_key(&self.recipient_field)
            || self.extra_fields.contains_key(&self.message_field)
            || serde_json::to_vec(&self.extra_fields)
                .or_code("cannot encode gateway fields")?
                .len()
                > 4096
        {
            return Err(invalid("extra_fields"));
        }
        let header = self.idempotency_header.to_ascii_lowercase();
        if HeaderName::from_bytes(header.as_bytes()).is_err()
            || header.len() > 64
            || matches!(
                header.as_str(),
                "authorization"
                    | "proxy-authorization"
                    | "host"
                    | "content-type"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "upgrade"
                    | "te"
                    | "trailer"
                    | "expect"
            )
        {
            return Err(invalid("idempotency_header"));
        }
        Ok(())
    }

    fn allows(&self, number: &str) -> bool {
        digits(number, 4, 15) && self.country_prefixes.iter().any(|prefix| number.starts_with(prefix))
    }

    fn aad(&self, scope: OrgScope) -> String {
        format!("sms:gateway:v1:{}:{}", scope.org_id, self.url)
    }
}

fn digits(value: &str, min: usize, max: usize) -> bool {
    value.strip_prefix('+').is_some_and(|number| {
        (min..=max).contains(&number.len())
            && !number.starts_with('0')
            && number.bytes().all(|digit| digit.is_ascii_digit())
    })
}

pub(crate) fn address_aad(scope: OrgScope, page: i64) -> String {
    format!("page-subscriber:sms:v1:{}:{page}", scope.org_id)
}

fn token_aad(id: i64) -> String {
    format!("sms:token:v1:{id}")
}

fn stored_gateway(conn: &Connection, scope: OrgScope) -> Result<Option<(GatewaySettings, Vec<u8>)>> {
    conn.query_row(
        "SELECT settings, secret FROM sms_gateway WHERE org_id = ?1",
        [scope.org_id],
        |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
    )
    .optional()?
    .map(|(settings, key)| {
        Ok((
            serde_json::from_str(&settings).or_code("invalid stored gateway settings")?,
            key,
        ))
    })
    .transpose()
}

impl Gateway {
    pub(crate) fn load(conn: &Connection, scope: OrgScope, key: &Key) -> Result<Self> {
        let (settings, sealed) = stored_gateway(conn, scope)?.ok_or(Error::NotFound)?;
        let key = open_with_aad(key, &sealed, settings.aad(scope).as_bytes())?;
        Ok(Self { settings, key })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Incidents,
    Team,
    Test,
}

impl Purpose {
    fn code(self) -> &'static str {
        match self {
            Self::Incidents => "incidents",
            Self::Team => "team",
            Self::Test => "test",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Invitation {
    number: Secret,
    purpose: Purpose,
}

pub(crate) struct Sms {
    gateway: Gateway,
    number: Secret,
    text: String,
    idempotency: String,
}

pub(crate) enum Sent {
    Accepted,
    Retry,
    Refused,
}

impl Sms {
    pub(crate) fn for_team(
        tx: &Transaction<'_>,
        scope: OrgScope,
        key: &Key,
        id: i64,
        origin: &Url,
        (name, event, idempotency): (&str, &str, String),
        now: i64,
    ) -> Result<Option<Self>> {
        let (page, public_id, locale, address, token): (i64, String, Locale, Vec<u8>, Vec<u8>) = tx
            .query_row(
                "SELECT p.id, p.public_id, p.locale, s.address, s.sms_token FROM page_subscriber AS s
             JOIN status_page AS p ON (p.org_id, p.id) = (s.org_id, s.page_id)
             WHERE s.org_id = ?1 AND s.id = ?2 AND s.kind = 'sms' AND s.sms_purpose = 'team' AND s.sms_code IS NULL",
                params![scope.org_id, id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        decode_enum(row.get_ref(2)?.as_str()?, 2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        if !subscription_enabled_in(&scope, tx, page, "sms")? {
            return Err(Error::NotFound);
        }
        let gateway = Gateway::load(tx, scope, key)?;
        let number = open_with_aad(key, &address, address_aad(scope, page).as_bytes())?;
        if !gateway.settings.allows(number.expose()) {
            return Err(invalid("number"));
        }
        let words = |fr, en| if locale == Locale::Fr { fr } else { en };
        let state = match event {
            "up" => words("Rétabli", "Recovered"),
            "down" | "reminder" => words("En panne", "Down"),
            "certificate" => words("Expiration du certificat", "Certificate expiry"),
            "domain_expiry" => words("Expiration du domaine", "Domain expiry"),
            "domain_status" => words("État du domaine", "Domain status"),
            "domain_settings_changed" => words("Réglages DNS modifiés", "DNS settings changed"),
            "collector_offline" => words("Collecteur hors ligne", "Collector offline"),
            "collector_replay" => words("Résultats de collecte retardés", "Delayed collector results"),
            _ => words("Alerte d’équipe", "Team alert"),
        };
        let token = open_with_aad(key, &token, token_aad(id).as_bytes())?;
        let leave = super::leave_link(origin, &public_id, token.expose())?;
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
        let text = format!("{name} · {state}\n{} {leave}", words("Arrêter", "Stop"));
        if !admit_sms(tx, scope, gateway.settings.daily_limit, now)? {
            return Ok(None);
        }
        Ok(Some(Self {
            gateway,
            number,
            text,
            idempotency,
        }))
    }

    pub(super) fn request(&self, client: &reqwest::Client) -> Result<reqwest::Request> {
        let settings = &self.gateway.settings;
        let mut fields = settings.extra_fields.clone();
        fields.insert(settings.recipient_field.clone(), Value::from(self.number.expose()));
        fields.insert(settings.message_field.clone(), Value::from(self.text.as_str()));
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {}", self.gateway.key.expose())).or_code("invalid gateway key")?;
        auth.set_sensitive(true);
        client
            .post(settings.url.clone())
            .timeout(Duration::from_secs(8))
            .header(AUTHORIZATION, auth)
            .header(CONTENT_TYPE, "application/json")
            .header(&settings.idempotency_header, &self.idempotency)
            .body(serde_json::to_vec(&fields).or_code("cannot encode SMS")?)
            .build()
            .or_code("cannot build SMS request")
    }

    pub(crate) async fn send(&self, targets: &Targets, fallback: &reqwest::Client) -> Result<Sent> {
        let guard = targets.guard();
        let client = match &guard {
            Some(guard) if !guard.allows_url(&self.gateway.settings.url) => return Ok(Sent::Refused),
            Some(guard) => guard.client(false),
            None => fallback,
        };
        Ok(
            match client
                .execute(self.request(client)?)
                .with_subscriber(tracing::Dispatch::none())
                .await
            {
                Ok(response) if response.status().is_success() => Sent::Accepted,
                Ok(response) if response.status().is_server_error() || response.status().as_u16() == 429 => Sent::Retry,
                Err(error) if !is_refused(&error) => Sent::Retry,
                _ => Sent::Refused,
            },
        )
    }
}

impl Subscribers {
    pub(crate) async fn sms_gateway(&self, scope: OrgScope) -> Result<Option<GatewayView>> {
        let now = (self.clock)();
        self.store
            .read(move |conn| {
                stored_gateway(conn, scope)?
                    .map(|(settings, _)| {
                        let limit_reached = sms_remaining(conn, scope, settings.daily_limit, now)? == 0;
                        Ok(GatewayView {
                            settings,
                            limit_reached,
                        })
                    })
                    .transpose()
            })
            .await
    }

    pub(crate) async fn set_sms_gateway(&self, scope: OrgScope, input: GatewayInput, targets: Targets) -> Result<()> {
        let GatewayInput { settings, key } = input;
        settings.validate()?;
        if targets.guard().is_some_and(|guard| !guard.allows_url(&settings.url)) {
            return Err(invalid("url"));
        }
        let instance_key = self.key.clone();
        self.store
            .write(move |tx| {
                let previous = stored_gateway(tx, scope)?;
                let secret = match key {
                    Some(key)
                        if !key.expose().is_empty()
                            && key.expose().len() <= 4096
                            && key.expose().bytes().all(|byte| byte.is_ascii_graphic()) =>
                    {
                        seal_with_aad(&instance_key, key.expose(), settings.aad(scope).as_bytes())?
                    }
                    None => previous
                        .as_ref()
                        .filter(|(old, _)| old.url == settings.url)
                        .map(|(_, secret)| secret.clone())
                        .ok_or_else(|| invalid("key"))?,
                    Some(_) => return Err(invalid("key")),
                };
                if previous
                    .as_ref()
                    .is_some_and(|(old, old_secret)| old != &settings || old_secret != &secret)
                {
                    // A gateway cannot deduplicate an earlier attempt made through a different connection.
                    tx.execute(
                        "DELETE FROM page_delivery WHERE org_id = ?1 AND attempts > 0 AND subscriber_id IN
                     (SELECT id FROM page_subscriber WHERE org_id = ?1 AND kind = 'sms')",
                        [scope.org_id],
                    )?;
                    tx.execute(
                        "DELETE FROM notification_outbox WHERE org_id = ?1 AND notification_id IN
                     (SELECT id FROM notification WHERE org_id = ?1 AND kind = 'sms')",
                        [scope.org_id],
                    )?;
                }
                tx.execute(
                    "INSERT INTO sms_gateway (org_id, settings, secret) VALUES (?1, ?2, ?3)
                 ON CONFLICT (org_id) DO UPDATE SET settings = excluded.settings, secret = excluded.secret",
                    params![
                        scope.org_id,
                        serde_json::to_string(&settings).or_code("cannot encode gateway settings")?,
                        secret
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub(crate) async fn invite_sms(
        &self,
        scope: OrgScope,
        actor: AuditActor,
        page: i64,
        input: Invitation,
    ) -> Result<bool> {
        let (repo, now) = (self.clone(), (self.clock)());
        self.layout
            .write(&scope, actor, "page.subscriber.invite", move |key, scope, tx| {
                if repo.pages.page_at_its_address(tx, scope, page)?.id() != page
                    || !subscription_enabled_in(scope, tx, page, "sms")?
                {
                    return Err(Error::NotFound);
                }
                let gateway = Gateway::load(tx, *scope, key)?;
                let number = input.number.expose();
                if !gateway.settings.allows(number) {
                    return Err(invalid("number"));
                }
                let digest = key.digest(&format!("sms:contact:{}", input.purpose.code()), number);
                let pending: u32 = tx.query_row(
                    "SELECT count(*) FROM page_delivery AS d JOIN page_subscriber AS s ON s.id = d.subscriber_id
                 WHERE d.org_id = ?1 AND s.kind = 'sms' AND d.expires_at > ?2",
                    params![scope.org_id, now],
                    |row| row.get(0),
                )?;
                let required = if input.purpose == Purpose::Test { 2 } else { 1 };
                if sms_remaining(tx, *scope, gateway.settings.daily_limit, now)? < pending.saturating_add(required)
                    || !admit_sms_request(tx, &URL_SAFE_NO_PAD.encode(key.digest("sms:limit", number)), now)?
                {
                    return Ok((false, page, None));
                }
                let code = u32::from_be_bytes(
                    rand::generate::<[u8; 4]>(&rand::SystemRandom::new())
                        .or_code("cannot generate SMS code")?
                        .expose(),
                ) % 1_000_000;
                let code = Secret::new(format!("{code:06}"));
                let until = now + CONFIRM_WITHIN;
                tx.execute(
                "DELETE FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'sms' AND sms_until <= ?3",
                params![scope.org_id, page, now],
            )?;
                let address = seal_with_aad(key, number, address_aad(*scope, page).as_bytes())?;
                let id: Option<i64> = tx
                    .query_row(
                        "INSERT INTO page_subscriber (org_id, page_id, kind, address, address_digest, whole_page,
                    every_update, created_at, sms_purpose, sms_code, sms_until)
                 VALUES (?1, ?2, 'sms', ?3, ?4, 1, 0, ?5, ?6, ?7, ?8)
                 ON CONFLICT (org_id, page_id, kind, address_digest) DO NOTHING RETURNING id",
                        params![
                            scope.org_id,
                            page,
                            address,
                            digest,
                            now,
                            input.purpose.code(),
                            key.digest("sms:code", code.expose()),
                            until
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = id {
                    let token = super::leave_token(key, *scope, page, id)?;
                    let token = seal_with_aad(key, &token, token_aad(id).as_bytes())?;
                    tx.execute(
                        "UPDATE page_subscriber SET sms_token = ?2 WHERE id = ?1",
                        params![id, token],
                    )?;
                    let request = seal_with_aad(key, code.expose(), format!("sms:code:v1:{id}").as_bytes())?;
                    tx.execute(
                    "INSERT INTO page_delivery (org_id, page_id, subscriber_id, request, expires_at, next_attempt_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![scope.org_id, page, id, request, until, now])?;
                }
                Ok((true, page, id))
            })
            .await
    }

    pub(crate) async fn sms_confirmation(
        &self,
        page: String,
        token: String,
        code: Option<Secret>,
    ) -> Result<(Followed, String, bool)> {
        let (repo, now) = (self.clone(), (self.clock)());
        self.store.write(move |tx| {
            let contact = repo.leaver(tx, &page, &token)?;
            let (scope, page, id) = (contact.scope, contact.page_id, contact.subscriber);
            if !subscription_enabled_in(&scope, tx, page, "sms")? {
                return Err(Error::NotFound);
            }
            let (purpose, digest): (String, Vec<u8>) = tx.query_row(
                "SELECT sms_purpose, sms_code FROM page_subscriber
                 WHERE org_id = ?1 AND page_id = ?2 AND id = ?3 AND kind = 'sms' AND sms_until > ?4",
                params![scope.org_id, page, id, now], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?.ok_or(Error::NotFound)?;
            let Some(code) = code else {
                return Ok((contact.followed, purpose, false));
            };
            let confirmed = admit_sms_code(tx, id, now)?
                && verify_slices_are_equal(&repo.key.digest("sms:code", code.expose().trim()), &digest).is_ok();
            if confirmed {
                tx.execute("DELETE FROM page_delivery WHERE org_id = ?1 AND page_id = ?2 AND subscriber_id = ?3",
                    params![scope.org_id, page, id])?;
                tx.execute("UPDATE page_subscriber SET sms_code = NULL, sms_until = NULL WHERE id = ?1", [id])?;
                if purpose == "test" {
                    tx.execute(
                        "INSERT INTO page_delivery (org_id, page_id, subscriber_id, request, expires_at, next_attempt_at)
                         VALUES (?1, ?2, ?3, X'', ?4, ?5)", params![scope.org_id, page, id, now + delivery::KEEP_FOR, now])?;
                }
            }
            Ok((contact.followed, purpose, confirmed))
        }).await
    }

    pub(super) fn sms_envelope(
        &self,
        tx: &Transaction<'_>,
        page: &PublishedPage,
        job: &delivery::Job,
        now: i64,
    ) -> Result<Option<Sms>> {
        let (scope, id) = (page.scope(), job.subscriber_id.ok_or(Error::NotFound)?);
        if !subscription_enabled_in(&scope, tx, page.id(), "sms")? {
            return Ok(None);
        }
        let (sealed, purpose, pending, token): (Vec<u8>, String, bool, Vec<u8>) = tx.query_row(
            "SELECT address, sms_purpose, sms_code IS NOT NULL, sms_token FROM page_subscriber
             WHERE org_id = ?1 AND page_id = ?2 AND id = ?3 AND kind = 'sms'",
            params![scope.org_id, page.id(), id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let gateway = Gateway::load(tx, scope, &self.key)?;
        let number = open_with_aad(&self.key, &sealed, address_aad(scope, page.id()).as_bytes())?;
        if !gateway.settings.allows(number.expose()) {
            return Ok(None);
        }
        let words = |fr, en| if page.locale() == Locale::Fr { fr } else { en };
        let leave = || {
            let token = open_with_aad(&self.key, &token, token_aad(id).as_bytes())?;
            super::leave_link(self.pages.path_origin(), page.public_id(), token.expose())
        };
        let text =
            match (&job.request, pending, purpose.as_str(), job.update_id) {
                (Some(request), true, _, _) => {
                    let code = open_with_aad(&self.key, request, format!("sms:code:v1:{id}").as_bytes())?;
                    let link = format!("{}/confirm", leave()?);
                    format!("{} {}\n{link}", words("Votre code SMS", "Your SMS code"), code.expose())
                }
                (Some(_), false, "test", _) => words("SMS d’essai TWT Status.", "TWT Status test SMS.").into(),
                (None, false, "incidents", Some(update)) => {
                    let (name, status): (String, crate::store::incidents::IncidentStatus) = tx.query_row(
                    "SELECT i.name, u.status FROM incident_update AS u JOIN incident AS i ON i.org_id = u.org_id
                     AND i.id = u.incident_id WHERE i.org_id = ?1 AND i.page_id = ?2 AND u.id = ?3
                     AND i.published_at IS NOT NULL", params![scope.org_id, page.id(), update],
                    |row| Ok((row.get(0)?, row.get(1)?))).optional()?.ok_or(Error::NotFound)?;
                    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
                    let state = super::message::status(page.locale(), status);
                    let leave = leave()?;
                    format!(
                        "{name} · {state}\n{}\n{} {leave}",
                        page.canonical_url(),
                        words("Arrêter", "Stop")
                    )
                }
                _ => return Ok(None),
            };
        if !admit_sms(tx, scope, gateway.settings.daily_limit, now)? {
            return Ok(None);
        }
        let idempotency = URL_SAFE_NO_PAD.encode(self.key.digest("sms:page-delivery", &job.id.to_string()));
        Ok(Some(Sms {
            gateway,
            number,
            text,
            idempotency,
        }))
    }
}

pub(crate) fn queue_limit_alert(tx: &Transaction<'_>, scope: OrgScope, now: i64) -> Result<()> {
    let day = now.div_euclid(DAY);
    if tx.execute(
        "UPDATE sms_gateway SET alerted_day = ?2 WHERE org_id = ?1 AND alerted_day IS NOT ?2",
        params![scope.org_id, day],
    )? == 1
    {
        let mut event = crate::notify::test_event(scope, now);
        event.beat.msg = LIMIT_EVENT.into();
        let payload = serde_json::to_string(&event).or_code("cannot encode SMS limit alert")?;
        tx.execute(
            "INSERT INTO notification_outbox (org_id, notification_id, payload, created_at, next_attempt_at)
             SELECT org_id, id, ?2, ?3, ?3 FROM notification WHERE org_id = ?1 AND enabled = 1
                AND is_default = 1 AND kind <> 'sms'",
            params![scope.org_id, payload, now],
        )?;
    }
    Ok(())
}
