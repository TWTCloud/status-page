//! The public page with its subscription form, and with the question that follows a link.

use super::page_copies::copy;
use super::{Fixture, Screen, KEY, PUBLIC};
use aws_lc_rs::aead::{Aad, RandomizedNonceKey, AES_256_GCM};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use twt_status::store::Store;

const SUBSCRIPTIONS: &str = "/p/followed-services";

pub(super) async fn prepare(fixture: &mut Fixture, store: &Store) {
    let files = ["", "summary.json", "history.json"];
    copy(fixture, SUBSCRIPTIONS, &files, |file, document| {
        if file == "summary.json" {
            document["page"]["email_subscriptions"] = true.into();
        }
    })
    .await;
    fixture.screens.extend([
        Screen::new("public-subscribe", format!("{SUBSCRIPTIONS}/")).ready("#email-subscription form"),
        Screen::new(
            "public-subscribe-confirm",
            format!("{SUBSCRIPTIONS}/#subscribe=example-confirmation"),
        )
        .ready("#subscription-link button"),
        Screen::new("public-unsubscribe", leave_link(store).await).ready("form button"),
    ]);
}

/// The link of a message, sealed like the server seals it with the key of the fixture.
async fn leave_link(store: &Store) -> String {
    let (id, public_id): (i64, String) = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id, public_id FROM status_page WHERE org_id = 1 AND slug = ?1",
                [PUBLIC.trim_start_matches("/p/")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let key = RandomizedNonceKey::new(&AES_256_GCM, &KEY).unwrap();
    let mut subscriber = b"1".to_vec();
    let purpose = format!("page-subscriber:leave:v1:1:{id}");
    let nonce = key
        .seal_in_place_append_tag(Aad::from(purpose.as_bytes()), &mut subscriber)
        .unwrap();
    let token = URL_SAFE_NO_PAD.encode([nonce.as_ref().as_slice(), subscriber.as_slice()].concat());
    format!("/p/{public_id}/unsubscribe/{token}")
}
