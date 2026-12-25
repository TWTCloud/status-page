//! One read-only SNMP GET over a connected UDP socket.

use super::{Failure, ProbeCtx, ProbeResult};
use crate::crypto::Secret;
use crate::monitor::{FieldError, SnmpSecurity, SnmpSpec, SnmpVersion};
use std::time::Duration;

const MAX_COMMUNITY_BYTES: usize = 4096;
const MAX_SECURITY_NAME_BYTES: usize = 32;
const MAX_OID_ARCS: usize = 128;

pub const fn available() -> bool {
    cfg!(feature = "probe-snmp")
}

pub fn validate(spec: &SnmpSpec) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut require = |valid: bool, field| {
        if !valid {
            errors.push(FieldError::invalid(field));
        }
    };
    let v3 = spec.version == SnmpVersion::V3;
    let auth = v3 && matches!(spec.security, Some(SnmpSecurity::AuthNoPriv | SnmpSecurity::AuthPriv));
    let privacy = v3 && spec.security == Some(SnmpSecurity::AuthPriv);
    require(oid_arcs(&spec.oid).is_some(), "oid");
    require(
        secret_matches(&spec.community, !v3, 1, MAX_COMMUNITY_BYTES),
        "community",
    );
    require(
        secret_matches(&spec.security_name, v3, 1, MAX_SECURITY_NAME_BYTES),
        "security_name",
    );
    require(spec.security.is_some() == v3, "security");
    require(spec.auth_protocol.is_some() == auth, "auth_protocol");
    require(spec.privacy_protocol.is_some() == privacy, "privacy_protocol");
    require(secret_matches(&spec.auth_passphrase, auth, 8, 4096), "auth_passphrase");
    require(
        secret_matches(&spec.privacy_passphrase, privacy, 8, 4096),
        "privacy_passphrase",
    );
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn secret_matches(secret: &Option<Secret>, required: bool, min_chars: usize, max_bytes: usize) -> bool {
    match secret {
        None => !required,
        Some(secret) => {
            let text = secret.expose();
            required && text.len() <= max_bytes && !text.contains('\0') && text.chars().count() >= min_chars
        }
    }
}

// Return the combined first subidentifier followed by the remaining arcs.
fn oid_arcs(oid: &str) -> Option<Vec<u64>> {
    if oid.len() > 512 {
        return None;
    }
    let mut arcs = oid.strip_prefix('.').unwrap_or(oid).split('.').map(|arc| {
        if arc.bytes().all(|byte| byte.is_ascii_digit()) {
            arc.parse::<u32>().ok().map(u64::from)
        } else {
            None
        }
    });
    let first = arcs.next()??;
    let second = arcs.next()??;
    if first > 2 || (first < 2 && second > 39) {
        return None;
    }
    let mut combined = vec![40 * first + second];
    for (index, arc) in arcs.enumerate() {
        if index >= MAX_OID_ARCS - 2 {
            return None;
        }
        combined.push(arc?);
    }
    Some(combined)
}

#[cfg(not(feature = "probe-snmp"))]
pub async fn check(_spec: &SnmpSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-snmp")]
pub use enabled::check;

#[cfg(feature = "probe-snmp")]
mod enabled {
    use super::{oid_arcs, validate, Duration, Failure, ProbeCtx, ProbeResult, SnmpSpec, SnmpVersion, MAX_OID_ARCS};
    use crate::crypto::Secret;
    use crate::monitor::{Scalar, SnmpAuth, SnmpCondition};
    use crate::probe::{Deadline, Verdict};
    use aws_lc_rs::{cipher, constant_time, digest, hmac, iv::FixedLength, rand};
    use serde_json::Number;
    use snmp2::{asn1::*, snmp::*, AsnReader, Oid, Value};
    use std::{
        cmp::Ordering,
        net::{Ipv4Addr, Ipv6Addr, SocketAddr},
        ops::Range,
    };
    use tokio::{net::UdpSocket, time::Instant};
    use zeroize::Zeroizing;

    const MAX_DATAGRAM: usize = 65_507;
    const AUTH: u8 = 1;
    const PRIVATE: u8 = 2;
    const REPORTABLE: u8 = 4;
    const USM_MODEL: u32 = 3;
    const V3: u32 = 3;
    const TIME_WINDOW: u32 = 150;
    const USM_NOT_IN_TIME_WINDOW: u8 = 2;
    const USM_UNKNOWN_ENGINE_ID: u8 = 4;

    pub async fn check(spec: &SnmpSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
        let deadline = Deadline::new(timeout);
        match deadline.run(probe(spec, deadline, ctx)).await {
            Ok(Ok(ping_ms)) => ProbeResult {
                verdict: Verdict::Up,
                msg: "ok".into(),
                ping_ms: Some(ping_ms),
                tls: None,
            },
            Ok(Err(failure)) | Err(failure) => failure.result(),
        }
    }

    async fn probe(spec: &SnmpSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<u32, Failure> {
        if validate(spec).is_err() || spec.port == 0 {
            return Err(Failure::InvalidConfiguration);
        }
        let arcs = oid_arcs(&spec.oid).ok_or(Failure::InvalidConfiguration)?;
        let oid = Oid::from_relative(&arcs).map_err(|_| Failure::InvalidConfiguration)?;
        let addresses = ctx.resolve(deadline, &spec.host, spec.port).await?;
        let address = addresses.first().ok_or(Failure::ResolutionFailed)?;
        let bind: SocketAddr = if address.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = UdpSocket::bind(bind).await.map_err(|error| Failure::from_io(&error))?;
        socket
            .connect(address)
            .await
            .map_err(|error| Failure::from_io(&error))?;
        let mut random = [0; 4];
        rand::fill(&mut random).map_err(|_| Failure::ConnectionFailed)?;
        let id = (i32::from_be_bytes(random) & 0x7fff_fffc) | 1;
        let mut transport = Transport {
            socket,
            deadline,
            buffer: vec![0; MAX_DATAGRAM + 1],
        };
        match spec.version {
            SnmpVersion::V3 => v3_get(&mut transport, spec, id, oid.as_bytes()).await?,
            SnmpVersion::V1 | SnmpVersion::V2c => {
                let version = u32::from(spec.version == SnmpVersion::V2c);
                let community = secret_bytes(&spec.community);
                let packet = sequence(&[
                    integer(version),
                    tlv(TYPE_OCTETSTRING, community),
                    get_pdu(id, Some(oid.as_bytes())),
                ]);
                transport
                    .exchange(&packet, |data| {
                        let mut message = message(data, version)?;
                        if message.read_asn_octetstring()? != community {
                            return Err(Failure::AuthenticationFailed);
                        }
                        let pdu = IncomingPdu::parse(&mut message)?;
                        pdu.check_response(id, oid.as_bytes(), &spec.condition)
                    })
                    .await?;
            }
        }
        Ok(deadline.elapsed_ms())
    }

    // snmp2's session hides v3 message flags and consumes only one datagram per request.
    // Own the socket and use its BER codec so stale replies can be skipped without resending.
    struct Transport {
        socket: UdpSocket,
        deadline: Deadline,
        buffer: Vec<u8>,
    }

    impl Transport {
        async fn exchange<T>(
            &mut self,
            packet: &[u8],
            mut reply: impl FnMut(&[u8]) -> Result<Option<T>, Failure>,
        ) -> Result<T, Failure> {
            self.deadline
                .run(self.socket.send(packet))
                .await?
                .map_err(|error| Failure::from_io(&error))?;
            loop {
                let size = self
                    .deadline
                    .run(self.socket.recv(&mut self.buffer))
                    .await?
                    .map_err(|error| Failure::from_io(&error))?;
                if size > MAX_DATAGRAM {
                    return Err(Failure::UnexpectedReply);
                }
                if let Some(result) = reply(&self.buffer[..size])? {
                    return Ok(result);
                }
            }
        }
    }

    fn secret_bytes(secret: &Option<Secret>) -> &[u8] {
        secret.as_ref().map_or(&[], |secret| secret.expose().as_bytes())
    }

    // GETs carry only bounded local fields, so their BER lengths fit in two octets.
    fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(value.len() + 4);
        bytes.push(tag);
        match value.len() {
            len @ 0..=127 => bytes.push(len as u8),
            len @ 128..=255 => bytes.extend([0x81, len as u8]),
            len => {
                bytes.push(0x82);
                bytes.extend((len as u16).to_be_bytes());
            }
        }
        bytes.extend(value);
        bytes
    }

    fn sequence(fields: &[Vec<u8>]) -> Vec<u8> {
        tlv(TYPE_SEQUENCE, &fields.concat())
    }

    fn integer(value: u32) -> Vec<u8> {
        let bytes = u64::from(value).to_be_bytes();
        let first = bytes.windows(2).position(|pair| pair[0] != 0 || pair[1] & 0x80 != 0);
        tlv(TYPE_INTEGER, &bytes[first.unwrap_or(bytes.len() - 1)..])
    }

    fn get_pdu(id: i32, oid: Option<&[u8]>) -> Vec<u8> {
        let bindings = oid.map_or_else(
            || sequence(&[]),
            |oid| sequence(&[sequence(&[tlv(TYPE_OBJECTIDENTIFIER, oid), tlv(TYPE_NULL, &[])])]),
        );
        tlv(
            MSG_GET,
            &[integer(id as u32), integer(0), integer(0), bindings].concat(),
        )
    }

    impl From<snmp2::Error> for Failure {
        fn from(error: snmp2::Error) -> Self {
            match error {
                snmp2::Error::AuthFailure(_) | snmp2::Error::Crypto(_) => Self::AuthenticationFailed,
                _ => Self::UnexpectedReply,
            }
        }
    }

    fn read_sequence<'a>(reader: &mut AsnReader<'a>) -> Result<AsnReader<'a>, Failure> {
        Ok(AsnReader::from_bytes(reader.read_raw(TYPE_SEQUENCE)?))
    }

    fn require_empty(reader: &AsnReader<'_>) -> Result<(), Failure> {
        if reader.bytes_left() == 0 {
            Ok(())
        } else {
            Err(Failure::UnexpectedReply)
        }
    }

    fn message(packet: &[u8], version: u32) -> Result<AsnReader<'_>, Failure> {
        let mut root = AsnReader::from_bytes(packet);
        let mut message = read_sequence(&mut root)?;
        require_empty(&root)?;
        if message.read_asn_integer()? != i64::from(version) {
            return Err(Failure::UnexpectedReply);
        }
        Ok(message)
    }

    fn read_i32(reader: &mut AsnReader<'_>) -> Result<i32, Failure> {
        i32::try_from(reader.read_asn_integer()?).map_err(|_| Failure::UnexpectedReply)
    }

    struct IncomingPdu<'a> {
        tag: u8,
        id: i32,
        error: bool,
        bindings: AsnReader<'a>,
    }

    impl<'a> IncomingPdu<'a> {
        fn parse(parent: &mut AsnReader<'a>) -> Result<Self, Failure> {
            let tag = parent.peek_byte()?;
            if !matches!(tag, MSG_RESPONSE | MSG_REPORT) {
                return Err(Failure::UnexpectedReply);
            }
            let mut reader = AsnReader::from_bytes(parent.read_raw(tag)?);
            require_empty(parent)?;
            let id = read_i32(&mut reader)?;
            let status = read_i32(&mut reader)?;
            let index = read_i32(&mut reader)?;
            if status < 0 || index < 0 || (status == 0 && index != 0) {
                return Err(Failure::UnexpectedReply);
            }
            let bindings = read_sequence(&mut reader)?;
            require_empty(&reader)?;
            Ok(Self {
                tag,
                id,
                error: status != 0,
                bindings,
            })
        }

        fn binding(mut self) -> Result<Option<(Oid<'a>, AsnReader<'a>)>, Failure> {
            if self.bindings.bytes_left() == 0 {
                return Ok(None);
            }
            let mut pair = read_sequence(&mut self.bindings)?;
            require_empty(&self.bindings)?;
            let oid = pair.read_asn_objectidentifier()?;
            let bytes = oid.as_bytes();
            // A canonical, bounded base-128 encoding makes the wire OID comparison exact.
            if bytes.is_empty() || bytes.last().is_some_and(|byte| byte & 0x80 != 0) {
                return Err(Failure::UnexpectedReply);
            }
            for (index, component) in bytes.split_inclusive(|byte| byte & 0x80 == 0).enumerate() {
                if index >= MAX_OID_ARCS - 1 || component.len() > 5 || component.first() == Some(&0x80) {
                    return Err(Failure::UnexpectedReply);
                }
                let value = component
                    .iter()
                    .fold(0u64, |value, byte| (value << 7) | u64::from(byte & 0x7f));
                if value > u64::from(u32::MAX) + if index == 0 { 80 } else { 0 } {
                    return Err(Failure::UnexpectedReply);
                }
            }
            Ok(Some((oid, pair)))
        }

        fn check_response(self, id: i32, oid: &[u8], condition: &SnmpCondition) -> Result<Option<()>, Failure> {
            if self.id != id {
                return Ok(None);
            }
            if self.tag != MSG_RESPONSE {
                return Err(Failure::UnexpectedReply);
            }
            let error = self.error;
            let Some((name, mut value)) = self.binding()? else {
                return Err(Failure::ConditionMismatch);
            };
            if name.as_bytes() != oid {
                return Ok(None);
            }
            if error || !matches_condition(read_value(&mut value)?, condition) {
                return Err(Failure::ConditionMismatch);
            }
            Ok(Some(()))
        }

        fn usm_report(self) -> Result<u8, Failure> {
            if self.tag != MSG_REPORT || self.error {
                return Err(Failure::UnexpectedReply);
            }
            let Some((oid, mut value)) = self.binding()? else {
                return Err(Failure::UnexpectedReply);
            };
            let [43, 6, 1, 6, 3, 15, 1, 1, counter @ 1..=6, 0] = oid.as_bytes() else {
                return Err(Failure::UnexpectedReply);
            };
            if !matches!(read_value(&mut value)?, Value::Counter32(_)) {
                return Err(Failure::UnexpectedReply);
            }
            Ok(*counter)
        }
    }

    fn read_value<'a>(reader: &mut AsnReader<'a>) -> Result<Value<'a>, Failure> {
        let tag = reader.peek_byte()?;
        let value = match tag {
            TYPE_BOOLEAN => match reader.read_raw(tag)? {
                [byte] => Value::Boolean(*byte != 0),
                _ => return Err(Failure::UnexpectedReply),
            },
            TYPE_INTEGER => Value::Integer(reader.read_asn_integer()?),
            TYPE_OCTETSTRING => Value::OctetString(reader.read_asn_octetstring()?),
            TYPE_COUNTER32 | TYPE_GAUGE32 | TYPE_TIMETICKS => {
                let n = u32::try_from(reader.read_i64_type(tag)?).map_err(|_| Failure::UnexpectedReply)?;
                match tag {
                    TYPE_COUNTER32 => Value::Counter32(n),
                    TYPE_GAUGE32 => Value::Unsigned32(n),
                    _ => Value::Timeticks(n),
                }
            }
            TYPE_COUNTER64 => {
                let first = reader.clone().read_raw(tag)?.first().copied();
                if first.is_none_or(|byte| byte & 0x80 != 0) {
                    return Err(Failure::UnexpectedReply);
                }
                Value::Counter64(reader.read_snmp_counter64()?)
            }
            TYPE_NULL => {
                reader.read_asn_null()?;
                Value::Null
            }
            TYPE_OBJECTIDENTIFIER => Value::ObjectIdentifier(reader.read_asn_objectidentifier()?),
            TYPE_IPADDRESS => Value::IpAddress(reader.read_snmp_ipaddress()?),
            TYPE_OPAQUE => Value::Opaque(reader.read_snmp_opaque()?),
            0x80..=0x82 if reader.read_raw(tag)?.is_empty() => Value::Null,
            _ => return Err(Failure::UnexpectedReply),
        };
        require_empty(reader)?;
        Ok(value)
    }

    fn matches_condition(value: Value<'_>, condition: &SnmpCondition) -> bool {
        let number = match value {
            Value::Integer(n) => i128::from(n),
            Value::Counter32(n) | Value::Unsigned32(n) | Value::Timeticks(n) => i128::from(n),
            Value::Counter64(n) => i128::from(n),
            Value::OctetString(bytes) => {
                return std::str::from_utf8(bytes).is_ok_and(|text| match condition {
                    SnmpCondition::Equals(Scalar::Text(expected)) => text == expected,
                    SnmpCondition::Contains(expected) => text.contains(expected),
                    _ => false,
                });
            }
            Value::Boolean(value) => {
                return matches!(condition, SnmpCondition::Equals(Scalar::Boolean(expected)) if value == *expected)
            }
            _ => return false,
        };
        match condition {
            SnmpCondition::Equals(Scalar::Number(n)) => compare_number(number, n) == Ordering::Equal,
            SnmpCondition::Lt(n) => compare_number(number, n).is_lt(),
            SnmpCondition::Le(n) => compare_number(number, n).is_le(),
            SnmpCondition::Gt(n) => compare_number(number, n).is_gt(),
            SnmpCondition::Ge(n) => compare_number(number, n).is_ge(),
            _ => false,
        }
    }

    fn compare_number(number: i128, operand: &Number) -> Ordering {
        if let Some(integer) = operand
            .as_i64()
            .map(i128::from)
            .or_else(|| operand.as_u64().map(i128::from))
        {
            return number.cmp(&integer);
        }
        // Round the JSON operand down before comparing, preserving all bits of Counter64.
        let float = operand.as_f64().unwrap_or_default();
        let floor = float.floor();
        number.cmp(&(floor as i128)).then_with(|| {
            if float == floor {
                Ordering::Equal
            } else {
                Ordering::Less
            }
        })
    }

    struct EngineClock {
        boots: u32,
        time: u32,
        observed: Instant,
    }

    impl EngineClock {
        fn current_time(&self) -> u32 {
            self.time
                .saturating_add(u32::try_from(self.observed.elapsed().as_secs()).unwrap_or(u32::MAX))
                .min(i32::MAX as u32)
        }
    }

    struct Engine {
        id: Vec<u8>,
        clock: EngineClock,
    }

    struct UsmKeys {
        auth: hmac::Key,
        tag_len: usize,
        privacy: Option<(cipher::EncryptingKey, cipher::DecryptingKey)>,
    }

    fn localize(algorithm: &'static digest::Algorithm, passphrase: &[u8], engine_id: &[u8]) -> Zeroizing<Vec<u8>> {
        // RFC 3414 Appendix A and RFC 7860 Appendix A. Hash exactly 1 MiB of repeated input.
        let mut context = digest::Context::new(algorithm);
        let mut repeated = passphrase.iter().copied().cycle();
        let mut chunk = Zeroizing::new([0; 4096]);
        for _ in 0..256 {
            for (out, byte) in chunk.iter_mut().zip(&mut repeated) {
                *out = byte;
            }
            context.update(chunk.as_ref());
        }
        let key = Zeroizing::new(context.finish().as_ref().to_vec());
        let mut context = digest::Context::new(algorithm);
        context.update(&key);
        context.update(engine_id);
        context.update(&key);
        Zeroizing::new(context.finish().as_ref().to_vec())
    }

    impl UsmKeys {
        fn new(spec: &SnmpSpec, engine_id: &[u8]) -> Result<Option<Self>, Failure> {
            let Some(auth) = spec.auth_protocol else {
                return Ok(None);
            };
            let (digest, algorithm, tag_len) = match auth {
                SnmpAuth::Sha256 => (&digest::SHA256, hmac::HMAC_SHA256, 24),
                SnmpAuth::Sha1 => (
                    &digest::SHA1_FOR_LEGACY_USE_ONLY,
                    hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                    12,
                ),
            };
            let key = localize(digest, secret_bytes(&spec.auth_passphrase), engine_id);
            let auth = hmac::Key::new(algorithm, &key);
            let privacy = if spec.privacy_protocol.is_some() {
                let key = localize(digest, secret_bytes(&spec.privacy_passphrase), engine_id);
                let unbound = || cipher::UnboundCipherKey::new(&cipher::AES_128, &key[..16]);
                let encrypt = unbound()
                    .and_then(cipher::EncryptingKey::cfb128)
                    .map_err(|_| Failure::AuthenticationFailed)?;
                let decrypt = unbound()
                    .and_then(cipher::DecryptingKey::cfb128)
                    .map_err(|_| Failure::AuthenticationFailed)?;
                Some((encrypt, decrypt))
            } else {
                None
            };
            Ok(Some(Self { auth, tag_len, privacy }))
        }

        fn tag(&self, packet: &[u8], field: Range<usize>) -> hmac::Tag {
            let mut context = hmac::Context::with_key(&self.auth);
            context.update(&packet[..field.start]);
            context.update(&[0; 24][..self.tag_len]);
            context.update(&packet[field.end..]);
            context.sign()
        }
    }

    fn iv(boots: u32, time: u32, salt: &[u8; 8]) -> FixedLength<16> {
        let mut iv = [0; 16];
        iv[..4].copy_from_slice(&boots.to_be_bytes());
        iv[4..8].copy_from_slice(&time.to_be_bytes());
        iv[8..].copy_from_slice(salt);
        FixedLength::from(iv)
    }

    struct V3Frame<'a> {
        id: i32,
        flags: u8,
        engine_id: &'a [u8],
        boots: u32,
        time: u32,
        user: &'a [u8],
        tag: &'a [u8],
        salt: &'a [u8],
        scoped: &'a [u8],
    }

    impl<'a> V3Frame<'a> {
        fn parse(packet: &'a [u8]) -> Result<Self, Failure> {
            let mut message = message(packet, V3)?;
            let mut header = read_sequence(&mut message)?;
            let id = read_i32(&mut header)?;
            let max_size = read_i32(&mut header)?;
            let &[flags] = header.read_asn_octetstring()? else {
                return Err(Failure::UnexpectedReply);
            };
            if id < 0 || max_size < 484 || flags & !(AUTH | PRIVATE | REPORTABLE) != 0 {
                return Err(Failure::UnexpectedReply);
            }
            if header.read_asn_integer()? != i64::from(USM_MODEL) {
                return Err(Failure::AuthenticationFailed);
            }
            require_empty(&header)?;
            let mut security = AsnReader::from_bytes(message.read_asn_octetstring()?);
            let mut usm = read_sequence(&mut security)?;
            require_empty(&security)?;
            let engine_id = usm.read_asn_octetstring()?;
            let boots = u32::try_from(read_i32(&mut usm)?).map_err(|_| Failure::UnexpectedReply)?;
            let time = u32::try_from(read_i32(&mut usm)?).map_err(|_| Failure::UnexpectedReply)?;
            let user = usm.read_asn_octetstring()?;
            let tag = usm.read_asn_octetstring()?;
            let salt = usm.read_asn_octetstring()?;
            require_empty(&usm)?;
            let scoped = &packet[packet.len() - message.bytes_left()..];
            Ok(Self {
                id,
                flags,
                engine_id,
                boots,
                time,
                user,
                tag,
                salt,
                scoped,
            })
        }

        fn auth_range(&self, packet: &[u8]) -> Range<usize> {
            // `tag` is borrowed from within `packet` by `parse`.
            let offset = self.tag.as_ptr() as usize - packet.as_ptr() as usize;
            offset..offset + self.tag.len()
        }

        fn clock(&self) -> EngineClock {
            EngineClock {
                boots: self.boots,
                time: self.time,
                observed: Instant::now(),
            }
        }

        fn scoped_pdu<'b>(&self, scoped: &'b [u8]) -> Result<IncomingPdu<'b>, Failure> {
            let mut data = AsnReader::from_bytes(scoped);
            let mut inner = read_sequence(&mut data)?;
            require_empty(&data)?;
            let context_engine = inner.read_asn_octetstring()?;
            let context_name = inner.read_asn_octetstring()?;
            let pdu = IncomingPdu::parse(&mut inner)?;
            if !context_name.is_empty()
                || (context_engine != self.engine_id && !(pdu.tag == MSG_REPORT && context_engine.is_empty()))
            {
                return Err(Failure::UnexpectedReply);
            }
            Ok(pdu)
        }
    }

    struct V3Target<'a> {
        engine: &'a Engine,
        user: &'a [u8],
        keys: Option<&'a UsmKeys>,
    }

    fn v3_request(id: i32, oid: Option<&[u8]>, target: Option<&V3Target<'_>>) -> Result<Vec<u8>, Failure> {
        let (engine, boots, time, user, keys) = target.map_or((&[][..], 0, 0, &[][..], None), |target| {
            (
                target.engine.id.as_slice(),
                target.engine.clock.boots,
                target.engine.clock.current_time(),
                target.user,
                target.keys,
            )
        });
        // RFC 3414 §4 authenticates the clock with an empty request and zero counters.
        let (boots, time) = if oid.is_some() { (boots, time) } else { (0, 0) };
        let privacy = keys.and_then(|keys| keys.privacy.as_ref()).filter(|_| oid.is_some());
        let mut scoped = sequence(&[
            tlv(TYPE_OCTETSTRING, engine),
            tlv(TYPE_OCTETSTRING, &[]),
            get_pdu(id, oid),
        ]);
        let mut salt = [0; 8];
        let mut flags = REPORTABLE;
        let salt = if let Some((key, _)) = privacy {
            flags |= PRIVATE;
            rand::fill(&mut salt).map_err(|_| Failure::ConnectionFailed)?;
            key.less_safe_encrypt(&mut scoped, cipher::EncryptionContext::Iv128(iv(boots, time, &salt)))
                .map_err(|_| Failure::AuthenticationFailed)?;
            scoped = tlv(TYPE_OCTETSTRING, &scoped);
            &salt[..]
        } else {
            &[]
        };
        let tag_len = keys.map_or(0, |keys| keys.tag_len);
        if keys.is_some() {
            flags |= AUTH;
        }
        let usm = sequence(&[
            tlv(TYPE_OCTETSTRING, engine),
            integer(boots),
            integer(time),
            tlv(TYPE_OCTETSTRING, user),
            tlv(TYPE_OCTETSTRING, &[0; 24][..tag_len]),
            tlv(TYPE_OCTETSTRING, salt),
        ]);
        let header = sequence(&[
            integer(id as u32),
            integer(MAX_DATAGRAM as u32),
            tlv(TYPE_OCTETSTRING, &[flags]),
            integer(USM_MODEL),
        ]);
        let mut packet = sequence(&[integer(V3), header, tlv(TYPE_OCTETSTRING, &usm), scoped]);
        if let Some(keys) = keys {
            let field = V3Frame::parse(&packet)?.auth_range(&packet);
            let mac = keys.tag(&packet, field.clone());
            packet[field].copy_from_slice(&mac.as_ref()[..tag_len]);
        }
        Ok(packet)
    }

    fn discovery_reply(data: &[u8], id: i32) -> Result<Option<Engine>, Failure> {
        let frame = V3Frame::parse(data)?;
        if frame.id != id {
            return Ok(None);
        }
        if frame.flags != 0
            || !frame.tag.is_empty()
            || !frame.salt.is_empty()
            || !frame.user.is_empty()
            || !(5..=32).contains(&frame.engine_id.len())
            || frame.engine_id.iter().all(|byte| *byte == 0)
        {
            return Err(Failure::UnexpectedReply);
        }
        let reply = frame.scoped_pdu(frame.scoped)?;
        if reply.id != id && reply.id != 0 {
            return Ok(None);
        }
        if reply.usm_report()? != USM_UNKNOWN_ENGINE_ID {
            return Err(Failure::UnexpectedReply);
        }
        Ok(Some(Engine {
            id: frame.engine_id.to_vec(),
            clock: frame.clock(),
        }))
    }

    async fn v3_get(transport: &mut Transport, spec: &SnmpSpec, mut id: i32, oid: &[u8]) -> Result<(), Failure> {
        let discovery = v3_request(id, None, None)?;
        let mut engine = transport.exchange(&discovery, |data| discovery_reply(data, id)).await?;
        let user = secret_bytes(&spec.security_name);
        let keys = UsmKeys::new(spec, &engine.id)?;
        if let Some(keys) = keys.as_ref() {
            id += 1;
            let target = V3Target {
                engine: &engine,
                user,
                keys: Some(keys),
            };
            let request = v3_request(id, None, Some(&target))?;
            engine.clock = transport
                .exchange(&request, |data| sync_reply(data, &target, id))
                .await?;
        }
        id += 1;
        let target = V3Target {
            engine: &engine,
            user,
            keys: keys.as_ref(),
        };
        let request = v3_request(id, Some(oid), Some(&target))?;
        transport
            .exchange(&request, |data| v3_reply(data, &target, id, oid, &spec.condition))
            .await
    }

    fn checked_frame<'a>(data: &'a [u8], target: &V3Target<'_>, id: i32) -> Result<Option<V3Frame<'a>>, Failure> {
        let frame = V3Frame::parse(data)?;
        if frame.id != id {
            return Ok(None);
        }
        if frame.flags & REPORTABLE != 0 {
            return Err(Failure::UnexpectedReply);
        }
        if frame.engine_id != target.engine.id {
            return Err(Failure::AuthenticationFailed);
        }
        if frame.flags & AUTH != 0 {
            let keys = target.keys.ok_or(Failure::AuthenticationFailed)?;
            if frame.user != target.user || frame.tag.len() != keys.tag_len {
                return Err(Failure::AuthenticationFailed);
            }
            let tag = keys.tag(data, frame.auth_range(data));
            constant_time::verify_slices_are_equal(&tag.as_ref()[..keys.tag_len], frame.tag)
                .map_err(|_| Failure::AuthenticationFailed)?;
        } else if !frame.tag.is_empty() || frame.flags & PRIVATE != 0 {
            return Err(Failure::AuthenticationFailed);
        }

        Ok(Some(frame))
    }

    fn sync_reply(data: &[u8], target: &V3Target<'_>, id: i32) -> Result<Option<EngineClock>, Failure> {
        let Some(frame) = checked_frame(data, target, id)? else {
            return Ok(None);
        };
        if frame.flags != AUTH || !frame.salt.is_empty() || frame.boots == i32::MAX as u32 {
            return Err(Failure::AuthenticationFailed);
        }
        let pdu = frame.scoped_pdu(frame.scoped)?;
        if pdu.id != id && !(pdu.tag == MSG_REPORT && pdu.id == 0) {
            return Ok(None);
        }
        if pdu.tag == MSG_REPORT {
            if pdu.usm_report()? != USM_NOT_IN_TIME_WINDOW {
                return Err(Failure::AuthenticationFailed);
            }
        } else if pdu.binding()?.is_some() {
            return Err(Failure::UnexpectedReply);
        }
        Ok(Some(frame.clock()))
    }

    fn v3_reply(
        data: &[u8],
        target: &V3Target<'_>,
        id: i32,
        oid: &[u8],
        condition: &SnmpCondition,
    ) -> Result<Option<()>, Failure> {
        let Some(frame) = checked_frame(data, target, id)? else {
            return Ok(None);
        };
        let mut plaintext;
        let pdu = if frame.flags & PRIVATE != 0 {
            let (_, key) = target
                .keys
                .and_then(|keys| keys.privacy.as_ref())
                .ok_or(Failure::AuthenticationFailed)?;
            let mut scoped = AsnReader::from_bytes(frame.scoped);
            plaintext = Zeroizing::new(scoped.read_asn_octetstring()?.to_vec());
            require_empty(&scoped)?;
            let salt = frame.salt.try_into().map_err(|_| Failure::AuthenticationFailed)?;
            let context = cipher::DecryptionContext::Iv128(iv(frame.boots, frame.time, salt));
            let scoped = key
                .decrypt(&mut plaintext, context)
                .map_err(|_| Failure::AuthenticationFailed)?;
            frame.scoped_pdu(scoped).map_err(|_| Failure::AuthenticationFailed)?
        } else {
            if !frame.salt.is_empty() {
                return Err(Failure::UnexpectedReply);
            }
            frame.scoped_pdu(frame.scoped)?
        };

        if pdu.tag == MSG_REPORT {
            // A Report can have request-id zero when the peer could not read the request PDU.
            if pdu.id != id && pdu.id != 0 {
                return Ok(None);
            }
            pdu.usm_report()?;
            return Err(Failure::AuthenticationFailed);
        }
        if pdu.id != id {
            return Ok(None);
        }
        let level = target
            .keys
            .map_or(0, |keys| AUTH | (u8::from(keys.privacy.is_some()) * PRIVATE));
        if frame.flags != level || frame.user != target.user {
            return Err(Failure::AuthenticationFailed);
        }
        let clock = &target.engine.clock;
        if level & AUTH != 0
            && (frame.boots == i32::MAX as u32
                || frame.boots < clock.boots
                || (frame.boots == clock.boots && frame.time.saturating_add(TIME_WINDOW) < clock.current_time()))
        {
            return Err(Failure::AuthenticationFailed);
        }
        pdu.check_response(id, oid, condition)
    }
}
