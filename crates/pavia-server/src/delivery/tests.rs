use std::sync::Arc;

use pavia_proto::data::{Codec, Value};
use pavia_proto::session_id::SessionId;

use crate::delivery::Delivery;
use crate::encoded::admit;
use crate::methods::{MethodEntry, MethodName, MethodRegistry};
use crate::sessions::{GroupName, Registry, Target, Welcomed};
use crate::test_support::{Recorder, capture_log, nested, session_channel};

#[test]
fn debug_shows_the_client_declarations_and_codecs_but_not_the_registry() {
  let registry = Registry::new();
  let id = SessionId::parse("s_a").unwrap();
  let _registration = registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Cbor,
    },
    session_channel().0,
  );
  assert!(registry.add_to_group(&id, &GroupName::parse("secret").unwrap()).unwrap());
  let delivery = Delivery::new(registry, Arc::default(), &[Codec::Cbor, Codec::Json, Codec::Cbor]);
  assert_eq!(format!("{delivery:?}"), "Delivery { client: {}, codecs: [Cbor, Json], .. }");
}

fn recording() -> (Delivery, Arc<Recorder>, MethodName) {
  let (registry, recorder) = Recorder::registry();
  let mut methods = MethodRegistry::<()>::new();
  methods
    .register_client_method("ui/progress", MethodEntry::notify(()).param::<u64>("percent"))
    .unwrap();
  let delivery = Delivery::new(
    registry,
    Arc::clone(methods.client_declarations()),
    &[Codec::Cbor, Codec::Json, Codec::Cbor],
  );
  (delivery, recorder, MethodName::parse("ui/progress").unwrap())
}

#[tokio::test]
async fn a_fan_out_publishes_one_envelope_with_its_target_and_every_offered_codec() {
  let (delivery, recorder, method) = recording();
  let target =
    Target::groups([GroupName::parse("g").unwrap(), GroupName::parse("h").unwrap()]).except([SessionId::parse("s_a").unwrap()]);
  let arguments = vec![Value::Unsigned(42)];
  delivery.notify(&target, &method, arguments.clone(), None).await.unwrap();
  let [envelope]: [_; 1] = recorder.published().try_into().unwrap();
  assert_eq!(envelope.target, target);
  assert_eq!(envelope.method, method);
  let codecs = [Codec::Cbor, Codec::Json];
  assert_eq!(envelope.data, admit(&Value::Array(arguments), &codecs, 0).unwrap());
}

#[tokio::test]
async fn a_single_session_send_carries_only_that_sessions_codec() {
  let (delivery, recorder, method) = recording();
  let id = SessionId::parse("s_a").unwrap();
  let _registration = delivery.registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Cbor,
    },
    session_channel().0,
  );
  let target = Target::session(id.clone());
  assert_eq!(target.single_session(), Some(&id));
  let arguments = vec![Value::Bytes(vec![1])];
  delivery.notify(&target, &method, arguments, None).await.unwrap();
  let [envelope]: [_; 1] = recorder.published().try_into().unwrap();
  assert_eq!(envelope.target, target);
  assert_eq!(envelope.data.get(Codec::Cbor).unwrap().as_ref(), &[0x81, 0x41, 1]);
  assert_eq!(envelope.data.get(Codec::Json), None);
}

#[tokio::test]
async fn each_envelope_has_a_new_message_id_and_this_nodes_origin() {
  let (delivery, recorder, method) = recording();
  for registry in [delivery.registry.clone(), delivery.registry.clone()] {
    let sender = Delivery::new(registry, Arc::clone(&delivery.client), &delivery.codecs);
    sender
      .notify(&Target::all(), &method, vec![Value::Unsigned(42)], None)
      .await
      .unwrap();
  }
  let [first, second]: [_; 2] = recorder.published().try_into().unwrap();
  assert_ne!(first.id, second.id);
  assert_eq!(first.origin, delivery.registry.broker().node());
  assert_eq!(second.origin, first.origin);
}

#[tokio::test]
async fn a_send_to_an_unknown_or_excluded_single_session_publishes_nothing() {
  let (delivery, recorder, method) = recording();
  let id = SessionId::parse("s_a").unwrap();
  let _registration = delivery.registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Json,
    },
    session_channel().0,
  );
  let unknown = Target::session(SessionId::parse("s_unknown").unwrap());
  let excluded = Target::session(id.clone()).except([id]);
  for target in [unknown, excluded] {
    delivery.notify(&target, &method, vec![nested(16)], None).await.unwrap();
  }
  assert!(recorder.published().is_empty());
}

#[tokio::test]
async fn a_broker_failure_delivers_nothing_and_logs_one_warning() {
  let (delivery, recorder, method) = recording();
  let id = SessionId::parse("s_a").unwrap();
  let (handle, inbox) = session_channel();
  let _registration = delivery.registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Cbor,
    },
    handle,
  );
  recorder.fail();
  let sender = SessionId::parse("s_sender").unwrap();
  for (target, operation) in [(Target::session(id), "locate"), (Target::all(), "publish")] {
    for source in [Some(&sender), None] {
      let (log, _guard) = capture_log();
      delivery
        .notify(&target, &method, vec![Value::Unsigned(42)], source)
        .await
        .unwrap();
      let text = log.text();
      let warnings: Vec<_> = text.lines().filter(|line| line.contains("WARN")).collect();
      assert_eq!(warnings.len(), 1, "{text}");
      let warning = warnings[0];
      assert!(warning.contains(operation), "{text}");
      assert!(warning.contains(r#"method="ui/progress""#), "{text}");
      if source.is_some() {
        assert!(warning.contains(r#"session="s_sender""#), "{text}");
      } else {
        assert!(!warning.contains("session="), "{text}");
      }
      assert!(inbox.commands.is_empty());
    }
  }
  assert!(recorder.published().is_empty());
}
