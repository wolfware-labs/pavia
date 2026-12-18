use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::{Router, routing::get};
use tower::ServiceExt;

use crate::{Origins, app, tests::page};

async fn upgrade(protocol: &str, connections: &[&str], origins: &[&[u8]]) -> StatusCode {
  let endpoint = Router::new().route("/rt", get(|| async { StatusCode::NO_CONTENT }));
  let router = app(endpoint, page(), &Origins::new(3210));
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
async fn rejects_every_origin_outside_the_two_loopback_urls() {
  for origin in [
    "http://other.example:3210",
    "http://127.0.0.1:3211",
    "https://localhost:3210",
    "http://localhost:3210/",
    "http://[::1]:3210",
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
