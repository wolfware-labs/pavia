//! Session teardown under sustained bidirectional traffic (§7.7, §7.8, §8.3). The allocator
//! counts live bytes across workers, including clients. A per-thread counter misses frees on a
//! different worker. Recording allocation backtraces under dhat's global lock would measure
//! the profiler during the hour-long run.
//!
//! An empty registry keeps its hash table capacity, bounded by the peak session count. Two waves
//! of 50 sessions on one registry left 4,160 extra bytes in its empty table. Each wave gets its
//! own listener and registry on the same runtime. The trend includes the live measurement registry.
//! The final heap comparison follows teardown and release of each wave's registry.
//! The run holds about two file descriptors per session, so 1,000 sessions need the raised
//! `ulimit -n` set in soak.yml.

#[allow(dead_code, reason = "the soak client uses only the script runner's wire codec")]
mod runner;
mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fmt;
use std::io::{Stdout, Write, stdout};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use ciborium::Value as Cbor;
use futures_util::{SinkExt, StreamExt};
use hyper::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::service::Services;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, SUBPROTOCOL, Transport};
use runner::wire::{self, Frame};
use support::EXPECT_WITHIN;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

struct Counting;

#[global_allocator]
static ALLOC: Counting = Counting;
static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);
/// The original two-minute release runs left at most 288 extra bytes at 50 sessions.
/// At 1,000 sessions, three runs left 64, -224 and 64 bytes, and two more left 288 and 352 bytes.
/// This limit is calibrated for 50 or more sessions. Smaller runs can exceed it from noise:
/// a two-second run with four sessions retained 1,296 bytes.
const RESIDUAL_TOLERANCE: isize = 1024;
/// Second-half heap sample standard deviations were 3,820, 3,089 and 3,199 bytes at
/// 50 sessions, and 33,376, 35,249 and 32,214 at 1,000. The per-session averages were
/// about 67 and 34 bytes. Round the larger to 70 bytes and allow a 20-fold margin.
const TREND_BYTES_PER_SESSION: f64 = 20.0 * 70.0;
/// Keeps runs with fewer than three sessions from failing on allocator noise.
const TREND_FLOOR_BYTES: f64 = 4096.0;

unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    let ptr = unsafe { System.alloc(layout) };
    if !ptr.is_null() {
      LIVE_BYTES.fetch_add(layout.size().cast_signed(), Relaxed);
    }
    ptr
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    let ptr = unsafe { System.alloc_zeroed(layout) };
    if !ptr.is_null() {
      LIVE_BYTES.fetch_add(layout.size().cast_signed(), Relaxed);
    }
    ptr
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    LIVE_BYTES.fetch_sub(layout.size().cast_signed(), Relaxed);
    unsafe { System.dealloc(ptr, layout) }
  }

  unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    let new_ptr = unsafe { System.realloc(ptr, layout, size) };
    if !new_ptr.is_null() {
      LIVE_BYTES.fetch_add(size.cast_signed() - layout.size().cast_signed(), Relaxed);
    }
    new_ptr
  }
}

fn positive(name: &str, value: Option<&OsStr>, default: u64) -> Result<u64, String> {
  let Some(raw) = value else { return Ok(default) };
  raw
    .to_str()
    .and_then(|value| value.parse::<u64>().ok())
    .filter(|&value| value > 0)
    .ok_or_else(|| format!("{name} must be a positive integer"))
}

struct Sample {
  elapsed: Duration,
  live_bytes: isize,
  live_handlers: usize,
  rss_pages: Option<usize>,
}

fn heap_trend(samples: &[Sample], duration: Duration, sessions: usize) -> Result<f64, String> {
  let halfway = duration / 2;
  let samples = &samples[samples.partition_point(|sample| sample.elapsed < halfway)..];
  if samples.len() < 2 {
    return Err("need two heap samples in the second half".to_owned());
  }
  let mean_time = samples.iter().map(|s| s.elapsed.as_secs_f64()).sum::<f64>() / samples.len() as f64;
  let mean_bytes = samples.iter().map(|s| s.live_bytes as f64).sum::<f64>() / samples.len() as f64;
  let mut covariance = 0.0;
  let mut variance = 0.0;
  for sample in samples {
    let dt = sample.elapsed.as_secs_f64() - mean_time;
    covariance += dt * (sample.live_bytes as f64 - mean_bytes);
    variance += dt * dt;
  }
  if variance == 0.0 {
    return Err("second-half samples cover no time".to_owned());
  }
  let growth = (covariance / variance) * (duration - halfway).as_secs_f64();
  let tolerance = (sessions as f64 * TREND_BYTES_PER_SESSION).max(TREND_FLOOR_BYTES);
  if growth > tolerance {
    return Err(format!("second-half heap growth {growth:.0} bytes exceeds {tolerance:.0}"));
  }
  Ok(growth)
}

#[derive(Default)]
struct Handlers {
  live: AtomicUsize,
  peak: AtomicUsize,
}

struct Running(Arc<Handlers>);

impl Running {
  fn start(counts: Arc<Handlers>) -> Self {
    let now = counts.live.fetch_add(1, Relaxed) + 1;
    counts.peak.fetch_max(now, Relaxed);
    Self(counts)
  }
}

impl Drop for Running {
  fn drop(&mut self) {
    self.0.live.fetch_sub(1, Relaxed);
  }
}

struct Server {
  address: SocketAddr,
  listener: JoinHandle<std::io::Result<()>>,
  registry: Registry,
  handlers: Arc<Handlers>,
  baseline_tasks: usize,
}

impl Server {
  async fn start() -> Self {
    let baseline_tasks = tokio::runtime::Handle::current().metrics().num_alive_tasks();
    let registry = pavia_server::__private::session_registry();
    let sessions = registry.clone();
    let handlers = Arc::new(Handlers::default());
    let counts = Arc::clone(&handlers);
    let echo = Handler::bidi(0, move |_, mut yields, mut accepts, _| {
      let handlers = Arc::clone(&counts);
      async move {
        let _running = Running::start(handlers);
        while let Some(item) = accepts.next().await? {
          yields.send(item).await?;
        }
        Ok(())
      }
    });
    let mut methods = Services::new();
    register_server_method(
      &mut methods,
      "soak/echo",
      MethodEntry::call(echo)
        .with_shape(Shape::Bidirectional)
        .accepts::<u64>()
        .yields::<u64>(),
    )
    .unwrap();
    let methods = Arc::new(methods);
    let config = SessionConfig::default().validate().unwrap();
    let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
      let (registry, methods) = (sessions.clone(), Arc::clone(&methods));
      async move {
        pavia_server::__private::run_session(transport, &registry, &methods, &Permissive, &Arc::new(AllowAll)).await;
      }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    Self {
      address,
      listener: tokio::spawn(endpoint.serve(listener)),
      registry,
      handlers,
      baseline_tasks,
    }
  }

  async fn stop(self) {
    timeout(EXPECT_WITHIN, async {
      while !self.registry.is_empty() || self.handlers.live.load(Relaxed) != 0 {
        sleep(Duration::from_millis(5)).await;
      }
      self.listener.abort();
      assert!(self.listener.await.unwrap_err().is_cancelled());
      let metrics = tokio::runtime::Handle::current().metrics();
      while metrics.num_alive_tasks() != self.baseline_tasks {
        sleep(Duration::from_millis(5)).await;
      }
    })
    .await
    .expect("the registry, handlers and runtime tasks return to baseline")
  }
}

const HELLO: u8 = 0x01;
const WELCOME: u8 = 0x02;
const PING: u8 = 0x04;
const PONG: u8 = 0x05;
const CLOSE: u8 = 0x07;
const CALL: u8 = 0x10;
const ITEM: u8 = 0x11;
const ERROR: u8 = 0x14;
const CANCEL: u8 = 0x15;
const CREDIT: u8 = 0x16;
/// CBOR writes 0 to 23 as one byte equal to the value (RFC 8949 §3.1), so each item's data is that byte.
const ONE_BYTE_UINTS: u64 = 24;

struct Client {
  socket: WebSocketStream<TcpStream>,
  frames: VecDeque<Frame>,
  stream: u64,
  index: usize,
}

impl Client {
  async fn connect(address: SocketAddr, index: usize) -> Self {
    let tcp = TcpStream::connect(address).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    let mut request = format!("ws://{address}/rt").into_client_request().unwrap();
    request
      .headers_mut()
      .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
    let (socket, _) = client_async(request, tcp).await.unwrap();
    let mut client = Self {
      socket,
      frames: VecDeque::new(),
      stream: 0,
      index,
    };
    let hello = Cbor::Map(vec![
      (14.into(), Cbor::Array(vec![1.into()])),
      (16.into(), Cbor::Array(vec!["cbor".into()])),
      (18.into(), Cbor::Array(vec!["calls".into(), "streams".into()])),
    ]);
    client.send(0, HELLO, Some(hello), vec![]).await;
    client.expect(0, WELCOME).await;
    client.open().await;
    client.echo(1).await;
    client
  }

  async fn send(&mut self, stream: u64, frame_type: u8, header: Option<Cbor>, data: Vec<u8>) {
    let frame = Frame {
      stream,
      frame_type,
      flags: 0,
      header,
      data,
    };
    self
      .socket
      .send(Message::binary(wire::encode(&frame).unwrap()))
      .await
      .unwrap();
  }

  async fn expect(&mut self, stream: u64, kind: u8) -> Frame {
    loop {
      if self.frames.is_empty() {
        let message = self.socket.next().await.expect("socket closed").unwrap();
        let Message::Binary(bytes) = message else {
          panic!("expected a binary message, got {message:?}")
        };
        self.frames.extend(wire::decode(&bytes).unwrap());
      }
      let frame = self.frames.pop_front().unwrap();
      match (frame.stream, frame.frame_type) {
        (0, PING) => self.send(0, PONG, None, frame.data).await,
        (id, CREDIT) if id == stream => {}
        other => {
          assert_eq!(other, (stream, kind), "client {} received {frame}", self.index);
          return frame;
        }
      }
    }
  }

  async fn open(&mut self) {
    self.stream += 2;
    let header = Cbor::Map(vec![(2.into(), "soak/echo".into()), (5.into(), 3.into())]);
    self.send(self.stream, CALL, Some(header), vec![0x80]).await;
  }

  async fn echo(&mut self, value: u8) {
    self.send(self.stream, ITEM, None, vec![value]).await;
    assert_eq!(self.expect(self.stream, ITEM).await.data, [value]);
    self
      .send(self.stream, CREDIT, Some(Cbor::Map(vec![(25.into(), 1.into())])), vec![])
      .await;
  }

  async fn cancel(&mut self) {
    self.send(self.stream, CANCEL, None, vec![]).await;
    let error = self.expect(self.stream, ERROR).await;
    let header = error.header.as_ref().unwrap().as_map().unwrap();
    assert!(header.contains(&(6.into(), 1.into())), "expected ERROR CANCELLED: {error}");
  }

  async fn finish(mut self) {
    if self.index.is_multiple_of(2) {
      self.send(0, CLOSE, Some(Cbor::Map(vec![(6.into(), 0.into())])), vec![]).await;
      loop {
        match self.socket.next().await.expect("expected a WebSocket close").unwrap() {
          Message::Close(Some(close)) => {
            assert_eq!(u16::from(close.code), 4000);
            break;
          }
          Message::Binary(_) => {}
          other => panic!("unexpected message while closing: {other:?}"),
        }
      }
    }
  }

  async fn exercise(mut self, seed: u64, stop: Arc<AtomicBool>) -> (u64, u64) {
    let mut state = seed ^ (self.index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if state == 0 {
      state = 1;
    }
    let (mut items, mut cancels) = (0_u64, 0);
    loop {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      for _ in 0..1 + state % 64 {
        self.echo((items % ONE_BYTE_UINTS) as u8).await;
        items += 1;
        if cancels > 0 && stop.load(Relaxed) {
          self.finish().await;
          return (items, cancels);
        }
      }
      self.cancel().await;
      cancels += 1;
      self.open().await;
    }
  }
}

async fn clients(address: SocketAddr, count: usize) -> Vec<Client> {
  let mut connecting = JoinSet::new();
  for index in 0..count {
    connecting.spawn(Client::connect(address, index));
  }
  connecting.join_all().await
}

async fn warm_up(count: usize) {
  let server = Server::start().await;
  let ready = clients(server.address, count).await;
  assert_eq!(server.handlers.live.load(Relaxed), count);
  let mut closing = JoinSet::new();
  for client in ready {
    closing.spawn(client.finish());
  }
  closing.join_all().await;
  server.stop().await;
}

fn write_line(stdout: &Stdout, line: fmt::Arguments<'_>) {
  let mut out = stdout.lock();
  writeln!(out, "{line}").unwrap();
  out.flush().unwrap();
}

fn sample(start: Instant, handlers: &Handlers, stdout: &Stdout) -> Sample {
  let sample = Sample {
    elapsed: start.elapsed(),
    live_bytes: LIVE_BYTES.load(Relaxed),
    live_handlers: handlers.live.load(Relaxed),
    rss_pages: std::fs::read_to_string("/proc/self/statm")
      .ok()
      .and_then(|line| line.split_whitespace().nth(1)?.parse::<usize>().ok()),
  };
  write_line(
    stdout,
    format_args!(
      "elapsed_s={:.3} live_bytes={} live_handlers={} rss_pages={:?}",
      sample.elapsed.as_secs_f64(),
      sample.live_bytes,
      sample.live_handlers,
      sample.rss_pages
    ),
  );
  sample
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs for minutes; the soak workflow runs it"]
async fn soak() {
  let setting = |name, default| positive(name, std::env::var_os(name).as_deref(), default).unwrap();
  let count = usize::try_from(setting("PAVIA_SOAK_SESSIONS", 50)).expect("PAVIA_SOAK_SESSIONS fits usize");
  let duration = Duration::from_secs(setting("PAVIA_SOAK_SECONDS", 120));
  let seed = setting("PAVIA_SOAK_SEED", 0x51a7_e001);
  let step = (duration.as_secs() / 60).max(1);
  let mut times: Vec<_> = (0..duration.as_secs())
    .step_by(usize::try_from(step).unwrap())
    .map(Duration::from_secs)
    .collect();
  times.extend([duration / 2, duration]);
  times.sort_unstable();
  times.dedup();
  let mut samples = Vec::with_capacity(times.len());
  warm_up(count).await;
  let stdout = stdout();
  let baseline = LIVE_BYTES.load(Relaxed);
  write_line(
    &stdout,
    format_args!(
      "sessions={count} seconds={} seed={seed} baseline_bytes={baseline}",
      duration.as_secs()
    ),
  );

  let server = Server::start().await;
  let ready = clients(server.address, count).await;
  assert_eq!(server.handlers.live.load(Relaxed), count);
  let stop = Arc::new(AtomicBool::new(false));
  let mut running = JoinSet::new();
  for client in ready {
    running.spawn(client.exercise(seed, Arc::clone(&stop)));
  }
  let start = Instant::now();
  for &at in &times {
    tokio::select! {
      () = sleep_until(start + at) => samples.push(sample(start, &server.handlers, &stdout)),
      done = running.join_next() => panic!("client exited during the load: {done:?}"),
    }
  }
  stop.store(true, Relaxed);
  drop(stop);
  let counts = timeout(EXPECT_WITHIN, running.join_all()).await.expect("all clients finish");
  let items = counts.iter().map(|&(items, _)| items).sum::<u64>();
  let cancels = counts.iter().map(|&(_, cancels)| cancels).sum::<u64>();
  let peak = server.handlers.peak.load(Relaxed);
  let trend = heap_trend(&samples, duration, count);
  let growth = match &trend {
    Ok(bytes) => format!("{bytes:.0}"),
    Err(error) => error.to_owned(),
  };
  write_line(
    &stdout,
    format_args!("items={items} cancels={cancels} peak_handlers={peak} second_half_growth_bytes={growth}"),
  );
  drop(growth);
  assert_eq!(counts.len(), count);
  assert!(counts.iter().all(|&(items, cancels)| items > 0 && cancels > 0));
  drop(counts);
  server.stop().await;
  let residual = LIVE_BYTES.load(Relaxed) - baseline;
  write_line(&stdout, format_args!("residual_bytes={residual}"));
  trend.unwrap();
  assert_eq!(peak, count);
  assert!(
    residual <= RESIDUAL_TOLERANCE,
    "retained {residual} bytes above the warmed baseline"
  );
}

mod unit {
  use super::*;

  #[test]
  fn reads_positive_values_and_defaults_an_absent_variable() {
    assert_eq!(positive("PAVIA_SOAK_SESSIONS", None, 50), Ok(50));
    assert_eq!(positive("PAVIA_SOAK_SESSIONS", Some(OsStr::new("1000")), 50), Ok(1_000));
  }

  #[test]
  fn rejects_invalid_values_with_the_variable_name() {
    for raw in ["0", "abc", "18446744073709551616"] {
      let error = positive("PAVIA_SOAK_SECONDS", Some(OsStr::new(raw)), 120).unwrap_err();
      assert!(error.contains("PAVIA_SOAK_SECONDS"), "{error}");
    }
  }

  fn trend(bytes: [isize; 5], sessions: usize) -> Result<f64, String> {
    let samples = bytes
      .into_iter()
      .enumerate()
      .map(|(i, live_bytes)| Sample {
        elapsed: Duration::from_secs(i as u64),
        live_bytes,
        live_handlers: 0,
        rss_pages: None,
      })
      .collect::<Vec<_>>();
    heap_trend(&samples, Duration::from_secs(4), sessions)
  }

  #[test]
  fn accepts_flat_heap_after_initial_growth() {
    assert_eq!(trend([0, 4 << 20, 8 << 20, 8 << 20, 8 << 20], 50), Ok(0.0));
  }

  #[test]
  fn caps_growth_by_session_count_with_a_floor_for_small_runs() {
    let baseline = 15_000_000;
    for (sessions, limit) in [(1, 4096), (50, 70_000), (1000, 1_400_000)] {
      let growth = |delta| trend([0, 0, baseline, baseline, baseline + delta], sessions);
      assert_eq!(growth(limit), Ok(limit as f64));
      assert!(growth(limit + 1).is_err());
    }
  }
}
