use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::{Router, routing::get};
use tower::ServiceExt;

use crate::app;
use crate::tests::{ADDRESS, page};

async fn upgrade(protocol: &str, connections: &[&str], origins: &[&[u8]]) -> StatusCode {
  upgrade_on(ADDRESS, protocol, connections, origins).await
}

async fn upgrade_on(address: SocketAddr, protocol: &str, connections: &[&str], origins: &[&[u8]]) -> StatusCode {
  let endpoint = Router::new().route("/rt", get(|| async { StatusCode::NO_CONTENT }));
  let router = app(endpoint, page(), address);
  let mut request = Request::get("/rt").header(header::UPGRADE, protocol);
  for connection in connections {
    request = request.header(header::CONNECTION, *connection);
  }
  for origin in origins {
    request = request.header(header::ORIGIN, HeaderValue::from_bytes(origin).unwrap());
  }
  router.oneshot(request.body(Body::empty()).unwrap()).await.unwrap().status()
}

#[tokio::test]
async fn rejects_other_origins_on_the_default_listener() {
  for origin in [
    "http://other.example:3210",
    "http://127.0.0.1:3211",
    "https://localhost:3210",
    "http://localhost:3210/",
    "http://[::1]:3210",
    "http://127.0.0.2:3210",
    " http://localhost:3210 ",
    "null",
    "",
  ] {
    assert_eq!(
      upgrade("websocket", &["Upgrade"], &[origin.as_bytes()]).await,
      StatusCode::FORBIDDEN,
      "{origin:?}"
    );
  }
  assert_eq!(upgrade("websocket", &["Upgrade"], &[&[0xff]]).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn other_loopback_listeners_accept_only_their_own_numeric_origin() {
  for bound in ["[::1]:3210", "127.0.0.2:3210"] {
    let address = bound.parse().unwrap();
    for host in [
      "[::1]:3210",
      "[::1]:3211",
      "127.0.0.2:3210",
      "127.0.0.2:3211",
      "127.0.0.1:3210",
      "localhost:3210",
    ] {
      let origin = format!("http://{host}");
      let expected = if host == bound {
        StatusCode::NO_CONTENT
      } else {
        StatusCode::FORBIDDEN
      };
      assert_eq!(
        upgrade_on(address, "websocket", &["Upgrade"], &[origin.as_bytes()]).await,
        expected,
        "{origin} on {bound}"
      );
    }
  }
}

#[tokio::test]
async fn rejects_two_origins_even_if_both_are_allowed() {
  let origins: &[&[u8]] = &[b"http://localhost:3210", b"http://127.0.0.1:3210"];
  assert_eq!(upgrade("websocket", &["Upgrade"], origins).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn lets_both_loopback_origins_and_clients_without_origin_reach_the_endpoint() {
  assert_eq!(upgrade("websocket", &["Upgrade"], &[]).await, StatusCode::NO_CONTENT);
  for url in ["http://localhost:3210", "http://127.0.0.1:3210"] {
    assert_eq!(
      upgrade("websocket", &["Upgrade"], &[url.as_bytes()]).await,
      StatusCode::NO_CONTENT
    );
  }
}

#[tokio::test]
async fn checks_the_origin_only_for_websocket_upgrades() {
  let mut failures = Vec::new();
  let connection: &[&str] = &["Upgrade"];
  for (protocol, connections, expected) in [
    ("h2c", connection, StatusCode::NO_CONTENT),
    ("websocket", &[], StatusCode::NO_CONTENT),
    ("websocketx", connection, StatusCode::NO_CONTENT),
    ("WebSocket", &["keep-alive, Upgrade"], StatusCode::FORBIDDEN),
    ("h2c, websocket", connection, StatusCode::FORBIDDEN),
    ("websocket", &["keep-alive", "Upgrade"], StatusCode::FORBIDDEN),
    ("websocket", &["UPGRADE"], StatusCode::FORBIDDEN),
  ] {
    let actual = upgrade(protocol, connections, &[b"http://other.example:3210"]).await;
    if actual != expected {
      failures.push(format!(
        "Upgrade {protocol:?}, Connection {connections:?} got {actual}, expected {expected}"
      ));
    }
  }
  assert!(failures.is_empty(), "{}", failures.join("\n"));
}
