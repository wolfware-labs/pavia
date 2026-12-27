#[path = "../../tests/support/conversion.rs"]
mod conversion;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;
use ciborium::Value;
use futures_util::{FutureExt, SinkExt, StreamExt};
use hyper::header::{self, HeaderValue};
use pavia_proto::contract::Fingerprint;
use pavia_proto::data::{Codec, DataLimits, EncodeError, Value as Arg};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::{Auth, Call, Meta, MetaName, MetaValue};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::{Command, Config as SessionConfig, Ending, Input, ItemRefused, Output, Session};
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::{Shape, Side};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Barrier, Notify, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as WsCloseCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
use tokio_tungstenite::{WebSocketStream, client_async};

use super::{Calls, Disclosure, Lane, Outgoing, Refusal, RunningCall, Slot, Stop, authenticated, run_session, validate_call};
use crate::__private::register_typed;
use crate::auth::{AllowAll, AuthFailure, Authenticator, Authorizer, Permissive, Principal, RequestContext};
use crate::methods::{
  Delivered, EndpointContext, Finished, Handler, HandlerContext, HandlerError, InputState, ItemError, ItemFailure, MethodEntry,
  MethodName, StatusError, Yielded,
};
use crate::service::Services;
use crate::sessions::{
  CallError, CallOptions, Calling, Claim, DEFAULT_CALL_DEADLINE, GroupName, Handle, QUEUE, Queued, Registry, Target, Welcomed,
};
use crate::test_support::{
  Captured, EXPECT_WITHIN, capture_log, confirm, floor_frame, has_ws_close, masked_frame, nested, send, serve_on_loopback,
  session_channel, upgrade_raw, upgraded,
};
use crate::websocket::{CLOSE_FLUSH, Config, Endpoint, SUBPROTOCOL, Transport};

type Socket = WebSocketStream<TcpStream>;

async fn listen(config: SessionConfig) -> (SocketAddr, oneshot::Receiver<Ending>) {
  listen_with(Registry::new(), config, Arc::new(Permissive)).await
}

async fn listen_with<A: Authenticator + 'static>(
  registry: Registry,
  config: SessionConfig,
  authenticator: Arc<A>,
) -> (SocketAddr, oneshot::Receiver<Ending>) {
  listen_serving(registry, Arc::new(Services::new()), config, authenticator, Arc::new(AllowAll)).await
}

async fn listen_serving<A: Authenticator + 'static, Z: Authorizer + 'static>(
  registry: Registry,
  methods: Arc<Services>,
  config: SessionConfig,
  authenticator: Arc<A>,
  authorizer: Arc<Z>,
) -> (SocketAddr, oneshot::Receiver<Ending>) {
  let config = config.validate().unwrap();
  let (ended, ending) = oneshot::channel();
  let ended = Arc::new(Mutex::new(Some(ended)));
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let ended = ended.lock().unwrap().take();
    let registry = registry.clone();
    let methods = Arc::clone(&methods);
    let authenticator = Arc::clone(&authenticator);
    let authorizer = Arc::clone(&authorizer);
    async move {
      let ending = run_session(transport, &registry, &methods, &*authenticator, &authorizer).await;
      if let Some(ended) = ended {
        let _ = ended.send(ending);
      }
    }
  });
  (serve_on_loopback(endpoint).await, ending)
}

async fn connect_with(config: SessionConfig) -> (Socket, oneshot::Receiver<Ending>) {
  connect_on(Registry::new(), config).await
}

async fn connect_on(registry: Registry, config: SessionConfig) -> (Socket, oneshot::Receiver<Ending>) {
  let (address, ending) = listen_with(registry, config, Arc::new(Permissive)).await;
  (open(TcpStream::connect(address).await.unwrap()).await, ending)
}

fn request() -> Request {
  let mut request = "ws://localhost/rt".into_client_request().unwrap();
  request
    .headers_mut()
    .insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  request
}

async fn open<S: AsyncRead + AsyncWrite + Unpin>(io: S) -> WebSocketStream<S> {
  client_async(request(), io).await.unwrap().0
}

async fn eventually(condition: impl Fn() -> bool, what: &str) {
  tokio::time::timeout(EXPECT_WITHIN, async {
    while !condition() {
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect(what);
}

async fn connect() -> (Socket, oneshot::Receiver<Ending>) {
  connect_with(SessionConfig::default()).await
}

fn hello_frame() -> Vec<u8> {
  hello_frame_with(b"cbor")
}

fn hello_frame_with(codec: &[u8; 4]) -> Vec<u8> {
  raw_frame(0x01, &hello_header(2, codec))
}

fn hello_header(entries: u8, codec: &[u8; 4]) -> Vec<u8> {
  let mut header = vec![0xa0 + entries, 0x0e, 0x81, 0x01, 0x10, 0x81, 0x64];
  header.extend(codec);
  header
}

fn close_frame(code: u8) -> Vec<u8> {
  let mut header = vec![0xa1, 0x06];
  if code >= 24 {
    header.push(0x18);
  }
  header.push(code);
  raw_frame(0x07, &header)
}

async fn closed<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> (Vec<Vec<u8>>, WsCloseCode, Utf8Bytes) {
  let mut binary = Vec::new();
  loop {
    match next_message(socket, "a binary message or WebSocket close").await {
      Message::Binary(message) => binary.push(message.to_vec()),
      Message::Close(Some(frame)) => return (binary, frame.code, frame.reason),
      other => panic!("unexpected {other:?}"),
    }
  }
}

async fn mirrored_client_close(socket: &mut Socket, ending: oneshot::Receiver<Ending>) -> Vec<Vec<u8>> {
  let (binary, ws_code, _) = closed(socket).await;
  assert_eq!(ws_code, WsCloseCode::from(4000));
  assert_eq!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::Normal,
      msg: None,
      by: Side::Client
    }
  );
  binary
}

async fn closed_by_server(socket: &mut Socket, ending: oneshot::Receiver<Ending>, code: CloseCode) {
  let (binary, ws_code, _) = closed(socket).await;
  assert_eq!(binary, [close_frame(u8::try_from(u16::from(code)).unwrap())]);
  assert_eq!(ws_code, WsCloseCode::from(4000 + u16::from(code)));
  let end = tokio::time::timeout(Duration::from_millis(500), socket.next()).await;
  assert!(matches!(end, Ok(None)), "{end:?}");
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed { code: ended, by: Side::Server, .. } if ended == code
  ));
}

async fn established<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> SessionId {
  send(socket, hello_frame()).await;
  let welcome = next_welcome(socket).await;
  assert_eq!(welcome.len(), 7);
  welcome_id(&welcome)
}

fn welcome_id(welcome: &BTreeMap<u64, Value>) -> SessionId {
  let Value::Text(id) = &welcome[&19] else {
    panic!("WELCOME without a session ID");
  };
  SessionId::parse(id).unwrap()
}

async fn welcomed_in(registry: &Registry, config: SessionConfig) -> (Socket, oneshot::Receiver<Ending>, SessionId) {
  let (mut socket, ending) = connect_on(registry.clone(), config).await;
  let id = established(&mut socket).await;
  (socket, ending, id)
}

async fn commanded(command: Command) -> (Socket, oneshot::Receiver<Ending>) {
  let registry = Registry::new();
  let (socket, ending, id) = welcomed_in(&registry, SessionConfig::default()).await;
  eventually(|| registry.get(&id).is_some(), "the session is registered after WELCOME").await;
  registry.get(&id).unwrap().send(command).await.unwrap();
  (socket, ending)
}

#[tokio::test]
async fn sends_close_then_closes_with_every_code() {
  for code in CloseCode::ALL {
    let (mut socket, ending) = commanded(Command::Close { code, msg: None }).await;
    let (binary, ws_code, _) = closed(&mut socket).await;
    assert_eq!(binary, [close_frame(u16::from(code) as u8)], "{code:?}");
    assert_eq!(ws_code, WsCloseCode::from(4000 + u16::from(code)), "{code:?}");
    assert_eq!(
      ending.await.unwrap(),
      Ending::Closed {
        code,
        msg: None,
        by: Side::Server
      }
    );
  }
}

#[tokio::test]
async fn cuts_the_close_reason_on_a_character_boundary() {
  let msg = "€".repeat(67);
  let (mut socket, _) = commanded(Command::Close {
    code: CloseCode::GoingAway,
    msg: Some(msg),
  })
  .await;
  let (_, _, reason) = closed(&mut socket).await;
  assert_eq!(reason, "€".repeat(41));
}

#[tokio::test]
async fn mirrors_a_client_close() {
  let (mut socket, ending) = connect().await;
  established(&mut socket).await;
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
}

#[tokio::test]
async fn records_an_unknown_client_code_as_internal() {
  let (mut socket, ending) = connect().await;
  send(&mut socket, hello_frame()).await;
  send(&mut socket, close_frame(99)).await;
  let (_, ws_code, _) = closed(&mut socket).await;
  assert_eq!(ws_code, WsCloseCode::from(4008));
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::Internal,
      by: Side::Client,
      ..
    }
  ));
}

#[tokio::test]
async fn ends_on_an_abrupt_drop() {
  let (socket, ending) = connect().await;
  drop(socket);
  assert_eq!(ending.await.unwrap(), Ending::TransportLost);
}

#[tokio::test]
async fn ends_on_a_websocket_close_without_close_frame() {
  let (mut socket, ending) = connect().await;
  socket.close(None).await.unwrap();
  assert!(matches!(
    next_message(&mut socket, "a WebSocket close").await,
    Message::Close(_)
  ));
  assert_eq!(ending.await.unwrap(), Ending::TransportLost);
}

#[tokio::test]
async fn closes_with_protocol_error_on_a_malformed_message() {
  let (mut socket, ending) = connect().await;
  send(&mut socket, &b"\x00\x7f\x00\x01\x00"[..]).await;
  let (binary, ws_code, _) = closed(&mut socket).await;
  assert_eq!(binary.len(), 1);
  assert_eq!(&binary[0][..2], [0x00, 0x07]);
  assert_eq!(ws_code, WsCloseCode::from(4001));
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::ProtocolError,
      by: Side::Server,
      ..
    }
  ));
}

#[tokio::test]
async fn keeps_running_after_a_message_that_needs_no_answer() {
  let (mut socket, ending) = connect().await;
  established(&mut socket).await;
  send(&mut socket, heartbeat_frame(0x05, b"x")).await;
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
}

#[tokio::test]
async fn closes_with_protocol_error_on_a_text_message() {
  for text in ["hello", ""] {
    let (mut socket, ending) = connect().await;
    socket.send(Message::text(text)).await.unwrap();
    let (binary, ws_code, _) = closed(&mut socket).await;
    assert_eq!(binary.len(), 1, "{text:?}");
    assert_eq!(&binary[0][..2], [0x00, 0x07]);
    assert_eq!(ws_code, WsCloseCode::from(4001));
    assert!(matches!(
      ending.await.unwrap(),
      Ending::Closed {
        code: CloseCode::ProtocolError,
        by: Side::Server,
        ..
      }
    ));
  }
}

fn short_timeout() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.handshake_timeout = Duration::from_millis(200);
  config
}

#[tokio::test]
async fn closes_with_handshake_timeout_when_nothing_arrives() {
  let started = std::time::Instant::now();
  let (mut socket, ending) = connect_with(short_timeout()).await;
  closed_by_server(&mut socket, ending, CloseCode::HandshakeTimeout).await;
  assert!(started.elapsed() >= Duration::from_millis(200));
}

#[tokio::test]
async fn sends_welcome_and_stops_the_handshake_timer() {
  let (mut socket, ending) = connect_with(short_timeout()).await;
  send(&mut socket, hello_frame()).await;
  let welcome = next_welcome(&mut socket).await;
  let keys: Vec<u64> = welcome.keys().copied().collect();
  assert_eq!(keys, [15, 17, 18, 19, 21, 22, 23]);
  assert_eq!(welcome[&15], Value::Integer(1.into()));
  assert_eq!(welcome[&17], Value::Text("cbor".into()));
  assert_eq!(welcome[&18], Value::Array(vec![Value::Text("calls".into())]));
  let Value::Text(id) = &welcome[&19] else {
    panic!("{welcome:?}");
  };
  assert!(SessionId::parse(id).is_ok(), "{id}");
  assert!(tokio::time::timeout(Duration::from_millis(400), socket.next()).await.is_err());
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
}

async fn next_welcome<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> BTreeMap<u64, Value> {
  match next_message(socket, "WELCOME").await {
    Message::Binary(message) => welcome(&message),
    other => panic!("expected WELCOME, got {other:?}"),
  }
}

fn welcome(message: &[u8]) -> BTreeMap<u64, Value> {
  assert_eq!(message[..3], [0x00, 0x02, 0x00], "{message:02x?}");
  let mut rest = &message[3..];
  let _payload = varint(&mut rest);
  let header = varint(&mut rest);
  header_map(&rest[..header as usize])
}

fn header_map(header: &[u8]) -> BTreeMap<u64, Value> {
  let header: Value = ciborium::from_reader(header).unwrap();
  let Value::Map(entries) = header else {
    panic!("{header:?}");
  };
  entries
    .into_iter()
    .map(|(key, value)| (u64::try_from(key.as_integer().unwrap()).unwrap(), value))
    .collect()
}

fn varint(bytes: &mut &[u8]) -> u64 {
  let len = 1 << (bytes[0] >> 6);
  let value = bytes[..len].iter().fold(0, |value, &byte| (value << 8) | u64::from(byte)) & (u64::MAX >> (64 - 8 * len + 2));
  *bytes = &bytes[len..];
  value
}

#[tokio::test]
async fn closes_a_slow_hello_with_handshake_timeout() {
  let (address, ending) = listen(short_timeout()).await;
  let mut stream = upgraded(address).await;
  let masked_hello_start = [0x82, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01];
  for byte in masked_hello_start {
    if stream.write_all(&[byte]).await.is_err() {
      break;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
  }
  let mut rest = Vec::new();
  let read = tokio::time::timeout(EXPECT_WITHIN, stream.read_to_end(&mut rest)).await;
  assert!(read.is_ok(), "the server never closed the connection");
  assert!(has_ws_close(&rest, 4012), "{rest:02x?}");
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      ..
    }
  ));
}

#[tokio::test]
async fn closes_with_protocol_error_when_the_first_frame_is_not_hello() {
  let (mut socket, ending) = connect().await;
  send(&mut socket, heartbeat_frame(0x04, &[])).await;
  closed_by_server(&mut socket, ending, CloseCode::ProtocolError).await;
}

fn raw_frame(frame_type: u8, header: &[u8]) -> Vec<u8> {
  raw_frame_on(0, frame_type, header)
}

fn raw_frame_on(stream: u8, frame_type: u8, header: &[u8]) -> Vec<u8> {
  let mut frame = vec![stream, frame_type, 0x00, header.len() as u8 + 1, header.len() as u8];
  frame.extend(header);
  frame
}

fn heartbeat_frame(frame_type: u8, data: &[u8]) -> Vec<u8> {
  let mut frame = vec![0x00, frame_type, 0x00, data.len() as u8 + 1, 0x00];
  frame.extend(data);
  frame
}

#[tokio::test]
async fn rejects_a_hello_with_no_common_version_or_codec() {
  let msg = "no common protocol version or codec";
  let mut reject = vec![0xa2, 0x06, 0x02, 0x07, 0x78, msg.len() as u8];
  reject.extend(msg.as_bytes());
  let hellos = [
    [&[0xa2, 0x0e, 0x81, 0x02, 0x10, 0x81, 0x64][..], b"cbor"].concat(),
    [&[0xa2, 0x0e, 0x81, 0x01, 0x10, 0x81, 0x67][..], b"msgpack"].concat(),
  ];
  for hello in hellos {
    let (mut socket, ending) = connect().await;
    send(&mut socket, raw_frame(0x01, &hello)).await;
    let (binary, ws_code, reason) = closed(&mut socket).await;
    assert_eq!(binary, [raw_frame(0x03, &reject)], "{hello:02x?}");
    assert_eq!(ws_code, WsCloseCode::from(4002));
    assert_eq!(reason.as_str(), msg);
    assert_eq!(
      ending.await.unwrap(),
      Ending::Rejected {
        code: CloseCode::UnsupportedVersion,
        msg: msg.into()
      }
    );
  }
}

#[tokio::test]
async fn rejects_a_resume_with_resume_failed() {
  let msg = "unknown session";
  let mut reject = vec![0xa2, 0x06, 0x0b, 0x07, 0x60 + msg.len() as u8];
  reject.extend(msg.as_bytes());
  let mut hello = hello_header(3, b"cbor");
  hello.extend([0x14, 0xa3, 0x0d, 0x41, 0x00, 0x13, 0x63]);
  hello.extend(b"s_x");
  hello.extend([0x18, 0x2c, 0xa1, 0x00, 0x00]);
  let (mut socket, ending) = connect().await;
  send(&mut socket, raw_frame(0x01, &hello)).await;
  let (binary, ws_code, reason) = closed(&mut socket).await;
  assert_eq!(binary, [raw_frame(0x03, &reject)]);
  assert_eq!(ws_code, WsCloseCode::from(4011));
  assert_eq!(reason.as_str(), msg);
  assert_eq!(
    ending.await.unwrap(),
    Ending::Rejected {
      code: CloseCode::ResumeFailed,
      msg: msg.into()
    }
  );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
  scheme: Option<String>,
  header: Option<Vec<u8>>,
  cookie: Option<String>,
  peer: Option<SocketAddr>,
  extension: Option<u64>,
}

struct Recording {
  answer: Option<Result<Principal, AuthFailure>>,
  seen: Mutex<Vec<Seen>>,
}

impl Recording {
  fn answering(answer: Option<Result<Principal, AuthFailure>>) -> Arc<Self> {
    Arc::new(Self {
      answer,
      seen: Mutex::new(Vec::new()),
    })
  }

  fn seen(&self) -> Vec<Seen> {
    self.seen.lock().unwrap().clone()
  }
}

impl Authenticator for Recording {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, auth: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    self.seen.lock().unwrap().push(Seen {
      scheme: auth.map(|auth| auth.scheme.clone()),
      header: context.header("x-pavia-test").map(<[u8]>::to_vec),
      cookie: context.cookie("session").map(str::to_owned),
      peer: context.peer(),
      extension: context.extension::<u64>().copied(),
    });
    match &self.answer {
      Some(answer) => answer.clone(),
      None => std::future::pending().await,
    }
  }
}

fn bearer_hello() -> Vec<u8> {
  hello_with_bearer(b"good")
}

fn hello_with_bearer(token: &[u8; 4]) -> Vec<u8> {
  let mut hello = hello_header(3, b"cbor");
  hello.extend([0x18, 0x21, 0xa2, 0x0d, 0x64]);
  hello.extend(token);
  hello.extend([0x18, 0x23, 0x66]);
  hello.extend(b"bearer");
  raw_frame(0x01, &hello)
}

async fn connect_to(
  registry: Registry,
  authenticator: Arc<Recording>,
  config: SessionConfig,
) -> (Socket, SocketAddr, oneshot::Receiver<Ending>) {
  let (address, ending) = listen_with(registry, config, authenticator).await;
  let mut request = request();
  let headers = request.headers_mut();
  headers.insert("x-pavia-test", HeaderValue::from_static("yes"));
  headers.insert(header::COOKIE, HeaderValue::from_static("theme=dark; session=c00kie"));
  let stream = TcpStream::connect(address).await.unwrap();
  let local = stream.local_addr().unwrap();
  let (socket, _) = client_async(request, stream).await.unwrap();
  (socket, local, ending)
}

#[tokio::test]
async fn rejects_with_the_code_the_authenticator_chose() {
  for (failure, code, msg) in [
    (AuthFailure::Unauthenticated, CloseCode::Unauthenticated, "unauthenticated"),
    (AuthFailure::Forbidden, CloseCode::Forbidden, "forbidden"),
  ] {
    let mut reject = vec![0xa2, 0x06, u16::from(code) as u8, 0x07, 0x60 + msg.len() as u8];
    reject.extend(msg.as_bytes());
    let (mut socket, _, ending) = connect_to(
      Registry::new(),
      Recording::answering(Some(Err(failure))),
      SessionConfig::default(),
    )
    .await;
    send(&mut socket, bearer_hello()).await;
    let (binary, ws_code, reason) = closed(&mut socket).await;
    assert_eq!(binary, [raw_frame(0x03, &reject)], "{failure:?}");
    assert_eq!(ws_code, WsCloseCode::from(4000 + u16::from(code)));
    assert_eq!(reason.as_str(), msg);
    assert_eq!(ending.await.unwrap(), Ending::Rejected { code, msg: msg.into() });
  }
}

async fn hosted_upgrade<H, F>(
  endpoint: Endpoint<H>,
  peer: SocketAddr,
  insert: impl Fn(&mut hyper::http::Extensions) + Send + Sync + 'static,
) -> WebSocketStream<DuplexStream>
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let (client, server) = tokio::io::duplex(4096);
  let accepted = tokio::time::Instant::now();
  let service = hyper::service::service_fn(move |mut request: hyper::Request<_>| {
    insert(request.extensions_mut());
    std::future::ready(Ok::<_, std::convert::Infallible>(endpoint.respond(
      request,
      accepted,
      Some(peer),
    )))
  });
  tokio::spawn(
    hyper::server::conn::http1::Builder::new()
      .serve_connection(hyper_util::rt::TokioIo::new(server), service)
      .with_upgrades(),
  );
  open(client).await
}

enum AuthAction {
  Accept,
  Reject,
  Stall,
  StallPanickingOnDrop,
  Panic,
}

struct ProbeAuth {
  action: AuthAction,
  entered: Notify,
}

impl Authenticator for ProbeAuth {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    self.entered.notify_one();
    match self.action {
      AuthAction::Accept => Ok(Principal::anonymous()),
      AuthAction::Reject => Err(AuthFailure::Unauthenticated),
      AuthAction::Stall => std::future::pending().await,
      AuthAction::StallPanickingOnDrop => {
        let _guard = PanicOnDrop;
        std::future::pending().await
      }
      AuthAction::Panic => panic!("auth probe"),
    }
  }
}

struct Probe {
  socket: WebSocketStream<DuplexStream>,
  released: Arc<AtomicBool>,
  auth: Arc<ProbeAuth>,
  cancel: Arc<Notify>,
}

async fn probe(action: AuthAction, panic_on_drop: bool) -> Probe {
  let auth = Arc::new(ProbeAuth {
    action,
    entered: Notify::new(),
  });
  let cancel = Arc::new(Notify::new());
  let policy = Arc::clone(&auth);
  let stop = Arc::clone(&cancel);
  let (methods, _) = chat();
  let endpoint = Endpoint::new(Config::new("/rt", &short_timeout().validate().unwrap()), move |transport| {
    let auth = Arc::clone(&policy);
    let cancel = Arc::clone(&stop);
    let methods = Arc::clone(&methods);
    async move {
      let registry = Registry::new();
      let authorizer = Arc::new(AllowAll);
      tokio::select! {
        _ = run_session(transport, &registry, &methods, &*auth, &authorizer) => {}
        () = cancel.notified() => {}
      }
    }
  });
  let released = Arc::new(AtomicBool::new(false));
  let flag = Arc::clone(&released);
  let socket = hosted_upgrade(endpoint, SocketAddr::from(([192, 0, 2, 7], 1234)), move |extensions| {
    let release = Dropped(Arc::clone(&flag));
    extensions.insert(Arc::new((release, panic_on_drop.then(|| PanicOnDrop))));
  })
  .await;
  assert!(!released.load(Ordering::SeqCst));
  Probe {
    socket,
    released,
    auth,
    cancel,
  }
}

#[tokio::test(start_paused = true)]
async fn drops_context_before_welcome_or_reject() {
  let mut accepted = probe(AuthAction::Accept, false).await;
  established(&mut accepted.socket).await;
  assert!(accepted.released.load(Ordering::SeqCst));
  send(&mut accepted.socket, call_frame(2, "chat/ping", &[0x80])).await;
  assert_eq!(next_answer(&mut accepted.socket).await.frame_type, 0x13);

  let mut rejected = probe(AuthAction::Reject, false).await;
  send(&mut rejected.socket, hello_frame()).await;
  assert_eq!(next_answer(&mut rejected.socket).await.frame_type, 3);
  assert!(rejected.released.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn drops_context_on_timeout_loss_and_cancellation() {
  for during_auth in [false, true] {
    for exit in ["timeout", "loss", "cancel"] {
      let Probe {
        mut socket,
        released,
        auth,
        cancel,
      } = probe(AuthAction::Stall, false).await;
      if during_auth {
        send(&mut socket, hello_frame()).await;
        timeout(EXPECT_WITHIN, auth.entered.notified()).await.unwrap();
        assert!(!released.load(Ordering::SeqCst));
      }
      let start = tokio::time::Instant::now();
      match exit {
        "timeout" => assert_eq!(closed(&mut socket).await.1, WsCloseCode::from(4012)),
        "loss" => drop(socket),
        "cancel" => cancel.notify_one(),
        _ => unreachable!(),
      }
      eventually(|| released.load(Ordering::SeqCst), exit).await;
      if exit != "timeout" {
        assert!(start.elapsed() < short_timeout().handshake_timeout);
      }
    }
  }
}

#[tokio::test(start_paused = true)]
async fn drops_context_on_bad_hello_and_panic() {
  let mut bad = probe(AuthAction::Stall, false).await;
  send(&mut bad.socket, heartbeat_frame(0x04, &[])).await;
  assert_eq!(closed(&mut bad.socket).await.1, WsCloseCode::from(4001));
  assert!(bad.released.load(Ordering::SeqCst));
  for panic_on_drop in [false, true] {
    let mut pending = probe(AuthAction::Panic, panic_on_drop).await;
    send(&mut pending.socket, hello_frame()).await;
    assert_eq!(closed(&mut pending.socket).await.1, WsCloseCode::from(4008));
    assert!(pending.released.load(Ordering::SeqCst));
  }
}

#[tokio::test(start_paused = true)]
async fn lingers_after_pre_hello_drop_panic() {
  let (log, _guard) = capture_log();
  let mut pending = probe(AuthAction::Stall, true).await;
  let (binary, code, _) = closed(&mut pending.socket).await;
  assert_eq!(binary, [close_frame(12)]);
  assert_eq!(code, WsCloseCode::from(4012));
  let stream = pending.socket.get_mut();
  assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
  stream.write_all(b"drained").await.unwrap();
  assert!(pending.released.load(Ordering::SeqCst));
  assert_failure_line(&log, "request context drop panicked panic=the panic payload is withheld");
  assert!(!log.text().contains("panic while stopping"), "{}", log.text());
}

#[tokio::test(start_paused = true)]
async fn reports_request_drop_panic_after_authentication_starts() {
  for (action, code) in [
    (AuthAction::Accept, 4008),
    (AuthAction::Reject, 4008),
    (AuthAction::Stall, 4012),
  ] {
    let (log, _guard) = capture_log();
    let mut pending = probe(action, true).await;
    send(&mut pending.socket, hello_frame()).await;
    assert_eq!(closed(&mut pending.socket).await.1, WsCloseCode::from(code));
    assert!(pending.released.load(Ordering::SeqCst));
    assert_failure_line(&log, "request context drop panicked panic=the panic payload is withheld");
    assert!(!log.text().contains("panic while stopping"), "{}", log.text());
  }
}

#[tokio::test(start_paused = true)]
async fn logs_only_the_authenticator_panic_when_the_context_drop_also_panics() {
  let (log, _guard) = capture_log();
  let mut pending = probe(AuthAction::Panic, true).await;
  send(&mut pending.socket, hello_frame()).await;
  assert_eq!(closed(&mut pending.socket).await.1, WsCloseCode::from(4008));
  assert!(pending.released.load(Ordering::SeqCst));
  assert_failure_line(&log, "authenticator panicked panic=auth probe");
  assert!(!log.text().contains("request context drop panicked"), "{}", log.text());
}

#[tokio::test(start_paused = true)]
async fn reports_request_drop_panic_on_bad_hello() {
  let (log, _guard) = capture_log();
  let mut pending = probe(AuthAction::Stall, true).await;
  send(&mut pending.socket, heartbeat_frame(0x04, &[])).await;
  assert_eq!(closed(&mut pending.socket).await.1, WsCloseCode::from(4001));
  assert!(pending.released.load(Ordering::SeqCst));
  assert_failure_line(&log, "request context drop panicked panic=the panic payload is withheld");
  assert!(!log.text().contains("panic while stopping"), "{}", log.text());
}

#[tokio::test(start_paused = true)]
async fn reports_request_drop_panic_on_lost_connection() {
  for during_auth in [false, true] {
    let (log, _guard) = capture_log();
    let Probe {
      mut socket,
      released,
      auth,
      ..
    } = probe(AuthAction::Stall, true).await;
    if during_auth {
      send(&mut socket, hello_frame()).await;
      timeout(EXPECT_WITHIN, auth.entered.notified()).await.unwrap();
    }
    socket.get_mut().shutdown().await.unwrap();
    let mut bytes = Vec::new();
    timeout(EXPECT_WITHIN, socket.get_mut().read_to_end(&mut bytes))
      .await
      .unwrap()
      .unwrap();
    assert!(bytes.is_empty(), "{bytes:?}");
    assert!(released.load(Ordering::SeqCst));
    assert_failure_line(&log, "request context drop panicked panic=the panic payload is withheld");
    assert!(!log.text().contains("panic while stopping"), "{}", log.text());
  }
}

#[tokio::test(start_paused = true)]
async fn logs_only_the_authenticator_drop_panic_when_the_context_drop_also_panics() {
  let (log, _guard) = capture_log();
  let mut pending = probe(AuthAction::StallPanickingOnDrop, true).await;
  send(&mut pending.socket, hello_frame()).await;
  timeout(EXPECT_WITHIN, pending.auth.entered.notified()).await.unwrap();
  assert_eq!(closed(&mut pending.socket).await.1, WsCloseCode::from(4012));
  assert!(pending.released.load(Ordering::SeqCst));
  assert_failure_line(&log, "authenticator panicked panic=panic while stopping");
  assert!(!log.text().contains("request context drop panicked"), "{}", log.text());
}

#[tokio::test]
async fn passes_supplied_peer_to_authenticator() {
  let peer = SocketAddr::from(([192, 0, 2, 17], 1234));
  let auth = Recording::answering(Some(Ok(Principal::anonymous())));
  let (endpoint, _) = recording_with(
    &Registry::new(),
    Services::new(),
    SessionConfig::default(),
    Arc::clone(&auth),
    Arc::new(AllowAll),
  );
  let mut socket = hosted_upgrade(endpoint, peer, |_| {}).await;
  established(&mut socket).await;
  assert_eq!(auth.seen()[0].peer, Some(peer));
}

#[tokio::test]
async fn passes_request_extensions_to_authenticator() {
  let peer = SocketAddr::from(([192, 0, 2, 17], 1234));
  let auth = Recording::answering(Some(Ok(Principal::anonymous())));
  let (endpoint, _) = recording_with(
    &Registry::new(),
    Services::new(),
    SessionConfig::default(),
    Arc::clone(&auth),
    Arc::new(AllowAll),
  );
  let mut socket = hosted_upgrade(endpoint, peer, |extensions| {
    extensions.insert(7_u64);
  })
  .await;
  established(&mut socket).await;
  assert_eq!(auth.seen()[0].extension, Some(7));
}

#[tokio::test]
async fn gives_the_authenticator_the_credential_and_the_upgrade_request() {
  let authenticator = Recording::answering(Some(Ok(Principal::for_user("u-42"))));
  let (mut socket, local, ending) = connect_to(Registry::new(), Arc::clone(&authenticator), SessionConfig::default()).await;
  send(&mut socket, bearer_hello()).await;
  assert_eq!(next_welcome(&mut socket).await.get(&36), Some(&Value::Text("u-42".into())));
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
  assert_eq!(
    authenticator.seen(),
    [Seen {
      scheme: Some("bearer".into()),
      header: Some(b"yes".to_vec()),
      cookie: Some("c00kie".into()),
      peer: Some(local),
      extension: None,
    }]
  );
}

#[tokio::test]
async fn keeps_reading_the_transport_while_the_authenticator_runs() {
  let authenticator = Recording::answering(None);
  let (mut socket, _, ending) = connect_to(Registry::new(), Arc::clone(&authenticator), SessionConfig::default()).await;
  send(&mut socket, bearer_hello()).await;
  eventually(|| !authenticator.seen().is_empty(), "the authenticator runs").await;
  send(&mut socket, close_frame(0)).await;
  mirrored_client_close(&mut socket, ending).await;
  assert_eq!(authenticator.seen().len(), 1);
}

#[tokio::test]
async fn closes_a_slow_authenticator_with_handshake_timeout() {
  let (mut socket, _, ending) = connect_to(Registry::new(), Recording::answering(None), short_timeout()).await;
  send(&mut socket, bearer_hello()).await;
  let (binary, ws_code, _) = closed(&mut socket).await;
  assert_eq!(binary, [close_frame(12)]);
  assert_eq!(ws_code, WsCloseCode::from(4012));
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      by: Side::Server,
      ..
    }
  ));
}

#[tokio::test]
async fn closes_before_welcome_when_the_authenticator_returns_an_invalid_user_id() {
  use pavia_proto::user_id::MAX_USER_ID_BYTES;

  for user in [
    String::new(),
    "x".repeat(MAX_USER_ID_BYTES + 1),
    "é".repeat(MAX_USER_ID_BYTES / 2 + 1),
  ] {
    let (log, _logging) = capture_log();
    let registry = Registry::new();
    let auth = Recording::answering(Some(Ok(Principal::for_user(&user))));
    let (mut socket, _, ending) = connect_to(registry.clone(), auth, SessionConfig::default()).await;
    send(&mut socket, bearer_hello()).await;
    assert_eq!(
      next_message(&mut socket, "CLOSE").await,
      Message::Binary(close_frame(8).into())
    );
    let (remaining, code, _) = closed(&mut socket).await;
    assert!(remaining.is_empty());
    assert_eq!(code, WsCloseCode::from(4008));
    assert_eq!(
      ending.await.unwrap(),
      Ending::Closed {
        code: CloseCode::Internal,
        msg: None,
        by: Side::Server
      }
    );
    assert!(registry.is_empty());
    let text = log.text();
    let errors: Vec<_> = text.lines().filter(|line| line.contains("ERROR")).collect();
    assert_eq!(errors.len(), 1, "{text}");
    assert!(errors[0].contains(&format!("length={}", user.len())), "{text}");
    assert!(errors[0].contains(&format!("limit={MAX_USER_ID_BYTES}")), "{text}");
    if !user.is_empty() {
      assert!(!text.contains(&user));
    }
  }
}

enum PanicAt {
  Construction,
  FirstPoll,
  AfterYield,
}

impl Authenticator for PanicAt {
  fn schemes(&self) -> &[String] {
    &[]
  }

  fn authenticate(
    &self,
    auth: Option<&Auth>,
    _: &RequestContext,
  ) -> impl Future<Output = Result<Principal, AuthFailure>> + Send {
    let bad = !matches!(&auth.unwrap().token, pavia_proto::frame::Token::Text(value) if value == "good");
    if bad && matches!(self, Self::Construction) {
      std::panic::panic_any(long_panic());
    }
    async move {
      if bad {
        if matches!(self, Self::AfterYield) {
          tokio::task::yield_now().await;
        }
        std::panic::panic_any(long_panic());
      }
      Ok(Principal::anonymous())
    }
  }
}

struct PendingAuthentication;

impl Authenticator for PendingAuthentication {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    let _guard = PanicOnDrop;
    std::future::pending().await
  }
}

#[tokio::test(start_paused = true)]
async fn authenticator_panic_on_drop_at_the_handshake_deadline_still_ends_the_session() {
  let (log, _guard) = capture_log();
  let (endpoint, mut endings) = recording_with(
    &Registry::new(),
    Services::new(),
    short_timeout(),
    Arc::new(PendingAuthentication),
    Arc::new(AllowAll),
  );
  let (client, server) = tokio::io::duplex(4096);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  send(&mut socket, bearer_hello()).await;
  let (binary, code, _) = closed(&mut socket).await;
  assert_eq!(binary, [close_frame(12)]);
  assert_eq!(code, WsCloseCode::from(4012));
  assert!(matches!(
    timeout(EXPECT_WITHIN, endings.recv()).await.unwrap().unwrap(),
    Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      by: Side::Server,
      ..
    }
  ));
  assert_failure_line(&log, "authenticator panicked panic=panic while stopping");
}

#[tokio::test]
async fn authenticator_panic_closes_only_that_session_with_internal() {
  for when in [PanicAt::Construction, PanicAt::FirstPoll, PanicAt::AfterYield] {
    let (log, _guard) = capture_log();
    let registry = Registry::new();
    let (address, ending) = listen_with(registry.clone(), SessionConfig::default(), Arc::new(when)).await;
    let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
    send(&mut socket, hello_with_bearer(b"fail")).await;
    let (binary, code, reason) = closed(&mut socket).await;
    assert_eq!(binary, [close_frame(8)]);
    assert_eq!(code, WsCloseCode::from(4008));
    assert!(reason.is_empty());
    assert_eq!(
      ending.await.unwrap(),
      Ending::Closed {
        code: CloseCode::Internal,
        msg: None,
        by: Side::Server,
      }
    );
    assert!(registry.is_empty());
    assert_eq!(lines_naming(&log, "ERROR"), 1);
    assert_eq!(lines_naming(&log, "authenticator panicked"), 1);
    assert_cut_panic(&log.text());
    let mut next = open(TcpStream::connect(address).await.unwrap()).await;
    send(&mut next, bearer_hello()).await;
    next_welcome(&mut next).await;
  }
}

#[tokio::test]
async fn welcomes_and_indexes_a_user_at_the_byte_limit() {
  let user = "x".repeat(pavia_proto::user_id::MAX_USER_ID_BYTES);
  let registry = Registry::new();
  let auth = Recording::answering(Some(Ok(Principal::for_user(&user))));
  let (mut socket, _, ending) = connect_to(registry.clone(), auth, SessionConfig::default()).await;
  send(&mut socket, bearer_hello()).await;
  let header = next_welcome(&mut socket).await;
  assert_eq!(header.get(&36), Some(&Value::Text(user.clone())));
  let id = welcome_id(&header);
  eventually(
    || registry.user_sessions(&user) == std::slice::from_ref(&id),
    "the user is registered after WELCOME",
  )
  .await;
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
}

#[test]
fn closes_with_internal_when_the_session_id_cannot_be_generated() {
  let (log, _logging) = capture_log();
  let failed = std::io::Error::other("no entropy");
  let input = authenticated(&Principal::for_user("ada"), Err(failed));
  let text = log.text();
  let errors: Vec<_> = text.lines().filter(|line| line.contains("ERROR")).collect();
  assert_eq!(errors.len(), 1, "{text}");
  assert!(errors[0].contains("session ID could not be generated"), "{text}");
  assert!(errors[0].contains("no entropy"), "{text}");
  assert!(!text.contains("ada"));
  assert!(matches!(
    input,
    Input::Command(Command::Close {
      code: CloseCode::Internal,
      msg: None
    })
  ));
}

#[test]
fn hands_the_generated_id_and_user_to_the_session() {
  let id = SessionId::from_random([7; 16]);
  let input = authenticated(&Principal::for_user("ada"), Ok(id.clone()));
  assert!(matches!(
    input,
    Input::Authenticated { session, user: Some(user) } if session == id && user.as_str() == "ada"
  ));
}

fn fast_heartbeat() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.heartbeat = Duration::from_millis(200);
  config
}

async fn welcomed(config: SessionConfig) -> (Socket, oneshot::Receiver<Ending>) {
  let (socket, ending, _) = welcomed_in(&Registry::new(), config).await;
  (socket, ending)
}

#[tokio::test]
async fn pings_an_idle_session_every_heartbeat() {
  let (mut socket, _) = welcomed(fast_heartbeat()).await;
  let start = std::time::Instant::now();
  tokio::time::timeout(Duration::from_secs(3), async {
    for _ in 0..4 {
      let message = socket.next().await.unwrap().unwrap();
      assert_eq!(message, Message::binary(heartbeat_frame(0x04, &[])));
    }
  })
  .await
  .expect("four PINGs arrive");
  let elapsed = start.elapsed();
  assert!(elapsed >= Duration::from_millis(700), "{elapsed:?}");
  assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

fn short_idle() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.heartbeat = Duration::from_millis(100);
  config.idle_timeout = Duration::from_millis(300);
  config
}

#[tokio::test]
async fn closes_a_silent_client_with_idle_timeout() {
  let start = std::time::Instant::now();
  let (mut socket, ending) = welcomed(short_idle()).await;
  let (binary, ws_code, _) = tokio::time::timeout(Duration::from_secs(3), closed(&mut socket))
    .await
    .expect("the server closes");
  let elapsed = start.elapsed();
  assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
  assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
  let (close, pings) = binary.split_last().expect("CLOSE was sent");
  assert!(pings.iter().all(|ping| *ping == heartbeat_frame(0x04, &[])), "{pings:02x?}");
  assert_eq!(*close, close_frame(5));
  assert_eq!(ws_code, WsCloseCode::from(4005));
  assert!(matches!(
    ending.await.unwrap(),
    Ending::Closed {
      code: CloseCode::IdleTimeout,
      by: Side::Server,
      ..
    }
  ));
}

#[tokio::test]
async fn keeps_a_client_that_answers_every_ping() {
  let mut config = short_idle();
  config.idle_timeout = Duration::from_secs(1);
  let (mut socket, _) = welcomed(config).await;
  let held = tokio::time::timeout(Duration::from_secs(2), async {
    loop {
      match socket.next().await.unwrap().unwrap() {
        Message::Binary(ping) if ping == heartbeat_frame(0x04, &[]) => {
          send(&mut socket, heartbeat_frame(0x05, &[])).await;
        }
        other => panic!("unexpected {other:?}"),
      }
    }
  })
  .await;
  assert!(held.is_err());
}

#[tokio::test]
async fn reads_a_waiting_message_before_a_passed_idle_deadline() {
  let mut config = short_idle();
  config.idle_timeout = Duration::from_millis(200);
  let (mut socket, _) = welcomed(config).await;
  for _ in 0..10 {
    send(&mut socket, heartbeat_frame(0x04, &[7])).await;
    std::thread::sleep(Duration::from_millis(300));
    loop {
      match socket.next().await.unwrap().unwrap() {
        Message::Binary(pong) if pong == heartbeat_frame(0x05, &[7]) => break,
        Message::Binary(ping) if ping == heartbeat_frame(0x04, &[]) => {}
        other => panic!("unexpected {other:?}"),
      }
    }
  }
}

#[tokio::test]
async fn mirrors_a_close_waiting_past_the_idle_deadline() {
  let mut config = short_idle();
  config.idle_timeout = Duration::from_millis(200);
  for _ in 0..10 {
    let (mut socket, ending) = welcomed(config.clone()).await;
    send(&mut socket, close_frame(0)).await;
    std::thread::sleep(Duration::from_millis(300));
    let binary = mirrored_client_close(&mut socket, ending).await;
    assert!(binary.iter().all(|ping| *ping == heartbeat_frame(0x04, &[])), "{binary:02x?}");
  }
}

#[tokio::test]
async fn answers_a_ping_with_its_data() {
  let (mut socket, _) = welcomed(SessionConfig::default()).await;
  let data = [1, 2, 3, 4, 5, 6, 7, 8];
  send(&mut socket, heartbeat_frame(0x04, &data)).await;
  assert_eq!(
    socket.next().await.unwrap().unwrap(),
    Message::binary(heartbeat_frame(0x05, &data))
  );
}

#[tokio::test]
async fn closes_a_length_above_max_frame_with_frame_too_large_from_the_prefix() {
  let (mut socket, ending) = connect_with(floor_frame()).await;
  let prefix_of_65537 = vec![0x00, 0x04, 0x00, 0x80, 0x01, 0x00, 0x01];
  send(&mut socket, prefix_of_65537).await;
  closed_by_server(&mut socket, ending, CloseCode::FrameTooLarge).await;
}

#[tokio::test]
async fn closes_a_message_above_twice_max_frame_with_protocol_error() {
  let (mut socket, ending) = connect_with(floor_frame()).await;
  send(&mut socket, vec![0; 131_073]).await;
  closed_by_server(&mut socket, ending, CloseCode::ProtocolError).await;
}

#[tokio::test]
async fn closes_a_fragmented_message_above_twice_max_frame_with_protocol_error() {
  let (mut socket, ending) = connect_with(floor_frame()).await;
  let first = Frame::message(vec![0; 70_000], OpCode::Data(Data::Binary), false);
  let second = Frame::message(vec![0; 70_000], OpCode::Data(Data::Continue), true);
  socket.send(Message::Frame(first)).await.unwrap();
  socket.send(Message::Frame(second)).await.unwrap();
  closed_by_server(&mut socket, ending, CloseCode::ProtocolError).await;
}

fn notify_frame(payload_length: usize) -> Vec<u8> {
  let mut frame = vec![0x02, 0x20, 0x00];
  frame.extend((u32::try_from(payload_length).unwrap() | 0x8000_0000).to_be_bytes());
  let mut payload = vec![0x04, 0xa1, 0x02, 0x61, b'm'];
  payload.resize(payload_length, 0);
  frame.extend(payload);
  frame
}

async fn welcomes_a_pipelined_message(message: Vec<u8>) {
  let (mut socket, ending) = connect_with(floor_frame()).await;
  send(&mut socket, message).await;
  assert_eq!(next_welcome(&mut socket).await.len(), 7);
  send(&mut socket, close_frame(0)).await;
  assert!(mirrored_client_close(&mut socket, ending).await.is_empty());
}

#[tokio::test]
async fn accepts_a_max_frame_payload_pipelined_behind_hello() {
  let mut message = hello_frame();
  message.extend(notify_frame(65_536));
  welcomes_a_pipelined_message(message).await;
}

#[tokio::test]
async fn accepts_a_message_of_exactly_twice_max_frame() {
  let mut message = hello_frame();
  message.extend(notify_frame(65_536));
  let rest = 131_072 - message.len();
  message.extend(notify_frame(rest - 7));
  assert_eq!(message.len(), 131_072);
  welcomes_a_pipelined_message(message).await;
}

#[tokio::test]
async fn delivers_the_close_to_a_client_still_sending_a_refused_message() {
  let (mut socket, ending) = connect_with(floor_frame()).await;
  send(&mut socket, vec![0; 4 << 20]).await;
  closed_by_server(&mut socket, ending, CloseCode::ProtocolError).await;
}

#[tokio::test]
async fn registers_at_welcome_and_removes_when_the_session_ends() {
  let registry = Registry::new();
  let authenticator = Recording::answering(None);
  let (mut socket, _, _) = connect_to(registry.clone(), Arc::clone(&authenticator), SessionConfig::default()).await;
  send(&mut socket, bearer_hello()).await;
  eventually(|| !authenticator.seen().is_empty(), "the authenticator runs").await;
  assert!(registry.is_empty());
  let (mut socket, ending, id) = welcomed_in(&registry, SessionConfig::default()).await;
  eventually(|| registry.len() == 1, "the session is registered after WELCOME").await;
  assert!(registry.get(&id).is_some());
  send(&mut socket, heartbeat_frame(0x04, b"1")).await;
  assert_eq!(
    socket.next().await.unwrap().unwrap(),
    Message::binary(heartbeat_frame(0x05, b"1"))
  );
  assert!(registry.get(&id).is_some(), "a later send must keep the session registered");
  send(&mut socket, close_frame(0)).await;
  mirrored_client_close(&mut socket, ending).await;
  assert!(registry.is_empty());
  assert!(registry.get(&id).is_none());
}

#[tokio::test]
async fn never_registers_a_rejected_session() {
  let registry = Registry::new();
  let authenticator = Recording::answering(Some(Err(AuthFailure::Forbidden)));
  let (mut socket, _, ending) = connect_to(registry.clone(), authenticator, SessionConfig::default()).await;
  send(&mut socket, bearer_hello()).await;
  let _ = closed(&mut socket).await;
  assert!(matches!(ending.await.unwrap(), Ending::Rejected { .. }));
  assert!(registry.is_empty());
}

type Boxed = Pin<Box<dyn Future<Output = ()> + Send>>;

fn recording(
  registry: &Registry,
  methods: Services,
  config: SessionConfig,
) -> (
  Endpoint<impl Fn(Transport) -> Boxed + Clone + Send + Sync + 'static>,
  mpsc::UnboundedReceiver<Ending>,
) {
  recording_with(registry, methods, config, Arc::new(Permissive), Arc::new(AllowAll))
}

/// Records every ending with the supplied authentication and authorization policies.
fn recording_with<A: Authenticator + 'static, Z: Authorizer + 'static>(
  registry: &Registry,
  methods: Services,
  config: SessionConfig,
  auth: Arc<A>,
  authorizer: Arc<Z>,
) -> (
  Endpoint<impl Fn(Transport) -> Boxed + Clone + Send + Sync + 'static>,
  mpsc::UnboundedReceiver<Ending>,
) {
  let (ended, endings) = mpsc::unbounded_channel();
  let methods = Arc::new(methods);
  let registry = registry.clone();
  let config = config.validate().unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| -> Boxed {
    let registry = registry.clone();
    let ended = ended.clone();
    let methods = Arc::clone(&methods);
    let auth = Arc::clone(&auth);
    let authorizer = Arc::clone(&authorizer);
    Box::pin(async move {
      let _ = ended.send(run_session(transport, &registry, &methods, &*auth, &authorizer).await);
    })
  });
  (endpoint, endings)
}

/// Opens a duplex client using the default CBOR codec.
async fn welcomed_over_duplex<H, F>(endpoint: &Endpoint<H>) -> (WebSocketStream<DuplexStream>, SessionId)
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  welcomed_over_duplex_with(endpoint, b"cbor").await
}

/// Opens a duplex client using the given codec.
async fn welcomed_over_duplex_with<H, F>(endpoint: &Endpoint<H>, codec: &[u8; 4]) -> (WebSocketStream<DuplexStream>, SessionId)
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let (client, server) = tokio::io::duplex(4096);
  let endpoint = endpoint.clone();
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  send(&mut socket, hello_frame_with(codec)).await;
  let id = welcome_id(&next_welcome(&mut socket).await);
  (socket, id)
}

#[tokio::test]
async fn handlers_change_only_their_own_sessions_group_membership() {
  let registry = Registry::new();
  let mut methods = Services::new();
  let join = Handler::with_context(0, |context: HandlerContext, _| async move {
    context
      .join_group(&GroupName::parse("room:42").unwrap())
      .map(Arg::Bool)
      .map_err(HandlerError::unexpected)
  });
  let leave = Handler::with_context(0, |context: HandlerContext, _| async move {
    Ok(Arg::Bool(context.leave_group("room:42")))
  });
  methods
    .registry
    .register_server_method("room/join", MethodEntry::call(join))
    .unwrap();
  methods
    .registry
    .register_server_method("room/leave", MethodEntry::call(leave))
    .unwrap();
  let (endpoint, mut endings) = recording(&registry, methods, SessionConfig::default());
  let (mut first, first_id) = welcomed_over_duplex(&endpoint).await;
  let (mut second, second_id) = welcomed_over_duplex(&endpoint).await;
  for socket in [&mut first, &mut second] {
    send(socket, call_frame(2, "room/join", &[0x80])).await;
    let answer = next_answer(socket).await;
    assert_eq!((answer.stream, answer.frame_type, answer.data), (2, 0x13, vec![0xf5]));
  }
  let members = registry.group_members("room:42");
  assert_eq!(members.len(), 2);
  assert!(members.contains(&first_id));
  assert!(members.contains(&second_id));
  send(&mut first, close_frame(0)).await;
  assert_eq!(
    closed_with(&collect(&mut endings, 1).await, CloseCode::Normal, Side::Client),
    1
  );
  assert_eq!(registry.group_members("room:42"), [second_id]);
  send(&mut second, call_frame(4, "room/leave", &[0x80])).await;
  let answer = next_answer(&mut second).await;
  assert_eq!((answer.stream, answer.frame_type, answer.data), (4, 0x13, vec![0xf5]));
  assert!(registry.group_members("room:42").is_empty());
}

async fn collect(endings: &mut mpsc::UnboundedReceiver<Ending>, count: usize) -> Vec<Ending> {
  let mut collected = Vec::with_capacity(count);
  let _ = tokio::time::timeout(EXPECT_WITHIN, async {
    while collected.len() < count {
      let Some(ending) = endings.recv().await else {
        break;
      };
      collected.push(ending);
    }
  })
  .await;
  assert_eq!(collected.len(), count, "sessions that reported an ending");
  collected
}

fn closed_with(endings: &[Ending], code: CloseCode, by: Side) -> usize {
  endings
    .iter()
    .filter(|ending| matches!(ending, Ending::Closed { code: ended, by: side, .. } if *ended == code && *side == by))
    .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaves_the_registry_empty_after_ten_thousand_sessions() {
  let registry = Registry::new();
  let auth = Recording::answering(Some(Ok(Principal::for_user("shared"))));
  let (endpoint, mut endings) = recording_with(&registry, Services::new(), SessionConfig::default(), auth, Arc::new(AllowAll));
  let mut clients = tokio::task::JoinSet::new();
  let shared = GroupName::parse("g").unwrap();
  for client in 0..50 {
    let shared = shared.clone();
    let endpoint = endpoint.clone();
    let registry = registry.clone();
    clients.spawn(async move {
      for cycle in 0..200 {
        let (mut socket, id) = welcomed_over_duplex(&endpoint).await;
        eventually(|| registry.get(&id).is_some(), "the session is registered after WELCOME").await;
        assert!(registry.user_sessions("shared").contains(&id));
        assert_eq!(registry.add_to_group(&id, &shared), Ok(true));
        let personal = GroupName::parse(id.as_str()).unwrap();
        assert_eq!(registry.add_to_group(&id, &personal), Ok(true));
        if (client + cycle) % 2 == 0 {
          send(&mut socket, close_frame(0)).await;
          while let Some(Ok(message)) = socket.next().await {
            if message.is_close() {
              break;
            }
          }
        }
      }
    });
  }
  while let Some(finished) = clients.join_next().await {
    finished.unwrap();
  }
  collect(&mut endings, 10_000).await;
  eventually(|| registry.is_empty(), "every session leaves the registry").await;
  assert_eq!(registry.group_count(), 0);
  assert_eq!(registry.user_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removes_a_session_once_when_its_close_meets_the_idle_timeout() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.heartbeat = Duration::from_millis(5);
  config.idle_timeout = Duration::from_millis(20);
  let (endpoint, mut endings) = recording(&registry, Services::new(), config);
  for cycle in 0..200 {
    let (mut socket, _) = welcomed_over_duplex(&endpoint).await;
    tokio::time::sleep(Duration::from_micros(cycle * 200)).await;
    let _ = socket.send(Message::binary(close_frame(0))).await;
    drop(socket);
  }
  let endings = collect(&mut endings, 200).await;
  let idle = closed_with(&endings, CloseCode::IdleTimeout, Side::Server);
  let by_client = closed_with(&endings, CloseCode::Normal, Side::Client);
  assert!(
    idle > 0 && by_client > 0,
    "idle {idle}, client close {by_client}: the close never met the timer"
  );
  eventually(|| registry.is_empty(), "every session leaves the registry").await;
}

struct ProbedWrites<P> {
  inner: DuplexStream,
  probe: P,
}

impl<P: Unpin> AsyncRead for ProbedWrites<P> {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_read(cx, buf)
  }
}

impl<P: FnMut() -> io::Result<()> + Unpin> AsyncWrite for ProbedWrites<P> {
  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    if let Err(error) = (self.probe)() {
      return Poll::Ready(Err(error));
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

struct BreakingWrites(Arc<AtomicBool>);

impl Authenticator for BreakingWrites {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    self.0.store(true, Ordering::SeqCst);
    Ok(Principal::anonymous())
  }
}

#[tokio::test]
async fn never_registers_a_session_whose_welcome_cannot_be_written() {
  let registry = Registry::new();
  let failing = Arc::new(AtomicBool::new(false));
  let registered_at_failure = Arc::new(Mutex::new(None));
  let (ended, ending) = oneshot::channel();
  let ended = Arc::new(Mutex::new(Some(ended)));
  let config = SessionConfig::default().validate().unwrap();
  let sessions = registry.clone();
  let authenticator = Arc::new(BreakingWrites(Arc::clone(&failing)));
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| -> Boxed {
    let registry = sessions.clone();
    let authenticator = Arc::clone(&authenticator);
    let ended = ended.lock().unwrap().take();
    Box::pin(async move {
      let ending = run_session(transport, &registry, &Services::new(), &*authenticator, &Arc::new(AllowAll)).await;
      if let Some(ended) = ended {
        let _ = ended.send(ending);
      }
    })
  });
  let (client, server) = tokio::io::duplex(4096);
  let probed = registry.clone();
  let failure = Arc::clone(&registered_at_failure);
  let server = ProbedWrites {
    inner: server,
    probe: move || {
      if failing.load(Ordering::SeqCst) {
        failure.lock().unwrap().get_or_insert(probed.len());
        return Err(io::ErrorKind::BrokenPipe.into());
      }
      Ok(())
    },
  };
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  send(&mut socket, hello_frame()).await;
  let ending = tokio::time::timeout(EXPECT_WITHIN, ending).await.unwrap().unwrap();
  assert_eq!(ending, Ending::TransportLost);
  assert_eq!(*registered_at_failure.lock().unwrap(), Some(0));
  assert!(registry.is_empty());
}

fn refuses_late_notification(handle: &Handle) -> bool {
  let late = Command::Notify {
    method: "late".to_owned(),
    data: Bytes::new(),
  };
  handle.send(late).now_or_never().is_some_and(|sent| sent.is_err())
}

#[tokio::test]
async fn refuses_commands_while_the_closing_frame_is_written() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let armed: Arc<Mutex<Option<Handle>>> = Arc::default();
  let refused = Arc::new(Mutex::new(None));
  let (probed, probe_armed, probe_refused) = (registry.clone(), Arc::clone(&armed), Arc::clone(&refused));
  let (client, server) = tokio::io::duplex(4096);
  let server = ProbedWrites {
    inner: server,
    probe: move || {
      if let Some(handle) = probe_armed.lock().unwrap().take() {
        *probe_refused.lock().unwrap() = Some((probed.is_empty(), refuses_late_notification(&handle)));
      }
      Ok(())
    },
  };
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  let id = established(&mut socket).await;
  *armed.lock().unwrap() = registry.get(&id);
  send(&mut socket, close_frame(0)).await;
  collect(&mut endings, 1).await;
  assert_eq!(*refused.lock().unwrap(), Some((true, true)));
}

#[tokio::test]
async fn refuses_commands_once_a_failed_write_ends_the_session() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let armed: Arc<Mutex<Option<(Handle, bool)>>> = Arc::default();
  let refused = Arc::new(Mutex::new(None));
  let (probed, probe_armed, probe_refused) = (registry.clone(), Arc::clone(&armed), Arc::clone(&refused));
  let (client, server) = tokio::io::duplex(4096);
  let server = ProbedWrites {
    inner: server,
    probe: move || {
      let mut armed = probe_armed.lock().unwrap();
      match armed.take() {
        Some((handle, false)) => {
          *armed = Some((handle, true));
          Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        Some((handle, true)) => {
          *probe_refused.lock().unwrap() = Some((probed.is_empty(), refuses_late_notification(&handle)));
          Ok(())
        }
        None => Ok(()),
      }
    },
  };
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  let id = established(&mut socket).await;
  *armed.lock().unwrap() = Some((registry.get(&id).unwrap(), false));
  let pings = [heartbeat_frame(0x04, &[1]), heartbeat_frame(0x04, &[2])].concat();
  send(&mut socket, pings).await;
  collect(&mut endings, 1).await;
  assert_eq!(*refused.lock().unwrap(), Some((true, true)));
}

fn call_frame(stream: u8, method: &str, data: &[u8]) -> Vec<u8> {
  call_frame_shaped(stream, method, 0, data)
}

fn call_frame_shaped(stream: u8, method: &str, shape: u8, data: &[u8]) -> Vec<u8> {
  let mut header = method_header(method, 2);
  header.extend([0x05, shape]);
  method_frame(stream, 0x10, &header, data)
}

fn method_header(method: &str, entries: u8) -> Vec<u8> {
  let mut header = vec![0xa0 + entries, 0x02, 0x60 + u8::try_from(method.len()).unwrap()];
  header.extend(method.as_bytes());
  header
}

fn method_frame(stream: u8, frame_type: u8, header: &[u8], data: &[u8]) -> Vec<u8> {
  let mut payload = vec![u8::try_from(header.len()).unwrap()];
  payload.extend(header);
  payload.extend(data);
  let length = u32::try_from(payload.len()).unwrap();
  let mut frame = Vec::new();
  if stream >= 64 {
    frame.push(0x40);
  }
  frame.extend([stream, frame_type, 0x00]);
  match u8::try_from(length) {
    Ok(short) => frame.extend([0x40, short]),
    Err(_) => frame.extend((0x8000_0000 | length).to_be_bytes()),
  }
  frame.extend(payload);
  frame
}

struct Answer {
  stream: u64,
  frame_type: u8,
  header: BTreeMap<u64, Value>,
  data: Vec<u8>,
}

async fn next_message<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, what: &str) -> Message {
  tokio::time::timeout(EXPECT_WITHIN, socket.next())
    .await
    .expect(what)
    .unwrap()
    .unwrap()
}

async fn next_answer<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> Answer {
  let Message::Binary(message) = next_message(socket, "an answer").await else {
    panic!("expected a binary message");
  };
  answer_in(&message)
}

fn answer_in(message: &[u8]) -> Answer {
  let mut rest = message;
  let stream = varint(&mut rest);
  let frame_type = rest[0];
  rest = &rest[2..];
  let _payload = varint(&mut rest);
  let header_length = usize::try_from(varint(&mut rest)).unwrap();
  let header = if header_length == 0 {
    BTreeMap::new()
  } else {
    header_map(&rest[..header_length])
  };
  Answer {
    stream,
    frame_type,
    header,
    data: rest[header_length..].to_vec(),
  }
}

fn assert_refused(answer: &Answer, stream: u64, code: u8) {
  assert_eq!((answer.stream, answer.frame_type), (stream, 0x14));
  assert_eq!(answer.header[&6], Value::from(code));
  assert_eq!(answer.header.get(&45), Some(&Value::Bool(true)));
}

fn assert_error(answer: &Answer, stream: u64, code: u8) {
  assert_eq!((answer.stream, answer.frame_type), (stream, 0x14));
  assert_eq!(answer.header[&6], Value::from(code));
  assert_eq!(answer.header.get(&45), None);
}

fn chat() -> (Arc<Services>, Arc<AtomicUsize>) {
  let runs = Arc::new(AtomicUsize::new(0));
  let counted = Arc::clone(&runs);
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/send",
      MethodEntry::call(Handler::new(2, move |arguments: Vec<Arg>| {
        counted.fetch_add(1, Ordering::SeqCst);
        async move {
          let [Arg::Text(room), Arg::Text(text)] = arguments.as_slice() else {
            return Arg::Null;
          };
          Arg::Text(format!("{room}:{text}"))
        }
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  methods
    .registry
    .register_server_method("chat/typing", MethodEntry::notify(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  methods
    .registry
    .register_server_method(
      "chat/crash",
      MethodEntry::call(Handler::new(0, |_| async { panic!("the handler fails") })),
    )
    .unwrap();
  (Arc::new(methods), runs)
}

async fn serving(methods: Arc<Services>) -> Socket {
  serving_with(methods, SessionConfig::default()).await
}

async fn serving_with(methods: Arc<Services>, config: SessionConfig) -> Socket {
  serving_as(methods, config, Arc::new(AllowAll)).await.0
}

async fn serving_as<Z: Authorizer + 'static>(
  methods: Arc<Services>,
  config: SessionConfig,
  authorizer: Arc<Z>,
) -> (Socket, SessionId) {
  let (address, _) = listen_serving(Registry::new(), methods, config, Arc::new(Permissive), authorizer).await;
  let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
  let session = established(&mut socket).await;
  (socket, session)
}

async fn serving_in_json(methods: Arc<Services>) -> Socket {
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Json];
  welcoming(Registry::new(), methods, config, hello_frame_with(b"json")).await.0
}

async fn welcoming(
  registry: Registry,
  methods: Arc<Services>,
  config: SessionConfig,
  hello: Vec<u8>,
) -> (Socket, BTreeMap<u64, Value>) {
  let (address, _) = listen_serving(registry, methods, config, Arc::new(Permissive), Arc::new(AllowAll)).await;
  let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
  send(&mut socket, hello).await;
  let welcome = next_welcome(&mut socket).await;
  (socket, welcome)
}

const GENERAL_HELLO: &[u8] = &[
  0x82, 0x67, b'g', b'e', b'n', b'e', b'r', b'a', b'l', 0x65, b'h', b'e', b'l', b'l', b'o',
];

#[tokio::test]
async fn answers_a_call_with_the_handler_result() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  let expected = [&[0x6d][..], b"general:hello"].concat();
  assert_eq!(answer.data, expected);
  assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn compatible_arguments_reach_calls_and_notifications() {
  use crate::test_support::{Event, newer_event, received_event};

  #[derive(pavia_contract::Contract)]
  enum Closed {
    Idle,
  }

  for codec in [Codec::Cbor, Codec::Json] {
    let mut methods = Services::new();
    let (sent, mut seen) = mpsc::unbounded_channel();
    let handler = Handler::new(1, move |args| {
      sent.send(args).unwrap();
      async { Arg::Null }
    });
    let call = MethodEntry::call(handler.clone()).param::<Event>("event");
    let notify = MethodEntry::notify(handler.clone()).param::<Event>("event");
    let strict = MethodEntry::call(handler).param::<Closed>("status");
    register_typed(&mut methods, "chat/strict", strict).unwrap();
    register_typed(&mut methods, "chat/read", call).unwrap();
    register_typed(&mut methods, "chat/note", notify).unwrap();
    let methods = Arc::new(methods);
    let mut socket = if codec == Codec::Json {
      serving_in_json(methods).await
    } else {
      serving(methods).await
    };
    let mut missing = Vec::new();
    pavia_proto::data::encode(&Arg::Array(vec![Arg::Map(vec![])]), codec, &mut missing).unwrap();
    send(&mut socket, notification_frame("chat/note", &missing)).await;
    send(&mut socket, call_frame(2, "chat/read", &missing)).await;
    assert_refused(&next_answer(&mut socket).await, 2, 3);
    assert!(seen.try_recv().is_err());

    let mut data = Vec::new();
    pavia_proto::data::encode(&Arg::Array(vec![Arg::Text("New".into())]), codec, &mut data).unwrap();
    send(&mut socket, call_frame(4, "chat/strict", &data)).await;
    assert_refused(&next_answer(&mut socket).await, 4, 3);
    assert!(seen.try_recv().is_err());

    data.clear();
    pavia_proto::data::encode(&Arg::Array(vec![newer_event(codec)]), codec, &mut data).unwrap();
    send(&mut socket, call_frame(6, "chat/read", &data)).await;
    let answer = next_answer(&mut socket).await;
    assert_eq!((answer.stream, answer.frame_type), (6, 0x13));
    assert_eq!(seen.try_recv().unwrap(), [received_event()]);
    send(&mut socket, notification_frame("chat/note", &data)).await;
    assert_eq!(
      timeout(EXPECT_WITHIN, seen.recv()).await.unwrap(),
      Some(vec![received_event()])
    );
  }
}

#[tokio::test]
async fn refuses_a_wrong_typed_argument_before_dispatch() {
  let runs = Arc::new(AtomicUsize::new(0));
  let counted = Arc::clone(&runs);
  let mut methods = Services::new();
  let handler = Handler::new(1, move |_| {
    counted.fetch_add(1, Ordering::SeqCst);
    async { Arg::Null }
  });
  register_typed(&mut methods, "chat/count", MethodEntry::call(handler).param::<u64>("n")).unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  for (stream, data, message) in [
    (
      2,
      &[0x81, 0x62, b'4', b'2'][..],
      "arguments do not match the method signature",
    ),
    (4, &[0x18][..], "arguments do not decode"),
  ] {
    send(&mut socket, call_frame(stream, "chat/count", data)).await;
    let answer = next_answer(&mut socket).await;
    assert_refused(&answer, u64::from(stream), 3);
    assert_eq!(answer.header[&7], Value::Text(message.into()));
  }
  assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn decodes_decimal_json_arguments_only_for_typed_methods() {
  let mut methods = Services::new();
  let check = Handler::new(1, |args| async move { Arg::Bool(args == [Arg::Unsigned(42)]) });
  let entry = MethodEntry::call(check).param::<u64>("n").returns::<bool>();
  register_typed(&mut methods, "chat/count", entry.clone()).unwrap();
  methods.registry.register_server_method("chat/raw", entry).unwrap();
  let mut socket = serving_in_json(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/count", br#"["42"]"#)).await;
  assert_eq!(next_answer(&mut socket).await.data, b"true");
  send(&mut socket, call_frame(4, "chat/count", b"[42]")).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
  send(&mut socket, call_frame(6, "chat/raw", br#"["42"]"#)).await;
  assert_eq!(next_answer(&mut socket).await.data, b"false");
}

#[tokio::test]
async fn drops_and_logs_a_notification_with_a_wrong_typed_argument() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let mut methods = Arc::try_unwrap(methods).unwrap();
  let handler = methods.registry.server_method("chat/typing").unwrap().handler().clone();
  register_typed(&mut methods, "chat/count", MethodEntry::notify(handler).param::<u64>("n")).unwrap();
  let (mut socket, session) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, notification_frame("chat/count", GENERAL)).await;
  pinged(&mut socket, 2).await;
  assert_eq!(lines_naming(&log, "chat/count"), 1, "{}", log.text());
  assert!(log.text().contains("notification with bad arguments dropped"));
  assert_every_line_names(&log, &session);
  assert!(record.lock().unwrap().is_empty());
}

#[tokio::test]
async fn refuses_a_wrong_argument_count_without_running_the_handler() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  let one = [0x81, 0x61, b'a'];
  let three = [0x83, 0x61, b'a', 0x61, b'b', 0x61, b'c'];
  send(&mut socket, call_frame(2, "chat/send", &one)).await;
  assert_refused(&next_answer(&mut socket).await, 2, 3);
  send(&mut socket, call_frame(4, "chat/send", &three)).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn answers_a_method_without_parameters_or_result_with_null() {
  let (methods, _) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "chat/ping", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type, answer.data), (2, 0x13, vec![0xf6]));
}

#[tokio::test]
async fn refuses_arguments_that_are_not_an_array_or_do_not_decode() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "chat/send", &[0x61, b'x'])).await;
  assert_refused(&next_answer(&mut socket).await, 2, 3);
  send(&mut socket, call_frame(4, "chat/send", &[0xff])).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn answers_sequential_calls_on_new_streams() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  for stream in [2, 4] {
    send(&mut socket, call_frame(stream, "chat/send", GENERAL_HELLO)).await;
    let answer = next_answer(&mut socket).await;
    assert_eq!((answer.stream, answer.frame_type), (u64::from(stream), 0x13));
  }
  assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn refuses_an_unknown_method_and_a_notify_method_without_running_anything() {
  let (methods, _) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "chat/nope", &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 2, 12);
  send(&mut socket, call_frame(4, "chat/typing", &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
}

struct PanicOn(&'static str);

impl Authorizer for PanicOn {
  async fn authorize(&self, _: &Principal, method: &MethodName) -> bool {
    assert_ne!(method.as_str(), self.0, "the authorizer fails");
    true
  }
}

#[tokio::test]
async fn panic_isolation_keeps_serving_after_an_authorizer_panics() {
  let (methods, runs) = chat();
  let (mut socket, _) = serving_as(methods, SessionConfig::default(), Arc::new(PanicOn("chat/send"))).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  assert_refused(&next_answer(&mut socket).await, 2, 13);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
  send(&mut socket, call_frame(4, "chat/ping", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (4, 0x13));
}

struct PanicsBeforeFuture;

impl Authorizer for PanicsBeforeFuture {
  fn authorize(&self, _: &Principal, method: &MethodName) -> impl Future<Output = bool> + Send {
    assert_ne!(method.as_str(), "chat/send", "the authorizer fails");
    std::future::ready(true)
  }
}

#[tokio::test]
async fn refuses_a_call_whose_authorizer_panics_before_its_future() {
  let (methods, runs) = chat();
  let (mut socket, _) = serving_as(methods, SessionConfig::default(), Arc::new(PanicsBeforeFuture)).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  assert_refused(&next_answer(&mut socket).await, 2, 13);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
}

struct PanicsAfterFive(AtomicUsize);

impl Authorizer for PanicsAfterFive {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    assert!(self.0.fetch_add(1, Ordering::SeqCst) < 5, "the authorizer fails");
    true
  }
}

#[tokio::test]
async fn logs_an_authorizer_panic_apart_from_handler_panics() {
  let (log, _logging) = capture_log();
  let (methods, _) = chat();
  let authorizer = Arc::new(PanicsAfterFive(AtomicUsize::new(0)));
  let (mut socket, id) = serving_as(methods, SessionConfig::default(), authorizer).await;
  internal_calls(&mut socket, "chat/crash", 2, 5).await;
  let mut answers = Vec::new();
  for stream in (12..=22).step_by(2) {
    send(&mut socket, call_frame(stream, "chat/crash", &[0x80])).await;
    answers.push((stream, next_answer(&mut socket).await));
  }
  assert_eq!(lines_naming(&log, "call handler panicked"), 5);
  let text = log.text();
  let panics: Vec<_> = text
    .lines()
    .filter(|line| line.contains("call authorizer panicked"))
    .collect();
  assert_eq!(panics.len(), 5, "{text}");
  for (line, (stream, _)) in panics.iter().zip(&answers) {
    assert!(line.contains("method=\"chat/crash\""), "{line}");
    let expected = format!("stream={stream}");
    assert!(line.split_whitespace().any(|field| field == expected), "{line}");
    assert!(line.contains("panic=the authorizer fails"), "{line}");
  }
  assert_eq!(lines_naming(&log, "no more of these failures are logged"), 1);
  assert_eq!(lines_naming(&log, "failure=AuthorizerPanic"), 1);
  assert_every_line_names(&log, &id);
  for (stream, answer) in answers {
    assert_refused(&answer, u64::from(stream), 13);
  }
}

async fn stopped_after_refusal(authorizer: impl Authorizer + 'static, stop: Stop) -> Command {
  let (methods, runs) = chat();
  let mut calls = bare_calls_with(&methods, authorizer);
  let mut session = established_for_calls();
  let frame = call_frame(2, "chat/send", GENERAL_HELLO);
  session.handle_input(Input::Message(frame.into()), std::time::Instant::now());
  let Some(Output::Call { stream, call, admission }) = session.poll_output() else {
    panic!("expected an admitted call");
  };
  calls.dispatch(stream, &call, admission, &mut session);
  eventually(|| calls.tasks[&stream].is_finished(), "the authorizer to finish").await;
  calls.stop(stream, stop);
  let joined = calls.running.join_next_with_id().await.unwrap();
  let Some(Input::Command(command)) = calls.answered(joined, &mut session) else {
    panic!("expected a stop command");
  };
  while let Some(output) = session.poll_output() {
    assert!(!matches!(output, Output::Transmit(_)), "{output:?}");
  }
  assert_eq!(runs.load(Ordering::SeqCst), 0);
  command
}

#[tokio::test]
async fn logs_an_authorizer_panic_even_when_cancel_wins() {
  let (log, _logging) = capture_log();
  let command = stopped_after_refusal(PanicOn("chat/send"), Stop::Cancelled).await;
  assert!(answers(&command, StatusCode::Cancelled), "{command:?}");
  assert_eq!(lines_naming(&log, "call authorizer panicked"), 1, "{}", log.text());
}

#[tokio::test]
async fn logs_an_authorizer_panic_even_when_the_deadline_wins() {
  let (log, _logging) = capture_log();
  let command = stopped_after_refusal(PanicOn("chat/send"), Stop::DeadlineExceeded).await;
  assert!(answers(&command, StatusCode::DeadlineExceeded), "{command:?}");
  assert_eq!(lines_naming(&log, "call authorizer panicked"), 1, "{}", log.text());
}

#[tokio::test]
async fn answers_cancelled_when_cancel_wins_over_a_denial() {
  let command = stopped_after_refusal(DenyAll, Stop::Cancelled).await;
  assert!(answers(&command, StatusCode::Cancelled), "{command:?}");
}

#[tokio::test]
async fn logs_a_notification_authorizer_panic_as_the_authorizer() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, id) = serving_as(methods, SessionConfig::default(), Arc::new(PanicOn("chat/typing"))).await;
  send(&mut socket, notification_frame("chat/typing", GENERAL)).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the next notification to run").await;
  assert_eq!(*record.lock().unwrap(), ["b"]);
  assert_eq!(lines_naming(&log, "the authorizer fails"), 1);
  assert_eq!(lines_naming(&log, "notification authorizer panicked"), 1, "{}", log.text());
  assert_eq!(lines_naming(&log, "notification handler panicked"), 0);
  assert_every_line_names(&log, &id);
  nothing_sent(&mut socket).await;
  pinged(&mut socket, 2).await;
}

#[tokio::test]
async fn answers_internal_when_the_handler_panics_and_keeps_the_session() {
  let (methods, _) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "chat/crash", &[0x80])).await;
  assert_error(&next_answer(&mut socket).await, 2, 13);
  send(&mut socket, call_frame(4, "chat/ping", &[0x80])).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
}

fn slow() -> (Services, Arc<Semaphore>, Arc<AtomicUsize>) {
  let gate = Arc::new(Semaphore::new(0));
  let runs = Arc::new(AtomicUsize::new(0));
  let (held, counted) = (Arc::clone(&gate), Arc::clone(&runs));
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/slow",
      MethodEntry::call(Handler::new(0, move |_| {
        let (gate, runs) = (Arc::clone(&held), Arc::clone(&counted));
        async move {
          runs.fetch_add(1, Ordering::SeqCst);
          gate.acquire().await.unwrap().forget();
          Arg::Null
        }
      })),
    )
    .unwrap();
  (methods, gate, runs)
}

#[tokio::test]
async fn panic_isolation_keeps_a_call_running_in_another_session() {
  let (mut methods, gate, runs) = slow();
  methods
    .registry
    .register_server_method(
      "chat/crash",
      MethodEntry::call(Handler::new(0, |_| async { panic!("handler failed") })),
    )
    .unwrap();
  let (endpoint, _endings) = recording(&Registry::new(), methods, SessionConfig::default());
  let (mut first, _) = welcomed_over_duplex(&endpoint).await;
  let (mut second, _) = welcomed_over_duplex(&endpoint).await;
  send(&mut first, call_frame(2, "chat/slow", &[0x80])).await;
  eventually(|| runs.load(Ordering::SeqCst) == 1, "the slow call to start").await;
  send(&mut second, call_frame(2, "chat/crash", &[0x80])).await;
  assert_hidden(&next_answer(&mut second).await);
  gate.add_permits(1);
  let answer = next_answer(&mut first).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
}

#[tokio::test]
async fn answers_a_fast_call_while_a_slow_one_runs() {
  let (mut methods, gate, _) = slow();
  methods
    .registry
    .register_server_method(
      "chat/fast",
      MethodEntry::call(Handler::new(0, |_| async { Arg::Text("fast".into()) })),
    )
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/slow", &[0x80])).await;
  send(&mut socket, call_frame(4, "chat/fast", &[0x80])).await;
  assert_eq!(next_answer(&mut socket).await.stream, 4);
  gate.add_permits(1);
  assert_eq!(next_answer(&mut socket).await.stream, 2);
}

#[tokio::test]
async fn answers_internal_when_the_result_does_not_encode() {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("chat/odd", MethodEntry::call(Handler::new(0, |_| async { Arg::Simple(25) })))
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/odd", &[0x80])).await;
  assert_error(&next_answer(&mut socket).await, 2, 13);
}

#[tokio::test]
async fn answers_internal_when_a_handler_panics_before_its_future_runs() {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/early",
      MethodEntry::call(Handler::new(0, |_| -> std::future::Ready<Arg> {
        panic!("the handler fails before it returns a future")
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/early", &[0x80])).await;
  assert_error(&next_answer(&mut socket).await, 2, 13);
  send(&mut socket, call_frame(4, "chat/ping", &[0x80])).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
}

#[tokio::test]
async fn an_untyped_clone_uses_the_handlers_count_and_the_wire_value() {
  let mut methods = Services::new();
  let echo = Handler::new(1, |mut args| async move { args.remove(0) });
  register_typed(&mut methods, "chat/typed", MethodEntry::call(echo).param::<u64>("a")).unwrap();
  let clone = methods
    .registry
    .server_method("chat/typed")
    .unwrap()
    .clone()
    .param::<String>("b");
  methods.registry.register_server_method("chat/raw", clone).unwrap();
  let mut socket = serving_in_json(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/raw", b"[42]")).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!(answer.frame_type, 0x13);
  assert_eq!(answer.data, b"42");
}

#[tokio::test]
async fn answers_calls_in_json_when_the_session_negotiated_it() {
  let mut socket = serving_in_json(chat().0).await;
  send(&mut socket, call_frame(2, "chat/send", br#"["general","hello"]"#)).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.frame_type, answer.data), (0x13, br#""general:hello""#.to_vec()));
  send(&mut socket, call_frame(4, "chat/ping", b"[]")).await;
  assert_eq!(next_answer(&mut socket).await.data, b"null".to_vec());
  send(&mut socket, call_frame(6, "chat/send", br#""general""#)).await;
  assert_refused(&next_answer(&mut socket).await, 6, 3);
}

#[tokio::test]
async fn answers_internal_in_json_for_a_result_holding_bytes() {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/blob",
      MethodEntry::call(Handler::new(0, |_| async { Arg::Bytes(vec![1]) })),
    )
    .unwrap();
  let mut socket = serving_in_json(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/blob", b"[]")).await;
  assert_error(&next_answer(&mut socket).await, 2, 13);
}

struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
  fn drop(&mut self) {
    self.0.store(true, Ordering::SeqCst);
  }
}

fn forever() -> (Services, Arc<AtomicBool>, Arc<AtomicBool>) {
  let dropped = Arc::new(AtomicBool::new(false));
  let started = Arc::new(AtomicBool::new(false));
  let (flag, running) = (Arc::clone(&dropped), Arc::clone(&started));
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/forever",
      MethodEntry::call(Handler::new(0, move |_| {
        let guard = Dropped(Arc::clone(&flag));
        running.store(true, Ordering::SeqCst);
        async move {
          let _guard = guard;
          std::future::pending::<Arg>().await
        }
      })),
    )
    .unwrap();
  (methods, started, dropped)
}

#[tokio::test]
async fn drops_running_handlers_when_the_session_ends() {
  let (methods, started, dropped) = forever();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/forever", &[0x80])).await;
  eventually(|| started.load(Ordering::SeqCst), "the handler starts").await;
  assert!(!dropped.load(Ordering::SeqCst));
  drop(socket);
  eventually(|| dropped.load(Ordering::SeqCst), "the handler is dropped with the session").await;
}

#[tokio::test]
async fn refuses_a_call_whose_shape_differs_from_the_method() {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/history",
      MethodEntry::call(Handler::new(0, |_| async { Arg::Null })).with_shape(Shape::ServerStream),
    )
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "chat/history", &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 2, 3);
}

fn unary_call(method: &str, data: &'static [u8], meta: Option<Meta>) -> Call {
  Call {
    method: method.to_owned(),
    shape: 0,
    deadline: None,
    meta,
    data: Bytes::from_static(data),
  }
}

fn refusal(call: &Call, idempotency: bool) -> Option<Refusal> {
  let (methods, _) = chat();
  validate_call(call, &methods.registry, Codec::Cbor, &DataLimits::default(), idempotency).err()
}

#[test]
fn stops_at_the_first_failing_check() {
  let garbage = &[0xff];
  assert_eq!(
    refusal(&unary_call("nope/nope", garbage, None), false),
    Some(Refusal::new(StatusCode::Unimplemented, "unknown method"))
  );
  let mut mismatched = unary_call("chat/send", garbage, None);
  mismatched.shape = 1;
  assert_eq!(
    refusal(&mismatched, false),
    Some(Refusal::new(StatusCode::InvalidArgument, "shape does not match the method"))
  );
  assert_eq!(
    refusal(&unary_call("chat/typing", garbage, None), false),
    Some(Refusal::new(StatusCode::InvalidArgument, "method takes NOTIFY, not CALL"))
  );
  assert_eq!(
    refusal(&unary_call("chat/send", garbage, None), false),
    Some(Refusal::new(StatusCode::InvalidArgument, "arguments do not decode"))
  );
  assert_eq!(
    refusal(&unary_call("chat/send", &[0x81, 0x61, b'a'], None), false),
    Some(Refusal::new(StatusCode::InvalidArgument, "expected 2 arguments, got 1"))
  );
  assert_eq!(refusal(&unary_call("chat/send", GENERAL_HELLO, None), false), None);
}

fn with_key(length: usize, bytes: bool) -> Option<Meta> {
  let value = if bytes {
    MetaValue::Bytes(Bytes::from(vec![b'k'; length]))
  } else {
    MetaValue::Text("k".repeat(length))
  };
  let name = MetaName::try_from("pavia-idempotency-key").unwrap();
  Some([(name, value)].into_iter().collect())
}

#[test]
fn bounds_the_idempotency_key_only_with_the_capability() {
  for bytes in [false, true] {
    let long = unary_call("chat/send", GENERAL_HELLO, with_key(129, bytes));
    assert_eq!(
      refusal(&long, true),
      Some(Refusal::new(StatusCode::InvalidArgument, "idempotency key above 128 bytes"))
    );
    assert_eq!(refusal(&long, false), None);
    assert_eq!(
      refusal(&unary_call("chat/send", GENERAL_HELLO, with_key(128, bytes)), true),
      None
    );
  }
  let other = MetaName::try_from("traceparent").unwrap();
  let meta = [(other, MetaValue::Text("t".repeat(200)))].into_iter().collect();
  assert_eq!(refusal(&unary_call("chat/send", GENERAL_HELLO, Some(meta)), true), None);
}

#[tokio::test]
async fn refuses_a_call_beyond_max_calls_before_looking_at_it() {
  let (methods, gate, _) = slow();
  let mut config = SessionConfig::default();
  config.max_calls = 1;
  let mut socket = serving_with(Arc::new(methods), config).await;
  send(&mut socket, call_frame(2, "chat/slow", &[0x80])).await;
  send(&mut socket, call_frame(4, "nope/nope", &[0xff])).await;
  assert_refused(&next_answer(&mut socket).await, 4, 8);
  gate.add_permits(1);
  assert_eq!(next_answer(&mut socket).await.stream, 2);
}

#[tokio::test]
async fn refuses_an_unknown_shape_after_the_method_lookup() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame_shaped(2, "nope/nope", 7, &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 2, 12);
  send(&mut socket, call_frame_shaped(4, "chat/send", 7, GENERAL_HELLO)).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[derive(Clone)]
struct DenyAll;

impl Authorizer for DenyAll {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    false
  }
}

#[tokio::test]
async fn answers_a_denied_call_by_whether_the_session_is_anonymous() {
  for (authenticator, hello, code) in [
    (Recording::answering(Some(Ok(Principal::anonymous()))), hello_frame(), 16),
    (Recording::answering(Some(Ok(Principal::for_user("u-1")))), bearer_hello(), 7),
  ] {
    let (methods, runs) = chat();
    let (address, _) = listen_serving(
      Registry::new(),
      methods,
      SessionConfig::default(),
      authenticator,
      Arc::new(DenyAll),
    )
    .await;
    let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
    send(&mut socket, hello).await;
    next_welcome(&mut socket).await;
    send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
    assert_refused(&next_answer(&mut socket).await, 2, code);
    assert_eq!(runs.load(Ordering::SeqCst), 0, "{code}");
  }
}

fn put_varint(out: &mut Vec<u8>, value: usize) {
  match value {
    0..=63 => out.push(u8::try_from(value).unwrap()),
    64..=16_383 => out.extend((u16::try_from(value).unwrap() | 0x4000).to_be_bytes()),
    _ => out.extend((u32::try_from(value).unwrap() | 0x8000_0000).to_be_bytes()),
  }
}

fn call_with_header(stream: usize, header: &[u8], data: &[u8]) -> Vec<u8> {
  let mut payload = Vec::new();
  put_varint(&mut payload, header.len());
  payload.extend(header);
  payload.extend(data);
  let mut frame = Vec::new();
  put_varint(&mut frame, stream);
  frame.extend([0x10, 0x00]);
  put_varint(&mut frame, payload.len());
  frame.extend(payload);
  frame
}

#[tokio::test]
async fn runs_a_call_with_a_long_idempotency_key_when_idempotency_is_not_granted() {
  let (methods, runs) = chat();
  let mut socket = serving(methods).await;
  let mut header = method_header("chat/send", 3);
  header.extend([0x03, 0xa1, 0x75]);
  header.extend(b"pavia-idempotency-key");
  header.extend([0x78, 129]);
  header.extend([b'k'; 129]);
  header.extend([0x05, 0x00]);
  send(&mut socket, call_with_header(2, &header, GENERAL_HELLO)).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert_eq!(runs.load(Ordering::SeqCst), 1);
}

type Asked = (Option<String>, String);

#[derive(Clone, Default)]
struct OnlyUserOne(Arc<Mutex<Vec<Asked>>>);

impl Authorizer for OnlyUserOne {
  async fn authorize(&self, principal: &Principal, method: &MethodName) -> bool {
    self
      .0
      .lock()
      .unwrap()
      .push((principal.user().map(str::to_owned), method.as_str().to_owned()));
    principal.user() == Some("u-1") && method.as_str() == "chat/send"
  }
}

#[tokio::test]
async fn hands_a_handler_the_principal_of_its_own_session() {
  for user in [Some("u-42"), None] {
    let (sent, mut notices) = mpsc::unbounded_channel();
    let mut methods = Services::new();
    let who = Handler::with_context(0, |context: HandlerContext, _| async move {
      Ok(context.principal().user().map_or(Arg::Null, |id| Arg::Text(id.to_owned())))
    });
    let notice = Handler::with_context(0, move |context: HandlerContext, _| {
      let sent = sent.clone();
      async move {
        sent.send(context.principal().user().map(str::to_owned)).unwrap();
        Ok(Arg::Null)
      }
    });
    methods
      .registry
      .register_server_method("who/call", MethodEntry::call(who))
      .unwrap();
    methods
      .registry
      .register_server_method("who/notice", MethodEntry::notify(notice))
      .unwrap();
    let registry = Registry::new();
    let mut socket = if let Some(id) = user {
      let auth = Recording::answering(Some(Ok(Principal::for_user(id))));
      let (endpoint, _endings) = recording_with(&registry, methods, SessionConfig::default(), auth, Arc::new(AllowAll));
      let (client, server) = tokio::io::duplex(4096);
      tokio::spawn(async move { endpoint.serve_connection(server, None).await });
      let mut socket = open(client).await;
      send(&mut socket, bearer_hello()).await;
      next_welcome(&mut socket).await;
      socket
    } else {
      let (endpoint, _endings) = recording(&registry, methods, SessionConfig::default());
      welcomed_over_duplex(&endpoint).await.0
    };
    send(&mut socket, call_frame(2, "who/call", &[0x80])).await;
    let answer = next_answer(&mut socket).await;
    assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
    assert_eq!(
      ciborium::de::from_reader::<Option<String>, _>(&answer.data[..])
        .unwrap()
        .as_deref(),
      user
    );
    send(&mut socket, notification_frame("who/notice", &[0x80])).await;
    let received = tokio::time::timeout(EXPECT_WITHIN, notices.recv()).await.unwrap().unwrap();
    assert_eq!(received.as_deref(), user);
  }
}

#[tokio::test]
async fn hands_the_authorizer_the_session_principal_and_the_method() {
  let authorizer = OnlyUserOne::default();
  let (methods, runs) = chat();
  let authenticator = Recording::answering(Some(Ok(Principal::for_user("u-1"))));
  let (address, _) = listen_serving(
    Registry::new(),
    methods,
    SessionConfig::default(),
    authenticator,
    Arc::new(authorizer.clone()),
  )
  .await;
  let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
  send(&mut socket, bearer_hello()).await;
  next_welcome(&mut socket).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
  send(&mut socket, call_frame(4, "chat/ping", &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 4, 7);
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  assert_eq!(
    *authorizer.0.lock().unwrap(),
    [
      (Some("u-1".to_owned()), "chat/send".to_owned()),
      (Some("u-1".to_owned()), "chat/ping".to_owned())
    ]
  );
}

#[test]
fn refuses_a_matching_shape_its_handler_does_not_serve() {
  let unary = || Handler::new(0, |_| async { Arg::Null });
  let stream = || Handler::server_stream(0, |_, _, _| async { Ok(()) });
  let mut methods = Services::new();
  let entries = [
    ("chat/history", unary(), Shape::ServerStream),
    ("chat/upload", unary(), Shape::ClientStream),
    ("chat/both", stream(), Shape::Bidirectional),
    ("chat/feed", stream(), Shape::ServerStream),
    ("chat/once", stream(), Shape::Unary),
  ];
  for (name, handler, shape) in entries {
    methods
      .registry
      .register_server_method(name, MethodEntry::call(handler).with_shape(shape))
      .unwrap();
  }
  let refused = [
    ("chat/history", 1, Some("the handler does not serve server_stream calls")),
    ("chat/upload", 2, Some("the handler does not serve client_stream calls")),
    ("chat/both", 3, Some("the handler does not serve bidi calls")),
    ("chat/feed", 1, None),
    ("chat/once", 0, Some("the handler does not serve unary calls")),
  ];
  for (method, shape, msg) in refused {
    let mut call = unary_call(method, &[0x80], None);
    call.shape = shape;
    assert_eq!(
      validate_call(&call, &methods.registry, Codec::Cbor, &DataLimits::default(), false).err(),
      msg.map(|msg| Refusal::new(StatusCode::Unimplemented, msg)),
      "{method}"
    );
  }
  let in_order = [
    (
      "chat/both",
      0,
      &[0x80][..],
      StatusCode::InvalidArgument,
      "shape does not match the method",
    ),
    (
      "chat/upload",
      2,
      &[0xff],
      StatusCode::Unimplemented,
      "the handler does not serve client_stream calls",
    ),
  ];
  for (method, shape, data, code, msg) in in_order {
    let mut call = unary_call(method, data, None);
    call.shape = shape;
    assert_eq!(
      validate_call(&call, &methods.registry, Codec::Cbor, &DataLimits::default(), false).err(),
      Some(Refusal::new(code, msg)),
      "{method}"
    );
  }
}

fn hello_with_streams() -> Vec<u8> {
  let mut header = hello_header(3, b"cbor");
  header.extend([0x12, 0x82, 0x65]);
  header.extend(b"calls");
  header.push(0x67);
  header.extend(b"streams");
  raw_frame(0x01, &header)
}

#[tokio::test]
async fn ends_a_stream_whose_handler_returned_and_refuses_its_later_items() {
  let (sent, refused) = oneshot::channel();
  let sent = Arc::new(Mutex::new(Some(sent)));
  let (go, going) = oneshot::channel::<()>();
  let going = Arc::new(Mutex::new(Some(going)));
  let mut methods = Services::new();
  let leaking = Handler::server_stream(0, move |_, mut yields, _| {
    let (sent, going) = (sent.lock().unwrap().take(), going.lock().unwrap().take());
    tokio::spawn(async move {
      going.unwrap().await.unwrap();
      let _ = sent.unwrap().send(yields.send(Arg::Unsigned(1)).await);
    });
    async { Ok(()) }
  });
  methods
    .registry
    .register_server_method("chat/leak", MethodEntry::call(leaking).with_shape(Shape::ServerStream))
    .unwrap();
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  let (mut socket, _) = welcoming(
    Registry::new(),
    Arc::new(methods),
    SessionConfig::default(),
    hello_with_streams(),
  )
  .await;
  send(&mut socket, call_frame_shaped(2, "chat/leak", 1, &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x12));
  go.send(()).unwrap();
  let refusal = tokio::time::timeout(EXPECT_WITHIN, refused).await.unwrap().unwrap();
  assert!(matches!(refusal, Err(ItemError::Refused(ItemRefused::Closed))), "{refusal:?}");
  pinged(&mut socket, 4).await;
}

#[derive(Default)]
struct FirstCallOnly(AtomicUsize);

impl Authorizer for FirstCallOnly {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    self.0.fetch_add(1, Ordering::SeqCst) == 0
  }
}

#[tokio::test]
async fn shares_one_authorizer_between_the_calls_of_a_session() {
  let (methods, runs) = chat();
  let authorizer = Arc::new(FirstCallOnly::default());
  let (address, _) = listen_serving(
    Registry::new(),
    methods,
    SessionConfig::default(),
    Arc::new(Permissive),
    Arc::clone(&authorizer),
  )
  .await;
  let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
  established(&mut socket).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
  send(&mut socket, call_frame(4, "chat/send", GENERAL_HELLO)).await;
  assert_refused(&next_answer(&mut socket).await, 4, 16);
  assert_eq!((runs.load(Ordering::SeqCst), authorizer.0.load(Ordering::SeqCst)), (1, 2));
}

fn failing() -> Arc<Services> {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "users/get",
      MethodEntry::call(Handler::fallible(0, |_| async {
        let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
        let detail = Arg::Map(vec![(Arg::Text("id".into()), Arg::Text("u1".into()))]);
        let reason = [(MetaName::try_from("x-reason").unwrap(), MetaValue::Text("quota".into()))];
        Err(
          StatusError::new(not_found, "no such user")
            .with_detail(detail)
            .with_meta(reason.into_iter().collect())
            .into(),
        )
      }))
      .error::<BTreeMap<String, String>>(),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/peek",
      MethodEntry::call(Handler::fallible(0, |_| async {
        let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
        Err(
          StatusError::new(not_found, "no such user")
            .with_detail(Arg::Simple(25))
            .into(),
        )
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/save",
      MethodEntry::call(Handler::fallible(0, |_| async {
        Err(HandlerError::unexpected("db password=hunter2"))
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/load",
      MethodEntry::call(Handler::fallible(0, |_| async {
        Err(HandlerError::unexpected(LoadFailed(io::Error::other("disk full"))))
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/gone",
      MethodEntry::call(Handler::fallible(0, |_| async { Err(HandlerError::Closed) })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/dump",
      MethodEntry::call(Handler::fallible(0, |_| async {
        Err(HandlerError::unexpected(format!("x{}", "é".repeat(600))))
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "users/odd",
      MethodEntry::call(Handler::fallible(0, |_| async {
        let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
        Err(StatusError::new(invalid, "odd detail").with_detail(Arg::Simple(25)).into())
      }))
      .error::<u32>(),
    )
    .unwrap();
  Arc::new(methods)
}

#[derive(Debug, thiserror::Error)]
#[error("loading the user failed")]
struct LoadFailed(#[source] io::Error);

async fn logged_answer(method: &str) -> (Answer, String) {
  let (log, _logging) = capture_log();
  let mut socket = serving(failing()).await;
  send(&mut socket, call_frame(2, method, &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  let logged = log.text();
  (answer, logged)
}

fn assert_hidden(answer: &Answer) {
  assert_eq!((answer.stream, answer.frame_type), (2, 0x14));
  assert_eq!(
    answer.header,
    BTreeMap::from([(6, Value::from(13)), (7, Value::Text("internal error".into()))])
  );
  assert!(answer.data.is_empty());
}

#[test]
fn marks_a_detail_dropped_only_when_one_was_dropped() {
  use super::Settled;

  let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
  let plain = || StatusError::new(code, "missing");
  let with_detail = || plain().with_detail(Arg::Unsigned(42));
  for (status, declares_error, expected) in [
    (plain().without_detail(), false, false),
    (with_detail(), true, false),
    (with_detail(), false, true),
  ] {
    let settled = Settled::handler(Ok(Err(HandlerError::Status(status))), Codec::Cbor, None, declares_error);
    assert!(
      matches!(settled, Settled::Status { detail_dropped, .. } if detail_dropped == expected),
      "declares_error={declares_error}, expected detail_dropped={expected}"
    );
  }
}

#[tokio::test]
async fn drops_and_logs_the_detail_of_a_method_that_declares_no_error_type() {
  let (answer, logged) = logged_answer("users/peek").await;
  assert_error(&answer, 2, 5);
  assert_eq!(answer.header[&7], Value::Text("no such user".into()));
  assert!(answer.data.is_empty());
  assert!(logged.contains("error detail dropped"), "{logged}");
  assert!(logged.contains("method=\"users/peek\""), "{logged}");
  assert!(logged.contains("stream=2"), "{logged}");
}

async fn handler_status(code: StatusCode) -> Answer {
  let mut methods = Services::new();
  let status = ErrorStatus::try_from(code).unwrap();
  let handler = Handler::fallible(0, move |_| async move {
    Err(StatusError::new(status, "handler failed").without_detail().into())
  });
  methods
    .registry
    .register_server_method("test/status", MethodEntry::call(handler))
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "test/status", &[0x80])).await;
  next_answer(&mut socket).await
}

#[tokio::test]
async fn answers_a_handler_resource_exhausted_without_nx() {
  assert_error(&handler_status(StatusCode::ResourceExhausted).await, 2, 8);
}

#[tokio::test]
async fn answers_a_handler_invalid_argument_without_nx() {
  assert_error(&handler_status(StatusCode::InvalidArgument).await, 2, 3);
}

#[tokio::test]
async fn sends_a_deliberate_error_as_given_with_its_detail_and_meta() {
  let mut socket = serving(failing()).await;
  send(&mut socket, call_frame(2, "users/get", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_error(&answer, 2, 5);
  assert_eq!(answer.header[&7], Value::Text("no such user".into()));
  let meta = answer.header[&3].as_map().unwrap();
  assert_eq!(meta, &vec![(Value::Text("x-reason".into()), Value::Text("quota".into()))]);
  assert_eq!(answer.data, [0xa1, 0x62, b'i', b'd', 0x62, b'u', b'1']);
}

#[tokio::test]
async fn hides_an_unexpected_error_from_the_client_and_logs_it() {
  let (answer, logged) = logged_answer("users/save").await;
  assert_hidden(&answer);
  for expected in ["ERROR", "stream=2", "method=\"users/save\"", "db password=hunter2"] {
    assert!(logged.contains(expected), "{expected} in {logged}");
  }
}

#[tokio::test]
async fn answers_internal_without_a_log_line_for_a_closed_error_on_an_open_call() {
  let (answer, logged) = logged_answer("users/gone").await;
  assert_hidden(&answer);
  assert!(!logged.contains("users/gone"), "{logged}");
}

#[tokio::test]
async fn logs_the_source_chain_of_an_unexpected_error() {
  let (answer, logged) = logged_answer("users/load").await;
  assert_hidden(&answer);
  assert!(logged.contains("loading the user failed"), "{logged}");
  assert!(logged.contains("disk full"), "{logged}");
}

#[derive(Debug, thiserror::Error)]
#[error("request\nfailed\u{1b}")]
struct RequestFailed(#[source] LoadFailed);

fn failing_with_sources() -> Handler {
  Handler::fallible(0, |_| async {
    let cause = format!("disk\nfull\u{1b}{}private tail", "x".repeat(1100));
    Err(HandlerError::unexpected(RequestFailed(LoadFailed(io::Error::other(cause)))))
  })
}

fn assert_cut_error(log: &Captured) {
  let text = log.text();
  let prefix = "request\nfailed\u{1b}: loading the user failed: disk\nfull\u{1b}";
  let padding = "x".repeat(SessionConfig::MAX_INTERNAL_ERROR_MESSAGE - prefix.len());
  let expected = format!("error={}{padding}…", prefix.escape_debug());
  assert_eq!(text.lines().count(), 1);
  assert!(text.contains(&expected), "{text}");
  assert!(!text.contains('\u{1b}'));
  assert!(!text.contains("private tail"));
}

#[tokio::test]
async fn cuts_and_escapes_the_unexpected_call_error_chain() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("test/load", MethodEntry::call(failing_with_sources()))
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "test/load", &[0x80])).await;
  assert_hidden(&next_answer(&mut socket).await);
  assert_cut_error(&log);
}

#[tokio::test]
async fn cuts_and_escapes_the_unexpected_notification_error_chain() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("test/notify", MethodEntry::notify(failing_with_sources()))
    .unwrap();
  let (mut socket, _) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, notification_frame("test/notify", &[0x80])).await;
  eventually(
    || log.text().contains("notification failed unexpectedly"),
    "the error to be logged",
  )
  .await;
  assert_cut_error(&log);
}

#[tokio::test]
async fn answers_internal_when_a_deliberate_detail_does_not_encode() {
  let (answer, logged) = logged_answer("users/odd").await;
  assert_hidden(&answer);
  assert!(logged.contains("method=\"users/odd\""), "{logged}");
}

#[tokio::test]
async fn shows_an_unexpected_error_in_development_mode() {
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = true;
  let mut socket = serving_with(failing(), config).await;
  send(&mut socket, call_frame(2, "users/save", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!(answer.header[&6], Value::from(13));
  assert_eq!(answer.header[&7], Value::Text("db password=hunter2".into()));
}

#[tokio::test]
async fn cuts_a_long_disclosed_error_on_a_character_boundary() {
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = true;
  let mut socket = serving_with(failing(), config).await;
  send(&mut socket, call_frame(2, "users/dump", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!(answer.header[&6], Value::from(13));
  assert_eq!(answer.header[&7], Value::Text(format!("x{}", "é".repeat(511))));
}

fn long_panic() -> String {
  format!("{}private tail", "é".repeat(600))
}

fn panic_methods() -> Arc<Services> {
  let mut methods = Services::new();
  let long = Handler::new(0, |_| async { std::panic::panic_any(long_panic()) });
  methods
    .registry
    .register_server_method("test/long", MethodEntry::call(long.clone()))
    .unwrap();
  methods
    .registry
    .register_server_method("test/notify", MethodEntry::notify(long))
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/escape",
      MethodEntry::call(Handler::new(0, |_| async { panic!("line\u{1b}\nnext") })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/number",
      MethodEntry::call(Handler::new(0, |_| async { std::panic::panic_any(7_u32) })),
    )
    .unwrap();
  Arc::new(methods)
}

fn assert_cut_panic(text: &str) {
  assert!(text.contains(&format!("panic={}…", "é".repeat(512))));
  assert!(!text.contains("private tail"));
}

#[tokio::test]
async fn panic_text_is_private_in_production_and_cut_and_escaped_in_the_log() {
  let (log, _logging) = capture_log();
  let (mut socket, id) = serving_as(panic_methods(), SessionConfig::default(), Arc::new(AllowAll)).await;
  send(&mut socket, call_frame(2, "test/long", &[0x80])).await;
  assert_hidden(&next_answer(&mut socket).await);
  send(&mut socket, call_frame(4, "test/escape", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_error(&answer, 4, 13);
  assert_eq!(answer.header[&7], Value::Text("internal error".into()));
  let text = log.text();
  assert_cut_panic(&text);
  assert!(text.contains(r"panic=line\u{1b}\nnext"));
  assert!(!text.contains('\u{1b}'));
  assert_eq!(lines_naming(&log, "call handler panicked"), 2);
  assert_every_line_names(&log, &id);
}

#[tokio::test]
async fn panic_text_reaches_the_client_without_task_details_in_development() {
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = true;
  let mut socket = serving_with(panic_methods(), config).await;
  for (stream, method, expected) in [
    (2, "test/escape", "line\u{1b}\nnext".to_owned()),
    (4, "test/long", "é".repeat(512)),
  ] {
    send(&mut socket, call_frame(stream, method, &[0x80])).await;
    let answer = next_answer(&mut socket).await;
    assert_error(&answer, stream.into(), 13);
    assert_eq!(answer.header[&7], Value::Text(expected));
  }
}

#[tokio::test]
async fn panic_text_has_a_fixed_fallback_for_other_payloads() {
  let (log, _logging) = capture_log();
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = true;
  let mut socket = serving_with(panic_methods(), config).await;
  send(&mut socket, call_frame(2, "test/number", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_error(&answer, 2, 13);
  assert_eq!(answer.header[&7], Value::Text("the panic payload is not text".into()));
  assert!(log.text().contains("panic=the panic payload is not text"));
}

#[tokio::test]
async fn cuts_control_characters_before_escaping_them() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "test/escapes",
      MethodEntry::call(Handler::new(0, |_| async { std::panic::panic_any("\u{1b}".repeat(1100)) })),
    )
    .unwrap();
  let (mut socket, _) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "test/escapes", &[0x80])).await;
  assert_error(&next_answer(&mut socket).await, 2, 13);
  let text = log.text();
  let expected = format!("panic={}…", r"\u{1b}".repeat(1024));
  assert!(text.contains(&expected), "{}", text.len());
  assert!(!text.contains(&r"\u{1b}".repeat(1025)));
}

#[tokio::test]
async fn panic_text_is_cut_in_the_notification_log() {
  let (log, _logging) = capture_log();
  let (mut socket, id) = serving_notified(panic_methods()).await;
  send(&mut socket, notification_frame("test/notify", &[0x80])).await;
  eventually(|| lines_naming(&log, "test/notify") == 1, "the panic to be logged").await;
  assert_cut_panic(&log.text());
  assert!(log.text().contains("notification handler panicked"));
  assert_every_line_names(&log, &id);
}

#[tokio::test]
async fn sends_the_configured_generic_message_for_a_panic() {
  let (methods, _) = chat();
  let mut config = SessionConfig::default();
  config.internal_error_message = "something went wrong".into();
  let mut socket = serving_with(methods, config).await;
  send(&mut socket, call_frame(2, "chat/crash", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!(answer.header[&7], Value::Text("something went wrong".into()));
}

#[tokio::test]
async fn runs_two_slow_calls_at_the_same_time() {
  let barrier = Arc::new(Barrier::new(2));
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/meet",
      MethodEntry::call(Handler::new(0, move |_| {
        let barrier = Arc::clone(&barrier);
        async move {
          barrier.wait().await;
          Arg::Null
        }
      })),
    )
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  for stream in [2, 4] {
    send(&mut socket, call_frame(stream, "chat/meet", &[0x80])).await;
  }
  let mut answered = [next_answer(&mut socket).await, next_answer(&mut socket).await].map(|answer| {
    assert_eq!(answer.frame_type, 0x13);
    answer.stream
  });
  answered.sort_unstable();
  assert_eq!(answered, [2, 4]);
}

#[tokio::test]
async fn refuses_a_third_call_beyond_max_calls_two_and_admits_a_fourth_once_a_slot_frees() {
  let (methods, gate, runs) = slow();
  let mut config = SessionConfig::default();
  config.max_calls = 2;
  let mut socket = serving_with(Arc::new(methods), config).await;
  for stream in [2, 4, 6] {
    send(&mut socket, call_frame(stream, "chat/slow", &[0x80])).await;
  }
  assert_refused(&next_answer(&mut socket).await, 6, 8);
  eventually(|| runs.load(Ordering::SeqCst) == 2, "both admitted calls to run").await;
  gate.add_permits(1);
  let first = next_answer(&mut socket).await;
  assert_eq!(first.frame_type, 0x13);
  send(&mut socket, call_frame(8, "chat/slow", &[0x80])).await;
  eventually(|| runs.load(Ordering::SeqCst) == 3, "the call after the freed slot to run").await;
  gate.add_permits(2);
  let mut answered = vec![first.stream];
  for _ in 0..2 {
    let answer = next_answer(&mut socket).await;
    assert_eq!(answer.frame_type, 0x13);
    answered.push(answer.stream);
  }
  answered.sort_unstable();
  assert_eq!(answered, [2, 4, 8]);
  assert_eq!(runs.load(Ordering::SeqCst), 3);
}

fn call_with_deadline(stream: u8, method: &str, ms: u64) -> Vec<u8> {
  let mut header = method_header(method, 3);
  header.push(4);
  ciborium::into_writer(&ms, &mut header).unwrap();
  header.extend([5, 0]);
  method_frame(stream, 0x10, &header, &[0x80])
}

async fn deadline_socket(methods: Services, config: SessionConfig) -> WebSocketStream<DuplexStream> {
  let (endpoint, _) = recording(&Registry::new(), methods, config);
  let mut socket = gated_socket(endpoint, &Arc::new(Mutex::new(Gate::Open))).await;
  established(&mut socket).await;
  socket
}

fn assert_deadline_exceeded(answer: &Answer) {
  assert_error(answer, 2, 4);
  assert_eq!(answer.header[&7], Value::Text("deadline exceeded".into()));
}

#[tokio::test(start_paused = true)]
async fn call_deadline_drops_the_handler_before_answering_at_expiry() {
  for (requested, default, maximum, expected_ms) in [
    (Some(100), None, None, 100),
    (Some(60_000), None, Some(10), 10_000),
    (None, Some(1), None, 1_000),
    (None, None, None, 60_000),
  ] {
    let (log, _logging) = capture_log();
    let (methods, started, dropped) = forever();
    let mut config = SessionConfig::default();
    config.default_deadline = default.map(Duration::from_secs);
    if let Some(maximum) = maximum {
      config.max_deadline = Some(Duration::from_secs(maximum));
    }
    let mut socket = deadline_socket(methods, config).await;
    let frame = match requested {
      Some(ms) => call_with_deadline(2, "chat/forever", ms),
      None => call_frame(2, "chat/forever", &[0x80]),
    };
    let start = tokio::time::Instant::now();
    send(&mut socket, frame).await;
    let quiet = tokio::time::timeout(Duration::from_millis(expected_ms - 1), async {
      loop {
        let message = socket.next().await.unwrap().unwrap();
        assert_eq!(message, Message::binary(heartbeat_frame(0x04, &[])));
        send(&mut socket, heartbeat_frame(0x05, &[])).await;
      }
    })
    .await;
    assert!(quiet.is_err());
    assert!(started.load(Ordering::SeqCst));
    assert!(!dropped.load(Ordering::SeqCst));
    let mut answer = next_answer(&mut socket).await;
    if answer.frame_type == 0x04 {
      answer = next_answer(&mut socket).await;
    }
    assert_eq!(start.elapsed(), Duration::from_millis(expected_ms));
    assert!(dropped.load(Ordering::SeqCst));
    assert_deadline_exceeded(&answer);
    assert!(!log.text().contains("ERROR"), "{}", log.text());
  }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_deadline_waits_for_the_handler_to_finish_dropping() {
  struct SlowDrop(Arc<AtomicBool>);

  impl Drop for SlowDrop {
    fn drop(&mut self) {
      let (release, released) = std::sync::mpsc::channel();
      let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        release.send(()).unwrap();
      });
      released.recv().unwrap();
      worker.join().unwrap();
      self.0.store(true, Ordering::SeqCst);
    }
  }

  let dropped = Arc::new(AtomicBool::new(false));
  let flag = Arc::clone(&dropped);
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/slow",
      MethodEntry::call(Handler::new(0, move |_| {
        let guard = SlowDrop(Arc::clone(&flag));
        async move {
          let _guard = guard;
          std::future::pending().await
        }
      })),
    )
    .unwrap();
  let mut socket = deadline_socket(methods, SessionConfig::default()).await;
  send(&mut socket, call_with_deadline(2, "chat/slow", 50)).await;
  let answer = next_answer(&mut socket).await;
  assert!(
    dropped.load(Ordering::SeqCst),
    "the answer arrived before the handler finished dropping"
  );
  assert_deadline_exceeded(&answer);
}

struct SlowAuthorization(Duration);

impl Authorizer for SlowAuthorization {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    tokio::time::sleep(self.0).await;
    true
  }
}

async fn runs_before_deadline(authorization_ms: u64) -> usize {
  let runs = Arc::new(AtomicUsize::new(0));
  let counted = Arc::clone(&runs);
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/slow",
      MethodEntry::call(Handler::new(0, move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        async {
          tokio::time::sleep(Duration::from_millis(50)).await;
          Arg::Null
        }
      })),
    )
    .unwrap();
  let (endpoint, _) = recording_with(
    &Registry::new(),
    methods,
    SessionConfig::default(),
    Arc::new(Permissive),
    Arc::new(SlowAuthorization(Duration::from_millis(authorization_ms))),
  );
  let (mut socket, _) = welcomed_over_duplex(&endpoint).await;
  let start = tokio::time::Instant::now();
  send(&mut socket, call_with_deadline(2, "chat/slow", 100)).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!(start.elapsed(), Duration::from_millis(100));
  assert_deadline_exceeded(&answer);
  tokio::time::sleep(Duration::from_millis(authorization_ms)).await;
  runs.load(Ordering::SeqCst)
}

#[tokio::test(start_paused = true)]
async fn call_deadline_includes_time_spent_authorizing() {
  assert_eq!(runs_before_deadline(80).await, 1);
}

#[tokio::test(start_paused = true)]
async fn call_deadline_during_authorization_never_starts_the_handler() {
  assert_eq!(runs_before_deadline(500).await, 0);
}

#[tokio::test(start_paused = true)]
async fn call_deadline_never_answers_a_completed_call_twice() {
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/quick",
      MethodEntry::call(Handler::new(0, |_| async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        Arg::Null
      })),
    )
    .unwrap();
  let mut socket = deadline_socket(methods, SessionConfig::default()).await;
  send(&mut socket, call_with_deadline(2, "chat/quick", 1_000)).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert!(
    tokio::time::timeout(Duration::from_millis(1_500), socket.next())
      .await
      .is_err()
  );
}

#[tokio::test(start_paused = true)]
async fn call_deadline_frees_the_only_slot_for_the_next_call() {
  let (methods, gate, runs) = slow();
  let mut config = SessionConfig::default();
  config.max_calls = 1;
  let mut socket = deadline_socket(methods, config).await;
  send(&mut socket, call_with_deadline(2, "chat/slow", 100)).await;
  assert_deadline_exceeded(&next_answer(&mut socket).await);
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  gate.add_permits(1);
  send(&mut socket, call_frame(4, "chat/slow", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (4, 0x13));
  assert_eq!(runs.load(Ordering::SeqCst), 2);
}

struct PanicOnDrop;
impl Drop for PanicOnDrop {
  fn drop(&mut self) {
    panic!("panic while stopping")
  }
}

struct PendingAuthorization(Notify);

impl Authorizer for PendingAuthorization {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    let _guard = PanicOnDrop;
    self.0.notify_one();
    std::future::pending().await
  }
}

async fn check_authorizer_drop(stop: Stop) {
  let (log, _guard) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("chat/slow", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  let authorizer = Arc::new(PendingAuthorization(Notify::new()));
  let (endpoint, _) = recording_with(
    &Registry::new(),
    methods,
    SessionConfig::default(),
    Arc::new(Permissive),
    Arc::clone(&authorizer),
  );
  let (mut socket, id) = welcomed_over_duplex(&endpoint).await;
  for stream in (2..=12).step_by(2) {
    let (frame, code, msg) = match stop {
      Stop::Cancelled => (call_frame(stream, "chat/slow", &[0x80]), 1, "cancelled"),
      Stop::DeadlineExceeded => (call_with_deadline(stream, "chat/slow", 100), 4, "deadline exceeded"),
    };
    send(&mut socket, frame).await;
    timeout(EXPECT_WITHIN, authorizer.0.notified()).await.unwrap();
    if matches!(stop, Stop::Cancelled) {
      send(&mut socket, cancel_frame(stream, None)).await;
    }
    let answer = next_answer(&mut socket).await;
    assert_error(&answer, u64::from(stream), code);
    assert_eq!(answer.header[&7], Value::Text(msg.into()));
    assert_eq!(lines_naming(&log, "call authorizer panicked"), usize::from(stream / 2).min(5));
    assert_eq!(lines_naming(&log, "call handler panicked"), 0);
  }
  assert_limited(&log, &id, "chat/slow", "call", "call authorizer panicked");
  assert_eq!(lines_naming(&log, "failure=AuthorizerPanic"), 1);
  assert_eq!(lines_naming(&log, "panic=panic while stopping"), 5);
}

#[tokio::test(start_paused = true)]
async fn call_deadline_logs_an_authorizer_panic_on_drop_as_the_authorizer() {
  check_authorizer_drop(Stop::DeadlineExceeded).await;
}

#[tokio::test(start_paused = true)]
async fn cancel_logs_an_authorizer_panic_on_drop_as_the_authorizer() {
  check_authorizer_drop(Stop::Cancelled).await;
}

#[tokio::test(start_paused = true)]
async fn call_deadline_logs_a_panic_on_drop_and_still_answers_deadline_exceeded() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "chat/crash",
      MethodEntry::call(Handler::new(0, |_| async {
        let _guard = PanicOnDrop;
        std::future::pending().await
      })),
    )
    .unwrap();
  let mut socket = deadline_socket(methods, SessionConfig::default()).await;
  send(&mut socket, call_with_deadline(2, "chat/crash", 100)).await;
  assert_deadline_exceeded(&next_answer(&mut socket).await);
  assert_eq!(lines_naming(&log, "call handler panicked"), 1);
  assert!(log.text().contains("panic while stopping"), "{}", log.text());
}

fn cancel_frame(stream: u8, msg: Option<&str>) -> Vec<u8> {
  let header = msg.map_or_else(Vec::new, |msg| {
    let mut header = vec![0xa1, 0x07, 0x60 + u8::try_from(msg.len()).unwrap()];
    header.extend(msg.as_bytes());
    header
  });
  raw_frame_on(stream, 0x15, &header)
}

#[tokio::test]
async fn answers_cancelled_once_the_handler_of_a_cancelled_call_is_dropped() {
  for msg in [None, Some("user left")] {
    let (log, _logging) = capture_log();
    let (methods, started, dropped) = forever();
    let mut socket = serving(Arc::new(methods)).await;
    send(&mut socket, call_frame(2, "chat/forever", &[0x80])).await;
    eventually(|| started.load(Ordering::SeqCst), "the handler starts").await;
    send(&mut socket, cancel_frame(2, msg)).await;
    let answer = next_answer(&mut socket).await;
    assert!(dropped.load(Ordering::SeqCst), "answered before the handler was dropped");
    assert_error(&answer, 2, 1);
    assert_eq!(answer.header[&7], Value::Text("cancelled".into()));
    let logged = log.text();
    assert!(!logged.contains("ERROR"), "{logged}");
  }
}

#[tokio::test]
async fn admits_a_call_after_a_cancelled_one_with_max_calls_one() {
  let (methods, gate, runs) = slow();
  let mut config = SessionConfig::default();
  config.max_calls = 1;
  let mut socket = serving_with(Arc::new(methods), config).await;
  send(&mut socket, call_frame(2, "chat/slow", &[0x80])).await;
  eventually(|| runs.load(Ordering::SeqCst) == 1, "the first call to run").await;
  send(&mut socket, cancel_frame(2, None)).await;
  assert_error(&next_answer(&mut socket).await, 2, 1);
  send(&mut socket, call_frame(4, "chat/slow", &[0x80])).await;
  eventually(|| runs.load(Ordering::SeqCst) == 2, "the call after the cancelled one to run").await;
  gate.add_permits(1);
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (4, 0x13));
}

#[tokio::test]
async fn answers_a_refused_call_cancelled_in_the_same_message_once() {
  let (methods, started, _) = forever();
  let mut socket = serving(Arc::new(methods)).await;
  let mut message = call_frame(2, "chat/missing", &[0x80]);
  message.extend(cancel_frame(2, None));
  send(&mut socket, message).await;
  assert_refused(&next_answer(&mut socket).await, 2, 12);
  send(&mut socket, call_frame(4, "chat/forever", &[0x80])).await;
  eventually(|| started.load(Ordering::SeqCst), "the next call to run").await;
  send(&mut socket, cancel_frame(4, None)).await;
  assert_error(&next_answer(&mut socket).await, 4, 1);
}

fn bare_calls(methods: &Services) -> Calls<'_, AllowAll> {
  bare_calls_with(methods, AllowAll)
}

fn bare_calls_with<Z: Authorizer>(methods: &Services, authorizer: Z) -> Calls<'_, Z> {
  let (items, item_inbox) = mpsc::channel(1);
  let (pulls, pull_inbox) = mpsc::channel(1);
  Calls {
    methods: &methods.registry,
    codec: Codec::Cbor,
    authorizer: Arc::new(authorizer),
    principal: Arc::new(Principal::anonymous()),
    disclosure: Disclosure {
      generic: "internal error".to_owned(),
      disclose: false,
    },
    failures: super::FailureLog::default(),
    limits: DataLimits::default(),
    running: JoinSet::new(),
    streams: HashMap::new(),
    tasks: HashMap::new(),
    endpoint: EndpointContext::new(
      Registry::new(),
      methods,
      &Config::new("/rt", &SessionConfig::default().validate().unwrap()),
    ),
    id: None,
    lane: Lane::default(),
    outgoing: Outgoing::default(),
    handle: session_channel().0,
    items,
    item_inbox,
    parked: HashMap::new(),
    pulls,
    pull_inbox,
    slots: HashMap::new(),
  }
}

#[test]
fn hands_its_sender_only_to_a_server_stream_call_and_listens_while_one_holds_it() {
  let methods = Services::new();
  let calls = bare_calls(&methods);
  assert!(!calls.yielding());
  let unary = calls.yields(2, &MethodEntry::call(Handler::new(0, |_| async { Arg::Null })));
  assert!(!calls.yielding());
  let stream = Handler::server_stream(0, |_, _, _| async { Ok(()) });
  let streaming = calls.yields(4, &MethodEntry::call(stream));
  assert!(calls.yielding());
  drop(streaming);
  assert!(!calls.yielding());
  drop(unary);
}

#[test]
fn listens_for_pulls_while_an_accepts_holds_the_sender_or_a_pull_is_queued() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  assert!(!calls.accepting());
  let unary = calls.accepts(2, &MethodEntry::call(Handler::new(0, |_| async { Arg::Null })));
  assert!(!calls.accepting());
  let upload = Handler::client_stream(0, |_, _, _| async { Ok(Arg::Null) });
  let (mut accepts, _) = calls.accepts(4, &MethodEntry::call(upload));
  assert!(calls.accepting());
  assert!(accepts.next().now_or_never().is_none());
  drop(accepts);
  assert!(calls.accepting(), "the pull the dropped source left is still read");
  assert_eq!(calls.pull_inbox.recv().now_or_never(), Some(Some(4)));
  assert!(!calls.accepting());
  drop(unary);
}

#[tokio::test]
async fn keeps_listening_until_the_items_of_a_dropped_sink_are_drained() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let stream = Handler::server_stream(0, |_, _, _| async { Ok(()) });
  let mut sink = calls.yields(2, &MethodEntry::call(stream));
  assert!(sink.send(Arg::Null).now_or_never().is_none());
  drop(sink);
  assert!(calls.yielding());
  let stale = tokio::time::timeout(EXPECT_WITHIN, calls.item_inbox.recv())
    .await
    .expect("the queued item to be read");
  assert_eq!(stale.map(|yielded| yielded.stream), Some(2));
  assert!(!calls.yielding());
}

async fn answer_call_task(task: impl Future<Output = super::Settled> + Send + 'static, stop: Option<Stop>) -> Command {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let task = calls.running.spawn(task);
  let running = RunningCall {
    stream: 2,
    method: MethodName::parse("chat/done").unwrap(),
    drop_fault: Arc::default(),
    stop: None,
    input: None,
  };
  calls.streams.insert(task.id(), running);
  calls.tasks.insert(2, task.clone());
  if let Some(stop) = stop {
    eventually(|| task.is_finished(), "the handler to finish").await;
    calls.stop(2, stop);
  }
  let joined = calls.running.join_next_with_id().await.unwrap();
  let Some(Input::Command(command)) = calls.answered(joined, &mut unestablished()) else {
    panic!("expected a command");
  };
  assert!(calls.streams.is_empty() && calls.tasks.is_empty());
  command
}

#[tokio::test]
async fn answers_internal_and_logs_a_panic_outside_every_guard() {
  let (log, _logging) = capture_log();
  let command = answer_call_task(async { panic!("a bug in server code") }, None).await;
  assert!(answers(&command, StatusCode::Internal), "{command:?}");
  assert_failure_line(
    &log,
    r#"call panicked in server code stream=2 method="chat/done" panic=server code panicked"#,
  );
}

async fn cancelled_after_it_finished(outcome: Result<Finished, HandlerError<Arg>>) -> Command {
  let task = async move { super::Settled::handler(Ok(outcome), Codec::Cbor, None, false) };
  answer_call_task(task, Some(Stop::Cancelled)).await
}

#[tokio::test]
async fn answers_cancelled_for_a_handler_that_finished_before_the_cancel() {
  let (log, _logging) = capture_log();
  let cancelled = |command: &Command| {
    matches!(
      command,
      Command::Error {
        stream: 2,
        code: StatusCode::Cancelled,
        ..
      }
    )
  };
  assert!(cancelled(&cancelled_after_it_finished(Ok(Finished::Result(Arg::Null))).await));
  assert!(!log.text().contains("ERROR"));
  let failed = HandlerError::unexpected("disk full");
  assert!(cancelled(&cancelled_after_it_finished(Err(failed)).await));
  assert!(log.text().contains("call failed unexpectedly"), "{}", log.text());
}

#[derive(Clone, Copy)]
enum Interrupt {
  Cancelled,
  DeadlineExceeded,
  Undecodable,
  Conversion,
}

async fn stopped_after_it_finished(outcome: Result<Finished, HandlerError<Arg>>, stops: &[Interrupt]) -> Command {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let task = calls
    .running
    .spawn(async move { super::Settled::handler(Ok(outcome), Codec::Cbor, None, false) });
  let input = Arc::new(InputState::default());
  let running = RunningCall {
    stream: 2,
    method: MethodName::parse("chat/upload").unwrap(),
    drop_fault: Arc::default(),
    stop: None,
    input: Some(Arc::clone(&input)),
  };
  calls.streams.insert(task.id(), running);
  calls.tasks.insert(2, task.clone());
  eventually(|| task.is_finished(), "the handler to finish").await;
  for stop in stops {
    match stop {
      Interrupt::Cancelled => calls.stop(2, Stop::Cancelled),
      Interrupt::DeadlineExceeded => calls.stop(2, Stop::DeadlineExceeded),
      Interrupt::Undecodable | Interrupt::Conversion => {
        input.record(if matches!(stop, Interrupt::Conversion) {
          ItemFailure::Conversion
        } else {
          ItemFailure::Undecodable
        });
      }
    }
  }
  let joined = calls.running.join_next_with_id().await.unwrap();
  let Some(Input::Command(command)) = calls.answered(joined, &mut unestablished()) else {
    panic!("expected a command");
  };
  command
}

fn answers(command: &Command, code: StatusCode) -> bool {
  matches!(command, Command::Error { stream: 2, code: answered, .. } if *answered == code)
}

#[tokio::test]
async fn answers_invalid_argument_for_an_item_that_did_not_decode_whatever_the_handler_returned() {
  let (log, _logging) = capture_log();
  let returned = stopped_after_it_finished(Ok(Finished::Result(Arg::Null)), &[Interrupt::Undecodable]).await;
  assert!(answers(&returned, StatusCode::InvalidArgument), "{returned:?}");
  let failed = HandlerError::unexpected("the item does not decode");
  let failing = stopped_after_it_finished(Err(failed), &[Interrupt::Undecodable]).await;
  assert!(answers(&failing, StatusCode::InvalidArgument), "{failing:?}");
  assert!(!log.text().contains("call failed unexpectedly"), "{}", log.text());
}

#[tokio::test]
async fn a_conversion_failure_overrides_success_but_respects_cancel_and_deadline() {
  use Interrupt::{Cancelled, Conversion, DeadlineExceeded};

  let (log, _logging) = capture_log();
  for (stops, expected) in [
    (&[Conversion][..], StatusCode::Internal),
    (&[Conversion, Cancelled], StatusCode::Cancelled),
    (&[Cancelled, Conversion], StatusCode::Cancelled),
    (&[Conversion, DeadlineExceeded], StatusCode::DeadlineExceeded),
    (&[DeadlineExceeded, Conversion], StatusCode::DeadlineExceeded),
  ] {
    let command = stopped_after_it_finished(Ok(Finished::Result(Arg::Null)), stops).await;
    assert!(answers(&command, expected), "{command:?}");
  }
  assert_eq!(lines_naming(&log, "stream item conversion failed"), 1);
}

#[tokio::test]
async fn answers_cancelled_when_the_cancel_comes_before_or_after_an_item_that_did_not_decode() {
  for stops in [
    [Interrupt::Undecodable, Interrupt::Cancelled],
    [Interrupt::Cancelled, Interrupt::Undecodable],
  ] {
    let command = stopped_after_it_finished(Ok(Finished::Result(Arg::Null)), &stops).await;
    assert!(answers(&command, StatusCode::Cancelled), "{command:?}");
  }
}

#[tokio::test]
async fn call_deadline_overrides_a_finished_task_and_an_undecodable_item_but_never_cancel() {
  use Interrupt::{Cancelled, DeadlineExceeded, Undecodable};

  for (stops, expected) in [
    (&[DeadlineExceeded][..], StatusCode::DeadlineExceeded),
    (&[DeadlineExceeded, Undecodable], StatusCode::DeadlineExceeded),
    (&[Undecodable, DeadlineExceeded], StatusCode::DeadlineExceeded),
    (&[DeadlineExceeded, Cancelled], StatusCode::Cancelled),
    (&[Cancelled, DeadlineExceeded], StatusCode::Cancelled),
  ] {
    let command = stopped_after_it_finished(Ok(Finished::Result(Arg::Null)), stops).await;
    assert!(answers(&command, expected), "{command:?}");
  }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
  Cancel,
  Undecodable,
  Abort,
}

struct Outcome {
  command: Command,
  slots: usize,
}

async fn settled<F>(body: F, flagged: bool, acts: &[Act]) -> Outcome
where
  F: Future<Output = Result<Finished, HandlerError<Arg>>> + Send + 'static,
{
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let task = calls.running.spawn(async move {
    let running = super::Caught::start(super::Failure::HandlerPanic, None, || Box::pin(body));
    super::Settled::handler(running.await, Codec::Cbor, None, false)
  });
  let input = Arc::new(InputState::default());
  if flagged {
    input.record(ItemFailure::Undecodable);
  }
  let running = RunningCall {
    stream: 2,
    method: MethodName::parse("chat/upload").unwrap(),
    drop_fault: Arc::default(),
    stop: None,
    input: Some(Arc::clone(&input)),
  };
  calls.streams.insert(task.id(), running);
  calls.tasks.insert(2, task.clone());
  let _delivered = slot_on(&mut calls, 2);
  if !acts.contains(&Act::Abort) {
    eventually(|| task.is_finished(), "the handler to finish").await;
  }
  for act in acts {
    match act {
      Act::Cancel => calls.stop(2, Stop::Cancelled),
      Act::Undecodable => input.record(ItemFailure::Undecodable),
      Act::Abort => task.abort(),
    }
  }
  let joined = calls.running.join_next_with_id().await.unwrap();
  let Some(Input::Command(command)) = calls.answered(joined, &mut unestablished()) else {
    panic!("expected a command");
  };
  Outcome {
    command,
    slots: calls.slots.len(),
  }
}

async fn panics() -> Result<Finished, HandlerError<Arg>> {
  panic!("the handler panicked on the decode error")
}

async fn hangs() -> Result<Finished, HandlerError<Arg>> {
  std::future::pending().await
}

#[tokio::test(start_paused = true)]
async fn panic_after_a_paused_sleep_answers_internal_and_logs_once() {
  let (log, _logging) = capture_log();
  let outcome = settled(
    async {
      tokio::time::sleep(Duration::from_millis(1)).await;
      panic!("late panic under paused time")
    },
    false,
    &[],
  )
  .await;
  assert!(answers(&outcome.command, StatusCode::Internal), "{:?}", outcome.command);
  assert_eq!(lines_naming(&log, "late panic under paused time"), 1);
}

#[tokio::test]
async fn reads_the_input_failure_on_every_way_a_handler_ends() {
  let (log, _logging) = capture_log();
  let returned = settled(async { Ok(Finished::Result(Arg::Null)) }, true, &[]).await;
  let failed = settled(async { Err(HandlerError::unexpected("decode")) }, true, &[]).await;
  let closed = settled(async { Err(HandlerError::Closed) }, true, &[]).await;
  let panicked = settled(panics(), true, &[]).await;
  let aborted = settled(hangs(), true, &[Act::Abort]).await;
  for (how, outcome) in [
    ("a return", returned),
    ("an error", failed),
    ("a closed source", closed),
    ("a panic", panicked),
    ("an abort", aborted),
  ] {
    assert!(
      answers(&outcome.command, StatusCode::InvalidArgument),
      "{how}: {:?}",
      outcome.command
    );
  }
  assert!(!log.text().contains("call failed unexpectedly"), "{}", log.text());
  assert_eq!(lines_naming(&log, "call handler panicked"), 1);
}

#[tokio::test]
async fn answers_internal_for_a_panic_when_no_item_failed_to_decode() {
  let panicked = settled(panics(), false, &[]).await;
  assert!(answers(&panicked.command, StatusCode::Internal), "{:?}", panicked.command);
}

#[tokio::test]
async fn answers_cancelled_over_an_input_failure_whatever_the_handler_did() {
  let (log, _logging) = capture_log();
  let returned = settled(async { Ok(Finished::Result(Arg::Null)) }, true, &[Act::Cancel]).await;
  let panicked = settled(panics(), true, &[Act::Cancel]).await;
  let both = settled(panics(), false, &[Act::Undecodable, Act::Cancel]).await;
  assert_eq!(lines_naming(&log, "call handler panicked"), 2);
  for outcome in [returned, panicked, both] {
    assert!(answers(&outcome.command, StatusCode::Cancelled), "{:?}", outcome.command);
  }
}

#[tokio::test]
async fn removes_the_slot_of_a_call_once_it_is_answered() {
  let returned = settled(async { Ok(Finished::Result(Arg::Null)) }, false, &[]).await;
  let failed = settled(async { Err(HandlerError::unexpected("disk full")) }, false, &[]).await;
  let cancelled = settled(async { Ok(Finished::Result(Arg::Null)) }, false, &[Act::Cancel]).await;
  let undecodable = settled(async { Ok(Finished::Result(Arg::Null)) }, false, &[Act::Undecodable]).await;
  let flagged = settled(panics(), true, &[]).await;
  for (how, outcome) in [
    ("a result", returned),
    ("a handler error", failed),
    ("a cancel", cancelled),
    ("an undecodable item", undecodable),
    ("a panic on an undecodable item", flagged),
  ] {
    assert_eq!(outcome.slots, 0, "{how}");
  }
}

fn unestablished() -> Session {
  Session::server(&SessionConfig::default().validate().unwrap(), std::time::Instant::now())
}

fn session_with_upload(frames: Vec<Vec<u8>>) -> Session {
  session_with_call(2, "chat/upload", frames)
}

fn dispatch_stream(calls: &mut Calls<'_, AllowAll>, session: &mut Session, stream: u8, name: &str, shape: u8) {
  let frame = call_frame_shaped(stream, name, shape, &[0x80]);
  session.handle_input(Input::Message(frame.into()), std::time::Instant::now());
  let Some(Output::Call { stream, call, admission }) = session.poll_output() else {
    panic!("expected a stream call");
  };
  calls.dispatch(stream, &call, admission, session);
}

fn deliver(calls: &mut Calls<'_, AllowAll>, session: &mut Session, stream: u8, item: u8) {
  let frame = method_frame(stream, 0x11, &[], &[item]);
  session.handle_input(Input::Message(frame.into()), std::time::Instant::now());
  assert!(matches!(session.poll_output(), Some(Output::Readable { .. })));
  let pull = calls.pull_inbox.try_recv().unwrap();
  assert_eq!(pull, u64::from(stream));
  calls.take(session, pull);
}

fn transmitted(session: &mut Session) -> Answer {
  let Some(Output::Transmit(message)) = session.poll_output() else {
    panic!("expected a transmitted frame");
  };
  answer_in(&message)
}

async fn finish_stream(calls: &mut Calls<'_, AllowAll>, session: &mut Session) -> Answer {
  let joined = calls.running.join_next_with_id().await.unwrap();
  let answer = calls.answered(joined, session).unwrap();
  session.handle_input(answer, std::time::Instant::now());
  let answer = transmitted(session);
  assert!(session.poll_output().is_none());
  answer
}

fn check_credit(session: &mut Session, stream: u64) {
  let credit = transmitted(session);
  assert_eq!((credit.stream, credit.frame_type), (stream, 0x16));
  assert_eq!(credit.header, BTreeMap::from([(25, Value::from(1))]));
  assert!(credit.data.is_empty());
}

fn check_input_error(answer: Answer, stream: u64, code: u8, message: &str) {
  assert_error(&answer, stream, code);
  assert_eq!(
    answer.header,
    BTreeMap::from([(6, Value::from(code)), (7, Value::from(message))])
  );
  assert!(answer.data.is_empty());
}

#[tokio::test(start_paused = true)]
async fn failed_read_cannot_lose_its_wake_on_a_full_pull_queue() {
  let mut stalled = Vec::new();
  for (item, code, message) in [
    (0xff, 3, "item does not decode"),
    (2, 3, "item does not decode"),
    (0, 13, "internal error"),
  ] {
    let resume = Arc::new(Notify::new());
    let gate = Arc::clone(&resume);
    let upload = Handler::client_stream(0, move |_, accepts, _| {
      let gate = Arc::clone(&gate);
      async move {
        let mut source = crate::service::Accepts::<conversion::CheckedItem>::new(accepts);
        assert!(source.next().now_or_never().is_none());
        gate.notified().await;
        let _ = source.next().now_or_never();
        std::future::pending().await
      }
    });
    let echo = Handler::client_stream(0, |_, mut accepts, _| async move { Ok(accepts.next().await?.unwrap()) });
    let mut methods = Services::new();
    for (name, handler) in [("chat/upload", upload), ("chat/echo", echo)] {
      methods
        .registry
        .register_server_method(name, MethodEntry::call(handler).with_shape(Shape::ClientStream))
        .unwrap();
    }
    let mut calls = bare_calls(&methods);
    let mut session = established_for_streams();
    dispatch_stream(&mut calls, &mut session, 2, "chat/upload", 2);
    eventually(|| calls.pull_inbox.len() == 1, "the first read").await;
    deliver(&mut calls, &mut session, 2, item);
    check_credit(&mut session, 2);
    dispatch_stream(&mut calls, &mut session, 4, "chat/echo", 2);
    eventually(|| calls.pulls.capacity() == 0, "the sibling to fill the queue").await;
    resume.notify_one();
    match timeout(EXPECT_WITHIN, finish_stream(&mut calls, &mut session)).await {
      Ok(answer) => check_input_error(answer, 2, code, message),
      Err(_) => {
        stalled.push(item);
        continue;
      }
    }
    assert!(!calls.slots.contains_key(&2));
    assert!(!calls.tasks.contains_key(&2));
    deliver(&mut calls, &mut session, 4, 3);
    check_credit(&mut session, 4);
    check_sibling_result(&mut calls, &mut session).await;
  }
  assert!(stalled.is_empty(), "lost wake for items {stalled:?}");
}

#[tokio::test(start_paused = true)]
async fn input_failure_logs_handler_and_drop_panics_independently() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  for (name, pending) in [("chat/drop", true), ("chat/panic", false)] {
    let handler = Handler::client_stream(0, move |_, accepts, _| async move {
      let mut source = crate::service::Accepts::<conversion::CheckedItem>::new(accepts);
      let _ = source.next().await;
      if pending {
        let _guard = PanicOnDrop;
        std::future::pending().await
      } else {
        panic!("handler\nfailed")
      }
    });
    methods
      .registry
      .register_server_method(name, MethodEntry::call(handler).with_shape(Shape::ClientStream))
      .unwrap();
  }
  let mut calls = bare_calls(&methods);
  calls.disclosure.disclose = true;
  let mut session = established_for_streams();
  for (index, name) in ["chat/drop", "chat/panic"].into_iter().cycle().take(14).enumerate() {
    let stream = u8::try_from(2 * (index + 1)).unwrap();
    dispatch_stream(&mut calls, &mut session, stream, name, 2);
    eventually(|| !calls.pull_inbox.is_empty(), "the handler to ask for input").await;
    let limit = index < 2;
    deliver(&mut calls, &mut session, stream, u8::from(limit));
    check_credit(&mut session, u64::from(stream));
    let answer = timeout(EXPECT_WITHIN, finish_stream(&mut calls, &mut session)).await.unwrap();
    let (code, message) = if limit {
      (3, "item does not decode")
    } else {
      (13, "stream item conversion failed")
    };
    check_input_error(answer, u64::from(stream), code, message);
    let count = index / 2 + 1;
    let panic = if name == "chat/drop" {
      "panic while stopping"
    } else {
      r"handler\nfailed"
    };
    assert_eq!(lines_naming(&log, panic), count.min(5));
    assert_eq!(
      lines_naming(&log, "stream item conversion failed"),
      index.saturating_sub(1).min(10)
    );
  }
  assert_eq!(lines_naming(&log, "failure=HandlerPanic"), 2);
  assert_eq!(lines_naming(&log, "failure=Unexpected"), 2);
}

fn with_sibling(name: &str, entry: MethodEntry<Handler>) -> Services {
  let mut methods = Services::new();
  methods.registry.register_server_method(name, entry).unwrap();
  let ping = Handler::new(0, |_| async { Arg::Unsigned(3) });
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(ping))
    .unwrap();
  methods
}

async fn check_sibling(calls: &mut Calls<'_, AllowAll>, session: &mut Session) {
  dispatch_stream(calls, session, 4, "chat/ping", 0);
  check_sibling_result(calls, session).await;
}

async fn check_sibling_result(calls: &mut Calls<'_, AllowAll>, session: &mut Session) {
  let answer = finish_stream(calls, session).await;
  assert_eq!((answer.stream, answer.frame_type), (4, 0x13));
  assert!(answer.header.is_empty());
  assert_eq!(answer.data, [3]);
  assert!(calls.slots.is_empty() && calls.tasks.is_empty() && calls.streams.is_empty());
}

#[tokio::test(start_paused = true)]
async fn input_completion_orders_detached_reads() {
  for before in [true, false] {
    let (send, mut detached) = mpsc::channel(1);
    let handler = Handler::client_stream(0, move |_, mut accepts, _| {
      let send = send.clone();
      async move {
        assert!(accepts.next().now_or_never().is_none());
        send.try_send(accepts).unwrap();
        Ok(Arg::Unsigned(7))
      }
    });
    let methods = with_sibling("chat/upload", MethodEntry::call(handler).with_shape(Shape::ClientStream));
    let mut calls = bare_calls(&methods);
    let mut session = established_for_streams();
    dispatch_stream(&mut calls, &mut session, 2, "chat/upload", 2);
    let mut accepts = timeout(EXPECT_WITHIN, detached.recv()).await.unwrap().unwrap();
    deliver(&mut calls, &mut session, 2, 0xff);
    check_credit(&mut session, 2);
    eventually(|| calls.tasks[&2].is_finished(), "the detached handler to finish").await;
    if before {
      assert!(matches!(
        accepts.next().await,
        Err(crate::methods::AcceptError::Undecodable(_))
      ));
      check_input_error(finish_stream(&mut calls, &mut session).await, 2, 3, "item does not decode");
    } else {
      let answer = finish_stream(&mut calls, &mut session).await;
      assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
      assert!(answer.header.is_empty());
      assert_eq!(answer.data, [7]);
      assert!(matches!(
        accepts.next().await,
        Err(crate::methods::AcceptError::Undecodable(_))
      ));
    }
    check_sibling(&mut calls, &mut session).await;
  }
}

#[tokio::test(start_paused = true)]
async fn input_failure_allows_only_the_handed_over_item() {
  let handler = Handler::bidi(0, |_, mut yields, mut accepts, _| async move {
    yields.send(Arg::Unsigned(1)).await?;
    let _ = accepts.next().await;
    Ok(())
  });
  let methods = with_sibling("chat/echo", MethodEntry::call(handler).with_shape(Shape::Bidirectional));
  let mut calls = bare_calls(&methods);
  let mut session = established_for_streams();
  dispatch_stream(&mut calls, &mut session, 2, "chat/echo", 3);
  let sent = timeout(EXPECT_WITHIN, calls.item_inbox.recv()).await.unwrap().unwrap();
  calls.send_item(&mut session, sent);
  let item = transmitted(&mut session);
  assert_eq!((item.stream, item.frame_type), (2, 0x11));
  assert!(item.header.is_empty());
  assert_eq!(item.data, [1]);
  let parked = parked_on(&mut calls, 2);
  let (reply, answer) = oneshot::channel();
  calls
    .items
    .try_send(Yielded {
      stream: 2,
      data: Bytes::from_static(&[2]),
      reply,
    })
    .unwrap();
  eventually(|| !calls.pull_inbox.is_empty(), "the bidi handler to request input").await;
  deliver(&mut calls, &mut session, 2, 0xff);
  check_credit(&mut session, 2);
  check_input_error(finish_stream(&mut calls, &mut session).await, 2, 3, "item does not decode");
  assert!(parked.await.is_err());
  let queued = calls.item_inbox.try_recv().unwrap();
  calls.send_item(&mut session, queued);
  assert_eq!(answer.await, Ok(Err(ItemRefused::Closed)));
  let credit = method_frame(2, 0x16, &[0xa1, 0x18, 0x19, 1], &[]);
  session.handle_input(Input::Message(credit.into()), std::time::Instant::now());
  calls.unblocked(&mut session, 2);
  assert!(session.poll_output().is_none());
  check_sibling(&mut calls, &mut session).await;
}

#[tokio::test(start_paused = true)]
async fn stopping_a_failed_read_keeps_the_drop_log_and_only_the_stop_answer() {
  for stop in [Some(Stop::Cancelled), Some(Stop::DeadlineExceeded), None] {
    let (log, _logging) = capture_log();
    let handler = Handler::bidi(0, |_, _, mut accepts, _| async move {
      let _guard = PanicOnDrop;
      let _ = accepts.next().await;
      std::future::pending().await
    });
    let methods = with_sibling("chat/echo", MethodEntry::call(handler).with_shape(Shape::Bidirectional));
    let mut calls = bare_calls(&methods);
    let mut session = established_for_streams();
    dispatch_stream(&mut calls, &mut session, 2, "chat/echo", 3);
    eventually(|| !calls.pull_inbox.is_empty(), "the pending read").await;
    let parked = parked_on(&mut calls, 2);
    if let Some(stop) = stop {
      deliver(&mut calls, &mut session, 2, 0xff);
      check_credit(&mut session, 2);
      eventually(|| calls.tasks[&2].is_finished(), "the wake to drop the handler").await;
      calls.stop(2, stop);
      let answer = finish_stream(&mut calls, &mut session).await;
      match stop {
        Stop::Cancelled => check_input_error(answer, 2, 1, "cancelled"),
        Stop::DeadlineExceeded => check_input_error(answer, 2, 4, "deadline exceeded"),
      }
      assert_eq!(lines_naming(&log, "panic while stopping"), 1);
      check_sibling(&mut calls, &mut session).await;
    } else {
      let task = calls.tasks[&2].clone();
      calls.end();
      eventually(|| task.is_finished(), "the pending handler to drop").await;
      assert!(calls.running.is_empty() && calls.slots.is_empty());
      assert!(session.poll_output().is_none());
    }
    assert!(parked.await.is_err());
  }
}

fn established_for_streams() -> Session {
  let now = std::time::Instant::now();
  let mut session = Session::server(&SessionConfig::default().validate().unwrap(), now);
  session.handle_input(Input::Message(Bytes::from(hello_with_streams())), now);
  session.handle_input(
    Input::Authenticated {
      session: SessionId::parse("AAAAAAAAAAAAAAAAAAAAAA").unwrap(),
      user: None,
    },
    now,
  );
  while session.poll_output().is_some() {}
  session
}

fn session_with_call(shape: u8, method: &str, frames: Vec<Vec<u8>>) -> Session {
  let now = std::time::Instant::now();
  let mut session = established_for_streams();
  for frame in std::iter::once(call_frame_shaped(2, method, shape, &[0x80])).chain(frames) {
    session.handle_input(Input::Message(Bytes::from(frame)), now);
  }
  while session.poll_output().is_some() {}
  session
}

fn slot_on(calls: &mut Calls<'_, AllowAll>, stream: u64) -> mpsc::Receiver<Delivered> {
  let (delivery, delivered) = mpsc::channel(1);
  calls.slots.insert(
    stream,
    Slot {
      delivery,
      waiting: false,
    },
  );
  delivered
}

#[tokio::test]
async fn drains_a_bidi_call_at_its_end_before_answering() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_call(
    3,
    "chat/echo",
    vec![method_frame(2, 0x11, &[], &[0x01]), method_frame(2, 0x11, &[], &[0x02])],
  );
  running_feed(&mut calls, 2, async { Ok(Finished::End) });
  let joined = calls.running.join_next_with_id().await.unwrap();
  let answer = calls.answered(joined, &mut session);
  assert!(matches!(answer, Some(Input::Command(Command::End { stream: 2 }))));
  let credit = vec![2, 0x16, 0, 5, 4, 0xa1, 0x18, 0x19, 2];
  let mut sent = Vec::new();
  while let Some(output) = session.poll_output() {
    if let Output::Transmit(message) = output {
      sent.push(message.to_vec());
    }
  }
  assert_eq!(sent, [credit], "one CREDIT for both items");
  assert_eq!(
    session.take_item(2, std::time::Instant::now()),
    pavia_proto::session::Taken::Pending
  );
}

#[test]
fn gives_a_handler_that_asked_the_item_the_session_holds() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_upload(vec![method_frame(2, 0x11, &[], &[0x01]), method_frame(2, 0x12, &[], &[])]);
  let mut delivered = slot_on(&mut calls, 2);
  calls.take(&mut session, 2);
  assert_eq!(delivered.try_recv(), Ok(Delivered::Item(Bytes::from_static(&[0x01]))));
  calls.take(&mut session, 2);
  assert_eq!(delivered.try_recv(), Ok(Delivered::Ended));
  assert!(calls.slots.contains_key(&2));
}

#[test]
fn leaves_a_handler_waiting_until_the_session_has_an_item_for_it() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_upload(Vec::new());
  let mut delivered = slot_on(&mut calls, 2);
  calls.take(&mut session, 2);
  assert!(calls.slots.get(&2).is_some_and(|slot| slot.waiting));
  assert_eq!(delivered.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  calls.take(&mut session, 2);
  assert_eq!(delivered.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  session.handle_input(
    Input::Message(Bytes::from(method_frame(2, 0x11, &[], &[0x02]))),
    std::time::Instant::now(),
  );
  calls.readable(&mut session, 2);
  assert_eq!(delivered.try_recv(), Ok(Delivered::Item(Bytes::from_static(&[0x02]))));
  assert!(calls.slots.get(&2).is_some_and(|slot| !slot.waiting));
}

#[test]
fn ignores_a_pull_for_a_call_with_no_slot() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_upload(vec![method_frame(2, 0x11, &[], &[0x01])]);
  calls.take(&mut session, 2);
  assert!(calls.slots.is_empty());
  let taken = session.take_item(2, std::time::Instant::now());
  assert_eq!(taken, pavia_proto::session::Taken::Item(Bytes::from_static(&[0x01])));
}

#[test]
fn drops_the_slot_of_a_call_that_takes_no_more_items() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_upload(Vec::new());
  let mut delivered = slot_on(&mut calls, 4);
  calls.take(&mut session, 4);
  assert!(calls.slots.is_empty());
  assert_eq!(delivered.try_recv(), Err(mpsc::error::TryRecvError::Disconnected));
}

#[test]
fn drops_the_slot_of_a_handler_that_dropped_its_source() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = session_with_upload(vec![method_frame(2, 0x11, &[], &[0x01])]);
  drop(slot_on(&mut calls, 2));
  calls.take(&mut session, 2);
  assert!(calls.slots.is_empty());
}

fn notification_frame(method: &str, data: &[u8]) -> Vec<u8> {
  method_frame(0, 0x20, &method_header(method, 1), data)
}

const GENERAL: &[u8] = &[0x81, 0x67, b'g', b'e', b'n', b'e', b'r', b'a', b'l'];

type Record = Arc<Mutex<Vec<&'static str>>>;

fn notified() -> (Arc<Services>, Record, Arc<Semaphore>) {
  let record: Record = Arc::default();
  let gate = Arc::new(Semaphore::new(0));
  let mut methods = Services::new();
  let noting = |entry: &'static str| {
    let record = Arc::clone(&record);
    move |_| {
      record.lock().unwrap().push(entry);
      async { Arg::Null }
    }
  };
  methods
    .registry
    .register_server_method("chat/typing", MethodEntry::notify(Handler::new(1, noting("typing"))))
    .unwrap();
  methods
    .registry
    .register_server_method("chat/send", MethodEntry::call(Handler::new(1, noting("send"))))
    .unwrap();
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  methods
    .registry
    .register_server_method("test/fast", MethodEntry::notify(Handler::new(0, noting("b"))))
    .unwrap();
  let (slow_record, held) = (Arc::clone(&record), Arc::clone(&gate));
  methods
    .registry
    .register_server_method(
      "test/slow",
      MethodEntry::notify(Handler::new(0, move |_| {
        let (record, gate) = (Arc::clone(&slow_record), Arc::clone(&held));
        async move {
          record.lock().unwrap().push("slow");
          gate.acquire().await.unwrap().forget();
          record.lock().unwrap().push("a");
          Arg::Null
        }
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/broken",
      MethodEntry::notify(Handler::fallible(0, |_| async { Err(HandlerError::unexpected("disk full")) })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/declined",
      MethodEntry::notify(Handler::fallible(0, |_| async {
        let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
        Err(StatusError::new(not_found, "no such room").without_detail().into())
      })),
    )
    .unwrap();
  let streamed = Arc::clone(&record);
  methods
    .registry
    .register_server_method(
      "test/streams",
      MethodEntry::notify(Handler::server_stream(0, move |_, mut yields, _| {
        let streamed = Arc::clone(&streamed);
        async move {
          let sent = yields.send(Arg::Null).await;
          streamed.lock().unwrap().push("streams");
          Ok(sent?)
        }
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/panics",
      MethodEntry::notify(Handler::new(0, |_| async { panic!("handler bug") })),
    )
    .unwrap();
  (Arc::new(methods), record, gate)
}

async fn pinged(socket: &mut Socket, stream: u8) {
  send(socket, call_frame(stream, "chat/ping", &[0x80])).await;
  let answer = next_answer(socket).await;
  assert_eq!((answer.stream, answer.frame_type), (u64::from(stream), 0x13));
}

async fn internal_calls(socket: &mut Socket, method: &str, start: usize, count: usize) {
  let mut header = method_header(method, 2);
  header.extend([0x05, 0]);
  for index in 0..count {
    let stream = start + 2 * index;
    send(socket, call_with_header(stream, &header, &[0x80])).await;
    let answer = next_answer(socket).await;
    assert_error(&answer, u64::try_from(stream).unwrap(), 13);
    assert_eq!(answer.header[&7], Value::Text("internal error".into()));
  }
}

fn assert_limited(log: &Captured, session: &SessionId, method: &str, what: &str, message: &str) {
  let text = log.text();
  let lines: Vec<_> = text
    .lines()
    .filter(|line| line.contains(method) && line.contains(session.as_str()))
    .collect();
  assert_eq!(lines.len(), 6, "{method}");
  for line in &lines[..5] {
    assert!(line.contains(message), "{line}");
    assert!(line.contains(&format!("method=\"{method}\"")), "{line}");
  }
  assert!(lines[5].contains(&format!("what=\"{what}\"")), "{}", lines[5]);
  assert!(lines[5].contains("no more of these failures are logged"), "{}", lines[5]);
}

impl Authorizer for PanicAt {
  fn authorize(&self, _: &Principal, method: &MethodName) -> impl Future<Output = bool> + Send {
    let fail = method.as_str() == "test/authorize";
    if fail && matches!(self, Self::Construction) {
      panic!("before authorization");
    }
    async move {
      assert!(!fail, "during authorization");
      true
    }
  }
}

struct ReadyThenPanics(&'static str);

struct ReadyAuthorization {
  panic_on_drop: bool,
}

impl Future for ReadyAuthorization {
  type Output = bool;

  fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<bool> {
    Poll::Ready(true)
  }
}

impl Drop for ReadyAuthorization {
  fn drop(&mut self) {
    assert!(!self.panic_on_drop, "after authorization");
  }
}

impl Authorizer for ReadyThenPanics {
  fn authorize(&self, _: &Principal, method: &MethodName) -> impl Future<Output = bool> + Send {
    ReadyAuthorization {
      panic_on_drop: method.as_str() == self.0,
    }
  }
}

#[tokio::test]
async fn charges_an_authorizer_that_panics_when_dropped_after_ready_to_the_authorizer() {
  let (log, _guard) = capture_log();
  let (methods, runs) = chat();
  let authorizer = Arc::new(ReadyThenPanics("chat/send"));
  let (mut socket, id) = serving_as(methods, SessionConfig::default(), authorizer).await;
  send(&mut socket, call_frame(2, "chat/send", GENERAL_HELLO)).await;
  assert_refused(&next_answer(&mut socket).await, 2, 13);
  assert_eq!(runs.load(Ordering::SeqCst), 0);
  pinged(&mut socket, 4).await;
  assert_failure_line(
    &log,
    &format!(
      r#"call authorizer panicked session={:?} stream=2 method="chat/send" panic=after authorization"#,
      id.as_str()
    ),
  );
}

#[tokio::test]
async fn notification_lane_logs_an_authorizer_that_panics_when_dropped_after_ready() {
  let (log, _guard) = capture_log();
  let (methods, record, _) = notified();
  let authorizer = Arc::new(ReadyThenPanics("chat/typing"));
  let (mut socket, id) = serving_as(methods, SessionConfig::default(), authorizer).await;
  send(&mut socket, notification_frame("chat/typing", GENERAL)).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the next notification to run").await;
  assert_eq!(*record.lock().unwrap(), ["b"]);
  assert_failure_line(
    &log,
    &format!(
      r#"notification authorizer panicked session={:?} method="chat/typing" panic=after authorization"#,
      id.as_str()
    ),
  );
}

fn assert_failure_line(log: &Captured, expected: &str) {
  let text = log.text();
  let lines: Vec<_> = text.lines().filter(|line| line.contains(" ERROR ")).collect();
  assert_eq!(lines.len(), 1, "{text}");
  assert!(lines[0].ends_with(expected), "{text}\nexpected {expected}");
}

#[derive(Debug, thiserror::Error)]
#[error("x{0}")]
struct LongFailure(String, #[source] io::Error);

#[derive(Debug, Default)]
struct FailureTasks {
  handler: OnceLock<tokio::task::Id>,
  panicked: OnceLock<tokio::task::Id>,
}

impl FailureTasks {
  fn fail(&self, cause: &str) -> ! {
    self.panicked.set(tokio::task::id()).unwrap();
    panic!("{cause} panicked")
  }
}

#[derive(Debug)]
struct SilentLink {
  next: OnceLock<&'static SilentLink>,
  calls: Arc<AtomicUsize>,
}

impl SilentLink {
  fn counted(&self) -> Option<&(dyn std::error::Error + 'static)> {
    (self.calls.fetch_add(1, Ordering::Relaxed) + 1 < 100_000).then_some(self)
  }
}

impl std::fmt::Display for SilentLink {
  fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    Ok(())
  }
}

impl std::error::Error for SilentLink {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    self.next.get().unwrap().counted()
  }
}

#[derive(Debug)]
enum BrokenError {
  Display(Arc<FailureTasks>),
  Source(Arc<FailureTasks>),
  LongThenPanics(usize, Arc<FailureTasks>),
  Drop(Arc<FailureTasks>),
  Refuses,
  Writes(Arc<AtomicUsize>),
  Silent(&'static SilentLink),
  Cycle,
}

const CHUNK: &str = "the next error in the chain: ";

impl std::fmt::Display for BrokenError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::Display(tasks) => tasks.fail("display"),
      Self::LongThenPanics(n, _) => f.write_str(&"a".repeat(*n)),
      Self::Refuses => {
        f.write_str("outer")?;
        Err(std::fmt::Error)
      }
      Self::Source(_) | Self::Drop(_) => f.write_str("outer"),
      Self::Writes(count) => {
        for _ in 0..1_000_000 {
          count.fetch_add(1, Ordering::Relaxed);
          f.write_str(CHUNK)?;
        }
        Ok(())
      }
      Self::Silent(_) => Ok(()),
      Self::Cycle => {
        f.write_str(CHUNK)?;
        write!(f, "{}", std::error::Error::source(self).unwrap())
      }
    }
  }
}

impl std::error::Error for BrokenError {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    match self {
      Self::Source(tasks) | Self::LongThenPanics(_, tasks) => tasks.fail("source"),
      Self::Silent(link) => link.counted(),
      Self::Cycle => Some(self),
      _ => None,
    }
  }
}

impl Drop for BrokenError {
  fn drop(&mut self) {
    if let Self::Drop(tasks) = self {
      tasks.fail("drop");
    }
  }
}

fn broken_handler(error: impl Fn() -> BrokenError + Send + Sync + 'static) -> Handler {
  Handler::fallible(0, move |_| {
    let error = error();
    async move { Err(HandlerError::unexpected(error)) }
  })
}

fn panicking_handler(fail: impl Fn(Arc<FailureTasks>) -> BrokenError + Send + Sync + 'static) -> (Handler, Arc<FailureTasks>) {
  let tasks = Arc::new(FailureTasks::default());
  let observed = Arc::clone(&tasks);
  let handler = broken_handler(move || {
    observed.handler.set(tokio::task::id()).unwrap();
    fail(Arc::clone(&observed))
  });
  (handler, tasks)
}

async fn check_panicking_call(
  fail: impl Fn(Arc<FailureTasks>) -> BrokenError + Send + Sync + 'static,
  message: &str,
  field: &str,
  disclosed: Option<&str>,
) {
  let (handler, tasks) = panicking_handler(fail);
  check_broken_call(handler, message, || field, disclosed).await;
  assert_eq!(tasks.panicked.get().unwrap(), tasks.handler.get().unwrap());
}

async fn check_broken_call<F: std::fmt::Display>(
  handler: Handler,
  message: &str,
  field: impl FnOnce() -> F,
  disclosed: Option<&str>,
) {
  let (log, _guard) = capture_log();
  let (mut methods, _) = chat();
  Arc::get_mut(&mut methods)
    .unwrap()
    .registry
    .register_server_method("test/fail", MethodEntry::call(handler))
    .unwrap();
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = disclosed.is_some();
  let (mut socket, id) = serving_as(methods, config, Arc::new(AllowAll)).await;
  send(&mut socket, call_frame(2, "test/fail", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_error(&answer, 2, 13);
  assert_eq!(answer.header[&7], Value::Text(disclosed.unwrap_or("internal error").into()));
  pinged(&mut socket, 4).await;
  let field = field();
  assert_failure_line(
    &log,
    &format!(
      r#"call {message} session={:?} stream=2 method="test/fail" {field}"#,
      id.as_str()
    ),
  );
}

const FORMATTING_PANIC: &str = "the error panicked while formatted";

#[tokio::test]
async fn logs_a_display_that_returns_an_error_as_a_formatting_failure() {
  check_broken_call(
    broken_handler(|| BrokenError::Refuses),
    "failed unexpectedly",
    || "error=outer: the error failed to format",
    None,
  )
  .await;
}

#[tokio::test]
async fn survives_an_unexpected_error_whose_display_panics() {
  check_panicking_call(
    BrokenError::Display,
    "failed unexpectedly",
    &format!("error={FORMATTING_PANIC}"),
    None,
  )
  .await;
}

#[tokio::test]
async fn survives_an_unexpected_error_whose_source_panics() {
  check_panicking_call(
    BrokenError::Source,
    "failed unexpectedly",
    &format!("error=outer: {FORMATTING_PANIC}"),
    None,
  )
  .await;
}

#[tokio::test]
async fn survives_an_unexpected_error_whose_drop_panics() {
  check_panicking_call(BrokenError::Drop, "failed unexpectedly", "error=outer", None).await;
}

#[tokio::test]
async fn survives_a_panic_payload_whose_drop_panics() {
  check_panicking_call(
    |tasks| std::panic::panic_any(BrokenError::Drop(tasks)),
    "handler panicked",
    "panic=the panic payload is not text",
    None,
  )
  .await;
}

#[tokio::test]
async fn shows_the_fallback_text_when_a_disclosed_error_panics_in_development() {
  check_panicking_call(
    BrokenError::Display,
    "failed unexpectedly",
    &format!("error={FORMATTING_PANIC}"),
    Some(FORMATTING_PANIC),
  )
  .await;
}

#[tokio::test]
async fn answers_only_the_cut_own_text_when_a_long_error_fails_formatting() {
  let answer = "a".repeat(988);
  let field = format!("error={answer}: {FORMATTING_PANIC}");
  check_panicking_call(
    |tasks| BrokenError::LongThenPanics(1000, tasks),
    "failed unexpectedly",
    &field,
    Some(&answer),
  )
  .await;
}

#[test]
fn bounds_one_long_write_to_one_character_past_the_limit() {
  use super::failures::{Failure, Fault};

  let fault = Fault::error(Failure::Unexpected, Box::new(io::Error::other("é".repeat(2048))));
  assert_eq!(fault.message(), "é".repeat(513));

  let prefixed = LongFailure("é".repeat(2048), io::Error::other("inner cause"));
  let fault = Fault::error(Failure::Unexpected, Box::new(prefixed));
  assert_eq!(fault.message(), format!("x{}", "é".repeat(512)));
}

#[tokio::test]
async fn marks_the_cut_when_the_own_text_fills_the_bound_and_has_a_source() {
  let handler = Handler::fallible(0, |_| async {
    Err(HandlerError::unexpected(LongFailure(
      "b".repeat(1023),
      io::Error::other("inner cause"),
    )))
  });
  let field = format!("error=x{}…", "b".repeat(1023));
  check_broken_call(handler, "failed unexpectedly", || field, None).await;
}

#[tokio::test]
async fn keeps_the_fallback_within_the_bound_after_a_long_error() {
  let field = format!("error={}: {FORMATTING_PANIC}", "a".repeat(988));
  check_panicking_call(
    |tasks| BrokenError::LongThenPanics(1020, tasks),
    "failed unexpectedly",
    &field,
    None,
  )
  .await;
}

fn truncated_chunks() -> String {
  let bound = SessionConfig::MAX_INTERNAL_ERROR_MESSAGE;
  let repeated = CHUNK.repeat(bound / CHUNK.len() + 1);
  format!("error={}…", &repeated[..bound])
}

#[tokio::test]
async fn stops_formatting_a_display_that_writes_in_a_loop() {
  let count = Arc::new(AtomicUsize::new(0));
  let writes = Arc::clone(&count);
  check_broken_call(
    broken_handler(move || BrokenError::Writes(Arc::clone(&writes))),
    "failed unexpectedly",
    truncated_chunks,
    None,
  )
  .await;
  assert!(count.load(Ordering::Relaxed) <= SessionConfig::MAX_INTERNAL_ERROR_MESSAGE / CHUNK.len() + 2);
}

#[tokio::test]
async fn stops_formatting_a_display_that_formats_its_own_cyclic_source() {
  check_broken_call(
    broken_handler(|| BrokenError::Cycle),
    "failed unexpectedly",
    truncated_chunks,
    None,
  )
  .await;
}

#[tokio::test]
async fn ends_a_zero_width_cyclic_source_chain_at_the_byte_bound() {
  for two_links in [false, true] {
    let calls = Arc::new(AtomicUsize::new(0));
    let link = || -> &'static SilentLink {
      Box::leak(Box::new(SilentLink {
        next: OnceLock::new(),
        calls: Arc::clone(&calls),
      }))
    };
    let a = link();
    if two_links {
      let b = link();
      a.next.set(b).unwrap();
      b.next.set(a).unwrap();
    } else {
      a.next.set(a).unwrap();
    }
    let handler = broken_handler(move || BrokenError::Silent(a));
    check_broken_call(
      handler,
      "failed unexpectedly",
      || {
        assert_eq!(calls.load(Ordering::Relaxed), 513);
        format!("error={}…", ": ".repeat(512))
      },
      None,
    )
    .await;
  }
}

async fn check_broken_notification(
  fail: impl Fn(Arc<FailureTasks>) -> BrokenError + Send + Sync + 'static,
  message: &str,
  field: &str,
) {
  let (log, _guard) = capture_log();
  let (mut methods, record, _) = notified();
  let (handler, tasks) = panicking_handler(fail);
  Arc::get_mut(&mut methods)
    .unwrap()
    .registry
    .register_server_method("test/fail", MethodEntry::notify(handler))
    .unwrap();
  let (mut socket, id) = serving_notified(methods).await;
  send(&mut socket, notification_frame("test/fail", &[0x80])).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the next notification to run").await;
  assert_eq!(*record.lock().unwrap(), ["b"]);
  assert_failure_line(
    &log,
    &format!(
      r#"notification {message} session={:?} method="test/fail" {field}"#,
      id.as_str()
    ),
  );
  assert_eq!(tasks.panicked.get().unwrap(), tasks.handler.get().unwrap());
}

#[tokio::test]
async fn notification_lane_survives_an_error_whose_display_panics() {
  check_broken_notification(
    BrokenError::Display,
    "failed unexpectedly",
    &format!("error={FORMATTING_PANIC}"),
  )
  .await;
}

#[tokio::test]
async fn notification_lane_survives_an_error_whose_source_panics() {
  check_broken_notification(
    BrokenError::Source,
    "failed unexpectedly",
    &format!("error=outer: {FORMATTING_PANIC}"),
  )
  .await;
}

#[tokio::test]
async fn notification_lane_survives_an_error_whose_drop_panics() {
  check_broken_notification(BrokenError::Drop, "failed unexpectedly", "error=outer").await;
}

#[tokio::test]
async fn notification_lane_survives_a_panic_payload_whose_drop_panics() {
  check_broken_notification(
    |tasks| std::panic::panic_any(BrokenError::Drop(tasks)),
    "handler panicked",
    "panic=the panic payload is not text",
  )
  .await;
}

#[test]
fn report_composes_the_line_of_each_reachable_failure() {
  use super::failures::{Failure, FailureLog, Fault, Scope, report_authentication};

  let method = MethodName::parse("test/fail").unwrap();
  let mut failures = FailureLog::default();
  for (failure, phrase, field) in [
    (Failure::HandlerPanic, "handler panicked", "panic=oops"),
    (Failure::AuthorizerPanic, "authorizer panicked", "panic=oops"),
    (Failure::Unexpected, "failed unexpectedly", "error=oops"),
    (Failure::Unencodable, "failed unexpectedly", "error=oops"),
    (Failure::ServerPanic, "panicked in server code", "panic=server code panicked"),
  ] {
    let fault = match failure {
      Failure::Unexpected | Failure::Unencodable => Fault::error(failure, Box::new(io::Error::other("oops"))),
      Failure::HandlerPanic
      | Failure::AuthorizerPanic
      | Failure::AuthenticatorPanic
      | Failure::RequestDropPanic
      | Failure::ServerPanic => Fault::panic(failure, Box::new("oops")),
    };
    {
      let (log, _guard) = capture_log();
      failures.report(
        Some("s"),
        Scope::Call {
          stream: 2,
          method: &method,
        },
        &fault,
      );
      assert_failure_line(
        &log,
        &format!(r#"call {phrase} session="s" stream=2 method="test/fail" {field}"#),
      );
    }
    if failure != Failure::Unencodable {
      let (log, _guard) = capture_log();
      failures.report(Some("s"), Scope::Notification { method: &method }, &fault);
      assert_failure_line(
        &log,
        &format!(r#"notification {phrase} session="s" method="test/fail" {field}"#),
      );
    }
  }
  let (log, _guard) = capture_log();
  report_authentication(&Fault::panic(Failure::AuthenticatorPanic, Box::new("oops")));
  assert_failure_line(&log, "authenticator panicked panic=oops");
  let (log, _guard) = capture_log();
  let dropped = Fault::panic(Failure::RequestDropPanic, Box::new("sid=secret-cookie"));
  report_authentication(&dropped);
  assert_failure_line(&log, "request context drop panicked panic=the panic payload is withheld");
  assert!(!log.text().contains("secret-cookie"), "{}", log.text());
  assert!(!dropped.message().contains("secret-cookie"), "{}", dropped.message());
}

#[tokio::test]
async fn failure_table_answers_and_logs_each_side_stage_and_kind() {
  let early = Handler::new(0, |_| -> std::future::Ready<Arg> { panic!("before handling") });
  let mut calls = failing();
  let methods = Arc::get_mut(&mut calls).unwrap();
  for (method, handler) in [
    ("test/authorize", Handler::new(0, |_| async { Arg::Null })),
    ("test/early", early.clone()),
    ("test/panic", Handler::new(0, |_| async { panic!("during\nhandling") })),
    ("test/result", Handler::new(0, |_| async { Arg::Simple(25) })),
    (
      "test/long",
      Handler::fallible(0, |_| async {
        Err(HandlerError::unexpected(LongFailure(
          "é".repeat(600),
          io::Error::other("inner cause"),
        )))
      }),
    ),
  ] {
    methods
      .registry
      .register_server_method(method, MethodEntry::call(handler))
      .unwrap();
  }
  let cut = format!("x{}", "é".repeat(511));
  let long = format!("error={cut}…");
  let invalid = "simple value 20 to 31 has another form or none";
  let encoding = format!("error={invalid}");
  for disclose in [false, true] {
    for (method, when, message, field, own) in [
      (
        "test/authorize",
        PanicAt::Construction,
        "call authorizer panicked",
        "panic=before authorization",
        "before authorization",
      ),
      (
        "test/authorize",
        PanicAt::FirstPoll,
        "call authorizer panicked",
        "panic=during authorization",
        "during authorization",
      ),
      (
        "test/early",
        PanicAt::Construction,
        "call handler panicked",
        "panic=before handling",
        "before handling",
      ),
      (
        "test/panic",
        PanicAt::FirstPoll,
        "call handler panicked",
        r"panic=during\nhandling",
        "during\nhandling",
      ),
      (
        "users/load",
        PanicAt::FirstPoll,
        "call failed unexpectedly",
        "error=loading the user failed: disk full",
        "loading the user failed",
      ),
      ("test/long", PanicAt::FirstPoll, "call failed unexpectedly", &long, &cut),
      (
        "test/result",
        PanicAt::FirstPoll,
        "call failed unexpectedly",
        &encoding,
        invalid,
      ),
      (
        "users/odd",
        PanicAt::FirstPoll,
        "call failed unexpectedly",
        &encoding,
        invalid,
      ),
    ] {
      let (log, _guard) = capture_log();
      let mut config = SessionConfig::default();
      config.disclose_internal_errors = disclose;
      let (mut socket, id) = serving_as(Arc::clone(&calls), config, Arc::new(when)).await;
      send(&mut socket, call_frame(2, method, &[0x80])).await;
      let answer = next_answer(&mut socket).await;
      if method == "test/authorize" {
        assert_refused(&answer, 2, 13);
      } else {
        assert_error(&answer, 2, 13);
      }
      let expected = if disclose { own } else { "internal error" };
      assert_eq!(answer.header[&7], Value::Text(expected.into()), "{method}");
      assert_failure_line(
        &log,
        &format!("{message} session={:?} stream=2 method={method:?} {field}", id.as_str()),
      );
    }
  }

  let (mut notifications, _, _) = notified();
  let methods = Arc::get_mut(&mut notifications).unwrap();
  methods
    .registry
    .register_server_method("test/early", MethodEntry::notify(early))
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/authorize",
      MethodEntry::notify(Handler::new(0, |_| async { Arg::Null })),
    )
    .unwrap();
  for (method, message, field) in [
    (
      "test/authorize",
      "notification authorizer panicked",
      "panic=during authorization",
    ),
    ("test/early", "notification handler panicked", "panic=before handling"),
    ("test/panics", "notification handler panicked", "panic=handler bug"),
    ("test/broken", "notification failed unexpectedly", "error=disk full"),
  ] {
    let (log, _guard) = capture_log();
    let (mut socket, id) = serving_as(
      Arc::clone(&notifications),
      SessionConfig::default(),
      Arc::new(PanicAt::FirstPoll),
    )
    .await;
    send(&mut socket, notification_frame(method, &[0x80])).await;
    eventually(|| lines_naming(&log, method) != 0, "the notification failure").await;
    pinged(&mut socket, 2).await;
    assert_failure_line(
      &log,
      &format!("{message} session={:?} method={method:?} {field}", id.as_str()),
    );
  }

  for when in [PanicAt::Construction, PanicAt::FirstPoll] {
    let (log, _guard) = capture_log();
    let (address, ending) = listen_with(Registry::new(), SessionConfig::default(), Arc::new(when)).await;
    let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
    send(&mut socket, hello_with_bearer(b"fail")).await;
    let (binary, code, _) = closed(&mut socket).await;
    assert_eq!(binary, [close_frame(8)]);
    assert_eq!(code, WsCloseCode::from(4008));
    assert_eq!(
      ending.await.unwrap(),
      Ending::Closed {
        code: CloseCode::Internal,
        msg: None,
        by: Side::Server
      }
    );
    assert_failure_line(&log, &format!("authenticator panicked panic={}…", "é".repeat(512)));
  }
}

#[tokio::test]
async fn failure_log_limits_panics_per_method_and_session_without_losing_answers() {
  let (log, _guard) = capture_log();
  let (mut methods, _) = chat();
  Arc::get_mut(&mut methods)
    .unwrap()
    .registry
    .register_server_method(
      "chat/other",
      MethodEntry::call(Handler::new(0, |_| async { panic!("another panic") })),
    )
    .unwrap();
  let (mut first, id) = serving_notified(Arc::clone(&methods)).await;
  internal_calls(&mut first, "chat/crash", 2, 1000).await;
  assert_eq!(lines_naming(&log, "chat/crash"), 6);
  assert_limited(&log, &id, "chat/crash", "call", "call handler panicked");
  internal_calls(&mut first, "chat/other", 2002, 1).await;
  assert_eq!(lines_naming(&log, "chat/other"), 1);
  let (mut second, second_id) = serving_notified(methods).await;
  internal_calls(&mut second, "chat/crash", 2, 1).await;
  assert_eq!(lines_naming(&log, "chat/crash"), 7);
  assert!(
    log
      .text()
      .lines()
      .any(|line| line.contains(second_id.as_str()) && line.contains("chat/crash"))
  );
  for line in log.text().lines().filter(|line| line.contains("call handler panicked")) {
    assert!(line.contains("stream="), "{line}");
  }
}

#[tokio::test]
async fn failure_log_limits_unexpected_errors_and_unencodable_details() {
  let (log, _guard) = capture_log();
  let (mut socket, id) = serving_notified(failing()).await;
  internal_calls(&mut socket, "users/save", 2, 1000).await;
  assert_eq!(lines_naming(&log, "users/save"), 6);
  assert_limited(&log, &id, "users/save", "call", "call failed unexpectedly");
  internal_calls(&mut socket, "users/odd", 2002, 8).await;
  assert_limited(&log, &id, "users/odd", "call", "call failed unexpectedly");
  for line in log.text().lines().filter(|line| line.contains("call failed unexpectedly")) {
    assert!(line.contains("stream="), "{line}");
  }
}

#[tokio::test]
async fn failure_log_gives_each_failure_kind_of_one_method_its_own_limit() {
  let (log, _guard) = capture_log();
  let count = Arc::new(AtomicUsize::new(0));
  let handler = Handler::fallible(0, move |_| {
    let n = count.fetch_add(1, Ordering::Relaxed);
    async move {
      match n {
        0..6 => panic!("first kind"),
        6..12 => Err(HandlerError::unexpected("second kind")),
        _ => Ok(Arg::Simple(25)),
      }
    }
  });
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("test/mixed", MethodEntry::call(handler))
    .unwrap();
  let (mut socket, id) = serving_notified(Arc::new(methods)).await;
  internal_calls(&mut socket, "test/mixed", 2, 20).await;
  assert_eq!(lines_naming(&log, "test/mixed"), 18);
  assert_eq!(lines_naming(&log, "first kind"), 5);
  assert_eq!(lines_naming(&log, "second kind"), 5);
  let text = log.text();
  let mut notices = text
    .lines()
    .filter(|line| line.contains("no more of these failures are logged"));
  for kind in ["HandlerPanic", "Unexpected", "Unencodable"] {
    let line = notices.next().unwrap();
    assert!(line.contains(&format!("failure={kind}")), "{line}");
  }
  assert_eq!(notices.next(), None);
  assert_every_line_names(&log, &id);
}

#[tokio::test]
async fn typed_result_and_detail_overflows_are_unencodable() {
  let (log, _guard) = capture_log();
  let overflow = || Arg::Unsigned(u64::from(u32::MAX) + 1);
  let result = Handler::new(0, move |_| async move { overflow() });
  let detail = Handler::fallible(0, move |_| async move {
    let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    Err(StatusError::new(code, "missing").with_detail(overflow()).into())
  });
  let mut methods = Services::new();
  register_typed(&mut methods, "test/result", MethodEntry::call(result).returns::<u32>()).unwrap();
  register_typed(&mut methods, "test/detail", MethodEntry::call(detail).error::<u32>()).unwrap();
  let (mut socket, session) = serving_notified(Arc::new(methods)).await;
  for (method, start) in [("test/result", 2), ("test/detail", 14)] {
    internal_calls(&mut socket, method, start, 6).await;
    assert_limited(&log, &session, method, "call", "u32 out of range");
    assert!(
      log
        .text()
        .lines()
        .any(|line| line.contains(method) && line.contains("failure=Unencodable"))
    );
  }
}

#[tokio::test]
async fn writes_typed_u64_results_and_details_as_decimal_json_strings() {
  let result = Handler::new(0, |_| async { Arg::Unsigned(42) });
  let detail = Handler::fallible(0, |_| async {
    let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    Err(StatusError::new(code, "missing").with_detail(Arg::Unsigned(42)).into())
  });
  let mut methods = Services::new();
  register_typed(&mut methods, "test/result", MethodEntry::call(result).returns::<u64>()).unwrap();
  register_typed(&mut methods, "test/detail", MethodEntry::call(detail).error::<u64>()).unwrap();
  let mut socket = serving_in_json(Arc::new(methods)).await;
  for (stream, method, kind) in [(2, "test/result", 0x13), (4, "test/detail", 0x14)] {
    send(&mut socket, call_frame(stream, method, b"[]")).await;
    let answer = next_answer(&mut socket).await;
    assert_eq!(answer.frame_type, kind);
    assert_eq!(answer.data, br#""42""#);
  }
}

#[tokio::test]
async fn failure_log_counts_an_unencodable_result_apart_from_an_unexpected_error() {
  let (log, _guard) = capture_log();
  let count = Arc::new(AtomicUsize::new(0));
  let handler = Handler::fallible(0, move |_| {
    let n = count.fetch_add(1, Ordering::Relaxed);
    async move {
      if n < 6 {
        Ok(nested(300))
      } else {
        Err(HandlerError::unexpected("second kind"))
      }
    }
  });
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("test/mixed", MethodEntry::call(handler))
    .unwrap();
  let (mut socket, _) = serving_notified(Arc::new(methods)).await;
  internal_calls(&mut socket, "test/mixed", 2, 12).await;
  assert_eq!(lines_naming(&log, "test/mixed"), 12, "{}", log.text());
}

#[tokio::test]
async fn failure_log_counts_an_unencodable_detail_apart_from_an_unexpected_error() {
  let (log, _guard) = capture_log();
  let count = Arc::new(AtomicUsize::new(0));
  let handler = Handler::fallible(0, move |_| {
    let n = count.fetch_add(1, Ordering::Relaxed);
    async move {
      if n < 6 {
        let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
        Err(StatusError::new(invalid, "odd detail").with_detail(Arg::Simple(25)).into())
      } else {
        Err(HandlerError::unexpected("second kind"))
      }
    }
  });
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("test/mixed_detail", MethodEntry::call(handler).error::<u32>())
    .unwrap();
  let (mut socket, _) = serving_notified(Arc::new(methods)).await;
  internal_calls(&mut socket, "test/mixed_detail", 2, 12).await;
  assert_eq!(lines_naming(&log, "test/mixed_detail"), 12, "{}", log.text());
}

#[tokio::test]
async fn failure_log_counts_notification_panics_apart_from_unexpected_errors() {
  let (log, _guard) = capture_log();
  let count = Arc::new(AtomicUsize::new(0));
  let handler = Handler::fallible(0, move |_| {
    let n = count.fetch_add(1, Ordering::Relaxed);
    async move {
      if n < 6 {
        panic!("first kind");
      }
      Err(HandlerError::unexpected("second kind"))
    }
  });
  let (mut methods, record, _) = notified();
  Arc::get_mut(&mut methods)
    .unwrap()
    .registry
    .register_server_method("test/mixed", MethodEntry::notify(handler))
    .unwrap();
  let (mut socket, _) = serving_notified(methods).await;
  send(&mut socket, notification_frame("test/mixed", &[0x80]).repeat(12)).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the last notification to run").await;
  assert_eq!(lines_naming(&log, "test/mixed"), 12, "{}", log.text());
}

#[tokio::test]
async fn failure_log_limits_notification_authorizer_panics() {
  let (log, _guard) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, id) = serving_as(methods, SessionConfig::default(), Arc::new(PanicOn("chat/typing"))).await;
  send(&mut socket, notification_frame("chat/typing", GENERAL).repeat(7)).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the last notification to run").await;
  assert_eq!(*record.lock().unwrap(), ["b"]);
  assert_limited(&log, &id, "chat/typing", "notification", "notification authorizer panicked");
  assert_eq!(lines_naming(&log, "failure=AuthorizerPanic"), 1);
  pinged(&mut socket, 2).await;
}

#[tokio::test]
async fn failure_log_limits_panicking_and_failing_notifications() {
  let (log, _guard) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, id) = serving_notified(methods).await;
  for (method, count) in [("test/panics", 1000), ("test/broken", 8), ("test/fast", 1)] {
    send(&mut socket, notification_frame(method, &[0x80]).repeat(count)).await;
  }
  eventually(|| !record.lock().unwrap().is_empty(), "the last notification to run").await;
  assert_eq!(lines_naming(&log, "test/panics"), 6);
  assert_limited(&log, &id, "test/panics", "notification", "notification handler panicked");
  assert_limited(&log, &id, "test/broken", "notification", "notification failed unexpectedly");
  pinged(&mut socket, 2).await;
}

fn lines_naming(log: &Captured, method: &str) -> usize {
  log.text().lines().filter(|line| line.contains(method)).count()
}

fn assert_every_line_names(log: &Captured, session: &SessionId) {
  let text = log.text();
  assert!(
    !text.is_empty() && text.lines().all(|line| line.contains(session.as_str())),
    "{text}"
  );
}

async fn serving_notified(methods: Arc<Services>) -> (Socket, SessionId) {
  serving_as(methods, SessionConfig::default(), Arc::new(AllowAll)).await
}

#[tokio::test]
async fn runs_a_notification_once_and_sends_nothing_back() {
  let (methods, record, _) = notified();
  let mut socket = serving(methods).await;
  send(&mut socket, notification_frame("chat/typing", GENERAL)).await;
  pinged(&mut socket, 2).await;
  eventually(|| record.lock().unwrap().len() == 1, "the notification handler to run").await;
  pinged(&mut socket, 4).await;
  assert_eq!(*record.lock().unwrap(), ["typing"]);
}

#[tokio::test]
async fn logs_the_welcome_session_id_when_dropping_an_unknown_notification() {
  let (log, _logging) = capture_log();
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let (mut socket, id) = welcomed_over_duplex(&endpoint).await;
  send(&mut socket, notification_frame("nope/nope", GENERAL)).await;
  send(&mut socket, close_frame(0)).await;
  collect(&mut endings, 1).await;
  let text = log.text();
  let session = format!("session={:?}", id.as_str());
  assert!(
    text
      .lines()
      .any(|line| line.contains("notification to an unknown method dropped") && line.contains(&session)),
    "{text}"
  );
}

#[tokio::test]
async fn drops_and_logs_once_a_notification_to_an_unknown_or_a_call_method() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, session) = serving_notified(methods).await;
  for method in ["nope/nope", "chat/send"] {
    send(&mut socket, notification_frame(method, GENERAL)).await;
  }
  pinged(&mut socket, 2).await;
  for method in ["nope/nope", "chat/send"] {
    assert_eq!(lines_naming(&log, method), 1, "{}", log.text());
  }
  assert!(log.text().contains("unknown method"));
  assert_every_line_names(&log, &session);
  assert!(record.lock().unwrap().is_empty());
}

#[tokio::test]
async fn drops_and_logs_once_a_notification_with_arguments_that_do_not_fit() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, session) = serving_notified(methods).await;
  for data in [&[0x83, 0x01, 0x02, 0x03][..], &[0x01], &[0xff]] {
    send(&mut socket, notification_frame("chat/typing", data)).await;
  }
  pinged(&mut socket, 2).await;
  assert_eq!(lines_naming(&log, "chat/typing"), 3, "{}", log.text());
  assert!(log.text().contains("expected 1 arguments, got 3"));
  assert_every_line_names(&log, &session);
  assert!(record.lock().unwrap().is_empty());
}

#[tokio::test]
async fn notification_detail_failure_is_logged_once() {
  let (log, _guard) = capture_log();
  let (mut methods, record, _) = notified();
  let handler = Handler::fallible(0, |_| async {
    let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
    let status = StatusError::new(code, "missing").with_detail(conversion::CheckedItem(0));
    Err(crate::methods::into_handler_error(status.into(), |detail| {
      pavia_codec::to_value(&detail)
    }))
  });
  Arc::get_mut(&mut methods)
    .unwrap()
    .registry
    .register_server_method("test/detail", MethodEntry::notify(handler))
    .unwrap();
  let (mut socket, _) = serving_notified(methods).await;
  send(&mut socket, notification_frame("test/detail", &[0x80])).await;
  send(&mut socket, notification_frame("test/fast", &[0x80])).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the next notification to run").await;
  send(&mut socket, call_frame(2, "chat/ping", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert!(answer.header.is_empty());
  assert_eq!(answer.data, [0xf6]);
  assert_eq!(lines_naming(&log, "test/detail"), 1);
  assert_eq!(lines_naming(&log, "notification failed unexpectedly"), 1);
  assert_eq!(lines_naming(&log, "notification handler returned an error"), 0);
}

#[derive(Debug, thiserror::Error)]
#[error("notifying failed")]
struct NotifyFailed(#[source] io::Error);

#[tokio::test]
async fn logs_the_source_chain_of_an_unexpected_notification_error() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method(
      "test/chain",
      MethodEntry::notify(Handler::fallible(0, |_| async {
        Err(HandlerError::unexpected(NotifyFailed(io::Error::other("inner cause"))))
      })),
    )
    .unwrap();
  let (mut socket, _) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, notification_frame("test/chain", &[0x80])).await;
  eventually(|| log.text().contains("notifying failed"), "the failure to be logged").await;
  assert!(log.text().contains("notifying failed: inner cause"), "{}", log.text());
}

#[tokio::test]
async fn cuts_and_escapes_a_notification_status_without_replying() {
  let (log, _logging) = capture_log();
  let mut methods = Services::new();
  const PREFIX: &str = "public\nnext\u{1b}";
  const LIMIT: usize = SessionConfig::MAX_INTERNAL_ERROR_MESSAGE;
  let handler = Handler::fallible(0, |_| async {
    let code = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
    let msg = format!("{PREFIX}{}private tail", "x".repeat(LIMIT));
    Err(StatusError::new(code, msg).without_detail().into())
  });
  methods
    .registry
    .register_server_method("test/status", MethodEntry::notify(handler))
    .unwrap();
  let (mut socket, id) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, notification_frame("test/status", &[0x80])).await;
  eventually(|| lines_naming(&log, "test/status") == 1, "the status to be logged").await;
  nothing_sent(&mut socket).await;
  let text = log.text();
  let padding = "x".repeat(LIMIT - PREFIX.len());
  let expected = format!(r"code=InvalidArgument msg=public\nnext\u{{1b}}{padding}…");
  assert!(text.contains(&expected), "{text}");
  assert_eq!(text.lines().count(), 1);
  assert!(!text.contains("private tail"));
  assert_every_line_names(&log, &id);
}

#[tokio::test]
async fn logs_a_failing_or_panicking_notification_handler_and_keeps_the_session() {
  let (log, _logging) = capture_log();
  let (methods, _, _) = notified();
  let (mut socket, session) = serving_notified(methods).await;
  let failing = ["test/broken", "test/declined", "test/panics"];
  for method in failing {
    send(&mut socket, notification_frame(method, &[0x80])).await;
  }
  eventually(
    || failing.iter().all(|method| lines_naming(&log, method) == 1),
    "every failure to be logged",
  )
  .await;
  assert!(log.text().contains("disk full"), "{}", log.text());
  assert!(log.text().contains("code=NotFound msg=no such room"), "{}", log.text());
  assert_every_line_names(&log, &session);
  pinged(&mut socket, 2).await;
  assert_eq!(failing.iter().map(|method| lines_naming(&log, method)).sum::<usize>(), 3);
}

#[tokio::test]
async fn refuses_the_items_of_a_stream_handler_run_for_a_notification_without_a_log_line() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, _) = serving_notified(methods).await;
  let mut both = notification_frame("test/streams", &[0x80]);
  both.extend(notification_frame("test/broken", &[0x80]));
  send(&mut socket, both).await;
  eventually(|| lines_naming(&log, "test/broken") == 1, "the later handler to be logged").await;
  assert_eq!(*record.lock().unwrap(), ["streams"]);
  assert_eq!(lines_naming(&log, "test/streams"), 0, "{}", log.text());
  pinged(&mut socket, 2).await;
}

#[tokio::test]
async fn runs_notification_handlers_one_at_a_time_in_delivery_order() {
  let (methods, record, gate) = notified();
  let mut socket = serving(methods).await;
  let mut both = notification_frame("test/slow", &[0x80]);
  both.extend(notification_frame("test/fast", &[0x80]));
  send(&mut socket, both).await;
  eventually(|| !record.lock().unwrap().is_empty(), "the slow handler to start").await;
  pinged(&mut socket, 2).await;
  assert_eq!(*record.lock().unwrap(), ["slow"]);
  gate.add_permits(1);
  eventually(|| record.lock().unwrap().len() == 3, "both handlers to finish").await;
  assert_eq!(*record.lock().unwrap(), ["slow", "a", "b"]);
}

#[tokio::test]
async fn drops_and_logs_once_a_notification_the_authorizer_denies() {
  let (log, _logging) = capture_log();
  let (methods, record, _) = notified();
  let (mut socket, session) = serving_as(methods, SessionConfig::default(), Arc::new(DenyAll)).await;
  send(&mut socket, notification_frame("chat/typing", GENERAL)).await;
  eventually(|| lines_naming(&log, "chat/typing") == 1, "the refusal to be logged").await;
  assert!(log.text().contains("not authorized"));
  assert!(log.text().contains("not allowed to call this method"), "{}", log.text());
  assert_every_line_names(&log, &session);
  send(&mut socket, call_frame(2, "chat/ping", &[0x80])).await;
  assert_refused(&next_answer(&mut socket).await, 2, 16);
  assert!(record.lock().unwrap().is_empty());
}

fn saving() -> Arc<Services> {
  let progress = MethodName::parse("ui/progress").unwrap();
  let save = Handler::with_context(0, move |context: HandlerContext, _| {
    let progress = progress.clone();
    async move {
      for percent in [50, 100] {
        assert!(context.notify(&progress, vec![Arg::Unsigned(percent)]).await.unwrap());
      }
      Ok(Arg::Null)
    }
  });
  let mut methods = declared();
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(save.clone()))
    .unwrap();
  methods
    .registry
    .register_server_method("doc/autosave", MethodEntry::notify(save))
    .unwrap();
  Arc::new(methods)
}

async fn saved(socket: &mut Socket, saving: Vec<u8>) -> (Vec<Vec<u8>>, Vec<Answer>) {
  send(socket, saving).await;
  let (mut notified, mut answers) = (Vec::new(), Vec::new());
  for _ in 0..3 {
    let answer = next_answer(socket).await;
    if answer.frame_type == 0x20 {
      assert_eq!(answer.stream, 0);
      assert_eq!(answer.header, BTreeMap::from([(2, Value::Text("ui/progress".to_owned()))]));
      notified.push(answer.data);
    } else {
      answers.push(answer);
    }
  }
  (notified, answers)
}

#[tokio::test]
async fn sends_a_handler_notifications_in_order_and_its_result() {
  let mut socket = serving(saving()).await;
  let (notified, answers) = saved(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  assert_eq!(notified, [vec![0x81, 0x18, 50], vec![0x81, 0x18, 100]]);
  assert!(matches!(answers.as_slice(), [answer] if (answer.stream, answer.frame_type) == (2, 0x13)));
}

#[tokio::test]
async fn sends_a_handler_notifications_in_json_when_the_session_negotiated_it() {
  let mut socket = serving_in_json(saving()).await;
  let (notified, answers) = saved(&mut socket, call_frame(2, "doc/save", b"[]")).await;
  assert_eq!(notified, [b"[50]".to_vec(), b"[100]".to_vec()]);
  assert!(matches!(answers.as_slice(), [answer] if answer.data == b"null"));
}

#[tokio::test]
async fn sends_the_notifications_of_a_notification_handler() {
  let mut socket = serving(saving()).await;
  send(&mut socket, notification_frame("doc/autosave", &[0x80])).await;
  for percent in [50, 100] {
    let answer = next_answer(&mut socket).await;
    assert_eq!(
      (answer.stream, answer.frame_type, answer.data),
      (0, 0x20, vec![0x81, 0x18, percent])
    );
  }
}

#[tokio::test]
async fn logs_and_drops_a_handler_notification_above_the_client_max_frame() {
  let (log, _logging) = capture_log();
  let progress = MethodName::parse("ui/progress").unwrap();
  let mut methods = declared();
  let handler = Handler::with_context(0, move |context: HandlerContext, _| {
    let progress = progress.clone();
    async move {
      assert!(context.notify(&progress, vec![Arg::Bytes(vec![0; 1 << 20])]).await.unwrap());
      Ok(Arg::Null)
    }
  });
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(handler))
    .unwrap();
  let (mut socket, session) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  eventually(|| lines_naming(&log, "ui/progress") == 1, "the drop to be logged").await;
  let text = log.text();
  assert!(text.contains("above its limit"), "{text}");
  assert!(text.contains(&format!("length={}", (1 << 20) + 21)), "{text}");
  assert!(text.contains(&format!("limit={}", 1 << 20)), "{text}");
  assert_every_line_names(&log, &session);
}

#[tokio::test]
async fn returns_false_to_a_notification_sent_after_the_session_ended() {
  let (go, waiting) = oneshot::channel::<()>();
  let (sent, delivered) = oneshot::channel();
  let detached = Arc::new(Mutex::new(Some((waiting, sent))));
  let progress = MethodName::parse("ui/progress").unwrap();
  let mut methods = declared();
  let handler = Handler::with_context(0, move |context: HandlerContext, _| {
    let (waiting, sent) = detached.lock().unwrap().take().unwrap();
    let progress = progress.clone();
    tokio::spawn(async move {
      waiting.await.unwrap();
      let _ = sent.send(context.notify(&progress, vec![Arg::Unsigned(100)]).await);
    });
    async { Ok(Arg::Null) }
  });
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(handler))
    .unwrap();
  let (address, ending) = listen_serving(
    Registry::new(),
    Arc::new(methods),
    SessionConfig::default(),
    Arc::new(Permissive),
    Arc::new(AllowAll),
  )
  .await;
  let mut socket = open(TcpStream::connect(address).await.unwrap()).await;
  established(&mut socket).await;
  send(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
  send(&mut socket, close_frame(0)).await;
  ending.await.unwrap();
  go.send(()).unwrap();
  assert!(!delivered.await.unwrap().unwrap());
}

fn hello_for_server_calls(max_calls: u64) -> Vec<u8> {
  hello_for_server_calls_in(b"cbor", max_calls)
}

fn hello_for_server_calls_in(codec: &[u8; 4], max_calls: u64) -> Vec<u8> {
  let mut header = hello_header(4, codec);
  header.extend([0x12, 0x81, 0x6c]);
  header.extend(b"server-calls");
  header.extend([0x15, 0xa1, 0x18, 0x30]);
  ciborium::into_writer(&max_calls, &mut header).unwrap();
  raw_frame(0x01, &header)
}

/// The client methods the tests call and notify: `ui/confirm` with no parameters, `ui/ask` with two,
/// and the notification `ui/progress` with one.
fn declared() -> Services {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method("ui/confirm", MethodEntry::call(()).returns::<bool>())
    .unwrap();
  methods
    .registry
    .register_client_method(
      "ui/ask",
      MethodEntry::call(())
        .param::<String>("prompt")
        .param::<u8>("tries")
        .returns::<bool>(),
    )
    .unwrap();
  methods
    .registry
    .register_client_method("ui/progress", MethodEntry::notify(()).param::<u64>("percent"))
    .unwrap();
  methods
}

fn ask() -> MethodName {
  MethodName::parse("ui/ask").unwrap()
}

async fn calling(registry: &Registry, hello: Vec<u8>) -> (Socket, SessionId) {
  calling_from(registry.clone(), Arc::new(declared()), hello).await
}

async fn calling_from(registry: Registry, methods: Arc<Services>, hello: Vec<u8>) -> (Socket, SessionId) {
  let (socket, welcome) = welcoming(registry, methods, SessionConfig::default(), hello).await;
  (socket, welcome_id(&welcome))
}

fn call_in_background(
  registry: &Registry,
  id: &SessionId,
  options: CallOptions,
) -> tokio::task::JoinHandle<Result<Arg, CallError<Arg>>> {
  let (registry, id) = (registry.clone(), id.clone());
  tokio::spawn(async move { registry.call(&id, &confirm(), Vec::new(), options).await })
}

async fn next_server_call<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, stream: u64) -> Answer {
  let call = next_answer(socket).await;
  assert_eq!((call.stream, call.frame_type), (stream, 0x10));
  assert_eq!(call.header[&2], Value::Text("ui/confirm".to_owned()));
  assert_eq!(call.header[&5], Value::from(0));
  assert_eq!(call.data, [0x80]);
  call
}

async fn nothing_sent<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) {
  send(socket, heartbeat_frame(0x04, &[9])).await;
  assert_eq!(next_answer(socket).await.frame_type, 0x05);
}

#[tokio::test]
async fn returns_the_client_answers_to_server_calls_on_odd_streams() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  assert_call_deadline(&next_server_call(&mut socket, 1).await, DEFAULT_CALL_DEADLINE);
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)));
  let options = CallOptions::default().without_deadline();
  let call = call_in_background(&registry, &id, options);
  assert_eq!(next_server_call(&mut socket, 3).await.header.get(&4), None);
  send(
    &mut socket,
    method_frame(3, 0x14, &[0xa3, 0x06, 0x0c, 0x07, 0x60, 0x18, 0x2d, 0xf5], &[]),
  )
  .await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!(
    (error.code(), error.nx(), error.detail()),
    (StatusCode::Unimplemented, true, None)
  );
}

#[tokio::test]
async fn hands_back_the_client_error_detail_and_an_unknown_code() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  let header = [0xa2, 0x06, 0x18, 0x63, 0x07, 0x62, b'n', b'o'];
  send(&mut socket, method_frame(1, 0x14, &header, &[0x63, b'w', b'h', b'y'])).await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!((error.code(), error.msg(), error.nx()), (StatusCode::Unknown, "no", false));
  assert_eq!(error.detail(), Some(&Arg::Text("why".to_owned())));
}

#[tokio::test]
async fn fails_with_internal_a_result_or_error_detail_that_does_not_decode() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  send(&mut socket, method_frame(1, 0x13, &[], &[0xff])).await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!(
    (error.code(), error.msg(), error.nx()),
    (StatusCode::Internal, "the client's RESULT does not decode", false)
  );
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 3).await;
  let header = [0xa2, 0x06, 0x0c, 0x07, 0x62, b'n', b'o'];
  send(&mut socket, method_frame(3, 0x14, &header, &[0xff])).await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!(
    (error.code(), error.msg(), error.nx(), error.detail()),
    (StatusCode::Internal, "the client's ERROR detail does not decode", false, None)
  );
}

#[tokio::test]
async fn fails_a_server_call_with_unavailable_when_the_client_goes_away() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  drop(socket);
  let error = tokio::time::timeout(Duration::from_millis(100), call)
    .await
    .expect("UNAVAILABLE without waiting for a deadline")
    .unwrap()
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::Unavailable, false));
}

#[tokio::test]
async fn refuses_a_server_call_beyond_the_client_max_calls_without_sending_it() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(1)).await;
  let first = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  let error = registry
    .call(&id, &confirm(), Vec::new(), CallOptions::default())
    .await
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::ResourceExhausted, true));
  nothing_sent(&mut socket).await;
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  assert_eq!(first.await.unwrap(), Ok(Arg::Bool(true)));
}

fn assert_call_deadline(call: &Answer, limit: Duration) {
  let Value::Integer(left) = call.header[&4] else {
    panic!("{:?}", call.header);
  };
  let left = Duration::from_millis(u64::try_from(left).unwrap());
  assert!(!left.is_zero() && left <= limit, "{left:?}");
}

#[tokio::test(start_paused = true)]
async fn a_call_without_a_deadline_ends_at_the_default_one() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let config = Config::new("/rt", &SessionConfig::default().validate().unwrap());
  let context = EndpointContext::new(registry, &declared(), &config);
  let call = tokio::spawn(async move {
    let start = tokio::time::Instant::now();
    let result = context.call(&id, &confirm(), Vec::new(), CallOptions::default()).await;
    (result, start.elapsed())
  });
  let sent = next_server_call(&mut socket, 1).await;
  let (result, elapsed) = call.await.unwrap();
  let error = result.unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, false));
  assert_eq!(DEFAULT_CALL_DEADLINE, Duration::from_secs(30));
  assert_eq!(elapsed, DEFAULT_CALL_DEADLINE);
  assert_call_deadline(&sent, DEFAULT_CALL_DEADLINE);
  loop {
    let frame = next_answer(&mut socket).await;
    if frame.frame_type != 0x04 {
      assert_eq!((frame.stream, frame.frame_type), (1, 0x15));
      break;
    }
  }
}

#[tokio::test(start_paused = true)]
async fn bounds_open_server_calls_after_repeated_deadlines() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.max_server_calls = 2;
  let (endpoint, _) = recording(&registry, declared(), config);
  let gate = Arc::new(Mutex::new(Gate::Open));
  let mut socket = gated_socket(endpoint, &gate).await;
  send(&mut socket, hello_for_server_calls(u64::MAX)).await;
  let id = welcome_id(&next_welcome(&mut socket).await);
  let options = CallOptions::default().with_deadline(Duration::from_millis(100));
  for stream in [1, 3] {
    let call = call_in_background(&registry, &id, options);
    next_server_call(&mut socket, stream).await;
    let error = call.await.unwrap().unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, false));
    let cancel = next_answer(&mut socket).await;
    assert_eq!((cancel.stream, cancel.frame_type), (stream, 0x15));
  }
  let error = registry.call(&id, &confirm(), Vec::new(), options).await.unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::ResourceExhausted, true));
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  nothing_sent(&mut socket).await;
  let call = call_in_background(&registry, &id, options);
  next_server_call(&mut socket, 5).await;
  send(&mut socket, method_frame(5, 0x13, &[], &[0xf5])).await;
  assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)));
}

#[tokio::test(start_paused = true)]
async fn a_call_with_an_explicit_none_accepts_an_answer_past_the_default_deadline() {
  let registry = Registry::new();
  let (endpoint, _) = recording(&registry, declared(), SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::Open));
  let mut socket = gated_socket(endpoint, &gate).await;
  send(&mut socket, hello_for_server_calls(4)).await;
  let id = welcome_id(&next_welcome(&mut socket).await);
  let call = call_in_background(&registry, &id, CallOptions::default().without_deadline());
  assert_eq!(next_server_call(&mut socket, 1).await.header.get(&4), None);
  tokio::time::sleep(DEFAULT_CALL_DEADLINE + Duration::from_secs(1)).await;
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)));
}

#[tokio::test]
async fn cancels_a_server_call_past_its_deadline() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(
    &registry,
    &id,
    CallOptions::default().with_deadline(Duration::from_millis(200)),
  );
  let sent = next_server_call(&mut socket, 1).await;
  assert_call_deadline(&sent, Duration::from_millis(200));
  let error = call.await.unwrap().unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, false));
  let cancel = next_answer(&mut socket).await;
  assert_eq!((cancel.stream, cancel.frame_type), (1, 0x15));
}

#[tokio::test]
async fn cancels_a_server_call_whose_future_is_dropped() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(1)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  call.abort();
  let cancel = next_answer(&mut socket).await;
  assert_eq!((cancel.stream, cancel.frame_type), (1, 0x15));
  send(&mut socket, method_frame(1, 0x14, &[0xa2, 0x06, 0x01, 0x07, 0x60], &[])).await;
  nothing_sent(&mut socket).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 3).await;
  call.abort();
  let cancel = next_answer(&mut socket).await;
  assert_eq!((cancel.stream, cancel.frame_type), (3, 0x15));
}

#[tokio::test]
async fn refuses_server_calls_locally_with_nx_when_nothing_can_be_sent() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_frame()).await;
  let error = registry
    .call(&id, &confirm(), Vec::new(), CallOptions::default())
    .await
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::FailedPrecondition, true));
  let handle = registry.get(&id).unwrap();
  let odd = handle
    .call(&ask(), vec![Arg::Simple(25), Arg::Unsigned(1)], CallOptions::default())
    .await
    .unwrap_err();
  assert_eq!((odd.code(), odd.nx()), (StatusCode::InvalidArgument, true));
  assert_eq!(
    odd.msg(),
    "arguments not sent: simple value 20 to 31 has another form or none"
  );
  nothing_sent(&mut socket).await;
  let unknown = SessionId::parse("AAAAAAAAAAAAAAAAAAAAAA").unwrap();
  let error = registry
    .call(&unknown, &confirm(), Vec::new(), CallOptions::default())
    .await
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
  send(&mut socket, close_frame(0)).await;
  eventually(|| registry.get(&id).is_none(), "the session to leave the registry").await;
  let error = handle.call(&confirm(), Vec::new(), CallOptions::default()).await.unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
}

#[tokio::test]
async fn lets_a_handler_call_back_the_client_that_called_it() {
  let mut methods = declared();
  let save = Handler::with_context(0, |context: HandlerContext, _| async move {
    context
      .call(&confirm(), Vec::new(), CallOptions::default())
      .await
      .map_err(HandlerError::unexpected)
  });
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(save))
    .unwrap();
  let (mut socket, _) = calling_from(Registry::new(), Arc::new(methods), hello_for_server_calls(4)).await;
  send(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  next_server_call(&mut socket, 1).await;
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type, answer.data), (2, 0x13, vec![0xf5]));
}

async fn refused_locally(registry: &Registry, id: &SessionId, method: &MethodName, arguments: Vec<Arg>) -> CallError<Arg> {
  tokio::time::timeout(EXPECT_WITHIN, registry.call(id, method, arguments, CallOptions::default()))
    .await
    .expect("a local refusal, with no answer to wait for")
    .unwrap_err()
}

#[tokio::test]
async fn refuses_a_server_call_to_an_undeclared_client_method_without_sending_it() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let missing = MethodName::parse("ui/missing").unwrap();
  for arguments in [Vec::new(), vec![Arg::Simple(25)]] {
    let error = refused_locally(&registry, &id, &missing, arguments).await;
    assert_eq!((error.code(), error.nx()), (StatusCode::Unimplemented, true));
  }
  nothing_sent(&mut socket).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  send(&mut socket, method_frame(1, 0x13, &[], &[0xf5])).await;
  assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)));
}

#[tokio::test]
async fn refuses_a_server_call_to_a_client_notify_method_with_invalid_argument_without_sending_it() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let progress = MethodName::parse("ui/progress").unwrap();
  for arguments in [vec![Arg::Unsigned(1)], Vec::new()] {
    let error = refused_locally(&registry, &id, &progress, arguments).await;
    assert_eq!(
      (error.code(), error.nx(), error.msg()),
      (StatusCode::InvalidArgument, true, "the client method takes NOTIFY, not CALL")
    );
  }
  nothing_sent(&mut socket).await;
}

#[tokio::test]
async fn refuses_a_server_call_to_a_streaming_client_method_without_sending_it() {
  let mut methods = declared();
  for (name, shape) in [
    ("ui/feed", Shape::ServerStream),
    ("ui/upload", Shape::ClientStream),
    ("ui/chat", Shape::Bidirectional),
  ] {
    methods
      .registry
      .register_client_method(name, MethodEntry::call(()).with_shape(shape))
      .unwrap();
  }
  let registry = Registry::new();
  let (mut socket, id) = calling_from(registry.clone(), Arc::new(methods), hello_for_server_calls(4)).await;
  for (name, shape) in [
    ("ui/feed", "server_stream"),
    ("ui/upload", "client_stream"),
    ("ui/chat", "bidi"),
  ] {
    let method = MethodName::parse(name).unwrap();
    let error = refused_locally(&registry, &id, &method, Vec::new()).await;
    assert_eq!(
      (error.code(), error.nx(), error.msg()),
      (
        StatusCode::Unimplemented,
        true,
        format!("the client method is a {shape} call; server calls are unary only").as_str()
      ),
      "{name}"
    );
  }
  nothing_sent(&mut socket).await;
}

fn hello_with_a_nested_unknown_key(depth: usize) -> Vec<u8> {
  let mut header = hello_header(3, b"cbor");
  header.extend([0x19, 0x13, 0x88]);
  header.extend(std::iter::repeat_n(0x81, depth - 2));
  header.push(0x80);
  raw_frame(0x01, &header)
}

#[tokio::test]
async fn takes_a_hello_header_as_deep_as_the_configured_max_depth() {
  let (mut socket, _ending) = connect_with(deeper()).await;
  send(&mut socket, hello_with_a_nested_unknown_key(18)).await;
  welcome_id(&next_welcome(&mut socket).await);
  let (mut socket, ending) = connect_with(SessionConfig::default()).await;
  send(&mut socket, hello_with_a_nested_unknown_key(18)).await;
  closed_by_server(&mut socket, ending, CloseCode::ProtocolError).await;
}

#[tokio::test]
async fn hands_back_client_answers_as_deep_as_the_configured_max_depth() {
  for (config, raised) in [(deeper(), true), (SessionConfig::default(), false)] {
    let registry = Registry::new();
    let hello = hello_for_server_calls(4);
    let (mut socket, welcome) = welcoming(registry.clone(), Arc::new(declared()), config, hello).await;
    let id = welcome_id(&welcome);
    let call = call_in_background(&registry, &id, CallOptions::default());
    next_server_call(&mut socket, 1).await;
    send(&mut socket, method_frame(1, 0x13, &[], &nested_arrays(18))).await;
    let result = call.await.unwrap();
    let call = call_in_background(&registry, &id, CallOptions::default());
    next_server_call(&mut socket, 3).await;
    let header = [0xa2, 0x06, 0x0c, 0x07, 0x62, b'n', b'o'];
    send(&mut socket, method_frame(3, 0x14, &header, &nested_arrays(18))).await;
    let error = call.await.unwrap().unwrap_err();
    if raised {
      assert_eq!(result, Ok(nested(18)));
      assert_eq!((error.code(), error.detail()), (StatusCode::Unimplemented, Some(&nested(18))));
    } else {
      let failed = result.unwrap_err();
      assert_eq!(
        (failed.code(), failed.msg(), failed.nx()),
        (StatusCode::Internal, "the client's RESULT does not decode", false)
      );
      assert_eq!(
        (error.code(), error.msg(), error.detail()),
        (StatusCode::Internal, "the client's ERROR detail does not decode", None)
      );
    }
  }
}

#[tokio::test]
async fn refuses_a_server_call_with_another_argument_count_than_declared_without_sending_it() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  for (method, arguments) in [(confirm(), vec![Arg::Null]), (ask(), vec![Arg::Text("save?".to_owned())])] {
    let given = arguments.len();
    let error = refused_locally(&registry, &id, &method, arguments).await;
    assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true), "{method}");
    let declared = if method == confirm() { 0 } else { 2 };
    assert_eq!(error.msg(), format!("expected {declared} arguments, got {given}"), "{method}");
  }
  nothing_sent(&mut socket).await;
}

#[tokio::test]
async fn drops_handler_notifications_the_client_does_not_declare_and_goes_on() {
  let (log, _logging) = capture_log();
  let handler = Handler::with_context(0, |context: HandlerContext, _| async move {
    let missing = MethodName::parse("ui/missing").unwrap();
    let progress = MethodName::parse("ui/progress").unwrap();
    let mut queued = Vec::new();
    let confirm = confirm();
    for (method, arguments) in [
      (&missing, vec![Arg::Unsigned(1)]),
      (&confirm, Vec::new()),
      (&progress, Vec::new()),
      (&progress, vec![Arg::Unsigned(100)]),
    ] {
      queued.push(Arg::Bool(context.notify(method, arguments).await.unwrap()));
    }
    Ok(Arg::Array(queued))
  });
  let mut methods = declared();
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(handler))
    .unwrap();
  let (mut socket, session) = serving_notified(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  let mut sent = [next_answer(&mut socket).await, next_answer(&mut socket).await];
  sent.sort_by_key(|answer| answer.stream);
  let [notified, answer] = sent;
  assert_eq!((notified.stream, notified.frame_type), (0, 0x20));
  assert_eq!(notified.header[&2], Value::Text("ui/progress".to_owned()));
  assert_eq!(notified.data, [0x81, 0x18, 100]);
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert_eq!(answer.data, [0x84, 0xf4, 0xf4, 0xf4, 0xf5]);
  nothing_sent(&mut socket).await;
  let text = log.text();
  assert_eq!(lines_naming(&log, "ui/missing"), 1, "{text}");
  assert!(text.contains("takes CALL, not NOTIFY"), "{text}");
  assert!(text.contains("expected 1 arguments, got 0"), "{text}");
  assert_eq!(lines_naming(&log, "notification to the client refused"), 3, "{text}");
  assert_every_line_names(&log, &session);
}

#[test]
fn passes_a_checked_notification_on_and_checks_a_raw_one() {
  let methods = declared();
  let calls = bare_calls(&methods);
  let undecodable = || Command::Notify {
    method: "ui/progress".to_owned(),
    data: Bytes::from_static(&[0xff]),
  };
  let checked = Queued::CheckedNotify {
    method: "ui/progress".to_owned(),
    data: Bytes::from_static(&[0xff]),
  };
  assert_eq!(calls.admitted(checked), Some(undecodable()));
  assert_eq!(calls.admitted(Queued::Raw(undecodable())), None);
  let close = Command::Close {
    code: CloseCode::Normal,
    msg: None,
  };
  assert_eq!(calls.admitted(Queued::Raw(close.clone())), Some(close));
}

#[tokio::test]
async fn drops_and_logs_a_notify_command_the_client_does_not_declare() {
  let (log, _logging) = capture_log();
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_frame()).await;
  eventually(|| registry.get(&id).is_some(), "the session to be registered").await;
  let handle = registry.get(&id).unwrap();
  for (method, data) in [
    ("ui/missing", &[0x81, 0x01][..]),
    ("ui/confirm", &[0x80][..]),
    ("ui/progress", &[0x80][..]),
    ("ui/progress", &[0xff][..]),
    ("ui/progress", &[0x07][..]),
    ("ui/progress", &[0x81, 0x18, 70][..]),
  ] {
    let notify = Command::Notify {
      method: method.to_owned(),
      data: Bytes::copy_from_slice(data),
    };
    handle.send(notify).await.unwrap();
  }
  let notified = next_answer(&mut socket).await;
  assert_eq!((notified.stream, notified.frame_type), (0, 0x20));
  assert_eq!(notified.header[&2], Value::Text("ui/progress".to_owned()));
  assert_eq!(notified.data, [0x81, 0x18, 70]);
  nothing_sent(&mut socket).await;
  let text = log.text();
  assert_eq!(lines_naming(&log, "ui/missing"), 1, "{text}");
  assert_eq!(lines_naming(&log, "ui/confirm"), 1, "{text}");
  assert_eq!(lines_naming(&log, "notification to the client dropped"), 5, "{text}");
  for reason in [
    "takes CALL, not NOTIFY",
    "expected 1 arguments, got 0",
    "arguments do not decode",
    "arguments are not an array",
  ] {
    assert!(text.contains(reason), "{reason}: {text}");
  }
  assert_every_line_names(&log, &id);
}

#[tokio::test]
async fn passes_a_notify_command_of_many_small_values_that_the_local_budget_would_refuse() {
  let count = 262_145_usize;
  let mut data = vec![0x81, 0x9a];
  data.extend(u32::try_from(count).unwrap().to_be_bytes());
  data.extend(std::iter::repeat_n(0x01, count));
  let price = 3 * 32 + count * 32;
  assert!(price > DataLimits::default().max_decoded, "{price}");
  assert!(data.len() < 1 << 19, "{}", data.len());
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_frame()).await;
  eventually(|| registry.get(&id).is_some(), "the session to be registered").await;
  let handle = registry.get(&id).unwrap();
  let notify = Command::Notify {
    method: "ui/progress".to_owned(),
    data: Bytes::from(data.clone()),
  };
  handle.send(notify).await.unwrap();
  let notified = next_answer(&mut socket).await;
  assert_eq!((notified.stream, notified.frame_type), (0, 0x20));
  assert_eq!(notified.header[&2], Value::Text("ui/progress".to_owned()));
  assert_eq!(notified.data, data);
}

#[tokio::test(start_paused = true)]
async fn delivers_an_answer_that_arrives_with_the_end_of_the_session() {
  for (codec, name, result) in [(Codec::Cbor, b"cbor", &[0xf5][..]), (Codec::Json, b"json", &b"true"[..])] {
    let registry = Registry::new();
    let mut config = SessionConfig::default();
    config.codecs = vec![codec];
    let (endpoint, _) = recording(&registry, declared(), config);
    let gate = Arc::new(Mutex::new(Gate::Open));
    let mut socket = gated_socket(endpoint, &gate).await;
    send(&mut socket, hello_for_server_calls_in(name, 4)).await;
    let id = welcome_id(&next_welcome(&mut socket).await);
    let call = call_in_background(&registry, &id, CallOptions::default());
    let sent = next_answer(&mut socket).await;
    assert_eq!((sent.stream, sent.frame_type), (1, 0x10));
    send(&mut socket, [method_frame(1, 0x13, &[], result), close_frame(0)].concat()).await;
    assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)), "{codec:?}");
  }
}

#[tokio::test]
async fn reports_a_client_error_with_code_zero_as_unknown() {
  let registry = Registry::new();
  let (mut socket, id) = calling(&registry, hello_for_server_calls(4)).await;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  send(&mut socket, method_frame(1, 0x14, &[0xa2, 0x06, 0x00, 0x07, 0x60], &[])).await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!(error.code(), StatusCode::Unknown);
  assert_eq!(error.to_string(), "Unknown: ");
}

fn established_for_calls() -> Session {
  let now = std::time::Instant::now();
  let mut session = Session::server(&SessionConfig::default().validate().unwrap(), now);
  session.handle_input(Input::Message(Bytes::from(hello_for_server_calls(4))), now);
  session.handle_input(
    Input::Authenticated {
      session: SessionId::parse("AAAAAAAAAAAAAAAAAAAAAA").unwrap(),
      user: None,
    },
    now,
  );
  while session.poll_output().is_some() {}
  session
}

fn queued_call(
  token: u64,
  deadline: Option<tokio::time::Instant>,
) -> (Calling, oneshot::Receiver<Result<Arg, CallError<Arg>>>) {
  let (reply, answer) = oneshot::channel();
  let calling = Calling {
    token,
    method: confirm(),
    arguments: Vec::new(),
    typing: None,
    deadline,
    claim: Claim::default(),
    reply,
  };
  (calling, answer)
}

#[test]
fn never_sends_a_call_whose_caller_has_already_gone() {
  let mut session = established_for_calls();
  let (calling, _answer) = queued_call(0, None);
  assert!(calling.claim.abandon());
  let mut outgoing = Outgoing::default();
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert_eq!(session.poll_output(), None);
  assert_eq!(session.open_calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn sends_the_time_left_and_refuses_a_call_with_under_a_millisecond_left() {
  let mut session = established_for_calls();
  let mut outgoing = Outgoing::default();
  let now = tokio::time::Instant::now();
  for (token, left) in [(0, 100), (1, 1)] {
    let (calling, _answer) = queued_call(token, Some(now + Duration::from_millis(left)));
    outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
    let Some(pavia_proto::session::Output::Transmit(message)) = session.poll_output() else {
      panic!("no CALL with {left} ms left");
    };
    assert_eq!(answer_in(&message).header[&4], Value::from(left));
  }
  let (calling, answer) = queued_call(2, Some(now + Duration::from_micros(999)));
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert_eq!(session.poll_output(), None);
  let error = answer.await.unwrap().unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
}

#[tokio::test]
async fn forgets_a_server_call_once_it_is_answered_or_abandoned() {
  let mut session = established_for_calls();
  let mut outgoing = Outgoing::default();
  let (calling, answer) = queued_call(7, None);
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert_eq!(outgoing.sizes(), (1, 1));
  let result = pavia_proto::frame::CallResult {
    meta: None,
    data: Bytes::from_static(&[0xf5]),
  };
  outgoing.answered(
    1,
    pavia_proto::session::Answer::Result(result),
    Codec::Cbor,
    &DataLimits::default(),
  );
  assert_eq!(outgoing.sizes(), (0, 0));
  assert_eq!(answer.await.unwrap(), Ok(Arg::Bool(true)));
  let (calling, _answer) = queued_call(8, None);
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert_eq!(outgoing.abandon(8), Some(3));
  assert_eq!(outgoing.sizes(), (0, 0));
  assert_eq!(outgoing.abandon(8), None);
}

type WritePredicate = dyn Fn(&[u8]) -> bool + Send;

#[derive(Default)]
enum Gate {
  #[default]
  Open,
  StallWhen(Box<WritePredicate>),
  Stalled(Option<Waker>),
  Broken,
}

impl Gate {
  fn arm(gate: &Mutex<Self>) -> Arc<Notify> {
    Self::arm_when(gate, |_| true)
  }

  fn arm_when(gate: &Mutex<Self>, predicate: impl Fn(&[u8]) -> bool + Send + 'static) -> Arc<Notify> {
    let stalled = Arc::new(Notify::new());
    let signal = Arc::clone(&stalled);
    *gate.lock().unwrap() = Gate::StallWhen(Box::new(move |bytes| {
      let stall = predicate(bytes);
      if stall {
        signal.notify_one();
      }
      stall
    }));
    stalled
  }

  fn release(gate: &Mutex<Self>) {
    let Gate::Stalled(Some(waker)) = std::mem::take(&mut *gate.lock().unwrap()) else {
      panic!("expected a stalled write");
    };
    waker.wake();
  }
}

struct GatedWrites {
  inner: DuplexStream,
  gate: Arc<Mutex<Gate>>,
}

impl AsyncRead for GatedWrites {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_read(cx, buf)
  }
}

impl AsyncWrite for GatedWrites {
  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    {
      let mut gate = self.gate.lock().unwrap();
      match &*gate {
        Gate::Open => {}
        Gate::StallWhen(stall) if !stall(buf) => {}
        Gate::StallWhen(_) | Gate::Stalled(_) => {
          *gate = Gate::Stalled(Some(cx.waker().clone()));
          return Poll::Pending;
        }
        Gate::Broken => return Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe))),
      }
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

async fn gated_socket<H, F>(endpoint: Endpoint<H>, gate: &Arc<Mutex<Gate>>) -> WebSocketStream<DuplexStream>
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let (client, server) = tokio::io::duplex(4096);
  let server = GatedWrites {
    inner: server,
    gate: Arc::clone(gate),
  };
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  open(client).await
}

struct LiveHandler(Arc<AtomicUsize>);

impl LiveHandler {
  fn start(count: &Arc<AtomicUsize>) -> Self {
    count.fetch_add(1, Ordering::SeqCst);
    Self(Arc::clone(count))
  }
}

impl Drop for LiveHandler {
  fn drop(&mut self) {
    self.0.fetch_sub(1, Ordering::SeqCst);
  }
}

fn pending_methods(live: &Arc<AtomicUsize>) -> Services {
  let (feed, upload, echo, notice) = (Arc::clone(live), Arc::clone(live), Arc::clone(live), Arc::clone(live));
  let mut methods = declared();
  let feed = Handler::server_stream(0, move |_, _, _| {
    let guard = LiveHandler::start(&feed);
    async move {
      let _guard = guard;
      std::future::pending().await
    }
  });
  let upload = Handler::client_stream(0, move |_, mut accepts, _| {
    let guard = LiveHandler::start(&upload);
    async move {
      let _guard = guard;
      Ok(accepts.next().await?.unwrap_or(Arg::Null))
    }
  });
  let echo = Handler::bidi(0, move |_, _, mut accepts, _| {
    let guard = LiveHandler::start(&echo);
    async move {
      let _guard = guard;
      accepts.next().await?;
      Ok(())
    }
  });
  let notice = Handler::new(0, move |_| {
    let guard = LiveHandler::start(&notice);
    async move {
      let _guard = guard;
      std::future::pending::<Arg>().await
    }
  });
  for (name, entry) in [
    ("test/feed", MethodEntry::call(feed).with_shape(Shape::ServerStream)),
    ("test/upload", MethodEntry::call(upload).with_shape(Shape::ClientStream)),
    ("test/echo", MethodEntry::call(echo).with_shape(Shape::Bidirectional)),
    ("test/notice", MethodEntry::notify(notice)),
  ] {
    methods.registry.register_server_method(name, entry).unwrap();
  }
  methods
}

async fn check_calls_at_close(config: SessionConfig, code: CloseCode, count: u8) {
  let registry = Registry::new();
  let live = Arc::new(AtomicUsize::new(0));
  let (endpoint, mut endings) = recording(&registry, pending_methods(&live), config);
  let close = close_frame(u8::try_from(u64::from(code)).unwrap());
  let gate = Arc::new(Mutex::new(Gate::StallWhen(Box::new(move |bytes| {
    bytes.windows(close.len()).any(|w| w == close)
  }))));
  let mut socket = gated_socket(endpoint, &gate).await;
  let mut hello = hello_header(4, b"cbor");
  hello.extend(b"\x12\x82\x67streams\x6cserver-calls");
  hello.extend([0x15, 0xa1, 0x18, 0x30, 4]);
  send(&mut socket, raw_frame(0x01, &hello)).await;
  let id = welcome_id(&next_welcome(&mut socket).await);
  for i in 0..count {
    let (method, shape) = [("test/feed", 1), ("test/upload", 2), ("test/echo", 3)][usize::from(i % 3)];
    send(&mut socket, call_frame_shaped(2 * (i + 1), method, shape, &[0x80])).await;
  }
  send(&mut socket, notification_frame("test/notice", &[0x80])).await;
  eventually(
    || live.load(Ordering::SeqCst) == usize::from(count) + 1,
    "every handler starts",
  )
  .await;
  let first = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  let second = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 3).await;
  if code == CloseCode::Normal {
    registry
      .get(&id)
      .unwrap()
      .send(Command::Close { code, msg: None })
      .await
      .unwrap();
  }
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the CLOSE write stalls",
  )
  .await;
  eventually(
    || live.load(Ordering::SeqCst) == 0,
    "the handler futures drop while CLOSE is stalled",
  )
  .await;
  for call in [first, second] {
    let error = tokio::time::timeout(EXPECT_WITHIN, call).await.unwrap().unwrap().unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::Unavailable, false));
  }
  assert!(matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))));
  assert_eq!(endings.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test(start_paused = true)]
async fn cancels_calls_before_writing_the_close() {
  check_calls_at_close(SessionConfig::default(), CloseCode::Normal, 3).await;
}

#[tokio::test(start_paused = true)]
async fn cancels_calls_before_writing_the_idle_close() {
  check_calls_at_close(short_idle(), CloseCode::IdleTimeout, 50).await;
}

async fn stall_normal_close(registry: &Registry, id: &SessionId, gate: &Mutex<Gate>) {
  *gate.lock().unwrap() = Gate::Stalled(None);
  registry
    .get(id)
    .unwrap()
    .send(Command::Close {
      code: CloseCode::Normal,
      msg: None,
    })
    .await
    .unwrap();
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the CLOSE write stalls",
  )
  .await;
}

const WRITE_GRACE: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(1);

fn progress_command() -> Command {
  Command::Notify {
    method: "ui/progress".to_owned(),
    data: Bytes::from_static(&[0x81, 0x01]),
  }
}

async fn stall_progress(handle: &Handle, gate: &Mutex<Gate>) {
  let stalled = Gate::arm(gate);
  handle.send(progress_command()).now_or_never().unwrap().unwrap();
  timeout(EXPECT_WITHIN, stalled.notified())
    .await
    .expect("the NOTIFY write stalls");
}

async fn check_stalled_ending(endings: &mut mpsc::UnboundedReceiver<Ending>, code: CloseCode) {
  assert!(timeout(CLOSE_FLUSH - TICK, endings.recv()).await.is_err());
  let ending = timeout(EXPECT_WITHIN, endings.recv()).await.unwrap();
  assert!(
    matches!(ending, Some(Ending::Closed { code: actual, by: Side::Server, .. }) if actual == code),
    "{ending:?}"
  );
}

#[tokio::test(start_paused = true)]
async fn closes_a_stalled_welcome_at_the_handshake_deadline() {
  for reopen in [false, true] {
    let registry = Registry::new();
    let mut config = short_timeout();
    config.slow_consumer_grace = WRITE_GRACE;
    let handshake = config.handshake_timeout;
    let (endpoint, mut endings) = recording(&registry, Services::new(), config);
    let gate = Arc::default();
    let started = tokio::time::Instant::now();
    let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
    let stalled = Gate::arm(&gate);
    timeout(EXPECT_WITHIN, send(&mut socket, hello_frame())).await.unwrap();
    timeout(EXPECT_WITHIN, stalled.notified()).await.unwrap();
    assert!(registry.is_empty());
    tokio::time::advance(handshake).await;
    if reopen {
      tokio::time::advance(CLOSE_FLUSH / 2).await;
      assert!(registry.is_empty());
      Gate::release(&gate);
      next_welcome(&mut socket).await;
      let (frames, code, _) = timeout(EXPECT_WITHIN, closed(&mut socket)).await.unwrap();
      assert_eq!(frames, [close_frame(12)]);
      assert_eq!(code, WsCloseCode::from(4012));
      let ending = timeout(EXPECT_WITHIN, endings.recv()).await.unwrap();
      assert!(matches!(
        ending,
        Some(Ending::Closed {
          code: CloseCode::HandshakeTimeout,
          by: Side::Server,
          ..
        })
      ));
    } else {
      check_stalled_ending(&mut endings, CloseCode::HandshakeTimeout).await;
      assert_eq!(started.elapsed(), handshake + CLOSE_FLUSH);
    }
    assert!(registry.is_empty());
  }
}

fn slow_writer_config() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.slow_consumer_grace = WRITE_GRACE;
  config.heartbeat = WRITE_GRACE * 2;
  config.idle_timeout = WRITE_GRACE * 3;
  config
}

async fn stall_pong(socket: &mut WebSocketStream<DuplexStream>, gate: &Mutex<Gate>) {
  let stalled = Gate::arm_when(gate, |bytes| bytes.first() == Some(&0x8a));
  timeout(EXPECT_WITHIN, socket.send(Message::Ping(Bytes::new())))
    .await
    .unwrap()
    .unwrap();
  timeout(EXPECT_WITHIN, stalled.notified())
    .await
    .expect("the PONG write stalls");
}

#[tokio::test(start_paused = true)]
async fn closes_a_session_whose_owed_pong_stalls_past_the_grace() {
  let (endpoint, mut endings) = recording(&Registry::new(), declared(), slow_writer_config());
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  stall_pong(&mut socket, &gate).await;
  let started = tokio::time::Instant::now();
  assert!(timeout(WRITE_GRACE, endings.recv()).await.is_err());
  check_stalled_ending(&mut endings, CloseCode::SlowConsumer).await;
  assert_eq!(started.elapsed(), WRITE_GRACE + CLOSE_FLUSH);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_session_whose_owed_pong_is_written_within_the_grace() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, declared(), slow_writer_config());
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  let id = timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  stall_pong(&mut socket, &gate).await;
  assert!(timeout(WRITE_GRACE - TICK, endings.recv()).await.is_err());
  Gate::release(&gate);
  assert_eq!(next_message(&mut socket, "the owed PONG").await, Message::Pong(Bytes::new()));
  registry
    .get(&id)
    .unwrap()
    .send(progress_command())
    .now_or_never()
    .unwrap()
    .unwrap();
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x20);
  assert!(endings.recv().now_or_never().is_none());
}

#[tokio::test(start_paused = true)]
async fn closes_a_stalled_pong_before_welcome_at_the_handshake_deadline() {
  let registry = Registry::new();
  let mut config = short_timeout();
  config.slow_consumer_grace = WRITE_GRACE;
  let handshake = config.handshake_timeout;
  let (endpoint, mut endings) = recording(&registry, declared(), config);
  let gate = Arc::default();
  let started = tokio::time::Instant::now();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  stall_pong(&mut socket, &gate).await;
  timeout(EXPECT_WITHIN, send(&mut socket, hello_frame())).await.unwrap();
  assert!(timeout(handshake, endings.recv()).await.is_err());
  assert!(registry.is_empty());
  check_stalled_ending(&mut endings, CloseCode::HandshakeTimeout).await;
  assert_eq!(started.elapsed(), handshake + CLOSE_FLUSH);
  assert!(registry.is_empty());
}

async fn through_pings_at_next_tick(socket: &mut WebSocketStream<DuplexStream>, what: &str) -> Message {
  const FLOOD: usize = 400;
  let pings = masked_frame(0x89, &[]).repeat(FLOOD);
  timeout(EXPECT_WITHIN, socket.get_mut().write_all(&pings))
    .await
    .unwrap()
    .unwrap();
  tokio::time::advance(TICK).await;

  for pongs in 0..=FLOOD {
    match next_message(socket, what).await {
      Message::Pong(data) if data.is_empty() => continue,
      message => {
        assert!(pongs < FLOOD / 2, "{pongs} PONGs before {what}");
        return message;
      }
    }
  }
  panic!("expected {what} after {FLOOD} PONGs");
}

#[tokio::test(start_paused = true)]
async fn closes_at_the_handshake_deadline_while_the_client_reads_every_pong() {
  let config = short_timeout();
  let handshake = config.handshake_timeout;
  let (endpoint, mut endings) = recording(&Registry::new(), declared(), config);
  let started = tokio::time::Instant::now();
  let (client, server) = tokio::io::duplex(4096);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = timeout(EXPECT_WITHIN, open(client)).await.unwrap();
  while started.elapsed() < handshake - TICK {
    timeout(EXPECT_WITHIN, socket.send(Message::Ping(Bytes::new())))
      .await
      .unwrap()
      .unwrap();
    assert_eq!(next_message(&mut socket, "the PONG").await, Message::Pong(Bytes::new()));
    tokio::time::advance(TICK).await;
  }
  let close = through_pings_at_next_tick(&mut socket, "the handshake close").await;
  assert_eq!(close, Message::binary(close_frame(12)));
  let ending = timeout(EXPECT_WITHIN, endings.recv()).await.unwrap().unwrap();
  assert_eq!(started.elapsed(), handshake);
  assert_eq!(
    ending,
    Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      msg: None,
      by: Side::Server
    }
  );
}

#[tokio::test(start_paused = true)]
async fn sends_the_heartbeat_through_a_ping_flood() {
  let config = short_idle();
  let heartbeat = config.heartbeat;
  let (endpoint, _endings) = recording(&Registry::new(), declared(), config);
  let (mut socket, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  tokio::time::advance(heartbeat - TICK).await;
  let ping = through_pings_at_next_tick(&mut socket, "the heartbeat").await;
  assert_eq!(ping, Message::binary(heartbeat_frame(0x04, &[])));
}

#[tokio::test(start_paused = true)]
async fn closes_a_session_whose_write_stalls_past_the_grace() {
  let metrics = tokio::runtime::Handle::current().metrics();
  let baseline = metrics.num_alive_tasks();
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.slow_consumer_grace = WRITE_GRACE;
  let (endpoint, mut endings) = recording(&registry, declared(), config);
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  let id = timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  let handle = registry.get(&id).unwrap();
  let started = tokio::time::Instant::now();
  stall_progress(&handle, &gate).await;
  tokio::time::advance(WRITE_GRACE - TICK).await;
  for _ in 0..QUEUE {
    handle.send(progress_command()).now_or_never().unwrap().unwrap();
  }
  assert!(
    timeout(EXPECT_WITHIN, handle.send(progress_command()))
      .await
      .unwrap()
      .is_err()
  );
  assert_eq!(started.elapsed(), WRITE_GRACE);
  check_stalled_ending(&mut endings, CloseCode::SlowConsumer).await;
  assert_eq!(started.elapsed(), WRITE_GRACE + CLOSE_FLUSH);
  eventually(|| metrics.num_alive_tasks() == baseline, "the session and linger exit").await;
}

#[tokio::test(start_paused = true)]
async fn gives_each_write_its_own_grace() {
  let registry = Registry::new();
  let config = slow_writer_config();
  let (endpoint, mut endings) = recording(&registry, declared(), config);
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  let id = timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  let handle = registry.get(&id).unwrap();
  for _ in 0..2 {
    stall_progress(&handle, &gate).await;
    assert!(timeout(WRITE_GRACE * 3 / 5, endings.recv()).await.is_err());
    Gate::release(&gate);
    assert_eq!(next_answer(&mut socket).await.frame_type, 0x20);
  }
  handle.send(progress_command()).now_or_never().unwrap().unwrap();
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x20);
}

#[tokio::test(start_paused = true)]
async fn releases_waiting_sends_when_a_stalled_session_closes() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.slow_consumer_grace = WRITE_GRACE;
  let (endpoint, _endings) = recording(&registry, declared(), config);
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  let id = timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  let handle = registry.get(&id).unwrap();
  stall_progress(&handle, &gate).await;
  for _ in 0..QUEUE {
    handle.send(progress_command()).now_or_never().unwrap().unwrap();
  }
  let started = tokio::time::Instant::now();
  let mut waiting = Box::pin(handle.send(progress_command()));
  assert!(timeout(WRITE_GRACE - TICK, &mut waiting).await.is_err());
  assert!(timeout(EXPECT_WITHIN, waiting).await.unwrap().is_err());
  assert_eq!(started.elapsed(), WRITE_GRACE);
}

#[tokio::test(start_paused = true)]
async fn ends_a_silent_peer_that_stopped_reading_within_idle_and_grace() {
  let registry = Registry::new();
  let mut config = short_idle();
  config.slow_consumer_grace = WRITE_GRACE;
  let bound = config.idle_timeout + config.slow_consumer_grace + CLOSE_FLUSH;
  let (endpoint, mut endings) = recording(&registry, declared(), config);
  let gate = Arc::default();
  let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint, &gate)).await.unwrap();
  timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
  *gate.lock().unwrap() = Gate::Stalled(None);
  let ending = timeout(bound, endings.recv()).await.unwrap();
  assert!(matches!(
    ending,
    Some(Ending::Closed {
      code: CloseCode::SlowConsumer,
      by: Side::Server,
      ..
    })
  ));
}

#[tokio::test(start_paused = true)]
async fn ends_within_the_close_bound_when_the_peer_never_reads_the_close() {
  let metrics = tokio::runtime::Handle::current().metrics();
  let baseline = metrics.num_alive_tasks();
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::Open));
  let mut socket = gated_socket(endpoint, &gate).await;
  let id = established(&mut socket).await;
  stall_normal_close(&registry, &id, &gate).await;
  let ending = tokio::time::timeout(Duration::from_secs(3), endings.recv())
    .await
    .expect("the closing writes are bounded");
  assert!(matches!(
    ending,
    Some(Ending::Closed {
      code: CloseCode::Normal,
      by: Side::Server,
      ..
    })
  ));
  eventually(|| metrics.num_alive_tasks() == baseline, "all session tasks exit").await;
}

#[tokio::test(start_paused = true)]
async fn shares_the_close_bound_with_the_websocket_close() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::Open));
  let mut socket = gated_socket(endpoint, &gate).await;
  let id = established(&mut socket).await;
  stall_normal_close(&registry, &id, &gate).await;
  tokio::time::sleep(Duration::from_millis(600)).await;
  let stall_handshake = Gate::StallWhen(Box::new(|bytes| has_ws_close(bytes, 4000)));
  let Gate::Stalled(Some(waker)) = std::mem::replace(&mut *gate.lock().unwrap(), stall_handshake) else {
    panic!("the CLOSE write was released early");
  };
  waker.wake();
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the WebSocket close stalls",
  )
  .await;
  let ending = tokio::time::timeout(Duration::from_millis(450), endings.recv())
    .await
    .expect("the handshake gets the remaining time");
  assert!(matches!(
    ending,
    Some(Ending::Closed {
      code: CloseCode::Normal,
      ..
    })
  ));
}

async fn only_first_closing_write_is_sent(message: Vec<u8>, first_frame: Vec<u8>) {
  for late_by in [Duration::ZERO, Duration::from_millis(1)] {
    let (endpoint, mut endings) = recording(&Registry::new(), Services::new(), SessionConfig::default());
    let gate = Arc::new(Mutex::new(Gate::Open));
    let mut socket = gated_socket(endpoint, &gate).await;
    established(&mut socket).await;
    let stalled = Gate::arm(&gate);
    send(&mut socket, message.clone()).await;
    tokio::time::timeout(EXPECT_WITHIN, stalled.notified())
      .await
      .expect("the first closing write stalls");
    Gate::release(&gate);
    tokio::time::advance(crate::websocket::CLOSE_FLUSH + late_by).await;
    assert!(matches!(
      endings.recv().await,
      Some(Ending::Closed {
        code: CloseCode::ProtocolError,
        by: Side::Server,
        ..
      })
    ));
    assert_eq!(socket.next().await.unwrap().unwrap(), Message::binary(first_frame.clone()));
    let next = socket.next().await;
    assert!(!matches!(next, Some(Ok(_))), "another write after the deadline: {next:?}");
  }
}

#[tokio::test(start_paused = true)]
async fn skips_the_websocket_close_at_the_close_bound() {
  only_first_closing_write_is_sent(hello_frame(), close_frame(1)).await;
}

#[tokio::test(start_paused = true)]
async fn skips_the_next_transmit_at_the_close_bound() {
  let message = [heartbeat_frame(0x04, &[1]), hello_frame()].concat();
  only_first_closing_write_is_sent(message, heartbeat_frame(0x05, &[1])).await;
}

#[tokio::test(start_paused = true)]
async fn leaves_the_group_before_writing_the_websocket_close() {
  let registry = Registry::new();
  let room = GroupName::parse("room:42").unwrap();
  let (save, mut saved) = mpsc::unbounded_channel();
  let group = room.clone();
  let join = Handler::with_context(0, move |context: HandlerContext, _| {
    let save = save.clone();
    let group = group.clone();
    async move {
      assert_eq!(context.join_group(&group), Ok(true));
      save.send(context).unwrap();
      Ok(Arg::Null)
    }
  });
  let mut methods = Services::new();
  methods
    .registry
    .register_server_method("room/join", MethodEntry::call(join))
    .unwrap();
  let (endpoint, mut endings) = recording(&registry, methods, SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::StallWhen(Box::new(|bytes| has_ws_close(bytes, 4000)))));
  let mut socket = gated_socket(endpoint, &gate).await;
  let id = established(&mut socket).await;
  send(&mut socket, call_frame(2, "room/join", &[0x80])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  let context = saved.try_recv().unwrap();
  assert!(context.is_in_group(&room));
  assert_eq!(registry.group_members(room.as_str()), std::slice::from_ref(&id));

  send(&mut socket, close_frame(0)).await;
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the WebSocket close stalls",
  )
  .await;
  assert!(!context.is_in_group(&room));
  assert!(registry.get(&id).is_none());
  assert!(registry.group_members(room.as_str()).is_empty());
  assert_eq!(context.join_group(&room), Ok(false));
  Gate::release(&gate);
  assert_eq!(
    closed_with(&collect(&mut endings, 1).await, CloseCode::Normal, Side::Client),
    1
  );
  assert!(!context.is_in_group(&room));
}

#[tokio::test(start_paused = true)]
async fn starts_no_handler_for_a_call_that_arrives_with_the_close() {
  let (methods, started, _) = forever();
  let (endpoint, _) = recording(&Registry::new(), methods, SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::StallWhen(Box::new(|bytes| has_ws_close(bytes, 4000)))));
  let mut socket = gated_socket(endpoint, &gate).await;
  established(&mut socket).await;
  send(&mut socket, [call_frame(2, "chat/forever", &[0x80]), close_frame(0)].concat()).await;
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the WebSocket close stalls",
  )
  .await;
  tokio::task::yield_now().await;
  assert!(!started.load(Ordering::SeqCst), "a handler started for an ended session");
}

#[tokio::test(start_paused = true)]
async fn drops_the_notification_waiting_behind_a_running_handler_at_session_end() {
  let live = Arc::new(AtomicUsize::new(0));
  let methods = pending_methods(&live);
  let mut calls = bare_calls(&methods);
  let queued_principal = Arc::new(Principal::anonymous());
  let notice = pavia_proto::frame::Notify {
    method: "test/notice".to_owned(),
    meta: None,
    sequencing: Default::default(),
    data: Bytes::from_static(&[0x80]),
  };
  let context = calls.context();
  calls
    .lane
    .receive(&notice, &methods.registry, context, &calls.limits, &calls.authorizer);
  calls.principal = Arc::clone(&queued_principal);
  let context = calls.context();
  calls
    .lane
    .receive(&notice, &methods.registry, context, &calls.limits, &calls.authorizer);
  eventually(|| live.load(Ordering::SeqCst) == 1, "the first handler starts").await;
  assert_eq!(
    Arc::strong_count(&queued_principal),
    3,
    "the queued notification owns its principal"
  );
  calls.end();
  assert_eq!(
    Arc::strong_count(&queued_principal),
    2,
    "the queued notification was retained"
  );
}

#[tokio::test(start_paused = true)]
async fn ends_every_call_it_holds() {
  let methods = declared();
  let mut calls = bare_calls(&methods);
  running_feed(&mut calls, 2, hangs());
  let mut delivery = slot_on(&mut calls, 2);
  let parked = parked_on(&mut calls, 2);
  let (reply, item) = oneshot::channel();
  calls
    .items
    .try_send(Yielded {
      stream: 2,
      data: Bytes::new(),
      reply,
    })
    .unwrap();
  calls.pulls.try_send(2).unwrap();
  let (calling, answer) = queued_call(1, None);
  calls
    .outgoing
    .open(&mut established_for_calls(), calling, Codec::Cbor, &methods.registry);
  assert_eq!(calls.outgoing.sizes(), (1, 1));

  calls.end();
  assert!(calls.running.is_empty());
  assert!(calls.streams.is_empty());
  assert!(calls.tasks.is_empty());
  assert!(calls.slots.is_empty());
  assert!(calls.parked.is_empty());
  assert_eq!(calls.outgoing.sizes(), (0, 0));
  assert!(calls.running.join_next().await.is_none());
  assert!(answer.await.is_err());
  assert!(parked.await.is_err());
  assert_eq!(delivery.recv().await, None);
  assert!(calls.pulls.is_closed() && calls.pull_inbox.is_empty());
  assert!(calls.items.is_closed() && calls.item_inbox.is_empty());
  assert!(item.await.is_err());
}

#[tokio::test]
async fn refuses_calls_still_queued_when_the_session_ends() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, Services::new(), SessionConfig::default());
  let gate = Arc::new(Mutex::new(Gate::Open));
  let mut socket = gated_socket(endpoint, &gate).await;
  send(&mut socket, hello_for_server_calls(4)).await;
  let id = welcome_id(&next_welcome(&mut socket).await);
  *gate.lock().unwrap() = Gate::Stalled(None);
  send(&mut socket, heartbeat_frame(0x04, &[1])).await;
  eventually(
    || matches!(*gate.lock().unwrap(), Gate::Stalled(Some(_))),
    "the PONG to stall",
  )
  .await;
  let handle = registry.get(&id).unwrap();
  let method = confirm();
  let mut call = Box::pin(handle.call(&method, Vec::new(), CallOptions::default()));
  assert!((&mut call).now_or_never().is_none(), "the call to be queued");
  let Gate::Stalled(Some(waker)) = std::mem::replace(&mut *gate.lock().unwrap(), Gate::Broken) else {
    panic!("the write is no longer stalled");
  };
  waker.wake();
  collect(&mut endings, 1).await;
  let error = tokio::time::timeout(EXPECT_WITHIN, call).await.unwrap().unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
}

#[tokio::test]
async fn makes_server_calls_in_json_when_the_session_negotiated_it() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Json];
  let methods = Arc::new(declared());
  let hello = hello_for_server_calls_in(b"json", 4);
  let (mut socket, welcome) = welcoming(registry.clone(), methods, config, hello).await;
  let id = welcome_id(&welcome);
  let (calls, id_again) = (registry.clone(), id.clone());
  let arguments = vec![Arg::Text("save?".to_owned()), Arg::Unsigned(2)];
  let call = tokio::spawn(async move { calls.call(&id_again, &ask(), arguments, CallOptions::default()).await });
  let sent = next_answer(&mut socket).await;
  assert_eq!(
    (sent.stream, sent.frame_type, sent.data),
    (1, 0x10, br#"["save?",2]"#.to_vec())
  );
  send(&mut socket, method_frame(1, 0x13, &[], b"true")).await;
  assert_eq!(call.await.unwrap(), Ok(Arg::Bool(true)));
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_answer(&mut socket).await;
  let header = [0xa2, 0x06, 0x0c, 0x07, 0x62, b'n', b'o'];
  send(&mut socket, method_frame(3, 0x14, &header, br#"{"reason":"none"}"#)).await;
  let error = call.await.unwrap().unwrap_err();
  let detail = Arg::Map(vec![(Arg::Text("reason".to_owned()), Arg::Text("none".to_owned()))]);
  assert_eq!((error.code(), error.detail()), (StatusCode::Unimplemented, Some(&detail)));
}

#[tokio::test]
async fn refuses_a_server_call_in_json_with_arguments_holding_bytes() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Json];
  let hello = hello_for_server_calls_in(b"json", 4);
  let (mut socket, welcome) = welcoming(registry.clone(), Arc::new(declared()), config, hello).await;
  let arguments = vec![Arg::Bytes(vec![1]), Arg::Unsigned(2)];
  let error = registry
    .call(&welcome_id(&welcome), &ask(), arguments, CallOptions::default())
    .await
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
  assert!(error.msg().starts_with("arguments not sent"), "{}", error.msg());
  nothing_sent(&mut socket).await;
}

#[tokio::test]
async fn refuses_to_notify_in_json_with_arguments_holding_bytes() {
  let progress = MethodName::parse("ui/progress").unwrap();
  let handler = Handler::with_context(0, move |context: HandlerContext, _| {
    let progress = progress.clone();
    async move {
      let refused = context.notify(&progress, vec![Arg::Bytes(vec![1])]).await;
      assert_eq!(refused, Err(EncodeError::NotJson));
      Ok(Arg::Null)
    }
  });
  let mut methods = declared();
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(handler))
    .unwrap();
  let mut socket = serving_in_json(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "doc/save", b"[]")).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type, answer.data), (2, 0x13, b"null".to_vec()));
  nothing_sent(&mut socket).await;
}

fn hello_with_contract(fingerprint: u8) -> Vec<u8> {
  let mut header = hello_header(3, b"cbor");
  header.extend([0x18, 0x18, 0x58, 0x20]);
  header.extend([fingerprint; 32]);
  raw_frame(0x01, &header)
}

async fn welcomed_under_contract(contract: Option<[u8; 32]>, hello: Vec<u8>) -> (Socket, BTreeMap<u64, Value>) {
  let mut config = SessionConfig::default();
  config.contract = contract.map(Fingerprint::new);
  welcoming(Registry::new(), Arc::new(Services::new()), config, hello).await
}

#[tokio::test]
async fn logs_a_contract_fingerprint_other_than_the_server_one() {
  let (log, _logging) = capture_log();
  let (_socket, welcome) = welcomed_under_contract(Some([0; 32]), hello_with_contract(0xff)).await;
  assert_eq!(welcome[&24], Value::Bytes(vec![0; 32]));
  eventually(|| lines_naming(&log, "differs") == 1, "the mismatch to be logged").await;
  let text = log.text();
  assert!(text.contains(&format!("client={}", "ff".repeat(32))), "{text}");
  assert!(text.contains(&format!("server={}", "00".repeat(32))), "{text}");
  assert_every_line_names(&log, &welcome_id(&welcome));
}

#[tokio::test]
async fn logs_a_hello_without_a_fingerprint_to_a_server_with_one() {
  let (log, _logging) = capture_log();
  let (_socket, welcome) = welcomed_under_contract(Some([0; 32]), hello_frame()).await;
  eventually(
    || lines_naming(&log, "no contract fingerprint") == 1,
    "the missing fingerprint to be logged",
  )
  .await;
  assert!(log.text().contains(&format!("server={}", "00".repeat(32))), "{}", log.text());
  assert_every_line_names(&log, &welcome_id(&welcome));
}

#[tokio::test]
async fn logs_nothing_about_the_contract_without_a_server_fingerprint() {
  let (log, _logging) = capture_log();
  let (mut socket, welcome) = welcomed_under_contract(None, hello_with_contract(0xff)).await;
  assert_eq!(welcome.get(&24), None);
  nothing_sent(&mut socket).await;
  assert!(!log.text().contains("contract"), "{}", log.text());
}

#[tokio::test]
async fn registers_a_session_whose_contract_fingerprint_differs_or_is_missing() {
  for hello in [hello_with_contract(0xff), hello_frame()] {
    let registry = Registry::new();
    let mut config = SessionConfig::default();
    config.contract = Some(Fingerprint::new([0; 32]));
    let (_socket, welcome) = welcoming(registry.clone(), Arc::new(Services::new()), config, hello).await;
    let id = welcome_id(&welcome);
    eventually(|| registry.get(&id).is_some(), "the session to be registered after WELCOME").await;
  }
}

#[tokio::test]
async fn logs_mismatches_at_counts_that_are_powers_of_two() {
  let (log, _logging) = capture_log();
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.contract = Some(Fingerprint::new([0; 32]));
  let mut sockets = Vec::new();
  for _ in 0..5 {
    let methods = Arc::new(Services::new());
    sockets.push(welcoming(registry.clone(), methods, config.clone(), hello_with_contract(0xff)).await);
  }
  eventually(
    || lines_naming(&log, "differs") == 3,
    "the 1st, 2nd and 4th mismatch to be logged",
  )
  .await;
  let text = log.text();
  for count in ["mismatches=1", "mismatches=2", "mismatches=4"] {
    assert!(text.contains(count), "{text}");
  }
  assert!(!text.contains("mismatches=3") && !text.contains("mismatches=5"), "{text}");
}

fn nested_arrays(depth: usize) -> Vec<u8> {
  let mut data = vec![0x81; depth];
  data.push(0xf6);
  data
}

fn nesting() -> (Arc<Services>, Arc<AtomicUsize>) {
  let runs = Arc::new(AtomicUsize::new(0));
  let mut methods = Services::new();
  let counting = || {
    let counted = Arc::clone(&runs);
    Handler::new(1, move |_| {
      counted.fetch_add(1, Ordering::SeqCst);
      async { Arg::Null }
    })
  };
  methods
    .registry
    .register_server_method("test/nested", MethodEntry::call(counting()))
    .unwrap();
  methods
    .registry
    .register_server_method("test/noted", MethodEntry::notify(counting()))
    .unwrap();
  methods
    .registry
    .register_server_method(
      "test/nesting",
      MethodEntry::call(Handler::new(1, |arguments: Vec<Arg>| async move {
        let [Arg::Unsigned(depth)] = arguments.as_slice() else {
          return Arg::Null;
        };
        nested(usize::try_from(*depth).expect("the test depth fits usize"))
      })),
    )
    .unwrap();
  methods
    .registry
    .register_server_method("chat/ping", MethodEntry::call(Handler::new(0, |_| async { Arg::Null })))
    .unwrap();
  (Arc::new(methods), runs)
}

fn deeper() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.max_depth = 20;
  config
}

#[tokio::test]
async fn takes_call_arguments_as_deep_as_the_configured_max_depth() {
  let (methods, runs) = nesting();
  let mut raised = serving_with(Arc::clone(&methods), deeper()).await;
  send(&mut raised, call_frame(2, "test/nested", &nested_arrays(18))).await;
  let answer = next_answer(&mut raised).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "test/nested", &nested_arrays(18))).await;
  assert_refused(&next_answer(&mut socket).await, 2, 3);
  assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn takes_notification_arguments_as_deep_as_the_configured_max_depth() {
  let (log, _logging) = capture_log();
  let (methods, runs) = nesting();
  let (mut raised, _) = serving_as(Arc::clone(&methods), deeper(), Arc::new(AllowAll)).await;
  send(&mut raised, notification_frame("test/noted", &nested_arrays(18))).await;
  pinged(&mut raised, 2).await;
  eventually(|| runs.load(Ordering::SeqCst) == 1, "the notification handler to run").await;
  assert_eq!(lines_naming(&log, "test/noted"), 0, "{}", log.text());
  let (mut socket, session) = serving_notified(methods).await;
  send(&mut socket, notification_frame("test/noted", &nested_arrays(18))).await;
  pinged(&mut socket, 2).await;
  assert_eq!(lines_naming(&log, "test/noted"), 1, "{}", log.text());
  assert!(log.text().contains("arguments do not decode"), "{}", log.text());
  assert!(log.text().contains(session.as_str()), "{}", log.text());
  assert_eq!(runs.load(Ordering::SeqCst), 1);
}

const BUDGET_ITEMS: usize = 40_000;

fn budgeted() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.max_decoded = Some((BUDGET_ITEMS + 2) * std::mem::size_of::<Arg>());
  config
}

fn zeros(items: usize) -> Vec<u8> {
  let length = u16::try_from(items).unwrap().to_be_bytes();
  [&[0x99, length[0], length[1]][..], &vec![0; items]].concat()
}

fn zeros_argument(items: usize) -> Vec<u8> {
  [&[0x81][..], &zeros(items)].concat()
}

#[tokio::test]
async fn takes_call_arguments_up_to_the_configured_max_decoded() {
  let (methods, runs) = nesting();
  let mut socket = serving_with(Arc::clone(&methods), budgeted()).await;
  send(&mut socket, call_frame(2, "test/nested", &zeros_argument(BUDGET_ITEMS))).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  send(&mut socket, call_frame(4, "test/nested", &zeros_argument(BUDGET_ITEMS + 1))).await;
  assert_refused(&next_answer(&mut socket).await, 4, 3);
  assert_eq!(runs.load(Ordering::SeqCst), 1);
  let mut socket = serving(methods).await;
  send(&mut socket, call_frame(2, "test/nested", &zeros_argument(BUDGET_ITEMS + 1))).await;
  assert_eq!(next_answer(&mut socket).await.frame_type, 0x13);
  assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn drops_notification_arguments_past_the_configured_max_decoded() {
  let (log, _logging) = capture_log();
  let (methods, runs) = nesting();
  let (mut socket, session) = serving_as(methods, budgeted(), Arc::new(AllowAll)).await;
  send(&mut socket, notification_frame("test/noted", &zeros_argument(BUDGET_ITEMS))).await;
  pinged(&mut socket, 2).await;
  eventually(|| runs.load(Ordering::SeqCst) == 1, "the notification handler to run").await;
  assert_eq!(lines_naming(&log, "test/noted"), 0, "{}", log.text());
  send(
    &mut socket,
    notification_frame("test/noted", &zeros_argument(BUDGET_ITEMS + 1)),
  )
  .await;
  pinged(&mut socket, 4).await;
  assert_eq!(lines_naming(&log, "test/noted"), 1, "{}", log.text());
  assert!(log.text().contains("arguments do not decode"), "{}", log.text());
  assert!(log.text().contains(session.as_str()), "{}", log.text());
  assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fails_a_server_call_whose_answer_passes_the_configured_max_decoded() {
  let registry = Registry::new();
  let hello = hello_for_server_calls(4);
  let (mut socket, welcome) = welcoming(registry.clone(), Arc::new(declared()), budgeted(), hello).await;
  let id = welcome_id(&welcome);
  let sent = BUDGET_ITEMS + 1;
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 1).await;
  send(&mut socket, method_frame(1, 0x13, &[], &zeros(sent))).await;
  assert_eq!(
    call
      .await
      .unwrap()
      .map(|value| value == Arg::Array(vec![Arg::Unsigned(0); sent])),
    Ok(true)
  );
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 3).await;
  send(&mut socket, method_frame(3, 0x13, &[], &zeros(sent + 1))).await;
  let failed = call.await.unwrap().unwrap_err();
  assert_eq!(
    (failed.code(), failed.msg(), failed.nx()),
    (StatusCode::Internal, "the client's RESULT does not decode", false)
  );
  let call = call_in_background(&registry, &id, CallOptions::default());
  next_server_call(&mut socket, 5).await;
  let header = [0xa2, 0x06, 0x0c, 0x07, 0x62, b'n', b'o'];
  send(&mut socket, method_frame(5, 0x14, &header, &zeros(sent + 1))).await;
  let error = call.await.unwrap().unwrap_err();
  assert_eq!(
    (error.code(), error.msg(), error.detail()),
    (StatusCode::Internal, "the client's ERROR detail does not decode", None)
  );
}

#[tokio::test]
async fn answers_internal_instead_of_a_result_the_client_cannot_decode() {
  let (methods, _) = nesting();
  let mut socket = serving_with(methods, deeper()).await;
  send(&mut socket, call_frame(2, "test/nesting", &[0x81, 0x10])).await;
  let answer = next_answer(&mut socket).await;
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  assert_eq!(answer.data, nested_arrays(16));
  send(&mut socket, call_frame(4, "test/nesting", &[0x81, 0x11])).await;
  assert_error(&next_answer(&mut socket).await, 4, 13);
}

/// The data of the one NOTIFY a call handler sends on the control stream, after `refused` failed
/// to encode as too deep and `sent` went out, beside the call's RESULT.
async fn notified_after_refusing(refused: Arg, sent: Arg) -> Vec<u8> {
  let progress = MethodName::parse("ui/progress").unwrap();
  let handler = Handler::with_context(0, move |context: HandlerContext, _| {
    let (progress, refused, sent) = (progress.clone(), refused.clone(), sent.clone());
    async move {
      assert_eq!(context.notify(&progress, vec![refused]).await, Err(EncodeError::TooDeep));
      assert!(context.notify(&progress, vec![sent]).await.unwrap());
      Ok(Arg::Null)
    }
  });
  let mut methods = declared();
  methods
    .registry
    .register_server_method("doc/save", MethodEntry::call(handler))
    .unwrap();
  let mut socket = serving(Arc::new(methods)).await;
  send(&mut socket, call_frame(2, "doc/save", &[0x80])).await;
  let mut answers = [next_answer(&mut socket).await, next_answer(&mut socket).await];
  answers.sort_by_key(|answer| answer.stream);
  let [notified, answer] = answers;
  assert_eq!((notified.stream, notified.frame_type), (0, 0x20));
  assert_eq!((answer.stream, answer.frame_type), (2, 0x13));
  notified.data
}

#[tokio::test]
async fn refuses_to_notify_with_arguments_the_client_cannot_decode() {
  assert_eq!(notified_after_refusing(nested(16), nested(15)).await, nested_arrays(16));
}

#[tokio::test]
async fn notifies_an_argument_with_16_tags_on_a_path_and_refuses_17() {
  let tagged = |tags: usize| (0..tags).fold(Arg::Unsigned(1), |item, _| Arg::Tag(5, Box::new(item)));
  let data = [&[0x81][..], &[0xc5; 16], &[0x01]].concat();
  assert_eq!(notified_after_refusing(tagged(17), tagged(16)).await, data);
}

#[tokio::test]
async fn refuses_a_server_call_with_arguments_the_client_cannot_decode() {
  let mut session = established_for_calls();
  let mut outgoing = Outgoing::default();
  let (mut calling, answer) = queued_call(0, None);
  calling.method = ask();
  calling.arguments = vec![nested(16), Arg::Null];
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert_eq!(session.poll_output(), None);
  let error = answer.await.unwrap().unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
  assert_eq!(error.msg(), "arguments not sent: value nests deeper than the peer accepts");
  let (mut calling, _answer) = queued_call(1, None);
  calling.method = ask();
  calling.arguments = vec![nested(15), Arg::Null];
  outgoing.open(&mut session, calling, Codec::Cbor, &declared().registry);
  assert!(matches!(
    session.poll_output(),
    Some(pavia_proto::session::Output::Transmit(_))
  ));
}

fn parked_on(calls: &mut Calls<'_, AllowAll>, stream: u64) -> oneshot::Receiver<Result<(), ItemRefused>> {
  let (reply, answer) = oneshot::channel();
  let yielded = Yielded {
    stream,
    data: Bytes::from_static(&[0x00]),
    reply,
  };
  calls.parked.insert(stream, yielded);
  answer
}

fn running_feed(
  calls: &mut Calls<'_, AllowAll>,
  stream: u64,
  handler: impl Future<Output = Result<Finished, HandlerError<Arg>>> + Send + 'static,
) {
  let task = calls
    .running
    .spawn(async move { super::Settled::handler(Ok(handler.await), Codec::Cbor, None, false) });
  let running = RunningCall {
    stream,
    method: MethodName::parse("chat/feed").unwrap(),
    drop_fault: Arc::default(),
    stop: None,
    input: None,
  };
  calls.streams.insert(task.id(), running);
  calls.tasks.insert(stream, task);
}

#[tokio::test]
async fn forgets_an_item_waiting_for_credit_once_its_handler_has_joined() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  running_feed(&mut calls, 2, async { Ok(Finished::End) });
  let answer = parked_on(&mut calls, 2);
  let joined = calls.running.join_next_with_id().await.unwrap();
  let _ = calls.answered(joined, &mut unestablished());
  assert!(!calls.parked.contains_key(&2));
  assert!(answer.await.is_err(), "the parked reply is dropped unanswered");
}

#[test]
fn forgets_an_item_waiting_for_credit_once_its_stream_sends_another() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  let mut session = established_for_calls();
  drop(parked_on(&mut calls, 2));
  let other = parked_on(&mut calls, 4);
  let (reply, mut answer) = oneshot::channel();
  let newer = Yielded {
    stream: 2,
    data: Bytes::from_static(&[0x01]),
    reply,
  };
  calls.send_item(&mut session, newer);
  assert_eq!(answer.try_recv(), Ok(Err(ItemRefused::Closed)));
  assert!(!calls.parked.contains_key(&2));
  assert!(calls.parked.contains_key(&4));
  drop(other);
}

#[tokio::test]
async fn forgets_an_item_waiting_for_credit_once_its_call_is_cancelled() {
  let methods = Services::new();
  let mut calls = bare_calls(&methods);
  running_feed(&mut calls, 2, async { Ok(Finished::End) });
  let answer = parked_on(&mut calls, 2);
  let other = parked_on(&mut calls, 4);
  calls.stop(2, Stop::Cancelled);
  assert!(!calls.parked.contains_key(&2));
  assert!(calls.parked.contains_key(&4));
  assert!(answer.await.is_err(), "the parked reply is dropped unanswered");
  drop(other);
}

fn sixteen_kib_item(stream: u8) -> Vec<u8> {
  let mut payload = vec![0x00, 0x59, 0x3f, 0xfd];
  payload.resize(1 + 16_384, 0);
  let length = 0x8000_0000_u32 | u32::try_from(payload.len()).unwrap();
  let mut frame = vec![stream, 0x11, 0x00];
  frame.extend(length.to_be_bytes());
  frame.extend(payload);
  frame
}

#[tokio::test]
async fn closes_with_protocol_error_when_a_client_stream_passes_the_window_in_one_message() {
  let mut methods = Services::new();
  let upload = Handler::new(0, |_| async { Arg::Null });
  methods
    .registry
    .register_server_method("chat/upload", MethodEntry::call(upload).with_shape(Shape::ClientStream))
    .unwrap();
  let mut config = SessionConfig::default();
  config.window = 65_536;
  config.max_frame = 65_536;
  let (mut socket, _) = welcoming(Registry::new(), Arc::new(methods), config, hello_with_streams()).await;
  let mut message = call_frame_shaped(2, "chat/upload", 2, &[0x80]);
  for _ in 0..5 {
    message.extend(sixteen_kib_item(2));
  }
  send(&mut socket, message).await;
  let (_, code, _) = tokio::time::timeout(EXPECT_WITHIN, closed(&mut socket)).await.unwrap();
  assert_eq!(code, WsCloseCode::from(4001));
}

fn hello_with_streams_and_the_largest_window() -> Vec<u8> {
  let mut header = hello_header(4, b"cbor");
  header.extend([0x12, 0x82, 0x65]);
  header.extend(b"calls");
  header.push(0x67);
  header.extend(b"streams");
  header.extend([0x15, 0xa1, 0x18, 0x28, 0x1a, 0x7f, 0xff, 0xff, 0xff]);
  raw_frame(0x01, &header)
}

#[tokio::test(start_paused = true)]
async fn bounds_the_items_a_handler_sends_to_a_client_that_stops_reading_whatever_its_window() {
  let sent = Arc::new(AtomicUsize::new(0));
  let counting = Arc::clone(&sent);
  let mut methods = Services::new();
  let flood = Handler::server_stream(0, move |_, mut yields, _| {
    let sent = Arc::clone(&counting);
    async move {
      for _ in 0..64 {
        yields.send(Arg::Bytes(vec![0; 16_381])).await?;
        sent.fetch_add(1, Ordering::SeqCst);
      }
      Ok(())
    }
  });
  methods
    .registry
    .register_server_method("chat/flood", MethodEntry::call(flood).with_shape(Shape::ServerStream))
    .unwrap();
  let methods = Arc::new(methods);
  let mut config = SessionConfig::default();
  config.heartbeat = Duration::from_secs(3_600);
  config.idle_timeout = Duration::from_secs(7_200);
  config.slow_consumer_grace = config.idle_timeout;
  let config = config.validate().unwrap();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    async move {
      run_session(transport, &Registry::new(), &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let (client, server) = tokio::io::duplex(4096);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  let mut socket = open(client).await;
  send(&mut socket, hello_with_streams_and_the_largest_window()).await;
  next_welcome(&mut socket).await;
  send(&mut socket, call_frame_shaped(2, "chat/flood", 1, &[0x80])).await;
  tokio::time::sleep(Duration::from_secs(1)).await;
  let early = sent.load(Ordering::SeqCst);
  tokio::time::sleep(Duration::from_secs(60)).await;
  let late = sent.load(Ordering::SeqCst);
  assert_eq!(early, late, "sends completed while the client read nothing");
  assert!(
    (1..=4).contains(&late),
    "{late} sends completed toward a client that reads nothing"
  );
  drop(socket);
}

fn target_methods() -> Services {
  let mut methods = declared();
  let handler = Handler::with_context(2, |context: HandlerContext, arguments| async move {
    let [Arg::Text(route), Arg::Text(payload)] = arguments.as_slice() else {
      panic!("expected route and payload");
    };
    let method = if payload == "undeclared" {
      "ui/missing"
    } else {
      "ui/progress"
    };
    let arg = match payload.as_str() {
      "bytes" | "undeclared" => Arg::Bytes(vec![1]),
      "depth15" => nested(15),
      "depth16" => nested(16),
      "null" => Arg::Null,
      _ => panic!("unknown test payload {payload}"),
    };
    let method = MethodName::parse(method).unwrap();
    let result = if route == "own" {
      context.notify(&method, vec![arg]).await
    } else {
      let id = context.session_id().unwrap();
      let target = match route.as_str() {
        "all" => Target::all(),
        "self" => Target::session(id.clone()),
        "sessions" => Target::sessions([id.clone()]),
        "nobody" => Target::group(GroupName::parse("nobody").unwrap()),
        "missing" => Target::session(SessionId::parse("s_missing").unwrap()),
        _ => panic!("unknown test route {route}"),
      };
      context.notify_target(&target, &method, vec![arg]).await.map(|()| true)
    };
    let answer = match result {
      Ok(true) => "sent",
      Ok(false) => "not sent",
      Err(EncodeError::TooDeep) => "too deep",
      Err(EncodeError::NotJson) => "not json",
      other => panic!("unexpected admission result {other:?}"),
    };
    Ok(Arg::Text(answer.to_owned()))
  });
  methods
    .registry
    .register_server_method(
      "room/send",
      MethodEntry::call(handler)
        .param::<String>("route")
        .param::<String>("payload")
        .returns::<String>(),
    )
    .unwrap();
  methods
}

async fn send_target(socket: &mut WebSocketStream<DuplexStream>, stream: u8, codec: Codec, route: &str, payload: &str) {
  let args = Arg::Array(vec![Arg::Text(route.to_owned()), Arg::Text(payload.to_owned())]);
  let data = crate::methods::encode(&args, codec, 0).unwrap();
  send(socket, call_frame(stream, "room/send", &data)).await;
}

async fn target_frames(
  socket: &mut WebSocketStream<DuplexStream>,
  stream: u8,
  codec: Codec,
  status: &str,
  notification: Option<&Arg>,
) {
  let mut frames = vec![next_answer(socket).await];
  if notification.is_some() {
    frames.push(next_answer(socket).await);
    frames.sort_by_key(|frame| frame.stream);
  }
  let result = frames.pop().unwrap();
  assert_eq!((result.stream, result.frame_type), (u64::from(stream), 0x13));
  assert_eq!(
    result.data,
    crate::methods::encode(&Arg::Text(status.to_owned()), codec, 0)
      .unwrap()
      .as_ref()
  );
  if let Some(arg) = notification {
    let notify = frames.pop().unwrap();
    assert_eq!((notify.stream, notify.frame_type), (0, 0x20));
    assert_eq!(notify.header[&2], Value::Text("ui/progress".to_owned()));
    assert_eq!(
      notify.data,
      crate::methods::encode(&Arg::Array(vec![arg.clone()]), codec, 0)
        .unwrap()
        .as_ref()
    );
  }
  assert!(tokio::time::timeout(Duration::from_millis(20), socket.next()).await.is_err());
}

struct SlowRecipient {
  socket: WebSocketStream<DuplexStream>,
  handle: Handle,
  gate: Arc<Mutex<Gate>>,
}

impl SlowRecipient {
  async fn full<H, F>(endpoint: &Endpoint<H>, registry: &Registry) -> Self
  where
    H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
    F: Future<Output = ()> + Send + 'static,
  {
    let gate = Arc::default();
    let mut socket = timeout(EXPECT_WITHIN, gated_socket(endpoint.clone(), &gate)).await.unwrap();
    let id = timeout(EXPECT_WITHIN, established(&mut socket)).await.unwrap();
    let handle = registry.get(&id).unwrap();
    stall_progress(&handle, &gate).await;
    for _ in 0..QUEUE {
      handle.send(progress_command()).now_or_never().unwrap().unwrap();
    }
    Self { socket, handle, gate }
  }

  async fn release_one(&self) {
    Gate::release(&self.gate);
    let first = AtomicBool::new(true);
    let second = Gate::arm_when(&self.gate, move |_| !first.swap(false, Ordering::Relaxed));
    timeout(EXPECT_WITHIN, second.notified())
      .await
      .expect("the second write stalls");
  }

  async fn release_until_close(&self) {
    Gate::release(&self.gate);
    let close = close_frame(u8::try_from(u16::from(CloseCode::SlowConsumer)).unwrap());
    let first = AtomicBool::new(true);
    let closing = Gate::arm_when(&self.gate, move |bytes| {
      if first.swap(false, Ordering::Relaxed) {
        return false;
      }
      assert!(bytes.windows(close.len()).any(|w| w == close), "CLOSE must be next");
      true
    });
    timeout(EXPECT_WITHIN, closing.notified())
      .await
      .expect("closing with SLOW_CONSUMER");
  }
}

async fn queue_two_sends(recipient: &SlowRecipient) {
  let started = tokio::time::Instant::now();
  let mut first = Box::pin(recipient.handle.send(progress_command()));
  let mut second = Box::pin(recipient.handle.send(progress_command()));
  assert!(first.as_mut().now_or_never().is_none());
  assert!(timeout(WRITE_GRACE - TICK, &mut second).await.is_err());
  recipient.release_one().await;
  timeout(EXPECT_WITHIN, first).await.unwrap().unwrap();
  assert_eq!(started.elapsed(), WRITE_GRACE - TICK);
  assert!(second.as_mut().now_or_never().is_none());
  let returned = timeout(EXPECT_WITHIN, second).await.unwrap().unwrap_err();
  assert_eq!(returned.0, progress_command());
  assert_eq!(started.elapsed(), WRITE_GRACE);
}

#[tokio::test(start_paused = true)]
async fn closes_a_session_whose_queue_keeps_a_send_waiting_past_the_grace() {
  for round in 1..=64 {
    let registry = Registry::new();
    let (endpoint, mut endings) = recording(&registry, declared(), slow_writer_config());
    let recipient = SlowRecipient::full(&endpoint, &registry).await;
    queue_two_sends(&recipient).await;
    let overflow = tokio::time::Instant::now();
    recipient.release_until_close().await;
    check_stalled_ending(&mut endings, CloseCode::SlowConsumer).await;
    assert_eq!(overflow.elapsed(), CLOSE_FLUSH, "round {round}");
  }
}

#[tokio::test(start_paused = true)]
async fn closes_by_the_write_deadline_when_the_queue_overflows_during_a_stalled_write() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, declared(), slow_writer_config());
  let recipient = SlowRecipient::full(&endpoint, &registry).await;
  queue_two_sends(&recipient).await;
  let overflow = tokio::time::Instant::now();
  assert!(timeout(WRITE_GRACE - TICK, endings.recv()).await.is_err());
  check_stalled_ending(&mut endings, CloseCode::SlowConsumer).await;
  assert_eq!(overflow.elapsed(), WRITE_GRACE - TICK + CLOSE_FLUSH);
}

async fn start_fan_out(sender: &mut WebSocketStream<DuplexStream>, ready: &mut WebSocketStream<DuplexStream>) {
  timeout(EXPECT_WITHIN, async {
    send_target(sender, 2, Codec::Cbor, "all", "null").await;
    for recipient in [ready, sender] {
      let frame = next_answer(recipient).await;
      assert_eq!((frame.stream, frame.frame_type), (0, 0x20));
      assert_eq!(frame.header[&2], Value::Text("ui/progress".to_owned()));
    }
  })
  .await
  .expect("other recipients get the notification while one queue is full");
}

async fn fan_out_result(sender: &mut WebSocketStream<DuplexStream>) {
  let result = next_answer(sender).await;
  assert_eq!((result.stream, result.frame_type), (2, 0x13));
  assert_eq!(
    result.data,
    crate::methods::encode(&Arg::Text("sent".to_owned()), Codec::Cbor, 0)
      .unwrap()
      .as_ref()
  );
}

#[tokio::test(start_paused = true)]
async fn bounds_a_fan_out_by_one_grace_for_each_slowly_reading_recipient() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, target_methods(), slow_writer_config());
  let left = SlowRecipient::full(&endpoint, &registry).await;
  let right = SlowRecipient::full(&endpoint, &registry).await;
  let (mut ready, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let (mut sender, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let started = tokio::time::Instant::now();
  let mut ahead = Box::pin(futures_util::future::join(
    left.handle.send(progress_command()),
    right.handle.send(progress_command()),
  ));
  assert!(ahead.as_mut().now_or_never().is_none());
  start_fan_out(&mut sender, &mut ready).await;
  assert_eq!(started.elapsed(), Duration::ZERO);
  assert!(timeout(WRITE_GRACE - TICK, sender.next()).await.is_err());
  left.release_one().await;
  right.release_one().await;
  let (a, b) = timeout(EXPECT_WITHIN, ahead).await.unwrap();
  a.unwrap();
  b.unwrap();
  assert_eq!(started.elapsed(), WRITE_GRACE - TICK);
  assert!(sender.next().now_or_never().is_none());
  fan_out_result(&mut sender).await;
  assert_eq!(started.elapsed(), WRITE_GRACE);
  left.release_until_close().await;
  right.release_until_close().await;
  check_stalled_ending(&mut endings, CloseCode::SlowConsumer).await;
  let other = timeout(EXPECT_WITHIN, endings.recv()).await.unwrap();
  assert!(matches!(
    other,
    Some(Ending::Closed {
      code: CloseCode::SlowConsumer,
      by: Side::Server,
      ..
    })
  ));
  assert_eq!(started.elapsed(), WRITE_GRACE + CLOSE_FLUSH);
}

#[tokio::test(start_paused = true)]
async fn delivers_a_fan_out_that_gets_room_within_the_grace() {
  let registry = Registry::new();
  let (endpoint, mut endings) = recording(&registry, target_methods(), slow_writer_config());
  let mut slow = SlowRecipient::full(&endpoint, &registry).await;
  let (mut ready, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let (mut sender, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let started = tokio::time::Instant::now();
  start_fan_out(&mut sender, &mut ready).await;
  assert!(timeout(WRITE_GRACE - TICK, sender.next()).await.is_err());
  Gate::release(&slow.gate);
  fan_out_result(&mut sender).await;
  assert_eq!(started.elapsed(), WRITE_GRACE - TICK);
  for _ in 0..=QUEUE {
    assert_eq!(next_answer(&mut slow.socket).await.data, [0x81, 1]);
  }
  let notification = next_answer(&mut slow.socket).await;
  assert_eq!((notification.stream, notification.frame_type), (0, 0x20));
  assert_eq!(notification.data, [0x81, 0xf6]);
  slow.handle.send(progress_command()).now_or_never().unwrap().unwrap();
  assert_eq!(next_answer(&mut slow.socket).await.data, [0x81, 1]);
  assert!(endings.recv().now_or_never().is_none());
}

#[tokio::test(start_paused = true)]
async fn bounds_a_fan_out_to_a_stalled_recipient_by_the_grace() {
  let registry = Registry::new();
  let (endpoint, _endings) = recording(&registry, target_methods(), slow_writer_config());
  let (mut ready, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let (mut sender, _) = timeout(EXPECT_WITHIN, welcomed_over_duplex(&endpoint)).await.unwrap();
  let _stalled = SlowRecipient::full(&endpoint, &registry).await;
  let deadline = tokio::time::Instant::now() + WRITE_GRACE;
  start_fan_out(&mut sender, &mut ready).await;
  assert!(tokio::time::timeout_at(deadline - TICK, sender.next()).await.is_err());
  tokio::time::timeout_at(deadline + CLOSE_FLUSH, fan_out_result(&mut sender))
    .await
    .expect("the sender receives its result before the closing flush expires");
  assert!((deadline..deadline + CLOSE_FLUSH).contains(&tokio::time::Instant::now()));
}

const FLOOD_LIMIT: usize = 32 << 20;
const FLOOD_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

async fn ends_at_the_handshake_timeout_under_a_ping_flood_that_is_never_read(hello_after_the_flood: bool) {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.handshake_timeout = FLOOD_HANDSHAKE_TIMEOUT;
  let bound = config.handshake_timeout + CLOSE_FLUSH + EXPECT_WITHIN;
  let (endpoint, mut endings) = recording(&registry, declared(), config);
  let address = serve_on_loopback(endpoint).await;
  let socket = tokio::net::TcpSocket::new_v4().unwrap();
  socket.set_recv_buffer_size(4096).unwrap();
  let mut stream = timeout(EXPECT_WITHIN, socket.connect(address)).await.unwrap().unwrap();
  upgrade_raw(&mut stream).await;
  let (_unread, mut writer) = stream.into_split();

  let flood = tokio::spawn(async move {
    let ping = masked_frame(0x89, &[0; 125]);
    let mut written = 0;
    while written < FLOOD_LIMIT {
      if writer.write_all(&ping).await.is_err() {
        break;
      }
      written += ping.len();
    }
    if hello_after_the_flood {
      let _ = writer.write_all(&masked_frame(0x82, &hello_frame())).await;
    }
    std::future::pending::<()>().await;
  });

  let ending = timeout(bound, endings.recv()).await;
  flood.abort();
  assert!(matches!(
    ending.expect("run returned within the handshake timeout and the close bound"),
    Some(Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      by: Side::Server,
      ..
    })
  ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_a_ping_flood_without_hello_that_is_never_read_at_the_handshake_timeout() {
  ends_at_the_handshake_timeout_under_a_ping_flood_that_is_never_read(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ends_a_ping_flood_with_a_late_hello_that_is_never_read_at_the_handshake_timeout() {
  ends_at_the_handshake_timeout_under_a_ping_flood_that_is_never_read(true).await;
}

#[tokio::test]
async fn target_admission_distinguishes_single_session_from_fanout() {
  let (log, _guard) = capture_log();
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let (endpoint, _endings) = recording(&registry, target_methods(), config);
  let (mut socket, id) = welcomed_over_duplex(&endpoint).await;
  eventually(|| registry.get(&id).is_some(), "sender to register").await;
  for (index, (route, payload, result, notification)) in [
    ("all", "bytes", "not json", None),
    ("sessions", "bytes", "not json", None),
    ("self", "bytes", "sent", Some(Arg::Bytes(vec![1]))),
    ("all", "depth15", "sent", Some(nested(15))),
    ("all", "depth16", "too deep", None),
    ("self", "depth15", "sent", Some(nested(15))),
    ("self", "depth16", "too deep", None),
    ("nobody", "bytes", "not json", None),
    ("missing", "bytes", "sent", None),
    ("own", "bytes", "sent", Some(Arg::Bytes(vec![1]))),
    ("all", "undeclared", "sent", None),
  ]
  .into_iter()
  .enumerate()
  {
    let stream = u8::try_from(2 * (index + 1)).unwrap();
    send_target(&mut socket, stream, Codec::Cbor, route, payload).await;
    target_frames(&mut socket, stream, Codec::Cbor, result, notification.as_ref()).await;
  }
  let text = log.text();
  let mut refused = text
    .lines()
    .filter(|line| line.contains("notification to the client refused"));
  let line = refused.next().expect("one refusal was logged");
  let sender = format!("session=\"{}\"", id.as_str());
  assert!(line.split_whitespace().any(|field| field == sender), "{line}");
  assert!(refused.next().is_none(), "{text}");
  let (mut json, id) = welcomed_over_duplex_with(&endpoint, b"json").await;
  eventually(|| registry.get(&id).is_some(), "json session to register").await;
  send_target(&mut json, 2, Codec::Json, "self", "bytes").await;
  target_frames(&mut json, 2, Codec::Json, "not json", None).await;
}

/// A fan-out encodes each recipient's notification in its negotiated codec.
#[tokio::test]
async fn target_encodes_each_recipient_in_its_own_codec() {
  let registry = Registry::new();
  let mut config = SessionConfig::default();
  config.codecs = vec![Codec::Cbor, Codec::Json];
  let (endpoint, _endings) = recording(&registry, target_methods(), config);
  let (mut cbor, cbor_id) = welcomed_over_duplex(&endpoint).await;
  let (mut json, json_id) = welcomed_over_duplex_with(&endpoint, b"json").await;
  eventually(
    || registry.get(&cbor_id).is_some() && registry.get(&json_id).is_some(),
    "both recipients to register",
  )
  .await;

  send_target(&mut cbor, 2, Codec::Cbor, "all", "null").await;
  target_frames(&mut cbor, 2, Codec::Cbor, "sent", Some(&Arg::Null)).await;
  let notify = next_answer(&mut json).await;
  assert_eq!((notify.stream, notify.frame_type), (0, 0x20));
  assert_eq!(notify.header[&2], Value::Text("ui/progress".to_owned()));
  assert_eq!(
    notify.data,
    crate::methods::encode(&Arg::Array(vec![Arg::Null]), Codec::Json, 0)
      .unwrap()
      .as_ref()
  );
}

#[tokio::test]
async fn target_sends_to_both_live_sessions_while_another_queue_is_full() {
  let registry = Registry::new();
  let (endpoint, _endings) = recording(&registry, target_methods(), SessionConfig::default());
  let (mut sender, _) = welcomed_over_duplex(&endpoint).await;
  let (mut other, _) = welcomed_over_duplex(&endpoint).await;
  let (slow, inbox) = session_channel();
  let id = SessionId::parse("s_slow").unwrap();
  let _registration = registry.register(
    Welcomed {
      id,
      user: None,
      codec: Codec::Cbor,
    },
    slow.clone(),
  );
  for _ in 0..QUEUE {
    slow
      .send_checked("ui/progress".to_owned(), Bytes::from_static(&[0x81, 0xf6]))
      .await
      .unwrap();
  }
  eventually(|| registry.len() == 3, "all recipients to register").await;
  send_target(&mut sender, 2, Codec::Cbor, "all", "null").await;
  for socket in [&mut sender, &mut other] {
    let frame = next_answer(socket).await;
    assert_eq!((frame.stream, frame.frame_type, frame.data), (0, 0x20, vec![0x81, 0xf6]));
  }
  assert!(tokio::time::timeout(Duration::from_millis(20), sender.next()).await.is_err());
  drop(inbox);
  target_frames(&mut sender, 2, Codec::Cbor, "sent", None).await;
}
