//! The server of the demo page (`clients/typescript/packages/demo`, started by `scripts/demo.sh`): a WebSocket
//! endpoint at `/rt`, one service for each panel of the page, read from the top down.
//!
//! `greeting/hello(name: string) -> string` answers `Hello, <name>!`. It refuses an empty name and a name of more
//! than 40 characters with INVALID_ARGUMENT, and carries the reason as the typed detail `NameError` (§8.4, §12.3),
//! which the generated client turns into an error a page can read.
//!
//! `dashboard/readings() -> stream Reading` is a server stream: it yields one `Reading { tick, value }` every
//! 300 ms, `value` a triangle wave between 10 and 90 that repeats every 40 ticks, and ends by itself after 1000
//! readings (5 minutes). The client's CANCEL stops it, and the server answers the call ERROR CANCELLED (§8.5).
//!
//! `chat/echo(stream string) -> stream string` is a bidirectional stream: it sends back each line it takes and
//! ends when the caller does. A line of more than 500 characters ends the call with INVALID_ARGUMENT.
//!
//! `visitors/join(name: string) -> u64` is the flow of server calls and notifications. The server keeps the
//! sessions that joined, one entry for each, so a session that joins again replaces its entry. Before it counts the
//! others, it sends each of them the notification `visitors/ping`, which the page ignores, waiting at most 500 ms
//! for each, and forgets the ones it cannot reach: a tab that was closed or reloaded does not stay in the count.
//! When others are left, it calls the newcomer's client method `visitors/confirm(question: string) -> bool` and
//! waits up to 30 seconds. On `true` it sends each other visitor the notification `visitors/joined(name: string)`,
//! one after another, waiting at most 500 ms for each, forgets a visitor it cannot reach, and answers how many it
//! told. It answers 0 when nobody else is there, when the newcomer answers `false`, and when the confirm fails or
//! times out. A name is checked as in `greeting/hello`. A session has one join at a time: a join that comes while
//! the session's previous one is still running, or less than 1 second after it ended, is refused with
//! RESOURCE_EXHAUSTED.
//!
//! The wait for the confirm is 30 seconds unless `PAVIA_DEMO_CONFIRM_MS` holds another number of milliseconds, which
//! the page's browser specs use to test the timeout without waiting for it.
//! A value that is not a whole number above 0 stops the server at start.
//!
//! It listens on `PAVIA_ADDR` (default `127.0.0.1:0`) and prints `listening ws://<addr>/rt` once it accepts
//! connections.
//!
//! ```sh
//! cargo run -p pavia-server --example demo
//! ```

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use pavia_contract::Contract;
use pavia_proto::data::Value;
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{
  Accepts, Handler, HandlerContext, HandlerError, MethodEntry, MethodName, MethodRegistry, StatusError, Yields,
};
use pavia_server::session;
use pavia_server::sessions::{CallOptions, Registry};
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::net::TcpListener;

const MAX_NAME_CHARS: u32 = 40;

#[derive(Debug, Contract)]
enum NameError {
  Empty,
  TooLong { max: u32 },
}

fn check_name(name: &str) -> Result<&str, NameError> {
  let name = name.trim();
  if name.is_empty() {
    return Err(NameError::Empty);
  }
  if name.chars().nth(MAX_NAME_CHARS as usize).is_some() {
    return Err(NameError::TooLong { max: MAX_NAME_CHARS });
  }
  Ok(name)
}

impl From<NameError> for Value {
  fn from(error: NameError) -> Self {
    match error {
      NameError::Empty => Self::Text("Empty".to_owned()),
      NameError::TooLong { max } => Self::Map(vec![(
        Self::Text("TooLong".to_owned()),
        Self::Map(vec![(Self::Text("max".to_owned()), Self::Unsigned(max.into()))]),
      )]),
    }
  }
}

fn refusal(error: NameError) -> HandlerError {
  let message = match error {
    NameError::Empty => "the name is empty".to_owned(),
    NameError::TooLong { max } => format!("the name is longer than {max} characters"),
  };
  invalid_argument(message).with_detail(error.into()).into()
}

fn invalid_argument(message: String) -> StatusError {
  let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).expect("INVALID_ARGUMENT is an error status");
  StatusError::new(invalid, message)
}

fn resource_exhausted(message: &str) -> StatusError {
  let exhausted = ErrorStatus::try_from(StatusCode::ResourceExhausted).expect("RESOURCE_EXHAUSTED is an error status");
  StatusError::new(exhausted, message.to_owned())
}

async fn hello(arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let [Value::Text(name)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("greeting/hello takes one string"));
  };
  let name = check_name(name).map_err(refusal)?;
  Ok(Value::Text(format!("Hello, {name}!")))
}

const TICK: Duration = Duration::from_millis(300);
const MAX_READINGS: u32 = 1000;
const WAVE_PERIOD: u32 = 40;
const WAVE_FLOOR: u32 = 10;
const WAVE_STEP: u32 = 4;

#[derive(Debug, Contract)]
struct Reading {
  tick: u32,
  value: u32,
}

impl From<Reading> for Value {
  fn from(reading: Reading) -> Self {
    Self::Map(vec![
      (Self::Text("tick".to_owned()), Self::Unsigned(reading.tick.into())),
      (Self::Text("value".to_owned()), Self::Unsigned(reading.value.into())),
    ])
  }
}

fn reading(tick: u32) -> Value {
  let phase = tick % WAVE_PERIOD;
  let height = phase.min(WAVE_PERIOD - phase);
  Reading {
    tick,
    value: WAVE_FLOOR + height * WAVE_STEP,
  }
  .into()
}

async fn readings(_: HandlerContext, mut yields: Yields, _: Vec<Value>) -> Result<(), HandlerError> {
  let mut ticker = tokio::time::interval(TICK);
  for tick in 0..MAX_READINGS {
    ticker.tick().await;
    yields.send(reading(tick)).await?;
  }
  Ok(())
}

const MAX_LINE_CHARS: usize = 500;

fn check_line(line: &str) -> Result<(), HandlerError> {
  if line.chars().nth(MAX_LINE_CHARS).is_some() {
    return Err(invalid_argument(format!("the line is longer than {MAX_LINE_CHARS} characters")).into());
  }
  Ok(())
}

async fn echo(_: HandlerContext, mut yields: Yields, mut accepts: Accepts, _: Vec<Value>) -> Result<(), HandlerError> {
  while let Some(item) = accepts.next().await? {
    let Value::Text(line) = &item else {
      return Err(HandlerError::unexpected("chat/echo takes strings"));
    };
    check_line(line)?;
    yields.send(item).await?;
  }
  Ok(())
}

const MAX_VISITORS: usize = 64;
const CONFIRM_DEADLINE: Duration = Duration::from_secs(30);
const NOTIFY_WAIT: Duration = Duration::from_millis(500);
const JOIN_SPACING: Duration = Duration::from_secs(1);
const CONFIRM_DEADLINE_ENV: &str = "PAVIA_DEMO_CONFIRM_MS";

fn confirm_deadline(setting: Option<&str>) -> anyhow::Result<Duration> {
  match setting {
    None => Ok(CONFIRM_DEADLINE),
    Some(text) => {
      let milliseconds: u64 = text
        .trim()
        .parse()
        .with_context(|| format!("{CONFIRM_DEADLINE_ENV} is {text:?}, not a whole number of milliseconds"))?;
      anyhow::ensure!(
        milliseconds > 0,
        "{CONFIRM_DEADLINE_ENV} is {text:?}, not above 0 milliseconds"
      );
      Ok(Duration::from_millis(milliseconds))
    }
  }
}

/// The sessions that joined, oldest first, each under the key its connection was given, so a session that joins
/// again replaces its entry. It keeps at most `MAX_VISITORS` and forgets the oldest. It is generic so that the tests
/// can hold plain names: a `HandlerContext` cannot be built outside `pavia-server`.
struct Visitors<T>(Mutex<VecDeque<(u64, T)>>);

impl<T: Clone> Visitors<T> {
  const fn new() -> Self {
    Self(Mutex::new(VecDeque::new()))
  }

  fn add(&self, session: u64, visitor: T) {
    let mut visitors = self.lock();
    visitors.retain(|(other, _)| *other != session);
    visitors.push_back((session, visitor));
    if visitors.len() > MAX_VISITORS {
      visitors.pop_front();
    }
  }

  fn others(&self, session: u64) -> Vec<(u64, T)> {
    self.lock().iter().filter(|(other, _)| *other != session).cloned().collect()
  }

  fn forget(&self, session: u64) {
    self.lock().retain(|(other, _)| *other != session);
  }

  fn lock(&self) -> MutexGuard<'_, VecDeque<(u64, T)>> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

/// The visitors other than `session` that `reach` answers `true` for within `NOTIFY_WAIT`. The others are forgotten,
/// so the tabs that were closed or reloaded since they joined are not counted.
async fn live_others<T, R, Fut>(visitors: &Visitors<T>, session: u64, reach: R) -> Vec<(u64, T)>
where
  T: Clone,
  R: Fn(T) -> Fut,
  Fut: Future<Output = bool>,
{
  let mut live = Vec::new();
  for (other, visitor) in visitors.others(session) {
    if tokio::time::timeout(NOTIFY_WAIT, reach(visitor.clone()))
      .await
      .unwrap_or(false)
    {
      live.push((other, visitor));
    } else {
      visitors.forget(other);
    }
  }
  live
}

#[derive(Debug, PartialEq, Eq)]
enum JoinRefusal {
  Running,
  TooSoon,
}

fn refuse_join(refusal: JoinRefusal) -> HandlerError {
  let message = match refusal {
    JoinRefusal::Running => "the previous visitors/join of this session is still running",
    JoinRefusal::TooSoon => "this session joined less than 1 second ago",
  };
  resource_exhausted(message).into()
}

#[derive(Default)]
enum JoinState {
  #[default]
  Idle,
  Running,
  Ended(Instant),
}

/// Lets one `visitors/join` of a session run at a time, and the next start at least `JOIN_SPACING` after the last
/// one ended. The page joins once per session, so a second join while one runs, or right after, is a client that
/// loops. `now` is a parameter so that the tests can move the clock.
#[derive(Default)]
struct JoinGate(Mutex<JoinState>);

impl JoinGate {
  fn enter(self: &Arc<Self>, now: Instant) -> Result<JoinTurn, JoinRefusal> {
    let mut state = self.lock();
    match *state {
      JoinState::Running => return Err(JoinRefusal::Running),
      JoinState::Ended(ended) if now.saturating_duration_since(ended) < JOIN_SPACING => {
        return Err(JoinRefusal::TooSoon);
      }
      JoinState::Idle | JoinState::Ended(_) => {}
    }
    *state = JoinState::Running;
    Ok(JoinTurn(Arc::clone(self)))
  }

  fn finish(&self, at: Instant) {
    *self.lock() = JoinState::Ended(at);
  }

  fn lock(&self) -> MutexGuard<'_, JoinState> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }
}

/// A join that is running. Dropping it, when the join answers or when its call is cancelled, ends the join.
#[must_use = "dropping the turn ends the join"]
struct JoinTurn(Arc<JoinGate>);

impl Drop for JoinTurn {
  fn drop(&mut self) {
    self.0.finish(Instant::now());
  }
}

fn question(others: usize, name: &str) -> String {
  let noun = if others == 1 { "visitor" } else { "visitors" };
  format!("Tell the {others} other {noun} that {name} joined?")
}

fn method(name: &str) -> MethodName {
  MethodName::parse(name).expect("a valid method name")
}

async fn ping(visitor: HandlerContext) -> bool {
  !matches!(visitor.notify(&method("visitors/ping"), Vec::new()).await, Ok(false))
}

async fn join(
  visitors: Arc<Visitors<HandlerContext>>,
  gate: Arc<JoinGate>,
  session: u64,
  confirm_within: Duration,
  context: HandlerContext,
  arguments: Vec<Value>,
) -> Result<Value, HandlerError> {
  let [Value::Text(name)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("visitors/join takes one string"));
  };
  let name = check_name(name).map_err(refusal)?;
  let _turn = gate.enter(Instant::now()).map_err(refuse_join)?;
  visitors.add(session, context.clone());
  let others = live_others(&visitors, session, ping).await;
  if others.is_empty() {
    return Ok(Value::Unsigned(0));
  }
  let options = CallOptions::default().with_deadline(confirm_within);
  let asked = vec![Value::Text(question(others.len(), name))];
  if !matches!(
    context.call(&method("visitors/confirm"), asked, options).await,
    Ok(Value::Bool(true))
  ) {
    return Ok(Value::Unsigned(0));
  }
  let mut told = 0;
  for (other, visitor) in others {
    let joined = vec![Value::Text(name.to_owned())];
    match tokio::time::timeout(NOTIFY_WAIT, visitor.notify(&method("visitors/joined"), joined)).await {
      Ok(Ok(true)) => told += 1,
      Ok(Ok(false)) | Err(_) => visitors.forget(other),
      Ok(Err(_)) => {}
    }
  }
  Ok(Value::Unsigned(told))
}

/// The registry of one connection, under the key `session` gives it in `visitors`. `main` builds it once, with the
/// key 0, to fail at start; 0 is never a connection key, which count from 1.
fn methods(
  visitors: Arc<Visitors<HandlerContext>>,
  session: u64,
  confirm_within: Duration,
) -> anyhow::Result<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
  let gate = Arc::new(JoinGate::default());
  methods.register_server_method(
    "greeting/hello",
    MethodEntry::call(Handler::fallible(1, hello))
      .param::<String>("name")
      .returns::<String>()
      .error::<NameError>(),
  )?;
  methods.register_server_method(
    "dashboard/readings",
    MethodEntry::call(Handler::server_stream(0, readings))
      .with_shape(Shape::ServerStream)
      .yields::<Reading>(),
  )?;
  methods.register_server_method(
    "chat/echo",
    MethodEntry::call(Handler::bidi(0, echo))
      .with_shape(Shape::Bidirectional)
      .accepts::<String>()
      .yields::<String>(),
  )?;
  methods.register_server_method(
    "visitors/join",
    MethodEntry::call(Handler::with_context(1, move |context, arguments| {
      join(
        Arc::clone(&visitors),
        Arc::clone(&gate),
        session,
        confirm_within,
        context,
        arguments,
      )
    }))
    .param::<String>("name")
    .returns::<u64>()
    .error::<NameError>(),
  )?;
  methods.register_client_method(
    "visitors/confirm",
    MethodEntry::call(()).param::<String>("question").returns::<bool>(),
  )?;
  methods.register_client_method("visitors/ping", MethodEntry::notify(()))?;
  methods.register_client_method("visitors/joined", MethodEntry::notify(()).param::<String>("name"))?;
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let config = SessionConfig::default().validate()?;
  let visitors = Arc::new(Visitors::new());
  let confirm_within = confirm_deadline(std::env::var(CONFIRM_DEADLINE_ENV).ok().as_deref())?;
  methods(Arc::clone(&visitors), 0, confirm_within)?;
  let connections = Arc::new(AtomicU64::new(1));
  let sessions = Arc::new(Registry::new());
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let session_key = connections.fetch_add(1, Ordering::Relaxed);
    let methods = methods(Arc::clone(&visitors), session_key, confirm_within).expect("the registry main built at start");
    let sessions = Arc::clone(&sessions);
    async move {
      session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let addr = std::env::var("PAVIA_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
  let listener = TcpListener::bind(&addr).await?;
  println!("listening ws://{}/rt", listener.local_addr()?);
  endpoint.serve(listener).await?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use std::num::{IntErrorKind, ParseIntError};
  use std::path::PathBuf;
  use std::sync::Arc;
  use std::time::{Duration, Instant};
  use std::{env, fs};

  use pavia_proto::data::Value;
  use pavia_proto::error::ErrorStatus;
  use pavia_proto::registry::StatusCode;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};

  use super::{
    CONFIRM_DEADLINE, JOIN_SPACING, JoinGate, JoinRefusal, MAX_READINGS, MAX_VISITORS, NameError, Visitors, check_line,
    check_name, confirm_deadline, hello, invalid_argument, live_others, methods, question, reading, refusal, refuse_join,
  };

  #[test]
  fn trims_a_name() {
    assert_eq!(check_name("  Ana ").unwrap(), "Ana");
  }

  #[test]
  fn refuses_a_name_of_only_whitespace() {
    for name in ["", " ", "\t \n"] {
      assert!(matches!(check_name(name), Err(NameError::Empty)), "{name:?}");
    }
  }

  #[test]
  fn admits_forty_characters_and_refuses_forty_one() {
    for character in ["a", "é"] {
      assert_eq!(
        check_name(&character.repeat(40)).unwrap(),
        character.repeat(40),
        "{character}"
      );
      assert!(
        matches!(check_name(&character.repeat(41)), Err(NameError::TooLong { max: 40 })),
        "{character}"
      );
    }
  }

  #[test]
  fn counts_the_characters_of_the_trimmed_name() {
    assert!(check_name(&format!("  {}  ", "é".repeat(40))).is_ok());
  }

  fn status(error: HandlerError) -> StatusError {
    let HandlerError::Status(error) = error else {
      panic!("expected a deliberate error");
    };
    error
  }

  fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
  }

  #[test]
  fn writes_a_unit_variant_as_its_name() {
    assert_eq!(Value::from(NameError::Empty), text("Empty"));
  }

  #[test]
  fn writes_a_struct_variant_as_a_single_entry_map() {
    let expected = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(Value::from(NameError::TooLong { max: 40 }), expected);
  }

  #[test]
  fn refuses_an_empty_name_with_its_variant_as_the_detail() {
    assert_eq!(
      status(refusal(NameError::Empty)),
      invalid_argument("the name is empty".to_owned()).with_detail(text("Empty"))
    );
  }

  #[test]
  fn refuses_a_long_name_with_the_limit_as_the_detail() {
    let detail = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(
      status(refusal(NameError::TooLong { max: 40 })),
      invalid_argument("the name is longer than 40 characters".to_owned()).with_detail(detail)
    );
  }

  #[tokio::test]
  async fn greets_a_name() {
    assert_eq!(hello(vec![text("Ana")]).await.unwrap(), text("Hello, Ana!"));
  }

  #[tokio::test]
  async fn greets_the_trimmed_name() {
    assert_eq!(hello(vec![text("  Ana ")]).await.unwrap(), text("Hello, Ana!"));
  }

  #[tokio::test]
  async fn refuses_to_greet_nobody() {
    let error = status(hello(vec![text(" ")]).await.unwrap_err());
    assert_eq!(error, status(refusal(NameError::Empty)));
  }

  fn expected_reading(tick: u64, value: u64) -> Value {
    Value::Map(vec![
      (text("tick"), Value::Unsigned(tick)),
      (text("value"), Value::Unsigned(value)),
    ])
  }

  #[test]
  fn starts_the_wave_at_its_floor() {
    assert_eq!(reading(0), expected_reading(0, 10));
  }

  #[test]
  fn raises_the_wave_with_each_tick() {
    assert_eq!(reading(1), expected_reading(1, 14));
    assert_eq!(reading(20), expected_reading(20, 90));
  }

  #[test]
  fn brings_the_wave_back_down_after_its_peak() {
    assert_eq!(reading(21), expected_reading(21, 86));
    assert_eq!(reading(40), expected_reading(40, 10));
  }

  #[test]
  fn keeps_every_reading_between_ten_and_ninety() {
    for tick in 0..MAX_READINGS {
      let Value::Map(fields) = reading(tick) else {
        panic!("a reading is a map");
      };
      let [_, (_, Value::Unsigned(value))] = fields.as_slice() else {
        panic!("a reading has a tick and a value");
      };
      assert!((10..=90).contains(value), "tick {tick}: {value}");
    }
  }

  #[test]
  fn ends_after_a_thousand_readings() {
    assert_eq!(MAX_READINGS, 1000);
    assert_eq!(reading(MAX_READINGS - 1), expected_reading(999, 14));
  }

  #[test]
  fn admits_a_line_of_five_hundred_characters() {
    for character in ["a", "é"] {
      assert!(check_line(&character.repeat(500)).is_ok(), "{character}");
    }
  }

  #[test]
  fn refuses_a_line_of_five_hundred_and_one_characters() {
    for character in ["a", "é"] {
      let error = status(check_line(&character.repeat(501)).unwrap_err());
      assert_eq!(
        error,
        invalid_argument("the line is longer than 500 characters".to_owned()),
        "{character}"
      );
    }
  }

  #[test]
  fn admits_an_empty_line() {
    assert!(check_line("").is_ok());
  }

  fn sessions(others: Vec<(u64, &'static str)>) -> Vec<u64> {
    others.into_iter().map(|(session, _)| session).collect()
  }

  #[test]
  fn lists_the_others_in_the_order_they_joined() {
    let visitors = Visitors::new();
    visitors.add(1, "ana");
    visitors.add(2, "ben");
    visitors.add(3, "cy");
    assert_eq!(visitors.others(2), vec![(1, "ana"), (3, "cy")]);
  }

  #[test]
  fn lists_nobody_for_the_only_visitor() {
    let visitors = Visitors::new();
    visitors.add(7, "ana");
    assert!(visitors.others(7).is_empty());
  }

  #[test]
  fn replaces_the_entry_of_a_session_that_joins_again() {
    let visitors = Visitors::new();
    visitors.add(1, "ana");
    visitors.add(2, "ben");
    visitors.add(1, "ana again");
    assert_eq!(visitors.others(3), vec![(2, "ben"), (1, "ana again")]);
    assert!(visitors.others(1).iter().all(|(session, _)| *session != 1));
  }

  #[test]
  fn forgets_only_the_visitor_it_is_told_to() {
    let visitors = Visitors::new();
    for (session, visitor) in [(1, "ana"), (2, "ben"), (3, "cy")] {
      visitors.add(session, visitor);
    }
    visitors.forget(2);
    assert_eq!(sessions(visitors.others(3)), vec![1]);
    assert_eq!(sessions(visitors.others(1)), vec![3]);
  }

  #[test]
  fn forgetting_a_session_nobody_has_changes_nothing() {
    let visitors = Visitors::new();
    visitors.add(1, "ana");
    visitors.add(2, "ben");
    visitors.forget(9);
    assert_eq!(sessions(visitors.others(2)), vec![1]);
  }

  #[test]
  fn keeps_the_newest_sixty_four_and_forgets_the_oldest() {
    let visitors = Visitors::new();
    for session in 1..=65 {
      visitors.add(session, "v");
    }
    let others = sessions(visitors.others(65));
    assert_eq!(others.len(), 63);
    assert_eq!(others.first(), Some(&2));
    assert_eq!(others.last(), Some(&64));
    assert_eq!(MAX_VISITORS, 64);
  }

  #[test]
  fn keeps_one_session_from_filling_the_roster() {
    let visitors = Visitors::new();
    visitors.add(1, "ana");
    for _ in 0..=MAX_VISITORS * 2 {
      visitors.add(2, "mallory");
    }
    assert_eq!(visitors.others(3), vec![(1, "ana"), (2, "mallory")]);
  }

  #[tokio::test]
  async fn drops_the_visitors_that_do_not_answer_the_ping() {
    let visitors = Visitors::new();
    for (session, visitor) in [(1, "ana"), (2, "ghost"), (3, "cy"), (4, "ben")] {
      visitors.add(session, visitor);
    }
    let alive = live_others(&visitors, 4, |visitor| async move { visitor != "ghost" }).await;
    assert_eq!(alive, vec![(1, "ana"), (3, "cy")]);
    assert_eq!(sessions(visitors.others(4)), vec![1, 3]);
  }

  #[tokio::test]
  async fn never_pings_the_session_that_asks() {
    let visitors = Visitors::new();
    visitors.add(1, "ana");
    let alive = live_others(&visitors, 1, |_| async { panic!("pinged the asker") }).await;
    assert!(alive.is_empty());
  }

  #[tokio::test(start_paused = true)]
  async fn drops_a_visitor_that_answers_too_late() {
    let visitors = Visitors::new();
    visitors.add(1, "slow");
    visitors.add(2, "ben");
    let alive = live_others(&visitors, 2, |_| std::future::pending::<bool>()).await;
    assert!(alive.is_empty());
    assert!(visitors.others(2).is_empty());
  }

  #[test]
  fn waits_thirty_seconds_for_the_confirm_unless_told_otherwise() {
    assert_eq!(confirm_deadline(None).unwrap(), Duration::from_secs(30));
  }

  #[test]
  fn reads_the_confirm_deadline_in_milliseconds() {
    assert_eq!(confirm_deadline(Some("2000")).unwrap(), Duration::from_secs(2));
    assert_eq!(confirm_deadline(Some(" 250 ")).unwrap(), Duration::from_millis(250));
  }

  #[test]
  fn refuses_a_confirm_deadline_that_is_not_a_number() {
    for (text, kind) in [
      ("soon", IntErrorKind::InvalidDigit),
      ("", IntErrorKind::Empty),
      ("-5", IntErrorKind::InvalidDigit),
    ] {
      let error = confirm_deadline(Some(text)).unwrap_err();
      assert_eq!(
        error.to_string(),
        format!("PAVIA_DEMO_CONFIRM_MS is {text:?}, not a whole number of milliseconds"),
        "{text:?}"
      );
      let cause = error.downcast_ref::<ParseIntError>().expect("the cause is a ParseIntError");
      assert_eq!(cause.kind(), &kind, "{text:?}");
    }
  }

  #[test]
  fn refuses_a_confirm_deadline_of_zero() {
    for text in ["0", " 0 "] {
      let error = confirm_deadline(Some(text)).unwrap_err();
      assert_eq!(
        format!("{error:#}"),
        format!("PAVIA_DEMO_CONFIRM_MS is {text:?}, not above 0 milliseconds"),
        "{text:?}"
      );
    }
  }

  #[test]
  fn asks_about_one_other_visitor_in_the_singular() {
    assert_eq!(question(1, "Ana"), "Tell the 1 other visitor that Ana joined?");
  }

  #[test]
  fn asks_about_several_other_visitors_in_the_plural() {
    assert_eq!(question(3, "Ana"), "Tell the 3 other visitors that Ana joined?");
  }

  fn exhausted(message: &str) -> StatusError {
    let status = ErrorStatus::try_from(StatusCode::ResourceExhausted).unwrap();
    StatusError::new(status, message.to_owned())
  }

  #[test]
  fn spaces_joins_a_second_apart() {
    assert_eq!(JOIN_SPACING, Duration::from_secs(1));
  }

  #[test]
  fn admits_the_first_join_of_a_session() {
    assert!(Arc::new(JoinGate::default()).enter(Instant::now()).is_ok());
  }

  #[test]
  fn refuses_a_join_while_the_previous_one_runs() {
    let gate = Arc::new(JoinGate::default());
    let now = Instant::now();
    let _running = gate.enter(now).unwrap();
    assert_eq!(gate.enter(now + Duration::from_secs(600)).err(), Some(JoinRefusal::Running));
  }

  #[test]
  fn refuses_a_join_less_than_a_second_after_the_last_one_ended() {
    let gate = Arc::new(JoinGate::default());
    let ended = Instant::now();
    gate.finish(ended);
    assert_eq!(gate.enter(ended).err(), Some(JoinRefusal::TooSoon));
    assert_eq!(
      gate.enter(ended + JOIN_SPACING - Duration::from_millis(1)).err(),
      Some(JoinRefusal::TooSoon)
    );
  }

  #[test]
  fn admits_a_join_a_second_after_the_last_one_ended() {
    let gate = Arc::new(JoinGate::default());
    let ended = Instant::now();
    gate.finish(ended);
    assert!(gate.enter(ended + JOIN_SPACING).is_ok());
  }

  #[test]
  fn a_refused_join_changes_nothing() {
    let gate = Arc::new(JoinGate::default());
    let ended = Instant::now();
    gate.finish(ended);
    let early = ended + Duration::from_millis(999);
    assert_eq!(gate.enter(early).err(), Some(JoinRefusal::TooSoon));
    assert_eq!(gate.enter(early).err(), Some(JoinRefusal::TooSoon));
    assert!(gate.enter(ended + JOIN_SPACING).is_ok());
  }

  #[test]
  fn frees_the_session_when_its_join_is_dropped() {
    let gate = Arc::new(JoinGate::default());
    let turn = gate.enter(Instant::now()).unwrap();
    drop(turn);
    assert_eq!(gate.enter(Instant::now()).err(), Some(JoinRefusal::TooSoon));
    assert!(gate.enter(Instant::now() + JOIN_SPACING).is_ok());
  }

  #[test]
  fn keeps_the_sessions_apart() {
    let (ana, ben) = (Arc::new(JoinGate::default()), Arc::new(JoinGate::default()));
    let now = Instant::now();
    let _running = ana.enter(now).unwrap();
    assert!(ben.enter(now).is_ok());
  }

  #[test]
  fn answers_a_running_join_with_resource_exhausted() {
    assert_eq!(
      status(refuse_join(JoinRefusal::Running)),
      exhausted("the previous visitors/join of this session is still running")
    );
  }

  #[test]
  fn answers_a_join_that_comes_too_soon_with_resource_exhausted() {
    assert_eq!(
      status(refuse_join(JoinRefusal::TooSoon)),
      exhausted("this session joined less than 1 second ago")
    );
  }

  fn committed() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/demo.json")
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let methods = methods(Arc::new(Visitors::new()), 0, CONFIRM_DEADLINE).unwrap();
    if env::var_os("PAVIA_UPDATE_MANIFEST").is_some() {
      manifest::export("demo", &methods, committed()).unwrap();
    }
    let committed = fs::read_to_string(committed()).unwrap_or_default();
    assert!(
      manifest::render("demo", &methods).unwrap() == committed,
      "tests/manifest/demo.json is out of date: run PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-server --example demo"
    );
  }
}
