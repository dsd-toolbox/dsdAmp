//! mDNS discovery for a playing machine.
//!
//! The service type is [`SERVICE`]. The TXT record carries the API version and the instance
//! name. It does not carry a pairing code or a paired secret. Advertising needs a network that
//! forwards multicast. The loopback tests do not advertise.

use super::{Error, Result};
use crate::API_VERSION;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// DNS-SD type of a dsdamp control listener.
pub const SERVICE: &str = "_dsdamp._tcp.local.";

/// A listener found on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The instance name.
    pub name: String,
    /// Where to connect.
    pub addr: SocketAddr,
}

/// Builds the record a listener advertises. `ip` may be empty when addresses are filled in later.
pub fn service_info(instance: &str, port: u16, ip: &str) -> Result<ServiceInfo> {
    check_instance(instance)?;
    let api = API_VERSION.to_string();
    ServiceInfo::new(
        SERVICE,
        instance,
        "dsdamp.local.",
        ip,
        port,
        &[("api", api.as_str()), ("name", instance)][..],
    )
    .map_err(|e| Error::Discovery(e.to_string()))
}

/// Advertises until dropped.
pub struct Advertiser {
    daemon: ServiceDaemon,
}

impl Advertiser {
    /// Publishes `instance` on `port`. The host addresses are filled in by the library.
    pub fn start(instance: &str, port: u16) -> Result<Advertiser> {
        let info = service_info(instance, port, "")?.enable_addr_auto();
        let daemon = ServiceDaemon::new().map_err(|e| Error::Discovery(e.to_string()))?;
        if let Err(e) = daemon.register(info) {
            let _ = daemon.shutdown();
            return Err(Error::Discovery(e.to_string()));
        }
        Ok(Advertiser { daemon })
    }
}

impl std::fmt::Debug for Advertiser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Advertiser")
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

/// Listeners that answer within `wait`, sorted by name.
pub fn browse(wait: Duration) -> Result<Vec<Found>> {
    let daemon = ServiceDaemon::new().map_err(|e| Error::Discovery(e.to_string()))?;
    let events = match daemon.browse(SERVICE) {
        Ok(events) => events,
        Err(e) => {
            let _ = daemon.shutdown();
            return Err(Error::Discovery(e.to_string()));
        }
    };
    let deadline = Instant::now() + wait;
    let mut found = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else { break };
        if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
            push_found(&mut found, &info);
        }
    }
    let _ = daemon.shutdown();
    found.sort_by_key(|item| item.name.to_lowercase());
    Ok(found)
}

fn push_found(found: &mut Vec<Found>, info: &mdns_sd::ResolvedService) {
    if found.len() >= 64 {
        return;
    }
    let Some(ip) = info.get_addresses_v4().into_iter().min() else { return };
    let name = info.get_property_val_str("name").unwrap_or("dsdamp").to_owned();
    let addr = SocketAddr::new(IpAddr::V4(ip), info.get_port());
    if found.iter().any(|f| f.addr == addr) {
        return;
    }
    found.push(Found { name, addr });
}

fn check_instance(name: &str) -> Result<()> {
    let ok = (1..=63).contains(&name.len())
        && name.bytes().all(|b| (0x20..0x7f).contains(&b) && b != b'.' && b != b'\\');
    if ok { Ok(()) } else { Err(Error::Malformed) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_record_names_the_api_and_not_a_secret() {
        let info = service_info("Living room", 57056, "127.0.0.1").unwrap();
        assert_eq!(info.get_type(), SERVICE);
        assert_eq!(info.get_port(), 57056);
        assert_eq!(info.get_property_val_str("api"), Some(API_VERSION.to_string().as_str()));
        assert_eq!(info.get_property_val_str("name"), Some("Living room"));
        assert!(info.get_property_val_str("token").is_none());
        assert!(info.get_property_val_str("code").is_none());
        assert!(service_info("", 1, "127.0.0.1").is_err());
        assert!(service_info("bad.name", 1, "127.0.0.1").is_err());
    }
}
