use std::io::{self, ErrorKind};
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use pavia_server::websocket::HttpWrites;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;

use crate::Peer;

/// Serves an HTTP/1.1 router with WebSocket upgrades and a deadline for each request head.
///
/// `head_timeout` applies to every route on the listener. Each accepted connection gets
/// its own task and a [`Peer`]. If the peer address is unavailable, the connection closes.
/// Dropping this future stops accepting connections. Existing tasks continue independently.
///
/// On connections that this function accepts, each endpoint applies its own
/// `slow_consumer_grace` to the contract, refusals and the 101 response, from the first
/// blocked write through flush. The handshake deadline also caps
/// the 101. Application routes keep hyper's write behavior. The host can set its own write
/// timeout by wrapping the accepted stream in a custom accept loop. Pipelined responses that
/// share a flush with a Pavia response share its bound.
///
/// Middleware that keeps a replaced Pavia response body after that response was written bounds
/// the next response on the connection once. With pipelining, middleware that collects a Pavia
/// response body and then awaits can lose the bound while an earlier pipelined response is still
/// flushing. The client can then stall that one response on its own connection, no longer than it
/// can already stall a host route.
///
/// Other routes stay available past the handshake deadline. A late
/// upgrade can still get a 101 if the write succeeds immediately. The WebSocket
/// session then closes with `HANDSHAKE_TIMEOUT`.
///
/// [`axum::serve()`] with connect info limits neither request heads nor response writes.
/// In a custom accept loop, call [`Peer::from_tcp`], wrap the stream with
/// [`HttpWrites::new`] and install `Extension(ConnectInfo(peer))` and
/// `Extension(handover)` on the connection's router.
///
/// This serves plain TCP. Outside loopback development, terminate TLS in front of the
/// listener and follow the early data rules of [`pavia_server::websocket::Endpoint::serve_connection`].
///
/// The server skips aborted, reset or refused connections and immediately accepts again.
/// On Unix, if the system runs out of file descriptors, buffers or memory, the server
/// waits one second before each retry. It logs the first such error until the next
/// successful accept.
///
/// # Errors
///
/// Returns any other [`TcpListener::accept`] error, including a listener shutdown.
pub async fn serve(listener: TcpListener, app: Router, head_timeout: Duration) -> io::Result<()> {
  loop {
    let (stream, _) = accept(|| listener.accept()).await?;
    if let Ok(peer) = Peer::from_tcp(&stream) {
      tokio::spawn(connection(stream, peer, app.clone(), head_timeout));
    }
  }
}

async fn connection<I>(io: I, peer: Peer, app: Router, head_timeout: Duration)
where
  I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
  let (io, handover) = HttpWrites::new(io);
  let service = TowerToHyperService::new(app.layer(Extension(ConnectInfo(peer))).layer(Extension(handover)));
  let _ = http1::Builder::new()
    .timer(TokioTimer::new())
    .header_read_timeout(head_timeout)
    .serve_connection(TokioIo::new(io), service)
    .with_upgrades()
    .await;
}

#[derive(Debug, PartialEq, Eq)]
enum AcceptAction {
  Skip,
  #[cfg(unix)]
  Wait,
  Return,
}

fn accept_action(error: &io::Error) -> AcceptAction {
  #[cfg(unix)]
  if matches!(
    error.raw_os_error(),
    Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
  ) {
    return AcceptAction::Wait;
  }
  match error.kind() {
    ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused => AcceptAction::Skip,
    _ => AcceptAction::Return,
  }
}

async fn accept<T, F: Future<Output = io::Result<T>>>(mut next: impl FnMut() -> F) -> io::Result<T> {
  #[cfg(unix)]
  let mut logged = false;
  loop {
    let error = match next().await {
      Ok(connection) => return Ok(connection),
      Err(error) => error,
    };
    match accept_action(&error) {
      AcceptAction::Skip => continue,
      #[cfg(unix)]
      AcceptAction::Wait => {
        if !logged {
          tracing::error!(%error, "accept failed, retrying");
          logged = true;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
      }
      AcceptAction::Return => return Err(error),
    }
  }
}

#[cfg(test)]
mod tests;
