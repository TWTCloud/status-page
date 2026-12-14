use status_page::crypto::{Key, Secret};
use status_page::monitor::{Scalar, SnmpAuth, SnmpCondition, SnmpPrivacy, SnmpSecurity, SnmpSpec, SnmpVersion};
use status_page::probe::{snmp, Failure, ProbeCtx, ProbeResult, Verdict};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(2);
const OID: &str = "1.3.6.1.2.1.1.1.0";
const PASSPHRASE: &str = "maplesyrup"; // RFC 3414 Appendix A.3.2 example

fn spec(port: u16, version: SnmpVersion) -> SnmpSpec {
    SnmpSpec {
        host: "127.0.0.1".into(),
        port,
        version,
        oid: OID.into(),
        condition: SnmpCondition::Equals(Scalar::Number(42.into())),
        security: (version == SnmpVersion::V3).then_some(SnmpSecurity::NoAuthNoPriv),
        auth_protocol: None,
        privacy_protocol: None,
        community: (version != SnmpVersion::V3).then(|| Secret::new("example-community")),
        security_name: (version == SnmpVersion::V3).then(|| Secret::new("monitor")),
        auth_passphrase: None,
        privacy_passphrase: None,
    }
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn assert_result(result: ProbeResult, failure: Option<Failure>) {
    if let Some(failure) = failure {
        assert_eq!(result.verdict, Verdict::Down, "expected {}", failure.message());
        assert!(result.msg == failure.message(), "unexpected failure classification");
        assert_eq!(result.ping_ms, None);
    } else {
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.msg == "ok", "reply contents must stay out of the result");
        assert!(result.ping_ms.is_some());
    }
    assert_eq!(result.tls, None);
}

fn authenticated(spec: &mut SnmpSpec, privacy: bool) {
    spec.security = Some(if privacy {
        SnmpSecurity::AuthPriv
    } else {
        SnmpSecurity::AuthNoPriv
    });
    spec.auth_protocol = Some(if privacy { SnmpAuth::Sha1 } else { SnmpAuth::Sha256 });
    spec.auth_passphrase = Some(Secret::new(PASSPHRASE));
    if privacy {
        spec.privacy_protocol = Some(SnmpPrivacy::Aes128Cfb);
        spec.privacy_passphrase = Some(Secret::new(PASSPHRASE));
    }
}

fn invalid(spec: &SnmpSpec, field: &str) {
    assert!(snmp::validate(spec)
        .unwrap_err()
        .iter()
        .any(|error| error.field == field));
}

#[test]
fn validates_numeric_oid_and_required_community() {
    let mut spec = spec(161, SnmpVersion::V2c);
    for oid in ["1.3.6.1", ".2.4294967295.0", "0.39"] {
        spec.oid = oid.into();
        assert!(snmp::validate(&spec).is_ok());
    }
    for oid in ["sysDescr.0", "1.40.0", "..1.3", "1.3.-1", "1.3.4294967296", "1", "1.3."] {
        spec.oid = oid.into();
        invalid(&spec, "oid");
    }
    spec.oid = format!("1.3{}", ".1".repeat(127));
    invalid(&spec, "oid");
    spec.oid = format!("1.{}3", "0".repeat(512));
    invalid(&spec, "oid");
    spec.oid = OID.into();
    spec.community = None;
    invalid(&spec, "community");
}

#[test]
fn validates_v3_security_combinations_and_passphrase_length() {
    let mut spec = spec(161, SnmpVersion::V3);
    assert!(snmp::validate(&spec).is_ok());
    spec.security_name = None;
    invalid(&spec, "security_name");
    spec.security_name = Some(Secret::new("x".repeat(33)));
    invalid(&spec, "security_name");
    spec.security_name = Some(Secret::new("monitor"));
    spec.auth_passphrase = Some(Secret::new(PASSPHRASE));
    invalid(&spec, "auth_passphrase");
    authenticated(&mut spec, false);
    assert!(snmp::validate(&spec).is_ok());
    spec.auth_passphrase = Some(Secret::new("éééé"));
    invalid(&spec, "auth_passphrase");
    spec.auth_protocol = None;
    invalid(&spec, "auth_protocol");
    authenticated(&mut spec, true);
    assert!(snmp::validate(&spec).is_ok());
    spec.privacy_protocol = None;
    invalid(&spec, "privacy_protocol");
    spec.privacy_passphrase = None;
    invalid(&spec, "privacy_passphrase");
}

#[test]
fn accepts_only_canonical_snmp_algorithm_spellings() {
    for (auth, privacy, protocol) in [
        ("sha256", "aes128-cfb", Some(SnmpAuth::Sha256)),
        ("sha1", "aes128-cfb", Some(SnmpAuth::Sha1)),
        ("sha-256", "aes128-cfb", None),
        ("sha-1", "aes128-cfb", None),
        ("sha256", "aes-128-cfb", None),
    ] {
        let parsed = serde_json::from_value::<SnmpSpec>(serde_json::json!({
            "host": "example.com",
            "version": "v3",
            "oid": OID,
            "condition": { "operator": "equals", "value": 42 },
            "security": "authPriv",
            "auth_protocol": auth,
            "privacy_protocol": privacy,
            "security_name": "monitor",
            "auth_passphrase": PASSPHRASE,
            "privacy_passphrase": PASSPHRASE,
        }));
        let Some(protocol) = protocol else {
            assert!(parsed.is_err());
            continue;
        };
        let spec = parsed.unwrap();
        assert_eq!(spec.port, 161);
        assert_eq!(spec.auth_protocol, Some(protocol));
        assert_eq!(spec.privacy_protocol, Some(SnmpPrivacy::Aes128Cfb));
        assert!(snmp::validate(&spec).is_ok());
    }
}

#[cfg(not(feature = "probe-snmp"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!snmp::available());
    let result = snmp::check(&spec(161, SnmpVersion::V1), BUDGET, &ctx()).await;
    assert_result(result, Some(Failure::Unavailable));
}

#[cfg(feature = "probe-snmp")]
mod enabled {
    use super::*;
    use aws_lc_rs::{cipher, hmac, iv::FixedLength};
    use snmp2::{AsnReader, MessageType, Pdu, Value};
    use std::{net::SocketAddr, time::Instant};
    use tokio::{net::UdpSocket, time::timeout};

    const OID_BYTES: &[u8] = &[43, 6, 1, 2, 1, 1, 1, 0];
    const OTHER_OID: &[u8] = &[43, 6, 1, 2, 1, 1, 2, 0];
    const ENGINE: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    const SALT: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const SHA1_KEY: [u8; 20] = [
        0x66, 0x95, 0xfe, 0xbc, 0x92, 0x88, 0xe3, 0x62, 0x82, 0x23, 0x5f, 0xc7, 0x15, 0x1f, 0x12, 0x84, 0x97, 0xb3,
        0x8f, 0x3f,
    ]; // RFC 3414 Appendix A.3.2
    const SHA256_KEY: [u8; 32] = [
        0x89, 0x82, 0xe0, 0xe5, 0x49, 0xe8, 0x66, 0xdb, 0x36, 0x1a, 0x6b, 0x62, 0x5d, 0x84, 0xcc, 0xcc, 0x11, 0x16,
        0x2d, 0x45, 0x3e, 0xe8, 0xce, 0x3a, 0x64, 0x45, 0xc2, 0xd6, 0x77, 0x6f, 0x0f, 0x8b,
    ]; // RFC 7860 Appendix A applied to the RFC 3414 password and engine ID with Python hashlib

    // Independent forward BER assembly for the fake agents.
    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let len = u8::try_from(value.len()).unwrap();
        let mut bytes = vec![tag];
        if len >= 128 {
            bytes.push(0x81);
        }
        bytes.push(len);
        bytes.extend(value);
        bytes
    }

    fn sequence(fields: &[Vec<u8>]) -> Vec<u8> {
        tlv(0x30, &fields.concat())
    }

    fn number(value: i32) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let first = bytes
            .windows(2)
            .position(|pair| (pair[0] != 0 || pair[1] & 0x80 != 0) && (pair[0] != 0xff || pair[1] & 0x80 == 0));
        tlv(2, &bytes[first.unwrap_or(3)..])
    }

    fn pdu(tag: u8, id: i32, status: i32, oid: &[u8], value: &[u8]) -> Vec<u8> {
        let bindings = sequence(&[sequence(&[tlv(6, oid), value.to_vec()])]);
        tlv(
            tag,
            &[number(id), number(status), number(i32::from(status != 0)), bindings].concat(),
        )
    }

    async fn receive(agent: &UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut bytes = vec![0; 4096];
        let (size, from) = timeout(BUDGET, agent.recv_from(&mut bytes)).await.unwrap().unwrap();
        bytes.truncate(size);
        (bytes, from)
    }

    async fn bind() -> UdpSocket {
        UdpSocket::bind("127.0.0.1:0").await.unwrap()
    }

    async fn legacy(
        version: SnmpVersion,
        condition: SnmpCondition,
        status: i32,
        value: &[u8],
        fault: Option<&str>,
        expected: Option<Failure>,
    ) {
        let agent = bind().await;
        let mut spec = spec(agent.local_addr().unwrap().port(), version);
        spec.condition = condition;
        let budget = if expected == Some(Failure::Timeout) {
            Duration::from_millis(180)
        } else {
            BUDGET
        };
        let start = Instant::now();
        let context = ctx();
        let (result, ()) = tokio::join!(snmp::check(&spec, budget, &context), async {
            let (request, from) = receive(&agent).await;
            let request = Pdu::from_bytes(&request).unwrap();
            let version = request.version().unwrap() as i32;
            assert_eq!(request.message_type, MessageType::GetRequest);
            let mut vars = request.varbinds;
            let (oid, value_sent) = vars.next().unwrap();
            assert!(oid.as_bytes() == OID_BYTES && matches!(value_sent, Value::Null) && vars.next().is_none());
            let oid = if fault == Some("oid") { OTHER_OID } else { OID_BYTES };
            let id = request.req_id.wrapping_add(i32::from(fault == Some("id")));
            let response = sequence(&[
                number(version),
                tlv(4, request.community),
                pdu(0xa2, id, status, oid, value),
            ]);
            if fault == Some("then-match") {
                let wrong = sequence(&[
                    number(version),
                    tlv(4, request.community),
                    pdu(0xa2, id.wrapping_add(1), status, oid, value),
                ]);
                agent.send_to(&wrong, from).await.unwrap();
            }
            agent.send_to(&response, from).await.unwrap();
        });
        assert_result(result, expected);
        assert!(agent.try_recv_from(&mut [0; 32]).is_err(), "one GET expected");
        if expected == Some(Failure::Timeout) {
            assert!(start.elapsed() >= budget && start.elapsed() < budget + Duration::from_secs(1));
        }
    }

    fn equals(value: i64) -> SnmpCondition {
        SnmpCondition::Equals(Scalar::Number(value.into()))
    }

    #[tokio::test]
    async fn v1_and_v2c_require_the_oid_and_its_value() {
        for version in [SnmpVersion::V1, SnmpVersion::V2c] {
            legacy(version, equals(42), 0, &number(42), None, None).await;
            for absent in [0x80, 0x81, 0x82] {
                legacy(
                    version,
                    equals(42),
                    0,
                    &tlv(absent, &[]),
                    None,
                    Some(Failure::ConditionMismatch),
                )
                .await;
            }
            legacy(
                version,
                equals(42),
                2,
                &tlv(5, &[]),
                None,
                Some(Failure::ConditionMismatch),
            )
            .await;
            legacy(
                version,
                equals(42),
                0,
                &number(41),
                None,
                Some(Failure::ConditionMismatch),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn text_conditions_and_redaction() {
        let secret = "healthy demo-secret-value";
        legacy(
            SnmpVersion::V2c,
            SnmpCondition::Contains("healthy".into()),
            0,
            &tlv(4, secret.as_bytes()),
            None,
            None,
        )
        .await;
        legacy(
            SnmpVersion::V2c,
            SnmpCondition::Equals(Scalar::Text(secret.into())),
            0,
            &tlv(4, secret.as_bytes()),
            None,
            None,
        )
        .await;
        for value in [number(42), tlv(4, &[0xff]), tlv(4, b"other")] {
            legacy(
                SnmpVersion::V2c,
                SnmpCondition::Contains("healthy".into()),
                0,
                &value,
                None,
                Some(Failure::ConditionMismatch),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn numeric_and_boolean_conditions_are_typed() {
        for value in [
            number(42),
            tlv(0x41, &[42]),
            tlv(0x42, &[42]),
            tlv(0x43, &[42]),
            tlv(0x46, &[42]),
        ] {
            legacy(SnmpVersion::V2c, SnmpCondition::Ge(42.into()), 0, &value, None, None).await;
            legacy(SnmpVersion::V2c, SnmpCondition::Lt(43.into()), 0, &value, None, None).await;
        }
        let large = tlv(0x46, &[0x20, 0, 0, 0, 0, 0, 1]);
        let rounded = serde_json::Number::from_f64(9_007_199_254_740_992.0).unwrap();
        legacy(SnmpVersion::V2c, SnmpCondition::Gt(rounded), 0, &large, None, None).await;
        legacy(
            SnmpVersion::V2c,
            SnmpCondition::Equals(Scalar::Boolean(true)),
            0,
            &tlv(1, &[0xff]),
            None,
            None,
        )
        .await;
        legacy(
            SnmpVersion::V2c,
            SnmpCondition::Equals(Scalar::Boolean(true)),
            0,
            &number(1),
            None,
            Some(Failure::ConditionMismatch),
        )
        .await;
    }

    #[tokio::test]
    async fn unrelated_request_id_or_oid_is_ignored_without_resending() {
        for fault in ["id", "oid"] {
            legacy(
                SnmpVersion::V2c,
                equals(42),
                0,
                &number(42),
                Some(fault),
                Some(Failure::Timeout),
            )
            .await;
        }
        legacy(SnmpVersion::V2c, equals(42), 0, &number(42), Some("then-match"), None).await;
    }

    #[tokio::test]
    async fn malformed_value_is_unexpected() {
        legacy(
            SnmpVersion::V2c,
            equals(42),
            0,
            &tlv(2, &[]),
            None,
            Some(Failure::UnexpectedReply),
        )
        .await;
    }

    fn envelope(packet: &[u8]) -> (i32, u8, AsnReader<'_>, AsnReader<'_>) {
        let mut root = AsnReader::from_bytes(packet);
        let mut msg = AsnReader::from_bytes(root.read_raw(0x30).unwrap());
        assert_eq!(msg.read_asn_integer().unwrap(), 3);
        let mut header = AsnReader::from_bytes(msg.read_raw(0x30).unwrap());
        let id = i32::try_from(header.read_asn_integer().unwrap()).unwrap();
        header.read_asn_integer().unwrap();
        let flags = header.read_asn_octetstring().unwrap()[0];
        assert_eq!(header.read_asn_integer().unwrap(), 3);
        let mut usm = AsnReader::from_bytes(msg.read_asn_octetstring().unwrap());
        let usm = AsnReader::from_bytes(usm.read_raw(0x30).unwrap());
        (id, flags, usm, msg)
    }

    fn usm_oid(counter: u8) -> [u8; 10] {
        [43, 6, 1, 6, 3, 15, 1, 1, counter, 0]
    }

    #[derive(Clone, Copy)]
    enum WireSecurity {
        NoAuth,
        Sha1,
        Sha256,
        Aes,
        WrongPrivacy,
    }

    impl WireSecurity {
        fn hmac(self) -> Option<(hmac::Algorithm, &'static [u8], usize)> {
            match self {
                Self::NoAuth => None,
                Self::Sha256 => Some((hmac::HMAC_SHA256, &SHA256_KEY, 24)),
                _ => Some((hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &SHA1_KEY, 12)),
            }
        }

        fn privacy(self) -> bool {
            matches!(self, Self::Aes | Self::WrongPrivacy)
        }
    }

    fn v3_reply(id: i32, engine: &[u8], time: i32, user: &[u8], security: WireSecurity, pdu: Vec<u8>) -> Vec<u8> {
        let mut scoped = sequence(&[tlv(4, engine), tlv(4, b""), pdu]);
        let mut flags = u8::from(security.hmac().is_some());
        let salt = if security.privacy() {
            flags |= 2;
            let key = if matches!(security, WireSecurity::WrongPrivacy) {
                &[0; 16]
            } else {
                &SHA1_KEY[..16]
            };
            let key = cipher::UnboundCipherKey::new(&cipher::AES_128, key).unwrap();
            let mut iv = [0; 16];
            iv[3] = 1; // engine boots
            iv[4..8].copy_from_slice(&time.to_be_bytes());
            iv[8..].copy_from_slice(&SALT);
            let context = cipher::EncryptionContext::Iv128(FixedLength::from(iv));
            cipher::EncryptingKey::cfb128(key)
                .unwrap()
                .less_safe_encrypt(&mut scoped, context)
                .unwrap();
            scoped = tlv(4, &scoped);
            &SALT[..]
        } else {
            &[]
        };
        let header = sequence(&[number(id), number(4096), tlv(4, &[flags]), number(3)]);
        let assemble = |auth: &[u8]| {
            let usm = sequence(&[
                tlv(4, engine),
                number(1),
                number(time),
                tlv(4, user),
                tlv(4, auth),
                tlv(4, salt),
            ]);
            sequence(&[number(3), header.clone(), tlv(4, &usm), scoped.clone()])
        };
        if let Some((algorithm, key, len)) = security.hmac() {
            let mac = hmac::sign(&hmac::Key::new(algorithm, key), &assemble(&vec![0; len]));
            assemble(&mac.as_ref()[..len])
        } else {
            assemble(&[])
        }
    }

    async fn discovery(agent: &UdpSocket, engine: &[u8], counter: u8) -> SocketAddr {
        let (request, from) = receive(agent).await;
        let (id, flags, mut usm, mut scoped) = envelope(&request);
        assert_eq!(flags, 4);
        assert!(usm.read_asn_octetstring().unwrap().is_empty());
        let mut scoped = AsnReader::from_bytes(scoped.read_raw(0x30).unwrap());
        assert!(scoped.read_asn_octetstring().unwrap().is_empty());
        assert!(scoped.read_asn_octetstring().unwrap().is_empty());
        let mut pdu_reader = AsnReader::from_bytes(scoped.read_raw(0xa0).unwrap());
        let request_id = i32::try_from(pdu_reader.read_asn_integer().unwrap()).unwrap();
        pdu_reader.read_asn_integer().unwrap();
        pdu_reader.read_asn_integer().unwrap();
        assert!(pdu_reader.read_raw(0x30).unwrap().is_empty());
        let report = pdu(0xa8, request_id, 0, &usm_oid(counter), &tlv(0x41, &[1]));
        let response = v3_reply(id, engine, 100, b"", WireSecurity::NoAuth, report);
        agent.send_to(&response, from).await.unwrap();
        from
    }

    struct V3Request {
        id: i32,
        request_id: i32,
        boots: i32,
        time: i32,
    }

    fn get_ids(packet: &[u8], security: WireSecurity, oid: Option<&[u8]>, verify_digest: bool) -> V3Request {
        let (id, flags, mut usm, mut msg) = envelope(packet);
        assert_eq!(
            flags,
            4 | u8::from(security.hmac().is_some()) | (u8::from(security.privacy()) << 1)
        );
        assert!(usm.read_asn_octetstring().unwrap() == ENGINE);
        let boots = i32::try_from(usm.read_asn_integer().unwrap()).unwrap();
        let time = i32::try_from(usm.read_asn_integer().unwrap()).unwrap();
        assert!(usm.read_asn_octetstring().unwrap() == b"monitor");
        let auth = usm.read_asn_octetstring().unwrap();
        let salt = usm.read_asn_octetstring().unwrap();
        if let Some((algorithm, key, len)) = security.hmac().filter(|_| verify_digest) {
            let mut unsigned = packet.to_vec();
            let start = packet.windows(auth.len()).position(|slice| slice == auth).unwrap();
            unsigned[start..start + len].fill(0);
            let mac = hmac::sign(&hmac::Key::new(algorithm, key), &unsigned);
            assert!(auth == &mac.as_ref()[..len]);
        }
        let plaintext;
        let mut scoped = if security.privacy() {
            let mut encrypted = msg.read_asn_octetstring().unwrap().to_vec();
            let iv: [u8; 16] = [boots.to_be_bytes().as_slice(), &time.to_be_bytes(), salt]
                .concat()
                .try_into()
                .unwrap();
            let context = cipher::DecryptionContext::Iv128(FixedLength::from(iv));
            let key = cipher::UnboundCipherKey::new(&cipher::AES_128, &SHA1_KEY[..16]).unwrap();
            cipher::DecryptingKey::cfb128(key)
                .unwrap()
                .decrypt(&mut encrypted, context)
                .unwrap();
            plaintext = encrypted;
            AsnReader::from_bytes(&plaintext)
        } else {
            msg
        };
        let mut scoped = AsnReader::from_bytes(scoped.read_raw(0x30).unwrap());
        assert!(scoped.read_asn_octetstring().unwrap() == ENGINE);
        assert!(scoped.read_asn_octetstring().unwrap().is_empty());
        let mut pdu = AsnReader::from_bytes(scoped.read_raw(0xa0).unwrap());
        let request_id = i32::try_from(pdu.read_asn_integer().unwrap()).unwrap();
        assert_eq!(pdu.read_asn_integer().unwrap(), 0);
        assert_eq!(pdu.read_asn_integer().unwrap(), 0);
        let mut vars = AsnReader::from_bytes(pdu.read_raw(0x30).unwrap());
        if let Some(oid) = oid {
            let mut pair = AsnReader::from_bytes(vars.read_raw(0x30).unwrap());
            assert!(pair.read_asn_objectidentifier().unwrap().as_bytes() == oid);
            assert!(pair.read_asn_null().is_ok());
        }
        assert_eq!(vars.bytes_left(), 0);
        V3Request {
            id,
            request_id,
            boots,
            time,
        }
    }

    async fn synchronize(agent: &UdpSocket, peer: SocketAddr, security: WireSecurity, verify_digest: bool) -> i32 {
        let (sync, from) = receive(agent).await;
        assert_eq!(from, peer);
        let request = get_ids(&sync, security, None, verify_digest);
        assert_eq!((request.boots, request.time), (0, 0));
        let report = pdu(0xa8, request.request_id, 0, &usm_oid(2), &tlv(0x41, &[1]));
        let response = v3_reply(request.id, ENGINE, 500, b"monitor", security, report);
        agent.send_to(&response, peer).await.unwrap();
        request.id
    }

    async fn v3(
        request_security: WireSecurity,
        reply_security: WireSecurity,
        failure: Option<Failure>,
        wrong_passphrase: bool,
        report: Option<u8>,
    ) {
        let agent = bind().await;
        let mut spec = spec(agent.local_addr().unwrap().port(), SnmpVersion::V3);
        if request_security.hmac().is_some() {
            authenticated(&mut spec, request_security.privacy());
        }
        if wrong_passphrase {
            spec.auth_passphrase = Some(Secret::new("wrong-example-phrase"));
        }
        let context = ctx();
        let (result, ()) = tokio::join!(snmp::check(&spec, BUDGET, &context), async {
            let from = discovery(&agent, ENGINE, 4).await;
            let time = if request_security.hmac().is_some() {
                let auth = if request_security.privacy() {
                    WireSecurity::Sha1
                } else {
                    WireSecurity::Sha256
                };
                synchronize(&agent, from, auth, !wrong_passphrase).await;
                if wrong_passphrase {
                    return;
                }
                500
            } else {
                100
            };
            let (get, peer) = receive(&agent).await;
            assert_eq!(peer, from);
            let req = get_ids(&get, request_security, Some(OID_BYTES), true);
            let response = report.map_or_else(
                || pdu(0xa2, req.request_id, 0, OID_BYTES, &number(42)),
                |counter| pdu(0xa8, 0, 0, &usm_oid(counter), &tlv(0x41, &[1])),
            );
            let reply = v3_reply(req.id, ENGINE, time, b"monitor", reply_security, response);
            agent.send_to(&reply, peer).await.unwrap();
        });
        assert_result(result, failure);
        assert!(agent.try_recv_from(&mut [0; 32]).is_err());
    }

    #[tokio::test]
    async fn v3_accepts_authenticated_and_encrypted_vectors() {
        for security in [WireSecurity::NoAuth, WireSecurity::Sha256, WireSecurity::Aes] {
            v3(security, security, None, false, None).await;
        }
    }

    #[tokio::test]
    async fn v3_rejects_wrong_authentication_and_privacy() {
        let auth = Some(Failure::AuthenticationFailed);
        v3(WireSecurity::Sha256, WireSecurity::Sha256, auth, true, None).await;
        v3(WireSecurity::Aes, WireSecurity::WrongPrivacy, auth, false, None).await;
        for counter in [3, 5, 6] {
            v3(WireSecurity::Sha256, WireSecurity::NoAuth, auth, false, Some(counter)).await;
        }
    }

    #[tokio::test]
    async fn v3_rejects_security_downgrades_on_the_get_response() {
        let auth = Some(Failure::AuthenticationFailed);
        v3(WireSecurity::Sha256, WireSecurity::NoAuth, auth, false, None).await;
        v3(WireSecurity::Aes, WireSecurity::Sha1, auth, false, None).await;
    }

    #[tokio::test]
    async fn v3_rejects_incoherent_discovery() {
        for (engine, counter) in [(ENGINE, 3), (&b"bad"[..], 4)] {
            let agent = bind().await;
            let mut spec = spec(agent.local_addr().unwrap().port(), SnmpVersion::V3);
            authenticated(&mut spec, false);
            let context = ctx();
            let (result, _) = tokio::join!(snmp::check(&spec, BUDGET, &context), discovery(&agent, engine, counter));
            assert_result(result, Some(Failure::UnexpectedReply));
            assert!(agent.try_recv_from(&mut [0; 32]).is_err());
        }
    }

    #[tokio::test]
    async fn v3_discovery_timeout_stops_sending() {
        let agent = bind().await;
        let mut spec = spec(agent.local_addr().unwrap().port(), SnmpVersion::V3);
        authenticated(&mut spec, false);
        let budget = Duration::from_millis(180);
        let start = Instant::now();
        let context = ctx();
        let (result, _) = tokio::join!(snmp::check(&spec, budget, &context), receive(&agent));
        assert_result(result, Some(Failure::Timeout));
        assert!(start.elapsed() >= budget && start.elapsed() < budget + Duration::from_secs(1));
        assert!(timeout(Duration::from_millis(30), agent.recv_from(&mut [0; 32]))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn v3_synchronizes_with_an_empty_request_before_the_single_get() {
        for repeat in [false, true] {
            let agent = bind().await;
            let mut spec = spec(agent.local_addr().unwrap().port(), SnmpVersion::V3);
            authenticated(&mut spec, false);
            let context = ctx();
            let (result, ()) = tokio::join!(snmp::check(&spec, BUDGET, &context), async {
                let peer = discovery(&agent, ENGINE, 4).await;
                let sync_id = synchronize(&agent, peer, WireSecurity::Sha256, true).await;
                let (get, _) = receive(&agent).await;
                let req2 = get_ids(&get, WireSecurity::Sha256, Some(OID_BYTES), true);
                assert_ne!(sync_id, req2.id);
                assert_eq!(req2.boots, 1);
                assert!((500..510).contains(&req2.time));
                let pdu = if repeat {
                    pdu(0xa8, req2.request_id, 0, &usm_oid(2), &tlv(0x41, &[1]))
                } else {
                    pdu(0xa2, req2.request_id, 0, OID_BYTES, &number(42))
                };
                let reply = v3_reply(req2.id, ENGINE, 500, b"monitor", WireSecurity::Sha256, pdu);
                agent.send_to(&reply, peer).await.unwrap();
            });
            assert_result(result, repeat.then_some(Failure::AuthenticationFailed));
            assert!(agent.try_recv_from(&mut [0; 32]).is_err());
        }
    }

    fn net_snmp_spec(privacy: bool) -> SnmpSpec {
        let port = std::env::var("SNMP_FIXTURE_PORT").unwrap().parse().unwrap();
        let mut spec = spec(port, SnmpVersion::V3);
        spec.oid = "1.3.6.1.2.1.1.6.0".into();
        spec.condition = SnmpCondition::Equals(Scalar::Text("fixture-room".into()));
        spec.security = Some(if privacy {
            SnmpSecurity::AuthPriv
        } else {
            SnmpSecurity::AuthNoPriv
        });
        spec.security_name = Some(Secret::new(std::env::var("SNMP_FIXTURE_USER").unwrap()));
        spec.auth_protocol = Some(SnmpAuth::Sha256);
        spec.auth_passphrase = Some(Secret::new(std::env::var("SNMP_FIXTURE_AUTH").unwrap()));
        if privacy {
            spec.privacy_protocol = Some(SnmpPrivacy::Aes128Cfb);
            spec.privacy_passphrase = Some(Secret::new(std::env::var("SNMP_FIXTURE_PRIVACY").unwrap()));
        }
        spec
    }

    #[tokio::test]
    #[ignore = "requires the snmp CI fixture"]
    async fn net_snmp_auth_no_priv() {
        assert_result(snmp::check(&net_snmp_spec(false), BUDGET, &ctx()).await, None);
    }

    #[tokio::test]
    #[ignore = "requires the snmp CI fixture"]
    async fn net_snmp_auth_priv() {
        assert_result(snmp::check(&net_snmp_spec(true), BUDGET, &ctx()).await, None);
    }

    #[tokio::test]
    #[ignore = "requires the snmp CI fixture"]
    async fn net_snmp_wrong_passphrase() {
        let mut spec = net_snmp_spec(true);
        spec.auth_passphrase = Some(Secret::new(std::env::var("SNMP_FIXTURE_WRONG_AUTH").unwrap()));
        assert_result(
            snmp::check(&spec, BUDGET, &ctx()).await,
            Some(Failure::AuthenticationFailed),
        );
    }
}
