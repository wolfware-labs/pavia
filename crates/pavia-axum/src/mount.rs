use std::sync::{Arc, Once};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, OriginalUri, Request};
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::any;
use pavia_server::websocket::{Endpoint, Handover, Transport};

use crate::Peer;

/// Routes the endpoint and its contract path to [`Endpoint::respond`].
///
/// Merge this router into the application with [`Router::merge`]. Each endpoint needs
/// its own [`Registry::new`](pavia_server::sessions::Registry::new) (see
/// [#497](https://github.com/wolfware-labs/pavia/issues/497) for enforcement). Clones share sessions, so a
/// notification to all sessions would otherwise cross endpoint boundaries.
///
/// Use [`crate::serve()`] to supply [`ConnectInfo<Peer>`] and bound the wait for the HTTP
/// request head. Without peer information both paths return 500 and the router logs the
/// configuration error once. The session handshake deadline counts from accept.
/// The router answers 414 URI Too Long if adding `/` for an empty path makes the rebuilt URI too long.
/// With peer information but no [`Handover`], as with [`axum::serve()`], Pavia responses
/// have no write bound and the router logs one error per mount.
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
  let unbounded = Arc::new(Once::new());
  let handler = any(move |mut request: Request| {
    let response = match request.extensions().get::<ConnectInfo<Peer>>().copied() {
      Some(ConnectInfo(peer)) => {
        if request.extensions().get::<Handover>().is_none() {
          unbounded.call_once(|| {
            tracing::error!("missing Handover, Pavia responses have no write bound; serve the router with pavia_axum::serve");
          });
        }
        if let Some(OriginalUri(uri)) = request.extensions_mut().get_mut::<OriginalUri>() {
          let Ok(owned) = Uri::try_from(uri.to_string()) else {
            return std::future::ready(StatusCode::URI_TOO_LONG.into_response());
          };
          *uri = owned;
        }
        endpoint.respond(request, peer.accepted(), Some(peer.addr())).map(Body::new)
      }
      None => {
        missing.call_once(|| {
          tracing::error!("missing ConnectInfo<Peer>, serve the router with pavia_axum::serve");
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
