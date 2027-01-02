//! What the integration test binaries share.

#![allow(dead_code, reason = "integration binaries share the peer helpers they need")]

mod test_user;

use std::sync::Arc;
use std::time::Duration;

use ciborium::Value as Cbor;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use pavia_proto::data::Codec;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::session_id::SessionId;
use pavia_server::auth::AllowAll;
use pavia_server::service::Services;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Accept, Config, Endpoint, SUBPROTOCOL, Transport};
use tokio::io::DuplexStream;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

pub use crate::runner::EXPECT_WITHIN;
use crate::runner::wire::{self, Frame};
pub(crate) use test_user::TestUser;

/// A client's in-memory WebSocket connection to a test endpoint.
pub type Socket = WebSocketStream<DuplexStream>;

pub fn endpoint(
  registry: Registry,
  methods: Arc<Services>,
  config: SessionConfig,
) -> Endpoint<impl Fn(Transport) -> BoxFuture<'static, ()> + Clone> {
  Endpoint::new(
    Config::new("/rt", &config.validate().unwrap()),
    move |transport| -> BoxFuture<'static, ()> {
      let sessions = registry.clone();
      let methods = Arc::clone(&methods);
      Box::pin(async move {
        pavia_server::__private::run_session(transport, &sessions, &methods, &TestUser::Bearer, &Arc::new(AllowAll)).await;
      })
    },
  )
}

pub async fn invoke(services: Services, method: &str, args: Vec<Cbor>) -> Frame {
  let registry = pavia_server::__private::session_registry();
  let endpoint = endpoint(registry.clone(), Arc::new(services), SessionConfig::default());
  let (mut socket, _) = welcomed(&endpoint, &registry, 1, None).await;
  let mut data = Vec::new();
  ciborium::into_writer(&args, &mut data).unwrap();
  send(
    &mut socket,
    2,
    0x10,
    vec![(2.into(), method.into()), (5.into(), 0.into())],
    data,
  )
  .await;
  let mut frames = timeout(EXPECT_WITHIN, receive(&mut socket)).await.unwrap();
  assert_eq!(frames.len(), 1);
  frames.remove(0)
}

/// Sends one frame with the supplied header fields.
pub async fn send(socket: &mut Socket, stream: u64, frame_type: u8, fields: Vec<(Cbor, Cbor)>, data: Vec<u8>) {
  let frame = Frame {
    stream,
    frame_type,
    flags: 0,
    header: Some(Cbor::Map(fields)),
    data,
  };
  socket.send(Message::binary(wire::encode(&frame).unwrap())).await.unwrap();
}

/// Decodes every frame in the next binary message.
pub async fn receive(socket: &mut Socket) -> Vec<Frame> {
  let Some(Ok(Message::Binary(message))) = socket.next().await else {
    panic!("expected a binary message");
  };
  wire::decode(&message).unwrap()
}

/// Waits for a registry or handler state change.
pub async fn until(condition: impl Fn() -> bool) {
  while !condition() {
    sleep(Duration::from_millis(1)).await;
  }
}

/// Upgrades a connection, sends HELLO and returns the registered session ID from WELCOME.
pub async fn welcomed<H: Accept>(
  endpoint: &Endpoint<H>,
  registry: &Registry,
  max_calls: u64,
  bearer: Option<&str>,
) -> (Socket, SessionId) {
  welcomed_with_codec(endpoint, registry, max_calls, bearer, Codec::Cbor).await
}

pub async fn welcomed_with_codec<H: Accept>(
  endpoint: &Endpoint<H>,
  registry: &Registry,
  max_calls: u64,
  bearer: Option<&str>,
  codec: Codec,
) -> (Socket, SessionId) {
  welcomed_with_calls(endpoint, registry, max_calls, bearer, codec, true).await
}

pub async fn welcomed_with_calls<H: Accept>(
  endpoint: &Endpoint<H>,
  registry: &Registry,
  max_calls: u64,
  bearer: Option<&str>,
  codec: Codec,
  server_calls: bool,
) -> (Socket, SessionId) {
  let endpoint = endpoint.clone();
  let (client, server) = tokio::io::duplex(1 << 16);
  tokio::spawn(async move { endpoint.serve_connection(server, None).await.unwrap() });
  let mut request = "ws://localhost/rt".into_client_request().unwrap();
  request
    .headers_mut()
    .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  let (mut socket, _) = client_async(request, client).await.unwrap();
  let mut capabilities = vec!["calls".into(), "streams".into()];
  if server_calls {
    capabilities.push("server-calls".into());
  }
  let mut fields = vec![
    (14.into(), Cbor::Array(vec![1.into()])),
    (16.into(), Cbor::Array(vec![codec.name().into()])),
    (18.into(), Cbor::Array(capabilities)),
    (21.into(), Cbor::Map(vec![(48.into(), max_calls.into())])),
  ];
  if let Some(token) = bearer {
    fields.push((
      33.into(),
      Cbor::Map(vec![(13.into(), token.into()), (35.into(), "bearer".into())]),
    ));
  }
  send(&mut socket, 0, 0x01, fields, vec![]).await;
  let frames = receive(&mut socket).await;
  let [welcome] = frames.as_slice() else {
    panic!("expected one WELCOME: {frames:?}")
  };
  assert_eq!((welcome.stream, welcome.frame_type), (0, 0x02));
  let fields = welcome.header.as_ref().unwrap().as_map().unwrap();
  let (_, id) = fields.iter().find(|(key, _)| *key == Cbor::from(19)).expect("session ID");
  let id = SessionId::parse(id.as_text().unwrap()).unwrap();
  timeout(EXPECT_WITHIN, until(|| registry.get(&id).is_some()))
    .await
    .expect("registration after WELCOME");
  (socket, id)
}
