//! The public status page files: served by the server, or exported for a
//! static host that reads its data from the server's public origin.

use crate::error::{Context, Error, Result};
use crate::store::public_status::public_id;
use std::io::ErrorKind;
use std::path::Path;
use url::{Host, Url};

pub(crate) const INDEX: &str = include_str!("../web/public-status/index.html");
pub(crate) const NOT_FOUND: &str = include_str!("../web/public-status/not-found.html");
pub(crate) const UI_TOKENS: &[u8] = include_bytes!("../web/public-status/ui-tokens.css");
pub(crate) const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub(crate) const FONT: &str = "font/woff2";

/// Files served under `/public-status/`: name, media type, content.
pub(crate) const ASSETS: [(&str, &str, &[u8]); 11] = [
    ("ui-tokens.css", "text/css; charset=utf-8", UI_TOKENS),
    (
        "status.css",
        "text/css; charset=utf-8",
        include_bytes!("../web/public-status/status.css"),
    ),
    (
        "status.js",
        "application/javascript",
        include_bytes!("../web/public-status/status.js"),
    ),
    (
        "i18n.js",
        "application/javascript",
        include_bytes!("../web/public-status/i18n.js"),
    ),
    (
        "source.js",
        "application/javascript",
        include_bytes!("../web/public-status/source.js"),
    ),
    (
        "subscribe.js",
        "application/javascript",
        include_bytes!("../web/public-status/subscribe.js"),
    ),
    (
        "widget.js",
        "application/javascript",
        include_bytes!("../web/public-status/widget.js"),
    ),
    (
        "theme.js",
        "application/javascript",
        include_bytes!("../web/public-status/theme.js"),
    ),
    (
        "appearance.js",
        "application/javascript",
        include_bytes!("../web/public-status/appearance.js"),
    ),
    (
        "hanken-grotesk-latin.woff2",
        FONT,
        include_bytes!("../web/fonts/hanken-grotesk-latin.woff2"),
    ),
    (
        "OFL-hankengrotesk.txt",
        "text/plain; charset=utf-8",
        include_bytes!("../web/fonts/OFL-hankengrotesk.txt"),
    ),
];

const OWN_DATA: &str = "connect-src 'self'";
const OWN_IMAGES: &str = "img-src 'self'";

/// Writes the page files to `out`, which must be missing or empty. The page
/// reads its data from `api` and shows `page` at the root of its host.
pub fn export(api: &str, page: Option<&str>, out: &Path) -> Result<()> {
    let index = index_html(api, page)?;
    let headers = format!(
        "/*\n  Content-Security-Policy: {}\n  Referrer-Policy: no-referrer\n  X-Content-Type-Options: nosniff\n",
        reading_from(CSP, &data_origin(api)?)
    );
    match std::fs::read_dir(out).map(|mut entries| entries.next().is_none()) {
        Ok(true) => {}
        Ok(false) => return Err(Error::Code("output directory is not empty")),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            std::fs::create_dir_all(out).or_code("cannot create output directory")?;
        }
        Err(_) => return Err(Error::Code("cannot read output directory")),
    }
    let assets = out.join("public-status");
    std::fs::create_dir(&assets).or_code("cannot create output directory")?;
    for (name, _, content) in ASSETS {
        std::fs::write(assets.join(name), content).or_code("cannot write page files")?;
    }
    std::fs::write(out.join("index.html"), index).or_code("cannot write page files")?;
    std::fs::write(out.join("_headers"), headers).or_code("cannot write page files")
}

/// The page's `index.html` for a static host: the two `<meta>` tags that
/// `source.js` reads, and a CSP that lets the page read from `api`.
pub fn index_html(api: &str, page: Option<&str>) -> Result<String> {
    let api = data_origin(api)?;
    let mut tags = format!(r#"<meta name="status-api" content="{api}">"#);
    if let Some(page) = page {
        if !public_id(page) {
            return Err(Error::Code("invalid page name"));
        }
        tags.push_str(&format!("\n  <meta name=\"status-page\" content=\"{page}\">"));
    }
    let charset = r#"<meta charset="utf-8">"#;
    Ok(reading_from(INDEX, &api).replacen(charset, &format!("{charset}\n  {tags}"), 1))
}

fn reading_from(policy: &str, api: &str) -> String {
    policy
        .replacen(OWN_DATA, &format!("connect-src {api}"), 1)
        .replacen(OWN_IMAGES, &format!("{OWN_IMAGES} {api}"), 1)
}

/// The rule of `source.js`: `https`, or `http` on a loopback address, a
/// host name or IP address, and nothing after the origin. URL parsing keeps
/// characters such as `"` and `,` in host names, which would break the
/// attribute and the CSP the origin is written into.
fn data_origin(value: &str) -> Result<String> {
    let invalid = Error::Code("invalid data origin");
    let url = Url::parse(value).map_err(|_| invalid.clone())?;
    let host = match url.host() {
        Some(Host::Domain(name)) => name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'),
        Some(Host::Ipv4(_) | Host::Ipv6(_)) => true,
        None => false,
    };
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let origin = url.origin().ascii_serialization();
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !host || !secure || url.as_str() != format!("{origin}/") {
        return Err(invalid);
    }
    Ok(origin)
}

#[cfg(test)]
mod tests {
    use super::{CSP, INDEX, OWN_DATA, OWN_IMAGES};

    #[test]
    fn the_template_has_one_charset_and_one_data_source() {
        assert_eq!(INDEX.matches(r#"<meta charset="utf-8">"#).count(), 1);
        assert_eq!(INDEX.matches(OWN_DATA).count(), 1);
        assert_eq!(CSP.matches(OWN_DATA).count(), 1);
        assert_eq!(INDEX.matches(OWN_IMAGES).count(), 1);
        assert_eq!(CSP.matches(OWN_IMAGES).count(), 1);
    }
}
