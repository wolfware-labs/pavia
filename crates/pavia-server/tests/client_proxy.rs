#[path = "support/log.rs"]
mod log;
#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use pavia_proto::registry::StatusCode;
use pavia_server::contract::{Contract, Timestamp};

use pavia_proto::data::{Codec, Value};
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::methods::HandlerContext;
use pavia_server::service::{NotifyError, Services, client};
use pavia_server::sessions::{CallError, CallOptions};
use tokio::sync::mpsc;
use tokio::time::timeout;

use support::{EXPECT_WITHIN, Socket, endpoint, receive, send};

const BUDGET: usize = 70_000;
type Rows = Vec<BTreeMap<String, u8>>;

#[derive(Contract)]
#[pavia(open)]
enum Choice {
  Known,
  #[pavia(catch_all)]
  Other(String),
}

#[derive(Contract)]
struct Chain {
  #[pavia(optional)]
  next: Option<Box<Chain>>,
}

#[client(rename = "callback")]
trait Callback {
  fn walk(value: Chain);
  #[pavia(notify)]
  fn publish(value: Chain);
  fn ready() -> bool;
  fn clock(time: Timestamp) -> Timestamp;
  fn rows() -> Result<Rows, Rows>;
  fn select(value: Choice);
  #[pavia(notify)]
  fn changed(value: Choice);
  fn number(input: u64) -> Result<u64, u64>;
  #[pavia(notify, rename = "systemNotice")]
  fn system_notice(input: u64, text: String);
}

async fn connected(codec: Codec, services: Services) -> (Socket, HandlerContext) {
  let (_, [peer]) = connections(codec, services, [true]).await;
  peer
}

async fn connections<const N: usize>(
  codec: Codec,
  mut services: Services,
  grants: [bool; N],
) -> (pavia_server::sessions::Registry, [(Socket, HandlerContext); N]) {
  let (sender, mut contexts) = mpsc::unbounded_channel();
  let capture = Handler::with_context(0, move |context, _| {
    sender.send(context).unwrap();
    async { Ok(Value::Null) }
  });
  register_server_method(&mut services, "test/capture", MethodEntry::call(capture)).unwrap();
  let registry = pavia_server::__private::session_registry();
  let mut config = SessionConfig::default();
  config.codecs = vec![codec];
  config.max_frame = pavia_proto::frame::Limits::FLOOR;
  config.max_decoded = Some(BUDGET);
  let endpoint = endpoint(registry.clone(), Arc::new(services), config);
  let mut clients = Vec::new();
  for granted in grants {
    let (mut socket, _) = support::welcomed_with_calls(&endpoint, &registry, 1, None, codec, granted).await;
    let empty = match codec {
      Codec::Json => b"[]".to_vec(),
      Codec::Cbor => vec![0x80],
    };
    send(
      &mut socket,
      2,
      0x10,
      vec![(2.into(), "test/capture".into()), (5.into(), 0.into())],
      empty,
    )
    .await;
    let reply = timeout(EXPECT_WITHIN, receive(&mut socket)).await.unwrap();
    assert_eq!(reply[0].frame_type, 0x13);
    clients.push((socket, contexts.try_recv().unwrap()));
  }
  (registry, clients.try_into().unwrap())
}

async fn peer(codec: Codec) -> (Socket, HandlerContext) {
  let mut services = Services::new();
  services.add(CallbackClient).unwrap();
  connected(codec, services).await
}

async fn request(socket: &mut Socket, method: &str, kind: u8, stream: u64) -> Vec<u8> {
  let frames = timeout(EXPECT_WITHIN, receive(socket)).await.unwrap();
  let [frame] = frames.as_slice() else {
    panic!("expected one frame, got {frames:?}");
  };
  assert_eq!((frame.stream, frame.frame_type), (stream, kind));
  assert!(
    frame
      .header
      .as_ref()
      .unwrap()
      .as_map()
      .unwrap()
      .contains(&(2.into(), method.into()))
  );
  frame.data.clone()
}

#[tokio::test]
async fn calling_session_is_copyable_and_debuggable() {
  let (_socket, context) = peer(Codec::Cbor).await;
  let session = context.calling_session();
  let _client = CallbackClient::to(session);
  assert!(format!("{session:?}").starts_with("CallingSession("));
}

#[tokio::test]
async fn proxy_answers() {
  for (codec, arguments, result) in [
    (Codec::Json, br#"["7"]"#.as_slice(), br#""9""#.as_slice()),
    (Codec::Cbor, &[0x81, 7], &[9]),
  ] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    let answer = async {
      assert_eq!(request(&mut socket, "callback/number", 0x10, 1).await, arguments);
      send(&mut socket, 1, 0x13, vec![], result.to_vec()).await;
    };
    let (reply, ()) = tokio::join!(client.number(7, CallOptions::default()), answer);
    assert_eq!(reply, Ok(9));
  }
}

#[tokio::test]
async fn proxy_notifications() {
  for (codec, args) in [
    (Codec::Json, br#"["7","hi"]"#.as_slice()),
    (Codec::Cbor, &[0x82, 7, 0x62, b'h', b'i']),
  ] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    assert!(client.system_notice(7, "hi".into()).await.unwrap());
    assert_eq!(request(&mut socket, "callback/systemNotice", 0x20, 0).await, args);
  }
}

#[tokio::test]
async fn proxy_error_detail() {
  for (codec, detail) in [(Codec::Json, br#""11""#.as_slice()), (Codec::Cbor, &[11])] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    for (stream, code, nx, data) in [
      (1, 3, true, detail),
      (3, 12, false, &[][..]),
      (5, 7, false, detail),
      (7, 3, true, &[][..]),
    ] {
      let answer = async {
        request(&mut socket, "callback/number", 0x10, stream).await;
        let mut fields = vec![(6.into(), code.into()), (7.into(), "refused".into())];
        if nx {
          fields.push((45.into(), true.into()));
        }
        send(&mut socket, stream, 0x14, fields, data.to_vec()).await;
      };
      let (reply, ()) = tokio::join!(client.number(7, CallOptions::default()), answer);
      let error = reply.unwrap_err();
      assert_eq!(error.code(), pavia_proto::registry::StatusCode::from_u64_lossy(code));
      assert_eq!(
        (error.msg(), error.nx(), error.detail().copied()),
        ("refused", nx, (!data.is_empty()).then_some(11))
      );
    }
  }
}

#[tokio::test]
async fn proxy_requires_registered_companion() {
  #[client(rename = "callback")]
  trait Other {
    fn number(input: u64) -> Result<u64, u64>;
    #[pavia(notify, rename = "systemNotice")]
    fn system_notice(input: u64, text: String);
  }

  for codec in [Codec::Cbor, Codec::Json] {
    let mut other = Services::new();
    other.add(OtherClient).unwrap();
    let before = pavia_server::manifest::render("app", &other).unwrap();
    assert!(other.add(CallbackClient).is_err());
    assert_eq!(pavia_server::manifest::render("app", &other).unwrap(), before);
    let mut manual = Services::new();
    for (method, entry) in [
      (
        "callback/number",
        MethodEntry::call(()).param::<u64>("input").returns::<u64>().error::<u64>(),
      ),
      (
        "callback/systemNotice",
        MethodEntry::notify(()).param::<u64>("input").param::<String>("text"),
      ),
    ] {
      pavia_server::__private::register_client_method(&mut manual, method, entry).unwrap();
    }
    let mismatch = "the method is registered for another client declaration";
    for (services, reason) in [
      (Services::new(), "the client declares no method of this name"),
      (other, mismatch),
      (manual, mismatch),
    ] {
      let (mut socket, context) = connected(codec, services).await;
      let client = CallbackClient::to(context.calling_session());
      let error = timeout(EXPECT_WITHIN, client.number(7, CallOptions::default()))
        .await
        .unwrap()
        .unwrap_err();
      assert_eq!(
        (error.code(), error.nx()),
        (pavia_proto::registry::StatusCode::Unimplemented, true)
      );
      let (log, _guard) = log::capture_log();
      assert!(matches!(
        client.system_notice(7, "hi".into()).await,
        Err(NotifyError::Unregistered)
      ));
      let text = log.text();
      let id = context.session_id().unwrap().as_str();
      let expected =
        format!(r#"notification to the client refused session={id:?} method="callback/systemNotice" reason={reason}"#);
      assert!(text.contains(&expected), "{text}");
      assert!(timeout(Duration::from_millis(20), socket.next()).await.is_err());
    }
  }
}

async fn answer(socket: &mut Socket, method: &str, stream: u64, kind: u8, data: &[u8]) {
  request(socket, method, 0x10, stream).await;
  let fields = if kind == 0x14 {
    vec![
      (6.into(), 3.into()),
      (7.into(), "peer detail".into()),
      (45.into(), true.into()),
    ]
  } else {
    vec![]
  };
  send(socket, stream, kind, fields, data.to_vec()).await;
}

fn sanitized<D>(error: &CallError<D>) {
  assert_eq!((error.code(), error.nx()), (StatusCode::Internal, false));
  assert!(error.detail().is_none());
  assert!(!error.msg().contains("peer detail"));
}

#[tokio::test]
async fn proxy_rejects_bad_answers_and_keeps_serving() {
  for (codec, text, good) in [
    (Codec::Json, br#""true""#.as_slice(), b"true".as_slice()),
    (Codec::Cbor, &[0x64, b't', b'r', b'u', b'e'], &[0xf5]),
  ] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    let options = CallOptions::default();
    for (stream, kind, data) in [(1, 0x13, text), (3, 0x13, &[0xff][..]), (5, 0x14, good)] {
      let (reply, ()) = tokio::join!(
        client.ready(options),
        answer(&mut socket, "callback/ready", stream, kind, data)
      );
      sanitized(&reply.unwrap_err());
    }
    for (stream, data) in [(7, good), (9, &[0xff][..])] {
      let (reply, ()) = tokio::join!(
        client.number(1, options),
        answer(&mut socket, "callback/number", stream, 0x14, data)
      );
      sanitized(&reply.unwrap_err());
    }
    let large = vec![0_u8; 3000];
    let mut data = Vec::new();
    match codec {
      Codec::Json => data = serde_json::to_vec(&large).unwrap(),
      Codec::Cbor => ciborium::into_writer(&large, &mut data).unwrap(),
    }
    let limits = pavia_proto::data::DataLimits {
      max_decoded: BUDGET,
      ..Default::default()
    };
    assert_eq!(
      pavia_proto::data::decode(&data, codec, &limits),
      Err(pavia_proto::data::DecodeError::OverBudget)
    );
    let (reply, ()) = tokio::join!(
      client.number(1, options),
      answer(&mut socket, "callback/number", 11, 0x14, &data)
    );
    sanitized(&reply.unwrap_err());
    let (reply, ()) = tokio::join!(client.ready(options), answer(&mut socket, "callback/ready", 13, 0x13, good));
    assert_eq!(reply, Ok(true));
  }
}

#[tokio::test]
async fn proxy_checks_tagged_scalars() {
  for (codec, args, good, invalid) in [
    (
      Codec::Json,
      br#"["1970-01-01T00:00:01.000Z"]"#.as_slice(),
      br#""1970-01-01T00:00:01.000Z""#.as_slice(),
      b"1".as_slice(),
    ),
    (Codec::Cbor, &[0x81, 0xc1, 1], &[0xc1, 1], &[0xc2, 1]),
  ] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    let time = Timestamp::from_unix_millis(1000);
    for (stream, data) in [(1, invalid), (3, good)] {
      let reply = async {
        assert_eq!(request(&mut socket, "callback/clock", 0x10, stream).await, args);
        send(&mut socket, stream, 0x13, vec![], data.to_vec()).await;
      };
      let (result, ()) = tokio::join!(client.clock(time, CallOptions::default()), reply);
      if stream == 1 {
        sanitized(&result.unwrap_err());
      } else {
        assert_eq!(result, Ok(time));
      }
    }
  }
}

#[tokio::test]
async fn proxy_honors_destination_budget_on_result_and_detail() {
  use pavia_proto::data::{DataLimits, decode};

  for codec in [Codec::Json, Codec::Cbor] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    let maps = vec![BTreeMap::from([("a".to_owned(), 1_u8)]); 100];
    let mut bytes = Vec::new();
    match codec {
      Codec::Json => bytes = serde_json::to_vec(&maps).unwrap(),
      Codec::Cbor => ciborium::into_writer(&maps, &mut bytes).unwrap(),
    }
    let limits = DataLimits {
      max_decoded: BUDGET,
      ..DataLimits::default()
    };
    let value = decode(&bytes, codec, &limits).unwrap();
    let failure = pavia_server::codec::from_value::<Rows>(value, limits).unwrap_err();
    assert_eq!(
      failure.problem(),
      &pavia_server::codec::Problem::Value(pavia_server::contract::ValueError::OverBudget)
    );
    for (stream, kind) in [(1, 0x13), (3, 0x14)] {
      let (reply, ()) = tokio::join!(
        client.rows(CallOptions::default()),
        answer(&mut socket, "callback/rows", stream, kind, &bytes)
      );
      sanitized(&reply.unwrap_err());
    }
  }
}

#[test]
fn notification_errors_keep_the_source_out_of_the_message() {
  use std::error::Error;

  let source = pavia_server::codec::to_value(&Choice::Other("New".into())).unwrap_err();
  for error in [NotifyError::Conversion(source.clone()), NotifyError::Encoding(source)] {
    let cause = error.source().unwrap();
    assert!(!error.to_string().contains(&cause.to_string()), "{error}");
  }
}

#[tokio::test]
async fn proxy_refuses_unencodable_arguments_before_queueing() {
  for codec in [Codec::Json, Codec::Cbor] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    for name in ["Known", "New"] {
      let choice = Choice::Other(name.into());
      assert!(matches!(&choice, Choice::Other(value) if value == name));
      let error = client.select(choice, CallOptions::default()).await.unwrap_err();
      assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
      assert!(matches!(
        client.changed(Choice::Other(name.into())).await,
        Err(NotifyError::Conversion(_))
      ));
    }
    let deep = || {
      (0..15).fold(Chain { next: None }, |child, _| Chain {
        next: Some(Box::new(child)),
      })
    };
    let error = client.walk(deep(), CallOptions::default()).await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
    assert!(client.publish(deep()).await.is_err());
    let error = client
      .clock(Timestamp::from_unix_millis(i64::MAX), CallOptions::default())
      .await
      .unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
    assert!(timeout(Duration::from_millis(20), socket.next()).await.is_err());
  }
}

#[tokio::test]
async fn proxy_reaches_only_the_calling_session() {
  for codec in [Codec::Cbor, Codec::Json] {
    let mut services = Services::new();
    services.add(CallbackClient).unwrap();
    let (registry, [(mut first, context), (mut second, other)]) = connections(codec, services, [true, true]).await;
    let a = CallbackClient::to(context.calling_session());
    let b = CallbackClient::to(other.calling_session());
    assert!(a.system_notice(1, "hi".into()).await.unwrap());
    request(&mut first, "callback/systemNotice", 0x20, 0).await;
    let yes = if codec == Codec::Cbor { vec![0xf5] } else { b"true".to_vec() };
    let no = if codec == Codec::Cbor { vec![0xf4] } else { b"false".to_vec() };
    let mut left = Box::pin(a.ready(CallOptions::default()));
    tokio::select! {
      result = &mut left => panic!("unexpected answer {result:?}"),
      _ = request(&mut first, "callback/ready", 0x10, 1) => {}
    }
    assert!(timeout(Duration::from_millis(20), second.next()).await.is_err());
    let mut right = Box::pin(b.ready(CallOptions::default()));
    tokio::select! {
      result = &mut right => panic!("unexpected answer {result:?}"),
      _ = request(&mut second, "callback/ready", 0x10, 1) => {}
    }
    send(&mut first, 1, 0x13, vec![], yes).await;
    assert_eq!(timeout(EXPECT_WITHIN, left).await.unwrap(), Ok(true));
    assert!(timeout(Duration::from_millis(20), &mut right).await.is_err());
    send(&mut second, 1, 0x13, vec![], no).await;
    assert_eq!(timeout(EXPECT_WITHIN, right).await.unwrap(), Ok(false));
    drop(first);
    let id = context.session_id().unwrap();
    timeout(EXPECT_WITHIN, support::until(|| registry.get(id).is_none()))
      .await
      .unwrap();
    let error = a.ready(CallOptions::default()).await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
    assert!(!a.system_notice(1, "hi".into()).await.unwrap());
  }
}

#[tokio::test]
async fn proxy_enforces_capability_and_open_call_limit() {
  for codec in [Codec::Cbor, Codec::Json] {
    let mut services = Services::new();
    services.add(CallbackClient).unwrap();
    let (_, [(mut first, context), (mut second, other)]) = connections(codec, services, [true, false]).await;
    let client = CallbackClient::to(context.calling_session());
    let ungranted = CallbackClient::to(other.calling_session());
    let options = CallOptions::default();
    let error = ungranted.ready(options).await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::FailedPrecondition, true));
    assert!(timeout(Duration::from_millis(20), second.next()).await.is_err());
    let mut pending = Box::pin(client.ready(options));
    tokio::select! {
      result = &mut pending => panic!("unexpected answer {result:?}"),
      _ = request(&mut first, "callback/ready", 0x10, 1) => {}
    }
    let error = client.ready(options).await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::ResourceExhausted, true));
    drop(pending);
    let frames = timeout(EXPECT_WITHIN, receive(&mut first)).await.unwrap();
    assert_eq!((frames.len(), frames[0].frame_type, frames[0].stream), (1, 0x15, 1));
  }
}

#[tokio::test(start_paused = true)]
async fn proxy_deadlines_track_whether_the_call_went_out() {
  for codec in [Codec::Cbor, Codec::Json] {
    let (mut socket, context) = peer(codec).await;
    let client = CallbackClient::to(context.calling_session());
    let zero = CallOptions::default().with_deadline(Duration::ZERO);
    let error = client.ready(zero).await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
    let short = CallOptions::default().with_deadline(Duration::from_millis(50));
    let observe = async {
      request(&mut socket, "callback/ready", 0x10, 1).await;
      let frames = timeout(EXPECT_WITHIN, receive(&mut socket)).await.unwrap();
      assert_eq!((frames.len(), frames[0].frame_type, frames[0].stream), (1, 0x15, 1));
    };
    let (reply, ()) = tokio::join!(client.ready(short), observe);
    let error = reply.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, false));
  }
}
