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
//! It listens on `PAVIA_ADDR` (default `127.0.0.1:0`) and prints `listening ws://<addr>/rt` once it accepts
//! connections.
//!
//! ```sh
//! cargo run -p pavia-server --example demo
//! ```

use std::sync::Arc;
use std::time::Duration;

use pavia_contract::Contract;
use pavia_proto::data::Value;
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::stream::Shape;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Accepts, Handler, HandlerContext, HandlerError, MethodEntry, MethodRegistry, StatusError, Yields};
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::net::TcpListener;

const MAX_NAME_CHARS: u32 = 40;
const MAX_LINE_CHARS: usize = 500;
const TICK: Duration = Duration::from_millis(300);
const MAX_READINGS: u32 = 1000;
const WAVE_PERIOD: u32 = 40;
const WAVE_FLOOR: u32 = 10;
const WAVE_STEP: u32 = 4;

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

fn refusal(error: NameError) -> HandlerError {
  let (message, detail) = match error {
    NameError::Empty => ("the name is empty".to_owned(), Value::Text("Empty".to_owned())),
    NameError::TooLong { max } => (
      format!("the name is longer than {max} characters"),
      Value::Map(vec![(
        Value::Text("TooLong".to_owned()),
        Value::Map(vec![(Value::Text("max".to_owned()), Value::Unsigned(max.into()))]),
      )]),
    ),
  };
  invalid_argument(message).with_detail(detail).into()
}

fn invalid_argument(message: String) -> StatusError {
  let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).expect("INVALID_ARGUMENT is an error status");
  StatusError::new(invalid, message)
}

async fn hello(arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let [Value::Text(name)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("greeting/hello takes one string"));
  };
  let name = check_name(name).map_err(refusal)?;
  Ok(Value::Text(format!("Hello, {name}!")))
}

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

fn methods() -> anyhow::Result<MethodRegistry<Handler>> {
  let mut methods = MethodRegistry::new();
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
  Ok(methods)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
  let config = SessionConfig::default().validate()?;
  let methods = Arc::new(methods()?);
  let sessions = Arc::new(Registry::new());
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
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
  use std::path::PathBuf;
  use std::{env, fs};

  use pavia_proto::data::Value;
  use pavia_proto::error::ErrorStatus;
  use pavia_proto::registry::StatusCode;
  use pavia_server::manifest;
  use pavia_server::methods::{HandlerError, StatusError};

  use super::{MAX_READINGS, NameError, check_line, check_name, hello, methods, reading, refusal};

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

  fn invalid_argument(message: &str) -> StatusError {
    let invalid = ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap();
    StatusError::new(invalid, message)
  }

  fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
  }

  #[test]
  fn refuses_an_empty_name_with_its_variant_as_the_detail() {
    assert_eq!(
      status(refusal(NameError::Empty)),
      invalid_argument("the name is empty").with_detail(text("Empty"))
    );
  }

  #[test]
  fn refuses_a_long_name_with_the_limit_as_the_detail() {
    let detail = Value::Map(vec![(text("TooLong"), Value::Map(vec![(text("max"), Value::Unsigned(40))]))]);
    assert_eq!(
      status(refusal(NameError::TooLong { max: 40 })),
      invalid_argument("the name is longer than 40 characters").with_detail(detail)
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
        invalid_argument("the line is longer than 500 characters"),
        "{character}"
      );
    }
  }

  #[test]
  fn admits_an_empty_line() {
    assert!(check_line("").is_ok());
  }

  fn committed() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/manifest/demo.json")
  }

  #[test]
  fn keeps_the_committed_manifest_current() {
    let methods = methods().unwrap();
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
