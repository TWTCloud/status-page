use super::{Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::PingSpec;
use pnet_packet::{icmp::IcmpTypes, icmpv6::Icmpv6Types};
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr};
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Once,
};
use std::time::Duration;
use surge_ping::{Client, Config, IcmpPacket, PingIdentifier, PingSequence, SurgeError, ICMP};
use tokio::net::lookup_host;
use tokio::time::{timeout_at, Instant};
use url::Host;

const NOT_PERMITTED: &str = "ICMP not permitted on this host";
static WARN_ON_DENIAL: Once = Once::new();
static NEXT_IDENTIFIER: AtomicU16 = AtomicU16::new(1);

/// Call once at startup after initializing tracing to diagnose ICMP permissions.
pub fn warn_if_icmp_not_permitted() {
    if [ICMP::V4, ICMP::V6]
        .into_iter()
        .any(|kind| datagram_socket(kind).is_err_and(|error| error.kind() == ErrorKind::PermissionDenied))
    {
        warn_not_permitted();
    }
}

/// Send ICMP echo requests within the probe deadline and average the replies.
pub async fn ping(spec: &PingSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    match echo(spec, timeout, ctx).await {
        Ok((replies, ping_ms)) => ProbeResult {
            verdict: Verdict::Up,
            msg: format!("{replies} of {} ICMP replies", spec.packet_count),
            ping_ms: Some(ping_ms),
            tls: None,
        },
        Err(msg) => ProbeResult {
            verdict: Verdict::Down,
            msg: msg.into(),
            ping_ms: None,
            tls: None,
        },
    }
}

async fn echo(spec: &PingSpec, timeout: Duration, ctx: &ProbeCtx) -> Result<(u32, u32), &'static str> {
    if spec.packet_count == 0 {
        return Err("no ICMP packets requested");
    }
    let deadline = Instant::now() + timeout;
    let addresses = timeout_at(deadline, resolve(&spec.host))
        .await
        .map_err(|_| "timeout")??;
    let target = ctx.allowed(addresses).map_err(Failure::message)?[0];
    let kind = if target.is_ipv4() { ICMP::V4 } else { ICMP::V6 };
    let client = datagram_client(kind)?;
    let identifier = PingIdentifier(NEXT_IDENTIFIER.fetch_add(1, Ordering::Relaxed));
    let mut pinger = client.pinger(target.ip(), identifier).await;
    pinger.timeout(timeout);
    if let SocketAddr::V6(address) = target {
        pinger.scope_id(address.scope_id());
    }

    let mut replies = 0;
    let mut total = Duration::ZERO;
    let mut error = "timeout";
    for sequence in 0..spec.packet_count {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        // Share the remaining time among the outstanding packets so one loss cannot use the entire budget.
        let attempt_deadline = now + (deadline - now) / u32::from(spec.packet_count - sequence);
        let request = pinger.ping(PingSequence(u16::from(sequence)), &[0; 32]);
        match timeout_at(attempt_deadline, request).await {
            Ok(Ok((packet, rtt))) if is_echo_reply(&packet) => {
                replies += 1;
                total += rtt;
            }
            Ok(Err(SurgeError::Timeout { .. })) | Err(_) => {}
            Ok(Err(SurgeError::IOError(err))) if err.kind() == ErrorKind::PermissionDenied => {
                error = socket_error(err);
                break;
            }
            _ => error = "ICMP error",
        }
    }
    if replies == 0 {
        return Err(error);
    }
    let ping_ms = u32::try_from((total / replies).as_millis()).unwrap_or(u32::MAX);
    Ok((replies, ping_ms))
}

/// Never empty when it succeeds.
async fn resolve(host: &str) -> Result<Vec<SocketAddr>, &'static str> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, 0)]);
    }
    match Host::parse(host).map_err(|_| "invalid host")? {
        Host::Ipv4(ip) => Ok(vec![SocketAddr::new(ip.into(), 0)]),
        Host::Ipv6(ip) => Ok(vec![SocketAddr::new(ip.into(), 0)]),
        Host::Domain(name) => {
            let addresses: Vec<_> = lookup_host((name.as_str(), 0))
                .await
                .map_err(|_| "host not found")?
                .collect();
            if addresses.is_empty() {
                Err("host not found")
            } else {
                Ok(addresses)
            }
        }
    }
}

fn datagram_socket(kind: ICMP) -> io::Result<Socket> {
    let (domain, protocol) = match kind {
        ICMP::V4 => (Domain::IPV4, Protocol::ICMPV4),
        ICMP::V6 => (Domain::IPV6, Protocol::ICMPV6),
    };
    Socket::new(domain, Type::DGRAM, Some(protocol))
}

fn datagram_client(kind: ICMP) -> Result<Client, &'static str> {
    // surge-ping tries a raw socket if opening the datagram socket fails.
    // Check datagram access first and reject any fallback if access changed in between.
    datagram_socket(kind).map_err(socket_error)?;
    let config = Config::builder().kind(kind).sock_type_hint(Type::DGRAM).build();
    let client = Client::new(&config).map_err(socket_error)?;
    if client.get_socket().get_type() != Type::DGRAM {
        warn_not_permitted();
        return Err(NOT_PERMITTED);
    }
    Ok(client)
}

fn is_echo_reply(packet: &IcmpPacket) -> bool {
    match packet {
        IcmpPacket::V4(packet) => packet.get_icmp_type() == IcmpTypes::EchoReply && packet.get_icmp_code().0 == 0,
        IcmpPacket::V6(packet) => packet.get_icmpv6_type() == Icmpv6Types::EchoReply && packet.get_icmpv6_code().0 == 0,
    }
}

fn socket_error(error: io::Error) -> &'static str {
    if error.kind() == ErrorKind::PermissionDenied {
        warn_not_permitted();
        NOT_PERMITTED
    } else {
        "ICMP socket error"
    }
}

fn warn_not_permitted() {
    WARN_ON_DENIAL.call_once(|| tracing::warn!("{NOT_PERMITTED}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use surge_ping::Icmpv6Packet;

    #[tokio::test]
    async fn loopback_is_up_or_not_permitted() {
        check_loopback(Ipv4Addr::LOCALHOST.to_string()).await;
    }

    #[tokio::test]
    async fn ipv6_loopback_is_up_or_not_permitted() {
        check_loopback(Ipv6Addr::LOCALHOST.to_string()).await;
    }

    async fn check_loopback(host: String) {
        let spec = PingSpec { host, packet_count: 3 };
        let ctx = ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap();
        let result = ping(&spec, Duration::from_secs(2), &ctx).await;
        match result.verdict {
            Verdict::Up => {
                assert!(result.ping_ms.is_some());
                assert!(result.msg.ends_with(" of 3 ICMP replies"));
            }
            Verdict::Down => {
                assert_eq!(result.msg, NOT_PERMITTED);
                assert!(result.ping_ms.is_none());
            }
        }
        assert!(result.tls.is_none());
    }

    #[test]
    fn permission_errors_report_the_host_limit() {
        for errno in [libc::EPERM, libc::EACCES] {
            assert_eq!(socket_error(io::Error::from_raw_os_error(errno)), NOT_PERMITTED);
        }
    }

    #[test]
    fn icmp_errors_are_not_echo_replies() {
        // An ICMPv6 error containing the IPv6 and ICMP headers of the original request.
        let mut message = [0; 8 + 40 + 8];
        message[0] = Icmpv6Types::DestinationUnreachable.0;
        message[8] = 0x60;
        message[14] = libc::IPPROTO_ICMPV6 as u8;
        message[48] = Icmpv6Types::EchoRequest.0;
        let packet = Icmpv6Packet::decode(&message, Ipv6Addr::LOCALHOST).unwrap();
        assert!(!is_echo_reply(&IcmpPacket::V6(packet)));
    }
}
