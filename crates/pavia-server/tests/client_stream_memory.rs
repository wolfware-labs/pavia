//! Heap use of the server under client streams (§8.3): what a client can make the session hold is
//! bounded by the credit it was granted, not by how many ITEMs it sends. The test replaces the global
//! allocator with a counting one, so it runs as a test binary of its own.
//!
//! The first case spends the whole credit of `max_calls` streams in one-byte ITEMs. Code that queued
//! one node per item would hold tens of bytes for each of the `CALLS × WINDOW` items, far above
//! `2 × CALLS × WINDOW`, so the bound fails on it. The second case sends zero-byte ITEMs, which spend no
//! credit: code that queued a node per item would keep growing with every message, so the retained
//! growth would pass `ZERO_BYTE_SLACK` after a few of them. The third case keeps the queues of
//! `SLOW_CALLS` streams near full: a handler takes one item at a time, yielding after each, and the
//! client sends the credit that comes back as 16-byte ITEMs at once, until each stream has carried
//! `SLOW_WINDOWS` windows. The heap is sampled after every frame the server sends, and its highest
//! growth stays within the same bound as the first case. The fourth case is the first on `max_calls`
//! bidirectional streams whose handlers take nothing, within the first case's bound. The fifth is the
//! third on bidirectional streams whose handlers return at once: the caller's END is withheld until
//! every window has been sent and its CREDIT has come back, so the flood finishes only if the session
//! discards the items it no longer has a handler for and grants their credit back. The heap stays
//! within the third case's bound, whose factor 2 already counts the capacity a drained queue keeps
//! (the session's item queue is a `VecDeque`, which does not shrink as it drains).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ciborium::Value as Cbor;
use pavia_proto::data::Value;
use pavia_proto::frame::Limits;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::__private::{Accepts, Handler, MethodEntry, Yields, register_server_method};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::HandlerError;
use pavia_server::service::Services;
use pavia_server::session::run;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const CALLS: u64 = 25;
const WINDOW: u64 = Limits::FLOOR;
const MAX_FRAME: u64 = Limits::FLOOR;
const MESSAGE_CAP: usize = 2 * MAX_FRAME as usize;
const FIRST_STREAM: u64 = 2;
/// What one open call may hold besides its items: measured near 2.7 KiB, with a margin.
const PER_STREAM: usize = 4 << 10;
/// The message buffer a session keeps, measured at one message cap, and a few calls' worth of margin.
const SESSION_BUFFERS: usize = MESSAGE_CAP + 4 * PER_STREAM;
const ZERO_BYTE_MESSAGES: usize = 8;
const SLOW_CALLS: u64 = 3;
const SLOW_WINDOWS: u64 = 4;
const SLOW_ITEM_BYTES: u64 = 16;
const CLIENT: u64 = 2;
const BIDI: u64 = 3;
const WAIT: Duration = Duration::from_secs(120);

const HELLO: u8 = 0x01;
const PING: u8 = 0x04;
const PONG: u8 = 0x05;
const CALL: u8 = 0x10;
const ITEM: u8 = 0x11;
const END: u8 = 0x12;
const RESULT: u8 = 0x13;
const CREDIT: u8 = 0x16;
const WELCOME: u8 = 0x02;
const CREDIT_KEY: u64 = 25;

fn varint(value: u64, out: &mut Vec<u8>) {
  match value {
    0..64 => out.push(value as u8),
    64..16_384 => out.extend((value as u16 | 0x4000).to_be_bytes()),
    16_384..1_073_741_824 => out.extend((value as u32 | 0x8000_0000).to_be_bytes()),
    _ => out.extend((value | 0xc000_0000_0000_0000).to_be_bytes()),
  }
}

fn take_varint(input: &mut &[u8]) -> u64 {
  let first = input[0];
  let (bytes, rest) = input.split_at(1 << (first >> 6));
  *input = rest;
  bytes[1..]
    .iter()
    .fold(u64::from(first & 0x3f), |value, byte| (value << 8) | u64::from(*byte))
}

fn cbor(value: &Cbor) -> Vec<u8> {
  let mut bytes = Vec::new();
  ciborium::into_writer(value, &mut bytes).unwrap();
  bytes
}

fn wire(stream: u64, kind: u8, header: &[u8], data: &[u8]) -> Vec<u8> {
  let mut payload = Vec::new();
  varint(header.len() as u64, &mut payload);
  payload.extend(header);
  payload.extend(data);
  let mut out = Vec::new();
  varint(stream, &mut out);
  out.push(kind);
  out.push(0);
  varint(payload.len() as u64, &mut out);
  out.extend(payload);
  out
}

fn key(number: u64) -> Cbor {
  Cbor::from(number)
}

fn hello() -> Vec<u8> {
  let limits = Cbor::Map(vec![(key(40), key(WINDOW)), (key(49), key(MAX_FRAME))]);
  let header = Cbor::Map(vec![
    (key(14), Cbor::Array(vec![key(1)])),
    (key(16), Cbor::Array(vec!["cbor".into()])),
    (key(18), Cbor::Array(vec!["calls".into(), "streams".into()])),
    (key(21), limits),
  ]);
  wire(0, HELLO, &cbor(&header), &[])
}

fn call(stream: u64, method: &str, shape: u64) -> Vec<u8> {
  let header = Cbor::Map(vec![(key(2), method.into()), (key(5), key(shape))]);
  wire(stream, CALL, &cbor(&header), &cbor(&Cbor::Array(vec![])))
}

fn held() -> MethodEntry<Handler> {
  let handler = Handler::client_stream(0, |_, accepts: Accepts, _| async move {
    let held = accepts;
    std::future::pending::<Result<Value, HandlerError<Value>>>()
      .await
      .inspect(|_| drop(held))
  });
  MethodEntry::call(handler)
    .with_shape(Shape::ClientStream)
    .accepts::<u64>()
    .returns::<u64>()
}

fn held_bidi() -> MethodEntry<Handler> {
  let handler = Handler::bidi(0, |_, yields: Yields, accepts: Accepts, _| async move {
    let held = (yields, accepts);
    std::future::pending::<Result<(), HandlerError<Value>>>()
      .await
      .inspect(|()| drop(held))
  });
  MethodEntry::call(handler)
    .with_shape(Shape::Bidirectional)
    .accepts::<u64>()
    .yields::<u64>()
}

fn returns_at_once() -> MethodEntry<Handler> {
  let handler = Handler::bidi(0, |_, _: Yields, _: Accepts, _| async { Ok(()) });
  MethodEntry::call(handler)
    .with_shape(Shape::Bidirectional)
    .accepts::<u64>()
    .yields::<u64>()
}

fn slow_item() -> Vec<u8> {
  let mut item = vec![0x4f];
  item.extend([0; SLOW_ITEM_BYTES as usize - 1]);
  item
}

fn slow() -> MethodEntry<Handler> {
  let handler = Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    let mut count = 0;
    while accepts.next().await?.is_some() {
      count += 1;
      tokio::task::yield_now().await;
    }
    Ok(Value::Unsigned(count))
  });
  MethodEntry::call(handler)
    .with_shape(Shape::ClientStream)
    .accepts::<u64>()
    .returns::<u64>()
}

async fn listen() -> SocketAddr {
  let mut config = SessionConfig::default();
  config.max_frame = MAX_FRAME;
  config.window = WINDOW;
  config.max_calls = CALLS;
  let config = config.validate().unwrap();
  let mut methods = Services::new();
  register_server_method(&mut methods, "peer/hold", held()).unwrap();
  register_server_method(&mut methods, "peer/slow", slow()).unwrap();
  register_server_method(&mut methods, "peer/hold_bidi", held_bidi()).unwrap();
  register_server_method(&mut methods, "peer/ends_at_once", returns_at_once()).unwrap();
  let methods = Arc::new(methods);
  let registry = Registry::new();
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let registry = registry.clone();
    let methods = Arc::clone(&methods);
    async move {
      run(transport, &registry, &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(endpoint.serve(listener));
  address
}

async fn upgraded(address: SocketAddr) -> TcpStream {
  let mut stream = TcpStream::connect(address).await.unwrap();
  let request = concat!(
    "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
    "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    "Sec-WebSocket-Protocol: pavia.1\r\n\r\n",
  );
  stream.write_all(request.as_bytes()).await.unwrap();
  let mut head = Vec::new();
  while !head.ends_with(b"\r\n\r\n") {
    head.push(stream.read_u8().await.unwrap());
  }
  assert!(head.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&head));
  stream
}

fn header(first: u8, length: u64) -> Vec<u8> {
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

fn ws_frame(first: u8, payload: &[u8]) -> Vec<u8> {
  let mut frame = header(first, payload.len() as u64);
  frame.extend(payload);
  frame
}

async fn send(stream: &mut TcpStream, message: &[u8]) {
  assert!(message.len() <= MESSAGE_CAP);
  let parts: Vec<&[u8]> = message.chunks(MAX_FRAME as usize).collect();
  let last = parts.len() - 1;
  for (index, part) in parts.iter().enumerate() {
    let first = match (index, index == last) {
      (0, true) => 0x82,
      (0, false) => 0x02,
      (_, true) => 0x80,
      (_, false) => 0x00,
    };
    stream.write_all(&ws_frame(first, part)).await.unwrap();
  }
}

async fn receive(stream: &mut TcpStream) -> Vec<(u64, u8)> {
  let frames = receive_frames(stream).await;
  frames.into_iter().map(|(id, kind, _)| (id, kind)).collect()
}

fn credit_of(header: &[u8]) -> u64 {
  let Cbor::Map(entries) = ciborium::from_reader::<Cbor, _>(header).unwrap() else {
    panic!("a CREDIT header is a map");
  };
  let (_, credit) = entries
    .into_iter()
    .find(|(name, _)| *name == key(CREDIT_KEY))
    .expect("a credit");
  u64::try_from(credit.as_integer().expect("an integer")).unwrap()
}

async fn receive_frames(stream: &mut TcpStream) -> Vec<(u64, u8, Vec<u8>)> {
  let mut prefix = [0u8; 2];
  stream.read_exact(&mut prefix).await.unwrap();
  let length = match prefix[1] & 0x7f {
    126 => u64::from(stream.read_u16().await.unwrap()),
    127 => stream.read_u64().await.unwrap(),
    short => u64::from(short),
  };
  let mut payload = vec![0; usize::try_from(length).unwrap()];
  stream.read_exact(&mut payload).await.unwrap();
  let mut rest = &payload[..];
  let mut kinds = Vec::new();
  while !rest.is_empty() {
    let id = take_varint(&mut rest);
    let kind = rest[0];
    rest = &rest[2..];
    let length = usize::try_from(take_varint(&mut rest)).unwrap();
    let (payload, after) = rest.split_at(length);
    rest = after;
    let mut body = payload;
    let header_length = if body.is_empty() {
      0
    } else {
      usize::try_from(take_varint(&mut body)).unwrap()
    };
    kinds.push((id, kind, body[..header_length].to_vec()));
  }
  kinds
}

async fn expect(stream: &mut TcpStream, wanted: (u64, u8)) {
  let seen = tokio::time::timeout(WAIT, async {
    loop {
      if receive(stream).await.contains(&wanted) {
        return;
      }
    }
  })
  .await;
  assert!(seen.is_ok(), "the server never sent {wanted:?}");
}

async fn session(address: SocketAddr) -> TcpStream {
  let mut stream = upgraded(address).await;
  send(&mut stream, &hello()).await;
  expect(&mut stream, (0, WELCOME)).await;
  stream
}

async fn round_trip(stream: &mut TcpStream) {
  send(stream, &wire(0, PING, &[], &[])).await;
  expect(stream, (0, PONG)).await;
}

fn heap() -> usize {
  dhat::HeapStats::get().curr_bytes
}

fn item_stream(index: u64) -> u64 {
  FIRST_STREAM + 2 * index
}

async fn spend_credit(stream: &mut TcpStream, method: &str, shape: u64) {
  let calls: Vec<u8> = (0..CALLS).flat_map(|index| call(item_stream(index), method, shape)).collect();
  send(stream, &calls).await;
  for index in 0..CALLS {
    send_items(stream, item_stream(index), WINDOW as usize, &[0x00]).await;
  }
  round_trip(stream).await;
}

async fn send_items(stream: &mut TcpStream, on: u64, count: usize, data: &[u8]) {
  let one = wire(on, ITEM, &[], data);
  let per_message = MESSAGE_CAP / one.len();
  let mut left = count;
  while left > 0 {
    let now = left.min(per_message);
    send(stream, &one.repeat(now)).await;
    left -= now;
  }
}

async fn refill_as_credit_returns(stream: &mut TcpStream, method: &str, shape: u64) -> usize {
  let calls: Vec<u8> = (0..SLOW_CALLS)
    .flat_map(|index| call(item_stream(index), method, shape))
    .collect();
  send(stream, &calls).await;
  let before = heap();
  let per_window = (WINDOW / SLOW_ITEM_BYTES) as usize;
  let mut left = vec![(SLOW_WINDOWS - 1) as usize * per_window; SLOW_CALLS as usize];
  let mut credited = vec![0u64; SLOW_CALLS as usize];
  let sent = SLOW_WINDOWS * WINDOW;
  for index in 0..SLOW_CALLS {
    send_items(stream, item_stream(index), per_window, &slow_item()).await;
  }
  let mut peak = 0;
  let mut ended = false;
  let mut results = 0;
  while shape == BIDI || results < SLOW_CALLS {
    for (id, kind, header) in receive_frames(stream).await {
      peak = peak.max(heap().saturating_sub(before));
      match kind {
        CREDIT => {
          let index = ((id - FIRST_STREAM) / 2) as usize;
          credited[index] += credit_of(&header);
          let now = ((credit_of(&header) / SLOW_ITEM_BYTES) as usize).min(left[index]);
          left[index] -= now;
          send_items(stream, id, now, &slow_item()).await;
        }
        RESULT => results += 1,
        PING => send(stream, &wire(0, PONG, &[], &[])).await,
        _ => {}
      }
    }
    let ends = if shape == BIDI {
      credited.iter().all(|credited| *credited == sent)
    } else {
      left.iter().all(|left| *left == 0)
    };
    if !ended && ends {
      ended = true;
      for index in 0..SLOW_CALLS {
        send(stream, &wire(item_stream(index), END, &[], &[])).await;
      }
      if shape == BIDI {
        break;
      }
    }
  }
  round_trip(stream).await;
  peak
}

async fn flood_zero_bytes(stream: &mut TcpStream) {
  send(stream, &call(FIRST_STREAM, "peer/hold", CLIENT)).await;
  let one = wire(FIRST_STREAM, ITEM, &[], &[]);
  let message = one.repeat(MESSAGE_CAP / one.len());
  for _ in 0..ZERO_BYTE_MESSAGES {
    send(stream, &message).await;
  }
  round_trip(stream).await;
}

#[test]
fn holds_what_client_streams_were_granted_in_credit_whatever_the_item_count() {
  let _profiler = dhat::Profiler::builder().testing().build();
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
  runtime.block_on(async {
    let address = listen().await;
    let mut credit = session(address).await;
    let before = heap();
    spend_credit(&mut credit, "peer/hold", CLIENT).await;
    let credit_growth = heap().saturating_sub(before);
    let bound = 2 * CALLS as usize * WINDOW as usize + CALLS as usize * PER_STREAM + SESSION_BUFFERS;

    let mut zero = session(address).await;
    let before = heap();
    flood_zero_bytes(&mut zero).await;
    let zero_growth = heap().saturating_sub(before);
    let mut slow = session(address).await;
    let slow_peak = tokio::time::timeout(WAIT, refill_as_credit_returns(&mut slow, "peer/slow", CLIENT))
      .await
      .expect("the slow calls to be answered");
    let slow_bound = 2 * SLOW_CALLS as usize * WINDOW as usize + SLOW_CALLS as usize * PER_STREAM + SESSION_BUFFERS;
    let mut bidi = session(address).await;
    let before = heap();
    spend_credit(&mut bidi, "peer/hold_bidi", BIDI).await;
    let bidi_growth = heap().saturating_sub(before);
    let mut drained = session(address).await;
    let drained_peak = tokio::time::timeout(WAIT, refill_as_credit_returns(&mut drained, "peer/ends_at_once", BIDI))
      .await
      .expect("the credit of the items after the handlers' END to come back");
    eprintln!("held at most {slow_peak} of {slow_bound} while the handlers took items as credit came back");
    assert!(slow_peak <= slow_bound, "{slow_peak} bytes held, bound {slow_bound}");
    eprintln!("held {bidi_growth} of {bound} by bidi handlers that take nothing");
    assert!(bidi_growth <= bound, "{bidi_growth} bytes held, bound {bound}");
    eprintln!("held at most {drained_peak} of {slow_bound} while the items after the handlers' END were discarded");
    assert!(drained_peak <= slow_bound, "{drained_peak} bytes held, bound {slow_bound}");
    assert!(credit_growth <= bound, "{credit_growth} bytes held, bound {bound}");
    let slack = SESSION_BUFFERS;
    eprintln!("held {credit_growth} of {bound} after the credit, {zero_growth} of {slack} after zero-byte ITEMs");
    assert!(zero_growth <= slack, "{zero_growth} bytes held, slack {slack}");
  });
}
