//! S3 request authentication shared by backup and snapshot storage.

use crate::error::{Context, Error, Result};
use aws_lc_rs::{digest, hmac};
use http::{header, HeaderMap, HeaderValue, Method};
use jiff::civil::datetime;
use jiff::SignedDuration;
use rusty_s3::Credentials;
use std::fmt::Write as _;
use url::{Position, Url};

pub(crate) struct Signer<'a> {
    pub region: &'a str,
    pub credentials: &'a Credentials,
}

impl Signer<'_> {
    pub fn headers(&self, method: &Method, url: &Url, fields: &[(&str, &str)], checksum: &str) -> Result<HeaderMap> {
        let authority = &url[Position::BeforeHost..Position::AfterPort];
        let date = datetime(1970, 1, 1, 0, 0, 0, 0)
            .checked_add(SignedDuration::from_secs(crate::clock::now()))
            .or_code("invalid S3 signing time")?
            .strftime("%Y%m%dT%H%M%SZ")
            .to_string();
        let day = &date[..8];
        let mut signed = vec![
            ("host", authority),
            ("x-amz-date", date.as_str()),
            ("x-amz-content-sha256", checksum),
        ];
        signed.extend_from_slice(fields);
        if let Some(token) = self.credentials.token() {
            signed.push(("x-amz-security-token", token));
        }
        signed.sort_unstable_by_key(|(name, _)| *name);

        let mut parts: Vec<_> = url.query().unwrap_or_default().split('&').collect();
        parts.sort_unstable();
        let mut canonical = zeroize::Zeroizing::new(format!("{method}\n{}\n{}\n", url.path(), parts.join("&")));
        let mut names = Vec::new();
        let mut headers = HeaderMap::new();
        for (name, value) in signed {
            names.push(name);
            writeln!(canonical, "{name}:{}", value.trim()).expect("write to string");
            let name = header::HeaderName::from_bytes(name.as_bytes()).or_code("invalid S3 header name")?;
            let mut value = HeaderValue::from_str(value).or_code("invalid S3 header value")?;
            if name == "x-amz-security-token" {
                value.set_sensitive(true);
            }
            headers.insert(name, value);
        }
        let names = names.join(";");
        write!(canonical, "\n{names}\n{checksum}").expect("write to string");

        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let canonical_hash = hex(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref());
        let target = format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{canonical_hash}");
        let secret = zeroize::Zeroizing::new(format!("AWS4{}", self.credentials.secret()));
        let date_key = sign(secret.as_bytes(), day);
        let region_key = sign(date_key.as_ref(), self.region);
        let service_key = sign(region_key.as_ref(), "s3");
        let key = sign(service_key.as_ref(), "aws4_request");
        let signature = hex(sign(key.as_ref(), &target).as_ref());
        let mut authorization = HeaderValue::from_str(&format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={names},Signature={signature}",
            self.credentials.key(),
        ))
        .map_err(|_| Error::Code("invalid S3 credentials"))?;
        authorization.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, authorization);
        Ok(headers)
    }
}

fn sign(key: &[u8], data: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut value = String::new();
    for byte in bytes {
        write!(value, "{byte:02x}").expect("write to string");
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;

    #[test]
    fn sigv4_uses_the_compact_utc_timestamp_in_both_headers() {
        let credentials = Credentials::new("example-key", "example-secret");
        let signer = Signer {
            region: "us-east-1",
            credentials: &credentials,
        };
        let url = Url::parse("https://example.org/object").unwrap();
        let before = clock::now();
        let headers = signer.headers(&Method::GET, &url, &[], "UNSIGNED-PAYLOAD").unwrap();
        let after = clock::now();
        let date = headers["x-amz-date"].to_str().unwrap();
        assert!((before..=after).any(|time| date == clock::stamp(time).replace(['-', ':'], "")));
        let scope = format!("Credential=example-key/{}/us-east-1/s3/aws4_request,", &date[..8]);
        assert!(headers[header::AUTHORIZATION].to_str().unwrap().contains(&scope));
    }
}
