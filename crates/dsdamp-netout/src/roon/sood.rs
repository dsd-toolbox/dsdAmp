//! SOOD (Sooloos Discovery) binary protocol for finding Roon Cores on the local network.
//!
//! Packets are UDP datagrams (multicast `239.255.90.90:9003`) starting with `b"SOOD\x02"` and a
//! type byte (`b'Q'` for query, `b'R'` for response), followed by repeated
//! `(key_len: u8, key: UTF-8, val_len: u16 BE, val: UTF-8)` entries where `val_len == 0xffff`
//! denotes a null value. Everything read from the network is untrusted, size-limited and
//! bounds-checked.

use crate::error::{Error, Result};
use crate::http::{self, random_u64};
use crate::upnp::plain;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// The SOOD multicast group address.
pub const MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 90, 90);
/// The SOOD UDP port.
pub const PORT: u16 = 9003;
/// The Roon Core service identifier queried during discovery.
pub const CORE_SERVICE_ID: &str = "00720724-5143-4a9b-abac-0e50cba674bb";
/// Protocol version byte.
const VERSION: u8 = 0x02;
/// Magic prefix.
const MAGIC: &[u8; 4] = b"SOOD";
/// Largest SOOD datagram accepted or built.
pub const MAX_DATAGRAM: usize = 4096;
/// Maximum number of key-value properties accepted in one packet.
const MAX_PROPS: usize = 64;
/// Sentinel value length meaning null / absent value.
const NULL_LEN: u16 = 0xffff;
/// Most distinct cores remembered from one source IP address.
const MAX_PER_SOURCE: usize = 4;

/// SOOD packet kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Discovery query (`'Q'`).
    Query,
    /// Discovery response (`'R'`).
    Response,
}

/// A parsed or outgoing SOOD packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// Query or response.
    pub kind: Kind,
    /// Key-value properties (`None` represents a `0xffff` null value).
    pub props: BTreeMap<String, Option<String>>,
}

/// A Roon Core discovered over SOOD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoonCore {
    /// Unique Core identifier from SOOD `unique_id`.
    pub unique_id: String,
    /// Display name advertised by the Core (falls back to IP address if absent).
    pub name: String,
    /// Version string advertised by the Core, if present.
    pub version: String,
    /// IP address and HTTP/WebSocket port (`host:port`).
    pub authority: String,
    /// The IP address that sent the reply.
    pub ip: IpAddr,
    /// The WebSocket/HTTP API port (`http_port`).
    pub http_port: u16,
}

/// Encodes a SOOD packet to binary form.
pub fn encode_packet(packet: &Packet) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.push(match packet.kind {
        Kind::Query => b'Q',
        Kind::Response => b'R',
    });
    for (k, v) in &packet.props {
        let kb = k.as_bytes();
        let klen = u8::try_from(kb.len())
            .map_err(|_| Error::Protocol("SOOD key longer than 255 bytes".to_owned()))?;
        out.push(klen);
        out.extend_from_slice(kb);
        match v {
            None => out.extend_from_slice(&NULL_LEN.to_be_bytes()),
            Some(val) => {
                let vb = val.as_bytes();
                let vlen = u16::try_from(vb.len())
                    .ok()
                    .filter(|&n| n < NULL_LEN)
                    .ok_or_else(|| Error::Protocol("SOOD value too long".to_owned()))?;
                out.extend_from_slice(&vlen.to_be_bytes());
                out.extend_from_slice(vb);
            }
        }
        if out.len() > MAX_DATAGRAM {
            return Err(Error::Protocol("SOOD packet exceeds max datagram".to_owned()));
        }
    }
    Ok(out)
}

/// Parses a binary SOOD packet from untrusted bytes. Never panics.
pub fn parse_packet(bytes: &[u8]) -> Result<Packet> {
    if bytes.len() < 6 || bytes.len() > MAX_DATAGRAM {
        return Err(Error::Protocol("SOOD packet length out of range".to_owned()));
    }
    if &bytes[..4] != MAGIC || bytes[4] != VERSION {
        return Err(Error::Protocol("bad SOOD header".to_owned()));
    }
    let kind = match bytes[5] {
        b'Q' => Kind::Query,
        b'R' => Kind::Response,
        _ => return Err(Error::Protocol("unknown SOOD packet kind".to_owned())),
    };
    let mut at = 6usize;
    let mut props = BTreeMap::new();
    while at < bytes.len() {
        if props.len() >= MAX_PROPS {
            return Err(Error::Protocol("too many SOOD properties".to_owned()));
        }
        let klen =
            usize::from(*bytes.get(at).ok_or_else(|| Error::Protocol("truncated SOOD key len".to_owned()))?);
        at += 1;
        let kend = at
            .checked_add(klen)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| Error::Protocol("truncated SOOD key".to_owned()))?;
        let key = std::str::from_utf8(&bytes[at..kend])
            .map_err(|_| Error::Protocol("non-UTF-8 SOOD key".to_owned()))?
            .to_owned();
        at = kend;
        let vlen_bytes =
            bytes.get(at..at + 2).ok_or_else(|| Error::Protocol("truncated SOOD value len".to_owned()))?;
        let vlen = u16::from_be_bytes([vlen_bytes[0], vlen_bytes[1]]);
        at += 2;
        let val = if vlen == NULL_LEN {
            None
        } else {
            let vend = at
                .checked_add(usize::from(vlen))
                .filter(|&e| e <= bytes.len())
                .ok_or_else(|| Error::Protocol("truncated SOOD value".to_owned()))?;
            let s = std::str::from_utf8(&bytes[at..vend])
                .map_err(|_| Error::Protocol("non-UTF-8 SOOD value".to_owned()))?;
            at = vend;
            Some(plain(s))
        };
        props.insert(key, val);
    }
    Ok(Packet { kind, props })
}

/// Builds a SOOD query looking for Roon Cores.
pub fn core_query(tid: &str) -> Packet {
    let mut props = BTreeMap::new();
    props.insert("query_service_id".to_owned(), Some(CORE_SERVICE_ID.to_owned()));
    props.insert("_tid".to_owned(), Some(tid.to_owned()));
    Packet { kind: Kind::Query, props }
}

/// Extracts a [`RoonCore`] from a SOOD response packet and its sender IP.
pub fn core_from_packet(packet: &Packet, ip: IpAddr) -> Option<RoonCore> {
    if packet.kind != Kind::Response {
        return None;
    }
    let get =
        |k: &str| packet.props.get(k).and_then(|v| v.as_deref()).map(str::trim).filter(|s| !s.is_empty());
    let service_id = get("service_id")?;
    if !service_id.eq_ignore_ascii_case(CORE_SERVICE_ID) {
        return None;
    }
    let http_port: u16 = get("http_port")?.parse().ok()?;
    if http_port == 0 {
        return None;
    }
    let unique_id = get("unique_id")?.to_owned();
    let name = get("display_name")
        .or_else(|| get("name"))
        .or_else(|| get("machine_name"))
        .map_or_else(|| ip.to_string(), str::to_owned);
    let version = get("display_version").unwrap_or_default().to_owned();
    let authority = SocketAddr::new(ip, http_port).to_string();
    Some(RoonCore { unique_id, name, version, authority, ip, http_port })
}

/// Discovers Roon Cores via UDP multicast to `239.255.90.90:9003`.
/// Only replies from local-network addresses are accepted.
pub fn discover(wait: Duration) -> Result<Vec<RoonCore>> {
    discover_target(SocketAddr::new(IpAddr::V4(MULTICAST_ADDR), PORT), wait, true)
}

/// Sends a SOOD query directly to `target` (for tests or directed discovery).
pub fn discover_at(target: SocketAddr, wait: Duration) -> Result<Vec<RoonCore>> {
    discover_target(target, wait, false)
}

fn discover_target(target: SocketAddr, wait: Duration, lan_only: bool) -> Result<Vec<RoonCore>> {
    let bind_ip = if target.is_ipv4() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
    };
    let sock = UdpSocket::bind(SocketAddr::new(bind_ip, 0))?;
    if target.is_ipv4() {
        let _ = sock.set_multicast_ttl_v4(4);
        let _ = sock.set_broadcast(true);
    }
    let tid = format!("{:016x}{:016x}", random_u64(), random_u64());
    let query = encode_packet(&core_query(&tid))?;
    sock.send_to(&query, target)?;
    if lan_only && target.is_ipv4() {
        // Also try limited broadcast for networks that drop multicast.
        let _ = sock.send_to(&query, SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), PORT));
    }

    let deadline = Instant::now() + wait;
    let mut buf = [0u8; MAX_DATAGRAM];
    let mut found: Vec<RoonCore> = Vec::new();
    let mut per_source: BTreeMap<IpAddr, usize> = BTreeMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        sock.set_read_timeout(Some(left.min(Duration::from_millis(200))))?;
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                continue;
            }
            Err(e) => return Err(Error::Io(e)),
        };
        if lan_only && !http::is_lan_ip(from.ip()) {
            continue;
        }
        let Ok(pkt) = parse_packet(&buf[..n]) else { continue };
        let Some(core) = core_from_packet(&pkt, from.ip()) else { continue };
        if found.iter().any(|c| c.unique_id == core.unique_id) {
            continue;
        }
        let count = per_source.entry(from.ip()).or_insert(0);
        if *count >= MAX_PER_SOURCE {
            continue;
        }
        *count += 1;
        found.push(core);
    }
    found.sort_by_key(|c| c.name.to_lowercase());
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_query_and_response() {
        let q = core_query("abc-123");
        let bytes = encode_packet(&q).unwrap();
        assert_eq!(&bytes[..6], b"SOOD\x02Q");
        let parsed = parse_packet(&bytes).unwrap();
        assert_eq!(parsed, q);

        let mut props = BTreeMap::new();
        props.insert("service_id".to_owned(), Some(CORE_SERVICE_ID.to_owned()));
        props.insert("unique_id".to_owned(), Some("core-1".to_owned()));
        props.insert("http_port".to_owned(), Some("9330".to_owned()));
        props.insert("display_name".to_owned(), Some("Living Room".to_owned()));
        props.insert("empty_val".to_owned(), None);
        let resp = Packet { kind: Kind::Response, props };
        let bytes = encode_packet(&resp).unwrap();
        let parsed = parse_packet(&bytes).unwrap();
        assert_eq!(parsed, resp);
        let core = core_from_packet(&parsed, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))).unwrap();
        assert_eq!(core.name, "Living Room");
        assert_eq!(core.http_port, 9330);
        assert_eq!(core.authority, "192.168.1.5:9330");
    }

    #[test]
    fn rejects_malformed_packets() {
        assert!(parse_packet(b"").is_err());
        assert!(parse_packet(b"SOOD\x01Q").is_err());
        assert!(parse_packet(b"SOOD\x02X").is_err());
        assert!(parse_packet(b"SOOD\x02R\x05ab").is_err());
        assert!(parse_packet(b"SOOD\x02R\x01a\x00").is_err());
        assert!(parse_packet(b"SOOD\x02R\x01a\x00\x05hi").is_err());
        assert!(parse_packet(b"SOOD\x02R\x01\xff\x00\x00").is_err());
    }
}
