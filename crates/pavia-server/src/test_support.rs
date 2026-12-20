use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::SinkExt;
use pavia_proto::data::{Codec, Value};
use pavia_proto::frame::Limits;
use pavia_proto::session::{Config as SessionConfig, ValidConfig};
use pavia_proto::session_id::SessionId;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use tracing::dispatcher::DefaultGuard;
use tracing::subscriber::NoSubscriber;
use tracing::{Dispatch, Level};

use crate::broker::memory::InMemory;
use crate::broker::{Broker, BrokerError, Envelope, Locating, NodeId, Publishing, Topic};
use crate::methods::MethodName;
use crate::sessions::{Handle, Inbox, Registry};
use crate::websocket::{Endpoint, Transport};

#[derive(pavia_contract::Contract)]
#[pavia(open)]
#[expect(dead_code, reason = "only the contract definition is used")]
pub(crate) enum Status {
  Idle,
  #[pavia(catch_all)]
  Unknown(String),
}

#[derive(pavia_contract::Contract)]
#[expect(dead_code, reason = "only the contract definition is used")]
pub(crate) struct Event {
  status: Status,
}

pub(crate) fn newer_event(codec: Codec) -> Value {
  let (extra, payload) = match codec {
    Codec::Cbor => (
      Value::Tag(1, Box::new(Value::Unsigned(0))),
      Value::Tag(37, Box::new(Value::Bytes(vec![0; 16]))),
    ),
    Codec::Json => (
      Value::Text("1970-01-01T00:00:00.000Z".into()),
      Value::Text("00000000-0000-0000-0000-000000000000".into()),
    ),
  };
  Value::Map(vec![
    (Value::Text("extra".into()), extra),
    (
      Value::Text("status".into()),
      Value::Map(vec![(Value::Text("New".into()), payload)]),
    ),
  ])
}

pub(crate) fn received_event() -> Value {
  Value::Map(vec![(Value::Text("status".into()), Value::Text("New".into()))])
}

pub(crate) const EXPECT_WITHIN: Duration = Duration::from_secs(5);

/// An array `depth` levels deep around a null.
pub(crate) fn nested(depth: usize) -> Value {
  (0..depth).fold(Value::Null, |item, _| Value::Array(vec![item]))
}

pub(crate) async fn serve_on_loopback<H, F>(endpoint: Endpoint<H>) -> SocketAddr
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(endpoint.serve(listener));
  address
}

pub(crate) async fn upgraded(address: SocketAddr) -> TcpStream {
  let mut stream = TcpStream::connect(address).await.unwrap();
  upgrade_raw(&mut stream).await;
  stream
}

pub(crate) fn upgrade_request(extra_headers: &str) -> String {
  format!(
    concat!(
      "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
      "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
      "{}\r\n",
    ),
    extra_headers,
  )
}

pub(crate) async fn upgrade_raw(stream: &mut TcpStream) {
  let request = upgrade_request("Sec-WebSocket-Protocol: pavia.1\r\n");
  stream.write_all(request.as_bytes()).await.unwrap();
  let head = tokio::time::timeout(EXPECT_WITHIN, async {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
      head.push(stream.read_u8().await.unwrap());
    }
    head
  })
  .await
  .expect("the server never answered the upgrade");
  assert!(head.starts_with(b"HTTP/1.1 101 "), "{}", String::from_utf8_lossy(&head));
}

pub(crate) fn masked_header(first: u8, length: u64) -> Vec<u8> {
  let mut header = vec![first];
  match length {
    0..=125 => header.push(0x80 | u8::try_from(length).unwrap()),
    126..=65_535 => {
      header.push(0xfe);
      header.extend(u16::try_from(length).unwrap().to_be_bytes());
    }
    _ => {
      header.push(0xff);
      header.extend(length.to_be_bytes());
    }
  }
  header.extend([0x00; 4]);
  header
}

pub(crate) fn masked_frame(first: u8, payload: &[u8]) -> Vec<u8> {
  let mut frame = masked_header(first, payload.len() as u64);
  frame.extend(payload);
  frame
}

pub(crate) fn session_channel() -> (Handle, Inbox) {
  Handle::channel(ValidConfig::default().slow_consumer_grace())
}

pub(crate) fn confirm() -> MethodName {
  MethodName::parse("ui/confirm").unwrap()
}

pub(crate) fn floor_frame() -> SessionConfig {
  let mut config = SessionConfig::default();
  config.max_frame = Limits::FLOOR;
  config
}

pub(crate) fn has_ws_close(bytes: &[u8], code: u16) -> bool {
  let [high, low] = code.to_be_bytes();
  bytes.windows(4).any(|window| window[0] == 0x88 && window[2..] == [high, low])
}

pub(crate) async fn send<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, message: impl Into<Bytes>) {
  socket.send(Message::binary(message)).await.unwrap();
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Interest {
  Subscribe(Topic),
  Unsubscribe(Topic),
}

#[derive(Debug)]
pub(crate) struct Recorder {
  memory: InMemory,
  sent: Mutex<Vec<Envelope>>,
  interest: Mutex<Vec<Interest>>,
  failed: AtomicBool,
}

impl Recorder {
  pub(crate) fn registry() -> (Registry, Arc<Self>) {
    let mut recorder = None;
    let registry = Registry::with_broker(|local| {
      let broker = Arc::new(Self {
        memory: InMemory { node: NodeId(7), local },
        sent: Mutex::default(),
        interest: Mutex::default(),
        failed: AtomicBool::new(false),
      });
      recorder = Some(Arc::clone(&broker));
      broker
    });
    (registry, recorder.unwrap())
  }

  pub(crate) fn published(&self) -> Vec<Envelope> {
    std::mem::take(&mut *self.sent.lock().unwrap())
  }

  pub(crate) fn interest(&self) -> Vec<Interest> {
    std::mem::take(&mut *self.interest.lock().unwrap())
  }

  pub(crate) fn fail(&self) {
    self.failed.store(true, Ordering::Relaxed);
  }
}

impl Broker for Recorder {
  fn node(&self) -> NodeId {
    self.memory.node()
  }

  fn subscribe(&self, topic: &Topic) {
    assert!(self.memory.local.is_locked());
    self.interest.lock().unwrap().push(Interest::Subscribe(topic.clone()));
  }

  fn unsubscribe(&self, topic: &Topic) {
    assert!(self.memory.local.is_locked());
    self.interest.lock().unwrap().push(Interest::Unsubscribe(topic.clone()));
  }

  fn publish(&self, envelope: Envelope) -> Publishing<'_> {
    if self.failed.load(Ordering::Relaxed) {
      return Box::pin(std::future::ready(Err(BrokerError::Unavailable)));
    }
    self.sent.lock().unwrap().push(envelope.clone());
    self.memory.publish(envelope)
  }

  fn locate<'a>(&'a self, session: &'a SessionId) -> Locating<'a> {
    if self.failed.load(Ordering::Relaxed) {
      return Box::pin(std::future::ready(Err(BrokerError::Unavailable)));
    }
    self.memory.locate(session)
  }
}

#[derive(Clone, Default)]
pub(crate) struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
  pub(crate) fn text(&self) -> String {
    String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
  }
}

impl io::Write for Captured {
  fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
    self.0.lock().unwrap().extend_from_slice(bytes);
    Ok(bytes.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

/// Flushing a log writer preserves the text written through its clone.
#[test]
fn flushing_keeps_the_captured_text() {
  use std::io::Write;

  let captured = Captured::default();
  let mut writer = captured.clone();
  writer.write_all(b"one log line\n").unwrap();
  writer.flush().unwrap();
  assert_eq!(captured.text(), "one log line\n");
}

/// Captures this thread's log until the guard drops.
///
/// tracing-core asks only the current thread's subscriber for a new callsite's
/// interest while one dispatcher is registered, so a test without a subscriber
/// that reaches a callsite first would disable it for every test. The idle
/// dispatcher kept in `OTHER` makes it ask every registered subscriber instead.
pub(crate) fn capture_log() -> (Captured, DefaultGuard) {
  capture_log_at(Level::INFO)
}

pub(crate) fn capture_log_at(level: Level) -> (Captured, DefaultGuard) {
  static OTHER: OnceLock<Dispatch> = OnceLock::new();
  OTHER.get_or_init(|| Dispatch::new(NoSubscriber::default()));
  let log = Captured::default();
  let writer = log.clone();
  let subscriber = tracing_subscriber::fmt()
    .with_max_level(level)
    .with_ansi(false)
    .with_writer(move || writer.clone())
    .finish();
  (log, tracing::subscriber::set_default(subscriber))
}
