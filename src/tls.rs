//! Certificate pinning for the database connection.
//!
//! Managed PostgreSQL offers often present a self-signed certificate whose
//! name does not match the shared host name. Instead of a CA chain and a
//! host name, the operator approves the SHA-256 digest of the server's leaf
//! certificate. The handshake signature is still verified against that
//! certificate, and its validity period is enforced.

use crate::clock;
use aws_lc_rs::digest;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use std::sync::Arc;

#[derive(Debug)]
pub struct PinnedVerifier {
    expected: [u8; 32],
    algorithms: WebPkiSupportedAlgorithms,
}

pub fn parse_fingerprint(hex: &str) -> Option<[u8; 32]> {
    if !crate::config::valid_fingerprint(hex) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl PinnedVerifier {
    pub fn new(expected: [u8; 32]) -> Self {
        PinnedVerifier {
            expected,
            algorithms: rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        }
    }
}

pub fn client_config(expected: [u8; 32]) -> Result<rustls::ClientConfig, TlsError> {
    Ok(
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedVerifier::new(expected)))
            .with_no_client_auth(),
    )
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if !same(digest::digest(&digest::SHA256, end_entity).as_ref(), &self.expected) {
            return Err(TlsError::General("certificate fingerprint mismatch".into()));
        }
        let (not_before, not_after) = validity(end_entity).ok_or(TlsError::General("unreadable certificate".into()))?;
        let now = now.as_secs() as i64;
        if now < not_before || now > not_after {
            return Err(TlsError::General("certificate outside validity period".into()));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Reads one DER element: (tag, content, rest).
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let length = rest[..count].iter().fold(0usize, |acc, b| (acc << 8) | *b as usize);
        (length, &rest[count..])
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

fn der_time(tag: u8, value: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(value).ok()?.strip_suffix('Z')?;
    let (year, rest) = match (tag, text.len()) {
        (0x17, 12) => {
            let yy: i64 = text[..2].parse().ok()?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &text[2..])
        }
        (0x18, 14) => (text[..4].parse().ok()?, &text[4..]),
        _ => return None,
    };
    if !rest.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let field = |i: usize| rest[i..i + 2].parse::<u32>().ok();
    clock::from_fields(year, field(0)?, field(2)?, field(4)?, field(6)?, field(8)?)
}

/// notBefore / notAfter of an X.509 certificate.
pub fn validity(der: &[u8]) -> Option<(i64, i64)> {
    let (0x30, certificate, _) = element(der)? else {
        return None;
    };
    let (0x30, tbs, _) = element(certificate)? else {
        return None;
    };
    let mut rest = tbs;
    let (tag, _, after) = element(rest)?;
    if tag == 0xa0 {
        rest = after;
    }
    for _ in 0..3 {
        // serialNumber, signature algorithm, issuer
        rest = element(rest)?.2;
    }
    let (0x30, validity, _) = element(rest)? else {
        return None;
    };
    let (tag1, before, rest) = element(validity)?;
    let (tag2, after, _) = element(rest)?;
    Some((der_time(tag1, before)?, der_time(tag2, after)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Self-signed test certificate (CN=status-page-test, 2026-12-11 to 2036-12-08).
    // Public test fixture only; its private key was discarded.
    const TEST_CERT: &str = include_str!("../tests/fixtures/test-cert.der.hex");

    fn cert() -> Vec<u8> {
        let hex: String = TEST_CERT.split_whitespace().collect();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn validity_period_is_read() {
        let (before, after) = validity(&cert()).unwrap();
        assert_eq!(clock::date(before), "2026-12-11");
        assert_eq!(clock::date(after), "2036-12-08");
        assert!(validity(&cert()[..40]).is_none());
    }

    #[test]
    fn only_the_pinned_digest_is_accepted() {
        let der = cert();
        let pin: [u8; 32] = digest::digest(&digest::SHA256, &der).as_ref().try_into().unwrap();
        let name = ServerName::try_from("db.example.com").unwrap();
        let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(1_796_990_400 + 86_400));
        let cert = CertificateDer::from(der);
        assert!(PinnedVerifier::new(pin)
            .verify_server_cert(&cert, &[], &name, &[], now)
            .is_ok());
        let mut other = pin;
        other[0] ^= 1;
        assert!(PinnedVerifier::new(other)
            .verify_server_cert(&cert, &[], &name, &[], now)
            .is_err());
        let expired = UnixTime::since_unix_epoch(std::time::Duration::from_secs(2_200_000_000));
        assert!(PinnedVerifier::new(pin)
            .verify_server_cert(&cert, &[], &name, &[], expired)
            .is_err());
        assert_eq!(parse_fingerprint(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(parse_fingerprint("AB"), None);
    }
}
