use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use pavia_examples::{EndpointParts, Page, serve};
use pavia_server::service::Services;
use pavia_server::websocket::Transport;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

pub(super) async fn listen<H, F>(name: &str, endpoint: EndpointParts<H>) -> SocketAddr
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), name).unwrap();
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(serve(listener, endpoint, Page::load(dir.path()).unwrap()));
  address
}

pub(super) async fn assert_contract<H, F>(name: &str, endpoint: EndpointParts<H>, methods: &Services)
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let address = listen(name, endpoint).await;
  let response = timeout(Duration::from_secs(5), async {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!("GET /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).await.unwrap();
    response
  })
  .await
  .unwrap();
  assert!(response.starts_with("HTTP/1.1 200 "));
  let (_, body) = response.split_once("\r\n\r\n").unwrap();
  let committed = fs::read_to_string(
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
      .join(name)
      .join("manifest.json"),
  )
  .unwrap();
  assert_eq!(body, committed);
  assert_eq!(body, pavia_server::manifest::render(name, methods).unwrap());
  assert_eq!(
    pavia_contract::manifest::Manifest::read(&committed)
      .unwrap()
      .fingerprint()
      .unwrap(),
    pavia_server::manifest::fingerprint(name, methods).unwrap().bytes()
  );
}
