use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use http_body_util::{BodyExt, Either, Full};
use hyper::body::Body;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, StatusCode, Version};
use pavia_contract::manifest::{Manifest, Service};
use pavia_proto::contract::Fingerprint;
use pavia_proto::registry::CloseCode;
use pavia_proto::session::ValidConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode as WsCloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{WebSocketStream, client_async};

use super::{Config, Endpoint, Handover, Received, SUBPROTOCOL, Transport, is_key};
use crate::auth::{AllowAll, Permissive};
use crate::methods::MethodEntry;
use crate::origin::AllowedOrigins;
use crate::service::Services;
use crate::test_support::{
  EXPECT_WITHIN, floor_frame, has_ws_close, masked_frame, masked_header, send, serve_on_loopback, upgrade_raw, upgrade_request,
  upgraded,
};

const PATH: &str = "/rt";

#[test]
fn serving_endpoint_debug_names_its_handler() {
  let config = Config::new(PATH, &ValidConfig::default());
  let endpoint = Endpoint::serving(config, Services::new(), Permissive, AllowAll);
  assert!(format!("{endpoint:?}").contains("Serving"));
}

#[test]
fn serving_keeps_the_complete_declarations_and_releases_the_service_on_drop() {
  use super::Serving;

  #[crate::service::service(crate = "crate")]
  trait Counter {
    async fn count(&self) -> u32;
  }

  impl Counter for u32 {
    async fn count(&self) -> u32 {
      *self
    }
  }

  #[crate::service::client(crate = "crate")]
  trait Events {
    #[pavia(notify)]
    fn tick(value: u32);
    fn confirm() -> bool;
  }

  let state = Arc::new(12_u32);
  let weak = Arc::downgrade(&state);
  let mut services = Services::new();
  services.add(CounterService::from(state)).unwrap().add(EventsClient).unwrap();
  let declarations = Arc::clone(services.registry.client_declarations());
  let config = Config::new(PATH, &ValidConfig::default());
  assert_eq!(config.max_groups, crate::sessions::DEFAULT_MAX_GROUPS);
  let endpoint: Endpoint<Serving> = Endpoint::serving(config, services, Permissive, AllowAll);
  let stored = endpoint.clone();
  drop(endpoint);
  assert!(weak.upgrade().is_some());
  let context = stored.context().clone();
  assert_eq!(context.delivery().client.len(), 2);
  assert!(Arc::ptr_eq(&context.delivery().client, &declarations));
  drop(stored);
  assert!(weak.upgrade().is_none());
}

async fn session(mut transport: Transport) {
  while let Some(Ok(received)) = transport.recv().await {
    let sent = match received {
      Received::Binary(message) if message == "close" => {
        let _ = transport.close(CloseCode::ProtocolError, "bye").await;
        return;
      }
      Received::Binary(message) if message == "long" => {
        let _ = transport.close(CloseCode::Internal, &"é".repeat(100)).await;
        return;
      }
      Received::Binary(message) => transport.send(message).await,
      Received::Text => transport.send(Bytes::from_static(b"text")).await,
      Received::TooLarge => {
        let _ = transport.close(CloseCode::ProtocolError, "").await;
        transport.linger().await;
        return;
      }
    };
    if sent.is_err() {
      return;
    }
  }
}

async fn echo_twice(mut transport: Transport) {
  while let Some(Ok(received)) = transport.recv().await {
    if let Received::Binary(message) = received
      && (transport.send(message.clone()).await.is_err() || transport.send(message).await.is_err())
    {
      return;
    }
  }
}

type Session = Pin<Box<dyn Future<Output = ()> + Send>>;

fn endpoint() -> Endpoint<fn(Transport) -> Session> {
  Endpoint::new(Config::new(PATH, &ValidConfig::default()), |transport| {
    Box::pin(session(transport))
  })
}

async fn listen() -> SocketAddr {
  serve_on_loopback(endpoint()).await
}

async fn upgrade<S>(io: S, path: &str, offers: &[&str]) -> Result<(WebSocketStream<S>, Response), tungstenite::Error>
where
  S: AsyncRead + AsyncWrite + Unpin,
{
  let mut request = format!("ws://localhost{path}").into_client_request().unwrap();
  for offer in offers {
    request
      .headers_mut()
      .append(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_str(offer).unwrap());
  }
  tokio::time::timeout(EXPECT_WITHIN, client_async(request, io))
    .await
    .expect("the server never answered the upgrade")
}

async fn upgrade_tcp(offers: &[&str]) -> Result<(WebSocketStream<TcpStream>, Response), tungstenite::Error> {
  let stream = TcpStream::connect(listen().await).await.unwrap();
  upgrade(stream, PATH, offers).await
}

fn refused(result: Result<(WebSocketStream<TcpStream>, Response), tungstenite::Error>) -> StatusCode {
  match result {
    Err(tungstenite::Error::Http(response)) => response.status(),
    Err(error) => panic!("expected an HTTP refusal, got {error}"),
    Ok((_, response)) => panic!("expected a refusal, got {}", response.status()),
  }
}

fn selected(response: &Response) -> Vec<&str> {
  response
    .headers()
    .get_all(header::SEC_WEBSOCKET_PROTOCOL)
    .iter()
    .map(|value| value.to_str().unwrap())
    .collect()
}

async fn raw(request: &str) -> String {
  let mut stream = TcpStream::connect(listen().await).await.unwrap();
  head(&mut stream, request).await
}

async fn answer_to_upgrade(headers: &str) -> String {
  raw(&upgrade_request(headers)).await
}

async fn head<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, request: &str) -> String {
  head_bytes(stream, request.as_bytes()).await
}

async fn head_bytes<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, request: &[u8]) -> String {
  stream.write_all(request).await.unwrap();
  let response = tokio::time::timeout(EXPECT_WITHIN, async {
    let mut response = Vec::new();
    while !response.ends_with(b"\r\n\r\n") {
      response.push(stream.read_u8().await.unwrap());
    }
    response
  })
  .await
  .expect("the server never finished the response headers");
  String::from_utf8(response).unwrap()
}

#[tokio::test]
async fn refuses_a_foreign_origin_by_default() {
  let response = answer_to_upgrade("Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://evil.example\r\n").await;
  assert!(response.starts_with("HTTP/1.1 403 "), "{response}");
  assert!(
    response.to_ascii_lowercase().contains("\r\nconnection: close\r\n"),
    "{response}"
  );
  assert!(!response.contains("101 Switching Protocols"));
}

#[tokio::test]
async fn refuses_a_foreign_origin_before_the_version_key_and_protocol_checks() {
  let foreign = "Origin: https://evil.example\r\n";
  let valid = upgrade_request(&format!("{foreign}Sec-WebSocket-Protocol: pavia.1\r\n"));
  for (request, expected) in [
    (valid.replace("Version: 13", "Version: 12"), 403),
    (valid.replace("dGhlIHNhbXBsZSBub25jZQ==", "invalid"), 403),
    (upgrade_request(foreign), 403),
    (upgrade_request(&format!("{foreign}Early-Data: 1\r\n")), 425),
    (valid.replace("GET /rt ", "GET /other "), 404),
    (format!("GET /rt HTTP/1.1\r\nHost: localhost\r\n{foreign}\r\n"), 426),
  ] {
    let response = raw(&request).await;
    assert!(
      response.starts_with(&format!("HTTP/1.1 {expected} ")),
      "{request}: {response}"
    );
  }
  let (response, _) = fetch(&mut connection(published(&manifest())), CONTRACT, foreign).await;
  assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
}

#[tokio::test]
async fn closes_after_an_origin_refusal_without_reading_pipelined_frames() {
  let (started, mut seen) = mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |_| {
    started.try_send(()).unwrap();
    async {}
  });
  let (mut client, server) = tokio::io::duplex(4096);
  let mut request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://foreign.example\r\n").into_bytes();
  request.extend(masked_frame(0x82, b"pipelined"));
  client.write_all(&request).await.unwrap();
  let mut response = String::new();
  tokio::time::timeout(EXPECT_WITHIN, async {
    endpoint.serve_connection(server, None).await.unwrap();
    client.read_to_string(&mut response).await.unwrap();
  })
  .await
  .unwrap();
  assert!(response.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{response}");
  assert_eq!(response.matches("HTTP/1.1").count(), 1);
  assert!(!response.contains("foreign.example"));
  assert!(!response.contains("101 Switching Protocols"));
  assert!(response.ends_with("\r\n\r\n"));
  assert_eq!(seen.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn refuses_non_utf8_origin_bytes() {
  let mut request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://app.example!\r\n").into_bytes();
  let index = request.iter().position(|byte| *byte == b'!').unwrap();
  request[index] = 0xff;
  let mut stream = TcpStream::connect(listen().await).await.unwrap();
  let response = head_bytes(&mut stream, &request).await;
  assert!(response.starts_with("HTTP/1.1 403 "), "{response}");
}

#[tokio::test]
async fn keeps_an_origin_policy_on_its_own_config_clone() {
  let original = Config::new(PATH, &ValidConfig::default());
  let allowed = AllowedOrigins::new(["https://app.example"]).unwrap();
  let configured = original.clone().with_origins(allowed);
  let request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://app.example\r\n");
  for (config, expected) in [(configured, 101), (original, 403)] {
    let response = head(&mut connection(config), &request).await;
    assert!(response.starts_with(&format!("HTTP/1.1 {expected} ")), "{response}");
  }
}

#[tokio::test]
async fn keeps_an_origin_policy_on_its_own_endpoint_clone() {
  let original = endpoint();
  let allowed = AllowedOrigins::new(["https://app.example"]).unwrap();
  let configured = original.clone().with_origins(allowed);
  let request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://app.example\r\n");
  for (endpoint, expected) in [(configured, 101), (original, 403)] {
    let (mut client, server) = tokio::io::duplex(4096);
    tokio::spawn(async move { endpoint.serve_connection(server, None).await.unwrap() });
    let response = head(&mut client, &request).await;
    assert!(response.starts_with(&format!("HTTP/1.1 {expected} ")), "{response}");
  }
}

#[tokio::test]
async fn matches_the_upgrade_vectors() {
  let mut ran = 0;
  for path in pavia_vectors::files("upgrades") {
    let group = pavia_vectors::load(&path);
    for case in group["cases"].as_array().unwrap() {
      let id = case["id"].as_str().unwrap();
      match case["binding"].as_str().unwrap() {
        "wt" => continue,
        "ws" | "any" => {}
        other => panic!("{id}: unknown binding {other}"),
      }
      let allowed = case["allowed"].as_array().unwrap().iter().map(|v| v.as_str().unwrap());
      let mut origins = AllowedOrigins::new(allowed).unwrap();
      if case["development"].as_bool().unwrap() {
        origins = origins.allow_loopback_for_development();
      }
      let config = Config::new(PATH, &ValidConfig::default()).with_origins(origins);
      let mut headers = String::new();
      if case["offer"] != false {
        headers.push_str("Sec-WebSocket-Protocol: pavia.1\r\n");
      }
      for field in case["origins"].as_array().unwrap() {
        headers.push_str("Origin: ");
        headers.push_str(field.as_str().unwrap());
        headers.push_str("\r\n");
      }
      if let Some(count) = case.get("header_filler_bytes") {
        let count = count
          .as_u64()
          .and_then(|n| usize::try_from(n).ok())
          .filter(|n| (1..=65536).contains(n))
          .expect("header_filler_bytes must be an integer from 1 through 65536");
        headers.push_str("x-fill: ");
        headers.extend(std::iter::repeat_n('a', count));
        headers.push_str("\r\n");
      }
      let response = head(&mut connection(config), &upgrade_request(&headers)).await;
      let expected = case["status"].as_u64().unwrap();
      assert!(response.starts_with(&format!("HTTP/1.1 {expected} ")), "{id}: {response}");
      if expected == 101 {
        assert!(
          response
            .to_ascii_lowercase()
            .contains("\r\nsec-websocket-protocol: pavia.1\r\n"),
          "{id}"
        );
      } else {
        assert!(!response.contains("101 Switching Protocols"), "{id}");
      }
      ran += 1;
    }
  }
  assert!(ran > 0);
}

#[tokio::test]
async fn selects_pavia_1() {
  let (_, response) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
  assert_eq!(selected(&response), [SUBPROTOCOL]);
  assert!(response.headers().get(header::SEC_WEBSOCKET_EXTENSIONS).is_none());
}

#[tokio::test]
async fn selects_pavia_1_from_a_list() {
  let (_, response) = upgrade_tcp(&["pavia.2, pavia.1"]).await.unwrap();
  assert_eq!(selected(&response), [SUBPROTOCOL]);
}

#[tokio::test]
async fn selects_pavia_1_from_several_header_lines() {
  let response = answer_to_upgrade("Sec-WebSocket-Protocol: pavia.2\r\nSec-WebSocket-Protocol: pavia.3, pavia.1\r\n").await;
  assert!(response.starts_with("HTTP/1.1 101 Switching Protocols\r\n"), "{response}");
  let lower = response.to_ascii_lowercase();
  assert!(lower.contains("\r\nsec-websocket-protocol: pavia.1\r\n"), "{response}");
  assert!(
    lower.contains("\r\nsec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo=\r\n"),
    "{response}"
  );
}

#[tokio::test]
async fn ignores_all_offered_websocket_extensions() {
  let response = answer_to_upgrade(concat!(
    "Sec-WebSocket-Protocol: pavia.1\r\n",
    "Sec-WebSocket-Extensions: x-webkit-deflate-frame, permessage-deflate; client_max_window_bits\r\n",
    "Sec-WebSocket-Extensions: foo\r\n",
  ))
  .await;
  assert!(response.starts_with("HTTP/1.1 101 Switching Protocols\r\n"), "{response}");
  assert!(
    !response.to_ascii_lowercase().contains("\r\nsec-websocket-extensions:"),
    "{response}"
  );
}

#[tokio::test]
async fn leaves_the_contract_path_outside_the_upgrade_rules() {
  for early_data in ["", "Early-Data: 1\r\n"] {
    let response = raw(&format!(
      "GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{early_data}\r\n",
    ))
    .await;
    assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"), "{response}");
  }

  let request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\n").replacen(PATH, CONTRACT, 1);
  let response = head(&mut connection(Config::new(PATH, &ValidConfig::default())), &request).await;
  assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"), "{response}");

  let manifest = manifest();
  let mut stream = connection(published(&manifest));
  let response = head(&mut stream, &request).await;
  assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
  let expected = manifest.render().unwrap();
  assert!(response.contains(&format!("\r\ncontent-length: {}\r\n", expected.len())));
  let mut body = vec![0; expected.len()];
  tokio::time::timeout(EXPECT_WITHIN, stream.read_exact(&mut body))
    .await
    .unwrap()
    .unwrap();
  assert_eq!(body, expected.as_bytes());
}

const CONTRACT: &str = "/rt/.well-known/pavia/contract";

fn manifest() -> Manifest {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method("ui/show", MethodEntry::notify(()).param::<String>("text"))
    .unwrap();
  crate::manifest::manifest("test", &methods)
    .unwrap()
    .docs("Public documentation")
}

fn etag(manifest: &Manifest) -> String {
  format!("\"{}\"", Fingerprint::new(manifest.fingerprint().unwrap()))
}

fn published(manifest: &Manifest) -> Config {
  Config::new(PATH, &ValidConfig::default()).with_manifest(manifest).unwrap()
}

async fn fetch(stream: &mut DuplexStream, path: &str, headers: &str) -> (String, String) {
  let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}\r\n");
  let response = head(stream, &request).await;
  let mut body = String::new();
  tokio::time::timeout(EXPECT_WITHIN, stream.read_to_string(&mut body))
    .await
    .expect("the server never finished the response body")
    .unwrap();
  (response, body)
}

fn connection(config: Config) -> DuplexStream {
  let (client, server) = tokio::io::duplex(65536);
  tokio::spawn(async move { Endpoint::new(config, session).serve_connection(server, None).await.unwrap() });
  client
}

const GRACE: Duration = Duration::from_secs(1);

fn short_grace() -> Config {
  let mut config = pavia_proto::session::Config::default();
  config.slow_consumer_grace = GRACE;
  Config::new(PATH, &config.validate().unwrap())
}

fn large_contract(config: Config) -> (Config, String) {
  let manifest = manifest().docs("x".repeat(1 << 20));
  let expected = manifest.render().unwrap();
  assert!(expected.len() > 1 << 20);
  (config.with_manifest(&manifest).unwrap(), expected)
}

async fn read_response(client: &mut DuplexStream, request: &str, expected: &[u8], pace: Duration) {
  let headers = head(client, request).await;
  assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
  let length = headers
    .lines()
    .find_map(|line| line.strip_prefix("content-length: "))
    .unwrap();
  assert_eq!(length.parse::<usize>().unwrap(), expected.len());
  let mut body = vec![0; expected.len()];
  for chunk in body.chunks_mut(4096) {
    tokio::time::timeout(EXPECT_WITHIN, client.read_exact(chunk))
      .await
      .expect("the server never sent the next contract chunk")
      .unwrap();
    if !pace.is_zero() {
      tokio::time::sleep(pace).await;
    }
  }
  assert_eq!(body, expected);
}

#[tokio::test(start_paused = true)]
async fn ends_an_upgrade_whose_reader_stops_before_the_101() {
  let endpoint = Endpoint::new(short_grace(), session);
  let upgrade = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\n");
  let (mut client, server) = tokio::io::duplex(64);
  let read = async {
    client.write_all(upgrade.as_bytes()).await.unwrap();
    tokio::time::sleep(GRACE / 2).await;
    head(&mut client, "").await
  };
  let (result, response) = tokio::time::timeout(GRACE, async { tokio::join!(endpoint.serve_connection(server, None), read) })
    .await
    .unwrap();
  result.unwrap();
  assert!(response.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
  assert!(response.contains("\r\nsec-websocket-accept: "));

  let stalled = async |capacity, request: &str| {
    let (mut client, server) = tokio::io::duplex(capacity);
    let start = tokio::time::Instant::now();
    let (result, sent) = tokio::join!(
      tokio::time::timeout(GRACE * 3, endpoint.serve_connection(server, None)),
      client.write_all(request.as_bytes())
    );
    sent.unwrap();
    (result, start.elapsed())
  };
  let missing = "GET /rt/x HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(3);
  let single = stalled(64, &upgrade).await;
  let pipelined = stalled(256, &format!("{missing}{upgrade}")).await;
  assert!(
    single.0.is_ok() && pipelined.0.is_ok(),
    "single {single:?}, pipelined {pipelined:?}"
  );
  for (result, elapsed) in [single, pipelined] {
    assert!(result.unwrap().is_err());
    assert_eq!(elapsed, GRACE);
  }
}

fn http_limits(timeout: u64, grace: u64) -> Config {
  let mut config = pavia_proto::session::Config::default();
  config.handshake_timeout = Duration::from_secs(timeout);
  config.slow_consumer_grace = Duration::from_secs(grace);
  Config::new(PATH, &config.validate().unwrap())
}

async fn stalled_response(config: Config, request: &str, delay: Duration) -> Duration {
  let endpoint = Endpoint::new(config, session);
  let (mut client, server) = tokio::io::duplex(64);
  let send = async {
    let (first, rest) = request.as_bytes().split_at(request.len() / 2);
    client.write_all(first).await.unwrap();
    if !delay.is_zero() {
      tokio::time::sleep(delay).await;
    }
    client.write_all(rest).await.unwrap();
  };
  let start = tokio::time::Instant::now();
  let (result, ()) = tokio::join!(
    tokio::time::timeout(EXPECT_WITHIN * 2, endpoint.serve_connection(server, None)),
    send
  );
  assert!(result.expect("a stalled response must end").is_err());
  start.elapsed()
}

async fn late_request(client: &mut DuplexStream, request: &str) -> usize {
  if let Err(error) = client.write_all(request.as_bytes()).await {
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
  }
  tokio::time::timeout(EXPECT_WITHIN, client.read(&mut [0]))
    .await
    .expect("the server never closed the connection after the deadline")
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn ends_pre_upgrade_writes_at_the_handshake_deadline() {
  let upgrade = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\n");
  let slow_head = stalled_response(http_limits(3, 2), &upgrade, Duration::from_secs(2)).await;
  let immediate = stalled_response(http_limits(1, 5), &upgrade, Duration::ZERO).await;
  assert_eq!([slow_head, immediate], [Duration::from_secs(3), Duration::from_secs(1)]);
}

#[tokio::test(start_paused = true)]
async fn ends_a_stalled_answer_one_grace_after_it_blocks() {
  let (config, _) = large_contract(http_limits(1, 5));
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  assert_eq!(stalled_response(config, &get, Duration::ZERO).await, Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn finishes_an_answer_in_progress_at_the_deadline_and_then_closes() {
  let (config, expected) = large_contract(http_limits(1, 5));
  let grace = config.session().slow_consumer_grace();
  let endpoint = Endpoint::new(config, session);
  let (mut client, server) = tokio::io::duplex(4096);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  let start = tokio::time::Instant::now();
  let read = async {
    read_response(&mut client, &get, expected.as_bytes(), Duration::from_millis(10)).await;
    assert!(start.elapsed() > Duration::from_secs(1));
    assert_eq!(late_request(&mut client, &get).await, 0);
  };
  let serve = tokio::time::timeout(grace + EXPECT_WITHIN, endpoint.serve_connection(server, None));
  let (result, ()) = tokio::join!(serve, read);
  result.expect("the server never closed after the answer").unwrap();
}

#[tokio::test(start_paused = true)]
async fn closes_the_http_phase_at_the_deadline() {
  let mut config = Config::new(PATH, &ValidConfig::default());
  config.header_read_timeout = Duration::from_secs(60);
  let (config, expected) = large_contract(config);
  let handshake_timeout = config.session().handshake_timeout();
  let endpoint = Endpoint::new(config, session);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  let probe = async |first: bool, after| {
    let (mut client, server) = tokio::io::duplex(65536);
    let start = tokio::time::Instant::now();
    let serve = async {
      let result = tokio::time::timeout(handshake_timeout + EXPECT_WITHIN, endpoint.serve_connection(server, None))
        .await
        .expect("the server never closed the HTTP connection");
      (result, start.elapsed())
    };
    let read = async {
      if first {
        read_response(&mut client, &get, expected.as_bytes(), Duration::ZERO).await;
      }
      tokio::time::sleep_until(start + Duration::from_secs(after)).await;
      late_request(&mut client, &get).await
    };
    let ((result, elapsed), bytes) = tokio::join!(serve, read);
    (result.is_ok(), elapsed, bytes)
  };
  let keep_alive = probe(true, 13).await;
  let idle = probe(false, 11).await;
  assert_eq!([keep_alive, idle], [(true, Duration::from_secs(10), 0); 2]);
}

#[tokio::test(start_paused = true)]
async fn ends_a_contract_answer_whose_reader_stops() {
  let (config, expected) = large_contract(short_grace());
  let endpoint = Endpoint::new(config, session);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n");
  let close = format!("{get}Connection: close\r\n\r\n");
  let (mut client, server) = tokio::io::duplex(4096);
  client.write_all(close.as_bytes()).await.unwrap();
  let start = tokio::time::Instant::now();
  let result = tokio::time::timeout(GRACE * 3, endpoint.serve_connection(server, None))
    .await
    .expect("a stalled contract answer must end");
  assert!(result.is_err());
  assert_eq!(start.elapsed(), GRACE);

  let (mut client, server) = tokio::io::duplex(4096);
  let requests = format!("{get}\r\n{get}\r\n");
  let (result, ()) = tokio::join!(
    tokio::time::timeout(GRACE * 3, endpoint.serve_connection(server, None)),
    read_response(&mut client, &requests, expected.as_bytes(), Duration::ZERO)
  );
  assert!(result.expect("a stalled second answer must end").is_err());

  let endpoint = Endpoint::new(short_grace(), session);
  let (mut client, server) = tokio::io::duplex(4096);
  client.write_all(close.as_bytes()).await.unwrap();
  let start = tokio::time::Instant::now();
  tokio::time::timeout(GRACE, endpoint.serve_connection(server, None))
    .await
    .unwrap()
    .unwrap();
  assert_eq!(start.elapsed(), Duration::ZERO);
  assert!(head(&mut client, "").await.starts_with("HTTP/1.1 404 Not Found\r\n"));
}

#[tokio::test(start_paused = true)]
async fn control_serves_pipelined_contracts_to_a_steady_reader() {
  let (config, expected) = large_contract(short_grace());
  let endpoint = Endpoint::new(config, session);
  let (mut client, server) = tokio::io::duplex(4096);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  client.write_all(get.repeat(2).as_bytes()).await.unwrap();
  let pace = Duration::from_millis(3);
  let read = async move {
    for _ in 0..2 {
      read_response(&mut client, "", expected.as_bytes(), pace).await;
    }
  };
  let serve = tokio::time::timeout(EXPECT_WITHIN, endpoint.serve_connection(server, None));
  let (result, ()) = tokio::join!(serve, read);
  result.expect("the server never closed after the second answer").unwrap();
}

#[tokio::test(start_paused = true)]
async fn serves_a_contract_reader_that_keeps_up_within_the_grace() {
  let (config, expected) = large_contract(short_grace());
  let endpoint = Endpoint::new(config, session);
  let (mut client, server) = tokio::io::duplex(4096);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n");
  let read = async {
    read_response(
      &mut client,
      &format!("{get}\r\n"),
      expected.as_bytes(),
      Duration::from_millis(2),
    )
    .await;
    tokio::time::sleep(GRACE * 2).await;
    read_response(
      &mut client,
      &format!("{get}Connection: close\r\n\r\n"),
      expected.as_bytes(),
      Duration::from_millis(2),
    )
    .await;
  };
  let (result, read) = tokio::join!(
    tokio::time::timeout(EXPECT_WITHIN * 2, endpoint.serve_connection(server, None)),
    tokio::time::timeout(EXPECT_WITHIN, read)
  );
  read.unwrap();
  result.expect("the server never closed after the second answer").unwrap();
}

#[tokio::test]
async fn forwards_the_inner_body_answer() {
  let state = |body: &super::AnswerBody| (body.is_end_stream(), body.size_hint().exact());
  let mut body = super::AnswerBody {
    inner: Full::new(Bytes::from_static(b"abc")),
    handover: None,
  };
  let before = state(&body);
  let data = body.frame().await.unwrap().unwrap().into_data().unwrap();
  assert_eq!(data.as_ref(), b"abc");
  let after = state(&body);

  let mut empty = super::AnswerBody {
    inner: Full::<Bytes>::default(),
    handover: None,
  };
  assert_eq!(
    [before, after, state(&empty)],
    [(false, Some(3)), (true, Some(0)), (true, Some(0))]
  );
  assert!(empty.frame().await.is_none());
}

#[test]
fn forwards_the_inner_vectored_write_answer() {
  let (inner, plain) = tokio::io::duplex(1);
  let probe = WriteProbe {
    inner,
    vectored: Arc::default(),
  };
  let (probe, _) = super::HttpWrites::new(probe);
  let (plain, _) = super::HttpWrites::new(plain);
  assert!(!probe.is_write_vectored());
  assert!(plain.is_write_vectored());
}

#[tokio::test(start_paused = true)]
async fn respond_bounds_a_custom_host_with_http_writes() {
  let (config, _) = large_contract(short_grace());
  let endpoint = Endpoint::new(config, session);
  let request = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
  for bounded in [true, false] {
    let (mut client, server) = tokio::io::duplex(4096);
    let (io, handover) = super::HttpWrites::new(server);
    let accepted = tokio::time::Instant::now();
    let service = hyper::service::service_fn(|mut request: Request<_>| {
      if bounded {
        request.extensions_mut().insert(handover.clone());
      }
      std::future::ready(Ok::<_, std::convert::Infallible>(endpoint.respond(request, accepted, None)))
    });
    let connection = hyper::server::conn::http1::Builder::new()
      .timer(hyper_util::rt::TokioTimer::new())
      .serve_connection(hyper_util::rt::TokioIo::new(io), service);
    client.write_all(request.as_bytes()).await.unwrap();
    let result = tokio::time::timeout(GRACE * 3, connection).await;
    if bounded {
      assert!(result.unwrap().is_err());
      assert_eq!(accepted.elapsed(), GRACE);
    } else {
      assert!(result.is_err());
    }
  }
}

const GET_APP: &str = "GET /app HTTP/1.1\r\nHost: localhost\r\n\r\n";
const APP_BODY: &[u8] = &[b'x'; 1 << 20];

fn custom_host(config: Config) -> (DuplexStream, tokio::task::JoinHandle<Result<(), hyper::Error>>) {
  const BUFFER: usize = 8192;
  let endpoint = Endpoint::new(config, session);
  let (client, server) = tokio::io::duplex(BUFFER * 2);
  let (io, handover) = super::HttpWrites::new(server);
  assert!(format!("{io:?}").contains("Handover"));
  let accepted = tokio::time::Instant::now();
  let service = hyper::service::service_fn(move |mut request: Request<_>| {
    request.extensions_mut().insert(handover.clone());
    let response = if request.uri().path() == "/app" {
      hyper::Response::new(Either::Left(Full::new(Bytes::from_static(APP_BODY))))
    } else {
      let mut response = endpoint.respond(request, accepted, None).map(Either::Right);
      response
        .headers_mut()
        .insert("x-fill-buffer", "x".repeat(BUFFER).parse().unwrap());
      response
    };
    std::future::ready(Ok::<_, std::convert::Infallible>(response))
  });
  let connection = hyper::server::conn::http1::Builder::new()
    .max_buf_size(BUFFER)
    .serve_connection(hyper_util::rt::TokioIo::new(io), service);
  (client, tokio::spawn(connection))
}

async fn after_contract() -> (DuplexStream, tokio::task::JoinHandle<Result<(), hyper::Error>>) {
  let (config, expected) = large_contract(short_grace());
  let (mut client, task) = custom_host(config);
  let get = format!("GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  read_response(&mut client, &get, expected.as_bytes(), Duration::ZERO).await;
  (client, task)
}

#[tokio::test(start_paused = true)]
async fn keeps_a_steady_host_answer_after_an_endpoint_answer() {
  let (mut client, task) = after_contract().await;
  let started = tokio::time::Instant::now();
  read_response(&mut client, GET_APP, APP_BODY, Duration::from_millis(10)).await;
  assert_eq!(started.elapsed(), Duration::from_millis(2560));
  drop(client);
  task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn leaves_a_stalled_host_answer_unbounded() {
  let (mut client, mut task) = after_contract().await;
  client.write_all(GET_APP.as_bytes()).await.unwrap();
  assert!(tokio::time::timeout(GRACE * 3, &mut task).await.is_err());
  drop(client);
  let _ = task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn bounds_an_endpoint_answer_pipelined_after_a_host_answer() {
  let (config, _) = large_contract(short_grace());
  let (mut client, task) = custom_host(config);
  let requests = format!("{GET_APP}GET {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  read_response(&mut client, &requests, APP_BODY, Duration::ZERO).await;
  let started = tokio::time::Instant::now();
  let result = tokio::time::timeout(GRACE * 3, task).await;
  assert!(result.expect("the stalled contract must end").unwrap().is_err());
  assert_eq!(started.elapsed(), GRACE);
}

#[tokio::test(start_paused = true)]
async fn bounds_a_stalled_http_error_before_the_first_request() {
  let endpoint = Endpoint::new(short_grace(), session);
  let (mut client, server) = tokio::io::duplex(32);
  client.write_all(b"GET / HTTP/1.1\r\nbad\r\n\r\n").await.unwrap();
  let started = tokio::time::Instant::now();
  let result = tokio::time::timeout(GRACE * 3, endpoint.serve_connection(server, None)).await;
  assert!(result.expect("the error response must end").is_err());
  assert_eq!(started.elapsed(), GRACE);
  let mut response = String::new();
  client.read_to_string(&mut response).await.unwrap();
  assert!(response.starts_with("HTTP/1.1 400 Bad Request\r\n"));
}

#[tokio::test(start_paused = true)]
async fn restarts_the_grace_after_a_flush_before_the_body() {
  let (mut client, inner) = tokio::io::duplex(1);
  let (mut writer, handover) = super::HttpWrites::new(inner);
  handover.pending(GRACE);
  writer.write_all(b"a").await.unwrap();
  assert!(writer.write(b"b").now_or_never().is_none());
  tokio::time::advance(GRACE / 2).await;
  assert_eq!(client.read_u8().await.unwrap(), b'a');
  writer.write_all(b"b").await.unwrap();
  writer.flush().await.unwrap();
  let start = tokio::time::Instant::now();
  let result = tokio::time::timeout(GRACE * 2, writer.write(b"c")).await.unwrap();
  assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
  assert_eq!(start.elapsed(), GRACE);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_queued_answer_bounded_through_an_empty_flush() {
  for vectored in [false, true] {
    let (_client, inner) = tokio::io::duplex(1);
    let (mut writer, handover) = super::HttpWrites::new(inner);
    let state = || handover.0.answer.load(Ordering::Acquire);
    handover.pending(GRACE);
    handover.transition(Handover::PENDING, Handover::QUEUED).unwrap();
    writer.flush().await.unwrap();
    assert_eq!(state(), Handover::QUEUED);
    assert_eq!(writer.write(b"").await.unwrap(), 0);
    assert_eq!(state(), Handover::QUEUED);
    writer.flush().await.unwrap();
    assert_eq!(state(), Handover::QUEUED);

    let mut write = async |byte: &[u8]| {
      if vectored {
        writer.write_vectored(&[io::IoSlice::new(byte)]).await
      } else {
        writer.write(byte).await
      }
    };
    assert_eq!(write(b"a").await.unwrap(), 1);
    assert_eq!(state(), Handover::WRITTEN);
    let start = tokio::time::Instant::now();
    let result = tokio::time::timeout(GRACE * 2, write(b"b")).await.unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert_eq!(start.elapsed(), GRACE);
    writer.flush().await.unwrap();
    assert_eq!(state(), Handover::IDLE);
  }
}

#[tokio::test(start_paused = true)]
async fn partial_http_writes_share_one_grace_until_flush() {
  let (mut client, inner) = tokio::io::duplex(1);
  let (mut writer, handover) = super::HttpWrites::new(inner);
  handover.pending(GRACE);
  writer.write_all(b"a").await.unwrap();
  assert!(writer.timer.is_none());
  let start = tokio::time::Instant::now();
  assert!(writer.write(b"bc").now_or_never().is_none());
  tokio::time::advance(GRACE / 2).await;
  assert_eq!(client.read_u8().await.unwrap(), b'a');
  assert_eq!(writer.write(b"bc").await.unwrap(), 1);
  let error = tokio::time::timeout(GRACE, writer.write(b"c")).await.unwrap().unwrap_err();
  assert_eq!(error.kind(), io::ErrorKind::TimedOut);
  assert_eq!(start.elapsed(), GRACE);
}

#[tokio::test]
async fn serves_the_published_manifest_with_its_etag() {
  let manifest = manifest();
  let tag = etag(&manifest);
  let (headers, body) = fetch(&mut connection(published(&manifest)), CONTRACT, "").await;
  assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
  assert!(headers.contains("\r\ncontent-type: application/json\r\n"));
  assert!(headers.contains(&format!("\r\netag: {tag}\r\n")));
  assert_eq!(tag.len(), 66);
  assert!(
    tag[1..65]
      .bytes()
      .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
  );
  assert!(headers.contains(&format!("\r\ncontent-length: {}\r\n", body.len())));
  assert_eq!(body, manifest.render().unwrap());
  assert_eq!(
    serde_json::from_str::<serde_json::Value>(&body).unwrap()["docs"],
    "Public documentation"
  );
}

#[test]
fn answers_the_contract_path_alike_on_every_http_version() {
  let manifest = manifest();
  let config = published(&manifest);
  let tag = etag(&manifest);
  for version in [Version::HTTP_10, Version::HTTP_11, Version::HTTP_2, Version::HTTP_3] {
    let request = Request::get(CONTRACT).version(version).body(()).unwrap();
    let response = super::contract_response(config.published.as_ref(), &request);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ETAG], tag);
    for method in [Method::GET, Method::HEAD, Method::POST, Method::CONNECT] {
      let request = Request::builder().method(method).version(version).body(()).unwrap();
      let response = super::contract_response(None, &request);
      assert_eq!(response.status(), StatusCode::NOT_FOUND);
      assert!(response.body().is_end_stream());
      assert!(!response.headers().contains_key(header::ETAG));
    }
  }
}

#[tokio::test]
async fn answers_a_matching_if_none_match_with_304() {
  let manifest = manifest();
  let config = published(&manifest);
  let tag = etag(&manifest);
  for values in [
    vec![tag.clone()],
    vec![format!("\"x\", \t{tag}\t , \"y\"")],
    vec!["\"x\"".to_string(), tag.clone()],
    vec![format!("W/{tag}")],
    vec!["*".to_string()],
    vec![format!("\"a,b\", {tag}")],
    vec![format!("\"x\", , {tag}")],
    vec![format!("\"x\", W/{tag}")],
    vec![format!("W/\"x\", {tag}")],
    vec![" \t* \t".to_string()],
    vec![format!(", {tag}, "), "\"\"".to_string()],
  ] {
    for method in [Method::GET, Method::HEAD] {
      let mut request = Request::builder().method(method).uri(CONTRACT);
      for value in &values {
        request = request.header(header::IF_NONE_MATCH, value);
      }
      let response = super::contract_response(config.published.as_ref(), &request.body(()).unwrap());
      assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{values:?}");
      assert_eq!(response.headers()[header::ETAG], tag);
      assert!(response.body().is_end_stream());
    }
  }
  let headers = format!("If-None-Match: {tag}\r\n");
  let (headers, body) = fetch(&mut connection(config), CONTRACT, &headers).await;
  assert!(headers.starts_with("HTTP/1.1 304 Not Modified\r\n"));
  assert!(headers.contains(&format!("\r\netag: {tag}\r\n")));
  assert!(body.is_empty());
}

#[tokio::test]
async fn ignores_a_malformed_if_none_match_field() {
  let manifest = manifest();
  let config = published(&manifest);
  let tag = etag(&manifest);
  let body = manifest.render().unwrap();
  for values in [
    vec!["*,".to_string()],
    vec!["*, \"x\"".to_string()],
    vec!["\"x\", *".to_string()],
    vec![format!("*, {tag}")],
    vec!["*".to_string(), tag.clone()],
    vec![format!("w/\"x\", {tag}")],
    vec![format!("{tag}, \"unterminated")],
    vec![format!("\"x\" {tag}")],
    vec![format!("\"a b\", {tag}")],
    vec![format!("\"x\"tail, {tag}")],
    vec![tag.clone(), "w/\"x\"".to_string()],
    vec!["\"unterminated".to_string(), tag.clone()],
    vec![tag.clone(), "*".to_string()],
  ] {
    let mut request = Request::get(CONTRACT);
    for value in &values {
      request = request.header(header::IF_NONE_MATCH, value);
    }
    let response = super::contract_response(config.published.as_ref(), &request.body(()).unwrap());
    assert_eq!(response.status(), StatusCode::OK, "{values:?}");
    assert_eq!(response.headers()[header::ETAG], tag);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), body);
  }
}

#[test]
fn accepts_obs_text_inside_an_if_none_match_tag() {
  let tag = HeaderValue::from_static("\"match\"");
  let mut headers = hyper::HeaderMap::new();
  headers.insert(
    header::IF_NONE_MATCH,
    HeaderValue::from_bytes(b"\"\x80\xff\", \"match\"").unwrap(),
  );
  assert!(super::not_modified(&headers, &tag));
}

#[tokio::test]
async fn serves_the_manifest_when_no_tag_matches() {
  let manifest = manifest();
  let config = published(&manifest);
  let tag = etag(&manifest);
  let body = manifest.render().unwrap();
  for value in [
    HeaderValue::from_static("\"different\""),
    HeaderValue::from_str(&tag.to_ascii_uppercase()).unwrap(),
    HeaderValue::from_str(tag.trim_matches('"')).unwrap(),
    HeaderValue::from_str(&format!("w/{tag}")).unwrap(),
    HeaderValue::from_str(&format!("W/W/{tag}")).unwrap(),
    HeaderValue::from_static("**"),
    HeaderValue::from_str(&format!("{tag}x")).unwrap(),
    HeaderValue::from_str(&format!("\" {} \"", tag.trim_matches('"'))).unwrap(),
    HeaderValue::from_static(""),
    HeaderValue::from_bytes(b"\xff").unwrap(),
  ] {
    let request = Request::get(CONTRACT).header(header::IF_NONE_MATCH, value).body(()).unwrap();
    let response = super::contract_response(config.published.as_ref(), &request);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ETAG], tag);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), body);
  }
}

#[tokio::test]
async fn answers_head_with_the_headers_of_get() {
  let manifest = manifest();
  let mut stream = connection(published(&manifest));
  let headers = head(&mut stream, &format!("HEAD {CONTRACT} HTTP/1.1\r\nHost: localhost\r\n\r\n")).await;
  assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
  assert!(headers.contains("\r\ncontent-type: application/json\r\n"));
  assert!(headers.contains(&format!("\r\netag: {}\r\n", etag(&manifest))));
  assert!(headers.contains(&format!("\r\ncontent-length: {}\r\n", manifest.render().unwrap().len())));
  let (next, body) = fetch(&mut stream, CONTRACT, "").await;
  assert!(next.starts_with("HTTP/1.1 200 OK\r\n"));
  assert_eq!(body, manifest.render().unwrap());
}

#[test]
fn refuses_other_methods_on_a_published_contract_with_405() {
  let config = published(&manifest());
  for method in [
    Method::POST,
    Method::PUT,
    Method::DELETE,
    Method::CONNECT,
    Method::from_bytes(b"get").unwrap(),
  ] {
    let request = Request::builder().method(method).body(()).unwrap();
    let response = super::contract_response(config.published.as_ref(), &request);
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
    assert!(response.body().is_end_stream());
  }
}

#[tokio::test]
async fn serves_an_early_data_request_on_the_contract_path() {
  let manifest = manifest();
  let (headers, body) = fetch(&mut connection(published(&manifest)), CONTRACT, "Early-Data: 1\r\n").await;
  assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
  assert_eq!(body, manifest.render().unwrap());
}

#[tokio::test]
async fn still_answers_a_plain_get_on_the_endpoint_with_426_when_published() {
  let (headers, body) = fetch(&mut connection(published(&manifest())), PATH, "").await;
  assert!(headers.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
  assert!(headers.contains("\r\nupgrade: websocket\r\n"));
  assert!(body.is_empty());
}

#[tokio::test]
async fn serves_no_body_on_either_unpublished_or_unknown_paths() {
  for (config, path) in [
    (Config::new(PATH, &ValidConfig::default()), CONTRACT),
    (published(&manifest()), "/rt/.well-known/pavia/contract/"),
  ] {
    let (headers, body) = fetch(&mut connection(config), path, "").await;
    assert!(headers.starts_with("HTTP/1.1 404 Not Found\r\n"));
    assert!(body.is_empty());
  }
}

struct WriteProbe {
  inner: DuplexStream,
  vectored: Arc<AtomicUsize>,
}

impl AsyncRead for WriteProbe {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_read(cx, buf)
  }
}

impl AsyncWrite for WriteProbe {
  fn is_write_vectored(&self) -> bool {
    false
  }

  fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
    self.vectored.fetch_add(1, Ordering::Relaxed);
    Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
  }

  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    Pin::new(&mut self.inner).poll_write(cx, buf)
  }

  fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_flush(cx)
  }

  fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_shutdown(cx)
  }
}

#[tokio::test]
async fn writes_the_manifest_with_vectored_writes_on_any_stream() {
  let manifest = manifest();
  let endpoint = Endpoint::new(published(&manifest), session);
  let (mut client, inner) = tokio::io::duplex(65536);
  let vectored = Arc::new(AtomicUsize::new(0));
  let server = WriteProbe {
    inner,
    vectored: Arc::clone(&vectored),
  };
  let serve = tokio::time::timeout(EXPECT_WITHIN, endpoint.serve_connection(server, None));
  let (result, (_, body)) = tokio::join!(serve, fetch(&mut client, CONTRACT, ""));
  result.expect("the server never closed after the manifest").unwrap();
  assert_eq!(body, manifest.render().unwrap());
  assert!(vectored.load(Ordering::Relaxed) > 0);
}

fn with_contract(contract: Option<Fingerprint>) -> Config {
  let mut session = pavia_proto::session::Config::default();
  session.contract = contract;
  Config::new(PATH, &session.validate().unwrap())
}

#[test]
fn refuses_a_manifest_whose_fingerprint_differs_from_the_session_contract() {
  let manifest = manifest();
  let configured = Fingerprint::new([0; 32]);
  let published = Fingerprint::new(manifest.fingerprint().unwrap());
  let error = with_contract(Some(configured)).with_manifest(&manifest).unwrap_err();
  assert_eq!(error, super::PublishError::Mismatch { configured, published });
}

#[test]
fn publishes_a_manifest_that_matches_the_session_contract() {
  let manifest = manifest();
  let fingerprint = Fingerprint::new(manifest.fingerprint().unwrap());
  for contract in [Some(fingerprint), None] {
    let config = with_contract(contract).with_manifest(&manifest).unwrap();
    assert_eq!(config.published.unwrap().etag, etag(&manifest));
  }
}

#[test]
fn refuses_to_publish_an_invalid_manifest() {
  let manifest = Manifest::new("test").service(Service::new("bad name"));
  let config = Config::new(PATH, &ValidConfig::default());
  let error = config.with_manifest(&manifest).unwrap_err();
  assert_eq!(error, super::PublishError::Manifest(manifest.render().unwrap_err()));
}

#[test]
fn public_defaults_keep_the_http_boundary_private() {
  let config = Config::new(PATH, &ValidConfig::default());
  assert!(config.published.is_none());
  assert_eq!(config.header_read_timeout, Duration::from_secs(10));
  assert_eq!(config.session(), &ValidConfig::default());
  let published = config.with_manifest(&manifest()).unwrap();
  assert!(!published.session().disclose_internal_errors());
  assert_eq!(published.header_read_timeout, Duration::from_secs(10));
}

#[test]
fn shows_only_the_tag_and_length_of_the_published_body_in_debug() {
  let manifest = manifest();
  let config = published(&manifest);
  let debug = format!("{config:?}");
  assert!(debug.contains(&manifest.render().unwrap().len().to_string()));
  assert!(debug.contains(&Fingerprint::new(manifest.fingerprint().unwrap()).to_string()));
  assert!(!debug.contains("Public documentation"));
}

#[tokio::test]
async fn refuses_an_upgrade_without_a_subprotocol() {
  assert_eq!(refused(upgrade_tcp(&[]).await), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_an_upgrade_offering_only_other_subprotocols() {
  assert_eq!(refused(upgrade_tcp(&["pavia.2"]).await), StatusCode::BAD_REQUEST);
  assert_eq!(refused(upgrade_tcp(&["Pavia.1, pavia.10"]).await), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_another_path() {
  let stream = TcpStream::connect(listen().await).await.unwrap();
  assert_eq!(
    refused(upgrade(stream, "/other", &[SUBPROTOCOL]).await),
    StatusCode::NOT_FOUND
  );
}

#[tokio::test]
async fn answers_a_plain_get_with_426() {
  let response = raw("GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
  assert!(response.starts_with("HTTP/1.1 426 Upgrade Required\r\n"), "{response}");
  assert!(
    response.to_ascii_lowercase().contains("\r\nupgrade: websocket\r\n"),
    "{response}"
  );
}

#[tokio::test]
async fn answers_another_websocket_version_with_426() {
  let response = raw(concat!(
    "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
    "Sec-WebSocket-Version: 8\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    "Sec-WebSocket-Protocol: pavia.1\r\n\r\n",
  ))
  .await;
  assert!(response.starts_with("HTTP/1.1 426 Upgrade Required\r\n"), "{response}");
  assert!(
    response.to_ascii_lowercase().contains("\r\nsec-websocket-version: 13\r\n"),
    "{response}"
  );
}

#[tokio::test]
async fn refuses_a_malformed_key() {
  let response = raw(concat!(
    "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
    "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: short\r\n",
    "Sec-WebSocket-Protocol: pavia.1\r\n\r\n",
  ))
  .await;
  assert!(response.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{response}");
}

async fn reply<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> Message {
  tokio::time::timeout(EXPECT_WITHIN, socket.next())
    .await
    .expect("the server never sent a WebSocket reply")
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn moves_binary_messages_both_ways() {
  let (mut socket, _) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  send(&mut socket, &b"\x00\x04\x00\x00\x00"[..]).await;
  socket.send(Message::Ping(Bytes::new())).await.unwrap();
  let mut received = vec![reply(&mut socket).await, reply(&mut socket).await];
  received.sort_by_key(Message::is_pong);
  assert_eq!(
    received,
    [Message::binary(&b"\x00\x04\x00\x00\x00"[..]), Message::Pong(Bytes::new())]
  );
}

#[tokio::test]
async fn reports_text_messages_to_the_session() {
  let (mut socket, _) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  socket.send(Message::text("hello")).await.unwrap();
  assert_eq!(reply(&mut socket).await, Message::binary(&b"text"[..]));
}

#[tokio::test]
async fn closes_with_the_given_code() {
  let (mut socket, _) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  send(&mut socket, &b"close"[..]).await;
  let Message::Close(Some(frame)) = reply(&mut socket).await else {
    panic!("expected a close frame");
  };
  assert_eq!(frame.code, WsCloseCode::from(4001));
  assert_eq!(frame.reason, "bye");
}

#[tokio::test]
async fn truncates_the_close_reason_on_a_character_boundary() {
  let (mut socket, _) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  send(&mut socket, &b"long"[..]).await;
  let Message::Close(Some(frame)) = reply(&mut socket).await else {
    panic!("expected a close frame");
  };
  assert_eq!(frame.code, WsCloseCode::from(4008));
  assert_eq!(frame.reason, "é".repeat(61));
}

#[derive(Default)]
struct PingTraffic {
  received: AtomicUsize,
  stalled_at: OnceLock<usize>,
}

struct StalledPongs {
  inner: DuplexStream,
  traffic: Arc<PingTraffic>,
}

impl AsyncRead for StalledPongs {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    let before = buf.filled().len();
    let result = Pin::new(&mut self.inner).poll_read(cx, buf);
    self
      .traffic
      .received
      .fetch_add(buf.filled().len() - before, Ordering::Relaxed);
    result
  }
}

impl AsyncWrite for StalledPongs {
  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    if buf.first() == Some(&0x8a) {
      self
        .traffic
        .stalled_at
        .get_or_init(|| self.traffic.received.load(Ordering::Relaxed));
      return Poll::Pending;
    }
    Pin::new(&mut self.inner).poll_write(cx, buf)
  }

  fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_flush(cx)
  }

  fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_shutdown(cx)
  }
}

async fn transport_pair(
  client: DuplexStream,
  server: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
) -> (WebSocketStream<DuplexStream>, Transport) {
  let (accepted, mut transports) = mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |transport| {
    accepted.try_send(transport).unwrap();
    std::future::ready(())
  });
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let (socket, _) = upgrade(client, PATH, &[SUBPROTOCOL]).await.unwrap();
  let transport = tokio::time::timeout(EXPECT_WITHIN, transports.recv())
    .await
    .expect("the server never handed over the transport")
    .unwrap();
  (socket, transport)
}

#[tokio::test]
async fn reads_an_extended_binary_message_after_a_pong() {
  tokio::time::timeout(EXPECT_WITHIN, async {
    let (client, server) = tokio::io::duplex(4096);
    let (mut socket, mut transport) = transport_pair(client, server).await;
    socket.send(Message::Pong(Bytes::new())).await.unwrap();
    let payload = Bytes::from_static(&[7; 126]);
    socket.get_mut().write_all(&masked_frame(0x82, &payload)).await.unwrap();
    assert_eq!(transport.recv().await.unwrap().unwrap(), Received::Binary(payload));
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn reports_a_broken_pipe_when_flushing_an_owed_pong() {
  tokio::time::timeout(EXPECT_WITHIN, async {
    let (client, server) = tokio::io::duplex(4096);
    let (mut socket, mut transport) = transport_pair(client, server).await;
    socket.send(Message::Ping(Bytes::new())).await.unwrap();
    drop(socket);
    let error = transport.recv().await.unwrap().unwrap_err();
    assert!(matches!(error.0, tungstenite::Error::Io(e) if e.kind() == io::ErrorKind::BrokenPipe));
  })
  .await
  .unwrap();
}

async fn check_stalled_pong(drop_recv: bool) {
  let traffic = Arc::new(PingTraffic::default());
  let (client, inner) = tokio::io::duplex(16 * 1024);
  let server = StalledPongs {
    inner,
    traffic: Arc::clone(&traffic),
  };
  let (mut socket, mut transport) = transport_pair(client, server).await;
  let mut recv = Box::pin(transport.recv());
  for _ in 0..1_000 {
    socket.send(Message::Ping(Bytes::from_static(b"p"))).await.unwrap();
    assert!(recv.as_mut().now_or_never().is_none());
    if drop_recv {
      drop(recv);
      recv = Box::pin(transport.recv());
    }
  }
  let stalled_at = *traffic.stalled_at.get().expect("the server attempted a PONG");
  let ping_size = 2 + 4 + 1;
  assert!(traffic.received.load(Ordering::Relaxed) <= stalled_at + ping_size);
}

#[tokio::test]
async fn stops_reading_after_a_ping_whose_pong_cannot_be_written() {
  tokio::time::timeout(EXPECT_WITHIN, check_stalled_pong(false)).await.unwrap();
}

#[tokio::test]
async fn keeps_the_owed_pong_across_a_dropped_recv() {
  tokio::time::timeout(EXPECT_WITHIN, check_stalled_pong(true)).await.unwrap();
}

#[tokio::test]
async fn answers_a_ping_on_its_own() {
  let (mut socket, _) = upgrade_tcp(&[SUBPROTOCOL]).await.unwrap();
  socket.send(Message::Ping(Bytes::from_static(b"p"))).await.unwrap();
  assert_eq!(reply(&mut socket).await, Message::Pong(Bytes::from_static(b"p")));
}

#[tokio::test]
async fn reads_a_peer_close_while_the_reply_cannot_be_written() {
  let (full, mut filled) = tokio::sync::mpsc::channel(1);
  let (result, mut read) = tokio::sync::mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |mut transport: Transport| {
    let (full, result) = (full.clone(), result.clone());
    async move {
      let message = Bytes::from(vec![0; 1000]);
      while tokio::time::timeout(Duration::from_millis(20), transport.send(message.clone()))
        .await
        .is_ok()
      {
        tokio::task::yield_now().await;
      }
      full.send(()).await.unwrap();
      let received = tokio::time::timeout(Duration::from_secs(1), transport.recv()).await;
      result.send(received.ok().map(|received| received.is_none())).await.unwrap();
    }
  });
  let (client, server) = tokio::io::duplex(4096);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let (mut socket, _) = upgrade(client, PATH, &[SUBPROTOCOL]).await.unwrap();
  tokio::time::timeout(EXPECT_WITHIN, filled.recv())
    .await
    .expect("the server never filled the write buffer")
    .unwrap();
  socket.close(None).await.unwrap();
  assert_eq!(
    tokio::time::timeout(EXPECT_WITHIN, read.recv())
      .await
      .expect("the server never reported the peer close")
      .unwrap(),
    Some(true)
  );
}

struct StalledShutdown {
  inner: DuplexStream,
  started: Option<oneshot::Sender<()>>,
}

impl AsyncRead for StalledShutdown {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_read(cx, buf)
  }
}

impl AsyncWrite for StalledShutdown {
  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    Pin::new(&mut self.inner).poll_write(cx, buf)
  }

  fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_flush(cx)
  }

  fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
    if let Some(started) = self.started.take() {
      started.send(()).unwrap();
    }
    Poll::Pending
  }
}

#[tokio::test(start_paused = true)]
async fn lingers_at_most_a_second_when_shutdown_never_completes() {
  let (done, mut finished) = mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |transport: Transport| {
    let done = done.clone();
    async move {
      transport.linger().await;
      done.send(()).await.unwrap();
    }
  });
  let (client, inner) = tokio::io::duplex(4096);
  let (started, shutdown) = oneshot::channel();
  let server = StalledShutdown {
    inner,
    started: Some(started),
  };
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let (_socket, _) = upgrade(client, PATH, &[SUBPROTOCOL]).await.unwrap();
  tokio::time::timeout(EXPECT_WITHIN, shutdown)
    .await
    .expect("shutdown starts")
    .unwrap();
  let signal = tokio::time::timeout(Duration::from_secs(3), finished.recv())
    .await
    .expect("linger bounds shutdown");
  assert_eq!(signal, Some(()));
}

#[tokio::test]
async fn serves_an_in_memory_connection() {
  let (client, server) = tokio::io::duplex(65_536);
  tokio::spawn(async move { endpoint().serve_connection(server, None).await });
  let (mut socket, response) = upgrade(client, PATH, &[SUBPROTOCOL]).await.unwrap();
  assert_eq!(selected(&response), [SUBPROTOCOL]);
  send(&mut socket, &b"\x00\x04\x00\x00\x00"[..]).await;
  assert_eq!(reply(&mut socket).await, Message::binary(&b"\x00\x04\x00\x00\x00"[..]));
}

#[test]
fn selects_only_the_endpoint_and_the_exact_contract_path() {
  let config = Config::new(PATH, &ValidConfig::default());
  assert_eq!(super::route(&config, PATH), Some(super::Route::Endpoint));
  assert_eq!(super::route(&config, CONTRACT), Some(super::Route::Contract));
  for path in [
    "/rt/",
    "/rt/.well-known/pavia/contract/",
    "/rt/.well-known/pavia/Contract",
    "/rt/.well-known/pavia/../pavia/contract",
    "/rt/.well-known/pavia/./contract",
    "/rt/%2Ewell-known/pavia/contract",
    "/rtx",
    "/rt/.well-known/pavia/contractx",
    "/other",
  ] {
    assert_eq!(super::route(&config, path), None, "{path}");
  }
}

#[test]
fn joins_a_root_endpoint_and_the_contract_path_with_one_slash() {
  let config = Config::new("/", &ValidConfig::default());
  assert_eq!(super::route(&config, "/"), Some(super::Route::Endpoint));
  assert_eq!(
    super::route(&config, "/.well-known/pavia/contract"),
    Some(super::Route::Contract)
  );
  let unexpected: Vec<_> = [
    "//.well-known/pavia/contract",
    "/.well-known/pavia/contract/",
    "/.well-known/pavia/Contract",
    "/%2Ewell-known/pavia/contract",
    "/.well-known/pavia/contractx",
    "/rt",
    "//",
    "/x/.well-known/pavia/contract",
  ]
  .into_iter()
  .filter(|path| super::route(&config, path).is_some())
  .collect();
  assert!(unexpected.is_empty(), "{unexpected:?}");
}

#[test]
fn joins_a_trailing_slash_endpoint_and_the_contract_path_with_one_slash() {
  let config = Config::new("/rt/", &ValidConfig::default());
  assert_eq!(super::route(&config, "/rt/"), Some(super::Route::Endpoint));
  assert_eq!(super::route(&config, CONTRACT), Some(super::Route::Contract));
  for path in ["/rt", "/rt//.well-known/pavia/contract", "/rt/.well-known/pavia/contract/"] {
    assert_eq!(super::route(&config, path), None, "{path}");
  }
}

#[test]
fn keeps_the_extra_slash_in_a_double_slash_endpoint() {
  let config = Config::new("/rt//", &ValidConfig::default());
  assert_eq!(super::route(&config, CONTRACT), None);
  assert_eq!(
    super::route(&config, "/rt//.well-known/pavia/contract"),
    Some(super::Route::Contract)
  );
}

#[test]
fn requires_connect_on_http2_and_http3() {
  for (version, method) in [(Version::HTTP_2, Method::GET), (Version::HTTP_3, Method::POST)] {
    let request = Request::builder().uri(PATH).version(version).method(method).body(()).unwrap();
    let refusal = super::answer(&request, &AllowedOrigins::default()).unwrap_err();
    assert_eq!(refusal.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(refusal.headers().len(), 1);
    assert_eq!(refusal.headers()[header::ALLOW], "CONNECT");
  }
}

#[test]
fn answers_plain_http1_with_426() {
  for version in [Version::HTTP_10, Version::HTTP_11] {
    for origin in [None, Some("https://evil.example")] {
      let mut request = Request::builder().uri(PATH).version(version).method(Method::GET);
      if let Some(value) = origin {
        request = request.header(header::ORIGIN, value);
      }
      let request = request.body(()).unwrap();
      let refusal = super::answer(&request, &AllowedOrigins::default()).unwrap_err();
      assert_eq!(refusal.status(), StatusCode::UPGRADE_REQUIRED, "{version:?} {origin:?}");
      assert_eq!(refusal.headers()[header::UPGRADE], "websocket");
    }
  }
}

#[test]
fn returns_426_for_an_http10_upgrade_with_a_foreign_origin() {
  let request = Request::builder()
    .uri(PATH)
    .version(Version::HTTP_10)
    .method(Method::GET)
    .header(header::CONNECTION, "Upgrade")
    .header(header::UPGRADE, "websocket")
    .header(header::ORIGIN, "https://evil.example")
    .body(())
    .unwrap();
  let refusal = super::answer(&request, &AllowedOrigins::default()).unwrap_err();
  assert_eq!(refusal.status(), StatusCode::UPGRADE_REQUIRED);
  assert_eq!(refusal.headers()[header::UPGRADE], "websocket");
}

#[test]
fn answers_an_http2_or_http3_connect_with_426_until_rfc8441() {
  for version in [Version::HTTP_2, Version::HTTP_3] {
    let request = Request::builder()
      .uri(PATH)
      .version(version)
      .method(Method::CONNECT)
      .body(())
      .unwrap();
    let refusal = super::answer(&request, &AllowedOrigins::default()).unwrap_err();
    assert_eq!(refusal.status(), StatusCode::UPGRADE_REQUIRED);
    assert_eq!(refusal.headers()[header::UPGRADE], "websocket");
  }
}

#[test]
fn refuses_a_foreign_origin_on_connect_only_for_http2_and_http3() {
  for (version, expected) in [
    (Version::HTTP_11, StatusCode::UPGRADE_REQUIRED),
    (Version::HTTP_2, StatusCode::FORBIDDEN),
    (Version::HTTP_3, StatusCode::FORBIDDEN),
  ] {
    let request = Request::builder()
      .uri(PATH)
      .version(version)
      .method(Method::CONNECT)
      .header(header::ORIGIN, "https://evil.example")
      .body(())
      .unwrap();
    let refusal = super::answer(&request, &AllowedOrigins::default()).unwrap_err();
    assert_eq!(refusal.status(), expected, "{version:?}");
    if expected == StatusCode::FORBIDDEN {
      assert!(refusal.headers().is_empty(), "{version:?}");
    }
  }
}

#[test]
fn refuses_early_data_before_any_upgrade() {
  for values in [
    &[HeaderValue::from_static("1")][..],
    &[HeaderValue::from_static("0")],
    &[HeaderValue::from_static("1"), HeaderValue::from_static("1")],
    &[HeaderValue::from_static("")],
    &[HeaderValue::from_bytes(b"\xff").unwrap()],
  ] {
    let mut request = "ws://localhost/rt".into_client_request().unwrap();
    request
      .headers_mut()
      .insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
    for value in values {
      request.headers_mut().append("early-data", value.clone());
    }
    assert_eq!(
      super::answer(&request, &AllowedOrigins::default()).unwrap_err().status(),
      StatusCode::TOO_EARLY,
      "{values:?}"
    );
  }
  for (version, method) in [
    (Version::HTTP_11, Method::GET),
    (Version::HTTP_2, Method::GET),
    (Version::HTTP_2, Method::CONNECT),
  ] {
    let request = Request::builder()
      .uri(PATH)
      .version(version)
      .method(method)
      .header("early-data", "1")
      .body(())
      .unwrap();
    assert_eq!(
      super::answer(&request, &AllowedOrigins::default()).unwrap_err().status(),
      StatusCode::TOO_EARLY,
      "{} {:?}",
      request.method(),
      request.version()
    );
  }
}

#[tokio::test]
async fn answers_an_early_upgrade_with_425() {
  let response = answer_to_upgrade("Sec-WebSocket-Protocol: pavia.1\r\nEarly-Data: 1\r\n").await;
  assert!(response.starts_with("HTTP/1.1 425 Too Early\r\n"), "{response}");
  assert!(!response.contains("101 Switching Protocols"), "{response}");
}

#[test]
fn checks_the_key_shape() {
  assert!(is_key(b"dGhlIHNhbXBsZSBub25jZQ=="));
  assert!(!is_key(b"dGhlIHNhbXBsZSBub25jZQ="));
  assert!(!is_key(b"dGhlIHNhbXBsZSBub25jZ$=="));
  assert!(!is_key(b"dGhlIHNhbXBsZSBub25jZQ.="));
}

async fn first_recv(client: impl AsyncFnOnce(SocketAddr)) -> Option<bool> {
  let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |mut transport: Transport| {
    let sender = sender.clone();
    async move {
      let _ = sender.send(transport.recv().await.map(|received| received.is_ok())).await;
    }
  });
  client(serve_on_loopback(endpoint).await).await;
  tokio::time::timeout(EXPECT_WITHIN, receiver.recv())
    .await
    .expect("the server never reported its first read")
    .unwrap()
}

#[tokio::test]
async fn ends_when_the_peer_closes() {
  let received = first_recv(async |address| {
    let stream = TcpStream::connect(address).await.unwrap();
    let (mut socket, _) = upgrade(stream, PATH, &[SUBPROTOCOL]).await.unwrap();
    socket.close(None).await.unwrap();
    assert!(matches!(reply(&mut socket).await, Message::Close(_)));
  })
  .await;
  assert_eq!(received, None);
}

#[tokio::test]
async fn rejects_a_binary_frame_with_an_unnegotiated_reserved_bit() {
  let received = first_recv(async |address| {
    let stream = TcpStream::connect(address).await.unwrap();
    let (mut socket, _) = upgrade(stream, PATH, &[SUBPROTOCOL]).await.unwrap();
    let mut frame = Frame::message(Bytes::new(), OpCode::Data(Data::Binary), true);
    frame.header_mut().rsv1 = true;
    socket.send(Message::Frame(frame)).await.unwrap();
  })
  .await;
  assert_eq!(received, Some(false));
}

#[tokio::test]
async fn reports_a_broken_frame_as_an_error() {
  let received = first_recv(async |address| {
    let mut stream = upgraded(address).await;
    stream.write_all(&[0x82, 0x01, 0x00]).await.unwrap();
  })
  .await;
  assert_eq!(received, Some(false));
}

#[tokio::test]
async fn drops_a_connection_that_stalls_before_the_request_head() {
  let mut config = Config::new(PATH, &ValidConfig::default());
  config.header_read_timeout = Duration::from_millis(200);
  let endpoint: Endpoint<fn(Transport) -> Session> = Endpoint::new(config, |transport| Box::pin(session(transport)));
  let address = serve_on_loopback(endpoint).await;
  let started = std::time::Instant::now();
  let mut stream = TcpStream::connect(address).await.unwrap();
  stream.write_all(b"GET /rt HTTP/1.1\r\n").await.unwrap();
  let mut rest = Vec::new();
  let read = tokio::time::timeout(EXPECT_WITHIN, stream.read_to_end(&mut rest)).await;
  assert!(read.is_ok(), "the connection stayed open");
  assert!(started.elapsed() >= Duration::from_millis(200));
}

/// Round trips the test below makes.
const ROUND_TRIPS: u32 = 100;

/// A round trip this slow or slower counts as stalled: the delayed ACK that Nagle's algorithm waits for is
/// about 40 ms on Linux, so 30 ms separates a stalled round trip from a fast one.
const SLOW_ROUND_TRIP: Duration = Duration::from_millis(30);

#[tokio::test]
async fn answers_back_to_back_messages_without_waiting_for_an_ack() {
  let endpoint: Endpoint<fn(Transport) -> Session> = Endpoint::new(Config::new(PATH, &ValidConfig::default()), |transport| {
    Box::pin(echo_twice(transport))
  });
  let address = serve_on_loopback(endpoint).await;
  let stream = TcpStream::connect(address).await.unwrap();
  stream.set_nodelay(true).unwrap();
  let (mut socket, _) = upgrade(stream, PATH, &[SUBPROTOCOL]).await.unwrap();
  let mut slow = 0;
  let started = std::time::Instant::now();
  for _ in 0..ROUND_TRIPS {
    let round_trip = std::time::Instant::now();
    tokio::time::timeout(EXPECT_WITHIN, async {
      send(&mut socket, &b"x"[..]).await;
      socket.next().await.unwrap().unwrap();
      socket.next().await.unwrap().unwrap();
    })
    .await
    .expect("the round trip finished");
    if round_trip.elapsed() >= SLOW_ROUND_TRIP {
      slow += 1;
    }
  }
  let total = started.elapsed();
  assert!(
    slow < ROUND_TRIPS / 2,
    "{slow} of {ROUND_TRIPS} round trips took {SLOW_ROUND_TRIP:?} or more, {total:?} in all"
  );
}

#[tokio::test]
async fn records_when_the_connection_was_accepted() {
  let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |transport: Transport| {
    let sender = sender.clone();
    async move {
      let _ = sender.send(transport.accepted()).await;
    }
  });
  let address = serve_on_loopback(endpoint).await;
  let connecting = tokio::time::Instant::now();
  let mut stream = TcpStream::connect(address).await.unwrap();
  tokio::time::sleep(Duration::from_millis(100)).await;
  let upgraded = tokio::time::Instant::now();
  upgrade_raw(&mut stream).await;
  let accepted = receiver.recv().await.unwrap();
  assert!(
    (connecting..upgraded).contains(&accepted),
    "accept outside the window: {:?} after connecting, {:?} before the upgrade",
    accepted.checked_duration_since(connecting),
    upgraded.checked_duration_since(accepted)
  );
}

const CAP: usize = 131_072;

async fn capped() -> WebSocketStream<TcpStream> {
  let config = Config::new(PATH, &floor_frame().validate().unwrap());
  assert_eq!(config.max_message(), CAP);
  let endpoint: Endpoint<fn(Transport) -> Session> = Endpoint::new(config, |transport| Box::pin(session(transport)));
  let stream = TcpStream::connect(serve_on_loopback(endpoint).await).await.unwrap();
  upgrade(stream, PATH, &[SUBPROTOCOL]).await.unwrap().0
}

async fn send_binary(socket: &mut WebSocketStream<TcpStream>, length: usize, fragmented: bool) {
  if fragmented {
    let half = length / 2;
    let first = Frame::message(vec![1; half], OpCode::Data(Data::Binary), false);
    let rest = Frame::message(vec![1; length - half], OpCode::Data(Data::Continue), true);
    socket.send(Message::Frame(first)).await.unwrap();
    socket.send(Message::Frame(rest)).await.unwrap();
  } else {
    send(socket, vec![1; length]).await;
  }
}

#[tokio::test]
async fn reads_a_message_at_the_cap_and_refuses_one_byte_more() {
  for fragmented in [false, true] {
    let mut socket = capped().await;
    send_binary(&mut socket, CAP, fragmented).await;
    let echo = reply(&mut socket).await;
    assert_eq!(echo, Message::binary(vec![1; CAP]), "fragmented: {fragmented}");
    send_binary(&mut socket, CAP + 1, fragmented).await;
    let Message::Close(Some(frame)) = reply(&mut socket).await else {
      panic!("expected a close, fragmented: {fragmented}");
    };
    assert_eq!(frame.code, WsCloseCode::from(4001), "fragmented: {fragmented}");
  }
}

#[tokio::test]
async fn refuses_a_frame_above_the_cap_from_its_header() {
  let socket = capped().await;
  let mut stream = socket.into_inner();
  let header = masked_header(0x82, CAP as u64 + 1);
  stream.write_all(&header).await.unwrap();
  let mut rest = Vec::new();
  let read = tokio::time::timeout(EXPECT_WITHIN, stream.read_to_end(&mut rest)).await;
  assert!(read.is_ok(), "the server waited for the payload");
  assert!(has_ws_close(&rest, 4001), "{rest:02x?}");
}

#[test]
fn takes_the_message_cap_from_the_session() {
  let mut session = pavia_proto::session::Config::default();
  session.max_frame = 100_000;
  let session = session.validate().unwrap();
  let config = Config::new(PATH, &session);
  assert_eq!(config.max_message(), 200_000);
  assert_eq!(config.session(), &session);
}

#[tokio::test]
async fn responds_to_a_request_of_any_body_type() {
  let manifest = manifest();
  let endpoint = Endpoint::new(published(&manifest), session);
  let accepted = tokio::time::Instant::now();
  let plain = endpoint.respond(Request::get(PATH).body(()).unwrap(), accepted, None);
  assert_eq!(plain.status(), StatusCode::UPGRADE_REQUIRED);
  assert_eq!(plain.headers()[header::UPGRADE], "websocket");

  let contract = endpoint.respond(Request::get(CONTRACT).body(()).unwrap(), accepted, None);
  drop(endpoint);
  assert_eq!(contract.status(), StatusCode::OK);
  let body = contract.into_body().collect().await.unwrap().to_bytes();
  assert_eq!(body, manifest.render().unwrap());
}

#[tokio::test]
async fn checks_header_budget_before_spawn() {
  let base = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\nX-Fill: \r\nX-Fill: \r\n");
  let cost: usize = base
    .lines()
    .skip(1)
    .filter_map(|line| line.split_once(": "))
    .map(|(name, value)| name.len() + value.len() + 32)
    .sum();
  let exact = base.replacen("X-Fill: ", &format!("X-Fill: {}", "a".repeat(65536 - cost)), 1);
  let over = exact.replacen("X-Fill: ", "X-Fill: a", 1);
  let (started, mut starts) = mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |_| {
    started.try_send(()).unwrap();
    async {}
  });
  let (mut client, server) = tokio::io::duplex(128 << 10);
  client.write_all(over.as_bytes()).await.unwrap();
  tokio::spawn(async move { endpoint.serve_connection(server, None).await.unwrap() });
  let response = head(&mut client, "").await;
  assert!(response.starts_with("HTTP/1.1 431 "));
  assert!(!response.contains("101 Switching Protocols"));
  drop(client);
  assert_eq!(tokio::time::timeout(EXPECT_WITHIN, starts.recv()).await.unwrap(), None);
  assert!(raw(&exact).await.starts_with("HTTP/1.1 101 "));
}

#[tokio::test]
async fn checks_header_budget_after_protocol_refusals_and_before_upgrade_handle() {
  let endpoint = Endpoint::new(published(&manifest()), session);
  let accepted = tokio::time::Instant::now();
  let mut upgrade = "ws://localhost/rt".into_client_request().unwrap();
  upgrade
    .headers_mut()
    .insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  let filler = HeaderValue::from_bytes(&vec![b'a'; 65536]).unwrap();
  upgrade.headers_mut().insert("x-fill", filler.clone());
  let response = endpoint.respond(upgrade.clone(), accepted, None);
  assert_eq!(response.status(), StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
  assert!(response.into_body().collect().await.unwrap().to_bytes().is_empty());
  upgrade.headers_mut().insert("early-data", HeaderValue::from_static("1"));
  assert_eq!(endpoint.respond(upgrade, accepted, None).status(), StatusCode::TOO_EARLY);
  for (path, expected) in [(PATH, StatusCode::UPGRADE_REQUIRED), (CONTRACT, StatusCode::OK)] {
    let request = Request::get(path).header("x-fill", &filler).body(()).unwrap();
    assert_eq!(endpoint.respond(request, accepted, None).status(), expected);
  }
}

#[tokio::test]
async fn refuses_an_upgrade_without_an_upgrade_handle() {
  let (started, mut starts) = mpsc::channel(1);
  let endpoint = Endpoint::new(Config::new(PATH, &ValidConfig::default()), move |_| {
    let started = started.clone();
    async move { started.send(()).await.unwrap() }
  });
  let mut request = "ws://localhost/rt".into_client_request().unwrap();
  request
    .headers_mut()
    .insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  let response = endpoint.respond(request, tokio::time::Instant::now(), None);
  assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
  drop(endpoint);
  assert_eq!(starts.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
}

#[test]
fn joins_the_contract_path_with_one_slash() {
  let session = ValidConfig::default();
  for (path, expected) in [("/", "/.well-known/pavia/contract"), (PATH, CONTRACT), ("/rt/", CONTRACT)] {
    assert_eq!(Config::new(path, &session).contract_path(), expected, "{path}");
  }
}
