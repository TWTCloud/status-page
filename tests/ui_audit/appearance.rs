use super::{Fixture, Screen, ADMIN};
use axum::body::Body;
use axum::http::{header, Method, StatusCode};
use axum::response::Response;
use base64::{engine::general_purpose::STANDARD, Engine};
use status_page::http::admin::csrf_token;
use tower::ServiceExt;

// Generated 48 × 48 blue circle with three white bars. No external artwork.
const LOGO: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAADAAAAAwCAYAAABXAvmHAAAArklEQVR42u3asQ2AMAxEUW/CYkzDzFQ0UCOlILE5",
    "n62LlP4/CQpszHTMtv24V27Z8HRIVDgc8lc4BIKKD0egw0Mh2fEuBEv8MqI0gC1+CsEa/xlRGoCKOK97eN2I",
    "0gDkY+AFDBGlAegXMQLwQqADBRBAgGSAN1AAAQQQQAAuwCyCAeD6HqAEzCCyAWUnElSTCc2F2o4WNZ3WjqD",
    "ZlkZLvjZr1haL7ja/GrT52YPhPLqMfBKpi28CAAAAAElFTkSuQmCC",
);

async fn upload(fixture: &Fixture, root: &str, kind: &str, image: &[u8]) -> Response {
    let editor = &fixture.sessions["editor"];
    let proof = csrf_token(&editor.value);
    let boundary = "ui-audit-branding";
    let mut payload = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\n{}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"example.png\"\r\n\
         Content-Type: image/png\r\n\r\n",
        proof.expose(),
    )
    .into_bytes();
    payload.extend_from_slice(image);
    payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let request = fixture
        .request(Method::POST, &format!("{root}/branding/{kind}"), Some(editor))
        .header(header::ORIGIN, &fixture.origin)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(payload))
        .unwrap();
    fixture.app.clone().oneshot(request).await.unwrap()
}

pub(super) async fn prepare(fixture: &mut Fixture, page: i64) {
    let root = format!("{ADMIN}/pages/{page}");
    let edit = format!("{root}/edit");
    let empty = fixture.get(&edit, Some(&fixture.sessions["editor"])).await;
    fixture
        .prepared("appearance-empty", empty, StatusCode::OK, |html| {
            assert!(html.contains("Importer un logo"));
            html
        })
        .await;

    let invalid = upload(fixture, &root, "logo", b"Fictitious example file").await;
    fixture
        .prepared("appearance-error", invalid, StatusCode::UNPROCESSABLE_ENTITY, |html| {
            assert!(html.contains("Choisissez une image PNG, JPEG ou WebP valide."));
            html
        })
        .await;

    let image = STANDARD.decode(LOGO).unwrap();
    for kind in ["logo", "favicon"] {
        let response = upload(fixture, &root, kind, &image).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "upload example {kind}");
    }
    fixture.screens.push(
        Screen::new("appearance-populated", edit)
            .session("editor")
            .ready("img[data-preview-logo]:not([hidden])"),
    );
}
