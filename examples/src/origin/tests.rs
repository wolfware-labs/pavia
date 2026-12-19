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
    "http://user@localhost:3210",
    "http://localhost:3210/",
    "http://localhost:3210/path",
    "http://localhost:3210?query",
    "http://localhost:3210#fragment",
    "http://LOCALHOST:3210",
    "http://localhost.:3210",
    "http://127.0.0.1.:3210",
    "blob:http://localhost:3210/id",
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
async fn limits_numeric_origins_to_the_bound_address_and_port() {
  for bound in ["[::1]:3210", "127.0.0.2:3210"] {
    let address = bound.parse().unwrap();
    for host in [
      "[::1]:3210",
      "[::1]:3211",
      "127.0.0.2:3210",
      "127.0.0.2:3211",
      "127.0.0.1:3210",
      "localhost:3211",
      "other.example:3210",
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
async fn allows_localhost_only_on_the_standard_ipv4_and_ipv6_listeners() {
  for (bound, expected) in [
    ("127.0.0.1:3210", StatusCode::NO_CONTENT),
    ("[::1]:3210", StatusCode::NO_CONTENT),
    ("127.0.0.2:3210", StatusCode::FORBIDDEN),
  ] {
    let address = bound.parse().unwrap();
    let origins: &[&[u8]] = &[b"http://localhost:3210"];
    assert_eq!(
      upgrade_on(address, "websocket", &["Upgrade"], origins).await,
      expected,
      "{bound}"
    );
  }
}

#[tokio::test]
async fn accepts_only_browser_origins_on_the_default_http_port() {
  let mut failures = Vec::new();
  for host in ["127.0.0.1", "[::1]"] {
    let address = format!("{host}:80").parse().unwrap();
    for name in [host, "localhost"] {
      for (suffix, expected) in [
        ("", StatusCode::NO_CONTENT),
        (":80", StatusCode::FORBIDDEN),
        (":3210", StatusCode::FORBIDDEN),
      ] {
        let origin = format!("http://{name}{suffix}");
        let actual = upgrade_on(address, "websocket", &["Upgrade"], &[origin.as_bytes()]).await;
        if actual != expected {
          failures.push(format!("{origin} on {address} got {actual}, expected {expected}"));
        }
      }
    }
  }
  assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn requires_the_port_on_nondefault_http_listeners() {
  for port in [3210, 443] {
    for host in ["127.0.0.1", "[::1]"] {
      let address = format!("{host}:{port}").parse().unwrap();
      for name in [host, "localhost"] {
        let bare = format!("http://{name}");
        let explicit = format!("{bare}:{port}");
        assert_eq!(
          upgrade_on(address, "websocket", &["Upgrade"], &[explicit.as_bytes()]).await,
          StatusCode::NO_CONTENT,
          "{explicit} on {address}"
        );
        assert_eq!(
          upgrade_on(address, "websocket", &["Upgrade"], &[bare.as_bytes()]).await,
          StatusCode::FORBIDDEN,
          "{bare} on {address}"
        );
      }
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
