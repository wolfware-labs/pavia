//! Session teardown (§7.7, §7.8, §8.8): a dropped socket, a client CLOSE and an idle timeout
//! release the handlers, pending server calls and session tasks. A retained handle refuses new calls.

#[path = "support/fixed_user.rs"]
mod fixed_user;
#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ciborium::Value as Cbor;
use fixed_user::FixedUser;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::{Config as SessionConfig, Ending};
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::{Shape, Side};
use pavia_server::auth::{AllowAll, Principal};
use pavia_server::methods::{Handler, HandlerError, MethodEntry, MethodName, MethodRegistry};
use pavia_server::session;
use pavia_server::sessions::{CallOptions, GroupName, Registry};
use pavia_server::websocket::{Config, Endpoint, SUBPROTOCOL, Transport};
use runner::wire::{self, Frame};
use support::EXPECT_WITHIN;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

const CALLS: usize = 25;
const CONFIRM: &str = "peer/confirm";
type Socket = WebSocketStream<DuplexStream>;

struct LiveHandler(Arc<AtomicUsize>);

impl LiveHandler {
  async fn hold<T, R>(count: Arc<AtomicUsize>, _stream: T) -> Result<R, HandlerError> {
    count.fetch_add(1, Ordering::SeqCst);
    let _guard = Self(count);
    std::future::pending().await
  }
}

impl Drop for LiveHandler {
  fn drop(&mut self) {
    self.0.fetch_sub(1, Ordering::SeqCst);
  }
}

fn methods(live: &Arc<AtomicUsize>) -> MethodRegistry<Handler> {
  let (stream, collect, bidi) = (Arc::clone(live), Arc::clone(live), Arc::clone(live));
  let stream = Handler::server_stream(0, move |_, yields, _| LiveHandler::hold(Arc::clone(&stream), yields));
  let collect = Handler::client_stream(0, move |_, accepts, _| LiveHandler::hold(Arc::clone(&collect), accepts));
  let bidi = Handler::bidi(0, move |_, yields, accepts, _| {
    LiveHandler::hold(Arc::clone(&bidi), (yields, accepts))
  });
  let mut methods = MethodRegistry::new();
  for (name, entry) in [
    (
      "peer/stream",
      MethodEntry::call(stream).with_shape(Shape::ServerStream).yields::<u64>(),
    ),
    (
      "peer/collect",
      MethodEntry::call(collect)
        .with_shape(Shape::ClientStream)
        .accepts::<u64>()
        .returns::<u64>(),
    ),
    (
      "peer/bidi",
      MethodEntry::call(bidi)
        .with_shape(Shape::Bidirectional)
        .accepts::<u64>()
        .yields::<u64>(),
    ),
  ] {
    methods.register_server_method(name, entry).unwrap();
  }
  methods
    .register_client_method(CONFIRM, MethodEntry::call(()).returns::<bool>())
    .unwrap();
  methods
}

async fn send(socket: &mut Socket, stream: u64, frame_type: u8, fields: Vec<(Cbor, Cbor)>, data: Vec<u8>) {
  let frame = Frame {
    stream,
    frame_type,
    flags: 0,
    header: Some(Cbor::Map(fields)),
    data,
  };
  socket.send(Message::binary(wire::encode(&frame).unwrap())).await.unwrap();
}

async fn receive(socket: &mut Socket) -> Vec<Frame> {
  let Some(Ok(Message::Binary(message))) = socket.next().await else {
    panic!("expected a binary message");
  };
  wire::decode(&message).unwrap()
}

async fn until(condition: impl Fn() -> bool) {
  while !condition() {
    sleep(Duration::from_millis(1)).await;
  }
}

struct Peer {
  socket: Socket,
  registry: Registry,
  id: SessionId,
  ended: mpsc::UnboundedReceiver<Ending>,
}

/// The account whose registry membership each ending must clear.
const USER: &str = "end-test";

async fn connect(live: &Arc<AtomicUsize>) -> Peer {
  let mut config = SessionConfig::default();
  config.heartbeat = Duration::from_millis(100);
  config.idle_timeout = Duration::from_millis(300);
  let config = config.validate().unwrap();
  let methods = Arc::new(methods(live));
  let registry = Registry::new();
  let sessions = registry.clone();
  let (report, ended) = mpsc::unbounded_channel();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let (sessions, methods, report) = (sessions.clone(), Arc::clone(&methods), report.clone());
    async move {
      let ending = session::run(
        transport,
        &sessions,
        &methods,
        &FixedUser(Principal::for_user(USER)),
        &Arc::new(AllowAll),
      )
      .await;
      report.send(ending).unwrap();
    }
  });
  let (client, server) = tokio::io::duplex(1 << 16);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await.unwrap() });
  let mut request = "ws://localhost/rt".into_client_request().unwrap();
  request
    .headers_mut()
    .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  let (mut socket, _) = client_async(request, client).await.unwrap();
  send(
    &mut socket,
    0,
    0x01,
    vec![
      (14.into(), Cbor::Array(vec![1.into()])),
      (16.into(), Cbor::Array(vec!["cbor".into()])),
      (
        18.into(),
        Cbor::Array(vec!["calls".into(), "streams".into(), "server-calls".into()]),
      ),
      (21.into(), Cbor::Map(vec![(48.into(), (CALLS as u64).into())])),
    ],
    vec![],
  )
  .await;
  let frames = receive(&mut socket).await;
  let [welcome] = frames.as_slice() else {
    panic!("expected one WELCOME: {frames:?}")
  };
  assert_eq!((welcome.stream, welcome.frame_type), (0, 0x02));
  let fields = welcome.header.as_ref().unwrap().as_map().unwrap();
  let (_, id) = fields.iter().find(|(key, _)| *key == Cbor::from(19)).expect("session ID");
  let id = SessionId::parse(id.as_text().unwrap()).unwrap();
  until(|| registry.get(&id).is_some()).await;
  Peer {
    socket,
    registry,
    id,
    ended,
  }
}

enum Trigger {
  Drop,
  Close,
  Idle,
}

async fn check_end(trigger: Trigger) {
  let metrics = tokio::runtime::Handle::current().metrics();
  let baseline = metrics.num_alive_tasks();
  let live = Arc::new(AtomicUsize::new(0));
  let Peer {
    mut socket,
    registry,
    id,
    mut ended,
  } = connect(&live).await;
  assert_eq!(registry.user_sessions(USER), std::slice::from_ref(&id));
  let groups = ["lobby", "room:42"].map(|name| GroupName::parse(name).unwrap());
  for group in &groups {
    assert_eq!(registry.add_to_group(&id, group), Ok(true));
  }
  for index in 0..CALLS {
    let (method, shape) = [("peer/stream", 1), ("peer/collect", 2), ("peer/bidi", 3)][index % 3];
    send(
      &mut socket,
      2 * (index as u64 + 1),
      0x10,
      vec![(2.into(), method.into()), (5.into(), shape.into())],
      vec![0x80],
    )
    .await;
  }
  until(|| live.load(Ordering::SeqCst) == CALLS).await;
  let mut calls = JoinSet::new();
  for _ in 0..CALLS {
    let (registry, id) = (registry.clone(), id.clone());
    calls.spawn(async move {
      registry
        .call(&id, &MethodName::parse(CONFIRM).unwrap(), vec![], CallOptions::default())
        .await
    });
  }
  let mut received = 0;
  while received < CALLS {
    for call in receive(&mut socket).await {
      assert_eq!((call.stream, call.frame_type), (2 * received as u64 + 1, 0x10));
      received += 1;
    }
  }
  assert_eq!(received, CALLS);
  assert_eq!(live.load(Ordering::SeqCst), CALLS);
  let expected = match trigger {
    Trigger::Drop => {
      drop(socket);
      Ending::TransportLost
    }
    Trigger::Close => {
      send(&mut socket, 0, 0x07, vec![(6.into(), 0.into())], vec![]).await;
      Ending::Closed {
        code: CloseCode::Normal,
        by: Side::Client,
        msg: None,
      }
    }
    Trigger::Idle => Ending::Closed {
      code: CloseCode::IdleTimeout,
      by: Side::Server,
      msg: None,
    },
  };
  assert_eq!(ended.recv().await, Some(expected));
  for _ in 0..CALLS {
    let error = calls.join_next().await.unwrap().unwrap().unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::Unavailable, false));
  }
  until(|| metrics.num_alive_tasks() == baseline).await;
  assert_eq!(live.load(Ordering::SeqCst), 0);
  assert!(registry.is_empty());
  assert!(registry.user_sessions(USER).is_empty());
  for group in &groups {
    assert!(registry.group_members(group.as_str()).is_empty(), "{group}");
  }
}

#[tokio::test(start_paused = true)]
async fn ends_every_call_on_a_dropped_socket() {
  timeout(EXPECT_WITHIN, check_end(Trigger::Drop)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn ends_every_call_on_a_client_close() {
  timeout(EXPECT_WITHIN, check_end(Trigger::Close)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn ends_every_call_on_idle_timeout() {
  timeout(EXPECT_WITHIN, check_end(Trigger::Idle)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn refuses_a_call_after_the_session_ended() {
  timeout(EXPECT_WITHIN, async {
    let Peer {
      socket,
      registry,
      id,
      mut ended,
    } = connect(&Arc::new(AtomicUsize::new(0))).await;
    let handle = registry.get(&id).unwrap();
    drop(socket);
    assert_eq!(ended.recv().await, Some(Ending::TransportLost));
    let error = handle
      .call(&MethodName::parse(CONFIRM).unwrap(), vec![], CallOptions::default())
      .await
      .unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
  })
  .await
  .unwrap();
}
