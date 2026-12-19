use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use pavia_proto::session::ValidConfig;
use pavia_server::methods::MethodRegistry;
use pavia_server::websocket::{Config, Endpoint};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::{Page, bind, loopback, serve};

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
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
  assert_eq!(
    error.downcast::<std::io::Error>().unwrap().kind(),
    std::io::ErrorKind::InvalidInput
  );
}

fn upgrade_headers(origin: &str) -> String {
  format!(
    "Upgrade: websocket\r\nConnection: Upgrade\r\nOrigin: {origin}\r\n\
     Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: pavia.1\r\n"
  )
}

#[tokio::test]
async fn accepts_an_upgrade_from_the_bound_address() {
  let address = listen(Config::new("/rt", &ValidConfig::default())).await;
  let headers = upgrade_headers(&format!("http://{address}"));
  assert!(status(address, "/rt", &headers).await.starts_with("HTTP/1.1 101 "));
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
async fn serves_the_published_contract_with_early_data() {
  let manifest = pavia_server::manifest::manifest("sample", &MethodRegistry::new()).unwrap();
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
  let methods = MethodRegistry::new();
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
    let methods = MethodRegistry::new();
    super::check_manifest("sample", &methods, &stale, false);
  })
  .unwrap_err();
  assert!(panic.downcast_ref::<String>().unwrap().contains("is out of date"));
  assert_eq!(fs::read_to_string(stale).unwrap(), "stale");
}
