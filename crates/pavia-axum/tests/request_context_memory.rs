#[allow(dead_code, reason = "this binary uses the runner's wire codec")]
#[path = "../../pavia-server/tests/runner/mod.rs"]
mod runner;
#[allow(dead_code, reason = "this binary uses the mounted handshake helpers")]
mod support;

use std::sync::Arc;

use hyper::header::HeaderValue;
use pavia_axum::router;
use pavia_proto::frame::Auth;
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AuthFailure, Authenticator, MAX_REQUEST_HEADER_BYTES, Principal, RequestContext};
use pavia_server::methods::MethodRegistry;
use pavia_server::sessions::Registry;
use pavia_server::websocket::Config;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;

use runner::wire::Frame;
use support::{hello, listen, receive, serving_with_auth, upgrade_request, upgrade_with};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[derive(Clone, Default)]
struct Pause {
  value_len: usize,
  entered: Arc<Notify>,
  resume: Arc<Notify>,
}

impl Authenticator for Pause {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    self.entered.notify_one();
    self.resume.notified().await;
    assert_eq!(context.header("x-filler").unwrap().len(), self.value_len);
    Ok(Principal::anonymous())
  }
}

struct Live {
  auth: usize,
  welcome: usize,
}

async fn measure(value_len: usize, query_len: usize) -> Live {
  let pause = Pause {
    value_len,
    ..Pause::default()
  };
  let endpoint = serving_with_auth(
    Config::new("/rt", &ValidConfig::default()),
    MethodRegistry::new(),
    pause.clone(),
    Registry::new(),
  );
  let address = listen(router(endpoint)).await;
  let stream = TcpStream::connect(address).await.unwrap();
  let before = dhat::HeapStats::get().curr_bytes;
  let mut request = upgrade_request(&format!("/rt?{}", "q".repeat(query_len)));
  request
    .headers_mut()
    .insert("x-filler", HeaderValue::from_bytes(&vec![b'x'; value_len]).unwrap());
  let mut socket = upgrade_with(stream, request).await;
  hello(&mut socket).await;
  pause.entered.notified().await;
  let auth = dhat::HeapStats::get().curr_bytes.saturating_sub(before);
  pause.resume.notify_one();
  assert!(matches!(receive(&mut socket).await.as_slice(), [Frame { frame_type: 2, .. }]));
  let welcome = dhat::HeapStats::get().curr_bytes.saturating_sub(before);
  Live { auth, welcome }
}

fn sample(value_len: usize, query_len: usize) -> Live {
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
  runtime.block_on(async { timeout(runner::EXPECT_WITHIN, measure(value_len, query_len)).await.unwrap() })
}

#[test]
fn bounds_live_headers_and_releases_them_before_welcome() {
  let _profiler = dhat::Profiler::builder().testing().build();
  let control = sample(1, 1);
  let full = sample(60_000, 1);
  let auth = full.auth.saturating_sub(control.auth);
  let welcome = full.welcome.saturating_sub(control.welcome);
  assert!(auth <= MAX_REQUEST_HEADER_BYTES, "extra bytes during authentication: {auth}");
  assert!(welcome <= 1024, "extra bytes after WELCOME: {welcome}");

  let long_query = sample(1, 60_000);
  let query_auth = long_query.auth.saturating_sub(control.auth);
  let query_welcome = long_query.welcome.saturating_sub(control.welcome);
  assert!(query_auth <= 1024, "extra query bytes during authentication: {query_auth}");
  assert!(query_welcome <= 1024, "extra query bytes after WELCOME: {query_welcome}");
}
