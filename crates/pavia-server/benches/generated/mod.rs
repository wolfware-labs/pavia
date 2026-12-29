#[path = "../../tests/support/conversion.rs"]
mod conversion;

use std::hint::black_box;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use conversion::CheckedItem;
use criterion::Criterion;
use pavia_contract::Contract;
use pavia_proto::data::{Codec, EncodeError};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_server::methods::{AcceptError, HandlerContext, HandlerError, ItemError, StatusError};
use pavia_server::service::{Accepts, ServiceError, Services, Yields, service};
use tokio::runtime::Builder;
use tokio::sync::mpsc;

use super::{
  BIDI_ITEMS, END, ERROR, ITEM, ITEMS, PanicOnDrop, RESULT, bidi_echo_round, call, client_notification, client_stream_round,
  shaped_call, stream_client, value_at, with_silent_panics,
};

#[derive(Contract)]
#[pavia(open)]
enum Lookup {
  Missing,
  #[pavia(catch_all)]
  Unknown(String),
}

impl ServiceError for Lookup {
  fn into_status(self) -> StatusError<Self> {
    let message = match &self {
      Self::Missing => "missing",
      Self::Unknown(name) => name.as_str(),
    };
    StatusError::new(ErrorStatus::NOT_FOUND, message).with_detail(self)
  }
}

#[service(rename = "bench")]
trait Bench {
  async fn number(&self, number: u64) -> u64;
  async fn checked(&self, value: CheckedItem) -> u32;
  async fn fail(&self, case: u32) -> Result<(), HandlerError<Lookup>>;
  async fn invalid(&self) -> Lookup;
  async fn hello(&self, name: String) -> String;
  async fn say(&self, #[pavia(context)] context: HandlerContext, room: String, text: String);
  #[pavia(notify)]
  async fn tick(&self, number: u64);
  async fn count(&self, #[pavia(yields)] items: Yields<u64>) -> Result<(), HandlerError>;
  async fn refuse_item(&self, #[pavia(yields)] items: Yields<CheckedItem>, case: u32) -> Result<(), HandlerError>;
  async fn not_json(&self, #[pavia(yields)] items: Yields<f64>) -> Result<(), HandlerError>;
  async fn convert(&self, #[pavia(accepts)] items: Accepts<CheckedItem>);
  async fn interrupted(&self, #[pavia(accepts)] items: Accepts<CheckedItem>, on_drop: bool);
  async fn upload(&self, #[pavia(accepts)] items: Accepts<u64>) -> Result<u64, HandlerError>;
  async fn echo(
    &self,
    #[pavia(accepts)] items: Accepts<u64>,
    #[pavia(yields)] replies: Yields<u64>,
  ) -> Result<(), HandlerError>;
}

struct Worker {
  ticks: mpsc::UnboundedSender<u64>,
  refused_input: Mutex<Option<&'static str>>,
}

fn yield_status(code: StatusCode) -> HandlerError {
  StatusError::new(ErrorStatus::try_from(code).unwrap(), "item refused")
    .without_detail()
    .into()
}

impl Bench for Worker {
  async fn number(&self, number: u64) -> u64 {
    number
  }

  async fn checked(&self, value: CheckedItem) -> u32 {
    value.0
  }

  async fn fail(&self, case: u32) -> Result<(), HandlerError<Lookup>> {
    Err(match case {
      0 => Lookup::Missing.into_status().into(),
      1 => StatusError::new(ErrorStatus::NOT_FOUND, "missing").without_detail().into(),
      2 => HandlerError::unexpected("failed lookup"),
      _ => Lookup::Unknown("Missing".into()).into_status().into(),
    })
  }

  async fn invalid(&self) -> Lookup {
    Lookup::Unknown("Missing".into())
  }

  async fn hello(&self, name: String) -> String {
    format!("Hello, {name}!")
  }

  async fn say(&self, context: HandlerContext, room: String, text: String) {
    black_box((context.principal(), room, text));
  }

  async fn tick(&self, number: u64) {
    self.ticks.send(number).unwrap();
  }

  async fn count(&self, mut items: Yields<u64>) -> Result<(), HandlerError> {
    for item in 0..ITEMS {
      items.send(item).await?;
    }
    Ok(())
  }

  async fn refuse_item(&self, mut items: Yields<CheckedItem>, case: u32) -> Result<(), HandlerError> {
    match (case, items.send(CheckedItem(case)).await) {
      (1, Err(ItemError::Encode(EncodeError::TooDeep))) => return Err(yield_status(StatusCode::FailedPrecondition)),
      (0, Err(ItemError::Typed(_))) => return Err(yield_status(StatusCode::OutOfRange)),
      (_, result) => result?,
    }
    Ok(())
  }

  async fn not_json(&self, mut items: Yields<f64>) -> Result<(), HandlerError> {
    match items.send(f64::NAN).await {
      Err(ItemError::Encode(EncodeError::NotJson)) => return Err(yield_status(StatusCode::Aborted)),
      result => result?,
    }
    Ok(())
  }

  async fn convert(&self, mut items: Accepts<CheckedItem>) {
    let _ = items.next().await;
  }

  async fn interrupted(&self, mut items: Accepts<CheckedItem>, on_drop: bool) {
    let _ = items.next().await;
    if on_drop {
      let dropped = AtomicBool::new(false);
      let _guard = PanicOnDrop(&dropped);
      std::future::pending().await
    } else {
      panic!("benchmark panic")
    }
  }

  async fn upload(&self, mut items: Accepts<u64>) -> Result<u64, HandlerError> {
    let record_refusal = |error: &AcceptError| {
      *self.refused_input.lock().unwrap() = Some(match error {
        AcceptError::Typed(_) => "typed",
        AcceptError::Undecodable(_) => "undecodable",
        _ => "other",
      });
    };
    let mut total = 0;
    while items.next().await.inspect_err(record_refusal)?.is_some() {
      total += 1;
    }
    Ok(total)
  }

  async fn echo(&self, mut items: Accepts<u64>, mut replies: Yields<u64>) -> Result<(), HandlerError> {
    while let Some(item) = items.next().await? {
      replies.send(item).await?;
    }
    Ok(())
  }
}

pub(super) fn macro_calls(c: &mut Criterion) {
  let runtime = Builder::new_current_thread().enable_all().build().unwrap();
  let (sender, mut ticks) = mpsc::unbounded_channel();
  let worker = || Worker {
    ticks: sender.clone(),
    refused_input: Mutex::new(None),
  };
  let shared = Arc::new(worker());
  let register = |service| {
    let mut services = Services::new();
    services.add(service).unwrap();
    services
  };
  let services = Arc::new(register(BenchService::from(Arc::clone(&shared))));
  let owned = register(BenchService::new(worker()));
  let render = |services: &Services| pavia_server::manifest::render("bench", services).unwrap();
  assert_eq!(render(&services), render(&owned));
  c.bench_function("services/generated/new", |b| {
    b.iter(|| register(BenchService::new(worker())));
  });
  c.bench_function("services/generated/shared", |b| {
    b.iter(|| register(BenchService::from(Arc::clone(&shared))));
  });

  for (codec, args, expected) in [
    (Codec::Cbor, &[0x81, 0x18, 42][..], &[0x18, 42][..]),
    (Codec::Json, &br#"["42"]"#[..], &br#""42""#[..]),
  ] {
    let (mut client, _) = stream_client(&runtime, Arc::clone(&services), codec);
    assert_eq!(
      runtime.block_on(client.call("bench/number", args, None)),
      [(2, RESULT, expected.to_vec())]
    );
    c.bench_function(&format!("session/generated/unary/{}", codec.name()), |b| {
      b.iter(|| runtime.block_on(client.call("bench/number", black_box(args), None)));
    });
  }

  let (mut client, _) = stream_client(&runtime, Arc::clone(&services), Codec::Json);
  for (name, method, args, code, data, message) in [
    (
      "undecodable",
      "bench/number",
      "[",
      Some(3),
      "",
      Some("arguments do not decode"),
    ),
    (
      "refused",
      "bench/number",
      "[true]",
      Some(3),
      "",
      Some("arguments do not match the method signature"),
    ),
    ("arguments_over_limit", "bench/checked", "[1]", Some(3), "", None),
    ("detail", "bench/fail", "[0]", Some(5), r#""Missing""#, None),
    ("without_detail", "bench/fail", "[1]", Some(5), "", None),
    ("unexpected", "bench/fail", "[2]", Some(13), "", None),
    ("bad_detail", "bench/fail", "[3]", Some(13), "", None),
    ("bad_result", "bench/invalid", "[]", Some(13), "", None),
    ("demo", "bench/hello", r#"["Ana"]"#, None, r#""Hello, Ana!""#, None),
    ("chat", "bench/say", r#"["general","hello"]"#, None, "null", None),
  ] {
    client.stream += 2;
    let stream = client.stream;
    runtime.block_on(client.send(call(stream, method, args.as_bytes())));
    let reply = runtime.block_on(client.reply(stream));
    assert_eq!(reply.frame_type, if code.is_some() { ERROR } else { RESULT }, "{name}");
    assert_eq!(reply.status(), code, "{name}");
    if message.is_some() {
      assert_eq!(reply.message(), message, "{name}");
    }
    if name == "arguments_over_limit" {
      assert_eq!(
        value_at(&reply.header, 7).and_then(ciborium::Value::as_text),
        Some("arguments exceed conversion limits"),
        "{name}"
      );
    }
    assert_eq!(reply.data, data.as_bytes(), "{name}");
    c.bench_function(&format!("session/generated/{name}"), |b| {
      b.iter(|| runtime.block_on(client.call(method, black_box(args.as_bytes()), None)));
    });
  }
  for (name, method, args, code) in [
    ("item_too_deep", "bench/refuse_item", "[1]", 9),
    ("item_mismatch_yield", "bench/refuse_item", "[0]", 11),
    ("item_not_json", "bench/not_json", "[]", 10),
  ] {
    client.stream += 2;
    let stream = client.stream;
    runtime.block_on(client.send(shaped_call(stream, method, 0x01, args.as_bytes())));
    let reply = runtime.block_on(client.reply(stream));
    assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(code)), "{name}");
    c.bench_function(&format!("session/generated/{name}"), |b| {
      b.iter(|| runtime.block_on(client.stream_with(method, black_box(args.as_bytes()))));
    });
  }
  let mut notify = || {
    runtime.block_on(async {
      client.send(client_notification("bench/tick", black_box(br#"["42"]"#))).await;
      ticks.recv().await.unwrap()
    })
  };
  assert_eq!(notify(), 42);
  c.bench_function("session/generated/notify", |b| b.iter(&mut notify));

  let (mut client, _) = stream_client(&runtime, services, Codec::Cbor);
  let mut expected: Vec<_> = (0..ITEMS).map(|item| (2, ITEM, vec![u8::try_from(item).unwrap()])).collect();
  expected.push((2, END, vec![]));
  assert_eq!(runtime.block_on(client.stream("bench/count")), expected);
  c.bench_function("session/generated/server_stream", |b| {
    b.iter(|| runtime.block_on(client.stream(black_box("bench/count"))));
  });
  let reply = runtime.block_on(client_stream_round(&mut client));
  assert_eq!((reply.frame_type, reply.data), (RESULT, vec![0x18, 64]));
  c.bench_function("session/generated/client_stream", |b| {
    b.iter(|| runtime.block_on(client_stream_round(&mut client)));
  });
  let mut measure_input = |name: &str, method: &str, args: &[u8], item: &[u8], code, refusal: Option<&str>| {
    let mut send_item = || {
      runtime.block_on(async {
        let stream = client.upload(method, args, &[item], false).await;
        client.reply(stream).await
      })
    };
    *shared.refused_input.lock().unwrap() = None;
    let reply = send_item();
    assert_eq!(shared.refused_input.lock().unwrap().take(), refusal, "{name}");
    assert_eq!((reply.frame_type, reply.status()), (ERROR, Some(code)), "{name}");
    c.bench_function(&format!("session/generated/{name}"), |b| b.iter(&mut send_item));
  };
  measure_input("item_mismatch", "bench/upload", &[0x80], &[0xf5], 3, Some("typed"));
  measure_input("item_undecodable", "bench/upload", &[0x80], &[0x18], 3, Some("undecodable"));
  measure_input("conversion_limit", "bench/convert", &[0x80], &[1], 3, None);
  measure_input("conversion_fault", "bench/convert", &[0x80], &[0], 13, None);
  with_silent_panics(|| {
    measure_input("conversion_panic", "bench/interrupted", &[0x81, 0xf4], &[0], 13, None);
    measure_input("conversion_drop_panic", "bench/interrupted", &[0x81, 0xf5], &[0], 13, None);
  });

  assert_eq!(runtime.block_on(bidi_echo_round(&mut client)), BIDI_ITEMS);
  c.bench_function("session/generated/bidi", |b| {
    b.iter(|| runtime.block_on(bidi_echo_round(&mut client)));
  });
}
