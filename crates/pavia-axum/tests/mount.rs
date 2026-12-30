#[allow(
  dead_code,
  reason = "this binary plays scripts and uses the wire codec, not every runner helper"
)]
#[path = "../../pavia-server/tests/runner/mod.rs"]
mod runner;
mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use ciborium::Value as Cbor;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{self, HeaderValue};
use pavia_axum::router;
use pavia_proto::frame::Auth;
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AuthFailure, Authenticator, Principal, RequestContext};
use pavia_server::manifest::manifest;
use pavia_server::methods::{HandlerContext, MethodName};
use pavia_server::service::{Services, Yields, client, service};
use pavia_server::sessions::{Registry, Target};
use pavia_server::websocket::{Config, Endpoint, Received, SUBPROTOCOL, Serving, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite;

use runner::EXPECT_WITHIN;
use runner::wire::Frame;
use support::log::capture_log;
use support::{
  CountService, Counter, call, get, listen, receive, serving, serving_with_auth, timed_listener, upgrade, upgrade_request,
  welcomed,
};

const CHAT: &str = "/rt";
const ADMIN: &str = "/admin/rt";

fn published(path: &str, name: &str, methods: Services) -> (Router, String) {
  let contract = manifest(name, &methods).unwrap();
  let config = Config::new(path, &ValidConfig::default()).with_manifest(&contract).unwrap();
  (router(serving(config, methods)), contract.render().unwrap())
}

#[service(rename = "chat")]
trait Chat {
  async fn send(&self);
}

#[service(rename = "admin")]
trait Admin {
  async fn kick(&self);
  async fn announce(&self, #[pavia(context)] context: HandlerContext);
}

#[client(rename = "ui")]
trait Ui {
  #[pavia(notify)]
  fn announcement();
}

struct App;

impl Chat for App {
  async fn send(&self) {}
}

impl Admin for App {
  async fn kick(&self) {}

  async fn announce(&self, context: HandlerContext) {
    let method = MethodName::parse("ui/announcement").unwrap();
    context.notify_target(&Target::all(), &method, vec![]).await.unwrap();
  }
}

fn counter_endpoint(path: &str, counter: Arc<Counter>, limit: Option<usize>) -> Endpoint<Serving> {
  let mut services = Services::new();
  services.add(CountService::from(counter)).unwrap().add(UiClient).unwrap();
  let mut config = Config::new(path, &ValidConfig::default());
  if let Some(limit) = limit {
    config.max_groups = limit;
  }
  serving(config, services)
}

async fn invoke(socket: &mut support::Socket, stream: u64, method: &str) -> Cbor {
  call(socket, stream, method).await;
  let frames = receive(socket).await;
  let [result] = frames.as_slice() else {
    panic!("expected one RESULT, got {frames:?}");
  };
  assert_eq!((result.stream, result.frame_type), (stream, 0x13));
  ciborium::from_reader(result.data.as_slice()).unwrap()
}

#[tokio::test]
async fn state_at_mount_survives_calls_and_reconnects() {
  let endpoint = counter_endpoint(CHAT, Default::default(), None);
  let address = listen(router(endpoint)).await;
  let mut first = welcomed(address, CHAT).await;
  assert_eq!(invoke(&mut first, 2, "counter/next").await, Cbor::from(1));
  assert_eq!(invoke(&mut first, 4, "counter/next").await, Cbor::from(2));
  drop(first);
  let mut second = welcomed(address, CHAT).await;
  assert_eq!(invoke(&mut second, 2, "counter/next").await, Cbor::from(3));
}

#[tokio::test]
async fn state_at_mount_shares_the_http_counter() {
  use std::sync::atomic::Ordering;

  use axum::extract::State;
  use axum::routing::get as route;

  let counter = Arc::new(Counter::default());
  let endpoint = counter_endpoint(CHAT, Arc::clone(&counter), None);
  let app = router(endpoint)
    .route(
      "/counter",
      route(async |State(counter): State<Arc<Counter>>| counter.value.fetch_add(1, Ordering::SeqCst).to_string()),
    )
    .with_state(Arc::clone(&counter));
  let address = listen(app).await;
  let mut socket = welcomed(address, CHAT).await;
  assert_eq!(get(address, "/counter").await, (200, "0".to_owned()));
  assert_eq!(invoke(&mut socket, 2, "counter/next").await, Cbor::from(2));
  assert_eq!(get(address, "/counter").await, (200, "2".to_owned()));
  assert_eq!(counter.value.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn state_at_mount_isolates_broadcasts_and_group_limits() {
  let a = counter_endpoint(CHAT, Default::default(), None);
  let b = counter_endpoint(ADMIN, Default::default(), Some(0));
  let address = listen(router(a.clone()).merge(router(b.clone()))).await;
  let mut first = welcomed(address, CHAT).await;
  let mut second = welcomed(address, ADMIN).await;
  assert_eq!(invoke(&mut first, 2, "counter/join").await, Cbor::Bool(true));
  assert_eq!(invoke(&mut second, 2, "counter/join").await, Cbor::Bool(false));
  let method = MethodName::parse("ui/announcement").unwrap();
  for (i, endpoint) in [&a, &b].into_iter().enumerate() {
    let (recipient, other) = if i == 0 {
      (&mut first, &mut second)
    } else {
      (&mut second, &mut first)
    };
    endpoint.context().notify(&Target::all(), &method, vec![]).await.unwrap();
    let frames = receive(recipient).await;
    let [notification] = frames.as_slice() else {
      panic!("expected one NOTIFY, got {frames:?}");
    };
    assert_eq!((notification.stream, notification.frame_type), (0, 0x20));
    assert!(
      notification
        .header
        .as_ref()
        .unwrap()
        .as_map()
        .unwrap()
        .contains(&(2.into(), "ui/announcement".into()))
    );
    assert!(timeout(Duration::from_millis(200), other.next()).await.is_err());
  }
}

async fn two_endpoints() -> (SocketAddr, String, String) {
  let mut chat = Services::new();
  let mut admin = Services::new();
  chat.add(ChatService::new(App)).unwrap();
  admin.add(AdminService::new(App)).unwrap().add(UiClient).unwrap();
  let (chat, chat_body) = published(CHAT, "chat", chat);
  let (admin, admin_body) = published(ADMIN, "admin", admin);
  let address = listen(Router::new().merge(chat).merge(admin)).await;
  (address, chat_body, admin_body)
}

#[tokio::test]
async fn reaches_only_the_services_of_its_endpoint() {
  let (address, _, _) = two_endpoints().await;
  for (path, own, other) in [(CHAT, "chat/send", "admin/kick"), (ADMIN, "admin/kick", "chat/send")] {
    let mut socket = welcomed(address, path).await;
    call(&mut socket, 2, own).await;
    let frames = receive(&mut socket).await;
    assert!(
      matches!(
        frames.as_slice(),
        [Frame {
          stream: 2,
          frame_type: 0x13,
          ..
        }]
      ),
      "{frames:?}"
    );
    call(&mut socket, 4, other).await;
    let frames = receive(&mut socket).await;
    let [
      Frame {
        stream: 4,
        frame_type: 0x14,
        header: Some(Cbor::Map(fields)),
        ..
      },
    ] = frames.as_slice()
    else {
      panic!("expected ERROR for {other} on {path}, got {frames:?}");
    };
    assert!(fields.contains(&(6.into(), 12.into())), "{fields:?}");
    assert!(fields.contains(&(45.into(), true.into())), "{fields:?}");
  }
}

#[tokio::test]
async fn notifies_all_sessions_of_one_endpoint() {
  let (address, _, _) = two_endpoints().await;
  let mut chat = welcomed(address, CHAT).await;
  let mut admin = welcomed(address, ADMIN).await;
  call(&mut admin, 2, "admin/announce").await;
  let mut frames = receive(&mut admin).await;
  if frames.len() == 1 {
    frames.extend(receive(&mut admin).await);
  }
  frames.sort_by_key(|frame| frame.stream);
  let [notify, result] = frames.as_slice() else {
    panic!("expected a NOTIFY and a RESULT, got {frames:?}");
  };
  assert_eq!((notify.stream, notify.frame_type), (0, 0x20));
  let fields = notify.header.as_ref().unwrap().as_map().unwrap();
  assert!(fields.contains(&(2.into(), "ui/announcement".into())));
  assert_eq!((result.stream, result.frame_type), (2, 0x13));
  assert!(timeout(Duration::from_millis(200), chat.next()).await.is_err());
}

#[tokio::test]
async fn public_defaults_leave_the_contract_unpublished() {
  let config = Config::new(CHAT, &ValidConfig::default());
  let address = listen(router(serving(config, Services::new()))).await;
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await.0, 404);
  assert_eq!(get(address, CHAT).await.0, 426);
}

#[tokio::test]
async fn serves_each_endpoint_its_own_manifest() {
  let (address, chat, admin) = two_endpoints().await;
  assert_ne!(chat, admin);
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await, (200, chat));
  assert_eq!(get(address, "/admin/rt/.well-known/pavia/contract").await, (200, admin));
  assert_eq!(get(address, CHAT).await.0, 426);
}

fn observing(path: &str) -> (Router, mpsc::Receiver<Instant>) {
  let (sender, receiver) = mpsc::channel(1);
  let config = Config::new(path, &ValidConfig::default())
    .with_manifest(&manifest("chat", &Services::new()).unwrap())
    .unwrap();
  let endpoint = Endpoint::new(config, move |transport: Transport| {
    let sender = sender.clone();
    async move {
      sender.send(transport.accepted()).await.unwrap();
    }
  });
  (router(endpoint), receiver)
}

async fn refused_upgrade(stream: TcpStream, request: hyper::Request<()>) -> hyper::StatusCode {
  match timeout(EXPECT_WITHIN, client_async(request, stream)).await.unwrap() {
    Err(tungstenite::Error::Http(response)) => response.status(),
    Err(error) => panic!("expected an HTTP refusal, got {error}"),
    Ok(_) => panic!("expected a refused upgrade"),
  }
}

#[tokio::test]
async fn refuses_every_request_without_peer_info() {
  let (log, _guard) = capture_log();
  let (app, mut started) = observing(CHAT);
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let address = listener.local_addr().unwrap();
  tokio::spawn(async move {
    axum::serve(listener, app.into_make_service()).await.unwrap();
  });
  let stream = TcpStream::connect(address).await.unwrap();
  assert_eq!(refused_upgrade(stream, upgrade_request(CHAT)).await, 500);
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await.0, 500);
  assert_eq!(started.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
  assert!(text.contains("pavia_axum::serve"), "{text}");
  assert_eq!(
    text
      .lines()
      .filter(|line| line.contains("ERROR") && line.contains("ConnectInfo<Peer>"))
      .count(),
    1,
    "{text}"
  );
}

#[tokio::test]
async fn logs_once_when_served_without_a_write_bound() {
  let (log, _guard) = capture_log();
  let (app, contract) = published(CHAT, "chat", Services::new());
  let address = listen(app).await;
  let first = TcpStream::connect(address).await.unwrap();
  let second = TcpStream::connect(address).await.unwrap();
  let peers = [first.local_addr().unwrap(), second.local_addr().unwrap()];
  assert_eq!(support::get_on(first, CHAT).await.0, 426);
  assert_eq!(
    support::get_on(second, "/rt/.well-known/pavia/contract").await,
    (200, contract)
  );

  let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
  let errors: Vec<_> = text
    .lines()
    .filter(|line| line.contains("ERROR") && line.contains("Handover"))
    .collect();
  assert_eq!(errors.len(), 1, "{text}");
  let (_, message) = errors[0].split_once("ERROR").unwrap();
  for peer in peers {
    assert!(!message.contains(&peer.ip().to_string()), "{text}");
    assert!(!message.contains(&peer.port().to_string()), "{text}");
  }
}

#[tokio::test]
async fn serves_with_a_write_bound_without_logging_a_missing_handover() {
  let (log, _guard) = capture_log();
  let (app, contract) = published(CHAT, "chat", Services::new());
  let address = timed_listener(app, EXPECT_WITHIN).await;
  assert_eq!(get(address, CHAT).await.0, 426);
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await, (200, contract));
  let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
  assert!(!text.contains("Handover"), "{text}");
}

#[tokio::test]
async fn refuses_other_spellings_of_the_path() {
  let (app, _) = published(CHAT, "chat", Services::new());
  let address = listen(app.fallback(|| async { StatusCode::IM_A_TEAPOT })).await;
  assert_eq!(get(address, CHAT).await.0, 426);
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await.0, 200);
  for path in [
    "/rt/",
    "/rt/x",
    "//rt",
    "/RT",
    "/r%74",
    "/admin/rt/../../rt",
    "/rt/.well-known/pavia/contract/",
    "/rt//.well-known/pavia/contract",
    "/rt/.well-known/pavia/contract/x",
  ] {
    assert_eq!(get(address, path).await.0, 418, "{path}");
  }
}

#[tokio::test]
async fn serves_an_endpoint_whose_path_ends_in_a_slash() {
  let (app, body) = published("/rt/", "chat", Services::new());
  let address = listen(app).await;
  assert_eq!(get(address, "/rt/").await.0, 426);
  assert_eq!(get(address, CHAT).await.0, 404);
  assert_eq!(get(address, "/rt/.well-known/pavia/contract").await, (200, body));
}

#[tokio::test]
async fn mounts_braces_in_a_path_literally() {
  let (app, body) = published("/{rt}", "chat", Services::new());
  let address = listen(app.fallback(|| async { StatusCode::IM_A_TEAPOT })).await;
  assert_eq!(get(address, "/{rt}").await.0, 426);
  assert_eq!(get(address, "/x").await.0, 418);
  assert_eq!(get(address, "/{rt}/.well-known/pavia/contract").await, (200, body));
  assert_eq!(get(address, "/x/.well-known/pavia/contract").await.0, 418);
}

#[test]
#[should_panic(expected = "Path segments must not start with `:`")]
fn panics_on_a_segment_axum_reserves() {
  let _ = Router::new().merge(observing("/:rt").0);
}

#[test]
#[should_panic(expected = "Paths must start with a `/`")]
fn refuses_a_path_without_a_leading_slash() {
  let _ = observing("rt");
}

#[derive(Clone, Debug)]
struct RequestId(u64, &'static str);

struct Released(mpsc::Sender<()>);

impl Drop for Released {
  fn drop(&mut self) {
    let _ = self.0.try_send(());
  }
}

#[derive(Clone)]
struct ReadId(mpsc::Sender<(u64, SocketAddr)>);

impl Authenticator for ReadId {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    tokio::task::yield_now().await;
    let id = context.extension::<RequestId>().unwrap();
    assert!(context.extension::<u128>().is_none());
    assert!(context.extension::<hyper::upgrade::OnUpgrade>().is_none());
    assert!(context.extension::<pavia_server::websocket::Handover>().is_none());
    assert!(context.extension::<axum::extract::OriginalUri>().is_none());
    assert!(id.1 == "extension-marker");
    tracing::info!(?context, "auth reached");
    self.0.try_send((id.0, context.peer().unwrap())).unwrap();
    Ok(Principal::anonymous())
  }
}

fn marked_request(id: u64) -> hyper::Request<()> {
  let mut request = upgrade_request("/rt?query-marker");
  let headers = request.headers_mut();
  headers.insert("x-request-id", id.into());
  headers.insert(header::COOKIE, HeaderValue::from_static("sid=cookie-marker"));
  headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer auth-marker"));
  headers.insert(header::PROXY_AUTHORIZATION, HeaderValue::from_static("Basic proxy-marker"));
  headers.insert("x-api-key", HeaderValue::from_static("key-marker"));
  headers.insert(
    header::SEC_WEBSOCKET_PROTOCOL,
    HeaderValue::from_static("pavia.1, protocol-marker"),
  );
  request
}

fn id_app() -> (Router, mpsc::Receiver<(u64, SocketAddr)>) {
  let (sender, seen) = mpsc::channel(2);
  let endpoint = serving_with_auth(Config::new(CHAT, &ValidConfig::default()), Services::new(), ReadId(sender));
  let app = router(endpoint).layer(axum::middleware::from_fn(
    |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
      let id = request.headers()["x-request-id"].to_str().unwrap().parse().unwrap();
      request.extensions_mut().insert(RequestId(id, "extension-marker"));
      next.run(request).await
    },
  ));
  (app, seen)
}

async fn with_id(address: SocketAddr, id: u64) -> SocketAddr {
  let stream = TcpStream::connect(address).await.unwrap();
  let peer = stream.local_addr().unwrap();
  let mut socket = support::upgrade_with(stream, marked_request(id)).await;
  support::hello(&mut socket).await;
  assert!(matches!(receive(&mut socket).await.as_slice(), [Frame { frame_type: 2, .. }]));
  peer
}

#[tokio::test]
async fn isolates_simultaneous_upgrades_after_await() {
  let (app, mut seen) = id_app();
  let address = listen(app).await;
  let (one, two) = tokio::join!(with_id(address, 1), with_id(address, 2));
  let mut observed = [seen.try_recv().unwrap(), seen.try_recv().unwrap()];
  observed.sort_unstable();
  assert_eq!(observed, [(1, one), (2, two)]);
}

fn track_release(app: Router) -> (Router, mpsc::Receiver<()>) {
  let (sender, released) = mpsc::channel(1);
  let app = app.layer(axum::middleware::from_fn(
    move |mut request: axum::extract::Request, next: axum::middleware::Next| {
      request.extensions_mut().insert(std::sync::Arc::new(Released(sender.clone())));
      next.run(request)
    },
  ));
  (app, released)
}

async fn absolute_upgrade(address: SocketAddr, target: &str) -> StatusCode {
  use std::fmt::Write;

  let mut request = format!("GET {target} HTTP/1.1\r\n");
  for (name, value) in upgrade_request("/").headers() {
    write!(request, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
  }
  request.push_str("\r\n");
  let mut stream = TcpStream::connect(address).await.unwrap();
  stream.write_all(request.as_bytes()).await.unwrap();
  let mut status = [0; 12];
  timeout(EXPECT_WITHIN, stream.read_exact(&mut status)).await.unwrap().unwrap();
  assert_eq!(&status[..9], b"HTTP/1.1 ");
  StatusCode::from_bytes(&status[9..]).unwrap()
}

/// An absolute-form target of 65,534 bytes, the longest URI the http crate parses.
fn absolute_uri_at_limit() -> String {
  let prefix = "http://localhost?";
  format!("{prefix}{}", "a".repeat(65_534 - prefix.len()))
}

#[tokio::test]
async fn upgrades_an_absolute_target_at_the_uri_limit() {
  let (app, mut started) = observing("/");
  let address = timed_listener(app, EXPECT_WITHIN).await;
  assert_eq!(
    absolute_upgrade(address, &absolute_uri_at_limit()).await,
    StatusCode::SWITCHING_PROTOCOLS
  );
  timeout(EXPECT_WITHIN, started.recv()).await.unwrap().unwrap();
}

#[tokio::test]
async fn redacts_request_values_and_extensions() {
  let (log, _guard) = capture_log();
  let (app, mut seen) = id_app();
  let (app, mut released) = track_release(app);
  let address = timed_listener(app, EXPECT_WITHIN).await;
  let stream = TcpStream::connect(address).await.unwrap();
  let peer = stream.local_addr().unwrap();
  let mut socket = support::upgrade_with(stream, marked_request(7)).await;
  assert_eq!(released.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  support::hello(&mut socket).await;
  assert!(matches!(receive(&mut socket).await.as_slice(), [Frame { frame_type: 2, .. }]));
  assert_eq!(released.try_recv(), Ok(()));
  assert_eq!(seen.try_recv(), Ok((7, peer)));
  let mut request = marked_request(8);
  request
    .headers_mut()
    .insert(header::ORIGIN, HeaderValue::from_static("https://foreign.example"));
  assert_eq!(
    refused_upgrade(TcpStream::connect(address).await.unwrap(), request).await,
    StatusCode::FORBIDDEN
  );
  let mut oversized = marked_request(9);
  oversized
    .headers_mut()
    .insert("x-fill", HeaderValue::from_bytes(&vec![b'a'; 65536]).unwrap());
  assert_eq!(
    refused_upgrade(TcpStream::connect(address).await.unwrap(), oversized).await,
    StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE
  );
  assert_eq!(seen.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  let log = log.lock().unwrap();
  let text = std::str::from_utf8(&log).unwrap();
  assert!(text.contains("auth reached") && text.contains("RequestContext") && text.contains("x-api-key"));
  assert!(!text.contains("-marker"));
}

#[derive(Clone)]
struct CookieAuth(mpsc::Sender<()>);

impl Authenticator for CookieAuth {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    self.0.try_send(()).unwrap();
    match context.cookie("sid") {
      Some("session-one") => Ok(Principal::for_user("u1")),
      _ => Err(AuthFailure::Unauthenticated),
    }
  }
}

const APP_ORIGIN: &str = "https://app.example";

fn cookie_app() -> (Router, Registry, mpsc::Receiver<()>) {
  let (sender, seen) = mpsc::channel(1);
  let allowed = pavia_server::origin::AllowedOrigins::new([APP_ORIGIN]).unwrap();
  let config = Config::new(CHAT, &ValidConfig::default()).with_origins(allowed);
  let endpoint = serving_with_auth(config, Services::new(), CookieAuth(sender));
  let sessions = endpoint.context().sessions().clone();
  (router(endpoint), sessions, seen)
}

fn cookie_request(origin: Option<&'static str>) -> hyper::Request<()> {
  let mut request = upgrade_request(CHAT);
  if let Some(origin) = origin {
    request.headers_mut().insert(header::ORIGIN, HeaderValue::from_static(origin));
  }
  request
    .headers_mut()
    .append(header::COOKIE, HeaderValue::from_static("theme=dark"));
  request
    .headers_mut()
    .append(header::COOKIE, HeaderValue::from_static("sid=session-one"));
  request
}

#[tokio::test]
async fn authenticates_split_cookie_as_u1() {
  for origin in [Some(APP_ORIGIN), None] {
    let (app, sessions, mut seen) = cookie_app();
    let address = timed_listener(app, EXPECT_WITHIN).await;
    let mut socket = support::upgrade_with(TcpStream::connect(address).await.unwrap(), cookie_request(origin)).await;
    support::hello(&mut socket).await;
    let frames = receive(&mut socket).await;
    assert!(matches!(
      frames.as_slice(),
      [Frame {
        stream: 0,
        frame_type: 2,
        ..
      }]
    ));
    assert_eq!(seen.try_recv(), Ok(()));
    assert_eq!(sessions.user_sessions("u1").len(), 1);
  }
}

#[tokio::test]
async fn rejects_missing_session_cookie() {
  let (app, sessions, mut seen) = cookie_app();
  let address = listen(app).await;
  let mut socket = support::upgrade_with(TcpStream::connect(address).await.unwrap(), upgrade_request(CHAT)).await;
  support::hello(&mut socket).await;
  let frames = receive(&mut socket).await;
  let [
    Frame {
      stream: 0,
      frame_type: 3,
      header: Some(Cbor::Map(fields)),
      ..
    },
  ] = frames.as_slice()
  else {
    panic!("expected REJECT");
  };
  assert!(fields.contains(&(6.into(), 3.into())));
  assert_eq!(seen.try_recv(), Ok(()));
  assert!(sessions.is_empty());
}

#[tokio::test]
async fn refuses_foreign_cookie_before_authentication() {
  let (app, sessions, mut seen) = cookie_app();
  let address = timed_listener(app, EXPECT_WITHIN).await;
  for oversized in [false, true] {
    let mut request = cookie_request(Some("https://foreign.example"));
    if oversized {
      request
        .headers_mut()
        .insert("x-fill", HeaderValue::from_bytes(&[b'a'; 65536]).unwrap());
    }
    let stream = TcpStream::connect(address).await.unwrap();
    assert_eq!(refused_upgrade(stream, request).await, StatusCode::FORBIDDEN);
    assert_eq!(seen.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    assert!(sessions.is_empty());
  }
}

#[derive(Clone)]
struct Recording(mpsc::Sender<(Option<SocketAddr>, Vec<u8>)>);

impl Authenticator for Recording {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    let protocol = context.header("sec-websocket-protocol").unwrap().to_vec();
    self.0.try_send((context.peer(), protocol)).unwrap();
    Ok(Principal::anonymous())
  }
}

#[tokio::test]
async fn passes_the_peer_and_upgrade_headers_to_the_authenticator() {
  let (sender, mut seen) = mpsc::channel(1);
  let config = Config::new(CHAT, &ValidConfig::default());
  let app = router(serving_with_auth(config, Services::new(), Recording(sender)));
  for address in [listen(app.clone()).await, timed_listener(app, EXPECT_WITHIN).await] {
    let mut request = upgrade_request(CHAT);
    request
      .headers_mut()
      .insert("x-forwarded-for", HeaderValue::from_static("192.0.2.42"));
    let mut socket = support::upgrade_with(TcpStream::connect(address).await.unwrap(), request).await;
    support::hello(&mut socket).await;
    assert!(matches!(receive(&mut socket).await.as_slice(), [Frame { frame_type: 2, .. }]));
    let (peer, protocol) = seen.try_recv().unwrap();
    assert_eq!(peer, Some(socket.get_ref().local_addr().unwrap()));
    assert_eq!(protocol, SUBPROTOCOL.as_bytes());
  }
}

#[tokio::test]
async fn counts_the_handshake_from_accept() {
  let (app, mut started) = observing(CHAT);
  let address = listen(app).await;
  let connecting = Instant::now();
  let stream = TcpStream::connect(address).await.unwrap();
  tokio::time::sleep(Duration::from_millis(100)).await;
  let upgraded = Instant::now();
  let _socket = upgrade(stream, CHAT).await;
  let accepted = timeout(EXPECT_WITHIN, started.recv()).await.unwrap().unwrap();
  assert!(
    (connecting..upgraded).contains(&accepted),
    "accept outside the window: {:?} after connecting, {:?} before the upgrade",
    accepted.checked_duration_since(connecting),
    upgraded.checked_duration_since(accepted)
  );
}

#[cfg(target_os = "linux")]
async fn listener_with_queued_reset() -> TcpListener {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
  client.set_zero_linger().unwrap();
  drop(client);
  listener
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn refuses_a_peer_without_a_remote_address() {
  let listener = listener_with_queued_reset().await;
  let (stream, _) = timeout(EXPECT_WITHIN, listener.accept()).await.unwrap().unwrap();
  assert!(pavia_axum::Peer::from_tcp(&stream).is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn keeps_accepting_after_a_client_resets_before_accept() {
  let listener = listener_with_queued_reset().await;
  let address = listener.local_addr().unwrap();

  let (app, _) = published(CHAT, "chat", Services::new());
  tokio::spawn(pavia_axum::serve(listener, app, EXPECT_WITHIN));
  assert_eq!(get(address, CHAT).await.0, 426);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn returns_the_accept_error_when_the_listener_shuts_down() {
  use std::os::fd::AsFd;

  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let fd = listener.as_fd().try_clone_to_owned().unwrap();
  std::net::TcpStream::from(fd).shutdown(std::net::Shutdown::Both).unwrap();
  let result = timeout(EXPECT_WITHIN, pavia_axum::serve(listener, Router::new(), EXPECT_WITHIN))
    .await
    .expect("the listener kept accepting after shutdown");
  assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn serves_other_clients_while_a_request_head_is_incomplete() {
  let config = Config::new(CHAT, &ValidConfig::default());
  let app = router(serving(config, Services::new())).route("/health", axum::routing::get(|| async { "ok" }));
  let address = timed_listener(app, EXPECT_WITHIN * 2).await;
  let mut stalled = TcpStream::connect(address).await.unwrap();
  stalled.write_all(b"GET /health HTTP/1.1\r\n").await.unwrap();
  timeout(EXPECT_WITHIN, async {
    assert_eq!(get(address, "/health").await, (200, "ok".to_owned()));
    let _socket = welcomed(address, CHAT).await;
  })
  .await
  .expect("the partial request blocked another connection");
}

#[tokio::test]
async fn serves_through_an_accept_loop_with_a_header_timeout() {
  let config = Config::new(CHAT, &ValidConfig::default());
  let app = router(serving(config, Services::new()));
  let limit = Duration::from_millis(200);
  let address = timed_listener(app, limit).await;
  let started = Instant::now();
  let mut stream = TcpStream::connect(address).await.unwrap();
  stream.write_all(b"GET /rt HTTP/1.1\r\n").await.unwrap();
  let mut rest = Vec::new();
  timeout(EXPECT_WITHIN, stream.read_to_end(&mut rest))
    .await
    .expect("the connection stayed open")
    .unwrap();
  assert!(started.elapsed() >= limit);
}

#[tokio::test]
async fn answers_back_to_back_messages_without_waiting_for_an_ack() {
  const ROUND_TRIPS: u32 = 100;
  const SLOW_ROUND_TRIP: Duration = Duration::from_millis(30);

  let config = Config::new(CHAT, &ValidConfig::default());
  let endpoint = Endpoint::new(config, |mut transport: Transport| async move {
    while let Some(Ok(Received::Binary(message))) = transport.recv().await {
      transport.send(message.clone()).await.unwrap();
      transport.send(message).await.unwrap();
    }
  });
  let stream = TcpStream::connect(listen(router(endpoint)).await).await.unwrap();
  stream.set_nodelay(true).unwrap();
  let mut socket = upgrade(stream, CHAT).await;
  let mut slow = 0;
  let message = tungstenite::Message::binary(&b"x"[..]);
  for _ in 0..ROUND_TRIPS {
    let start = Instant::now();
    timeout(EXPECT_WITHIN, async {
      socket.send(message.clone()).await.unwrap();
      for _ in 0..2 {
        assert_eq!(socket.next().await.unwrap().unwrap(), message);
      }
    })
    .await
    .expect("the round trip finished");
    if start.elapsed() >= SLOW_ROUND_TRIP {
      slow += 1;
    }
  }
  assert!(
    slow < ROUND_TRIPS / 2,
    "{slow} of {ROUND_TRIPS} round trips took {SLOW_ROUND_TRIP:?} or more"
  );
}

#[test]
fn plays_the_abuse_and_handshake_scripts_through_the_mount() {
  use runner::{Mode, Script, Verdict};

  #[service(rename = "abuse")]
  trait Abuse {
    async fn hold(&self, #[pavia(yields)] stream: Yields<u32>);
  }

  struct Pending;

  impl Abuse for Pending {
    async fn hold(&self, _stream: Yields<u32>) {
      std::future::pending().await
    }
  }

  let endpoint = || {
    let mut methods = Services::new();
    methods.add(AbuseService::new(Pending)).unwrap();
    serving(Config::new(CHAT, &ValidConfig::default()), methods)
  };
  let runtime = tokio::runtime::Builder::new_multi_thread()
    .worker_threads(2)
    .enable_all()
    .build()
    .unwrap();
  let address = runtime.block_on(listen(router(endpoint())));
  let granted = ["calls", "streams"];
  let mut passed = Vec::new();
  for file in ["abuse.json", "handshake.json"] {
    let doc = pavia_vectors::load(&pavia_vectors::vectors_dir().join("scripts").join(file));
    for case in doc["cases"].as_array().unwrap() {
      let script = Script::parse(case).unwrap();
      let mounted = runner::run_at(&script, address, CHAT, &granted);
      let direct = runner::run(&script, Mode::Socket, endpoint(), &granted);
      match (&mounted, &direct) {
        (Ok(Verdict::Passed), Ok(Verdict::Passed)) => passed.push(script.id.clone()),
        (Ok(Verdict::Skipped(a)), Ok(Verdict::Skipped(b))) if a.as_str() == b.as_str() => {}
        (Err(a), Err(b)) if (a.step, a.verb) == (b.step, b.verb) => {}
        _ => panic!("{} mounted {mounted:?}, standalone {direct:?}", script.id),
      }
      if matches!(script.id.as_str(), "credit-overflow" | "hello-welcome-ping") {
        assert_eq!(direct, Ok(Verdict::Passed), "{}", script.id);
      }
    }
  }
  for id in ["credit-overflow", "hello-welcome-ping"] {
    assert!(passed.iter().any(|case| case == id), "missing {id}");
  }
}

#[tokio::test]
async fn does_not_negotiate_permessage_deflate() {
  let (app, _started) = observing(CHAT);
  let address = listen(app).await;
  let mut request = upgrade_request(CHAT);
  request.headers_mut().insert(
    header::SEC_WEBSOCKET_EXTENSIONS,
    HeaderValue::from_static("permessage-deflate"),
  );
  let stream = TcpStream::connect(address).await.unwrap();
  let (_socket, response) = timeout(EXPECT_WITHIN, client_async(request, stream)).await.unwrap().unwrap();
  assert_eq!(response.status(), 101);
  assert!(!response.headers().contains_key(header::SEC_WEBSOCKET_EXTENSIONS));
}

#[tokio::test]
async fn refuses_a_message_over_the_cap_from_its_header() {
  let config = Config::new(CHAT, &ValidConfig::default());
  let length = u64::try_from(config.max_message()).unwrap() + 1;
  let address = listen(router(serving(config, Services::new()))).await;
  let mut socket = welcomed(address, CHAT).await;
  let mut header = vec![0x82, 0xff];
  header.extend(length.to_be_bytes());
  header.extend([0; 4]);
  socket.get_mut().write_all(&header).await.unwrap();
  let close = timeout(EXPECT_WITHIN, async {
    while let Some(message) = socket.next().await {
      if let tungstenite::Message::Close(Some(close)) = message.unwrap() {
        return close.code;
      }
    }
    panic!("missing WebSocket close");
  })
  .await
  .expect("the server waited for the payload");
  assert_eq!(u16::from(close), 4001);
}

#[tokio::test]
async fn refuses_a_foreign_origin_by_default() {
  let (app, mut started) = observing(CHAT);
  let stream = TcpStream::connect(listen(app).await).await.unwrap();
  let mut request = upgrade_request(CHAT);
  request
    .headers_mut()
    .insert(header::ORIGIN, HeaderValue::from_static("https://evil.example"));
  assert_eq!(refused_upgrade(stream, request).await, StatusCode::FORBIDDEN);
  assert_eq!(started.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn keeps_an_origin_policy_per_mount() {
  let (chat, mut started) = observing(CHAT);
  let allowed = pavia_server::origin::AllowedOrigins::new(["https://app.example"]).unwrap();
  let config = Config::new(ADMIN, &ValidConfig::default()).with_origins(allowed);
  let address = listen(chat.merge(router(serving(config, Services::new())))).await;
  for path in [CHAT, ADMIN] {
    let stream = TcpStream::connect(address).await.unwrap();
    let mut request = upgrade_request(path);
    request
      .headers_mut()
      .insert(header::ORIGIN, HeaderValue::from_static("https://app.example"));
    if path == CHAT {
      assert_eq!(refused_upgrade(stream, request).await, StatusCode::FORBIDDEN);
    } else {
      let (_, response) = timeout(EXPECT_WITHIN, client_async(request, stream)).await.unwrap().unwrap();
      assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
      assert_eq!(response.headers()[header::SEC_WEBSOCKET_PROTOCOL], SUBPROTOCOL);
    }
  }
  assert_eq!(started.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn answers_too_early_for_early_data() {
  let (app, mut started) = observing(CHAT);
  let stream = TcpStream::connect(listen(app).await).await.unwrap();
  let mut request = upgrade_request(CHAT);
  request.headers_mut().insert("early-data", HeaderValue::from_static("1"));
  assert_eq!(refused_upgrade(stream, request).await, 425);
  assert_eq!(started.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}
