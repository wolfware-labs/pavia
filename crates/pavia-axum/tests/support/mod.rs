use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::{Extension, Router};
use ciborium::Value as Cbor;
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use pavia_axum::Peer;
use pavia_server::auth::{AllowAll, Authenticator, Permissive};
use pavia_server::methods::{Handler, MethodRegistry};
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, SUBPROTOCOL, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

use crate::runner::EXPECT_WITHIN;
use crate::runner::wire::{self, Frame};

pub type Socket = WebSocketStream<TcpStream>;

pub fn serving(
  config: Config,
  methods: MethodRegistry<Handler>,
) -> Endpoint<impl Fn(Transport) -> BoxFuture<'static, ()> + Clone> {
  serving_with_auth(config, methods, Permissive)
}

pub fn serving_with_auth(
  config: Config,
  methods: MethodRegistry<Handler>,
  auth: impl Authenticator + Clone + 'static,
) -> Endpoint<impl Fn(Transport) -> BoxFuture<'static, ()> + Clone> {
  let methods = Arc::new(methods);
  let registry = Registry::new();
  Endpoint::new(config, move |transport| -> BoxFuture<'static, ()> {
    let methods = Arc::clone(&methods);
    let registry = registry.clone();
    let auth = auth.clone();
    Box::pin(async move {
      pavia_server::session::run(transport, &registry, &methods, &auth, &Arc::new(AllowAll)).await;
    })
  })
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
    loop {
      let (stream, addr) = listener.accept().await.unwrap();
      let peer = Peer::from_tcp(&stream).unwrap();
      assert_eq!(peer.addr(), addr);
      let service = TowerToHyperService::new(app.clone().layer(Extension(ConnectInfo(peer))));
      tokio::spawn(async move {
        let _ = http1::Builder::new()
          .timer(TokioTimer::new())
          .header_read_timeout(limit)
          .serve_connection(TokioIo::new(stream), service)
          .with_upgrades()
          .await;
      });
    }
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
  timeout(EXPECT_WITHIN, client_async(upgrade_request(path), stream))
    .await
    .unwrap()
    .unwrap()
    .0
}

pub async fn welcomed(address: SocketAddr, path: &str) -> Socket {
  let mut socket = upgrade(TcpStream::connect(address).await.unwrap(), path).await;
  send(
    &mut socket,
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
  let mut stream = TcpStream::connect(address).await.unwrap();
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

pub fn capture_log() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
  let log = Arc::new(Mutex::new(Vec::new()));
  let writer = Arc::clone(&log);
  let subscriber = tracing_subscriber::fmt()
    .with_ansi(false)
    .with_writer(move || Log(Arc::clone(&writer)))
    .finish();
  (log, tracing::subscriber::set_default(subscriber))
}

struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
    self.0.lock().unwrap().extend_from_slice(bytes);
    Ok(bytes.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}
