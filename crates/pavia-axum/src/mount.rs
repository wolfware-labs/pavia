use std::sync::{Arc, Once};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::any;
use pavia_server::websocket::{Endpoint, Transport};

use crate::Peer;

/// Routes the endpoint and its contract path to [`Endpoint::respond`].
///
/// Merge this router into the application with [`Router::merge`]. Each endpoint needs
/// its own [`Registry::new`](pavia_server::sessions::Registry::new) (see
/// [#497](https://github.com/wolfware-labs/pavia/issues/497) for enforcement). Clones share sessions, so a
/// notification to all sessions would otherwise cross endpoint boundaries.
///
/// Serve with `into_make_service_with_connect_info::<Peer>()`. Without [`ConnectInfo<Peer>`]
/// both paths return 500 and the router logs the configuration error once.
/// The HTTP server owns the request head timeout. For a bounded wait use a server with
/// a timer and [`Peer::from_tcp`]. The session handshake deadline counts from accept.
///
/// # Panics
///
/// Panics for an empty path, a path without a leading slash or a segment starting with
/// `:` or `*`. Merging two endpoints with overlapping routes also panics.
pub fn router<S, H, F>(endpoint: Endpoint<H>) -> Router<S>
where
  S: Clone + Send + Sync + 'static,
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let path = literal(&endpoint.config().path);
  let contract = literal(&endpoint.config().contract_path());
  let missing = Arc::new(Once::new());
  let handler = any(move |request: Request| {
    let response = match request.extensions().get::<ConnectInfo<Peer>>().copied() {
      Some(ConnectInfo(peer)) => endpoint.respond(request, peer.accepted(), Some(peer.addr())).map(Body::new),
      None => {
        missing.call_once(|| {
          tracing::error!("missing ConnectInfo<Peer>, serve the router with into_make_service_with_connect_info::<Peer>()");
        });
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
      }
    };
    std::future::ready(response)
  });
  Router::new().route(&path, handler.clone()).route(&contract, handler)
}

fn literal(path: &str) -> String {
  path.replace('{', "{{").replace('}', "}}")
}
