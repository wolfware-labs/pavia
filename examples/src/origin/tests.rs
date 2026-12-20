use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Duration;

use axum::http::StatusCode;
use pavia_proto::session::ValidConfig;
use pavia_server::websocket::{Config, Endpoint};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::tests::ADDRESS;

async fn upgrade(protocol: &str, connections: &[&str], origins: &[&[u8]]) -> StatusCode {
  upgrade_on(ADDRESS, protocol, connections, origins).await
}

async fn upgrade_on(address: SocketAddr, protocol: &str, connections: &[&str], origins: &[&[u8]]) -> StatusCode {
  let config = Config::new("/rt", &ValidConfig::default()).with_origins(super::for_listener(address).unwrap());
  let endpoint = Endpoint::new(config, |_| async {});
  let (mut client, server) = tokio::io::duplex(4096);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await.unwrap() });
  let mut request = format!(
    "GET /rt HTTP/1.1\r\nHost: {address}\r\nUpgrade: {protocol}\r\n\
     Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: pavia.1\r\n"
  )
  .into_bytes();
  for connection in connections {
    request.extend_from_slice(format!("Connection: {connection}\r\n").as_bytes());
  }
  for origin in origins {
    request.extend_from_slice(b"Origin: ");
    request.extend_from_slice(origin);
    request.extend_from_slice(b"\r\n");
  }
  request.extend_from_slice(b"\r\n");
  client.write_all(&request).await.unwrap();
  let mut line = String::new();
  tokio::time::timeout(Duration::from_secs(5), BufReader::new(client).read_line(&mut line))
    .await
    .unwrap()
    .unwrap();
  line.split_ascii_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn drops_the_scope_id_from_ipv6_origins() {
  let address = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 3210, 0, 3));
  for (origin, expected) in [
    ("http://[::1]:3210", StatusCode::SWITCHING_PROTOCOLS),
    ("http://[::1%3]:3210", StatusCode::FORBIDDEN),
  ] {
    assert_eq!(
      upgrade_on(address, "websocket", &["Upgrade"], &[origin.as_bytes()]).await,
      expected
    );
  }
}

#[test]
fn rejects_surrounding_spaces_before_http_parsing() {
  let policy = super::for_listener(ADDRESS).unwrap();
  assert!(!policy.allows([b" http://localhost:3210 ".as_slice()]));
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
    "http://localhost.:3210",
    "http://127.0.0.1.:3210",
    "blob:http://localhost:3210/id",
    "http://[::1]:3210",
    "http://127.0.0.2:3210",
    "http://local host:3210",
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
        StatusCode::SWITCHING_PROTOCOLS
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
    ("127.0.0.1:3210", StatusCode::SWITCHING_PROTOCOLS),
    ("[::1]:3210", StatusCode::SWITCHING_PROTOCOLS),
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
        ("", StatusCode::SWITCHING_PROTOCOLS),
        (":80", StatusCode::SWITCHING_PROTOCOLS),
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
          StatusCode::SWITCHING_PROTOCOLS,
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
  assert_eq!(upgrade("websocket", &["Upgrade"], &[]).await, StatusCode::SWITCHING_PROTOCOLS);
  for url in ["http://localhost:3210", "http://LOCALHOST:3210", "http://127.0.0.1:3210"] {
    assert_eq!(
      upgrade("websocket", &["Upgrade"], &[url.as_bytes()]).await,
      StatusCode::SWITCHING_PROTOCOLS
    );
  }
}

#[tokio::test]
async fn checks_the_origin_only_for_websocket_upgrades() {
  let mut failures = Vec::new();
  let connection: &[&str] = &["Upgrade"];
  for (protocol, connections, expected) in [
    ("h2c", connection, StatusCode::UPGRADE_REQUIRED),
    ("websocket", &[], StatusCode::UPGRADE_REQUIRED),
    ("websocketx", connection, StatusCode::UPGRADE_REQUIRED),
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
