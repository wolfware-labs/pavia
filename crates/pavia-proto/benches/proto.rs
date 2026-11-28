//! Benchmarks of the public API: the data-section codecs (§5.5) on a 100-item value, a server session
//! handling the minimal WebSocket HELLO vector (§7.1), answering it with WELCOME (§7.2), and answering
//! the unary CALL vector with RESULT (§8.2, §8.4), ending on the peer's CLOSE (§7.7, §15.1), and
//! session-ID parsing.

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use pavia_proto::data::{self, Codec, DecodeLimits, Value};
use pavia_proto::registry::CloseCode;
use pavia_proto::session::{Command, Config, Input, Output, Session, ValidConfig};
use pavia_proto::session_id::SessionId;

fn handshake_case(id: &str) -> Bytes {
  let doc = pavia_vectors::load(&pavia_vectors::vectors_dir().join("frames/handshake.json"));
  let case = doc["cases"]
    .as_array()
    .and_then(|cases| cases.iter().find(|case| case["id"] == id))
    .unwrap_or_else(|| panic!("handshake.json has the {id} case"));
  Bytes::from(pavia_vectors::hex(case["hex"].as_str().expect("the case has hex bytes")))
}

fn hello_ws() -> Bytes {
  handshake_case("hello-minimal-ws")
}

fn authenticated() -> Input {
  Input::Authenticated {
    session: SessionId::from_random([0x5a; 16]),
    user: Some("user-1".into()),
  }
}

fn drain(session: &mut Session) {
  while let Some(output) = session.poll_output() {
    black_box(output);
  }
}

fn greeted(config: &ValidConfig, hello: &Bytes, now: Instant) -> Session {
  let mut session = Session::server(config, now);
  session.handle_input(Input::Message(hello.clone()), now);
  drain(&mut session);
  session
}

fn established(config: &ValidConfig, hello: &Bytes, now: Instant) -> Session {
  let mut session = greeted(config, hello, now);
  session.handle_input(authenticated(), now);
  drain(&mut session);
  session
}

fn order(index: u32) -> Value {
  Value::Map(vec![
    (Value::Text("id".into()), Value::Unsigned(index.into())),
    (Value::Text("sku".into()), Value::Text(format!("SKU-{index:05}"))),
    (Value::Text("price".into()), Value::Float(f64::from(index) * 1.25)),
    (Value::Text("delta".into()), Value::Negative(index.into())),
    (Value::Text("paid".into()), Value::Bool(index.is_multiple_of(2))),
    (Value::Text("note".into()), Value::Null),
  ])
}

fn orders() -> Value {
  Value::Map(vec![
    (Value::Text("page".into()), Value::Unsigned(1)),
    (Value::Text("items".into()), Value::Array((0..100).map(order).collect())),
  ])
}

fn data_codecs(c: &mut Criterion) {
  let value = orders();
  let limits = DecodeLimits::default();
  for codec in [Codec::Cbor, Codec::Json] {
    let mut encoded = Vec::new();
    data::encode(&value, codec, &mut encoded).expect("the value encodes");
    c.bench_function(&format!("data/encode/{}", codec.name()), |b| {
      b.iter(|| {
        let mut out = Vec::with_capacity(encoded.len());
        data::encode(black_box(&value), codec, &mut out).expect("the value encodes");
        out
      });
    });
    c.bench_function(&format!("data/decode/{}", codec.name()), |b| {
      b.iter(|| data::decode(black_box(&encoded), codec, &limits).expect("the bytes decode"));
    });
  }
}

fn session_hello(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  c.bench_function("session/hello", |b| {
    b.iter(|| {
      let mut session = Session::server(&config, now);
      session.handle_input(Input::Message(black_box(hello.clone())), now);
      while let Some(output) = session.poll_output() {
        black_box(output);
      }
    });
  });
}

fn session_welcome(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  let mut session = greeted(&config, &hello, now);
  session.handle_input(authenticated(), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(
    matches!(outputs.as_slice(), [Output::Established { .. }, Output::Transmit(_)]),
    "{outputs:?}"
  );
  c.bench_function("session/welcome", |b| {
    b.iter_batched(
      || greeted(&config, &hello, now),
      |mut session| {
        session.handle_input(black_box(authenticated()), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_call(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let call = handshake_case("call-unary-ws");
  let mut result = Vec::new();
  data::encode(&Value::Text("sent".into()), Codec::Cbor, &mut result).expect("the value encodes");
  let result = Bytes::from(result);
  let now = Instant::now();
  c.bench_function("session/call", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(call.clone())), now);
        let mut stream = None;
        while let Some(output) = session.poll_output() {
          if let Output::Call { stream: called, .. } = &output {
            stream = Some(*called);
          }
          black_box(output);
        }
        let stream = stream.expect("the CALL reaches the driver");
        session.handle_input(
          Input::Command(Command::Result {
            stream,
            data: black_box(result.clone()),
          }),
          now,
        );
        drain(&mut session);
        assert_eq!(session.open_calls(), 0, "the RESULT completes the call");
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn close_message(config: &ValidConfig, hello: &Bytes, now: Instant) -> Bytes {
  let mut session = established(config, hello, now);
  session.handle_input(
    Input::Command(Command::Close {
      code: CloseCode::Normal,
      msg: None,
    }),
    now,
  );
  std::iter::from_fn(|| session.poll_output())
    .find_map(|output| match output {
      Output::Transmit(message) => Some(message),
      _ => None,
    })
    .expect("closing sends a CLOSE message")
}

fn session_close(c: &mut Criterion) {
  let config = Config::default().validate().expect("the default config is valid");
  let hello = hello_ws();
  let now = Instant::now();
  let close = close_message(&config, &hello, now);
  let mut session = established(&config, &hello, now);
  session.handle_input(Input::Message(close.clone()), now);
  let outputs: Vec<Output> = std::iter::from_fn(|| session.poll_output()).collect();
  assert!(
    outputs.iter().any(|output| matches!(
      output,
      Output::CloseTransport {
        code: CloseCode::Normal,
        ..
      }
    )),
    "{outputs:?}"
  );
  assert!(session.is_ended(), "the peer's CLOSE ends the session");
  c.bench_function("session/close", |b| {
    b.iter_batched(
      || established(&config, &hello, now),
      |mut session| {
        session.handle_input(Input::Message(black_box(close.clone())), now);
        drain(&mut session);
        session
      },
      BatchSize::SmallInput,
    );
  });
}

fn session_ids(c: &mut Criterion) {
  let id = SessionId::from_random([0x5a; 16]).to_string();
  c.bench_function("session_id/parse", |b| {
    b.iter(|| SessionId::parse(black_box(&id)).expect("the ID parses"));
  });
}

criterion_group!(
  benches,
  data_codecs,
  session_hello,
  session_welcome,
  session_call,
  session_close,
  session_ids
);
criterion_main!(benches);
