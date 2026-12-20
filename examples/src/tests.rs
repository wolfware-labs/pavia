use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use pavia_proto::session::ValidConfig;
use pavia_server::__private::{MethodEntry, register_client_method};
use pavia_server::auth::Permissive;
use pavia_server::service::Services;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::{Instant, timeout};

use super::{Page, bind, loopback, serve};

pub(super) const ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3210);

pub(super) fn page() -> Page {
  let dist = tempfile::tempdir().unwrap();
  let assets = dist.path().join("assets");
  fs::create_dir(&assets).unwrap();
  fs::write(dist.path().join("index.html"), "home").unwrap();
  fs::write(assets.join("main.js"), "script").unwrap();
  fs::write(assets.join("main.css"), "styles").unwrap();
  fs::write(assets.join("icon.svg"), "icon").unwrap();
  Page::load(dist.path()).unwrap()
}

async fn status(address: SocketAddr, path: &str, headers: &str) -> String {
  timeout(Duration::from_secs(5), async {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\n{headers}\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    BufReader::new(socket).lines().next_line().await.unwrap().unwrap()
  })
  .await
  .unwrap()
}

async fn listen(config: Config) -> SocketAddr {
  let listener = bind().await.unwrap();
  serve_on(listener, config)
}

fn serve_on(listener: TcpListener, config: Config) -> SocketAddr {
  let address = listener.local_addr().unwrap();
  tokio::spawn(serve(listener, Endpoint::new(config, |_| async {}), page()));
  address
}

#[tokio::test]
async fn binds_only_to_loopback() {
  assert!(bind().await.unwrap().local_addr().unwrap().ip().is_loopback());
}

#[test]
fn accepts_only_loopback_addresses() {
  for ip in ["127.0.0.1", "127.0.0.2", "::1"] {
    let address = SocketAddr::new(ip.parse().unwrap(), 3210);
    assert!(loopback(address).is_ok(), "{ip}");
  }
  for ip in ["0.0.0.0", "::", "192.0.2.1", "::ffff:127.0.0.1"] {
    let address = SocketAddr::new(ip.parse().unwrap(), 3210);
    assert!(loopback(address).is_err(), "{ip}");
  }
}

#[tokio::test]
async fn refuses_a_wildcard_listener() {
  let listener = TcpListener::bind("0.0.0.0:0").await.unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), |_| async {});
  let error = timeout(Duration::ZERO, serve(listener, endpoint, page()))
    .await
    .expect("the host started serving on every interface")
    .unwrap_err();
  assert!(error.to_string().contains("loopback"));
}

#[tokio::test]
async fn applies_the_endpoints_request_head_timeout() {
  let mut config = Config::new("/rt", &ValidConfig::default());
  config.header_read_timeout = Duration::from_millis(200);
  let mut socket = TcpStream::connect(listen(config).await).await.unwrap();
  let mut byte = [0];
  let read = timeout(Duration::from_secs(1), socket.read(&mut byte))
    .await
    .expect("idle connection stayed open");
  assert_eq!(read.unwrap(), 0);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reports_the_accept_error_after_listener_shutdown() {
  use std::os::fd::AsFd;

  let listener = bind().await.unwrap();
  let fd = listener.as_fd().try_clone_to_owned().unwrap();
  std::net::TcpStream::from(fd).shutdown(std::net::Shutdown::Both).unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), |_| async {});
  let error = timeout(Duration::from_secs(5), serve(listener, endpoint, page()))
    .await
    .unwrap()
    .unwrap_err();
  assert_eq!(error.downcast::<std::io::Error>().unwrap().kind(), ErrorKind::InvalidInput);
}

fn upgrade_headers(origin: &str) -> String {
  format!(
    "Upgrade: websocket\r\nConnection: Upgrade\r\nOrigin: {origin}\r\n\
     Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: pavia.1\r\n"
  )
}

async fn check_loopback_upgrade(listener: TcpListener) {
  let address = serve_on(listener, Config::new("/rt", &ValidConfig::default()));
  let headers = upgrade_headers(&format!("http://{address}"));
  let response = status(address, "/rt", &headers).await;
  assert!(response.starts_with("HTTP/1.1 101 "), "{address} got {response}");
}

#[tokio::test]
async fn the_example_session_closes_with_protocol_error_before_hello() {
  let listener = bind().await.unwrap();
  let address = listener.local_addr().unwrap();
  let methods = Arc::new(Services::new());
  let endpoint = super::endpoint("sample", Registry::new(), methods, Permissive).unwrap();
  tokio::spawn(serve(listener, endpoint, page()));

  timeout(Duration::from_secs(5), async {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let headers = upgrade_headers(&format!("http://{address}"));
    let request = format!("GET /rt HTTP/1.1\r\nHost: {address}\r\n{headers}\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
      head.push(socket.read_u8().await.unwrap());
    }
    assert!(head.starts_with(b"HTTP/1.1 101 "));

    let masked_empty_text = [0x81, 0x80, 1, 2, 3, 4];
    socket.write_all(&masked_empty_text).await.unwrap();
    assert_eq!(socket.read_u8().await.unwrap(), 0x82);
    let length = socket.read_u8().await.unwrap();
    assert!(length <= 125);
    let mut close = vec![0; usize::from(length)];
    socket.read_exact(&mut close).await.unwrap();
    assert!(close.starts_with(&[0, 7]));
    assert_eq!(socket.read_u8().await.unwrap(), 0x88);
    assert!((2..=125).contains(&socket.read_u8().await.unwrap()));
    assert_eq!(socket.read_u16().await.unwrap(), 4001);
  })
  .await
  .expect("the example session did not close");
}

#[tokio::test]
async fn accepts_an_upgrade_from_the_bound_address() {
  check_loopback_upgrade(bind().await.unwrap()).await;
}

async fn optional_listener(ip: IpAddr) -> Option<TcpListener> {
  match TcpListener::bind((ip, 0)).await {
    Ok(listener) => Some(listener),
    Err(error) if error.kind() == ErrorKind::AddrNotAvailable || (ip.is_ipv6() && TcpSocket::new_v6().is_err()) => {
      eprintln!("skipping upgrade on {ip}: {error}");
      None
    }
    Err(error) => panic!("could not bind {ip}: {error}"),
  }
}

#[tokio::test]
async fn accepts_an_upgrade_from_the_bound_ipv6_loopback() {
  if let Some(listener) = optional_listener(Ipv6Addr::LOCALHOST.into()).await {
    check_loopback_upgrade(listener).await;
  }
}

#[tokio::test]
async fn accepts_an_upgrade_from_an_alternate_ipv4_loopback() {
  if let Some(listener) = optional_listener([127, 0, 0, 2].into()).await {
    check_loopback_upgrade(listener).await;
  }
}

#[tokio::test]
async fn accepts_localhost_on_the_ipv6_listener_only_at_its_port() {
  let Some(listener) = optional_listener(Ipv6Addr::LOCALHOST.into()).await else {
    return;
  };
  let address = serve_on(listener, Config::new("/rt", &ValidConfig::default()));
  let port = address.port();
  for (origin, expected) in [
    (format!("http://localhost:{port}"), "HTTP/1.1 101 "),
    (format!("http://localhost:{}", port - 1), "HTTP/1.1 403 "),
    (format!("http://other.example:{port}"), "HTTP/1.1 403 "),
    (format!("https://localhost:{port}"), "HTTP/1.1 403 "),
  ] {
    let response = status(address, "/rt", &upgrade_headers(&origin)).await;
    assert!(response.starts_with(expected), "{origin} on {address} got {response}");
  }
}

#[tokio::test]
async fn refuses_the_ipv6_literal_on_the_ipv4_listener() {
  let address = listen(Config::new("/rt", &ValidConfig::default())).await;
  let headers = upgrade_headers(&format!("http://[::1]:{}", address.port()));
  let response = status(address, "/rt", &headers).await;
  assert!(response.starts_with("HTTP/1.1 403 "), "{address} got {response}");
}

#[tokio::test]
async fn serves_the_page_with_or_without_early_data() {
  let address = listen(Config::new("/rt", &ValidConfig::default())).await;
  for headers in ["", "Early-Data: 1\r\n"] {
    let response = status(address, "/", headers).await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{headers:?} got {response}");
  }
}

#[tokio::test]
async fn serves_the_registered_example_contract() {
  let mut methods = Services::new();
  register_client_method(&mut methods, "sample/update", MethodEntry::notify(()).param::<u32>("value")).unwrap();
  let methods = Arc::new(methods);
  let endpoint = super::endpoint("sample", Registry::new(), Arc::clone(&methods), Permissive).unwrap();
  let request = Request::get("/rt/.well-known/pavia/contract").body(()).unwrap();
  let response = endpoint.respond(request, Instant::now(), None);
  assert_eq!(response.status(), StatusCode::OK);
  let expected = pavia_server::manifest::render("sample", &methods).unwrap();
  let body = to_bytes(Body::new(response.into_body()), expected.len()).await.unwrap();
  assert_eq!(body, expected);
}

#[tokio::test]
async fn serves_the_published_contract_with_early_data() {
  let manifest = pavia_server::manifest::manifest("sample", &Services::new()).unwrap();
  let config = Config::new("/rt", &ValidConfig::default()).with_manifest(&manifest).unwrap();
  let address = listen(config).await;
  let response = status(address, "/rt/.well-known/pavia/contract", "Early-Data: 1\r\n").await;
  assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
}

#[tokio::test]
async fn refuses_early_data_before_checking_a_foreign_origin() {
  let address = listen(Config::new("/rt", &ValidConfig::default())).await;
  let foreign = upgrade_headers("http://other.example");
  for value in ["1", "0"] {
    let early = format!("{foreign}Early-Data: {value}\r\n");
    let response = status(address, "/rt", &early).await;
    assert!(response.starts_with("HTTP/1.1 425 "), "Early-Data: {value} got {response}");
  }
  let retry = status(address, "/rt", &foreign).await;
  assert!(retry.starts_with("HTTP/1.1 403 "), "{retry}");
}

#[tokio::test]
async fn runs_until_stopped_with_a_valid_build_directory() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), "home").unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), |_| async {});
  assert!(
    timeout(Duration::from_millis(50), super::run(endpoint, dir.path()))
      .await
      .is_err()
  );
}

#[tokio::test]
async fn reports_the_missing_page_directory_before_listening() {
  let dir = tempfile::tempdir().unwrap();
  let missing = dir.path().join("missing");
  let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), |_| async {});
  let error = timeout(Duration::from_secs(5), super::run(endpoint, &missing))
    .await
    .unwrap()
    .unwrap_err();
  assert!(error.to_string().contains(missing.to_str().unwrap()));
}

#[test]
fn updates_a_stale_manifest_when_requested() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  fs::write(&path, "stale").unwrap();
  let methods = Services::new();
  super::check_manifest("sample", &methods, &path, true);
  assert_eq!(
    fs::read_to_string(path).unwrap(),
    pavia_server::manifest::render("sample", &methods).unwrap()
  );
}

#[test]
fn refuses_a_stale_manifest_without_overwriting_it() {
  let dir = tempfile::tempdir().unwrap();
  let stale = dir.path().join("manifest.json");
  fs::write(&stale, "stale").unwrap();
  let panic = std::panic::catch_unwind(|| {
    let methods = Services::new();
    super::check_manifest("sample", &methods, &stale, false);
  })
  .unwrap_err();
  assert!(panic.downcast_ref::<String>().unwrap().contains("is out of date"));
  assert_eq!(fs::read_to_string(stale).unwrap(), "stale");
}
