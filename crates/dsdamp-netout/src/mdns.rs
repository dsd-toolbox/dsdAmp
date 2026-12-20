//! Shared mDNS browsing and device-name selection for network outputs (Cast, AirPlay).

use crate::error::{Error, Result};
use std::time::{Duration, Instant};

/// Browses `service` over mDNS for `wait`, passing each resolved IPv4/IPv6 service record to
/// `on_service`. The daemon is shut down before returning.
pub(crate) fn browse(
    service: &str,
    wait: Duration,
    mut on_service: impl FnMut(&mdns_sd::ResolvedService),
) -> Result<()> {
    let mdns = |e: mdns_sd::Error| Error::Protocol(format!("mDNS: {e}"));
    let daemon = mdns_sd::ServiceDaemon::new().map_err(mdns)?;
    let events = daemon.browse(service).map_err(mdns)?;
    let deadline = Instant::now() + wait;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else { break };
        if let mdns_sd::ServiceEvent::ServiceResolved(s) = event {
            on_service(&s);
        }
    }
    // The daemon's own thread stops with it; a failure here leaves nothing to clean.
    let _ = daemon.shutdown();
    Ok(())
}

/// Picks the device in `all` named `name` (case-insensitive), or the only one if `name` is
/// `None`.
pub(crate) fn select<T: Clone>(
    all: &[T],
    name: Option<&str>,
    get_name: impl Fn(&T) -> &str,
    empty_msg: &str,
) -> Result<T> {
    let names = || all.iter().map(&get_name).collect::<Vec<_>>().join(", ");
    match name {
        Some(n) => all
            .iter()
            .find(|d| get_name(d).eq_ignore_ascii_case(n))
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("{n:?} (found: {})", names()))),
        None if all.len() == 1 => Ok(all[0].clone()),
        None if all.is_empty() => Err(Error::NotFound(empty_msg.to_owned())),
        None => Err(Error::NotFound(format!("several devices, name one with --device: {}", names()))),
    }
}
