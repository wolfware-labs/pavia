use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use ciborium::Value as Cbor;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{self, HeaderValue};
use pavia_axum::Peer;
use pavia_server::auth::{AllowAll, Authenticator, Permissive};
use pavia_server::service::Services;
use pavia_server::websocket::{Config, Endpoint, SUBPROTOCOL, Serving};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

use crate::runner::EXPECT_WITHIN;
use crate::runner::wire::{self, Frame};

pub mod log;

#[derive(Default)]
pub struct Counter {
  pub value: std::sync::atomic::AtomicU32,
}

#[pavia_server::service::service(rename = "counter")]
pub trait Count {
  async fn next(&self) -> u32;
  async fn join(&self, #[pavia(context)] context: pavia_server::methods::HandlerContext) -> bool;
}

impl Count for Counter {
  async fn next(&self) -> u32 {
    self.value.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
  }

  async fn join(&self, context: pavia_server::methods::HandlerContext) -> bool {
    let group = pavia_server::sessions::GroupName::parse("room").unwrap();
    context.join_group(&group).unwrap_or(false)
  }
}

pub type Socket = WebSocketStream<TcpStream>;

pub fn serving(config: Config, methods: Services) -> Endpoint<Serving> {
  serving_with_auth(config, methods, Permissive)
}

pub fn serving_with_auth(config: Config, methods: Services, auth: impl Authenticator + 'static) -> Endpoint<Serving> {
  Endpoint::serving(config, methods, auth, AllowAll)
}

pub async fn listen(app: Router) -> SocketAddr {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(async move {
    axum::serve(listener, app.into_make_service_with_connect_info::<Peer>())
      .await
      .unwrap();
  });
  address
}

pub async fn timed_listener(app: Router, limit: Duration) -> SocketAddr {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(async move {
    pavia_axum::serve(listener, app, limit).await.unwrap();
  });
  address
}

pub fn upgrade_request(path: &str) -> hyper::Request<()> {
  let mut request = format!("ws://localhost{path}").into_client_request().unwrap();
  request
    .headers_mut()
    .insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  request
}

pub async fn upgrade(stream: TcpStream, path: &str) -> Socket {
  upgrade_with(stream, upgrade_request(path)).await
}

pub async fn upgrade_with(stream: TcpStream, request: hyper::Request<()>) -> Socket {
  timeout(EXPECT_WITHIN, client_async(request, stream))
    .await
    .unwrap()
    .unwrap()
    .0
}

pub async fn welcomed(address: SocketAddr, path: &str) -> Socket {
  let mut socket = upgrade(TcpStream::connect(address).await.unwrap(), path).await;
  hello(&mut socket).await;
  let frames = receive(&mut socket).await;
  assert!(
    matches!(
      frames.as_slice(),
      [Frame {
        stream: 0,
        frame_type: 0x02,
        ..
      }]
    ),
    "{frames:?}"
  );
  socket
}

pub async fn hello(socket: &mut Socket) {
  send(
    socket,
    0,
    0x01,
    vec![
      (14.into(), Cbor::Array(vec![1.into()])),
      (16.into(), Cbor::Array(vec!["cbor".into()])),
      (18.into(), Cbor::Array(vec!["calls".into()])),
    ],
    vec![],
  )
  .await;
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

pub async fn call(socket: &mut Socket, stream: u64, method: &str) {
  send(
    socket,
    stream,
    0x10,
    vec![(2.into(), method.into()), (5.into(), 0.into())],
    vec![0x80],
  )
  .await;
}

pub async fn receive(socket: &mut Socket) -> Vec<Frame> {
  let Some(Ok(Message::Binary(bytes))) = timeout(EXPECT_WITHIN, socket.next()).await.unwrap() else {
    panic!("expected a binary message");
  };
  wire::decode(&bytes).unwrap()
}

pub async fn get(address: SocketAddr, path: &str) -> (u16, String) {
  get_on(TcpStream::connect(address).await.unwrap(), path).await
}

pub async fn get_on(mut stream: TcpStream, path: &str) -> (u16, String) {
  let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
  stream.write_all(request.as_bytes()).await.unwrap();
  let mut response = String::new();
  timeout(EXPECT_WITHIN, stream.read_to_string(&mut response))
    .await
    .unwrap()
    .unwrap();
  let (headers, body) = response.split_once("\r\n\r\n").unwrap();
  (headers.split_whitespace().nth(1).unwrap().parse().unwrap(), body.to_owned())
}
