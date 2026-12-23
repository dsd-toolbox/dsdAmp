//! The pieces of UPnP a control point needs: SSDP discovery, SOAP calls and just enough XML
//! reading to take values out of device descriptions and replies.
//!
//! Device replies are untrusted: the XML helpers only search text (no entity expansion
//! beyond the five predefined entities and numeric references, no recursion), never panic,
//! and are fuzzed (`fuzz/`).

use crate::error::{Error, Result};
use crate::http;
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The SSDP multicast address.
const SSDP_ADDR: ([u8; 4], u16) = ([239, 255, 255, 250], 1900);
/// How far from the `&` its `;` may be.
const MAX_ENTITY: usize = 12;
/// The most distinct descriptions kept from one address.
const MAX_PER_SOURCE: usize = 4;
/// The longest SSDP datagram read.
const MAX_DATAGRAM: usize = 2048;

/// Escapes text for XML content or attribute values.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Makes text from a device safe to show: control characters (C0, DEL and C1, which include
/// ESC, the start of terminal escape sequences) are removed. Tab, CR and LF become a space,
/// so words stay apart.
pub fn plain(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\t' | '\r' | '\n' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// Undoes [`escape`], and numeric character references, and removes control characters (see
/// [`plain`]) from the result, including any a numeric reference such as `&#27;` made.
/// Unknown entities stay as written.
pub fn unescape(s: &str) -> String {
    plain(&decode(s))
}

fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // Look ahead a bounded distance only: a scan to the end of the text for every `&`
        // is quadratic on a hostile reply.
        let window = &rest.as_bytes()[..rest.len().min(MAX_ENTITY + 1)];
        let Some(end) = window.iter().position(|&b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let c = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .map_or_else(
                    || ent.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()),
                    |h| u32::from_str_radix(h, 16).ok(),
                )
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The start tags named `name` (with any namespace prefix) in `xml`: for each, the text of
/// the tag itself (between `<` and `>`) and the index just after it.
fn start_tags<'a>(xml: &'a str, name: &'a str) -> impl Iterator<Item = (&'a str, usize)> + 'a {
    let mut at = 0;
    std::iter::from_fn(move || {
        while let Some(i) = xml.get(at..)?.find('<') {
            let start = at + i + 1;
            let end = start + xml.get(start..)?.find('>')?;
            at = end + 1;
            let tag = &xml[start..end];
            let tag_name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or_default();
            let local = tag_name.rsplit(':').next().unwrap_or_default();
            if local == name && !tag.starts_with('/') {
                return Some((tag, end + 1));
            }
        }
        None
    })
}

/// The unescaped text inside the first element named `name` (any namespace prefix), if any.
pub fn element_text(xml: &str, name: &str) -> Option<String> {
    let (tag, after) = start_tags(xml, name).next()?;
    if tag.ends_with('/') {
        return Some(String::new());
    }
    let body = xml.get(after..)?;
    let mut search = 0;
    while let Some(i) = body.get(search..)?.find("</") {
        let close = search + i;
        let end = close + body.get(close..)?.find('>')?;
        let cname = body[close + 2..end].trim();
        if cname.rsplit(':').next() == Some(name) {
            return Some(unescape(&body[..close]));
        }
        search = end + 1;
    }
    None
}

/// The unescaped value of attribute `name` in a start tag's text.
pub fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(i) = rest.find(name) {
        let before_ok = i == 0 || rest[..i].ends_with(char::is_whitespace);
        let after = rest[i + name.len()..].trim_start();
        if before_ok {
            if let Some(v) = after.strip_prefix('=') {
                let v = v.trim_start();
                let q = v.chars().next()?;
                if q == '"' || q == '\'' {
                    let v = &v[1..];
                    return v.find(q).map(|e| unescape(&v[..e]));
                }
            }
        }
        rest = &rest[i + name.len()..];
    }
    None
}

/// Every start tag named `name`, as tag text and the index after it; see [`attribute`].
pub fn tags<'a>(xml: &'a str, name: &'a str) -> Vec<(&'a str, usize)> {
    start_tags(xml, name).take(10_000).collect()
}

/// Calls `action` of the service `service` at `control` on `authority` with `args` and
/// returns the reply's XML; a SOAP fault becomes [`Error::Refused`].
pub fn soap(
    authority: &str,
    control: &str,
    service: &str,
    action: &str,
    args: &[(&str, &str)],
    timeout: Duration,
) -> Result<String> {
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{service}\">"
    );
    for (k, v) in args {
        body.push_str(&format!("<{k}>{}</{k}>", escape(v)));
    }
    body.push_str(&format!("</u:{action}></s:Body></s:Envelope>"));
    let soap_action = format!("\"{service}#{action}\"");
    let r = http::request(
        authority,
        "POST",
        control,
        &[("Content-Type", "text/xml; charset=\"utf-8\""), ("SOAPACTION", &soap_action)],
        body.as_bytes(),
        timeout,
    )?;
    let text = String::from_utf8_lossy(&r.body).into_owned();
    if r.status == 200 {
        return Ok(text);
    }
    let code = element_text(&text, "errorCode").unwrap_or_else(|| format!("HTTP {}", r.status));
    let desc = element_text(&text, "errorDescription").unwrap_or_default();
    Err(Error::Refused { action: action.to_owned(), detail: format!("{code} {desc}").trim().to_owned() })
}

/// One answer to an SSDP search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SsdpReply {
    /// The device description URL.
    pub location: String,
    /// The unique service name.
    pub usn: String,
    /// The search target answered.
    pub st: String,
    /// The address the datagram came from (`None` for a reply parsed without one).
    pub source: Option<IpAddr>,
}

impl SsdpReply {
    /// The description URL, if it can be trusted: an `http://` URL with no control character
    /// whose host is an address on the local network and is the address the reply came from.
    /// A device may not point the player at another host.
    pub fn trusted_location(&self) -> Option<http::HttpUrl> {
        let url = http::lan_url(&self.location)?;
        (http::authority_ip(&url.authority) == self.source.filter(|s| http::is_lan_ip(*s))).then_some(url)
    }
}

/// Parses an SSDP search answer (`HTTP/1.1 200 OK` and headers); `None` if it is not one.
pub fn parse_ssdp(datagram: &[u8]) -> Option<SsdpReply> {
    let text = std::str::from_utf8(datagram.get(..datagram.len().min(MAX_DATAGRAM))?).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    if !(first.starts_with("HTTP/1.1 200") || first.starts_with("HTTP/1.0 200")) {
        return None;
    }
    let (mut location, mut usn, mut st) = (None, String::new(), String::new());
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        match k.trim().to_ascii_lowercase().as_str() {
            "location" => location = Some(v.trim().to_owned()),
            "usn" => usn = v.trim().to_owned(),
            "st" => st = v.trim().to_owned(),
            _ => {}
        }
    }
    Some(SsdpReply { location: location?, usn, st, source: None })
}

/// Fetches the HTTP bodies at `urls`, `workers` at a time, starting no fetch after `deadline`
/// and ending every fetch by it. Results come back in the order of `urls`.
pub(crate) fn fetch_bodies(
    urls: &[http::HttpUrl],
    deadline: Instant,
    timeout: Duration,
    workers: usize,
) -> Vec<(http::HttpUrl, String)> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, http::HttpUrl, String)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(urls.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(url) = urls.get(i) else { return };
                    let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
                    else {
                        return;
                    };
                    let Ok(r) = http::request(&url.authority, "GET", &url.path, &[], b"", timeout.min(left))
                    else {
                        continue;
                    };
                    let body = String::from_utf8_lossy(&r.body).into_owned();
                    done.lock().unwrap_or_else(PoisonError::into_inner).push((i, url.clone(), body));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(i, _, _)| *i);
    done.into_iter().map(|(_, u, b)| (u, b)).collect()
}

/// Opens a TCP connection to the control port and drops it. A refusal or a timeout means
/// the speaker cannot be reached.
pub(crate) fn tcp_reachable(authority: &str, timeout: Duration) -> Result<()> {
    let addr = std::net::ToSocketAddrs::to_socket_addrs(authority)
        .map_err(crate::error::unreachable_io)?
        .next()
        .ok_or_else(|| Error::OutputUnavailable(format!("no address for {authority}")))?;
    TcpStream::connect_timeout(&addr, timeout).map_err(crate::error::unreachable_io)?;
    Ok(())
}

/// The local address that reaches `authority`.
pub(crate) fn local_ip_for(authority: &str) -> Result<IpAddr> {
    let addr: SocketAddr = std::net::ToSocketAddrs::to_socket_addrs(authority)?
        .next()
        .ok_or_else(|| Error::NotFound(authority.to_owned()))?;
    let sock = UdpSocket::bind(SocketAddr::new(
        if addr.is_ipv4() { IpAddr::from([0, 0, 0, 0]) } else { IpAddr::from([0u16; 8]) },
        0,
    ))?;
    sock.connect(addr)?;
    Ok(sock.local_addr()?.ip())
}

/// `H:MM:SS` (or `H:MM:SS.fff`) to a duration.
pub fn parse_clock(s: &str) -> Option<Duration> {
    let mut parts = s.trim().split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let secs: f64 = sec.parse().ok()?;
    let (h, m) = (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?);
    if h > 1_000_000 || m >= 60 || !(secs.is_finite() && (0.0..60.0).contains(&secs)) {
        return None;
    }
    Some(Duration::from_secs(h * 3600 + m * 60) + Duration::from_secs_f64(secs))
}

/// Formats a duration as `H:MM:SS`.
pub fn format_clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The DIDL-Lite metadata for a track sent via `SetAVTransportURI`.
pub fn didl_metadata(title: &str, url: &str, protocol_info: &str, duration: Duration) -> String {
    format!(
        "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
         xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\"><item id=\"dsdamp\" parentID=\"0\" restricted=\"1\">\
         <dc:title>{}</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class>\
         <res protocolInfo=\"{}\" duration=\"{}\">{}</res></item></DIDL-Lite>",
        escape(title),
        escape(protocol_info),
        format_clock(duration),
        escape(url)
    )
}

/// Searches the local network for `target` for `wait`, returning each answer once.
pub fn search(target: &str, wait: Duration) -> Result<Vec<SsdpReply>> {
    let sock = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0)))?;
    sock.set_multicast_ttl_v4(2)?;
    let msg = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {target}\r\n\r\n"
    );
    let to = SocketAddr::from(SSDP_ADDR);
    // Sent twice: UDP may drop one.
    for _ in 0..2 {
        sock.send_to(msg.as_bytes(), to)?;
    }
    let deadline = Instant::now() + wait;
    let mut found: Vec<SsdpReply> = Vec::new();
    let mut buf = [0u8; MAX_DATAGRAM];
    while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        sock.set_read_timeout(Some(left))?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(mut r) = parse_ssdp(&buf[..n]) {
                    r.source = Some(from.ip());
                    let same = |f: &&SsdpReply| f.location == r.location;
                    let from_here = found.iter().filter(|f| f.source == r.source).count();
                    if found.iter().find(same).is_none() && found.len() < 256 && from_here < MAX_PER_SOURCE {
                        found.push(r);
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                break;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(found)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn escaping_round_trips() {
        let s = "a<b>&\"c'd";
        assert_eq!(unescape(&escape(s)), s);
        assert_eq!(unescape("&#65;&#x42;&bogus;&"), "AB&bogus;&");
    }

    /// Work on hostile input must stay linear: a reply is at most 1 MiB.
    /// The best of a few tries counts, so a runner that stalls once does not fail the test;
    /// quadratic work is over the limit every time.
    pub(crate) fn assert_fast(what: &str, f: impl Fn()) {
        // Quadratic work on these inputs takes tens of seconds even in a release build.
        let limit = if cfg!(debug_assertions) { Duration::from_secs(2) } else { Duration::from_millis(100) };
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            f();
            best = best.min(t.elapsed());
            if best < limit {
                return;
            }
            if best > limit * 10 {
                break; // no stall is that long
            }
        }
        panic!("{what} took {best:?} at best");
    }

    #[test]
    fn unescape_is_linear() {
        let amps = "&".repeat(1 << 20);
        assert_fast("unescape of 1 MiB of &", || assert_eq!(unescape(&amps).len(), amps.len()));
        let long = format!("&{}; &#65;", "a".repeat(1 << 20));
        assert_fast("unescape of a long entity", || assert_eq!(unescape(&long).len(), long.len() - 4));
        // An entity of the longest accepted length still decodes; one byte more does not.
        assert_eq!(unescape("&#x000000041;"), "A");
        assert_eq!(unescape("&#x0000000041;"), "&#x0000000041;");
    }

    /// What a hostile device might send: a screen reset, a title change, a clipboard write.
    const OSC: &str = "\x1b[2J\x1b]0;owned\x07\x1b]52;c;QUJD\x07\u{9b}31m\u{9d}0;x\u{9c}\0\x7f";

    #[test]
    fn control_characters_are_removed_from_device_text() {
        assert_eq!(plain(OSC), "[2J]0;owned]52;c;QUJD31m0;x");
        assert_eq!(plain("a\tb\r\nc"), "a b  c");
        assert_eq!(plain("Wohnzimmer \u{fc}"), "Wohnzimmer \u{fc}");
        // Raw, and made by a numeric reference.
        assert_eq!(unescape(OSC), plain(OSC));
        assert_eq!(unescape("a&#27;]52;c;AAAA&#7;&#x9b;b&#0;"), "a]52;c;AAAAb");
        let xml = format!(
            "<root><roomName>Den{OSC}&#27;[2J</roomName><errorDescription>x&#27;y</errorDescription></root>"
        );
        for name in ["roomName", "errorDescription"] {
            let v = element_text(&xml, name).unwrap();
            assert!(!v.chars().any(char::is_control), "{name}: {v:?}");
        }
        let tag = format!("<a v=\"x{OSC}&#27;\"");
        assert!(!attribute(&tag, "v").unwrap().chars().any(char::is_control));
    }

    #[test]
    fn elements_and_attributes() {
        let xml = "<root><device><s:roomName>Living &amp; Room</s:roomName><empty/>\
                   <ZoneGroup Coordinator=\"RINCON_1\" ID='x'><ZoneGroupMember UUID=\"RINCON_2\"/></ZoneGroup></device></root>";
        assert_eq!(element_text(xml, "roomName").as_deref(), Some("Living & Room"));
        assert_eq!(element_text(xml, "empty").as_deref(), Some(""));
        assert_eq!(element_text(xml, "missing"), None);
        let groups = tags(xml, "ZoneGroup");
        assert_eq!(groups.len(), 1);
        assert_eq!(attribute(groups[0].0, "Coordinator").as_deref(), Some("RINCON_1"));
        assert_eq!(attribute(groups[0].0, "ID").as_deref(), Some("x"));
        assert_eq!(attribute(groups[0].0, "Nope"), None);
        assert_eq!(attribute(tags(xml, "ZoneGroupMember")[0].0, "UUID").as_deref(), Some("RINCON_2"));
    }

    fn reply(location: &str, source: &str) -> SsdpReply {
        SsdpReply {
            location: location.to_owned(),
            usn: String::new(),
            st: String::new(),
            source: source.parse().ok(),
        }
    }

    #[test]
    fn a_location_must_come_from_the_host_it_names() {
        let ok = reply("http://10.0.0.2:1400/xml/d.xml", "10.0.0.2");
        assert_eq!(ok.trusted_location().unwrap().authority, "10.0.0.2:1400");
        // Another host, on the LAN or not.
        assert!(reply("http://10.0.0.9:1400/x", "10.0.0.2").trusted_location().is_none());
        assert!(reply("http://8.8.8.8:80/x", "10.0.0.2").trusted_location().is_none());
        assert!(reply("http://8.8.8.8:80/x", "8.8.8.8").trusted_location().is_none());
        // Loopback, even from loopback.
        assert!(reply("http://127.0.0.1:80/x", "127.0.0.1").trusted_location().is_none());
        // A name, and a reply with no source.
        assert!(reply("http://speaker.local:1400/x", "10.0.0.2").trusted_location().is_none());
        assert!(reply("http://10.0.0.2:1400/x", "").trusted_location().is_none());
        // Control characters and spaces.
        for p in ["/a\r\nHost: x", "/a\nGET /", "/a b", "/a\0", "/a\x1b"] {
            assert!(reply(&format!("http://10.0.0.2:1400{p}"), "10.0.0.2").trusted_location().is_none());
        }
    }

    #[test]
    fn ssdp_answers() {
        let r = parse_ssdp(
            b"HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age = 1800\r\nLOCATION: http://10.0.0.2:1400/xml/device_description.xml\r\n\
              ST: urn:schemas-upnp-org:device:ZonePlayer:1\r\nUSN: uuid:RINCON_1::urn:x\r\n\r\n",
        )
        .unwrap();
        assert_eq!(r.location, "http://10.0.0.2:1400/xml/device_description.xml");
        assert_eq!(r.usn, "uuid:RINCON_1::urn:x");
        assert_eq!(r.source, None);
        assert!(parse_ssdp(b"NOTIFY * HTTP/1.1\r\nLOCATION: x\r\n\r\n").is_none());
        assert!(parse_ssdp(b"HTTP/1.1 200 OK\r\n\r\n").is_none());
    }
}
