//! What the two TCP listeners ([`crate::remote`] and [`crate::mpd`]) share: the open
//! connections, and stopping them without waiting for a peer.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long a write to a peer that does not read may take before the connection is dropped.
pub(crate) const WRITE_WAIT: Duration = Duration::from_secs(5);
/// The pause after a failed accept: out of file descriptors, for example.
pub(crate) const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The connections a listener serves, one thread each.
#[derive(Debug, Default)]
pub(crate) struct Conns {
    open: Mutex<Vec<(TcpStream, JoinHandle<()>)>>,
}

impl Conns {
    /// Serves `stream` with `body` on its own thread. The socket is closed when `body` returns.
    pub(crate) fn serve(
        &self,
        name: &str,
        stream: TcpStream,
        body: impl FnOnce(TcpStream) + Send + 'static,
    ) -> std::io::Result<()> {
        let handle = stream.try_clone()?;
        let closer = stream.try_clone()?;
        let thread = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            body(stream);
            // `handle` below keeps the socket open, so dropping `stream` is not enough.
            let _ = closer.shutdown(Shutdown::Both);
        })?;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|(_, thread)| !thread.is_finished());
        open.push((handle, thread));
        Ok(())
    }

    /// Closes every connection and waits for its thread. Closing first ends a write that is
    /// waiting for a peer.
    pub(crate) fn close(&self) {
        let open = std::mem::take(&mut *self.open.lock().unwrap_or_else(PoisonError::into_inner));
        for (stream, _) in &open {
            let _ = stream.shutdown(Shutdown::Both);
        }
        for (_, thread) in open {
            let _ = thread.join();
        }
    }
}

/// Ends a blocking accept on `bound` by connecting to it.
pub(crate) fn wake(bound: SocketAddr) {
    let ip = match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let _ = TcpStream::connect_timeout(&SocketAddr::new(ip, bound.port()), Duration::from_millis(200));
}
