//! Route construction, HTTP requests over persistent loopback connections,
//! connecting through each accept loop and a unary call on a welcomed session.
//! `axum/loopback/uri_too_long` checks the 414 response when rebuilding a URI adds a slash.
//! `axum/tcp/connect_extension` reads a tower extension during authentication.
//! `axum/tcp/app` reads a 1 MiB application response through `pavia_axum::serve`.

use std::hint::black_box;
use std::net::SocketAddr;
use std::time::Duration;

#[allow(dead_code, reason = "the benchmarks use the runner's wire codec and wait bound")]
#[path = "../../pavia-server/tests/runner/mod.rs"]
mod runner;
#[allow(dead_code, reason = "only the mount tests need the log capture and one-shot requests")]
#[path = "../tests/support/mod.rs"]
mod support;

use axum::body::Bytes;
use axum::routing::get;
use criterion::{Criterion, criterion_group, criterion_main};
use pavia_axum::router;
use pavia_proto::data::Value;
use pavia_proto::frame::Auth;
use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AuthFailure, Authenticator, Principal, RequestContext};
use pavia_server::manifest::manifest;
use pavia_server::methods::{Handler, MethodEntry, MethodRegistry};
use pavia_server::websocket::Config;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};

use runner::wire::Frame;
use support::{call, listen, receive, serving, timed_listener, welcomed};

const PATH: &str = "/rt";
const METHOD: &str = "bench/ping";

async fn response(client: &mut BufReader<TcpStream>, request: &[u8], status: &str, body: &[u8]) {
  client.get_mut().write_all(request).await.unwrap();
  let mut line = String::new();
  client.read_line(&mut line).await.unwrap();
  assert_eq!(line, status);
  let mut length = None;
  loop {
    line.clear();
    assert_ne!(client.read_line(&mut line).await.unwrap(), 0);
    if line == "\r\n" {
      break;
    }
    if let Some(value) = line.strip_prefix("content-length: ") {
      length = Some(value.trim().parse::<usize>().unwrap());
    }
  }
  assert_eq!(length, Some(body.len()));
  let mut received = vec![0; body.len()];
  client.read_exact(&mut received).await.unwrap();
  assert_eq!(received, body);
}

fn http(c: &mut Criterion, runtime: &Runtime, address: SocketAddr, name: &str, path: &str, status: &str, body: &[u8]) {
  let stream = runtime.block_on(TcpStream::connect(address)).unwrap();
  stream.set_nodelay(true).unwrap();
  let mut client = BufReader::new(stream);
  let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
  let mut round_trip = || runtime.block_on(response(&mut client, request.as_bytes(), status, body));
  round_trip();
  c.bench_function(name, |b| b.iter(&mut round_trip));
}

async fn connect(address: SocketAddr) {
  let socket = welcomed(address, PATH).await;
  socket.get_ref().set_zero_linger().unwrap();
}

#[derive(Clone)]
struct RequestId(u64);

#[derive(Clone)]
struct ReadId;

impl Authenticator for ReadId {
  fn schemes(&self) -> &[String] {
    &[]
  }

  async fn authenticate(&self, _: Option<&Auth>, context: &RequestContext) -> Result<Principal, AuthFailure> {
    assert_eq!(context.extension::<RequestId>().unwrap().0, 42);
    Ok(Principal::anonymous())
  }
}

fn axum_benches(c: &mut Criterion) {
  let mut methods = MethodRegistry::new();
  let ping = Handler::new(0, |_| async { Value::Null });
  methods.register_server_method(METHOD, MethodEntry::call(ping)).unwrap();
  let contract = manifest("bench", &methods).unwrap();
  let body = contract.render().unwrap();
  let config = Config::new(PATH, &ValidConfig::default()).with_manifest(&contract).unwrap();
  let contract_path = config.contract_path();
  let endpoint = serving(config, methods.clone());
  c.bench_function("axum/router", |b| b.iter(|| router::<(), _, _>(black_box(endpoint.clone()))));

  let runtime = Builder::new_current_thread().enable_all().build().unwrap();
  let address = runtime.block_on(listen(router(endpoint.clone())));
  http(
    c,
    &runtime,
    address,
    "axum/loopback/upgrade_required",
    PATH,
    "HTTP/1.1 426 Upgrade Required\r\n",
    &[],
  );
  http(
    c,
    &runtime,
    address,
    "axum/loopback/contract",
    &contract_path,
    "HTTP/1.1 200 OK\r\n",
    body.as_bytes(),
  );

  let root = serving(Config::new("/", &ValidConfig::default()), MethodRegistry::new());
  let root_address = runtime.block_on(listen(router(root)));
  http(
    c,
    &runtime,
    root_address,
    "axum/loopback/uri_too_long",
    &support::absolute_uri_at_limit(),
    "HTTP/1.1 414 URI Too Long\r\n",
    &[],
  );

  let missing = runtime.block_on(async {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = router(endpoint.clone());
    tokio::spawn(async move {
      axum::serve(listener, app.into_make_service()).await.unwrap();
    });
    address
  });
  http(
    c,
    &runtime,
    missing,
    "axum/loopback/missing_peer",
    PATH,
    "HTTP/1.1 500 Internal Server Error\r\n",
    &[],
  );

  let bounded = runtime.block_on(timed_listener(router(endpoint), Duration::from_secs(10)));
  c.bench_function("axum/tcp/connect", |b| b.iter(|| runtime.block_on(connect(address))));
  c.bench_function("axum/tcp/serve", |b| b.iter(|| runtime.block_on(connect(bounded))));

  let with_id = support::serving_with_auth(
    Config::new(PATH, &ValidConfig::default()),
    methods.clone(),
    ReadId,
    pavia_server::sessions::Registry::new(),
  );
  let app = router(with_id).layer(axum::Extension(RequestId(42)));
  let with_extension = runtime.block_on(timed_listener(app, Duration::from_secs(10)));
  runtime.block_on(connect(with_extension));
  c.bench_function("axum/tcp/connect_extension", |b| {
    b.iter(|| runtime.block_on(connect(with_extension)))
  });

  let large = contract.docs("x".repeat(1 << 20));
  let body = large.render().unwrap();
  assert!(body.len() > 1 << 20);
  let config = Config::new(PATH, &ValidConfig::default()).with_manifest(&large).unwrap();
  let app_body = Bytes::from(vec![b'x'; 1 << 20]);
  let app = router(serving(config, methods)).route("/app", get(app_body.clone()));
  let address_large = runtime.block_on(timed_listener(app, Duration::from_secs(10)));
  http(
    c,
    &runtime,
    address_large,
    "axum/tcp/contract",
    &contract_path,
    "HTTP/1.1 200 OK\r\n",
    body.as_bytes(),
  );

  http(
    c,
    &runtime,
    address_large,
    "axum/tcp/app",
    "/app",
    "HTTP/1.1 200 OK\r\n",
    &app_body,
  );

  let mut socket = runtime.block_on(welcomed(address, PATH));
  socket.get_ref().set_nodelay(true).unwrap();
  let mut stream = 0;
  c.bench_function("axum/tcp/call", |b| {
    b.iter(|| {
      runtime.block_on(async {
        stream += 2;
        call(&mut socket, stream, METHOD).await;
        let frames = receive(&mut socket).await;
        assert!(
          matches!(frames.as_slice(), [Frame { stream: id, frame_type: 0x13, .. }] if *id == stream),
          "{frames:?}"
        );
      })
    });
  });
}

criterion_group!(benches, axum_benches);
criterion_main!(benches);
