//! Why a check failed, as a stable code the console puts into words.

use crate::probe::Failure;
use serde::Serialize;

/// Read from `heartbeat.msg`, which keeps the text that notifications send.
///
/// `CheckFailed` stands for a collector that gives no detail, and `Answered` for an inverted
/// monitor, which fails when its target answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub(crate) enum Cause {
    Timeout,
    NameNotFound,
    DnsError,
    DnsNoRecord,
    ConnectionRefused,
    ConnectionFailed,
    Tls,
    HttpStatus { status: u16 },
    Redirect,
    ResponseTooLarge,
    TextMissing,
    TextFound,
    InvalidJson,
    ValueMismatch,
    QueryTooCostly,
    UnexpectedReply,
    AuthenticationFailed,
    InvalidConfiguration,
    TargetNotAllowed,
    PingUnavailable,
    ProbeUnavailable,
    ContainerMissing,
    ContainerDown,
    NoSignal,
    ReportedDown,
    MemberDown,
    MemberPending,
    CheckFailed,
    Answered,
    Other { text: String },
}

impl Cause {
    /// `message` belongs to a failed check. The script behind a push monitor writes its own text,
    /// which must not be mistaken for the words of a probe.
    pub(crate) fn read(message: String, push: bool) -> Self {
        let known = if push {
            Self::of_push(&message)
        } else {
            Self::of_probe(&message)
        };
        known.unwrap_or(Self::Other { text: message })
    }

    fn of_push(message: &str) -> Option<Self> {
        Some(match message {
            "No heartbeat in the time window" => Self::NoSignal,
            "Heartbeat reported down" => Self::ReportedDown,
            "Heartbeat received" => Self::Answered,
            _ => return None,
        })
    }

    fn of_probe(message: &str) -> Option<Self> {
        if let Some(failure) = Failure::ALL.into_iter().find(|failure| failure.message() == message) {
            return Some(failure.into());
        }
        Some(match message {
            "Probe timed out" => Self::Timeout,
            "host not found" | "NXDOMAIN" => Self::NameNotFound,
            "DNS error" | "SERVFAIL" | "REFUSED" => Self::DnsError,
            "no answer" => Self::DnsNoRecord,
            "connection error" | "ICMP error" | "Probe connection failed" => Self::ConnectionFailed,
            "TLS certificate missing" | "TLS certificate invalid" => Self::Tls,
            "too many redirects" | "invalid redirect" => Self::Redirect,
            "response body limit reached (2 MiB)" => Self::ResponseTooLarge,
            "keyword not found" => Self::TextMissing,
            "keyword found" => Self::TextFound,
            "invalid JSON response" => Self::InvalidJson,
            "JSON query did not match" | "DNS condition did not match" => Self::ValueMismatch,
            "JSON query takes too many steps" => Self::QueryTooCostly,
            "HTTP request failed" => Self::UnexpectedReply,
            "invalid HTTP target"
            | "invalid HTTP request"
            | "invalid HTTP method"
            | "invalid HTTP header"
            | "invalid JSONPath"
            | "invalid host"
            | "invalid TLS server name"
            | "invalid DNS name"
            | "DNS configuration error"
            | "no ICMP packets requested" => Self::InvalidConfiguration,
            "ICMP not permitted on this host" | "ICMP socket error" => Self::PingUnavailable,
            "A child monitor is down" => Self::MemberDown,
            "A child monitor is pending" => Self::MemberPending,
            "No probe result" | "Probe failed" | "Probe retry pending" | "Probe check failed" => Self::CheckFailed,
            "ok" | "connected" | "TLS handshake succeeded" | "JSON query matched" | "Child monitors are up" => {
                Self::Answered
            }
            _ if message.ends_with(" ICMP replies") => Self::Answered,
            _ => Self::HttpStatus {
                status: http_status(message)?,
            },
        })
    }
}

impl From<Failure> for Cause {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::ConnectionRefused => Self::ConnectionRefused,
            Failure::ConnectionFailed => Self::ConnectionFailed,
            Failure::ResolutionFailed => Self::NameNotFound,
            Failure::AuthenticationFailed => Self::AuthenticationFailed,
            Failure::Tls => Self::Tls,
            Failure::UnexpectedReply => Self::UnexpectedReply,
            Failure::ConditionMismatch => Self::ValueMismatch,
            Failure::Timeout => Self::Timeout,
            Failure::InvalidConfiguration => Self::InvalidConfiguration,
            Failure::Unavailable => Self::ProbeUnavailable,
            Failure::ContainerMissing => Self::ContainerMissing,
            Failure::ContainerDown => Self::ContainerDown,
            Failure::TargetNotAllowed => Self::TargetNotAllowed,
        }
    }
}

fn http_status(message: &str) -> Option<u16> {
    let code = message.strip_prefix("HTTP ")?;
    if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    code.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collector_contract::Diagnostic;
    use serde_json::{json, Value};

    fn code(message: &str, push: bool) -> Value {
        serde_json::to_value(Cause::read(message.into(), push)).unwrap()
    }

    #[test]
    fn probe_messages_have_a_stable_code() {
        for (message, expected) in [
            ("timeout", "timeout"),
            ("host not found", "name_not_found"),
            ("DNS resolution failed", "name_not_found"),
            ("NXDOMAIN", "name_not_found"),
            ("SERVFAIL", "dns_error"),
            ("REFUSED", "dns_error"),
            ("DNS error", "dns_error"),
            ("no answer", "dns_no_record"),
            ("connection refused", "connection_refused"),
            ("connection failed", "connection_failed"),
            ("connection error", "connection_failed"),
            ("ICMP error", "connection_failed"),
            ("TLS error", "tls"),
            ("TLS certificate missing", "tls"),
            ("TLS certificate invalid", "tls"),
            ("too many redirects", "redirect"),
            ("invalid redirect", "redirect"),
            ("response body limit reached (2 MiB)", "response_too_large"),
            ("keyword not found", "text_missing"),
            ("keyword found", "text_found"),
            ("invalid JSON response", "invalid_json"),
            ("JSON query did not match", "value_mismatch"),
            ("DNS condition did not match", "value_mismatch"),
            ("condition mismatch", "value_mismatch"),
            ("JSON query takes too many steps", "query_too_costly"),
            ("HTTP request failed", "unexpected_reply"),
            ("unexpected reply", "unexpected_reply"),
            ("authentication failed", "authentication_failed"),
            ("invalid HTTP target", "invalid_configuration"),
            ("invalid HTTP request", "invalid_configuration"),
            ("invalid HTTP method", "invalid_configuration"),
            ("invalid HTTP header", "invalid_configuration"),
            ("invalid JSONPath", "invalid_configuration"),
            ("invalid host", "invalid_configuration"),
            ("invalid TLS server name", "invalid_configuration"),
            ("invalid DNS name", "invalid_configuration"),
            ("DNS configuration error", "invalid_configuration"),
            ("no ICMP packets requested", "invalid_configuration"),
            ("invalid probe configuration", "invalid_configuration"),
            ("target not allowed", "target_not_allowed"),
            ("ICMP not permitted on this host", "ping_unavailable"),
            ("ICMP socket error", "ping_unavailable"),
            ("probe unavailable at this location", "probe_unavailable"),
            ("container not found", "container_missing"),
            ("container not running or unhealthy", "container_down"),
            ("A child monitor is down", "member_down"),
            ("A child monitor is pending", "member_pending"),
            ("No probe result", "check_failed"),
            ("ok", "answered"),
            ("connected", "answered"),
            ("TLS handshake succeeded", "answered"),
            ("JSON query matched", "answered"),
            ("3 of 3 ICMP replies", "answered"),
            ("Child monitors are up", "answered"),
        ] {
            assert_eq!(code(message, false), json!({ "code": expected }), "{message}");
        }
    }

    #[test]
    fn collector_failures_have_a_code() {
        for (diagnostic, expected) in [
            (Diagnostic::Down, "check_failed"),
            (Diagnostic::Pending, "check_failed"),
            (Diagnostic::CheckFailed, "check_failed"),
            (Diagnostic::Timeout, "timeout"),
            (Diagnostic::ConnectionFailed, "connection_failed"),
        ] {
            assert_eq!(code(diagnostic.message(), false), json!({ "code": expected }));
        }
    }

    #[test]
    fn http_status_is_a_parameter() {
        assert_eq!(code("HTTP 503", false), json!({"code": "http_status", "status": 503}));
        for message in ["HTTP 50", "HTTP 5030", "HTTP +50", "HTTP abc", "http 503"] {
            assert_eq!(code(message, false), json!({"code": "other", "text": message}));
        }
    }

    #[test]
    fn unknown_text_is_kept() {
        assert_eq!(
            code("192.0.2.1, 192.0.2.2", false),
            json!({"code": "other", "text": "192.0.2.1, 192.0.2.2"})
        );
    }

    #[test]
    fn push_text_is_not_mistaken_for_a_probe() {
        for (message, expected) in [
            ("No heartbeat in the time window", "no_signal"),
            ("Heartbeat reported down", "reported_down"),
            ("Heartbeat received", "answered"),
        ] {
            assert_eq!(code(message, true), json!({ "code": expected }), "{message}");
        }
        for message in ["ok", "timeout", "HTTP 503", "Disk full"] {
            assert_eq!(code(message, true), json!({"code": "other", "text": message}));
        }
    }
}
