#[allow(dead_code, reason = "this binary uses the runner's wire codec")]
mod runner;

use std::fmt::Write;
use std::sync::Arc;

use ciborium::Value as Cbor;
use pavia_proto::frame::Auth;
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, AuthFailure, Authenticator, Principal, RequestContext};
use pavia_server::methods::MethodRegistry;
use pavia_server::session::run;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use runner::wire::{self, Frame};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[derive(Default)]
struct Pause {
  entered: Notify,
  resume: Notify,
}

impl Authenticator for Pause {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    self.entered.notify_one();
    self.resume.notified().await;
    assert!(context.header("x-89").is_some());
    Ok(Principal::anonymous())
  }
}

fn pipelined(value_len: usize) -> Vec<u8> {
  let mut request = String::from(concat!(
    "GET /rt HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n",
    "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    "Sec-WebSocket-Protocol: pavia.1\r\n",
  ));
  let value = "a".repeat(value_len);
  for index in 0..90 {
    write!(request, "x-{index:02}: {value}\r\n").unwrap();
  }
  let mut bytes = request.into_bytes();
  let hello = wire::encode(&Frame {
    stream: 0,
    frame_type: 1,
    flags: 0,
    header: Some(Cbor::Map(vec![
      (14.into(), Cbor::Array(vec![1.into()])),
      (16.into(), Cbor::Array(vec!["cbor".into()])),
      (18.into(), Cbor::Array(vec!["calls".into()])),
    ])),
    data: vec![],
  })
  .unwrap();
  assert!(hello.len() <= 125);
  bytes.extend([b'\r', b'\n', 0x82, 0x80 | u8::try_from(hello.len()).unwrap(), 0, 0, 0, 0]);
  bytes.extend(hello);
  bytes
}

struct Live {
  auth: usize,
  welcome: usize,
}

async fn measure(value_len: usize) -> Live {
  let bytes = pipelined(value_len);
  let pause = Arc::new(Pause::default());
  let auth = Arc::clone(&pause);
  let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), move |transport: Transport| {
    let auth = Arc::clone(&auth);
    async move {
      run(
        transport,
        &Registry::new(),
        &MethodRegistry::new(),
        &*auth,
        &Arc::new(AllowAll),
      )
      .await;
    }
  });
  let (mut client, server) = tokio::io::duplex(128 << 10);
  assert_eq!(client.write(&bytes).await.unwrap(), bytes.len());
  let before = dhat::HeapStats::get();
  endpoint.serve_connection(server, None).await.unwrap();
  pause.entered.notified().await;
  let entered = dhat::HeapStats::get();
  pause.resume.notify_one();
  let mut response = [0; 1024];
  let mut n = 0;
  while !response[..n].ends_with(b"\r\n\r\n") {
    response[n] = client.read_u8().await.unwrap();
    n += 1;
  }
  assert!(response.starts_with(b"HTTP/1.1 101"));
  assert_eq!(client.read_u8().await.unwrap(), 0x82);
  let len = match client.read_u8().await.unwrap() {
    126 => usize::from(client.read_u16().await.unwrap()),
    len @ 0..=125 => usize::from(len),
    _ => panic!("expected a short unmasked WELCOME"),
  };
  client.read_exact(&mut response[..len]).await.unwrap();
  let welcomed = dhat::HeapStats::get();
  assert!(matches!(
    wire::decode(&response[..len]).unwrap().as_slice(),
    [Frame { frame_type: 2, .. }]
  ));
  let auth = entered.curr_bytes.saturating_sub(before.curr_bytes);
  let welcome = welcomed.curr_bytes.saturating_sub(before.curr_bytes);
  let allocations = entered.total_blocks - before.total_blocks;
  eprintln!("value_len={value_len} auth={auth} allocations={allocations} welcome={welcome}");
  Live { auth, welcome }
}

fn sample(value_len: usize) -> Live {
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
  runtime.block_on(async { tokio::time::timeout(runner::EXPECT_WITHIN, measure(value_len)).await.unwrap() })
}

#[test]
fn bounds_live_headers_and_releases_them_before_welcome() {
  let _profiler = dhat::Profiler::builder().testing().build();
  let control = sample(1);
  let full = sample(686);
  assert!(full.auth <= control.auth + pavia_server::auth::MAX_REQUEST_HEADER_BYTES);
  assert!(full.welcome <= control.welcome + 1024);
}
