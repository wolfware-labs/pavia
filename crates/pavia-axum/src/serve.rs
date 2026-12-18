use std::io;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;

use crate::Peer;

/// Serves an HTTP/1.1 router with WebSocket upgrades and a deadline for each request head.
///
/// `head_timeout` applies to every route on the listener. Each accepted connection gets
/// its own task and a [`Peer`]. If the peer address is unavailable, the connection closes.
/// Dropping this future stops accepting connections. Existing tasks continue independently.
///
/// This serves plain TCP. Outside loopback development, terminate TLS in front of the
/// listener and follow the early data rules of [`pavia_server::websocket::Endpoint::serve_connection`].
///
/// # Errors
///
/// Returns the error from [`TcpListener::accept`] if accepting a connection fails.
pub async fn serve(listener: TcpListener, app: Router, head_timeout: Duration) -> io::Result<()> {
  loop {
    let (stream, _) = listener.accept().await?;
    if let Ok(peer) = Peer::from_tcp(&stream) {
      let service = TowerToHyperService::new(app.clone().layer(Extension(ConnectInfo(peer))));
      tokio::spawn(async move {
        let _ = http1::Builder::new()
          .timer(TokioTimer::new())
          .header_read_timeout(head_timeout)
          .serve_connection(TokioIo::new(stream), service)
          .with_upgrades()
          .await;
      });
    }
  }
}
