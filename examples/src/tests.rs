use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use pavia_proto::session::ValidConfig;
use pavia_server::websocket::{Config, Endpoint};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::{Origins, Page, app};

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

#[tokio::test]
async fn guards_upgrades_but_preserves_the_endpoints_early_data_refusal() {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  let config = Config::new("/rt", &ValidConfig::default());
  let head_timeout = config.header_read_timeout;
  let pavia = pavia_axum::router(Endpoint::new(config, |_| async {}));
  let router = app(pavia, page(), &Origins::new(address.port()));
  tokio::spawn(pavia_axum::serve(listener, router, head_timeout));
  let foreign = "Upgrade: websocket\r\nConnection: Upgrade\r\nOrigin: http://other.example\r\n";
  assert!(status(address, "/", "").await.starts_with("HTTP/1.1 200 "));
  assert!(status(address, "/rt", foreign).await.starts_with("HTTP/1.1 403 "));
  let early = format!("{foreign}Early-Data: 1\r\n");
  assert!(status(address, "/rt", &early).await.starts_with("HTTP/1.1 425 "));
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
