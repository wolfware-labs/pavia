//! Reads a case of a client script (`"runner": "client"`, `vectors/README.md`) as a server script.

use std::collections::HashSet;
use std::time::Duration;

use pavia_proto::data::Codec;
use pavia_proto::session::Config as SessionConfig;
use pavia_vectors::diag::{self, Diag};
use serde_json::Value as Json;

use super::{FrameSpec, Script, Step, holds_wildcard, parse_send, parse_step, text};

const HELLO: u8 = 0x01;
const WELCOME: u8 = 0x02;
const SESSION_ID: u64 = 19;
const CLIENT_SETUP: [&str; 3] = ["handlers", "disclose_internal_errors", "notify_queue"];

impl Script {
  /// Reads one case of a client script (`"runner": "client"`) from the client's side and plays it
  /// against a server: a `send` is what the client writes and an `expect` what the server answers,
  /// as in a server script. It changes exactly three things:
  ///
  /// - HELLO's top-level open map (`...`) is sent closed, with the keys the case lists;
  /// - the expected WELCOME's session ID (key 19) is matched by `*`;
  /// - each run of consecutive `send` steps, each `repeat` included, up to the next step that is not
  ///   a send goes out as one WebSocket message. A server grants CREDIT by its own policy, which a
  ///   client script leaves out, and every frame of one message is applied before the server takes
  ///   anything, so an END in the message keeps its grants out.
  ///
  /// Everything else stays concrete. A case the runner cannot play is refused with the reason: a
  /// `send` other than HELLO that holds `*`, `...` or `$name`, a `send` on a stream the server
  /// opened, and the client setup `handlers`, `disclose_internal_errors` and `notify_queue`. A
  /// packed run counts as one step in a [`Failure`].
  pub fn from_client_case(case: &Json) -> Result<Self, String> {
    let id = text(case, "id")?.to_owned();
    if let Some(key) = CLIENT_SETUP.iter().find(|key| case.get(**key).is_some()) {
      return Err(format!(
        "{id}: {key} sets up the client, which a server cannot be asked to be"
      ));
    }
    let codec = text(case, "codec")?;
    let binding = text(case, "binding")?.to_owned();
    let mut steps: Vec<Step> = Vec::new();
    for (index, step) in case["steps"].as_array().ok_or("steps is not a list")?.iter().enumerate() {
      let step = client_step(step, codec).map_err(|message| format!("{id}: step {}: {message}", index + 1))?;
      let Step::Send { frame, repeat } = step else {
        steps.push(step);
        continue;
      };
      match steps.last_mut() {
        Some(Step::SendPacked(run)) => run.push((frame, repeat)),
        _ => steps.push(Step::SendPacked(vec![(frame, repeat)])),
      }
    }
    Ok(Self {
      id,
      binding,
      requires: Vec::new(),
      steps,
    })
  }
}

fn client_step(step: &Json, codec: &str) -> Result<Step, String> {
  let mut captured = HashSet::new();
  let Some(body) = step.get("send") else {
    let mut step = parse_step(step, codec, &mut captured)?;
    if let Step::Expect { frame, .. } = &mut step {
      forget_session_id(frame);
    }
    return Ok(step);
  };
  let (mut frame, repeat) = parse_send(body, codec, &captured)?;
  if frame.stream % 2 == 1 {
    return Err(format!(
      "a send on stream {}, which the server opened, answers a call a server makes",
      frame.stream
    ));
  }
  if frame.frame_type == HELLO
    && frame.stream == 0
    && let Some(Diag::Map { open, .. }) = &mut frame.header
  {
    *open = false;
  }
  if holds_wildcard(&frame) {
    return Err("a send holds * or ..., which a server cannot be asked to match; only HELLO's open map is closed".into());
  }
  Ok(Step::Send { frame, repeat })
}

fn forget_session_id(frame: &mut FrameSpec) {
  if frame.stream != 0 || frame.frame_type != WELCOME {
    return;
  }
  if let Some(Diag::Map { entries, .. }) = &mut frame.header {
    for (key, value) in entries.iter_mut() {
      if matches!(key, Diag::Uint(SESSION_ID)) {
        *value = Diag::Any;
      }
    }
  }
}

fn entry(map: &Diag, key: u64) -> Option<&Diag> {
  let Diag::Map { entries, .. } = map else {
    return None;
  };
  entries
    .iter()
    .find(|(name, _)| matches!(name, Diag::Uint(name) if *name == key))
    .map(|(_, value)| value)
}

fn number(map: &Diag, key: u64) -> u64 {
  match entry(map, key) {
    Some(Diag::Uint(number)) => *number,
    other => panic!("key {key} of the expected WELCOME is {other:?}, not a number"),
  }
}

fn config_of(case: &Json) -> SessionConfig {
  let welcome = case["steps"]
    .as_array()
    .unwrap()
    .iter()
    .filter_map(|step| step.get("expect"))
    .find(|frame| frame["stream"] == 0 && frame["type"] == 2)
    .and_then(|frame| frame["header"].as_str())
    .expect("the case expects a WELCOME");
  let welcome = diag::parse(welcome).unwrap();
  let limits = entry(&welcome, 21).expect("WELCOME key 21 holds the limits");
  let mut config = SessionConfig::default();
  config.codecs = vec![match case["codec"].as_str() {
    Some("cbor") => Codec::Cbor,
    Some("json") => Codec::Json,
    other => panic!("unknown codec {other:?}"),
  }];
  config.window = number(limits, 40);
  config.max_calls = number(limits, 48);
  config.max_frame = number(limits, 49);
  config.heartbeat = Duration::from_millis(number(&welcome, 22));
  config.idle_timeout = Duration::from_millis(number(&welcome, 23));
  config
}

pub fn shared_case(id: &str) -> (Script, SessionConfig) {
  let path = pavia_vectors::files("scripts")
    .into_iter()
    .find(|path| path.ends_with("client.json"))
    .expect("vectors/scripts/client.json");
  let doc = pavia_vectors::load(&path);
  let case = doc["cases"]
    .as_array()
    .unwrap()
    .iter()
    .find(|case| case["id"] == id)
    .unwrap_or_else(|| panic!("{id} is not in {}", path.display()));
  (Script::from_client_case(case).unwrap(), config_of(case))
}
