use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use futures_util::SinkExt;
use pavia_proto::frame::Limits;
use pavia_proto::session::Config as SessionConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::methods::MethodName;
use crate::websocket::{Endpoint, Transport};

pub(crate) const EXPECT_WITHIN: Duration = Duration::from_secs(5);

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
