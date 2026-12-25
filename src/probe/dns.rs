use super::{Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{DnsOperator, DnsRecordType, DnsSpec};
use hickory_resolver::{
    config::{NameServerConfig, ResolverOpts},
    net::{
        runtime::TokioRuntimeProvider,
        xfer::{DnsHandle, FirstAnswer},
        DnsError, NetError,
    },
    proto::{
        op::{DnsRequestOptions, Query, ResponseCode},
        rr::{Name, RecordType},
    },
    NameServerPool, PoolContext, TlsConfig,
};
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Query the specified DNS servers within a single deadline, including TCP fallback.
pub async fn dns(spec: &DnsSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let start = Instant::now();
    match tokio::time::timeout(timeout, query(spec, timeout, ctx))
        .await
        .unwrap_or(Err("timeout"))
    {
        Ok(msg) => ProbeResult {
            verdict: Verdict::Up,
            msg,
            ping_ms: Some(start.elapsed().as_millis() as u32),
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

async fn query(spec: &DnsSpec, timeout: Duration, ctx: &ProbeCtx) -> Result<String, &'static str> {
    if ctx
        .guard()
        .is_some_and(|guard| !spec.servers.iter().all(|ip| guard.allows(*ip)))
    {
        return Err(Failure::TargetNotAllowed.message());
    }
    let record_type = match spec.record_type {
        DnsRecordType::A => RecordType::A,
        DnsRecordType::AAAA => RecordType::AAAA,
        DnsRecordType::CAA => RecordType::CAA,
        DnsRecordType::CNAME => RecordType::CNAME,
        DnsRecordType::MX => RecordType::MX,
        DnsRecordType::NS => RecordType::NS,
        DnsRecordType::PTR => RecordType::PTR,
        DnsRecordType::SOA => RecordType::SOA,
        DnsRecordType::SRV => RecordType::SRV,
        DnsRecordType::TXT => RecordType::TXT,
    };
    let mut name = match (record_type, spec.host.parse::<IpAddr>()) {
        (RecordType::PTR, Ok(ip)) => Name::from(ip),
        _ => Name::from_utf8(&spec.host).map_err(|_| "invalid DNS name")?,
    };
    name.set_fqdn(true);

    let servers = spec.servers.iter().map(|&ip| {
        let mut server = NameServerConfig::udp_and_tcp(ip);
        for connection in &mut server.connections {
            connection.port = spec.port;
        }
        server
    });
    let mut options = ResolverOpts::default();
    options.timeout = timeout;
    let tls = TlsConfig::new().map_err(|_| "DNS configuration error")?;
    // The pool handles UDP truncation while bypassing the resolver's hosts and cache layers.
    let pool = NameServerPool::from_config(
        servers,
        Arc::new(PoolContext::new(options, tls)),
        TokioRuntimeProvider::default(),
    );
    let response = pool
        .lookup(Query::query(name, record_type), DnsRequestOptions::default())
        .first_answer()
        .await
        .map_err(error_message)?;
    if response.response_code != ResponseCode::NoError {
        return Err(response_message(response.response_code));
    }

    let records: Vec<_> = response
        .answers
        .iter()
        .filter(|record| record.record_type() == record_type)
        .map(|record| record.data.to_string())
        .collect();
    if records.is_empty() {
        return Err("no answer");
    }
    if !spec.conditions.iter().all(|condition| {
        records.iter().any(|record| match condition.operator {
            DnsOperator::Eq => *record == condition.value,
            DnsOperator::Contains => record.contains(&condition.value),
        })
    }) {
        return Err("DNS condition did not match");
    }

    Ok(records.join(", ").chars().take(200).collect())
}

fn error_message(error: NetError) -> &'static str {
    match error {
        NetError::Timeout => "timeout",
        NetError::Io(error) if error.kind() == ErrorKind::TimedOut => "timeout",
        NetError::Dns(DnsError::ResponseCode(code)) => response_message(code),
        NetError::Dns(DnsError::NoRecordsFound(records)) => response_message(records.response_code),
        _ => "DNS error",
    }
}

fn response_message(code: ResponseCode) -> &'static str {
    match code {
        ResponseCode::NoError => "no answer",
        ResponseCode::NXDomain => "NXDOMAIN",
        ResponseCode::ServFail => "SERVFAIL",
        ResponseCode::Refused => "REFUSED",
        _ => "DNS error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;
    use crate::monitor::{DnsCondition, DnsOperator, DnsRecordType};
    use hickory_resolver::proto::{
        op::Message,
        rr::{rdata, RData, Record},
    };
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};
    use tokio::task::JoinHandle;

    const TIMEOUT: Duration = Duration::from_secs(2);

    fn ctx() -> ProbeCtx {
        ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap()
    }

    async fn fake_server(code: ResponseCode, records: Vec<RData>, truncate: bool) -> (DnsSpec, JoinHandle<()>) {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = tcp.local_addr().unwrap();
        let udp = UdpSocket::bind(address).await.unwrap();
        let task = tokio::spawn(async move {
            let mut query = [0; 512];
            let (len, peer) = udp.recv_from(&mut query).await.unwrap();
            let reply = response(&query[..len], code, &records, truncate);
            udp.send_to(&reply, peer).await.unwrap();

            if truncate {
                let (mut stream, _) = tcp.accept().await.unwrap();
                let mut query = vec![0; usize::from(stream.read_u16().await.unwrap())];
                stream.read_exact(&mut query).await.unwrap();
                let reply = response(&query, code, &records, false);
                stream.write_u16(u16::try_from(reply.len()).unwrap()).await.unwrap();
                stream.write_all(&reply).await.unwrap();
            }
        });
        let spec = DnsSpec {
            host: "example.com".into(),
            record_type: DnsRecordType::A,
            servers: vec![address.ip()],
            port: address.port(),
            conditions: Vec::new(),
        };
        (spec, task)
    }

    fn response(query: &[u8], code: ResponseCode, records: &[RData], truncate: bool) -> Vec<u8> {
        let query = Message::from_vec(query).unwrap();
        let mut reply = Message::response(query.metadata.id, query.metadata.op_code);
        reply.metadata.response_code = code;
        reply.metadata.recursion_available = true;
        reply.metadata.truncation = truncate;
        reply.queries = query.queries;
        if !truncate {
            reply.answers = records
                .iter()
                .map(|data| Record::from_rdata(reply.queries[0].name().clone(), 60, data.clone()))
                .collect();
        }
        reply.to_vec().unwrap()
    }

    fn address(last_octet: u8) -> RData {
        RData::A(rdata::A(Ipv4Addr::new(192, 0, 2, last_octet)))
    }

    #[tokio::test]
    async fn a_record_up() {
        let (mut spec, server) = fake_server(ResponseCode::NoError, vec![address(1), address(2)], false).await;
        spec.conditions = vec![
            DnsCondition {
                operator: DnsOperator::Eq,
                value: "192.0.2.1".into(),
            },
            DnsCondition {
                operator: DnsOperator::Contains,
                value: ".2.2".into(),
            },
        ];
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up);
        assert_eq!(result.msg, "192.0.2.1, 192.0.2.2");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn nxdomain_down() {
        let (spec, server) = fake_server(ResponseCode::NXDomain, Vec::new(), false).await;
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "NXDOMAIN");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn condition_mismatch_down() {
        let (mut spec, server) = fake_server(ResponseCode::NoError, vec![address(1)], false).await;
        spec.conditions = vec![DnsCondition {
            operator: DnsOperator::Eq,
            value: "192.0.2.2".into(),
        }];
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "DNS condition did not match");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn truncated_answer_uses_tcp() {
        let (spec, server) = fake_server(ResponseCode::NoError, vec![address(1)], true).await;
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up, "{}", result.msg);
        assert_eq!(result.msg, "192.0.2.1");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn dns_errors_have_short_messages() {
        for (code, message) in [
            (ResponseCode::ServFail, "SERVFAIL"),
            (ResponseCode::NoError, "no answer"),
        ] {
            let (spec, server) = fake_server(code, Vec::new(), false).await;
            let result = dns(&spec, TIMEOUT, &ctx()).await;
            assert_eq!(result.verdict, Verdict::Down);
            assert_eq!(result.msg, message);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn record_message_is_bounded() {
        let chunk = "é".repeat(110).into_bytes();
        let txt = rdata::TXT::try_new([chunk.clone(), chunk].into_iter()).unwrap();
        let (mut spec, server) = fake_server(ResponseCode::NoError, vec![RData::TXT(txt)], false).await;
        spec.record_type = DnsRecordType::TXT;
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up);
        assert_eq!(result.msg, "é".repeat(200));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn queries_only_the_configured_server() {
        let (mut spec, server) = fake_server(ResponseCode::NoError, vec![address(1)], false).await;
        spec.host = "localhost".into();
        let result = dns(&spec, TIMEOUT, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up);
        assert_eq!(result.msg, "192.0.2.1");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn silent_server_hits_the_deadline() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let spec = DnsSpec {
            host: "example.com".into(),
            record_type: DnsRecordType::A,
            servers: vec![address.ip()],
            port: address.port(),
            conditions: Vec::new(),
        };
        let result = dns(&spec, Duration::from_millis(50), &ctx()).await;
        assert_eq!(result.verdict, Verdict::Down);
        assert_eq!(result.msg, "timeout");
    }
}
