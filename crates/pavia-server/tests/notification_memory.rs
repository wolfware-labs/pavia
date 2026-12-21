#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;

use std::sync::Arc;

use ciborium::Value as Cbor;
use futures_util::SinkExt;
use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::service::Services;
use pavia_server::sessions::Registry;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use runner::wire::{Frame, encode};
use support::{EXPECT_WITHIN, Socket, endpoint, receive, send, welcomed};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const WAITERS: usize = 32;
const METHOD: &str = "test/wait";

fn notification(name: &str, data: Vec<u8>) -> Vec<u8> {
  encode(&Frame {
    stream: 0,
    frame_type: 0x20,
    flags: 0,
    header: Some(Cbor::Map(vec![(2.into(), name.into())])),
    data,
  })
  .unwrap()
}

async fn barrier(socket: &mut Socket, stream: u64) {
  send(
    socket,
    stream,
    0x10,
    vec![(2.into(), "test/ping".into()), (5.into(), 0.into())],
    vec![0x80],
  )
  .await;
  let reply = receive(socket).await;
  assert_eq!(reply.len(), 1);
  assert_eq!((reply[0].stream, reply[0].frame_type), (stream, 0x13));
}

async fn fill_queue() {
  let mut services = Services::new();
  let wait = Handler::new(1, |_| std::future::pending());
  register_server_method(&mut services, METHOD, MethodEntry::notify(wait)).unwrap();
  let ping = Handler::new(0, |_| async { Value::Null });
  register_server_method(&mut services, "test/ping", MethodEntry::call(ping)).unwrap();

  let mut data = vec![0x81, 0x99, 0x10, 0x00];
  data.resize(4 + 4096, 0xf6);
  let budget = WAITERS * (256 + METHOD.len() + data.len());
  let mut config = SessionConfig::default();
  config.max_pending_notifications = WAITERS;
  config.max_pending_notify_bytes = budget;
  let registry = Registry::new();
  let server = endpoint(registry.clone(), Arc::new(services), config);
  let (mut socket, _) = welcomed(&server, &registry, 1, None).await;
  let mut batch = notification("test/unknown", vec![0; 32 * 1024]);
  batch.extend(notification(METHOD, data));
  socket
    .send(Message::binary(notification(METHOD, vec![0x81, 0xf6])))
    .await
    .unwrap();
  barrier(&mut socket, 2).await;
  let before = dhat::HeapStats::get().curr_bytes;
  for _ in 0..WAITERS {
    socket.send(Message::binary(batch.clone())).await.unwrap();
  }
  barrier(&mut socket, 4).await;
  let retained = dhat::HeapStats::get().curr_bytes.saturating_sub(before);
  assert!(
    retained <= budget + 256 * 1024,
    "retained {retained} bytes for {budget} charged bytes"
  );
  socket.send(Message::binary(batch)).await.unwrap();
  let close = receive(&mut socket).await;
  assert_eq!(close[0].frame_type, 0x07);
  let header = close[0].header.as_ref().unwrap().as_map().unwrap();
  assert!(header.contains(&(6.into(), 10.into())));
}

#[test]
fn waiting_notifications_retain_only_their_encoded_arguments() {
  let _profiler = dhat::Profiler::builder().testing().build();
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
  runtime.block_on(async { timeout(EXPECT_WITHIN, fill_queue()).await.unwrap() });
}
