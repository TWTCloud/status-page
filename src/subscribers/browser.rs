use super::{component_in, Subscribers, Visit, MAX_COMPONENTS};
use crate::crypto::{open_with_aad, seal_with_aad};
use crate::error::{invalid, Context, Error, Result};
use crate::http::admin::identity::{admit_subscription, Admission};
use crate::public_json::PagePublication;
use crate::store::pages::subscription_enabled_in;
use crate::store::public_status::PublishedPage;
use crate::target_policy::{Guard, TargetRules, Targets, CHECKS_PER_MINUTE};
use aws_lc_rs::signature::KeyPair;
use aws_lc_rs::{aead, agreement, hkdf, rand, signature};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use reqwest::StatusCode;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use url::Url;
use zeroize::Zeroizing;

pub(crate) const VAPID_KEY_AAD: &[u8] = b"page-subscriber:vapid:v1";
const BAD_KEY: &str = "invalid browser key";
const MAX_CONTENT: usize = 3993;
const MAX_SUBSCRIBERS_PER_PAGE: i64 = 1000;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum BrowserRequest {
    Key,
    Subscribe {
        endpoint: String,
        p256dh: String,
        auth: String,
        #[serde(default)]
        components: Option<Vec<String>>,
        #[serde(default)]
        every_update: bool,
    },
    Unsubscribe {
        endpoint: String,
        p256dh: String,
        auth: String,
    },
}

pub(crate) enum BrowserReply {
    Key(String),
    Done,
    Busy,
    Full,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Address {
    endpoint: String,
    p256dh: String,
    auth: String,
    pub page_url: String,
}

#[derive(Serialize)]
pub(super) struct Notice {
    pub title: String,
    pub body: String,
    pub url: String,
    pub tag: String,
}

pub(super) enum Push {
    Sent,
    Gone,
    Retry,
    Drop,
}

impl Subscribers {
    pub(crate) async fn browser(&self, visit: Visit, origin: String, request: BrowserRequest) -> Result<BrowserReply> {
        let (repo, now) = (self.clone(), (self.clock)());
        self.store
            .write(move |tx| {
                let page = repo.pages.page_for_visitor(tx, &visit.host, visit.slug.as_deref())?;
                let url = Url::parse(page.canonical_url()).or_code("invalid page address")?;
                if url.scheme() != "https"
                    || url.origin().ascii_serialization() != origin
                    || (url.path() == "/") != visit.slug.is_none()
                {
                    return Err(Error::NotFound);
                }
                let scope = page.scope();
                if !matches!(request, BrowserRequest::Unsubscribe { .. })
                    && !subscription_enabled_in(&scope, tx, page.id(), "browser")?
                {
                    return Err(Error::NotFound);
                }
                let (endpoint, p256dh, auth, choices) = match request {
                    BrowserRequest::Key => {
                        return Ok(BrowserReply::Key(B64.encode(repo.vapid(tx)?.public_key().as_ref())))
                    }
                    BrowserRequest::Subscribe {
                        endpoint,
                        p256dh,
                        auth,
                        components,
                        every_update,
                    } => (endpoint, p256dh, auth, Some((components, every_update))),
                    BrowserRequest::Unsubscribe { endpoint, p256dh, auth } => (endpoint, p256dh, auth, None),
                };
                let endpoint = push_url(&endpoint)?;
                let address = Address {
                    endpoint: endpoint.into(),
                    p256dh,
                    auth,
                    page_url: url.into(),
                };
                let _ = address.keys()?;
                let digest = repo.key.digest("page-subscriber:browser", &address.endpoint);
                let aad = browser_aad(&page);
                if let Some((components, every_update)) = choices {
                    if components
                        .as_ref()
                        .is_some_and(|ids| ids.is_empty() || ids.len() > MAX_COMPONENTS)
                    {
                        return Err(invalid("components"));
                    }
                    let components = components
                        .map(|ids| {
                            ids.iter()
                                .map(|id| component_in(&scope, tx, page.id(), id))
                                .collect::<Result<_>>()
                        })
                        .transpose()?;
                    match admit_subscription(tx, visit.client, page.public_id(), &B64.encode(digest), now)? {
                        Admission::Granted => {}
                        Admission::Silent | Admission::Busy => return Ok(BrowserReply::Busy),
                    }
                    let full: bool = tx.query_row(
                        "SELECT count(*) >= ?4 AND count(*) FILTER (WHERE address_digest = ?3) = 0
                         FROM page_subscriber WHERE org_id = ?1 AND page_id = ?2 AND kind = 'browser'",
                        params![scope.org_id, page.id(), digest, MAX_SUBSCRIBERS_PER_PAGE],
                        |row| row.get(0),
                    )?;
                    if full {
                        return Ok(BrowserReply::Full);
                    }
                    let encoded =
                        Zeroizing::new(serde_json::to_string(&address).or_code("cannot encode browser address")?);
                    let sealed = seal_with_aad(&repo.key, &encoded, aad.as_bytes())?;
                    repo.save(
                        tx,
                        &page,
                        ("browser", &sealed, &digest),
                        (components, every_update),
                        now,
                    )?;
                } else {
                    let found: Option<(i64, Vec<u8>)> = tx
                        .query_row(
                            "SELECT id, address FROM page_subscriber
                     WHERE org_id = ?1 AND page_id = ?2 AND kind = 'browser' AND address_digest = ?3",
                            params![scope.org_id, page.id(), digest],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    if let Some((id, sealed)) = found {
                        let stored = repo.browser_address(&page, &sealed)?;
                        if stored.auth == address.auth
                            && stored.p256dh == address.p256dh
                            && stored.page_url == address.page_url
                        {
                            tx.execute("DELETE FROM page_subscriber WHERE id = ?1", [id])?;
                        }
                    }
                }
                Ok(BrowserReply::Done)
            })
            .await
    }

    pub(super) fn vapid(&self, tx: &Transaction<'_>) -> Result<signature::EcdsaKeyPair> {
        let sealed: Option<Vec<u8>> = tx
            .query_row("SELECT private_key FROM browser_push_key WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let pkcs8 = if let Some(sealed) = sealed {
            let encoded = open_with_aad(&self.key, &sealed, VAPID_KEY_AAD)?;
            Zeroizing::new(B64.decode(encoded.expose()).or_code(BAD_KEY)?)
        } else {
            let generated = signature::EcdsaKeyPair::generate_pkcs8(
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                &rand::SystemRandom::new(),
            )
            .or_code("cannot generate the browser signing key")?;
            let encoded = Zeroizing::new(B64.encode(generated.as_ref()));
            let sealed = seal_with_aad(&self.key, &encoded, VAPID_KEY_AAD)?;
            tx.execute(
                "INSERT INTO browser_push_key (id, private_key) VALUES (1, ?1)",
                [sealed],
            )?;
            Zeroizing::new(generated.as_ref().to_vec())
        };
        signature::EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8).or_code(BAD_KEY)
    }

    pub(super) fn browser_address(&self, page: &PublishedPage, sealed: &[u8]) -> Result<Address> {
        let opened = open_with_aad(&self.key, sealed, browser_aad(page).as_bytes())?;
        serde_json::from_str(opened.expose()).or_code("invalid saved browser address")
    }
}

fn browser_aad(page: &PublishedPage) -> String {
    format!("page-subscriber:browser:v1:{}:{}", page.scope().org_id, page.id())
}

fn push_url(value: &str) -> Result<Url> {
    let bad = || invalid("endpoint");
    if value.len() > 2048 || value.bytes().any(|byte| byte.is_ascii_control() || byte == b'\\') {
        return Err(bad());
    }
    let url = Url::parse(value).map_err(|_| bad())?;
    let host = url.host_str().ok_or_else(bad)?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
        || !(matches!(
            host,
            "fcm.googleapis.com" | "updates.push.services.mozilla.com" | "web.push.apple.com"
        ) || host.strip_suffix(".notify.windows.com").is_some_and(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        }))
    {
        return Err(bad());
    }
    Ok(url)
}

impl Address {
    fn keys(&self) -> Result<([u8; 65], [u8; 16])> {
        let decode = |key| B64.decode(key).map_err(|_| invalid("keys"));
        let public: [u8; 65] = decode(&self.p256dh)?.try_into().map_err(|_| invalid("keys"))?;
        let auth: [u8; 16] = decode(&self.auth)?.try_into().map_err(|_| invalid("keys"))?;
        if public[0] != 4
            || agreement::ParsedPublicKey::try_from(agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public))
                .is_err()
        {
            return Err(invalid("keys"));
        }
        Ok((public, auth))
    }

    pub(super) async fn send(
        &self,
        notice: &Notice,
        key: &signature::EcdsaKeyPair,
        targets: &Targets,
        now: i64,
        ttl: i64,
    ) -> Result<Push> {
        static PUBLIC: OnceLock<Result<Arc<Guard>>> = OnceLock::new();
        let guard = match targets.guard() {
            Some(guard) => guard,
            None => PUBLIC
                .get_or_init(|| {
                    let policy = Targets::default();
                    policy.restrict(Some(TargetRules {
                        checks_per_minute: CHECKS_PER_MINUTE,
                        denied_networks: Vec::new(),
                    }))?;
                    policy.guard().ok_or(Error::Code("missing browser delivery policy"))
                })
                .clone()?,
        };
        let url = push_url(&self.endpoint)?;
        let (public, auth) = self.keys()?;
        let payload = serde_json::to_vec(notice).or_code("cannot encode browser notification")?;
        let server = agreement::PrivateKey::generate(&agreement::ECDH_P256).or_code(BAD_KEY)?;
        let salt = rand::generate::<[u8; 16]>(&rand::SystemRandom::new())
            .or_code("cannot generate browser notification salt")?
            .expose();
        let body = encrypt(&payload, &public, &auth, &server, salt)?;
        let token = vapid_token(key, &url.origin().ascii_serialization(), now + 3600, &self.page_url)?;
        let mut authorization = reqwest::header::HeaderValue::from_str(&format!(
            "vapid t={token}, k={}",
            B64.encode(key.public_key().as_ref())
        ))
        .or_code("invalid browser authorization")?;
        authorization.set_sensitive(true);
        let response = guard
            .client(false)
            .post(url)
            .timeout(Duration::from_secs(8))
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", ttl.to_string())
            .header("Topic", &notice.tag)
            .header("Authorization", authorization)
            .body(body)
            .send()
            .await;
        Ok(match response {
            Ok(response) => Push::from(response.status()),
            Err(_) => Push::Retry,
        })
    }
}

impl From<StatusCode> for Push {
    fn from(status: StatusCode) -> Self {
        match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => Self::Gone,
            StatusCode::TOO_MANY_REQUESTS => Self::Retry,
            status if status.is_success() => Self::Sent,
            status if status.is_server_error() => Self::Retry,
            _ => Self::Drop,
        }
    }
}

fn vapid_token(key: &signature::EcdsaKeyPair, audience: &str, expires: i64, subject: &str) -> Result<String> {
    let claims = serde_json::json!({ "aud": audience, "exp": expires, "sub": subject });
    let signed = format!(
        "{}.{}",
        B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
        B64.encode(claims.to_string())
    );
    let signature = key
        .sign(&rand::SystemRandom::new(), signed.as_bytes())
        .or_code("cannot sign browser notification")?;
    Ok(format!("{signed}.{}", B64.encode(signature.as_ref())))
}

struct Length(usize);

impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn encrypt(
    payload: &[u8],
    public: &[u8; 65],
    auth: &[u8; 16],
    server: &agreement::PrivateKey,
    salt: [u8; 16],
) -> Result<Vec<u8>> {
    const FAILED: &str = "cannot encrypt browser notification";
    if payload.len() > MAX_CONTENT {
        return Err(Error::Code("browser notification too large"));
    }
    let server_public = server.compute_public_key().or_code(BAD_KEY)?;
    let recipient = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public);
    let mut ikm = Zeroizing::new([0; 32]);
    agreement::agree(server, recipient, Error::Code(BAD_KEY), |shared| {
        hkdf::Salt::new(hkdf::HKDF_SHA256, auth)
            .extract(shared)
            .expand(&[b"WebPush: info\0", public, server_public.as_ref()], Length(32))
            .or_code(FAILED)?
            .fill(&mut *ikm)
            .or_code(FAILED)
    })?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&*ikm);
    let mut cek = Zeroizing::new([0; 16]);
    prk.expand(&[b"Content-Encoding: aes128gcm\0"], Length(16))
        .or_code(FAILED)?
        .fill(&mut *cek)
        .or_code(FAILED)?;
    let mut nonce = [0; 12];
    prk.expand(&[b"Content-Encoding: nonce\0"], Length(12))
        .or_code(FAILED)?
        .fill(&mut nonce)
        .or_code(FAILED)?;

    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &*cek).or_code(FAILED)?);
    let mut body = Vec::with_capacity(4096);
    body.extend_from_slice(&salt);
    body.extend_from_slice(&4096_u32.to_be_bytes());
    body.push(65);
    body.extend_from_slice(server_public.as_ref());
    let start = body.len();
    body.extend_from_slice(payload);
    body.push(2);
    let tag = key
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut body[start..],
        )
        .or_code(FAILED)?;
    body.extend_from_slice(tag.as_ref());
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_https_endpoints_are_allowed() {
        for endpoint in [
            "https://fcm.googleapis.com/fcm/send/fixture",
            "https://updates.push.services.mozilla.com/wpush/v2/fixture",
            "https://web.push.apple.com/fixture",
            "https://wns2-am3p.notify.windows.com/fixture",
        ] {
            assert!(push_url(endpoint).is_ok(), "{endpoint}");
        }
        for endpoint in [
            "http://fcm.googleapis.com/fcm/send/fixture",
            "https://fcm.googleapis.com:444/fixture",
            "https://fcm.googleapis.com.example.org/fixture",
            "https://other.example.org@web.push.apple.com/fixture",
            "https://notify.windows.com.example.org/fixture",
            "https://web.push.apple.com/fixture#fragment",
            "https://192.0.2.1/fixture",
        ] {
            assert!(push_url(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn rfc8291_sections_5_and_appendix_a() {
        let private = B64.decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw").unwrap();
        let server = agreement::PrivateKey::from_private_key(&agreement::ECDH_P256, &private).unwrap();
        let public = B64
            .decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4")
            .unwrap()
            .try_into()
            .unwrap();
        let auth = B64.decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap().try_into().unwrap();
        let salt = B64.decode("DGhQLn9nL2B3kAoduGURfw").unwrap().try_into().unwrap();
        let body = encrypt(
            b"When I grow up, I want to be a watermelon",
            &public,
            &auth,
            &server,
            salt,
        )
        .unwrap();
        assert_eq!(
            B64.encode(body),
            concat!(
                "DGhQLn9nL2B3kAoduGURfwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMo",
                "ZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8ud0nE4cHUARNYNHJi3-30U",
                "JhBQu1o9cLzU-tM4duAh1F7IcVD1XcaJJAuV8-k8_HM4SBU1XWFTtqV",
            )
        );
        assert_eq!(
            encrypt(&vec![0; 3993], &public, &auth, &server, salt).unwrap().len(),
            4096
        );
        assert!(encrypt(&vec![0; 3994], &public, &auth, &server, salt).is_err());
    }

    #[test]
    fn rfc8292_claims_and_es256_signature() {
        let key = signature::EcdsaKeyPair::generate(&signature::ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let jwt = vapid_token(&key, "https://push.example.net", 1453523768, "mailto:push@example.com").unwrap();
        let (signed, sig) = jwt.rsplit_once('.').unwrap();
        assert_eq!(signed, concat!(
            "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9.",
            "eyJhdWQiOiJodHRwczovL3B1c2guZXhhbXBsZS5uZXQiLCJleHAiOjE0NTM1MjM3NjgsInN1YiI6Im1haWx0bzpwdXNoQGV4YW1wbGUuY29tIn0"
        ));
        let public = signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, key.public_key().as_ref());
        let sig = B64.decode(sig).unwrap();
        assert_eq!(sig.len(), 64);
        public.verify(signed.as_bytes(), &sig).unwrap();
        assert!(public.verify(b"different claims", &sig).is_err());
    }

    #[test]
    fn push_service_status_determines_the_fate_of_the_subscription() {
        assert!(matches!(Push::from(StatusCode::NOT_FOUND), Push::Gone));
        assert!(matches!(Push::from(StatusCode::GONE), Push::Gone));
        assert!(matches!(Push::from(StatusCode::CREATED), Push::Sent));
        assert!(matches!(Push::from(StatusCode::TOO_MANY_REQUESTS), Push::Retry));
        assert!(matches!(Push::from(StatusCode::SERVICE_UNAVAILABLE), Push::Retry));
        assert!(matches!(Push::from(StatusCode::TEMPORARY_REDIRECT), Push::Drop));
    }
}
