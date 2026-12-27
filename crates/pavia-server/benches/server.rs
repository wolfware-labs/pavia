//! Benchmarks of the public API: building a method registry of 20 server and 20 client methods
//! (§8.1), looking up a declared client method, rendering its manifest (§12.2), and one session
//! served over an in-memory pipe, set up once per benchmark, answering a client CALL (§8.2),
//! reading the caller's user ID and group membership (`session/loopback/caller`, §7.5, §13.2),
//! checking typed arguments, results, error details and stream items, binding typed methods,
//! isolating panics in calls, notifications and authentication (C3.5),
//! logging unexpected call and notification errors to a sink with a fresh session per iteration
//! so the per-session failure limit never suppresses the measured event,
//! making a server call to a declared client method that the client answers with RESULT or
//! ERROR (§8.8, §8.4), and notifying the client from a handler, whose context checks it against
//! the client declarations and queues it as checked, so the session sends it as it is, or by a
//! NOTIFY command sent through the session's handle, which the session checks itself (§9.1), a
//! client NOTIFY to a server notify method, run on the control lane (§9.2), a server-stream call
//! whose handler sends 8 items through its `Yields` before END, from a client whose HELLO asks for
//! `streams` (`session/loopback/server_stream`, §8.3), the same with eight 16 KiB items toward a
//! client whose HELLO sets `window` and `max_frame` to 64 KiB and which grants each item back as
//! it reads it, so every item past the fourth waits for credit in the driver
//! (`session/loopback/server_stream_credit`, §6.4), a bidirectional call whose handler echoes eight
//! items before the caller's END (`session/loopback/bidi_echo`) and one whose handler returns at
//! once, so the session discards the eight items the caller sends behind its END and grants their
//! credit back (`session/loopback/bidi_end_first`, §6.3, §6.4). The TCP echo benchmark uses a
//! loopback socket accepted by `Endpoint::serve`, which sets the socket options
//! (`session/tcp/bidi_echo`). The endpoint refusal benchmarks cover a 425 for early data, a 426 for a
//! plain GET (`endpoint/loopback/too_early`, `endpoint/loopback/upgrade_required`, §4.1, §4.3), and a 404 for
//! the disabled contract path on an endpoint ending in a slash (`endpoint/loopback/contract_path`, §12.6).
//! `endpoint/with_manifest` prepares the manifest for publication. Under `endpoint/loopback/`,
//! `contract` reads all its bytes and `contract_large` reads a manifest larger than the pipe.
//! `contract_not_modified` checks a 304 with a matching tag and `contract_method` checks a 405 for POST.
//! `endpoint/loopback/headers_100` accepts 100 headers near the limit and
//! `endpoint/loopback/headers_431` rejects an oversized request.
//! `session/loopback/connect_cookie` authenticates a session with a cookie.
//! The connection benchmarks cover
//! the upgrade, HELLO, WELCOME and registration (§7.1, §7.2, §13.4), and connecting and closing
//! with 25 bidirectional handlers waiting for items (`session/loopback/end_open_calls`, §7.7).
//! Group benchmarks measure adding and removing a membership, reading 64 members, and ending a
//! session that belongs to 64 groups (§13.2).
//! `targets/loopback/all_two_codecs` encodes one notification in both CBOR and JSON
//! and delivers it to 16 CBOR clients.
//! From outside any session, `context/loopback/notify_group` notifies a group of 16 clients
//! and `context/loopback/call` calls one client and waits for its RESULT.
//! `context/loopback/call_without_deadline` makes the same call without a deadline.

use std::future::Future;
use std::future::{poll_fn, ready};
use std::hint::black_box;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use std::time::Duration;

mod generated;
#[path = "../tests/support/test_user.rs"]
mod test_user;

use bytes::Bytes;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use futures_util::{FutureExt, SinkExt, StreamExt};
use pavia_contract::manifest::Manifest;
use pavia_proto::contract::Fingerprint;
use pavia_proto::data::{Codec, EncodeError, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::frame::Auth;
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::{Command, Config as SessionConfig, Ending, ValidConfig};
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::Shape;
use pavia_server::__private::{
  Accepts, Batch, Handler, MethodEntry, MethodRegistry, Yields, register_client_method, register_server_method, register_typed,
  session_registry,
};
use pavia_server::auth::{AllowAll, AuthFailure, Authenticator, Authorizer, Permissive, Principal, RequestContext};
use pavia_server::manifest;
use pavia_server::methods::{HandlerContext, HandlerError, MethodName, RegisterError, StatusError};
use pavia_server::origin::AllowedOrigins;
use pavia_server::service::{Service, ServiceError, Services, service};
use pavia_server::sessions::{CallOptions, GroupName, Handle, MAX_USER_ID_BYTES, Registry, Target, UserId};
use pavia_server::websocket::{Accept, Config, Endpoint, SUBPROTOCOL, Transport};
use test_user::TestUser;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tokio_tungstenite::{WebSocketStream, client_async};

/// How many methods each side of the benchmarked registry has.
const METHODS: usize = 20;
const PIPE_SIZE: usize = 1 << 16;

const CALL: u8 = 0x10;
const ITEM: u8 = 0x11;
const END: u8 = 0x12;
const CANCEL: u8 = 0x15;
const RESULT: u8 = 0x13;
const ERROR: u8 = 0x14;
const NOTIFY: u8 = 0x20;
const PING: u8 = 0x04;
const PONG: u8 = 0x05;
const CREDIT: u8 = 0x16;

fn names(side: &str) -> Vec<String> {
  (0..METHODS).map(|index| format!("{side}/method{index:02}")).collect()
}

type Register = fn(&mut Services, &str, MethodEntry<Handler>) -> Result<(), RegisterError>;

fn registry(server: &[String], client: &[String], handler: &Handler, register: Register) -> Services {
  let mut methods = Services::new();
  for name in server {
    let entry = MethodEntry::call(handler.clone()).param::<String>("text").returns::<String>();
    register(&mut methods, name, entry).expect("the name is new and valid");
  }
  for name in client {
    let entry = MethodEntry::notify(()).param::<String>("text");
    register_client_method(&mut methods, name, entry).expect("the name is new and valid");
  }
  methods
}

fn echo() -> Handler {
  Handler::new(1, |mut arguments| async move { arguments.remove(0) })
}

fn method_counts(services: &Services) -> (usize, usize) {
  let manifest = manifest::manifest("bench", services).unwrap();
  manifest.services().iter().fold((0, 0), |(server, client), service| {
    (
      server + service.server_methods().len(),
      client + service.client_methods().len(),
    )
  })
}

struct Declarations(Batch);

impl Service for Declarations {
  fn into_batch(self) -> Batch {
    self.0
  }
}

fn services_add(c: &mut Criterion) {
  let names = ["bench/one", "bench/two", "bench/three"];
  let handler = echo();
  let server = || {
    Declarations(Batch::Server(
      names
        .map(|name| {
          let entry = MethodEntry::call(handler.clone()).param::<String>("text").returns::<String>();
          (name, entry)
        })
        .into(),
    ))
  };
  let client = || {
    Declarations(Batch::Client(
      names
        .map(|name| (name, MethodEntry::notify(()).param::<String>("text")))
        .into(),
    ))
  };
  let mut built = Services::new();
  built.add(server()).unwrap().add(client()).unwrap();
  assert_eq!(method_counts(&built), (names.len(), names.len()));
  c.bench_function("services/add", |b| {
    b.iter(|| {
      let mut services = Services::new();
      services.add(server()).unwrap().add(client()).unwrap();
      services
    });
  });
  let mut existing = Services::new();
  let last = names[2];
  register_client_method(&mut existing, last, MethodEntry::call(())).unwrap();
  register_server_method(
    &mut existing,
    last,
    MethodEntry::call(handler.clone()).param::<String>("text"),
  )
  .unwrap();
  let before = manifest::render("bench", &existing).unwrap();
  for batch in [server(), client()] {
    assert_eq!(
      existing.add(batch).unwrap_err(),
      RegisterError::Duplicate(last.parse().unwrap())
    );
    assert_eq!(manifest::render("bench", &existing).unwrap(), before);
  }
  c.bench_function("services/duplicate", |b| {
    b.iter(|| {
      let server_error = existing.add(server()).unwrap_err();
      let client_error = existing.add(client()).unwrap_err();
      (server_error, client_error)
    });
  });
  assert_eq!(manifest::render("bench", &existing).unwrap(), before);
}

fn methods_register(c: &mut Criterion) {
  let (server, client, handler) = (names("server"), names("client"), echo());
  for (name, register) in [
    ("methods/register", register_server_method as Register),
    ("methods/register_typed", register_typed),
  ] {
    let built = registry(&server, &client, &handler, register);
    assert_eq!(method_counts(&built), (METHODS, METHODS));
    c.bench_function(name, |b| {
      b.iter(|| registry(black_box(&server), black_box(&client), &handler, register));
    });
  }
}

fn methods_client_method(c: &mut Criterion) {
  let client = names("client");
  let mut methods = MethodRegistry::<Handler>::new();
  for name in &client {
    methods
      .register_client_method(name, MethodEntry::notify(()).param::<String>("text"))
      .unwrap();
  }
  let name = client[METHODS / 2].as_str();
  assert!(methods.client_method(name).is_some(), "{name} is declared");
  c.bench_function("methods/client_method", |b| {
    b.iter(|| methods.client_method(black_box(name)).is_some());
  });
}

fn manifest_render(c: &mut Criterion) {
  let methods = registry(&names("server"), &names("client"), &echo(), register_server_method);
  let rendered = manifest::render("bench", &methods).expect("the manifest renders");
  assert!(rendered.contains("\"client_methods\""), "{rendered}");
  c.bench_function("methods/manifest", |b| {
    b.iter(|| manifest::render("bench", black_box(&methods)).expect("the manifest renders"));
  });
}

fn varint(out: &mut Vec<u8>, value: u64) {
  let (length, prefix) = match value {
    0..64 => (1, 0x00),
    64..16_384 => (2, 0x40),
    16_384..1_073_741_824 => (4, 0x80),
    _ => (8, 0xc0),
  };
  let bytes = value.to_be_bytes();
  let mut head = bytes[8 - length..].to_vec();
  head[0] |= prefix;
  out.extend(head);
}

fn read_varint(bytes: &mut &[u8]) -> u64 {
  let length = 1 << (bytes[0] >> 6);
  let value = bytes[..length].iter().fold(0, |value, &byte| (value << 8) | u64::from(byte)) & (u64::MAX >> (66 - 8 * length));
  *bytes = &bytes[length..];
  value
}

/// One frame (§5.1): stream, type, no flags, then the payload of a header and a data section.
fn frame(stream: u64, frame_type: u8, header: &[u8], data: &[u8]) -> Vec<u8> {
  let mut payload = Vec::new();
  varint(&mut payload, header.len() as u64);
  payload.extend(header);
  payload.extend(data);
  let mut frame = Vec::new();
  varint(&mut frame, stream);
  frame.extend([frame_type, 0x00]);
  varint(&mut frame, payload.len() as u64);
  frame.extend(payload);
  frame
}

/// The stream, type, header and data section of a frame the server sent.
fn split(message: &[u8]) -> (u64, u8, &[u8], &[u8]) {
  let mut rest = message;
  let stream = read_varint(&mut rest);
  let frame_type = rest[0];
  rest = &rest[2..];
  let _payload = read_varint(&mut rest);
  let header = usize::try_from(read_varint(&mut rest)).expect("a small header");
  (stream, frame_type, &rest[..header], &rest[header..])
}

/// The stream, type and data section of a frame the server sent.
fn parsed(message: &[u8]) -> (u64, u8, Vec<u8>) {
  let (stream, frame_type, _, data) = split(message);
  (stream, frame_type, data.to_vec())
}

/// The session ID of a WELCOME message: header key 19 (§7.2).
fn welcome_session(message: &[u8]) -> SessionId {
  let (stream, frame_type, header, _) = split(message);
  assert_eq!((stream, frame_type), (0, 0x02), "WELCOME");
  let header: ciborium::Value = ciborium::from_reader(header).expect("a CBOR header");
  let id = header
    .as_map()
    .and_then(|entries| entries.iter().find(|(key, _)| key.as_integer() == Some(19.into())))
    .and_then(|(_, value)| value.as_text())
    .expect("WELCOME carries the session ID");
  SessionId::parse(id).expect("a valid session ID")
}

/// HELLO for CBOR, version 1, granting `server-calls` with `max_calls` 16 (§7.1, §6.5).
fn hello() -> Vec<u8> {
  hello_as(None)
}

/// A HELLO carrying the named test account as its bearer token, or an anonymous HELLO.
fn hello_as(user: Option<&str>) -> Vec<u8> {
  hello_calls(Codec::Cbor, user)
}

fn hello_calls(codec: Codec, user: Option<&str>) -> Vec<u8> {
  let entries = 4 + u8::from(user.is_some());
  let mut header = vec![0xa0 | entries, 0x0e, 0x81, 0x01, 0x10, 0x81];
  ciborium::ser::into_writer(codec.name(), &mut header).expect("a codec name");
  header.extend([0x12, 0x81, 0x6c]);
  header.extend(b"server-calls");
  header.extend([0x15, 0xa1, 0x18, 0x30, 0x10]);
  if let Some(user) = user {
    header.extend([0x18, 0x21, 0xa2, 0x0d]);
    ciborium::ser::into_writer(user, &mut header).expect("a text token");
    header.extend([0x18, 0x23, 0x66]);
    header.extend(b"bearer");
  }
  frame(0, 0x01, &header, &[])
}

/// HELLO for CBOR, version 1, asking for `streams` (§7.1, §7.10).
fn hello_streams() -> Vec<u8> {
  hello_streams_for(Codec::Cbor)
}

/// HELLO for `codec`, version 1, asking for `streams` (§7.1, §7.10).
fn hello_streams_for(codec: Codec) -> Vec<u8> {
  let mut header = vec![0xa3, 0x0e, 0x81, 0x01, 0x10, 0x81];
  ciborium::ser::into_writer(codec.name(), &mut header).expect("a codec name");
  header.extend([0x12, 0x82, 0x65]);
  header.extend(b"calls");
  header.push(0x67);
  header.extend(b"streams");
  frame(0, 0x01, &header, &[])
}

/// HELLO for CBOR, version 1, asking for `streams`, with `window` and `max_frame` of 64 KiB, so a
/// call's initial credit holds four 16 KiB items (§6.4, §7.1).
fn hello_streams_64_kib() -> Vec<u8> {
  let mut header = vec![0xa4, 0x0e, 0x81, 0x01, 0x10, 0x81, 0x64];
  header.extend(b"cbor");
  header.extend([0x12, 0x82, 0x65]);
  header.extend(b"calls");
  header.push(0x67);
  header.extend(b"streams");
  header.extend([0x15, 0xa2, 0x18, 0x28, 0x1a, 0x00, 0x01, 0x00, 0x00]);
  header.extend([0x18, 0x31, 0x1a, 0x00, 0x01, 0x00, 0x00]);
  frame(0, 0x01, &header, &[])
}

/// CREDIT of `credit` bytes on `stream`, below 2^16 (§6.4).
fn credit(stream: u64, credit: u16) -> Vec<u8> {
  let mut header = vec![0xa1, 0x18, 0x19, 0x19];
  header.extend(credit.to_be_bytes());
  frame(stream, CREDIT, &header, &[])
}

/// CALL of the unary method `method` with the CBOR arguments `data` (§8.2).
fn call(stream: u64, method: &str, data: &[u8]) -> Vec<u8> {
  shaped_call(stream, method, 0x00, data)
}

/// CALL of `method` with `shape` and the CBOR arguments `data` (§8.1, §8.2).
fn shaped_call(stream: u64, method: &str, shape: u8, data: &[u8]) -> Vec<u8> {
  call_frame(stream, method, shape, data, None)
}

fn call_frame(stream: u64, method: &str, shape: u8, data: &[u8], deadline: Option<u64>) -> Vec<u8> {
  let mut header = vec![
    0xa2 + u8::from(deadline.is_some()),
    0x02,
    0x60 + u8::try_from(method.len()).expect("a short name"),
  ];
  header.extend(method.as_bytes());
  if let Some(ms) = deadline {
    header.push(4);
    ciborium::into_writer(&ms, &mut header).expect("a deadline in milliseconds");
  }
  header.extend([0x05, shape]);
  frame(stream, CALL, &header, data)
}

/// The client of a loopback session: it numbers its calls, answers PINGs and server calls.
struct Client<S = DuplexStream> {
  id: SessionId,
  socket: WebSocketStream<S>,
  stream: u64,
  handle: Handle,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
  /// Closes the only live session and waits for its final frames and registration cleanup.
  async fn close(mut self, registry: &Registry) {
    self
      .handle
      .send(Command::Close {
        code: CloseCode::Normal,
        msg: None,
      })
      .await
      .expect("the session is open");
    let (stream, frame_type, _) = self.next().await;
    assert_eq!((stream, frame_type), (0, 0x07), "the session sends CLOSE");
    assert!(matches!(self.socket.next().await, Some(Ok(Message::Close(Some(close)))) if u16::from(close.code) == 4000));
    drop(self);
    while !registry.is_empty() {
      tokio::task::yield_now().await;
    }
  }

  async fn send(&mut self, frame: Vec<u8>) {
    self.socket.send(Message::binary(frame)).await.expect("the pipe is open");
  }

  async fn next(&mut self) -> (u64, u8, Vec<u8>) {
    loop {
      let Some(Ok(Message::Binary(message))) = self.socket.next().await else {
        panic!("the session ended");
      };
      let (stream, frame_type, data) = parsed(&message);
      if frame_type == PING {
        self.send(frame(0, PONG, &[], &data)).await;
        continue;
      }
      return (stream, frame_type, data);
    }
  }

  /// Calls `method` with `data` and returns the frames the server sent until the call's answer,
  /// answering each server call with `answer`.
  async fn call(&mut self, method: &str, data: &[u8], answer: Option<&Answer>) -> Vec<(u64, u8, Vec<u8>)> {
    self.stream += 2;
    let stream = self.stream;
    self.send(call(stream, method, data)).await;
    let mut received = Vec::new();
    loop {
      let (from, frame_type, data) = self.next().await;
      if frame_type == CALL {
        let answer = answer.expect("a server call this benchmark answers");
        self.send(frame(from, answer.frame_type, &answer.header, &answer.data)).await;
      }
      let done = from == stream;
      received.push((from, frame_type, data));
      if done {
        return received;
      }
    }
  }

  /// Calls the server-stream method `method` with no arguments and returns the frames of its
  /// stream up to END (§8.3).
  async fn stream(&mut self, method: &str) -> Vec<(u64, u8, Vec<u8>)> {
    self.stream_with(method, &[0x80]).await
  }

  async fn stream_with(&mut self, method: &str, args: &[u8]) -> Vec<(u64, u8, Vec<u8>)> {
    self.stream += 2;
    let stream = self.stream;
    self.send(shaped_call(stream, method, 0x01, args)).await;
    let mut received = Vec::new();
    loop {
      let (from, frame_type, data) = self.next().await;
      let done = from == stream && frame_type != ITEM;
      received.push((from, frame_type, data));
      if done {
        return received;
      }
    }
  }

  /// [`Client::stream`], granting each ITEM's data length back with CREDIT once it is read (§6.4).
  async fn credited_stream(&mut self, method: &str) -> Vec<(u64, u8, Vec<u8>)> {
    self.stream += 2;
    let stream = self.stream;
    self.send(shaped_call(stream, method, 0x01, &[0x80])).await;
    let mut received = Vec::new();
    loop {
      let (from, frame_type, data) = self.next().await;
      if from == stream && frame_type == ITEM {
        let length = u16::try_from(data.len()).expect("an item below 64 KiB");
        self.send(credit(stream, length)).await;
      }
      let done = from == stream && frame_type != ITEM;
      received.push((from, frame_type, data));
      if done {
        return received;
      }
    }
  }
}

/// How the client answers a server call.
struct Answer {
  frame_type: u8,
  header: Vec<u8>,
  data: Vec<u8>,
}

/// The benchmarks' methods, and the receiver of a unit each time a client NOTIFY of `bench/tick`
/// has run.
fn declared_methods() -> (Arc<Services>, mpsc::UnboundedReceiver<()>) {
  let (ticked, ticks) = mpsc::unbounded_channel();
  let confirm = MethodName::parse("ui/confirm").expect("a valid name");
  let progress = MethodName::parse("ui/progress").expect("a valid name");
  let mut methods = Services::new();
  register_server_method(&mut methods, "bench/echo", MethodEntry::call(echo()).param::<String>("text")).expect("a new name");
  let confirming = Handler::with_context(0, move |context: HandlerContext, _| {
    let confirm = confirm.clone();
    async move {
      Ok(match context.call(&confirm, Vec::new(), CallOptions::default()).await {
        Ok(answer) => answer,
        Err(error) => Value::Unsigned(error.code().into()),
      })
    }
  });
  register_server_method(&mut methods, "bench/confirm", MethodEntry::call(confirming)).expect("a new name");
  let notifying = Handler::with_context(0, move |context: HandlerContext, _| {
    let progress = progress.clone();
    async move {
      let queued = context.notify(&progress, vec![Value::Unsigned(50)]).await;
      Ok(Value::Bool(queued.expect("the arguments encode")))
    }
  });
  register_server_method(&mut methods, "bench/notify", MethodEntry::call(notifying)).expect("a new name");
  let tick = Handler::new(0, move |_| {
    let _ = ticked.send(());
    async { Value::Null }
  });
  register_server_method(&mut methods, "bench/tick", MethodEntry::notify(tick)).expect("a new name");
  register_server_method(
    &mut methods,
    "bench/wait",
    MethodEntry::call(Handler::new(0, |_| std::future::pending())),
  )
  .expect("a new name");
  let crash = Handler::new(0, |_| async { panic!("benchmark panic") });
  register_server_method(&mut methods, "bench/crash", MethodEntry::call(crash.clone())).expect("a new name");
  register_server_method(&mut methods, "bench/panic", MethodEntry::notify(crash)).expect("a new name");
  register_client_method(&mut methods, "ui/confirm", MethodEntry::call(()).returns::<bool>()).expect("a new name");
  register_client_method(&mut methods, "ui/progress", MethodEntry::notify(()).param::<u64>("percent")).expect("a new name");
  (Arc::new(methods), ticks)
}

/// The future of one session that [`endpoint`] runs.
type SessionTask = Pin<Box<dyn Future<Output = ()> + Send>>;

/// An endpoint that runs each session with `methods`, registered in `registry`.
fn endpoint<A: Authenticator + Clone + 'static>(
  path: &str,
  methods: Arc<Services>,
  registry: Registry,
  authenticator: A,
) -> Endpoint<impl Fn(Transport) -> SessionTask + Clone + Send + Sync + 'static> {
  endpoint_with(
    path,
    methods,
    registry,
    authenticator,
    AllowAll,
    SessionConfig::default(),
    drop,
  )
}

/// An endpoint with the supplied session configuration.
fn endpoint_with<A: Authenticator + Clone + 'static>(
  path: &str,
  methods: Arc<Services>,
  registry: Registry,
  authenticator: A,
  authorizer: impl Authorizer + 'static,
  config: SessionConfig,
  on_end: impl FnOnce(Ending) + Clone + Send + Sync + 'static,
) -> Endpoint<impl Fn(Transport) -> SessionTask + Clone + Send + Sync + 'static> {
  let config = config.validate().expect("the benchmark config is valid");
  let authorizer = Arc::new(authorizer);
  Endpoint::new(Config::new(path, &config), move |transport: Transport| -> SessionTask {
    let (methods, registry) = (Arc::clone(&methods), registry.clone());
    let authenticator = authenticator.clone();
    let authorizer = Arc::clone(&authorizer);
    let on_end = on_end.clone();
    Box::pin(async move {
      let ending = pavia_server::__private::run_session(transport, &registry, &methods, &authenticator, &authorizer).await;
      on_end(ending);
    })
  })
}

/// A client whose session `endpoint` serves over a new in-memory pipe, once it is welcomed and
/// registered in `sessions`.
async fn connect<H: Accept>(endpoint: &Endpoint<H>, sessions: &Registry) -> Client {
  connect_with(endpoint, sessions, hello()).await
}

/// [`connect`] with the client's HELLO `hello`.
async fn connect_with<H: Accept>(endpoint: &Endpoint<H>, sessions: &Registry, hello: Vec<u8>) -> Client {
  client_over(endpoint_pipe(endpoint), sessions, hello).await
}

fn endpoint_pipe<H: Accept>(endpoint: &Endpoint<H>) -> DuplexStream {
  let (client, server) = tokio::io::duplex(PIPE_SIZE);
  let endpoint = endpoint.clone();
  tokio::spawn(async move { endpoint.serve_connection(server, None).await });
  client
}

/// Upgrades the transport and sends HELLO before the server accepts or refuses the session.
async fn send_hello<S: AsyncRead + AsyncWrite + Unpin>(io: S, hello: Vec<u8>) -> WebSocketStream<S> {
  let mut request = "ws://localhost/rt".into_client_request().expect("a valid URL");
  request
    .headers_mut()
    .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  let (mut socket, _) = client_async(request, io).await.expect("the upgrade succeeds");
  socket.send(Message::binary(hello)).await.expect("the pipe is open");
  socket
}

/// The client of a session served over `io`, once the upgrade is done, `hello` is answered with its WELCOME, and the
/// session registers in `sessions`.
async fn client_over<S: AsyncRead + AsyncWrite + Unpin>(io: S, sessions: &Registry, hello: Vec<u8>) -> Client<S> {
  registered(send_hello(io, hello).await, sessions).await
}

async fn registered<S: AsyncRead + AsyncWrite + Unpin>(mut socket: WebSocketStream<S>, sessions: &Registry) -> Client<S> {
  let Some(Ok(Message::Binary(message))) = socket.next().await else {
    panic!("no WELCOME");
  };
  let id = welcome_session(&message);
  let mut handle = sessions.get(&id);
  for _ in 0..1_000 {
    if handle.is_some() {
      break;
    }
    tokio::task::yield_now().await;
    handle = sessions.get(&id);
  }
  let handle = handle.expect("the session registers after its WELCOME");
  Client {
    id,
    socket,
    stream: 0,
    handle,
  }
}

/// A current-thread runtime, a client whose session is welcomed and served on it, and the
/// receiver of the `bench/tick` notifications that ran.
fn loopback() -> (Runtime, Client, mpsc::UnboundedReceiver<()>) {
  loopback_with(AllowAll)
}

fn loopback_with(authorizer: impl Authorizer + 'static) -> (Runtime, Client, mpsc::UnboundedReceiver<()>) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let (methods, ticks) = declared_methods();
  let registry = session_registry();
  let endpoint = endpoint_with(
    "/rt",
    methods,
    registry.clone(),
    Permissive,
    authorizer,
    SessionConfig::default(),
    drop,
  );
  let client = runtime.block_on(connect(&endpoint, &registry));
  (runtime, client, ticks)
}

/// `["hello"]` in CBOR.
const HELLO_ARGUMENT: &[u8] = &[0x81, 0x65, b'h', b'e', b'l', b'l', b'o'];

fn session_loopback_call(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = loopback();
  let received = runtime.block_on(client.call("bench/echo", HELLO_ARGUMENT, None));
  let [(_, RESULT, data)] = received.as_slice() else {
    panic!("{received:?}");
  };
  assert_eq!(data, &HELLO_ARGUMENT[1..]);
  c.bench_function("session/loopback/call", |b| {
    b.iter(|| runtime.block_on(client.call("bench/echo", black_box(HELLO_ARGUMENT), None)));
  });
}

/// Measures a handler that reads its caller's user ID and its own session's group membership.
fn session_loopback_caller(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let room = GroupName::parse("room:42").expect("a valid group");
  let group = room.clone();
  let caller = Handler::with_context(0, move |context: HandlerContext, _| {
    let user = context.principal().user().expect("an authenticated caller");
    ready(Ok(Value::Array(vec![
      Value::Text(user.to_owned()),
      Value::Bool(context.is_in_group(&group)),
    ])))
  });
  let mut methods = Services::new();
  register_server_method(&mut methods, "bench/caller", MethodEntry::call(caller)).expect("a new name");
  let methods = Arc::new(methods);
  let endpoint = endpoint(
    "/rt",
    Arc::clone(&methods),
    registry.clone(),
    TestUser::Fixed(Principal::for_user("bench-user")),
  );
  let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
  let mut client = runtime.block_on(connect(&endpoint, &registry));
  assert_eq!(context.add_to_group(&client.id, &room), Ok(true));
  let received = runtime.block_on(client.call("bench/caller", &[0x80], None));
  let [(2, RESULT, data)] = received.as_slice() else {
    panic!("{received:?}");
  };
  assert_eq!(data, b"\x82\x6abench-user\xf5");
  c.bench_function("session/loopback/caller", |b| {
    b.iter(|| runtime.block_on(client.call("bench/caller", black_box(&[0x80]), None)));
  });
}

struct Deny;

impl Authorizer for Deny {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    false
  }
}

struct PanickingAuthorizer;

impl Authorizer for PanickingAuthorizer {
  async fn authorize(&self, _: &Principal, method: &MethodName) -> bool {
    if method.as_str() == "bench/tick" {
      return true;
    }
    panic!("benchmark panic")
  }
}

fn call_refusal_bench(c: &mut Criterion, name: &str, method: &str, authorizer: impl Authorizer + 'static, status: i128) {
  let (runtime, mut client, _ticks) = loopback_with(authorizer);
  let reply = runtime.block_on(async {
    client.stream += 2;
    let stream = client.stream;
    client.send(call(stream, method, HELLO_ARGUMENT)).await;
    client.reply(stream).await
  });
  assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(status)));
  assert_eq!(value_at(&reply.header, 45), Some(&ciborium::Value::Bool(true)));
  c.bench_function(name, |b| {
    b.iter(|| runtime.block_on(client.call(method, black_box(HELLO_ARGUMENT), None)));
  });
}

fn missing_with_detail() -> Handler {
  Handler::fallible(0, |_| async {
    let code = ErrorStatus::try_from(StatusCode::NotFound).expect("an error status");
    Err(StatusError::new(code, "missing").with_detail(Value::Unsigned(42)).into())
  })
}

#[derive(pavia_contract::Contract, ServiceError)]
enum DeclaredError {
  #[service_error(status = NotFound, msg = "missing")]
  Missing,
  #[service_error(status = InvalidArgument, msg = "maximum {max}")]
  TooLong { max: u32 },
}

#[service(rename = "bench")]
trait Declared {
  async fn declared(&self, long: bool) -> Result<(), DeclaredError>;
}

struct Reject;

impl Declared for Reject {
  async fn declared(&self, long: bool) -> Result<(), DeclaredError> {
    if long {
      return Err(DeclaredError::TooLong { max: 2000 });
    }
    Err(DeclaredError::Missing)
  }
}

fn typed_loopback(codec: Codec) -> (Runtime, Client, mpsc::UnboundedReceiver<Value>) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let mut methods = Services::new();
  methods.add(DeclaredService::new(Reject)).expect("a declared error");
  let entry = MethodEntry::call(echo()).param::<u64>("number").returns::<u64>();
  register_typed(&mut methods, "bench/echo", entry).expect("a typed echo");
  let fail = missing_with_detail();
  register_typed(&mut methods, "bench/fail", MethodEntry::call(fail).error::<u64>()).expect("a typed detail");
  let (ticked, ticks) = mpsc::unbounded_channel();
  let tick = Handler::new(1, move |mut args| {
    ticked.send(args.remove(0)).expect("the receiver is open");
    async { Value::Null }
  });
  register_typed(&mut methods, "bench/tick", MethodEntry::notify(tick).param::<u64>("number")).expect("a typed tick");
  let (client, _) = stream_client(&runtime, Arc::new(methods), codec);
  (runtime, client, ticks)
}

fn stream_client(runtime: &Runtime, methods: Arc<Services>, codec: Codec) -> (Client, Registry) {
  client_with_hello(runtime, methods, codec, hello_streams_for(codec))
}

fn client_with_hello(runtime: &Runtime, methods: Arc<Services>, codec: Codec, hello: Vec<u8>) -> (Client, Registry) {
  let registry = session_registry();
  let mut config = SessionConfig::default();
  config.codecs = vec![codec];
  let endpoint = endpoint_with("/rt", methods, registry.clone(), Permissive, AllowAll, config, drop);
  let client = runtime.block_on(connect_with(&endpoint, &registry, hello));
  (client, registry)
}

fn session_loopback_typed_call(c: &mut Criterion) {
  for (codec, args, expected) in [
    (Codec::Cbor, &[0x81, 0x18, 42][..], &[0x18, 42][..]),
    (Codec::Json, &br#"["42"]"#[..], &br#""42""#[..]),
  ] {
    let (runtime, mut client, _ticks) = typed_loopback(codec);
    let received = runtime.block_on(client.call("bench/echo", args, None));
    assert_eq!(received, [(2, RESULT, expected.to_vec())]);
    c.bench_function(&format!("session/loopback/typed_call/{}", codec.name()), |b| {
      b.iter(|| runtime.block_on(client.call("bench/echo", black_box(args), None)));
    });
  }
}

fn declared_error_calls(c: &mut Criterion) {
  for (codec, unit, fields, missing, limit) in [
    (
      Codec::Cbor,
      &[0x81, 0xf4][..],
      &[0x81, 0xf5][..],
      &b"\x67Missing"[..],
      &b"\xa1\x67TooLong\xa1\x63max\x19\x07\xd0"[..],
    ),
    (
      Codec::Json,
      &b"[false]"[..],
      &b"[true]"[..],
      &br#""Missing""#[..],
      &br#"{"TooLong":{"max":2000}}"#[..],
    ),
  ] {
    let (runtime, mut client, _ticks) = typed_loopback(codec);
    for (args, status, message, detail) in [(unit, 5, "missing", missing), (fields, 3, "maximum 2000", limit)] {
      client.stream += 2;
      let stream = client.stream;
      runtime.block_on(client.send(call(stream, "bench/declared", args)));
      let reply = runtime.block_on(client.reply(stream));
      assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(status)));
      assert_eq!(value_at(&reply.header, 7).and_then(ciborium::Value::as_text), Some(message));
      assert_eq!(reply.data, detail);
      assert_eq!(value_at(&reply.header, 45), None);
    }
    c.bench_function(&format!("session/loopback/declared_error_calls/{}", codec.name()), |b| {
      b.iter(|| {
        runtime.block_on(async {
          client.call("bench/declared", black_box(unit), None).await;
          client.call("bench/declared", black_box(fields), None).await
        })
      });
    });
  }
}

fn session_loopback_typed_call_error(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = typed_loopback(Codec::Json);
  let received = runtime.block_on(client.call("bench/fail", b"[]", None));
  assert_eq!(received, [(2, ERROR, br#""42""#.to_vec())]);
  c.bench_function("session/loopback/typed_call_error", |b| {
    b.iter(|| runtime.block_on(client.call("bench/fail", black_box(b"[]"), None)));
  });
}

fn session_loopback_typed_client_notify(c: &mut Criterion) {
  let (runtime, mut client, mut ticks) = typed_loopback(Codec::Json);
  let mut notify = || {
    runtime.block_on(async {
      client.send(client_notification("bench/tick", black_box(br#"["42"]"#))).await;
      ticks.recv().await.expect("the notification handler runs")
    })
  };
  assert_eq!(notify(), Value::Unsigned(42));
  c.bench_function("session/loopback/typed_client_notify", |b| b.iter(&mut notify));
}

fn session_loopback_call_unknown(c: &mut Criterion) {
  call_refusal_bench(c, "session/loopback/call_unknown", "bench/unknown", AllowAll, 12);
}

fn session_loopback_call_denied(c: &mut Criterion) {
  call_refusal_bench(c, "session/loopback/call_denied", "bench/echo", Deny, 16);
}

fn session_loopback_call_authorizer_panic(c: &mut Criterion) {
  with_silent_panics(|| {
    call_refusal_bench(
      c,
      "session/loopback/call_authorizer_panic",
      "bench/echo",
      PanickingAuthorizer,
      13,
    );
  });
}

async fn call_deadline_round(client: &mut Client, deadline: u64) -> Reply {
  client.stream += 2;
  let stream = client.stream;
  client
    .send(call_frame(stream, "bench/wait", 0, black_box(&[0x80]), Some(deadline)))
    .await;
  client.reply(stream).await
}

fn session_loopback_call_deadline(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = loopback();
  let reply = runtime.block_on(call_deadline_round(&mut client, 0));
  assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(4)));
  let received = runtime.block_on(client.call("bench/echo", HELLO_ARGUMENT, None));
  assert!(matches!(received.as_slice(), [(_, RESULT, _)]));
  c.bench_function("session/loopback/call_deadline", |b| {
    b.iter(|| runtime.block_on(call_deadline_round(&mut client, 0)));
  });
}

struct PanicOnDrop<'a>(&'a AtomicBool);

impl Drop for PanicOnDrop<'_> {
  fn drop(&mut self) {
    self.0.store(true, Ordering::Relaxed);
    panic!("benchmark panic")
  }
}

struct PendingAuthorizer(Arc<AtomicBool>);

impl Authorizer for PendingAuthorizer {
  async fn authorize(&self, _: &Principal, _: &MethodName) -> bool {
    let _guard = PanicOnDrop(&self.0);
    std::future::pending().await
  }
}

fn session_loopback_call_deadline_drop_panic(c: &mut Criterion) {
  with_silent_panics(|| {
    let dropped = Arc::new(AtomicBool::new(false));
    let (runtime, mut client, _ticks) = loopback_with(PendingAuthorizer(Arc::clone(&dropped)));
    runtime.block_on(async { tokio::time::pause() });
    let reply = runtime.block_on(call_deadline_round(&mut client, 10));
    assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(4)));
    assert!(dropped.load(Ordering::Relaxed), "deadline dropped the pending authorizer");
    c.bench_function("session/loopback/call_deadline_drop_panic", |b| {
      b.iter(|| runtime.block_on(call_deadline_round(&mut client, 10)));
    });
  });
}

fn with_silent_panics(run: impl FnOnce()) {
  let original = Arc::new(std::panic::take_hook());
  let forward = Arc::clone(&original);
  std::panic::set_hook(Box::new(move |info| {
    if info.payload_as_str() != Some("benchmark panic") {
      forward(info);
    }
  }));
  let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
  drop(std::panic::take_hook());
  std::panic::set_hook(Arc::into_inner(original).expect("the forwarding hook was dropped"));
  if let Err(payload) = result {
    std::panic::resume_unwind(payload);
  }
}

fn session_loopback_panic_call(c: &mut Criterion) {
  with_silent_panics(|| {
    let (runtime, mut client, _ticks) = loopback();
    let reply = runtime.block_on(async {
      client.stream += 2;
      let stream = client.stream;
      client.send(call(stream, "bench/crash", &[0x80])).await;
      client.reply(stream).await
    });
    assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(13)));
    c.bench_function("session/loopback/panic_call", |b| {
      b.iter(|| runtime.block_on(client.call("bench/crash", black_box(&[0x80]), None)));
    });
  });
}

#[derive(Debug, thiserror::Error)]
#[error("loading failed")]
struct LoadFailed(#[source] std::io::Error);

#[derive(Debug)]
struct DisplayPanic;

impl std::fmt::Display for DisplayPanic {
  fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    panic!("benchmark panic")
  }
}

impl std::error::Error for DisplayPanic {}

fn session_loopback_failed_answers(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let mut methods = Services::new();
  let failure = Handler::fallible(0, |_| async { Err(HandlerError::unexpected(DisplayPanic)) });
  let deep = Handler::new(0, |_| async {
    (0..17).fold(Value::Null, |value, _| Value::Array(vec![value]))
  });
  let status = missing_with_detail();
  for (method, entry) in [
    ("bench/display", MethodEntry::call(failure)),
    ("bench/deep", MethodEntry::call(deep)),
    ("bench/detail", MethodEntry::call(status).error::<u64>()),
  ] {
    register_server_method(&mut methods, method, entry).expect("a new name");
  }
  let mut config = SessionConfig::default();
  config.disclose_internal_errors = true;
  let registry = session_registry();
  let endpoint = endpoint_with("/rt", Arc::new(methods), registry.clone(), Permissive, AllowAll, config, drop);
  let fresh = || runtime.block_on(connect(&endpoint, &registry));
  let check = |method: &str, code: i128, message: &str, data: &[u8]| {
    let mut client = fresh();
    let reply = runtime.block_on(async {
      client.send(call(2, method, &[0x80])).await;
      client.reply(2).await
    });
    assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(code)));
    assert_eq!(value_at(&reply.header, 7).and_then(ciborium::Value::as_text), Some(message));
    assert_eq!(reply.data, data);
    assert_eq!(value_at(&reply.header, 45), None);
  };
  with_silent_panics(|| {
    let subscriber = tracing_subscriber::fmt().with_writer(std::io::sink).finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    check("bench/display", 13, "the error panicked while formatted", &[]);
    c.bench_function("session/loopback/log_display_panic_call", |b| {
      b.iter_batched_ref(
        fresh,
        |client| runtime.block_on(client.call("bench/display", black_box(&[0x80]), None)),
        BatchSize::PerIteration,
      );
    });
  });
  check("bench/deep", 13, &EncodeError::TooDeep.to_string(), &[]);
  check("bench/detail", 5, "missing", &[0x18, 42]);
  for (name, method) in [
    ("session/loopback/unencodable_result", "bench/deep"),
    ("session/loopback/status_detail", "bench/detail"),
  ] {
    let mut client = fresh();
    c.bench_function(name, |b| {
      b.iter(|| runtime.block_on(client.call(method, black_box(&[0x80]), None)));
    });
  }
}

fn log_notification_status(c: &mut Criterion) {
  use tracing_subscriber::fmt::MakeWriter;

  static LOG: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
  const LIMIT: usize = SessionConfig::MAX_INTERNAL_ERROR_MESSAGE;
  for (case, content) in [("long", "x".repeat(LIMIT)), ("controls", "\n\u{1b}".repeat(LIMIT / 2))] {
    let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
    let (mut methods, mut ticks) = declared_methods();
    let entries = Arc::get_mut(&mut methods).expect("the registry is still private");
    let code = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
    let message = format!("{content}private tail");
    let handler = Handler::fallible(0, move |_| {
      let status = StatusError::new(code, message.clone()).without_detail();
      async move { Err(status.into()) }
    });
    register_server_method(entries, "bench/status", MethodEntry::notify(handler)).expect("a new name");
    let (mut client, _) = stream_client(&runtime, methods, Codec::Cbor);
    let mut notify = || {
      runtime.block_on(async {
        client.send(client_notification("bench/status", black_box(&[0x80]))).await;
        client_notify_round(&mut client, &mut ticks).await;
      });
    };
    let capture = tracing_subscriber::fmt()
      .with_ansi(false)
      .with_writer(|| LOG.make_writer())
      .finish();
    tracing::subscriber::with_default(capture, &mut notify);
    let text = String::from_utf8(std::mem::take(&mut *LOG.lock().unwrap())).unwrap();
    assert!(text.contains("bench/status"));
    assert!(text.contains("code=InvalidArgument"));
    assert!(text.contains(&format!("{}…", pavia_contract::manifest::escaped(&content))));
    assert!(!text.contains("private tail"));
    let sink = tracing_subscriber::fmt().with_writer(std::io::sink).finish();
    let _guard = tracing::subscriber::set_default(sink);
    c.bench_function(&format!("session/loopback/log_status_notify/{case}"), |b| b.iter(&mut notify));
  }
}

fn session_loopback_log_unexpected(c: &mut Criterion) {
  let subscriber = tracing_subscriber::fmt().with_writer(std::io::sink).finish();
  let _guard = tracing::subscriber::set_default(subscriber);
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let (mut methods, mut ticks) = declared_methods();
  let entries = Arc::get_mut(&mut methods).expect("the registry is still private");
  let failure = Handler::fallible(0, |_| async {
    Err(HandlerError::unexpected(LoadFailed(std::io::Error::other(
      "disk\nfull\u{1b}",
    ))))
  });
  register_server_method(entries, "bench/fail", MethodEntry::call(failure.clone())).expect("a new name");
  register_server_method(entries, "bench/fail_notify", MethodEntry::notify(failure)).expect("a new name");
  let registry = session_registry();
  let endpoint = endpoint("/rt", methods, registry.clone(), Permissive);
  let fresh = || runtime.block_on(connect(&endpoint, &registry));
  c.bench_function("session/loopback/log_unexpected_call", |b| {
    b.iter_batched_ref(
      fresh,
      |client| {
        runtime.block_on(async {
          client.send(call(2, "bench/fail", black_box(&[0x80]))).await;
          let reply = client.reply(2).await;
          assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(13)));
        });
      },
      BatchSize::PerIteration,
    );
  });
  c.bench_function("session/loopback/log_unexpected_notify", |b| {
    b.iter_batched_ref(
      fresh,
      |client| {
        runtime.block_on(async {
          client
            .send(client_notification("bench/fail_notify", black_box(&[0x80])))
            .await;
          client_notify_round(client, &mut ticks).await;
        });
      },
      BatchSize::PerIteration,
    );
  });
}

fn server_call_bench(c: &mut Criterion, name: &str, answer: &Answer, expected: &[u8]) {
  let (runtime, mut client, _ticks) = loopback();
  let received = runtime.block_on(client.call("bench/confirm", &[0x80], Some(answer)));
  let [(1, CALL, arguments), (2, RESULT, data)] = received.as_slice() else {
    panic!("{received:?}");
  };
  assert_eq!((arguments.as_slice(), data.as_slice()), (&[0x80][..], expected));
  c.bench_function(name, |b| {
    b.iter(|| runtime.block_on(client.call("bench/confirm", black_box(&[0x80]), Some(answer))));
  });
}

fn session_loopback_server_call(c: &mut Criterion) {
  let result = Answer {
    frame_type: RESULT,
    header: Vec::new(),
    data: vec![0xf5],
  };
  server_call_bench(c, "session/loopback/server_call", &result, &[0xf5]);
  let error = Answer {
    frame_type: ERROR,
    header: vec![0xa2, 0x06, 0x0c, 0x07, 0x62, b'n', b'o'],
    data: Vec::new(),
  };
  server_call_bench(c, "session/loopback/server_call_error", &error, &[0x0c]);
}

/// Calls `bench/notify` and returns its NOTIFY and its RESULT, by stream: nothing orders the two
/// (§8.9), so the NOTIFY may come after the RESULT.
async fn notify_round(client: &mut Client) -> Vec<(u64, u8, Vec<u8>)> {
  let mut received = client.call("bench/notify", black_box(&[0x80]), None).await;
  if received.len() < 2 {
    received.push(client.next().await);
  }
  received.sort_by_key(|(stream, ..)| *stream);
  received
}

fn session_loopback_notify(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = loopback();
  let received = runtime.block_on(notify_round(&mut client));
  let [(0, NOTIFY, notified), (2, RESULT, queued)] = received.as_slice() else {
    panic!("{received:?}");
  };
  assert_eq!((notified.as_slice(), queued.as_slice()), (&[0x81, 0x18, 50][..], &[0xf5][..]));
  c.bench_function("session/loopback/notify", |b| {
    b.iter(|| runtime.block_on(notify_round(&mut client)));
  });
}

/// `[70]` in CBOR, the arguments of `ui/progress`.
const PROGRESS: &[u8] = &[0x81, 0x18, 70];

/// Sends a NOTIFY of `ui/progress` through the session's handle and returns what the client gets.
async fn raw_notify_round(client: &mut Client) -> (u64, u8, Vec<u8>) {
  let notify = Command::Notify {
    method: "ui/progress".to_owned(),
    data: Bytes::from_static(black_box(PROGRESS)),
  };
  client.handle.send(notify).await.expect("the session runs");
  client.next().await
}

fn session_loopback_raw_notify(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = loopback();
  let (stream, frame_type, data) = runtime.block_on(raw_notify_round(&mut client));
  assert_eq!((stream, frame_type, data.as_slice()), (0, NOTIFY, PROGRESS));
  c.bench_function("session/loopback/raw_notify", |b| {
    b.iter(|| runtime.block_on(raw_notify_round(&mut client)));
  });
}

/// NOTIFY of `method` from the client, on the control stream (§9.1).
fn client_notification(method: &str, data: &[u8]) -> Vec<u8> {
  let mut header = vec![0xa1, 0x02, 0x60 + u8::try_from(method.len()).expect("a short name")];
  header.extend(method.as_bytes());
  frame(0, NOTIFY, &header, data)
}

/// Sends a NOTIFY of `bench/tick` and waits until its handler has run.
async fn client_notify_round(client: &mut Client, ticks: &mut mpsc::UnboundedReceiver<()>) {
  client.send(client_notification("bench/tick", black_box(&[0x80]))).await;
  ticks.recv().await.expect("the notification handler runs");
}

fn session_loopback_client_notify(c: &mut Criterion) {
  let (runtime, mut client, mut ticks) = loopback();
  runtime.block_on(client_notify_round(&mut client, &mut ticks));
  assert!(ticks.try_recv().is_err(), "one NOTIFY runs its handler once");
  c.bench_function("session/loopback/client_notify", |b| {
    b.iter(|| runtime.block_on(client_notify_round(&mut client, &mut ticks)));
  });
}

async fn panic_notify_round(client: &mut Client, ticks: &mut mpsc::UnboundedReceiver<()>) {
  client.send(client_notification("bench/panic", black_box(&[0x80]))).await;
  client_notify_round(client, ticks).await;
}

fn session_loopback_panic_notify(c: &mut Criterion) {
  notify_panic_bench(c, "session/loopback/panic_notify", AllowAll);
}

fn session_loopback_notify_authorizer_panic(c: &mut Criterion) {
  notify_panic_bench(c, "session/loopback/notify_authorizer_panic", PanickingAuthorizer);
}

fn notify_panic_bench(c: &mut Criterion, name: &str, authorizer: impl Authorizer + 'static) {
  with_silent_panics(|| {
    let (runtime, mut client, mut ticks) = loopback_with(authorizer);
    runtime.block_on(panic_notify_round(&mut client, &mut ticks));
    assert!(ticks.try_recv().is_err(), "only the following tick ran");
    c.bench_function(name, |b| {
      b.iter(|| runtime.block_on(panic_notify_round(&mut client, &mut ticks)));
    });
  });
}

/// How many items the server-stream benchmark's handler sends before END.
const ITEMS: u64 = 8;

struct ServerStreamCase {
  register: Register,
  json_item: Option<fn(u64) -> Vec<u8>>,
}

fn session_loopback_server_stream(c: &mut Criterion) {
  let plain = ServerStreamCase {
    register: register_server_method,
    json_item: None,
  };
  let typed = ServerStreamCase {
    register: register_typed,
    json_item: Some(|item| format!(r#""{item}""#).into_bytes()),
  };
  server_stream_bench(c, "session/loopback/server_stream", plain);
  server_stream_bench(c, "session/loopback/typed_server_stream", typed);
}

fn server_stream_bench(c: &mut Criterion, name: &str, ServerStreamCase { register, json_item }: ServerStreamCase) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let mut methods = Services::new();
  let counting = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
    for item in 0..ITEMS {
      yields.send(Value::Unsigned(item)).await?;
    }
    Ok(())
  });
  register(
    &mut methods,
    "bench/count",
    MethodEntry::call(counting).with_shape(Shape::ServerStream).yields::<u64>(),
  )
  .expect("a new name");
  let methods = Arc::new(methods);
  if let Some(json_item) = json_item {
    let (mut client, registry) = stream_client(&runtime, Arc::clone(&methods), Codec::Json);
    let received = runtime.block_on(client.stream_with("bench/count", b"[]"));
    let mut expected: Vec<_> = (0..ITEMS).map(|item| (2, ITEM, json_item(item))).collect();
    expected.push((2, END, Vec::new()));
    assert_eq!(received, expected, "typed u64 items are decimal JSON strings");
    runtime.block_on(client.close(&registry));
  }
  let registry = session_registry();
  let endpoint = endpoint("/rt", methods, registry.clone(), Permissive);
  let mut client = runtime.block_on(connect_with(&endpoint, &registry, hello_streams()));
  let received = runtime.block_on(client.stream("bench/count"));
  let frames: Vec<(u8, Vec<u8>)> = received.into_iter().map(|(_, frame_type, data)| (frame_type, data)).collect();
  let mut expected: Vec<(u8, Vec<u8>)> = (0..ITEMS)
    .map(|item| (ITEM, vec![u8::try_from(item).expect("below 24")]))
    .collect();
  expected.push((END, Vec::new()));
  assert_eq!(frames, expected, "8 ITEMs, then END");
  c.bench_function(name, |b| {
    b.iter(|| runtime.block_on(client.stream(black_box("bench/count"))));
  });
}

/// The CBOR byte string of 16,381 bytes a credited item carries: 16,384 data bytes.
const SIXTEEN_KIB: usize = 16_381;

fn session_loopback_server_stream_credit(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let mut methods = Services::new();
  let large = Handler::server_stream(0, |_, mut yields: Yields, _| async move {
    for _ in 0..ITEMS {
      yields.send(Value::Bytes(vec![0; SIXTEEN_KIB])).await?;
    }
    Ok(())
  });
  register_server_method(
    &mut methods,
    "bench/large",
    MethodEntry::call(large).with_shape(Shape::ServerStream).yields::<Vec<u8>>(),
  )
  .expect("a new name");
  let registry = session_registry();
  let endpoint = endpoint("/rt", Arc::new(methods), registry.clone(), Permissive);
  let mut client = runtime.block_on(connect_with(&endpoint, &registry, hello_streams_64_kib()));
  let received = runtime.block_on(client.credited_stream("bench/large"));
  let frames: Vec<(u8, usize)> = received
    .into_iter()
    .map(|(_, frame_type, data)| (frame_type, data.len()))
    .collect();
  let mut expected: Vec<(u8, usize)> = (0..ITEMS).map(|_| (ITEM, 16_384)).collect();
  expected.push((END, 0));
  assert_eq!(frames, expected, "8 ITEMs of 16 KiB, then END");
  c.bench_function("session/loopback/server_stream_credit", |b| {
    b.iter(|| runtime.block_on(client.credited_stream(black_box("bench/large"))));
  });
}

/// What a client-stream call was answered with: the answer's type, header and data.
struct Reply {
  frame_type: u8,
  header: ciborium::Value,
  data: Vec<u8>,
}

impl Reply {
  fn status(&self) -> Option<i128> {
    integer_at(&self.header, 6)
  }
}

fn value_at(header: &ciborium::Value, key: i128) -> Option<&ciborium::Value> {
  let entries = header.as_map()?;
  let (_, value) = entries
    .iter()
    .find(|(name, _)| name.as_integer().map(i128::from) == Some(key))?;
  Some(value)
}

/// The integer a header map holds under `key`.
fn integer_at(header: &ciborium::Value, key: i128) -> Option<i128> {
  value_at(header, key)?.as_integer().map(i128::from)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
  /// The next frame of the server with its header decoded, answering PINGs.
  async fn read(&mut self) -> (u64, u8, ciborium::Value, Vec<u8>) {
    loop {
      let Some(Ok(Message::Binary(message))) = self.socket.next().await else {
        panic!("the session ended");
      };
      let (stream, frame_type, header, data) = split(&message);
      if frame_type == PING {
        self.send(frame(0, PONG, &[], data)).await;
        continue;
      }
      let header = if header.is_empty() {
        ciborium::Value::Null
      } else {
        ciborium::from_reader(header).expect("a CBOR header")
      };
      return (stream, frame_type, header, data.to_vec());
    }
  }

  /// Reads CREDIT frames of `stream` until they add up to `bytes`.
  async fn await_credit(&mut self, stream: u64, bytes: u64) {
    let mut credited = 0;
    while credited < bytes {
      let (from, frame_type, header, _) = self.read().await;
      assert_eq!((from, frame_type), (stream, CREDIT), "only CREDIT until the items are taken");
      credited += u64::try_from(integer_at(&header, 25).expect("a credit")).expect("a small credit");
    }
    assert_eq!(credited, bytes, "the items earn exactly their length back");
  }

  /// The frames of `stream` up to its RESULT or ERROR, skipping the CREDIT before it.
  async fn reply(&mut self, stream: u64) -> Reply {
    loop {
      let (from, frame_type, header, data) = self.read().await;
      assert_eq!(from, stream, "only this call is open");
      match frame_type {
        CREDIT => {}
        RESULT | ERROR => {
          return Reply {
            frame_type,
            header,
            data,
          };
        }
        other => panic!("frame type {other:#x} on a client-stream call"),
      }
    }
  }

  /// Opens a client-stream call of `method` with the CBOR arguments `args`, sends `items` and, when
  /// `end`, END behind them, in one message, and returns its stream.
  async fn upload(&mut self, method: &str, args: &[u8], items: &[&[u8]], end: bool) -> u64 {
    self.stream += 2;
    let stream = self.stream;
    let mut message = shaped_call(stream, method, 0x02, args);
    for data in items {
      message.extend(frame(stream, ITEM, &[], data));
    }
    if end {
      message.extend(frame(stream, END, &[], &[]));
    }
    self.send(message).await;
    stream
  }
}

/// How many items the client-stream benchmarks send.
const UPLOADED: usize = 64;

/// A current-thread runtime and a client, granted `streams` through `hello`, of a registry with
/// the client-stream methods `bench/upload` (counts the items), `bench/at_most` (takes at most its
/// argument's items, then fails OUT_OF_RANGE), `bench/hold` (takes nothing and never returns) and
/// `bench/large` (the same counter, which polls its
/// first `next()` once and reports on the returned receiver whether it was left waiting, with its
/// request sent and nothing yet to take, before it waits on it).
fn client_stream_loopback(hello: Vec<u8>) -> (Runtime, Client, mpsc::UnboundedReceiver<bool>) {
  client_stream_with(hello, register_server_method)
}

fn client_stream_with(hello: Vec<u8>, register: Register) -> (Runtime, Client, mpsc::UnboundedReceiver<bool>) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let mut methods = Services::new();
  let counting = |handler: Handler| {
    MethodEntry::call(handler)
      .with_shape(Shape::ClientStream)
      .accepts::<u64>()
      .returns::<u64>()
  };
  let upload = Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    let mut count = 0;
    while accepts.next().await?.is_some() {
      count += 1;
    }
    Ok(Value::Unsigned(count))
  });
  let at_most = Handler::client_stream(1, |_, mut accepts: Accepts, arguments| async move {
    let Some(Value::Unsigned(max)) = arguments.first() else {
      return Err(HandlerError::unexpected("max is not a number"));
    };
    let mut count = 0;
    while accepts.next().await?.is_some() {
      if count == *max {
        let code = ErrorStatus::try_from(StatusCode::OutOfRange).expect("a status an error carries");
        return Err(StatusError::new(code, "more items than allowed").without_detail().into());
      }
      count += 1;
    }
    Ok(Value::Unsigned(count))
  });
  register(&mut methods, "bench/upload", counting(upload)).expect("a new name");
  let (waits, waiting) = mpsc::unbounded_channel();
  let large = Handler::client_stream(0, move |_, mut accepts: Accepts, _| {
    let waits = waits.clone();
    async move {
      let first = {
        let mut next = pin!(accepts.next());
        let polled = poll_fn(|context| Poll::Ready(next.as_mut().poll(context))).await;
        let _ = waits.send(polled.is_pending());
        match polled {
          Poll::Ready(item) => item,
          Poll::Pending => next.await,
        }
      }?;
      let mut count = u64::from(first.is_some());
      while accepts.next().await?.is_some() {
        count += 1;
      }
      Ok(Value::Unsigned(count))
    }
  });
  register_server_method(&mut methods, "bench/large", counting(large)).expect("a new name");
  register_server_method(&mut methods, "bench/at_most", counting(at_most).param::<u64>("max")).expect("a new name");
  let hold = Handler::client_stream(0, |_, accepts: Accepts, _| async move {
    let held = accepts;
    std::future::pending::<Result<Value, HandlerError<Value>>>()
      .await
      .inspect(|_| drop(held))
  });
  register_server_method(&mut methods, "bench/hold", counting(hold)).expect("a new name");
  let registry = session_registry();
  let endpoint = endpoint("/rt", Arc::new(methods), registry.clone(), Permissive);
  let client = runtime.block_on(connect_with(&endpoint, &registry, hello));
  (runtime, client, waiting)
}

async fn client_stream_round(client: &mut Client) -> Reply {
  let items = vec![&[0x00][..]; UPLOADED];
  let stream = client.upload("bench/upload", black_box(&[0x80]), &items, true).await;
  client.reply(stream).await
}

struct ClientStreamCase {
  register: Register,
  invalid_item: Option<(u8, i128)>,
}

fn session_loopback_client_stream(c: &mut Criterion) {
  let plain = ClientStreamCase {
    register: register_server_method,
    invalid_item: None,
  };
  let typed = ClientStreamCase {
    register: register_typed,
    invalid_item: Some((0xf5, 3)),
  };
  client_stream_bench(c, "session/loopback/client_stream", plain);
  client_stream_bench(c, "session/loopback/typed_client_stream", typed);
}

fn client_stream_bench(c: &mut Criterion, name: &str, ClientStreamCase { register, invalid_item }: ClientStreamCase) {
  let (runtime, mut client, _) = client_stream_with(hello_streams(), register);
  if let Some((item, code)) = invalid_item {
    let stream = runtime.block_on(client.upload("bench/upload", &[0x80], &[&[item]], true));
    let reply = runtime.block_on(client.reply(stream));
    assert_eq!(
      (reply.frame_type, reply.status()),
      (ERROR, Some(code)),
      "a boolean is not a u64"
    );
  }
  let reply = runtime.block_on(client_stream_round(&mut client));
  assert_eq!(
    (reply.frame_type, reply.data.as_slice()),
    (RESULT, &[0x18, 64][..]),
    "RESULT 64"
  );
  c.bench_function(name, |b| {
    b.iter(|| runtime.block_on(client_stream_round(&mut client)));
  });
}

/// The CBOR byte string of 16,381 bytes: an item of 16,384 data bytes.
fn large_item() -> Vec<u8> {
  let mut item = vec![0x59, 0x3f, 0xfd];
  item.extend(vec![0; SIXTEEN_KIB]);
  item
}

/// One upload of eight 16 KiB items to `bench/large` at a 64 KiB window. The items go out only once
/// the handler reported that its first `next()` was left waiting, and a PING has come back as PONG,
/// so the session has handled the handler's request before the first ITEM arrives and fills the
/// waiting slot on `Output::Readable`. Returns whether the handler was waiting, and the reply.
async fn client_stream_credit_round(
  client: &mut Client,
  waiting: &mut mpsc::UnboundedReceiver<bool>,
  item: &[u8],
) -> (bool, Reply) {
  let items = vec![item; 4];
  let stream = client.upload("bench/large", black_box(&[0x80]), &[], false).await;
  let waited = waiting.recv().await.expect("the handler reports its first next()");
  client.send(frame(0, PING, &[], &[0; 8])).await;
  let (from, frame_type, _, _) = client.read().await;
  assert_eq!((from, frame_type), (0, PONG), "the PING comes back before any item is sent");
  client.send(frame_items(stream, &items, false)).await;
  client.await_credit(stream, 4 * 16_384).await;
  client.send(frame_items(stream, &items, true)).await;
  (waited, client.reply(stream).await)
}

/// ITEMs of `items` on `stream`, and END behind them when `end`, as one message.
fn frame_items(stream: u64, items: &[&[u8]], end: bool) -> Vec<u8> {
  let mut message = Vec::new();
  for data in items {
    message.extend(frame(stream, ITEM, &[], data));
  }
  if end {
    message.extend(frame(stream, END, &[], &[]));
  }
  message
}

fn session_loopback_client_stream_credit(c: &mut Criterion) {
  let (runtime, mut client, mut waiting) = client_stream_loopback(hello_streams_64_kib());
  let item = large_item();
  let (waited, reply) = runtime.block_on(client_stream_credit_round(&mut client, &mut waiting, &item));
  assert!(waited, "the handler waits for its first item before any is sent");
  assert_eq!((reply.frame_type, reply.data.as_slice()), (RESULT, &[0x08][..]), "RESULT 8");
  c.bench_function("session/loopback/client_stream_credit", |b| {
    b.iter(|| runtime.block_on(client_stream_credit_round(&mut client, &mut waiting, black_box(&item))));
  });
}

async fn client_stream_early_round(client: &mut Client) -> Reply {
  let items = vec![&[0x00][..]; UPLOADED];
  let stream = client.upload("bench/at_most", black_box(&[0x81, 0x04]), &items, true).await;
  client.reply(stream).await
}

fn session_loopback_client_stream_early(c: &mut Criterion) {
  let (runtime, mut client, _) = client_stream_loopback(hello_streams());
  let reply = runtime.block_on(client_stream_early_round(&mut client));
  assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(11)), "ERROR OUT_OF_RANGE");
  let reply = runtime.block_on(client_stream_round(&mut client));
  assert_eq!(reply.frame_type, RESULT, "the session serves the next call");
  c.bench_function("session/loopback/client_stream_early", |b| {
    b.iter(|| runtime.block_on(client_stream_early_round(&mut client)));
  });
}

async fn client_stream_undecodable_round(client: &mut Client) -> Reply {
  let stream = client.upload("bench/upload", black_box(&[0x80]), &[&[0xff]], false).await;
  client.reply(stream).await
}

fn session_loopback_client_stream_undecodable(c: &mut Criterion) {
  let (runtime, mut client, _) = client_stream_loopback(hello_streams());
  let reply = runtime.block_on(client_stream_undecodable_round(&mut client));
  assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(3)), "ERROR INVALID_ARGUMENT");
  assert_eq!(value_at(&reply.header, 45), None, "the handler ran, so no nx");
  c.bench_function("session/loopback/client_stream_undecodable", |b| {
    b.iter(|| runtime.block_on(client_stream_undecodable_round(&mut client)));
  });
}

async fn client_stream_cancel_round(client: &mut Client) -> Reply {
  let stream = client
    .upload("bench/hold", black_box(&[0x80]), &[&[0x00], &[0x00]], false)
    .await;
  client.send(frame(stream, CANCEL, &[], &[])).await;
  client.reply(stream).await
}

fn session_loopback_client_stream_cancel(c: &mut Criterion) {
  let (runtime, mut client, _) = client_stream_loopback(hello_streams());
  let reply = runtime.block_on(client_stream_cancel_round(&mut client));
  assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(1)), "ERROR CANCELLED");
  let reply = runtime.block_on(client_stream_round(&mut client));
  assert_eq!(reply.frame_type, RESULT, "the session serves the next call");
  c.bench_function("session/loopback/client_stream_cancel", |b| {
    b.iter(|| runtime.block_on(client_stream_cancel_round(&mut client)));
  });
}

/// How many items the bidirectional benchmarks send.
const BIDI_ITEMS: usize = 8;

/// A current-thread runtime and a client, granted `streams`, of a registry with the bidirectional
/// methods `bench/echo` (sends back each item it takes, then returns) and `bench/end_first` (returns
/// at once).
fn bidi_loopback() -> (Runtime, Client) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let endpoint = endpoint("/rt", Arc::new(bidi_methods()), registry.clone(), Permissive);
  let client = runtime.block_on(connect_with(&endpoint, &registry, hello_streams()));
  (runtime, client)
}

/// The registry of the bidirectional methods `bench/echo` and `bench/end_first`.
fn bidi_methods() -> Services {
  let mut methods = Services::new();
  let bidirectional = |handler: Handler| {
    MethodEntry::call(handler)
      .with_shape(Shape::Bidirectional)
      .accepts::<u64>()
      .yields::<u64>()
  };
  let echo = Handler::bidi(0, |_, mut yields: Yields, mut accepts: Accepts, _| async move {
    while let Some(item) = accepts.next().await? {
      yields.send(item).await?;
    }
    Ok(())
  });
  register_server_method(&mut methods, "bench/echo", bidirectional(echo)).expect("a new name");
  let end_first = Handler::bidi(0, |_, _: Yields, _: Accepts, _| async { Ok(()) });
  register_server_method(&mut methods, "bench/end_first", bidirectional(end_first)).expect("a new name");
  methods
}

/// A current-thread runtime and a client, granted `streams`, of the [`bidi_methods`] session that
/// [`Endpoint::serve`] accepted on a loopback TCP listener.
fn bidi_tcp() -> (Runtime, Client<TcpStream>) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let client = runtime.block_on(async {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let address = listener.local_addr().expect("a bound address");
    tokio::spawn(endpoint("/rt", Arc::new(bidi_methods()), registry.clone(), Permissive).serve(listener));
    let stream = TcpStream::connect(address).await.expect("the listener accepts");
    stream.set_nodelay(true).expect("the socket takes the option");
    client_over(stream, &registry, hello_streams()).await
  });
  (runtime, client)
}

/// One bidirectional call to `bench/echo`: each item goes out after the echo of the one before, and
/// END from the caller ends the call after the handler's own END. Returns the echoed items.
async fn bidi_echo_round<S: AsyncRead + AsyncWrite + Unpin>(client: &mut Client<S>) -> usize {
  client.stream += 2;
  let stream = client.stream;
  client.send(shaped_call(stream, "bench/echo", 0x03, black_box(&[0x80]))).await;
  let mut echoed = 0;
  for _ in 0..BIDI_ITEMS {
    client.send(frame(stream, ITEM, &[], &[0x01])).await;
    loop {
      let (from, frame_type, _, _) = client.read().await;
      assert_eq!(from, stream, "only this call is open");
      match frame_type {
        CREDIT => {}
        ITEM => break,
        other => panic!("frame type {other:#x} before the echo"),
      }
    }
    echoed += 1;
  }
  client.send(frame(stream, END, &[], &[])).await;
  let (from, frame_type, _, _) = client.read().await;
  assert_eq!((from, frame_type), (stream, END), "the handler's END follows the caller's");
  echoed
}

fn session_loopback_bidi_echo(c: &mut Criterion) {
  let (runtime, mut client) = bidi_loopback();
  let echoed = runtime.block_on(bidi_echo_round(&mut client));
  assert_eq!(echoed, BIDI_ITEMS, "every item comes back");
  c.bench_function("session/loopback/bidi_echo", |b| {
    b.iter(|| runtime.block_on(bidi_echo_round(&mut client)));
  });
}

fn session_tcp_bidi_echo(c: &mut Criterion) {
  let (runtime, mut client) = bidi_tcp();
  let echoed = runtime.block_on(bidi_echo_round(&mut client));
  assert_eq!(echoed, BIDI_ITEMS, "every item comes back");
  c.bench_function("session/tcp/bidi_echo", |b| {
    b.iter(|| runtime.block_on(bidi_echo_round(&mut client)));
  });
}

/// One bidirectional call to `bench/end_first`: the handler returns at once, the caller then sends
/// its items in one message and reads the CREDIT the session grants for them before it ends.
async fn bidi_end_first_round(client: &mut Client) {
  client.stream += 2;
  let stream = client.stream;
  client
    .send(shaped_call(stream, "bench/end_first", 0x03, black_box(&[0x80])))
    .await;
  let (from, frame_type, _, _) = client.read().await;
  assert_eq!((from, frame_type), (stream, END), "the handler ends at once");
  let items = vec![&[0x01][..]; BIDI_ITEMS];
  client.send(frame_items(stream, &items, false)).await;
  client.await_credit(stream, BIDI_ITEMS as u64).await;
  client.send(frame(stream, END, &[], &[])).await;
}

fn session_loopback_bidi_end_first(c: &mut Criterion) {
  let (runtime, mut client) = bidi_loopback();
  runtime.block_on(bidi_end_first_round(&mut client));
  c.bench_function("session/loopback/bidi_end_first", |b| {
    b.iter(|| runtime.block_on(bidi_end_first_round(&mut client)));
  });
}

fn status_bench<H, F>(c: &mut Criterion, name: &str, endpoint: &Endpoint<H>, request: &str, expected: &str)
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let read_status = || {
    runtime.block_on(async {
      let mut client = endpoint_pipe(endpoint);
      client.write_all(request.as_bytes()).await.expect("the pipe is open");
      let mut status = String::new();
      BufReader::new(client)
        .read_line(&mut status)
        .await
        .expect("an HTTP status line");
      status
    })
  };
  assert_eq!(read_status(), expected);
  c.bench_function(name, |b| b.iter(read_status));
}

fn endpoint_origins(c: &mut Criterion) {
  let entries = [
    "https://app.example",
    "http://127.0.0.1:5173",
    "https://[2001:db8::1]",
    "null",
  ];
  c.bench_function("endpoint/origins/build", |b| {
    b.iter(|| AllowedOrigins::new(black_box(entries)).unwrap());
  });
  let policy = AllowedOrigins::new(entries).unwrap();
  let build = || Endpoint::new(Config::new("/rt", &ValidConfig::default()), |_| async {});
  let shared = build();
  for (name, cloned) in [("unique", false), ("shared", true)] {
    c.bench_function(&format!("endpoint/origins/apply/{name}"), |b| {
      b.iter_batched(
        || (if cloned { shared.clone() } else { build() }, policy.clone()),
        |(endpoint, policy)| endpoint.with_origins(policy),
        BatchSize::PerIteration,
      );
    });
  }
  let development = policy.clone().allow_loopback_for_development();
  let miss = "a".repeat(267);
  for (name, origins, value, expected) in [
    ("case_folded", &policy, "https://APP.Example", true),
    ("default_port", &policy, "https://app.example:443", true),
    ("long_miss", &policy, miss.as_str(), false),
    ("loopback", &development, "http://127.0.0.2:5173", true),
  ] {
    let fields = [value.as_bytes()];
    assert_eq!(origins.allows(fields), expected);
    c.bench_function(&format!("endpoint/origins/{name}"), |b| {
      b.iter(|| origins.allows(black_box(fields)));
    });
  }
}

fn endpoint_loopback_refusals(c: &mut Criterion) {
  let (methods, _ticks) = declared_methods();
  let plain = endpoint("/rt", Arc::clone(&methods), session_registry(), Permissive);
  let mut headers = String::from(concat!(
    "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
    "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    "Sec-WebSocket-Protocol: pavia.1\r\n",
  ));
  let value = "a".repeat(657);
  for index in 0..94 {
    headers.push_str(&format!("x-{index:02}: {value}\r\n"));
  }
  assert_eq!(headers.lines().skip(1).count(), 100);
  status_bench(
    c,
    "endpoint/loopback/headers_100",
    &plain,
    &format!("{headers}\r\n"),
    "HTTP/1.1 101 Switching Protocols\r\n",
  );
  let over = headers.replacen("x-00: ", &format!("x-00: {}", "a".repeat(128)), 1);
  status_bench(
    c,
    "endpoint/loopback/headers_431",
    &plain,
    &format!("{over}\r\n"),
    "HTTP/1.1 431 Request Header Fields Too Large\r\n",
  );
  status_bench(
    c,
    "endpoint/loopback/too_early",
    &plain,
    concat!(
      "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
      "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
      "Sec-WebSocket-Protocol: pavia.1\r\nEarly-Data: 1\r\n\r\n",
    ),
    "HTTP/1.1 425 Too Early\r\n",
  );
  status_bench(
    c,
    "endpoint/loopback/forbidden_origin",
    &plain,
    concat!(
      "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
      "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
      "Sec-WebSocket-Protocol: pavia.1\r\nOrigin: https://foreign.example\r\n\r\n",
    ),
    "HTTP/1.1 403 Forbidden\r\n",
  );
  status_bench(
    c,
    "endpoint/loopback/upgrade_required",
    &plain,
    "GET /rt HTTP/1.1\r\nHost: localhost\r\n\r\n",
    "HTTP/1.1 426 Upgrade Required\r\n",
  );
  status_bench(
    c,
    "endpoint/loopback/contract_path",
    &endpoint("/rt/", methods, session_registry(), Permissive),
    "GET /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: localhost\r\n\r\n",
    "HTTP/1.1 404 Not Found\r\n",
  );
}

fn session_loopback_ws_ping(c: &mut Criterion) {
  let (runtime, mut client, _ticks) = loopback();
  let payload = Bytes::from_static(b"ping");
  c.bench_function("session/loopback/ws_ping", |b| {
    b.iter(|| {
      runtime.block_on(async {
        client.socket.send(Message::Ping(payload.clone())).await.expect("send PING");
        let reply = client.socket.next().await.expect("the socket stays open").expect("read PONG");
        assert_eq!(reply, Message::Pong(payload.clone()));
      });
    });
  });
}

fn bench_manifest() -> Manifest {
  let methods = registry(&names("server"), &names("client"), &echo(), register_server_method);
  manifest::manifest("bench", &methods).expect("the methods have valid signatures")
}

fn endpoint_construction(c: &mut Criterion) {
  let config = Config::new("/rt", &ValidConfig::default());
  let (server, client, handler) = (names("server"), names("client"), echo());
  c.bench_function("server/endpoint_construction", |b| {
    b.iter_batched(
      || (config.clone(), registry(&server, &client, &handler, register_server_method)),
      |(config, methods)| Endpoint::serving(config, methods, Permissive, AllowAll),
      BatchSize::PerIteration,
    );
  });
}

fn endpoint_with_manifest(c: &mut Criterion) {
  let manifest = bench_manifest();
  let config = Config::new("/rt", &ValidConfig::default());
  c.bench_function("endpoint/with_manifest", |b| {
    b.iter(|| {
      config
        .clone()
        .with_manifest(black_box(&manifest))
        .expect("the manifest is valid")
    });
  });
}

const CONTRACT_GET: &str = "GET /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: localhost\r\n";

fn contract_endpoint(
  manifest: &Manifest,
) -> Endpoint<impl Fn(Transport) -> std::future::Ready<()> + Clone + Send + Sync + 'static> {
  let config = Config::new("/rt", &ValidConfig::default())
    .with_manifest(manifest)
    .expect("the manifest is valid");
  Endpoint::new(config, |_| ready(()))
}

fn contract_bench(c: &mut Criterion, name: &str, manifest: &Manifest) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let endpoint = contract_endpoint(manifest);
  let request = format!("{CONTRACT_GET}\r\n");
  let read_manifest = || {
    runtime.block_on(async {
      let mut client = endpoint_pipe(&endpoint);
      client.write_all(request.as_bytes()).await.expect("the pipe is open");
      let mut reader = BufReader::new(client);
      let mut status = String::new();
      reader.read_line(&mut status).await.expect("an HTTP status line");
      let mut length = None;
      let mut line = String::new();
      loop {
        line.clear();
        reader.read_line(&mut line).await.expect("a header line");
        if line.is_empty() || line == "\r\n" {
          break;
        }
        if let Some(value) = line.strip_prefix("content-length: ") {
          length = Some(value.trim().parse::<usize>().expect("a decimal length"));
        }
      }
      let mut body = vec![0; length.expect("Content-Length on the manifest")];
      reader.read_exact(&mut body).await.expect("a complete manifest");
      (status, body)
    })
  };
  let (status, body) = read_manifest();
  assert_eq!(status, "HTTP/1.1 200 OK\r\n");
  assert_eq!(body, manifest.render().expect("a valid manifest").as_bytes());
  c.bench_function(name, |b| b.iter(read_manifest));
}

fn endpoint_loopback_contract_large(c: &mut Criterion) {
  let manifest = bench_manifest().docs("x".repeat(1 << 20));
  let length = manifest.render().expect("a valid manifest").len();
  assert!(length > (1 << 20).max(PIPE_SIZE));
  contract_bench(c, "endpoint/loopback/contract_large", &manifest);
}

fn endpoint_loopback_contract(c: &mut Criterion) {
  let manifest = bench_manifest();
  contract_bench(c, "endpoint/loopback/contract", &manifest);
  let endpoint = contract_endpoint(&manifest);
  let tag = Fingerprint::new(manifest.fingerprint().expect("a valid manifest"));
  status_bench(
    c,
    "endpoint/loopback/contract_not_modified",
    &endpoint,
    &format!("{CONTRACT_GET}If-None-Match: \"{tag}\"\r\n\r\n"),
    "HTTP/1.1 304 Not Modified\r\n",
  );
  status_bench(
    c,
    "endpoint/loopback/contract_method",
    &endpoint,
    "POST /rt/.well-known/pavia/contract HTTP/1.1\r\nHost: localhost\r\n\r\n",
    "HTTP/1.1 405 Method Not Allowed\r\n",
  );
}

struct CookieAuth;

impl Authenticator for CookieAuth {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    match context.cookie("sid") {
      Some("session-one") => Ok(Principal::for_user("u1")),
      _ => Err(AuthFailure::Unauthenticated),
    }
  }
}

fn session_loopback_connect_cookie(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().unwrap();
  let origins = AllowedOrigins::new(["https://app.example"]).unwrap();
  let config = Config::new("/rt", &ValidConfig::default()).with_origins(origins);
  let endpoint = Endpoint::serving(config, Services::new(), CookieAuth, AllowAll);
  let registry = endpoint.context().sessions();
  let connect = || {
    runtime.block_on(async {
      let mut request = "wss://localhost/rt".into_client_request().unwrap();
      let headers = request.headers_mut();
      headers.insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
      headers.insert("origin", HeaderValue::from_static("https://app.example"));
      headers.insert("user-agent", HeaderValue::from_static("Mozilla/5.0 (X11; Linux x86_64)"));
      headers.insert("accept-language", HeaderValue::from_static("en-US,en;q=0.9"));
      headers.insert("sec-fetch-mode", HeaderValue::from_static("websocket"));
      headers.insert("cookie", HeaderValue::from_static("theme=light; sid=session-one; locale=en"));
      let (mut socket, _) = client_async(request, endpoint_pipe(&endpoint)).await.unwrap();
      socket.send(Message::binary(hello())).await.unwrap();
      registered(socket, registry).await
    })
  };
  let client = connect();
  assert_eq!(registry.user_sessions("u1"), std::slice::from_ref(&client.id));
  runtime.block_on(client.close(registry));
  c.bench_function("session/loopback/connect_cookie", |b| b.iter(connect));
}

fn session_loopback_connect(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let (methods, _ticks) = declared_methods();
  let registry = session_registry();
  let endpoint = endpoint("/rt", methods, registry.clone(), Permissive);
  let client = runtime.block_on(connect(&endpoint, &registry));
  assert_eq!(registry.len(), 1, "the session is registered");
  drop(client);
  c.bench_function("session/loopback/connect", |b| {
    b.iter(|| runtime.block_on(connect(&endpoint, &registry)));
  });
}

/// Measures registration and cleanup for an authenticated user.
fn session_loopback_user(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let user = "bench-user";
  let endpoint = endpoint(
    "/rt",
    Arc::new(Services::new()),
    registry.clone(),
    TestUser::Fixed(Principal::for_user(user)),
  );
  let client = runtime.block_on(connect(&endpoint, &registry));
  assert_eq!(registry.user_sessions(user), std::slice::from_ref(&client.id));
  runtime.block_on(client.close(&registry));
  c.bench_function("session/loopback/connect_user", |b| {
    b.iter(|| runtime.block_on(connect(&endpoint, &registry)));
  });
  runtime.block_on(async {
    while !registry.is_empty() {
      tokio::task::yield_now().await;
    }
  });
  c.bench_function("session/loopback/end_with_user", |b| {
    b.iter(|| {
      runtime.block_on(async {
        let client = connect(&endpoint, &registry).await;
        client.close(&registry).await;
        assert!(registry.user_sessions(user).is_empty());
      })
    });
  });
}

/// Measures an application's out-of-bounds user ID through the protocol CLOSE response.
fn session_loopback_user_refused(c: &mut Criterion) {
  let auth = TestUser::Fixed(Principal::for_user("x".repeat(MAX_USER_ID_BYTES + 1)));
  bench_internal_close(c, "session/loopback/connect_user_refused", auth);
}

#[derive(Clone)]
struct PanickingAuthenticator;

impl Authenticator for PanickingAuthenticator {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    panic!("benchmark panic")
  }
}

fn session_loopback_connect_authenticator_panic(c: &mut Criterion) {
  with_silent_panics(|| {
    bench_internal_close(c, "session/loopback/connect_authenticator_panic", PanickingAuthenticator);
  });
}

#[derive(Clone)]
struct PendingAuthenticator(Arc<AtomicBool>);

impl Authenticator for PendingAuthenticator {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, _: &RequestContext) -> Result<Principal, AuthFailure> {
    self.0.store(true, Ordering::Relaxed);
    std::future::pending().await
  }
}

fn session_loopback_end_while_authenticating(c: &mut Criterion) {
  let runtime = Builder::new_current_thread()
    .enable_all()
    .start_paused(true)
    .build()
    .expect("a runtime");
  let registry = session_registry();
  let started = Arc::new(AtomicBool::new(false));
  let (ended, mut endings) = mpsc::unbounded_channel();
  let endpoint = endpoint_with(
    "/rt",
    Arc::new(Services::new()),
    registry.clone(),
    PendingAuthenticator(Arc::clone(&started)),
    AllowAll,
    SessionConfig::default(),
    move |ending| ended.send(ending).expect("the benchmark reads each ending"),
  );
  let mut connect = || {
    runtime.block_on(async {
      let mut socket = send_hello(endpoint_pipe(&endpoint), hello()).await;
      let Some(Ok(Message::Binary(message))) = socket.next().await else {
        panic!("no protocol CLOSE");
      };
      let ending = endings.recv().await.expect("the timed-out session ended");
      (message, ending)
    })
  };
  let (message, ending) = connect();
  assert!(started.load(Ordering::Relaxed), "authentication was pending");
  assert_eq!(message.as_ref(), frame(0, 0x07, &[0xa1, 0x06, 12], &[]));
  assert!(matches!(
    ending,
    Ending::Closed {
      code: CloseCode::HandshakeTimeout,
      ..
    }
  ));
  c.bench_function("session/loopback/end_while_authenticating", |b| b.iter(&mut connect));
  assert!(registry.is_empty());
}

fn bench_internal_close(c: &mut Criterion, name: &str, auth: impl Authenticator + Clone + 'static) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let endpoint = endpoint("/rt", Arc::new(Services::new()), registry.clone(), auth);
  let close = frame(0, 0x07, &[0xa1, 0x06, 0x08], &[]);
  let connect = || {
    runtime.block_on(async {
      let mut socket = send_hello(endpoint_pipe(&endpoint), hello()).await;
      let Some(Ok(Message::Binary(message))) = socket.next().await else {
        panic!("no protocol CLOSE");
      };
      assert_eq!(message.as_ref(), close.as_slice());
    });
  };
  connect();
  c.bench_function(name, |b| b.iter(connect));
  assert!(registry.is_empty());
}

/// Reads one user's set of 64 live sessions.
fn registry_users(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let user = "bench-user";
  let endpoint = Endpoint::serving(
    Config::new("/rt", &ValidConfig::default()),
    Services::new(),
    TestUser::Fixed(Principal::for_user(user)),
    AllowAll,
  );
  let context = endpoint.context();
  let registry = context.sessions();
  let clients: Vec<_> = (0..64).map(|_| runtime.block_on(connect(&endpoint, registry))).collect();
  assert_eq!(registry.user_sessions(user).len(), clients.len());
  c.bench_function("registry/users/sessions", |b| {
    b.iter(|| registry.user_sessions(black_box(user)));
  });

  let group = GroupName::parse("room:42").expect("a valid group");
  for client in &clients {
    assert_eq!(context.add_to_group(&client.id, &group), Ok(true));
  }
  let read = || {
    let sessions = black_box(context).sessions();
    (sessions.user_sessions(user), sessions.group_members(group.as_str()))
  };
  let (by_user, by_group) = read();
  assert_eq!((by_user.len(), by_group.len()), (clients.len(), clients.len()));
  c.bench_function("context/sessions/user_and_group", |b| b.iter(read));
}

/// Adds and removes a session from one group and reads a group of 64 live sessions.
fn registry_groups(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let methods = Arc::new(Services::new());
  let endpoint = endpoint("/rt", Arc::clone(&methods), registry.clone(), Permissive);
  let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
  let client = runtime.block_on(connect(&endpoint, &registry));
  let add_remove = || {
    let group = GroupName::parse(black_box("room:42")).expect("a valid group");
    let joined = context.add_to_group(&client.id, &group).expect("below the group limit");
    (joined, context.remove_from_group(&client.id, group.as_str()))
  };
  assert_eq!(add_remove(), (true, true));
  c.bench_function("registry/groups/add_remove", |b| b.iter(add_remove));

  let group = GroupName::parse("members").expect("a valid group");
  let mut clients = vec![client];
  for _ in 1..64 {
    clients.push(runtime.block_on(connect(&endpoint, &registry)));
  }
  for client in &clients {
    assert!(context.add_to_group(&client.id, &group).expect("below the group limit"));
  }
  assert_eq!(registry.group_members(group.as_str()).len(), 64);
  c.bench_function("registry/groups/members", |b| {
    b.iter(|| registry.group_members(black_box(group.as_str())));
  });
}

/// Connects a session, adds it to 64 groups and waits for registration and group cleanup after CLOSE.
fn session_loopback_end_with_groups(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let methods = Arc::new(Services::new());
  let endpoint = endpoint("/rt", Arc::clone(&methods), registry.clone(), Permissive);
  let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
  let groups: Vec<_> = (0..64)
    .map(|number| GroupName::parse(&format!("room:{number}")).expect("a valid group"))
    .collect();
  let last = groups.last().expect("64 groups").as_str();
  c.bench_function("session/loopback/end_with_groups", |b| {
    b.iter(|| {
      runtime.block_on(async {
        let client = connect(&endpoint, &registry).await;
        for group in &groups {
          assert!(context.add_to_group(&client.id, group).expect("below the group limit"));
        }
        client.close(&registry).await;
        assert!(registry.group_members(last).is_empty());
      });
    });
  });
}

fn slow_consumer(c: &mut Criterion, name: &str, size: usize, send: impl AsyncFn(&mut Client, &Command, Duration)) {
  let runtime = Builder::new_current_thread()
    .enable_all()
    .start_paused(true)
    .build()
    .expect("a runtime");
  let mut methods = Services::new();
  register_client_method(&mut methods, "ui/text", MethodEntry::notify(()).param::<String>("text")).expect("a new name");
  register_client_method(
    &mut methods,
    "ui/echo",
    MethodEntry::call(()).param::<String>("text").returns::<String>(),
  )
  .expect("a new name");
  let registry = session_registry();
  let (ended, mut endings) = mpsc::channel(1);
  let config = SessionConfig::default();
  let grace = config.slow_consumer_grace;
  let bound = grace + Duration::from_secs(5);
  let endpoint = endpoint_with(
    "/rt",
    Arc::new(methods),
    registry.clone(),
    Permissive,
    AllowAll,
    config,
    move |ending| {
      ended.try_send(ending).expect("one ending per connection");
    },
  );
  let mut data = Vec::new();
  ciborium::ser::into_writer(&["x".repeat(size)], &mut data).expect("a CBOR text argument");
  let notify = Command::Notify {
    method: "ui/text".to_owned(),
    data: Bytes::from(data),
  };
  c.bench_function(name, |b| {
    b.iter(|| {
      runtime.block_on(async {
        timeout(bound, async {
          let mut client = connect(&endpoint, &registry).await;
          send(&mut client, &notify, grace).await;
          let ending = endings.recv().await.expect("the session ends");
          assert!(matches!(
            ending,
            Ending::Closed {
              code: CloseCode::SlowConsumer,
              ..
            }
          ));
        })
        .await
        .expect("the slow session ends within the bound");
      });
    });
  });
}

fn session_loopback_stalled_write(c: &mut Criterion) {
  slow_consumer(
    c,
    "session/loopback/stalled_write",
    PIPE_SIZE / 2,
    async |client, notify, _| {
      for _ in 0..2 {
        client.handle.send(notify.clone()).await.expect("the session runs");
      }
    },
  );
}

async fn read_slowly(client: &mut Client, grace: Duration, expected: u8) {
  for _ in 0..2 {
    tokio::time::sleep(grace - Duration::from_millis(1)).await;
    assert_eq!(client.next().await.1, expected);
  }
}

fn session_loopback_queue_overflow(c: &mut Criterion) {
  slow_consumer(
    c,
    "session/loopback/queue_overflow",
    2 * PIPE_SIZE,
    async |client, notify, grace| {
      let handle = client.handle.clone();
      while let Some(sent) = handle.send(notify.clone()).now_or_never() {
        sent.expect("the queue takes a notification");
      }
      assert_eq!(client.next().await.1, NOTIFY);
      for _ in 0..2 {
        handle.send(notify.clone()).await.expect("refill the queue");
      }

      let mut ahead = pin!(handle.send(notify.clone()));
      assert!(ahead.as_mut().now_or_never().is_none());
      let started = tokio::time::Instant::now();
      let waiting = async {
        let returned = handle.send(notify.clone()).await.expect_err("the queue stays full");
        assert_eq!(&returned.0, notify);
        assert_eq!(started.elapsed(), grace);
      };
      let (sent, (), ()) = tokio::join!(ahead, waiting, read_slowly(client, grace, NOTIFY));
      sent.expect("the first waiter gets the slot");
    },
  );
}

fn session_loopback_call_queue_overflow(c: &mut Criterion) {
  const SIZE: usize = 2 * PIPE_SIZE;
  const CALL_QUEUE_CAPACITY: usize = 32;
  let method = MethodName::parse("ui/echo").expect("a valid name");
  slow_consumer(c, "session/loopback/call_queue_overflow", SIZE, async |client, _, grace| {
    let handle = client.handle.clone();
    let call = |text| handle.call(&method, vec![Value::Text(text)], CallOptions::default());
    let mut writes = pin!(futures_util::future::join_all((0..4).map(|_| call("x".repeat(SIZE)))));
    assert!(writes.as_mut().now_or_never().is_none());
    assert_eq!(client.next().await.1, CALL);
    for _ in 0..CALL_QUEUE_CAPACITY {
      assert!(call(String::new()).now_or_never().is_none());
    }
    let mut ahead = pin!(call(String::new()));
    assert!(ahead.as_mut().now_or_never().is_none());
    let started = tokio::time::Instant::now();
    let waiting = async {
      let error = call(String::new()).await.expect_err("the queue stays full");
      assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
      assert_eq!(started.elapsed(), grace);
    };
    tokio::join!(waiting, read_slowly(client, grace, CALL));
  });
}

fn session_loopback_end_open_calls(c: &mut Criterion) {
  const CALLS: u64 = 25;
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let (starting, mut started) = mpsc::unbounded_channel();
  let hold = Handler::bidi(0, move |_, _, mut accepts, _| {
    let starting = starting.clone();
    async move {
      starting.send(()).expect("the benchmark is waiting");
      accepts.next().await?;
      Ok(())
    }
  });
  let mut methods = Services::new();
  register_server_method(
    &mut methods,
    "bench/hold",
    MethodEntry::call(hold)
      .with_shape(Shape::Bidirectional)
      .accepts::<u64>()
      .yields::<u64>(),
  )
  .expect("a new name");
  let registry = session_registry();
  let endpoint = endpoint("/rt", Arc::new(methods), registry.clone(), Permissive);
  c.bench_function("session/loopback/end_open_calls", |b| {
    b.iter(|| {
      runtime.block_on(async {
        let mut client = connect_with(&endpoint, &registry, hello_streams()).await;
        for index in 1..=CALLS {
          client.send(shaped_call(2 * index, "bench/hold", 3, &[0x80])).await;
        }
        for _ in 0..CALLS {
          started.recv().await.expect("a handler started");
        }
        client.close(&registry).await;
      })
    });
  });
}

/// Runs the requested target send and drains every expected NOTIFY before the next sample.
async fn target_round(clients: &mut [Client], expected: &[usize], refused: bool) {
  let mut frames = clients[0].call("bench/broadcast", black_box(&[0x80]), None).await;
  let result = frames.pop().expect("the caller's final frame");
  assert_eq!(
    (result.1, result.2.as_slice()),
    (RESULT, if refused { &[0xf4][..] } else { &[0xf5][..] })
  );
  for &index in expected {
    let frame = if index == 0 && !frames.is_empty() {
      frames.pop().expect("the caller's earlier NOTIFY")
    } else {
      clients[index].next().await
    };
    assert_eq!((frame.0, frame.1, frame.2.as_slice()), (0, NOTIFY, PROGRESS));
  }
  assert!(frames.is_empty());
}

/// Exercises target resolution, admission and enqueue through the public handler API.
fn targets_loopback(c: &mut Criterion) {
  for (name, count, expected) in [
    ("all", 16, (0..16).collect::<Vec<_>>()),
    ("all_two_codecs", 16, (0..16).collect()),
    ("group", 32, (0..16).collect()),
    ("sessions", 16, (1..9).collect()),
    ("session", 2, vec![1]),
    ("except", 16, (1..16).collect()),
    ("refused", 16, vec![]),
    ("users", 4, vec![0, 1]),
  ] {
    let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
    let registry = session_registry();
    let (mut methods, _ticks) = declared_methods();
    let selected = Arc::new(OnceLock::<Target>::new());
    let refused = name == "refused";
    let target = Arc::clone(&selected);
    let method = MethodName::parse("ui/progress").expect("a method name");
    let handler = Handler::with_context(0, move |context: HandlerContext, _| {
      let target = Arc::clone(&target);
      let method = method.clone();
      async move {
        let base = target.get().expect("benchmark clients have connected");
        let except;
        let route = if name == "except" {
          except = base
            .clone()
            .except([context.session_id().expect("established caller").clone()]);
          &except
        } else {
          base
        };
        let arg = if refused {
          Value::Bytes(vec![70])
        } else {
          Value::Unsigned(70)
        };
        let result = context.notify_target(route, &method, vec![arg]).await;
        assert_eq!(result, if refused { Err(EncodeError::NotJson) } else { Ok(()) });
        Ok(Value::Bool(result.is_ok()))
      }
    });
    register_server_method(
      Arc::get_mut(&mut methods).expect("unshared during setup"),
      "bench/broadcast",
      MethodEntry::call(handler).returns::<bool>(),
    )
    .expect("a new name");
    let mut config = SessionConfig::default();
    if refused || name == "all_two_codecs" {
      config.codecs = vec![Codec::Cbor, Codec::Json];
    }
    let endpoint = endpoint_with(
      "/rt",
      Arc::clone(&methods),
      registry.clone(),
      TestUser::Bearer,
      AllowAll,
      config,
      drop,
    );
    let mut clients = runtime.block_on(async {
      let mut clients = Vec::new();
      for index in 0..count {
        let client = if name == "users" {
          let user = [Some("ana"), Some("ana"), Some("bo"), None][index];
          connect_with(&endpoint, &registry, hello_as(user)).await
        } else {
          connect(&endpoint, &registry).await
        };
        clients.push(client);
      }
      clients
    });
    let target = match name {
      "group" => {
        let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
        let group = GroupName::parse("g").expect("a group name");
        for &index in &expected {
          assert_eq!(context.add_to_group(&clients[index].id, &group), Ok(true));
        }
        Target::group(group)
      }
      "sessions" => {
        let ids = expected.iter().map(|&index| clients[index].id.clone());
        Target::sessions(ids.chain([SessionId::parse("s_missing").expect("a session ID")]))
      }
      "session" => Target::session(clients[1].id.clone()),
      "users" => {
        assert_eq!(
          registry.user_sessions("ana").len(),
          2,
          "both benchmark sessions registered as ana"
        );
        Target::user(UserId::parse("ana").expect("a user ID"))
      }
      _ => Target::all(),
    };
    selected.set(target).expect("set once after WELCOME");
    runtime.block_on(target_round(&mut clients, &expected, refused));
    c.bench_function(&format!("targets/loopback/{name}"), |b| {
      b.iter(|| runtime.block_on(target_round(&mut clients, &expected, refused)));
    });
  }
}

fn context_loopback(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().expect("a runtime");
  let registry = session_registry();
  let (methods, _ticks) = declared_methods();
  let endpoint = endpoint("/rt", Arc::clone(&methods), registry.clone(), Permissive);
  let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
  let group = GroupName::parse("g").expect("a group name");
  let mut clients = runtime.block_on(async {
    let mut clients = Vec::new();
    for _ in 0..16 {
      let client = connect(&endpoint, &registry).await;
      assert_eq!(context.add_to_group(&client.id, &group), Ok(true));
      clients.push(client);
    }
    clients
  });
  let target = Target::group(group);
  let progress = MethodName::parse("ui/progress").expect("a method name");
  c.bench_function("context/loopback/notify_group", |b| {
    b.iter(|| {
      runtime.block_on(async {
        context
          .notify(&target, &progress, vec![Value::Unsigned(70)])
          .await
          .expect("encodable");
        for client in &mut clients {
          let (stream, kind, data) = client.next().await;
          assert_eq!((stream, kind, data.as_slice()), (0, NOTIFY, PROGRESS));
        }
      });
    });
  });

  let confirm = MethodName::parse("ui/confirm").expect("a method name");
  let client = &mut clients[0];
  let id = client.id.clone();
  for (name, options) in [
    ("context/loopback/call", CallOptions::default()),
    (
      "context/loopback/call_without_deadline",
      CallOptions::default().without_deadline(),
    ),
  ] {
    c.bench_function(name, |b| {
      b.iter(|| {
        runtime.block_on(async {
          let call = context.call(&id, &confirm, Vec::new(), options);
          let answer = async {
            let (stream, kind, data) = client.next().await;
            assert_eq!((kind, data.as_slice()), (CALL, &[0x80][..]));
            client.send(frame(stream, RESULT, &[], &[0xf5])).await;
          };
          let (result, ()) = tokio::join!(call, answer);
          assert_eq!(result, Ok(Value::Bool(true)));
        });
      });
    });
  }
}

criterion_group!(
  benches,
  methods_register,
  services_add,
  methods_client_method,
  manifest_render,
  session_loopback_call,
  session_loopback_caller,
  generated::macro_calls,
  generated::proxy::proxy_loopback,
  session_loopback_typed_call,
  session_loopback_typed_call_error,
  declared_error_calls,
  session_loopback_typed_client_notify,
  session_loopback_call_unknown,
  session_loopback_call_denied,
  session_loopback_call_authorizer_panic,
  session_loopback_notify_authorizer_panic,
  session_loopback_call_deadline,
  session_loopback_call_deadline_drop_panic,
  session_loopback_failed_answers,
  session_loopback_end_while_authenticating,
  session_loopback_panic_call,
  session_loopback_panic_notify,
  session_loopback_log_unexpected,
  log_notification_status,
  session_loopback_connect_authenticator_panic,
  session_loopback_server_call,
  session_loopback_notify,
  session_loopback_raw_notify,
  session_loopback_client_notify,
  session_loopback_server_stream,
  session_loopback_server_stream_credit,
  session_loopback_client_stream,
  session_loopback_client_stream_credit,
  session_loopback_client_stream_early,
  session_loopback_client_stream_undecodable,
  session_loopback_client_stream_cancel,
  session_loopback_bidi_echo,
  session_tcp_bidi_echo,
  session_loopback_bidi_end_first,
  endpoint_origins,
  endpoint_loopback_refusals,
  endpoint_loopback_contract,
  endpoint_loopback_contract_large,
  endpoint_construction,
  endpoint_with_manifest,
  session_loopback_ws_ping,
  session_loopback_connect,
  session_loopback_connect_cookie,
  session_loopback_user,
  session_loopback_user_refused,
  registry_users,
  session_loopback_stalled_write,
  session_loopback_queue_overflow,
  session_loopback_call_queue_overflow,
  session_loopback_end_open_calls,
  registry_groups,
  session_loopback_end_with_groups,
  targets_loopback,
  context_loopback
);
criterion_main!(benches);
