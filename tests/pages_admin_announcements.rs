use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::{Extension, Router};
use rusqlite::params;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::mail::SmtpSettings;
use twt_status::http::admin::status_admin::paths::maintenance_announcements;
use twt_status::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::monitor::{repo as monitors, Kind, Monitor, Timing};
use twt_status::phase3::Phase3;
use twt_status::store::{OrgScope, Store};

const PUBLIC_ORIGIN: &str = "https://example.com";
const ADMIN_ORIGIN: &str = "https://example.org";
const ROLES: [(i64, &str, &str); 4] = [
    (1, "owner", "en"),
    (2, "admin", "en"),
    (3, "editor", "fr"),
    (4, "viewer", "en"),
];
const NOW: i64 = 1_743_336_000; // 2025-03-30 12:00 UTC, the day of the Paris DST change.
const START: &str = "2025-03-30T22:00";
const NEXT_WEEK: &str = "2025-04-06T22:00";
const BODY: &str =
    "**Planned update.** Literal `<b>`.\n\n<!-- fixture-private-text -->\n\n[Service guide](https://example.net/)";

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    now: Arc<AtomicI64>,
    page: i64,
    other_page: i64,
    foreign_page: i64,
    draft_page: i64,
    group: i64,
    direct_monitor: i64,
    component: i64,
    ancestor_component: i64,
    hidden_component: i64,
    uncovered_component: i64,
    wrong_page_component: i64,
    foreign_component: i64,
    foreign_monitor: i64,
}

struct Reply(StatusCode, HeaderMap, String);

impl Reply {
    fn expect(self, status: StatusCode) -> Self {
        assert_eq!(self.0, status, "{}", self.2);
        self
    }

    fn json(self) -> Value {
        serde_json::from_str(&self.2).unwrap()
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO organization_preference (org_id, time_zone) VALUES (1, 'Europe/Paris')",
                    [],
                )?;
                for (id, role, locale) in ROLES {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, locale, time_zone)
                     VALUES (?1, ?2, '', 1, ?3, 'America/New_York')",
                        params![id, format!("{role}@example.org"), locale],
                    )?;
                    tx.execute("INSERT INTO membership VALUES (1, ?1, ?2, 1)", params![id, role])?;
                    tx.execute(
                    "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?3, ?3)",
                    params![id, credential_digest(&session(id)).as_slice(), NOW],
                )?;
                }
                tx.execute("INSERT INTO membership VALUES (2, 1, 'owner', 1)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let now = Arc::new(AtomicI64::new(NOW));
        let time = now.clone();
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            PUBLIC_ORIGIN.parse().unwrap(),
            vec![],
            None,
            Arc::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap();
        let time = now.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ADMIN_ORIGIN.parse().unwrap())
            .with_clock(move || time.load(Ordering::Relaxed))
            .with_status_admin(&phase3);
        state.access = Arc::new(Access::new(store.clone()));
        let identity = Arc::new(Identity::new(store.clone(), key.clone(), vec![]));
        state.identity = identity.clone();
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3).layer(Extension(identity));
        let group = monitor(&store, &key, 1, Kind::Group, None, "Parent").await;
        let nested = monitor(&store, &key, 1, Kind::Group, Some(group), "Nested").await;
        let ancestor_monitor = monitor(&store, &key, 1, Kind::Push, Some(nested), "Descendant").await;
        let direct_monitor = monitor(&store, &key, 1, Kind::Push, None, "Direct").await;
        let uncovered_monitor = monitor(&store, &key, 1, Kind::Push, None, "Uncovered").await;
        let foreign_monitor = monitor(&store, &key, 2, Kind::Push, None, "Foreign").await;
        let page = page_at(&app, "default", "primary", "Public services", true).await;
        let other_page = page_at(&app, "default", "no-target", "Unrelated services", true).await;
        let draft_page = page_at(&app, "default", "draft", "Draft services", false).await;
        let foreign_page = page_at(&app, "other", "foreign", "Other services", true).await;
        let component = component_at(&app, "default", page, direct_monitor, "Direct component", true).await;
        let ancestor_component =
            component_at(&app, "default", page, ancestor_monitor, "Ancestor component", true).await;
        let hidden_component = component_at(&app, "default", page, ancestor_monitor, "Hidden component", false).await;
        let uncovered_component =
            component_at(&app, "default", page, uncovered_monitor, "Uncovered component", true).await;
        let wrong_page_component = component_at(
            &app,
            "default",
            other_page,
            uncovered_monitor,
            "Other page component",
            true,
        )
        .await;
        let foreign_component =
            component_at(&app, "other", foreign_page, foreign_monitor, "Foreign component", true).await;
        component_at(&app, "default", draft_page, direct_monitor, "Draft component", true).await;
        Self {
            _dir: dir,
            store,
            app,
            now,
            page,
            other_page,
            foreign_page,
            draft_page,
            group,
            direct_monitor,
            component,
            ancestor_component,
            hidden_component,
            uncovered_component,
            wrong_page_component,
            foreign_component,
            foreign_monitor,
        }
    }

    async fn create_rule(&self, org: &str, targets: &[i64], schedule: Value) -> i64 {
        api(
            &self.app,
            Method::POST,
            org,
            "/api/v1/maintenances",
            rule(targets, schedule),
        )
        .await["id"]
            .as_i64()
            .unwrap()
    }

    async fn replace_rule(&self, id: i64, targets: &[i64], schedule: Value) {
        api(
            &self.app,
            Method::PUT,
            "default",
            &format!("/api/v1/maintenances/{id}"),
            rule(targets, schedule),
        )
        .await;
    }

    async fn get(&self, account: i64, path: &str) -> Reply {
        send(&self.app, request(path, Some(account)).body(Body::empty()).unwrap()).await
    }

    async fn post(&self, account: i64, path: &str, fields: &[(String, String)]) -> Reply {
        let proof = csrf_token(&session(account));
        self.post_with(account, path, fields, Some(ADMIN_ORIGIN), Some(proof.expose()))
            .await
    }

    async fn post_json(&self, account: i64, path: &str, value: &Value) -> Reply {
        send(
            &self.app,
            request(path, Some(account))
                .method(Method::POST)
                .header(header::ORIGIN, ADMIN_ORIGIN)
                .header(CSRF_HEADER, csrf_token(&session(account)).expose())
                .header(ORGANISATION_HEADER, "default")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(value.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn post_with(
        &self,
        account: i64,
        path: &str,
        fields: &[(String, String)],
        origin: Option<&str>,
        proof: Option<&str>,
    ) -> Reply {
        let mut fields = fields.to_vec();
        let mut request = request(path, Some(account))
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(proof) = proof {
            fields.push(("csrf_token".into(), proof.into()));
        }
        send(
            &self.app,
            request
                .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn review(&self, account: i64, detail: &str, fields: &[(String, String)]) -> String {
        let reply = self
            .post(account, &format!("{detail}/preview"), fields)
            .await
            .expect(StatusCode::OK);
        hidden(&reply.2, "review").into()
    }

    async fn summary(&self) -> Value {
        send(
            &self.app,
            request("/p/primary/summary.json", None).body(Body::empty()).unwrap(),
        )
        .await
        .expect(StatusCode::OK)
        .json()
    }

    async fn effects(&self) -> (i64, i64, i64, i64, i64) {
        let page = self.page;
        self.store
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT count(*) FROM maintenance_announcement),
                        (SELECT count(*) FROM maintenance_announcement WHERE withdrawn = 1),
                        (SELECT count(*) FROM incident_request),
                        (SELECT count(*) FROM audit_event), revision
                 FROM status_page WHERE id = ?1",
                    [page],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

fn session(account: i64) -> String {
    format!("fixture-announcement-session-{account}")
}

async fn monitor(store: &Store, key: &Key, org_id: i64, kind: Kind, parent: Option<i64>, name: &str) -> i64 {
    monitors::create(
        &OrgScope { org_id },
        store,
        key,
        Monitor {
            id: 0,
            org_id,
            name: format!("Private fixture probe {name}"),
            description: None,
            kind,
            active: true,
            location_id: 1,
            timing: Timing::default(),
            parent,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        },
    )
    .await
    .unwrap()
    .id
}

fn request(path: &str, account: Option<i64>) -> axum::http::request::Builder {
    let mut request = Request::builder().uri(path).header(header::HOST, "example.com");
    if let Some(account) = account {
        request = request.header(header::COOKIE, format!("{SESSION_COOKIE}={}", session(account)));
    }
    request
}

async fn send(app: &Router, mut request: Request<Body>) -> Reply {
    request
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    let body = to_bytes(body, 1024 * 1024).await.unwrap();
    Reply(parts.status, parts.headers, String::from_utf8(body.to_vec()).unwrap())
}

async fn api(app: &Router, method: Method, org: &str, path: &str, value: Value) -> Value {
    let reply = send(
        app,
        request(path, Some(1))
            .method(method)
            .header(header::ORIGIN, ADMIN_ORIGIN)
            .header(CSRF_HEADER, csrf_token(&session(1)).expose())
            .header(ORGANISATION_HEADER, org)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
    )
    .await;
    assert!(reply.0.is_success(), "{path}: {} {}", reply.0, reply.2);
    reply.json()
}

async fn page_at(app: &Router, org: &str, slug: &str, title: &str, publish: bool) -> i64 {
    let page = api(
        app,
        Method::POST,
        org,
        "/api/v1/pages",
        json!({"slug":slug,"title":title,"visibility":"unlisted"}),
    )
    .await;
    let id = page["id"].as_i64().unwrap();
    if publish {
        api(
            app,
            Method::POST,
            org,
            &format!("/api/v1/pages/{id}/publish"),
            Value::Null,
        )
        .await;
    }
    id
}

async fn component_at(app: &Router, org: &str, page: i64, monitor: i64, name: &str, published: bool) -> i64 {
    api(
        app,
        Method::POST,
        org,
        &format!("/api/v1/pages/{page}/components"),
        json!({"monitor_id":monitor,"name":name,"published":published}),
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

fn rule(targets: &[i64], schedule: Value) -> Value {
    json!({"name":"Private calendar rule", "monitor_ids":targets, "schedule":schedule})
}

fn weekly(duration: u32) -> Value {
    json!({"kind":"weekdays", "days":[7], "time":"22:00", "duration_minutes":duration})
}

fn utc(local: &str, name: &str) -> i64 {
    let local = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M", local).unwrap();
    jiff::tz::TimeZoneDatabase::bundled()
        .get(name)
        .unwrap()
        .to_ambiguous_timestamp(local)
        .unambiguous()
        .unwrap()
        .as_second()
}

fn form(page: i64, start: i64, title: &str, components: &[i64]) -> Vec<(String, String)> {
    let mut fields = vec![
        ("page_id".into(), page.to_string()),
        ("occurrence".into(), start.to_string()),
        ("title".into(), title.into()),
        ("body_markdown".into(), BODY.into()),
    ];
    fields.extend(components.iter().map(|id| ("component".into(), id.to_string())));
    fields
}

fn hidden<'a>(html: &'a str, name: &str) -> &'a str {
    html.split_once(&format!("name=\"{name}\" value=\""))
        .unwrap_or_else(|| panic!("missing {name}"))
        .1
        .split('"')
        .next()
        .unwrap()
}

fn location(reply: &Reply) -> &str {
    reply.1[header::LOCATION].to_str().unwrap()
}

#[tokio::test]
async fn compose_uses_scoped_published_targets_and_calendar_occurrences() {
    let f = Fixture::new().await;
    let rule = f.create_rule("default", &[f.group, f.direct_monitor], weekly(50)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, "Europe/Paris");
    let later = utc(NEXT_WEEK, "Europe/Paris");
    let html = f.get(3, &base).await.expect(StatusCode::OK).2;
    for value in [
        "lang=\"fr\"",
        "Europe/Paris",
        "30/03/2025 22:00 +02:00 à 22:50 +02:00",
        "06/04/2025 22:00 +02:00 à 22:50 +02:00",
        "Public services",
        "Direct component",
        "Ancestor component",
        "Occurrences suivantes",
    ] {
        assert!(html.contains(value), "missing {value}");
    }
    assert_eq!(hidden(&html, "occurrence"), start.to_string());
    for label in [
        "Unrelated services",
        "Other services",
        "Draft services",
        "Hidden component",
        "Uncovered component",
        "America/New_York",
    ] {
        assert!(!html.contains(label), "unexpected {label}");
    }
    let second = f
        .get(3, &format!("{base}?page_id={}&occurrence={later}", f.page))
        .await
        .expect(StatusCode::OK)
        .2;
    assert_eq!(hidden(&second, "occurrence"), later.to_string());
    let selected = f
        .get(3, &format!("{base}?page_id={}", f.other_page))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(selected.contains("Aucun composant publié de cette page n’est couvert par cette fenêtre"));
    assert!(!selected.contains("id=\"announcement-form\""));
    let invalid = f
        .post(
            3,
            &format!("{base}/preview"),
            &form(f.other_page, start, "Kept title", &[]),
        )
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(invalid.2.contains("Cochez au moins un composant éligible."));
    let invalid = f
        .post(3, &format!("{base}/preview"), &form(f.page, start, "Kept title", &[]))
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(invalid.2.contains("value=\"Kept title\""));
    assert!(invalid.2.contains("autofocus"));

    let past = f
        .create_rule(
            "default",
            &[f.direct_monitor],
            json!({
                "kind":"single", "starts":"2025-03-27T22:00", "duration_minutes":30,
            }),
        )
        .await;
    let html = f
        .get(1, &maintenance_announcements("default", past))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(html.contains("No future occurrence for this window"));
    let without_pages = f.create_rule("default", &[f.direct_monitor], weekly(30)).await;
    api(
        &f.app,
        Method::POST,
        "default",
        &format!("/api/v1/pages/{}/unpublish", f.page),
        Value::Null,
    )
    .await;
    let html = f
        .get(1, &maintenance_announcements("default", without_pages))
        .await
        .expect(StatusCode::OK)
        .2;
    assert!(html.contains("No published status page has an eligible component for this window"));
}

#[tokio::test]
async fn console_publishes_only_the_reviewed_upcoming_occurrence() {
    let f = Fixture::new().await;
    let rule = f.create_rule("default", &[f.direct_monitor], weekly(50)).await;
    let preview = format!("/api/v1/maintenances/{rule}/announcements/preview");
    let publish = format!("/api/v1/maintenances/{rule}/announcements/publish");
    let starts = utc(START, "Europe/Paris");
    let draft = json!({
        "page_id": f.page, "occurrence": starts.to_string(), "name": "Planned update",
        "body_markdown": BODY, "component_ids": [f.component],
    });
    let reviewed = f.post_json(3, &preview, &draft).await.expect(StatusCode::OK).json();
    let text = reviewed["preview"].as_str().unwrap();
    assert!(text.contains("Planned update.") && !text.contains("fixture-private-text"));
    assert!(reviewed["review"].as_str().is_some_and(|token| !token.is_empty()));
    assert_eq!(reviewed["starts_at"], starts);
    assert_eq!(reviewed["ends_at"], starts + 50 * 60);
    let publication = json!({"draft": draft, "review": reviewed["review"]});
    let before = f.effects().await;

    f.post_json(4, &publish, &publication)
        .await
        .expect(StatusCode::FORBIDDEN);
    let mut changed_draft = publication.clone();
    changed_draft["draft"]["body_markdown"] = json!("A different public message");
    f.post_json(3, &publish, &changed_draft)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, before);
    f.replace_rule(rule, &[f.direct_monitor], weekly(65)).await;
    let before_stale_publish = f.effects().await;
    f.post_json(3, &publish, &publication)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, before_stale_publish);
    assert_eq!(f.effects().await.0, before.0);

    let reviewed = f.post_json(3, &preview, &draft).await.expect(StatusCode::OK).json();
    assert_eq!(reviewed["ends_at"], starts + 65 * 60);
    let publication = json!({"draft": draft, "review": reviewed["review"]});
    let saved = f
        .post_json(3, &publish, &publication)
        .await
        .expect(StatusCode::OK)
        .json();
    assert!(saved["id"].as_i64().is_some());
    let after_publish = f.effects().await;
    assert_eq!(after_publish.0, before.0 + 1);
    let retry = f
        .post_json(3, &publish, &publication)
        .await
        .expect(StatusCode::OK)
        .json();
    assert_eq!(retry["id"], saved["id"]);
    assert_eq!(f.effects().await, after_publish);

    let mut edit = draft;
    edit["announcement"] = saved["id"].clone();
    edit["body_markdown"] = json!("Edited public message");
    let reviewed = f.post_json(3, &preview, &edit).await.expect(StatusCode::OK).json();
    api(
        &f.app,
        Method::DELETE,
        "default",
        &format!("/api/v1/maintenances/{rule}/announcements/{}", saved["id"]),
        Value::Null,
    )
    .await;
    let after_withdraw = f.effects().await;
    f.post_json(3, &publish, &json!({"draft": edit, "review": reviewed["review"]}))
        .await
        .expect(StatusCode::NOT_FOUND);
    assert_eq!(f.effects().await, after_withdraw);

    f.now.store(starts, Ordering::Relaxed);
    f.post_json(3, &publish, &publication)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, after_withdraw);
}

// Names and order from chrono-tz 0.10.4 TZ_VARIANTS.
const FORM_TIME_ZONES: &str = "
Africa/Abidjan Africa/Accra Africa/Addis_Ababa Africa/Algiers Africa/Asmara Africa/Asmera Africa/Bamako
Africa/Bangui Africa/Banjul Africa/Bissau Africa/Blantyre Africa/Brazzaville Africa/Bujumbura Africa/Cairo
Africa/Casablanca Africa/Ceuta Africa/Conakry Africa/Dakar Africa/Dar_es_Salaam Africa/Djibouti
Africa/Douala Africa/El_Aaiun Africa/Freetown Africa/Gaborone Africa/Harare Africa/Johannesburg Africa/Juba
Africa/Kampala Africa/Khartoum Africa/Kigali Africa/Kinshasa Africa/Lagos Africa/Libreville Africa/Lome
Africa/Luanda Africa/Lubumbashi Africa/Lusaka Africa/Malabo Africa/Maputo Africa/Maseru Africa/Mbabane
Africa/Mogadishu Africa/Monrovia Africa/Nairobi Africa/Ndjamena Africa/Niamey Africa/Nouakchott
Africa/Ouagadougou Africa/Porto-Novo Africa/Sao_Tome Africa/Timbuktu Africa/Tripoli Africa/Tunis
Africa/Windhoek America/Adak America/Anchorage America/Anguilla America/Antigua America/Araguaina
America/Argentina/Buenos_Aires America/Argentina/Catamarca America/Argentina/ComodRivadavia
America/Argentina/Cordoba America/Argentina/Jujuy America/Argentina/La_Rioja America/Argentina/Mendoza
America/Argentina/Rio_Gallegos America/Argentina/Salta America/Argentina/San_Juan America/Argentina/San_Luis
America/Argentina/Tucuman America/Argentina/Ushuaia America/Aruba America/Asuncion America/Atikokan
America/Atka America/Bahia America/Bahia_Banderas America/Barbados America/Belem America/Belize
America/Blanc-Sablon America/Boa_Vista America/Bogota America/Boise America/Buenos_Aires
America/Cambridge_Bay America/Campo_Grande America/Cancun America/Caracas America/Catamarca America/Cayenne
America/Cayman America/Chicago America/Chihuahua America/Ciudad_Juarez America/Coral_Harbour America/Cordoba
America/Costa_Rica America/Coyhaique America/Creston America/Cuiaba America/Curacao America/Danmarkshavn
America/Dawson America/Dawson_Creek America/Denver America/Detroit America/Dominica America/Edmonton
America/Eirunepe America/El_Salvador America/Ensenada America/Fort_Nelson America/Fort_Wayne
America/Fortaleza America/Glace_Bay America/Godthab America/Goose_Bay America/Grand_Turk America/Grenada
America/Guadeloupe America/Guatemala America/Guayaquil America/Guyana America/Halifax America/Havana
America/Hermosillo America/Indiana/Indianapolis America/Indiana/Knox America/Indiana/Marengo
America/Indiana/Petersburg America/Indiana/Tell_City America/Indiana/Vevay America/Indiana/Vincennes
America/Indiana/Winamac America/Indianapolis America/Inuvik America/Iqaluit America/Jamaica America/Jujuy
America/Juneau America/Kentucky/Louisville America/Kentucky/Monticello America/Knox_IN America/Kralendijk
America/La_Paz America/Lima America/Los_Angeles America/Louisville America/Lower_Princes America/Maceio
America/Managua America/Manaus America/Marigot America/Martinique America/Matamoros America/Mazatlan
America/Mendoza America/Menominee America/Merida America/Metlakatla America/Mexico_City America/Miquelon
America/Moncton America/Monterrey America/Montevideo America/Montreal America/Montserrat America/Nassau
America/New_York America/Nipigon America/Nome America/Noronha America/North_Dakota/Beulah
America/North_Dakota/Center America/North_Dakota/New_Salem America/Nuuk America/Ojinaga America/Panama
America/Pangnirtung America/Paramaribo America/Phoenix America/Port-au-Prince America/Port_of_Spain
America/Porto_Acre America/Porto_Velho America/Puerto_Rico America/Punta_Arenas America/Rainy_River
America/Rankin_Inlet America/Recife America/Regina America/Resolute America/Rio_Branco America/Rosario
America/Santa_Isabel America/Santarem America/Santiago America/Santo_Domingo America/Sao_Paulo
America/Scoresbysund America/Shiprock America/Sitka America/St_Barthelemy America/St_Johns America/St_Kitts
America/St_Lucia America/St_Thomas America/St_Vincent America/Swift_Current America/Tegucigalpa
America/Thule America/Thunder_Bay America/Tijuana America/Toronto America/Tortola America/Vancouver
America/Virgin America/Whitehorse America/Winnipeg America/Yakutat America/Yellowknife Antarctica/Casey
Antarctica/Davis Antarctica/DumontDUrville Antarctica/Macquarie Antarctica/Mawson Antarctica/McMurdo
Antarctica/Palmer Antarctica/Rothera Antarctica/South_Pole Antarctica/Syowa Antarctica/Troll
Antarctica/Vostok Arctic/Longyearbyen Asia/Aden Asia/Almaty Asia/Amman Asia/Anadyr Asia/Aqtau Asia/Aqtobe
Asia/Ashgabat Asia/Ashkhabad Asia/Atyrau Asia/Baghdad Asia/Bahrain Asia/Baku Asia/Bangkok Asia/Barnaul
Asia/Beirut Asia/Bishkek Asia/Brunei Asia/Calcutta Asia/Chita Asia/Choibalsan Asia/Chongqing Asia/Chungking
Asia/Colombo Asia/Dacca Asia/Damascus Asia/Dhaka Asia/Dili Asia/Dubai Asia/Dushanbe Asia/Famagusta Asia/Gaza
Asia/Harbin Asia/Hebron Asia/Ho_Chi_Minh Asia/Hong_Kong Asia/Hovd Asia/Irkutsk Asia/Istanbul Asia/Jakarta
Asia/Jayapura Asia/Jerusalem Asia/Kabul Asia/Kamchatka Asia/Karachi Asia/Kashgar Asia/Kathmandu
Asia/Katmandu Asia/Khandyga Asia/Kolkata Asia/Krasnoyarsk Asia/Kuala_Lumpur Asia/Kuching Asia/Kuwait
Asia/Macao Asia/Macau Asia/Magadan Asia/Makassar Asia/Manila Asia/Muscat Asia/Nicosia Asia/Novokuznetsk
Asia/Novosibirsk Asia/Omsk Asia/Oral Asia/Phnom_Penh Asia/Pontianak Asia/Pyongyang Asia/Qatar Asia/Qostanay
Asia/Qyzylorda Asia/Rangoon Asia/Riyadh Asia/Saigon Asia/Sakhalin Asia/Samarkand Asia/Seoul Asia/Shanghai
Asia/Singapore Asia/Srednekolymsk Asia/Taipei Asia/Tashkent Asia/Tbilisi Asia/Tehran Asia/Tel_Aviv
Asia/Thimbu Asia/Thimphu Asia/Tokyo Asia/Tomsk Asia/Ujung_Pandang Asia/Ulaanbaatar Asia/Ulan_Bator
Asia/Urumqi Asia/Ust-Nera Asia/Vientiane Asia/Vladivostok Asia/Yakutsk Asia/Yangon Asia/Yekaterinburg
Asia/Yerevan Atlantic/Azores Atlantic/Bermuda Atlantic/Canary Atlantic/Cape_Verde Atlantic/Faeroe
Atlantic/Faroe Atlantic/Jan_Mayen Atlantic/Madeira Atlantic/Reykjavik Atlantic/South_Georgia
Atlantic/St_Helena Atlantic/Stanley Australia/ACT Australia/Adelaide Australia/Brisbane
Australia/Broken_Hill Australia/Canberra Australia/Currie Australia/Darwin Australia/Eucla Australia/Hobart
Australia/LHI Australia/Lindeman Australia/Lord_Howe Australia/Melbourne Australia/NSW Australia/North
Australia/Perth Australia/Queensland Australia/South Australia/Sydney Australia/Tasmania Australia/Victoria
Australia/West Australia/Yancowinna Brazil/Acre Brazil/DeNoronha Brazil/East Brazil/West CET CST6CDT
Canada/Atlantic Canada/Central Canada/Eastern Canada/Mountain Canada/Newfoundland Canada/Pacific
Canada/Saskatchewan Canada/Yukon Chile/Continental Chile/EasterIsland Cuba EET EST EST5EDT Egypt Eire
Etc/GMT Etc/GMT+0 Etc/GMT+1 Etc/GMT+10 Etc/GMT+11 Etc/GMT+12 Etc/GMT+2 Etc/GMT+3 Etc/GMT+4 Etc/GMT+5
Etc/GMT+6 Etc/GMT+7 Etc/GMT+8 Etc/GMT+9 Etc/GMT-0 Etc/GMT-1 Etc/GMT-10 Etc/GMT-11 Etc/GMT-12 Etc/GMT-13
Etc/GMT-14 Etc/GMT-2 Etc/GMT-3 Etc/GMT-4 Etc/GMT-5 Etc/GMT-6 Etc/GMT-7 Etc/GMT-8 Etc/GMT-9 Etc/GMT0
Etc/Greenwich Etc/UCT Etc/UTC Etc/Universal Etc/Zulu Europe/Amsterdam Europe/Andorra Europe/Astrakhan
Europe/Athens Europe/Belfast Europe/Belgrade Europe/Berlin Europe/Bratislava Europe/Brussels
Europe/Bucharest Europe/Budapest Europe/Busingen Europe/Chisinau Europe/Copenhagen Europe/Dublin
Europe/Gibraltar Europe/Guernsey Europe/Helsinki Europe/Isle_of_Man Europe/Istanbul Europe/Jersey
Europe/Kaliningrad Europe/Kiev Europe/Kirov Europe/Kyiv Europe/Lisbon Europe/Ljubljana Europe/London
Europe/Luxembourg Europe/Madrid Europe/Malta Europe/Mariehamn Europe/Minsk Europe/Monaco Europe/Moscow
Europe/Nicosia Europe/Oslo Europe/Paris Europe/Podgorica Europe/Prague Europe/Riga Europe/Rome Europe/Samara
Europe/San_Marino Europe/Sarajevo Europe/Saratov Europe/Simferopol Europe/Skopje Europe/Sofia
Europe/Stockholm Europe/Tallinn Europe/Tirane Europe/Tiraspol Europe/Ulyanovsk Europe/Uzhgorod Europe/Vaduz
Europe/Vatican Europe/Vienna Europe/Vilnius Europe/Volgograd Europe/Warsaw Europe/Zagreb Europe/Zaporozhye
Europe/Zurich GB GB-Eire GMT GMT+0 GMT-0 GMT0 Greenwich HST Hongkong Iceland Indian/Antananarivo
Indian/Chagos Indian/Christmas Indian/Cocos Indian/Comoro Indian/Kerguelen Indian/Mahe Indian/Maldives
Indian/Mauritius Indian/Mayotte Indian/Reunion Iran Israel Jamaica Japan Kwajalein Libya MET MST MST7MDT
Mexico/BajaNorte Mexico/BajaSur Mexico/General NZ NZ-CHAT Navajo PRC PST8PDT Pacific/Apia Pacific/Auckland
Pacific/Bougainville Pacific/Chatham Pacific/Chuuk Pacific/Easter Pacific/Efate Pacific/Enderbury
Pacific/Fakaofo Pacific/Fiji Pacific/Funafuti Pacific/Galapagos Pacific/Gambier Pacific/Guadalcanal
Pacific/Guam Pacific/Honolulu Pacific/Johnston Pacific/Kanton Pacific/Kiritimati Pacific/Kosrae
Pacific/Kwajalein Pacific/Majuro Pacific/Marquesas Pacific/Midway Pacific/Nauru Pacific/Niue Pacific/Norfolk
Pacific/Noumea Pacific/Pago_Pago Pacific/Palau Pacific/Pitcairn Pacific/Pohnpei Pacific/Ponape
Pacific/Port_Moresby Pacific/Rarotonga Pacific/Saipan Pacific/Samoa Pacific/Tahiti Pacific/Tarawa
Pacific/Tongatapu Pacific/Truk Pacific/Wake Pacific/Wallis Pacific/Yap Poland Portugal ROC ROK Singapore
Turkey UCT US/Alaska US/Aleutian US/Arizona US/Central US/East-Indiana US/Eastern US/Hawaii
US/Indiana-Starke US/Michigan US/Mountain US/Pacific US/Samoa UTC Universal W-SU WET Zulu
";

#[tokio::test]
async fn time_zone_forms_keep_the_same_names_and_order_without_zoneinfo() {
    const CHILD: &str = "TWT_STATUS_TEST_EMPTY_TZDIR";
    if std::env::var_os(CHILD).is_none() {
        let empty = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "time_zone_forms_keep_the_same_names_and_order_without_zoneinfo",
            ])
            .env(CHILD, "1")
            .env("TZDIR", empty.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let f = Fixture::new().await;
    let organisation = f.get(1, "/app/o/default/settings").await.expect(StatusCode::OK).2;
    let choices = organisation.split_once("<datalist id=\"org-zones\">").unwrap().1;
    let choices = choices.split_once("</datalist>").unwrap().0;
    let names: Vec<_> = choices
        .split("<option value=\"")
        .skip(1)
        .map(|option| option.split_once('"').unwrap().0)
        .collect();
    assert_eq!(names.len(), 597);
    assert_eq!(names, FORM_TIME_ZONES.split_ascii_whitespace().collect::<Vec<_>>());

    let account = f.get(1, "/app/account").await.expect(StatusCode::OK).2;
    let choices = account
        .split_once(r#"<select id="account-zone" name="time_zone">"#)
        .unwrap()
        .1;
    let choices = choices.split_once("</select>").unwrap().0;
    let account_names: Vec<_> = choices
        .split("<option")
        .skip(1)
        .map(|option| option.split_once('>').unwrap().1.split_once("</option>").unwrap().0)
        .collect();
    assert_eq!(account_names, names);
    assert!(choices.contains("<option selected>America/New_York</option>"));

    for (method, path) in [
        (Method::PATCH, "/api/v1/organisation"),
        (Method::POST, "/api/v1/account/preferences"),
    ] {
        for unknown in ["Unknown/Zone", "europe/paris", "Factory"] {
            let mut fields = json!({ "time_zone": unknown });
            if method == Method::POST {
                fields["locale"] = json!("en");
            }
            let response = send(
                &f.app,
                request(path, Some(1))
                    .method(method.clone())
                    .header(header::ORIGIN, ADMIN_ORIGIN)
                    .header(CSRF_HEADER, csrf_token(&session(1)).expose())
                    .header(ORGANISATION_HEADER, "default")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(fields.to_string()))
                    .unwrap(),
            )
            .await
            .expect(StatusCode::UNPROCESSABLE_ENTITY)
            .json();
            assert_eq!(response["errors"], json!([{"field": "time_zone", "code": "invalid"}]));
        }
    }

    let rule = f.create_rule("default", &[f.direct_monitor], weekly(50)).await;
    let response = f
        .get(3, &maintenance_announcements("default", rule))
        .await
        .expect(StatusCode::OK);
    assert!(response.2.contains("30/03/2025 22:00 +02:00 à 22:50 +02:00"));
}

#[tokio::test]
async fn invalid_token_expiry_reports_the_same_field_error() {
    let f = Fixture::new().await;
    for expires_on in ["2026-02-29", "2028-02", "2028-02-29T24:00"] {
        let reply = f
            .post(
                1,
                "/app/o/default/tokens",
                &[
                    ("name".into(), "Report access".into()),
                    ("scope".into(), "read".into()),
                    ("expires_on".into(), expires_on.into()),
                    ("request_key".into(), "expiry-check".into()),
                ],
            )
            .await
            .expect(StatusCode::UNPROCESSABLE_ENTITY);
        let (_, control) = reply.2.split_once("id=\"token-expiry\"").unwrap();
        let (control, _) = control.split_once('>').unwrap();
        assert!(
            control.contains("aria-invalid=\"true\" aria-describedby=\"expires_at-error\""),
            "{expires_on}: {control}"
        );
    }
}

#[tokio::test]
async fn stored_max_end_times_keep_admin_calendar_announcements_and_feeds_available() {
    let f = Fixture::new().await;
    let rule = f
        .create_rule("default", &[f.direct_monitor], json!({"kind": "manual"}))
        .await;
    let start = NOW - 60;
    let (page, component) = (f.page, f.component);
    let incident = f
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE maintenance SET started_at = ?1, ended_at = ?2 WHERE id = ?3",
                params![start, i64::MAX, rule],
            )?;
            tx.execute(
                "INSERT INTO maintenance_announcement
                 (org_id, page_id, maintenance_id, occurrence, name, body_markdown, body_text, created_at, updated_at)
                 VALUES (1, ?1, ?2, ?3, 'Long maintenance notice', 'Work continues.', 'Work continues.', ?4, ?4)",
                params![page, rule, start.to_string(), start],
            )?;
            tx.execute(
                "INSERT INTO maintenance_announcement_component (org_id, page_id, announcement_id, component_id)
                 VALUES (1, ?1, last_insert_rowid(), ?2)",
                params![page, component],
            )?;
            tx.execute(
                "INSERT INTO incident
                 (org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at, resolved_at)
                 VALUES (1, ?1, 'Long incident', 'none', 'resolved', 0, ?2, ?2, ?2, ?3)",
                params![page, start, i64::MAX],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, ?1, 'resolved', 'Work complete.', 'Work complete.', ?2)",
                params![id, NOW],
            )?;
            Ok(id)
        })
        .await
        .unwrap();

    let calendar = api(
        &f.app,
        Method::GET,
        "default",
        "/api/v1/maintenances/calendar",
        Value::Null,
    )
    .await;
    assert_eq!(calendar["items"][0]["active"]["ends_at"], i64::MAX);
    for (path, title) in [
        ("/app/o/default/maintenances".into(), "Private calendar rule"),
        (
            format!("{}/history", maintenance_announcements("default", rule)),
            "Long maintenance notice",
        ),
        ("/app/o/default/incidents?view=resolved".into(), "Long incident"),
        (format!("/app/o/default/incidents/{incident}"), "Long incident"),
    ] {
        let body = f.get(1, &path).await.expect(StatusCode::OK).2;
        assert!(body.contains(title), "{path}");
    }

    for file in ["atom.xml", "rss.xml"] {
        let path = format!("/p/primary/{file}");
        let body = send(&f.app, request(&path, None).body(Body::empty()).unwrap())
            .await
            .expect(StatusCode::OK)
            .2;
        assert!(body.contains("Long maintenance notice"), "{path}");
        assert!(body.contains("Long incident"), "{path}");
    }
}

#[tokio::test]
async fn publish_replaces_one_occurrence_and_withdraws_without_changing_the_schedule() {
    let f = Fixture::new().await;
    let targets = [f.direct_monitor, f.group];
    let rule = f.create_rule("default", &targets, weekly(50)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, "Europe/Paris");
    let mut fields = form(f.page, start, "Scheduled update", &[f.component, f.ancestor_component]);
    let before = f.effects().await;
    let unconfirmed = f
        .post(3, &format!("{base}/publish"), &fields)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(unconfirmed.2.contains("Vérifiez de nouveau l’annonce"));
    let preview = f
        .post(3, &format!("{base}/preview"), &fields)
        .await
        .expect(StatusCode::OK);
    let rendered = preview
        .2
        .split_once("class=\"announcement-copy\">")
        .unwrap()
        .1
        .split("</p>")
        .next()
        .unwrap();
    assert!(rendered.contains("Planned update. Literal"));
    assert!(
        rendered.contains("&lt;b&gt;") || rendered.contains("&#60;b&#62;"),
        "{rendered}"
    );
    assert!(rendered.contains("Service guide (https://example.net/)"));
    for private in ["<b>", "**", "fixture-private-text"] {
        assert!(!rendered.contains(private), "{rendered}");
    }
    assert_eq!(f.effects().await, before);

    fields.push(("review".into(), hidden(&preview.2, "review").into()));
    let path = format!("{base}/publish");
    let reply = f.post(3, &path, &fields).await.expect(StatusCode::SEE_OTHER);
    let detail = location(&reply).split('?').next().unwrap();
    let once = f.effects().await;
    assert_eq!(once, (before.0 + 1, before.1, before.2 + 1, before.3 + 1, before.4 + 1));
    assert_eq!(
        location(&f.post(3, &path, &fields).await.expect(StatusCode::SEE_OTHER)),
        location(&reply)
    );
    assert_eq!(f.effects().await, once);
    let reopened = f.get(3, location(&reply)).await.expect(StatusCode::OK).2;
    assert!(reopened.contains("Annonce publiée."));
    assert!(reopened.contains("value=\"Scheduled update\""));

    let summary = f.summary().await;
    let event = &summary["scheduled_maintenances"][0];
    assert_eq!(event["status"], "scheduled");
    assert_eq!(event["scheduled_for"], clock::stamp(start));
    assert_eq!(event["scheduled_until"], clock::stamp(start + 50 * 60));
    let public_id = event["id"].as_str().unwrap().to_owned();
    let public_html = send(&f.app, request("/p/primary/", None).body(Body::empty()).unwrap())
        .await
        .expect(StatusCode::OK)
        .2;
    let public_detail = send(
        &f.app,
        request(&format!("/p/primary/incidents/{public_id}.json"), None)
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .expect(StatusCode::OK)
    .json();
    assert_eq!(public_detail["incident"]["name"], "Scheduled update");
    for private in [
        "fixture-private-text",
        "Private calendar rule",
        "Private fixture probe",
        "csrf-token",
        "maintenance_id",
        "body_markdown",
    ] {
        assert!(!summary.to_string().contains(private));
        assert!(!public_detail.to_string().contains(private));
        assert!(!public_html.contains(private));
    }

    let mixed = form(
        f.page,
        utc(NEXT_WEEK, "Europe/Paris"),
        "Wrong occurrence",
        &[f.component],
    );
    f.post(1, &format!("{detail}/preview"), &mixed)
        .await
        .expect(StatusCode::NOT_FOUND);
    let mut replacement = form(f.page, start, "Revised update", &[f.ancestor_component]);
    let review = f.review(2, detail, &replacement).await;
    replacement.push(("review".into(), review));
    let reply = f
        .post(2, &format!("{detail}/publish"), &replacement)
        .await
        .expect(StatusCode::SEE_OTHER);
    assert!(location(&reply).starts_with(&format!("{detail}?")));
    assert_eq!(f.effects().await.0, once.0);
    let current = f.summary().await;
    assert_eq!(current["scheduled_maintenances"][0]["id"], public_id);
    assert_eq!(current["scheduled_maintenances"][0]["name"], "Revised update");

    f.replace_rule(rule, &targets, weekly(75)).await;
    let current = f.summary().await;
    assert_eq!(
        current["scheduled_maintenances"][0]["scheduled_until"],
        clock::stamp(start + 75 * 60)
    );
    let history = f.get(4, &format!("{base}/history")).await.expect(StatusCode::OK).2;
    assert!(history.contains("Revised update"));
    assert!(history.contains("23:15 +02:00"));
    f.now.store(start + 60, Ordering::Relaxed);
    assert_eq!(f.summary().await["scheduled_maintenances"][0]["status"], "in_progress");
    let reopened = f.get(1, detail).await.expect(StatusCode::OK).2;
    assert!(!reopened.contains("id=\"announcement-form\""));
    let key = [("request_key".into(), hidden(&reopened, "request_key").into())];
    let path = format!("{detail}/withdraw");
    let withdrawn = f.post(1, &path, &key).await.expect(StatusCode::SEE_OTHER);
    let effects = f.effects().await;
    f.post(1, &path, &key).await.expect(StatusCode::SEE_OTHER);
    assert_eq!(f.effects().await, effects);
    let history = f.get(1, location(&withdrawn)).await.expect(StatusCode::OK).2;
    assert!(history.contains("Announcement withdrawn."));
    assert!(!history.contains("Revised update"));
    assert!(f.summary().await["scheduled_maintenances"]
        .as_array()
        .unwrap()
        .is_empty());
    let calendar = f.get(1, &base).await.expect(StatusCode::OK).2;
    assert!(calendar.contains("Private calendar rule"));
    assert_eq!(
        hidden(&calendar, "occurrence"),
        utc(NEXT_WEEK, "Europe/Paris").to_string()
    );
}

#[tokio::test]
async fn maintenance_email_queue_keeps_the_occurrence_and_acknowledged_recipients() {
    let f = Fixture::new().await;
    let page = f.page;
    f.store.write(move |tx| {
        tx.execute("INSERT INTO page_subscription VALUES (1, ?1, 'email')", [page])?;
        tx.execute(
            "INSERT INTO page_subscriber (id, org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
             VALUES (11, 1, ?1, 'email', X'01', zeroblob(32), 1, 0, ?2),
                    (12, 1, ?1, 'email', X'02', randomblob(32), 1, 0, ?2)",
            params![page, NOW],
        )?;
        Ok(())
    }).await.unwrap();
    let rule = f.create_rule("default", &[f.direct_monitor], weekly(50)).await;
    let base = format!("/api/v1/maintenances/{rule}/announcements");
    let start = utc(NEXT_WEEK, "Europe/Paris");
    let mut payload = json!({
        "page_id": page, "name": "Scheduled update", "body_markdown": BODY,
        "component_ids": [f.component], "occurrence": start.to_string(),
    });
    let jobs = || async {
        f.store
            .read(|conn| {
                let mut query = conn
                    .prepare("SELECT maintenance_message, subscriber_id FROM page_delivery ORDER BY subscriber_id")?;
                let jobs = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
                Ok(jobs.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    };
    api(&f.app, Method::POST, "default", &base, payload.clone()).await;
    assert!(jobs().await.is_empty());
    payload["notify_subscribers"] = json!(true);
    payload["reminder_hours"] = json!(24);
    let notice = api(&f.app, Method::POST, "default", &base, payload.clone()).await;
    let id = notice["id"].as_i64().unwrap();
    api(&f.app, Method::POST, "default", &base, payload).await;
    assert_eq!(jobs().await, [("announcement".into(), 11), ("announcement".into(), 12)]);
    f.store
        .write(move |tx| {
            tx.execute("DELETE FROM page_delivery WHERE subscriber_id = 11", [])?;
            tx.execute(
            "INSERT INTO page_subscriber_maintenance (org_id, page_id, announcement_id, subscriber_id, announced_at)
             VALUES (1, ?1, ?2, 11, ?3)",
            params![page, id, NOW],
        )?;
            Ok(())
        })
        .await
        .unwrap();

    api(
        &f.app,
        Method::PATCH,
        "default",
        "/api/v1/organisation",
        json!({"time_zone": "UTC"}),
    )
    .await;
    let moved = utc(NEXT_WEEK, "UTC");
    let detail = format!("{base}/{id}");
    assert_eq!(
        api(&f.app, Method::GET, "default", &detail, Value::Null).await["occurrence"],
        moved.to_string()
    );
    let relay: SmtpSettings = serde_json::from_value(json!({"host":"127.0.0.1", "from":"status@example.com"})).unwrap();
    let time = f.now.clone();
    let reopened = Store::open(&f._dir.path().join("data")).await.unwrap();
    let server = Phase3::new(
        reopened,
        &Key::from_bytes(&[7; 32]),
        PUBLIC_ORIGIN.parse().unwrap(),
        vec![],
        None,
        Arc::new(move || time.load(Ordering::Relaxed)),
    )
    .unwrap()
    .with_mail(Some(relay.validate().unwrap()));
    f.now.store(start - clock::DAY, Ordering::Relaxed);
    server.follow_incidents().await.unwrap();
    assert!(jobs().await.is_empty());
    f.now.store(moved - clock::DAY, Ordering::Relaxed);
    server.follow_incidents().await.unwrap();
    server.follow_incidents().await.unwrap();
    assert_eq!(jobs().await, [("reminder".into(), 11)]);
    f.store
        .write(move |tx| {
            tx.execute(
            "UPDATE account_session SET authenticated_at = ?1, created_at = ?1, last_seen_at = ?1 WHERE account_id = 1",
            [moved - clock::DAY],
        )?;
            Ok(())
        })
        .await
        .unwrap();
    api(&f.app, Method::DELETE, "default", &detail, Value::Null).await;
    server.follow_incidents().await.unwrap();
    server.follow_incidents().await.unwrap();
    assert_eq!(jobs().await, [("cancellation".into(), 11)]);

    let short = moved - clock::DAY + 3600;
    let local = clock::stamp(short);
    let rule = f
        .create_rule(
            "default",
            &[f.direct_monitor],
            json!({"kind": "single", "starts": &local[..16], "duration_minutes": 60}),
        )
        .await;
    let base = format!("/api/v1/maintenances/{rule}/announcements");
    let notice = api(
        &f.app,
        Method::POST,
        "default",
        &base,
        json!({
            "page_id": page, "name": "Short notice", "body_markdown": BODY, "component_ids": [f.component],
            "occurrence": short.to_string(), "notify_subscribers": true, "reminder_hours": 24,
        }),
    )
    .await;
    let id = notice["id"].as_i64().unwrap();
    assert!(f
        .store
        .read(move |conn| {
            Ok(conn
                .prepare("SELECT 1 FROM maintenance_announcement WHERE id = ?1 AND email_due_at IS NULL")?
                .exists([id])?)
        })
        .await
        .unwrap());
    api(&f.app, Method::DELETE, "default", &format!("{base}/{id}"), Value::Null).await;
    server.follow_incidents().await.unwrap();
    assert_eq!(jobs().await, [("cancellation".into(), 11)]);
}

#[tokio::test]
async fn publication_revalidates_current_schedule_and_confirmation() {
    let f = Fixture::new().await;
    let targets = [f.direct_monitor, f.group];
    let rule = f.create_rule("default", &targets, weekly(30)).await;
    let base = maintenance_announcements("default", rule);
    let start = utc(START, "Europe/Paris");
    let mut fields = form(f.page, start, "Uncommitted update", &[f.component]);
    let review = f.review(1, &base, &fields).await;
    fields.push(("review".into(), review));
    let path = format!("{base}/publish");
    let original = f.effects().await;
    f.post(2, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    let mut edited = fields.clone();
    edited[2].1 = "Edited after review".into();
    f.post(1, &path, &edited).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, original);

    f.replace_rule(rule, &targets, weekly(45)).await;
    let after_calendar = f.effects().await;
    let stale = f.post(1, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(stale.2.contains("Review the announcement again"));
    assert!(stale.2.contains("value=\"Uncommitted update\""));
    assert!(stale.2.contains("22:45 +02:00"));
    assert_eq!(f.effects().await, after_calendar);

    fields.pop();
    let review = f.review(1, &base, &fields).await;
    fields.push(("review".into(), review));
    f.replace_rule(
        rule,
        &targets,
        json!({"kind":"weekdays", "days":[7], "time":"23:00", "duration_minutes":45}),
    )
    .await;
    let after_move = f.effects().await;
    let stale = f.post(1, &path, &fields).await.expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(stale.2.contains("This occurrence is no longer available"));
    assert!(stale.2.contains("value=\"Uncommitted update\""));
    assert_eq!(hidden(&stale.2, "occurrence"), (start + 3600).to_string());
    assert_eq!(f.effects().await, after_move);
    let impossible = f
        .post(
            1,
            &format!("{base}/preview"),
            &form(f.page, start - 60, "Invalid occurrence", &[f.component]),
        )
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(impossible.2.contains("This occurrence is no longer available"));
    let mut noncanonical = form(f.page, start + 3600, "Noncanonical occurrence", &[f.component]);
    noncanonical[1].1.insert(0, '+');
    f.post(1, &format!("{base}/preview"), &noncanonical)
        .await
        .expect(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.effects().await, after_move);
}

#[tokio::test]
async fn scoped_identity_and_csrf_precede_all_announcement_actions() {
    let f = Fixture::new().await;
    let rule = f.create_rule("default", &[f.direct_monitor], weekly(60)).await;
    let other_rule = f.create_rule("default", &[f.group], weekly(60)).await;
    let foreign_rule = f.create_rule("other", &[f.foreign_monitor], weekly(60)).await;
    let base = maintenance_announcements("default", rule);
    let other_base = maintenance_announcements("default", other_rule);
    let foreign_base = maintenance_announcements("other", foreign_rule);
    let disguised = maintenance_announcements("default", foreign_rule);
    let missing = maintenance_announcements("default", i64::MAX);
    let start = utc(START, "Europe/Paris");
    let mut fields = form(f.page, start, "Local announcement", &[f.component]);
    let confirmation = f.review(1, &base, &fields).await;
    fields.push(("review".into(), confirmation));
    let reply = f
        .post(1, &format!("{base}/publish"), &fields)
        .await
        .expect(StatusCode::SEE_OTHER);
    let detail = location(&reply).split('?').next().unwrap();
    let local_id = detail.rsplit('/').next().unwrap();
    let mut foreign_fields = form(
        f.foreign_page,
        utc(START, "UTC"),
        "Foreign announcement",
        &[f.foreign_component],
    );
    let confirmation = f.review(1, &foreign_base, &foreign_fields).await;
    foreign_fields.push(("review".into(), confirmation));
    let foreign_reply = f
        .post(1, &format!("{foreign_base}/publish"), &foreign_fields)
        .await
        .expect(StatusCode::SEE_OTHER);
    let foreign_id = location(&foreign_reply)
        .split('?')
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();

    let history = f.get(4, &format!("{base}/history")).await.expect(StatusCode::OK).2;
    assert!(history.contains("Local announcement"));
    assert!(!history.contains("Foreign announcement"));
    let viewer = f.get(4, detail).await.expect(StatusCode::OK).2;
    assert!(viewer.contains("Local announcement"));
    for action in ["id=\"announcement-form\"", "/publish\"", "/withdraw\""] {
        assert!(!viewer.contains(action));
    }
    let editor = f.get(3, detail).await.expect(StatusCode::OK).2;
    let key = [("request_key".into(), hidden(&editor, "request_key").into())];
    let before = f.effects().await;
    let not_found = f.get(4, &missing).await.expect(StatusCode::NOT_FOUND).2;
    for path in [
        disguised.clone(),
        format!("{base}/{foreign_id}"),
        format!("{other_base}/{local_id}"),
        format!("{base}?page_id={}", f.foreign_page),
    ] {
        assert_eq!(f.get(4, &path).await.expect(StatusCode::NOT_FOUND).2, not_found);
    }

    let proof = csrf_token(&session(3));
    let other_proof = csrf_token(&session(1));
    for (href, submitted) in [
        (format!("{base}/preview"), fields.as_slice()),
        (format!("{base}/publish"), &fields),
        (format!("{detail}/preview"), &fields),
        (format!("{detail}/publish"), &fields),
        (format!("{detail}/withdraw"), &key),
    ] {
        f.post(4, &href, submitted).await.expect(StatusCode::FORBIDDEN);
        for (origin, token) in [
            (Some(ADMIN_ORIGIN), None),
            (Some(ADMIN_ORIGIN), Some("invalid")),
            (Some(ADMIN_ORIGIN), Some(other_proof.expose())),
            (Some(PUBLIC_ORIGIN), Some(proof.expose())),
            (Some("null"), Some(proof.expose())),
            (None, Some(proof.expose())),
        ] {
            let reply = f
                .post_with(3, &href, submitted, origin, token)
                .await
                .expect(StatusCode::FORBIDDEN);
            assert_eq!(reply.json()["code"], "invalid_csrf");
        }
    }
    let no_proof = f
        .post_with(3, &format!("{disguised}/preview"), &fields, Some(ADMIN_ORIGIN), None)
        .await
        .expect(StatusCode::FORBIDDEN);
    assert_eq!(no_proof.json()["code"], "invalid_csrf");

    for action in ["preview", "publish"] {
        for path in [
            &missing,
            &disguised,
            &format!("{other_base}/{local_id}"),
            &format!("{base}/{foreign_id}"),
        ] {
            let reply = f
                .post(4, &format!("{path}/{action}"), &fields)
                .await
                .expect(StatusCode::NOT_FOUND);
            assert_eq!(reply.2, not_found);
        }
        for (page, component) in [
            (f.foreign_page, f.foreign_component),
            (f.draft_page, f.component),
            (i64::MAX, f.component),
            (f.page, f.foreign_component),
            (f.page, f.wrong_page_component),
            (f.page, f.uncovered_component),
            (f.page, f.hidden_component),
            (f.page, i64::MAX),
        ] {
            let invalid = form(page, start, "Invalid scope", &[component]);
            let reply = f
                .post(4, &format!("{base}/{action}"), &invalid)
                .await
                .expect(StatusCode::NOT_FOUND);
            assert_eq!(reply.2, not_found);
        }
    }
    for id in [
        &format!("{disguised}/{foreign_id}"),
        &format!("{base}/{foreign_id}"),
        &format!("{other_base}/{local_id}"),
        &format!("{base}/{}", i64::MAX),
    ] {
        let reply = f
            .post(4, &format!("{id}/withdraw"), &key)
            .await
            .expect(StatusCode::NOT_FOUND);
        assert_eq!(reply.2, not_found);
    }
    assert_eq!(f.effects().await, before);
}
