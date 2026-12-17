use std::io;
use std::net::SocketAddr;

use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// The remote address and accept time of one TCP connection.
///
/// Pass this type to [`axum::Router::into_make_service_with_connect_info`] with
/// [`axum::serve()`] and a [`TcpListener`]. For a custom server use [`Self::from_tcp`].
#[derive(Clone, Copy, Debug)]
pub struct Peer {
  addr: SocketAddr,
  accepted: Instant,
}

impl Peer {
  /// Records the connection before reading the HTTP request or starting a TLS handshake.
  /// Install it on that connection's router as `Extension(ConnectInfo(peer))`.
  ///
  /// # Errors
  ///
  /// Returns the error from [`TcpStream::peer_addr`] if the remote address is unavailable.
  pub fn from_tcp(stream: &TcpStream) -> io::Result<Self> {
    Ok(Self::new(stream.peer_addr()?))
  }

  fn new(addr: SocketAddr) -> Self {
    Self {
      addr,
      accepted: Instant::now(),
    }
  }

  /// The remote socket address, independent of request headers.
  #[must_use]
  pub const fn addr(&self) -> SocketAddr {
    self.addr
  }

  pub(crate) const fn accepted(&self) -> Instant {
    self.accepted
  }
}

impl Connected<IncomingStream<'_, TcpListener>> for Peer {
  fn connect_info(stream: IncomingStream<'_, TcpListener>) -> Self {
    Self::new(*stream.remote_addr())
  }
}
