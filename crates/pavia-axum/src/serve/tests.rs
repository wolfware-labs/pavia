#[cfg(unix)]
#[path = "../../tests/support/log.rs"]
mod log;

use std::io::{Error, ErrorKind};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::middleware::map_response;
use axum::response::Response;
use axum::routing::get;
use futures_util::StreamExt;
use pavia_contract::manifest::Manifest;
use pavia_proto::registry::CloseCode;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::MethodRegistry;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, SUBPROTOCOL};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::Peer;

use super::{AcceptAction, accept, accept_action, connection};

#[test]
fn skips_connection_errors() {
  for kind in [
    ErrorKind::ConnectionAborted,
    ErrorKind::ConnectionReset,
    ErrorKind::ConnectionRefused,
  ] {
    assert_eq!(accept_action(&Error::from(kind)), AcceptAction::Skip);
  }
}

#[cfg(unix)]
#[test]
fn waits_for_resources() {
  for code in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
    assert_eq!(accept_action(&Error::from_raw_os_error(code)), AcceptAction::Wait);
  }
}

#[test]
fn returns_other_accept_errors() {
  for kind in [ErrorKind::InvalidInput, ErrorKind::PermissionDenied] {
    assert_eq!(accept_action(&Error::from(kind)), AcceptAction::Return);
  }
  #[cfg(unix)]
  assert_eq!(accept_action(&Error::from_raw_os_error(libc::EBADF)), AcceptAction::Return);
}

#[tokio::test(start_paused = true)]
async fn retries_a_connection_error_without_delay() {
  let mut attempts = [Err(Error::from(ErrorKind::ConnectionReset)), Ok(())].into_iter();
  let start = tokio::time::Instant::now();
  accept(|| std::future::ready(attempts.next().unwrap())).await.unwrap();
  assert_eq!(start.elapsed(), Duration::ZERO);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn waits_on_each_resource_error_and_logs_once_per_burst() {
  let (log, _guard) = log::capture_log();
  for burst in 1..=2 {
    let mut attempts = [
      Err(Error::from_raw_os_error(libc::EMFILE)),
      Err(Error::from_raw_os_error(libc::ENOBUFS)),
      Ok(()),
    ]
    .into_iter();
    let start = tokio::time::Instant::now();
    let mut times = Vec::new();
    accept(|| {
      times.push(start.elapsed());
      std::future::ready(attempts.next().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(times, [Duration::ZERO, Duration::from_secs(1), Duration::from_secs(2)]);
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert_eq!(
      text
        .lines()
        .filter(|line| line.contains("ERROR") && line.contains("accept failed, retrying"))
        .count(),
      burst,
      "{text}"
    );
  }
}

const GRACE: Duration = Duration::from_secs(1);
const HEAD_TIMEOUT: Duration = Duration::from_secs(60);
const GET: &str = "GET /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: localhost\r\n\r\n";
const UPGRADE: &str = concat!(
  "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
  "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
  "Sec-WebSocket-Protocol: pavia.1\r\n\r\n",
);

fn http_limits(timeout: u64, grace: u64) -> Config {
  let mut config = pavia_proto::session::Config::default();
  config.handshake_timeout = Duration::from_secs(timeout);
  config.slow_consumer_grace = Duration::from_secs(grace);
  Config::new("/rt", &config.validate().unwrap())
}

fn endpoint(config: Config) -> Router {
  let endpoint = Endpoint::new(config, |transport| async move {
    pavia_server::session::run(
      transport,
      &Registry::new(),
      &MethodRegistry::new(),
      &Permissive,
      &Arc::new(AllowAll),
    )
    .await;
  });
  crate::router(endpoint)
}

fn app(config: Config) -> Router {
  endpoint(config).route("/app", get(|| async { "x".repeat(1 << 20) }))
}

fn published(timeout: u64) -> (Router, String) {
  let manifest = Manifest::new("test").docs("x".repeat(1 << 20));
  let config = http_limits(timeout, 1).with_manifest(&manifest).unwrap();
  (app(config), manifest.render().unwrap())
}

async fn mounted(app: Router, capacity: usize) -> (DuplexStream, JoinHandle<()>) {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let (accepted, client) = tokio::join!(listener.accept(), TcpStream::connect(listener.local_addr().unwrap()));
  let _client = client.unwrap();
  let peer = Peer::from_tcp(&accepted.unwrap().0).unwrap();
  let (client, io) = tokio::io::duplex(capacity);
  (client, tokio::spawn(connection(io, peer, app, HEAD_TIMEOUT)))
}

async fn read_head(client: &mut DuplexStream) -> String {
  let mut head = Vec::new();
  while !head.ends_with(b"\r\n\r\n") {
    head.push(client.read_u8().await.unwrap());
  }
  String::from_utf8(head).unwrap()
}

async fn read_ok(client: &mut DuplexStream, expected: &str, pace: Duration) {
  let head = read_head(client).await;
  assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
  assert!(head.contains(&format!("\r\ncontent-length: {}\r\n", expected.len())));
  let mut body = vec![0; expected.len()];
  for chunk in body.chunks_mut(4096) {
    client.read_exact(chunk).await.unwrap();
    if !pace.is_zero() {
      tokio::time::sleep(pace).await;
    }
  }
  assert_eq!(body, expected.as_bytes());
}

async fn stalled(task: JoinHandle<()>, started: Instant) -> Duration {
  timeout(GRACE * 8, task).await.expect("a stalled write must end").unwrap();
  started.elapsed()
}

#[tokio::test(start_paused = true)]
async fn ends_a_mounted_contract_answer_whose_reader_stops() {
  let (app, expected) = published(30);
  let (mut client, task) = mounted(app.clone(), 4096).await;
  let started = Instant::now();
  let close = GET.replace("Host:", "Connection: close\r\nHost:");
  client.write_all(close.as_bytes()).await.unwrap();
  assert_eq!(stalled(task, started).await, GRACE);

  let (mut client, task) = mounted(app, 4096).await;
  let started = Instant::now();
  client.write_all(GET.repeat(2).as_bytes()).await.unwrap();
  read_ok(&mut client, &expected, Duration::ZERO).await;
  assert_eq!(stalled(task, started).await, GRACE);
}

#[tokio::test(start_paused = true)]
async fn bounds_bodiless_pavia_answers_on_a_stopped_reader() {
  let (app, _) = published(30);
  let close = GET.replace("Host:", "Connection: close\r\nHost:");
  let mut failed = Vec::new();
  for (request, status) in [
    (close.replacen("GET", "HEAD", 1), "HTTP/1.1 200 OK\r\n"),
    (
      close.replace("Host:", "If-None-Match: *\r\nHost:"),
      "HTTP/1.1 304 Not Modified\r\n",
    ),
    (
      close.replace("/.well-known/pavia/contract", ""),
      "HTTP/1.1 426 Upgrade Required\r\n",
    ),
  ] {
    let (mut client, task) = mounted(app.clone(), 16).await;
    client.write_all(request.as_bytes()).await.unwrap();
    let mut line = vec![0; status.len()];
    client.read_exact(&mut line).await.unwrap();
    assert_eq!(line, status.as_bytes());
    let elapsed = tokio::spawn(stalled(task, Instant::now())).await;
    if !matches!(elapsed, Ok(duration) if duration == GRACE) {
      failed.push(status);
    }
  }
  assert!(failed.is_empty(), "wrong write deadline for {failed:?}");
}

#[tokio::test(start_paused = true)]
async fn bounds_a_pavia_answer_that_middleware_rebuilds() {
  let (app, _) = published(30);
  let close = GET.replace("Host:", "Connection: close\r\nHost:");
  for pause in [false, true] {
    let rebuild = map_response(move |response: Response| async move {
      let (parts, body) = response.into_parts();
      let bytes = to_bytes(body, usize::MAX).await.unwrap();
      if pause {
        tokio::task::yield_now().await;
      }
      Response::from_parts(parts, Body::from(bytes))
    });
    let (mut client, task) = mounted(app.clone().layer(rebuild), 4096).await;
    let started = Instant::now();
    client.write_all(close.as_bytes()).await.unwrap();
    assert_eq!(stalled(task, started).await, GRACE);
  }
}

#[tokio::test(start_paused = true)]
async fn ends_a_mounted_upgrade_whose_reader_stops_before_the_101() {
  for (capacity, prefix) in [(64, String::new()), (320, GET.repeat(3))] {
    let (mut client, task) = mounted(app(http_limits(30, 1)), capacity).await;
    let started = Instant::now();
    client.write_all(format!("{prefix}{UPGRADE}").as_bytes()).await.unwrap();
    assert_eq!(stalled(task, started).await, GRACE);
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    assert!(response.contains("HTTP/1.1 101 Switching Protocols"));
    assert_eq!(
      response.matches("404 Not Found").count(),
      if prefix.is_empty() { 0 } else { 3 }
    );
  }
}

#[tokio::test(start_paused = true)]
async fn caps_a_mounted_101_at_the_handshake_deadline() {
  for (limit, grace, delay) in [(1, 5, 0), (3, 2, 2)] {
    let (mut client, task) = mounted(app(http_limits(limit, grace)), 64).await;
    let started = Instant::now();
    let (first, rest) = UPGRADE.as_bytes().split_at(40);
    client.write_all(first).await.unwrap();
    if delay > 0 {
      tokio::time::sleep(Duration::from_secs(delay)).await;
    }
    client.write_all(rest).await.unwrap();
    assert_eq!(stalled(task, started).await, Duration::from_secs(limit));
  }
}

#[tokio::test(start_paused = true)]
async fn serves_a_mounted_contract_reader_that_keeps_up() {
  let (app, expected) = published(30);
  let (mut client, task) = mounted(app, 4096).await;
  for _ in 0..2 {
    client.write_all(GET.as_bytes()).await.unwrap();
    read_ok(&mut client, &expected, Duration::from_millis(2)).await;
    tokio::time::sleep(GRACE * 2).await;
  }
  let started = Instant::now();
  client.write_all(GET.as_bytes()).await.unwrap();
  assert_eq!(stalled(task, started).await, GRACE);
}

#[tokio::test(start_paused = true)]
async fn upgrades_late_and_then_times_out_the_handshake() {
  let (app, expected) = published(1);
  let (mut client, task) = mounted(app, 4096).await;
  for _ in 0..2 {
    client.write_all(GET.as_bytes()).await.unwrap();
    read_ok(&mut client, &expected, Duration::ZERO).await;
    tokio::time::sleep(GRACE).await;
  }
  let mut request = "ws://localhost/rt".into_client_request().unwrap();
  request
    .headers_mut()
    .insert(hyper::header::SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL.parse().unwrap());
  let (mut socket, response) = client_async(request, client).await.unwrap();
  assert_eq!(response.status(), hyper::StatusCode::SWITCHING_PROTOCOLS);
  task.await.unwrap();
  let close = timeout(GRACE, async {
    loop {
      if let Message::Close(Some(frame)) = socket.next().await.unwrap().unwrap() {
        break frame;
      }
    }
  })
  .await
  .unwrap();
  assert_eq!(u16::from(close.code), 4000 + u16::from(CloseCode::HandshakeTimeout));
}

const GET_APP: &str = "GET /app HTTP/1.1\r\nHost: localhost\r\n\r\n";

#[tokio::test(start_paused = true)]
async fn keeps_a_steady_app_answer_after_a_pavia_answer() {
  let (app, expected) = published(30);
  let (mut client, task) = mounted(app, 4096).await;
  client.write_all(GET.as_bytes()).await.unwrap();
  read_ok(&mut client, &expected, Duration::ZERO).await;
  let started = Instant::now();
  client.write_all(GET_APP.as_bytes()).await.unwrap();
  read_ok(&mut client, &"x".repeat(1 << 20), Duration::from_millis(10)).await;
  assert_eq!(started.elapsed(), Duration::from_millis(2560));
  drop(client);
  task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn leaves_a_stalled_app_answer_unbounded() {
  let (app, expected) = published(30);
  for after_contract in [false, true] {
    let (mut client, mut task) = mounted(app.clone(), 4096).await;
    if after_contract {
      client.write_all(GET.as_bytes()).await.unwrap();
      read_ok(&mut client, &expected, Duration::ZERO).await;
    }
    client.write_all(GET_APP.as_bytes()).await.unwrap();
    assert!(timeout(GRACE * 3, &mut task).await.is_err());
    drop(client);
    task.await.unwrap();
  }
}

#[tokio::test(start_paused = true)]
async fn bounds_a_pavia_answer_pipelined_after_an_app_answer() {
  let (app, _) = published(30);
  let (mut client, task) = mounted(app, 4096).await;
  client.write_all(format!("{GET_APP}{GET}").as_bytes()).await.unwrap();
  read_ok(&mut client, &"x".repeat(1 << 20), Duration::ZERO).await;
  assert_eq!(stalled(task, Instant::now()).await, GRACE);
}

#[tokio::test(start_paused = true)]
async fn bounds_each_pavia_answer_by_its_own_endpoint() {
  let manifest = Manifest::new("test").docs("x".repeat(1 << 20));
  let route = |path: &str, grace| {
    let mut config = http_limits(30, grace);
    config.path = path.to_owned();
    endpoint(config.with_manifest(&manifest).unwrap())
  };
  let app = route("/a", 5).merge(route("/b", 1));
  let (mut client, task) = mounted(app, 4096).await;
  client.write_all(GET.replace("/rt", "/a").as_bytes()).await.unwrap();
  read_ok(&mut client, &manifest.render().unwrap(), Duration::ZERO).await;
  let started = Instant::now();
  client.write_all(GET.replace("/rt", "/b").as_bytes()).await.unwrap();
  assert_eq!(stalled(task, started).await, GRACE);
}

#[tokio::test(start_paused = true)]
async fn releases_an_app_upgrade() {
  let (app, expected) = published(30);
  let (tx, mut rx) = tokio::sync::mpsc::channel(1);
  let upgrade = get(move |request: axum::extract::Request| async move {
    let upgrade = hyper::upgrade::on(request);
    let writer = tokio::spawn(async move {
      let mut io = hyper_util::rt::TokioIo::new(upgrade.await.unwrap());
      io.write_all(&vec![b'x'; 1 << 20]).await
    });
    tx.send(writer).await.unwrap();
    hyper::Response::builder()
      .status(hyper::StatusCode::SWITCHING_PROTOCOLS)
      .header("connection", "upgrade")
      .header("upgrade", "test")
      .body(axum::body::Body::empty())
      .unwrap()
  });
  let (mut client, task) = mounted(app.route("/upgrade", upgrade), 4096).await;
  client.write_all(GET.as_bytes()).await.unwrap();
  read_ok(&mut client, &expected, Duration::ZERO).await;
  client
    .write_all(b"GET /upgrade HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: test\r\n\r\n")
    .await
    .unwrap();
  assert!(
    read_head(&mut client)
      .await
      .starts_with("HTTP/1.1 101 Switching Protocols\r\n")
  );
  task.await.unwrap();
  let writer = rx.recv().await.unwrap();
  tokio::time::sleep(GRACE * 3).await;
  assert!(!writer.is_finished());
  let mut body = Vec::new();
  timeout(GRACE, client.read_to_end(&mut body)).await.unwrap().unwrap();
  writer.await.unwrap().unwrap();
  assert_eq!(body, vec![b'x'; 1 << 20]);
}
