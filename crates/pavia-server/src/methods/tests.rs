use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::FutureExt;
use pavia_contract::schema::{Primitive, Type};
use pavia_contract::{Contract, TypeError};
use pavia_proto::data::{Codec, DataLimits, DecodeError, EncodeError, Value};
use pavia_proto::error::ErrorStatus;
use pavia_proto::registry::StatusCode;
use pavia_proto::session::{Config as SessionConfig, ItemRefused};
use pavia_proto::session_id::SessionId;
use pavia_proto::stream::Shape;
use tokio::sync::mpsc;

use super::{
  AcceptError, Accepts, Delivered, EndpointContext, Finished, Handler, HandlerContext, HandlerError, InputState,
  InvalidMethodName, ItemError, ItemFailure, MethodEntry, MethodName, MethodRegistry, RegisterError, StatusError, Undeclared,
  Yielded, Yields,
};
use crate::__private::{Kind, register_typed};
use crate::auth::Principal;
use crate::manifest::{Problem, SignatureError};
use crate::service::Services;
use crate::sessions::{GroupName, Queued, Registry, Welcomed};
use crate::test_support::{EXPECT_WITHIN, nested, session_channel};

#[test]
fn rejects_invalid_typed_signatures_before_registration() {
  mod other {
    #[derive(pavia_contract::Contract)]
    pub struct Shared(pub ());
  }

  #[derive(pavia_contract::Contract)]
  struct Shared(u64);

  let stream = Handler::server_stream(0, |_, _, _| async { Ok(()) });
  let unary = Handler::new(2, |_| async { Value::Null });
  let mut methods = Services::new();
  for (entry, problem) in [
    (
      MethodEntry::call(stream.clone()).with_shape(Shape::ServerStream),
      Problem::Missing {
        shape: "server_stream",
        key: "yields",
      },
    ),
    (
      MethodEntry::call(unary.clone()).param::<u64>("a"),
      Problem::ParamCount { declared: 1, handler: 2 },
    ),
    (MethodEntry::notify(stream), Problem::NotifyBody),
  ] {
    let error = register_typed(&mut methods, "chat/send", entry).unwrap_err();
    let RegisterError::Signatures(errors) = error else {
      panic!("{error}");
    };
    assert_eq!(errors.iter().map(SignatureError::problem).collect::<Vec<_>>(), [&problem]);
    assert!(methods.registry.server_method("chat/send").is_none());
  }
  let entry = MethodEntry::call(unary).param::<Shared>("a").param::<other::Shared>("b");
  let error = register_typed(&mut methods, "chat/send", entry).unwrap_err();
  let RegisterError::Types(errors) = error else {
    panic!("{error}");
  };
  assert!(matches!(errors.as_slice(), [TypeError::Collision { name }] if name == "Shared"));
  assert!(methods.registry.server_method("chat/send").is_none());
}

#[test]
fn binds_parameter_types_in_order_only_for_typed_registration() {
  let entry = MethodEntry::call(Handler::new(2, |_| async { Value::Null }))
    .param::<u64>("a")
    .param::<String>("b");
  let mut methods = Services::new();
  register_typed(&mut methods, "chat/send", entry.clone()).unwrap();
  methods.registry.register_server_method("chat/raw", entry).unwrap();
  let bound = methods.registry.server_method("chat/send").unwrap();
  let typing = bound.typing().unwrap();
  assert_eq!(
    typing.params,
    Type::Tuple(vec![Primitive::U64.into(), Primitive::String.into()])
  );
  assert!(methods.registry.server_method("chat/raw").unwrap().typing().is_none());
  let clone = bound.clone().param::<String>("c");
  assert!(matches!(
    register_typed(&mut methods, "chat/stale", clone.clone()),
    Err(RegisterError::Signatures(_))
  ));
  methods.registry.register_server_method("chat/clone", clone).unwrap();
  assert!(methods.registry.server_method("chat/clone").unwrap().typing().is_none());
}

fn client_stream_typing<T: Contract>() -> Arc<super::Typing> {
  let mut methods = Services::new();
  let handler = Handler::client_stream(0, |_, _, _| async { Ok(Value::Null) });
  let entry = MethodEntry::call(handler)
    .with_shape(Shape::ClientStream)
    .accepts::<T>()
    .returns::<u32>()
    .error::<String>();
  register_typed(&mut methods, "chat/upload", entry).unwrap();
  methods
    .registry
    .server_method("chat/upload")
    .unwrap()
    .typing()
    .unwrap()
    .clone()
}

#[test]
fn client_stream_types_match_the_registered_signature() {
  let typing = client_stream_typing::<u64>();
  assert_eq!(typing.accepts(), &Primitive::U64.into());
  assert_eq!(typing.returns(), &Primitive::U32.into());
  assert_eq!(typing.error(), &Primitive::String.into());
}

#[test]
#[should_panic(expected = "a typed sender requires a server_stream or bidi call with yields")]
fn client_stream_has_no_yields_type() {
  client_stream_typing::<u64>().yields();
}

#[test]
fn accepts_names_that_follow_the_rule() {
  let mut registry = MethodRegistry::new();
  for name in ["chat/send", "_svc/_m", "A1/b2", "a/b", "Z_9/_"] {
    assert_eq!(
      MethodName::parse(name).map(|name| name.as_str().to_owned()),
      Ok(name.to_owned()),
      "{name}"
    );
    assert_eq!(registry.register_server_method(name, MethodEntry::call(())), Ok(()), "{name}");
    assert_eq!(registry.register_client_method(name, MethodEntry::call(())), Ok(()), "{name}");
  }
}

#[test]
fn rejects_names_that_break_the_rule() {
  for name in [
    "chat/1bad",
    "chat",
    "chat/",
    "/send",
    "chat/send/extra",
    "chat/se-nd",
    "chät/send",
    "",
    "1chat/send",
    "chat /send",
    "/",
  ] {
    let invalid = InvalidMethodName(name.to_owned());
    assert_eq!(MethodName::parse(name), Err(invalid.clone()), "{name:?}");
    let mut registry = MethodRegistry::new();
    assert_eq!(
      registry.register_server_method(name, MethodEntry::call(())),
      Err(RegisterError::InvalidName(invalid.clone())),
      "{name:?}"
    );
    assert_eq!(
      registry.register_client_method(name, MethodEntry::call(())),
      Err(RegisterError::InvalidName(invalid)),
      "{name:?}"
    );
  }
}

#[test]
fn shows_and_parses_a_name_as_written() {
  let name: MethodName = "chat/send".parse().unwrap();
  assert_eq!(name.to_string(), "chat/send");
  assert!("chat/".parse::<MethodName>().is_err());
}

#[test]
fn splits_a_name_into_service_and_method() {
  let name = MethodName::parse("chat/send").unwrap();
  assert_eq!((name.service(), name.method()), ("chat", "send"));
}

#[test]
fn registers_and_finds_a_server_method() {
  let mut registry = MethodRegistry::new();
  registry.register_server_method("chat/send", MethodEntry::call(1)).unwrap();
  let method = registry.server_method("chat/send").unwrap();
  assert_eq!(*method.handler(), 1);
  assert_eq!(
    method.kind(),
    Kind::Call {
      shape: Shape::Unary,
      idempotent: false
    }
  );
}

#[test]
fn refuses_a_duplicate_on_the_same_side_and_keeps_the_first() {
  let mut registry = MethodRegistry::new();
  registry.register_server_method("chat/send", MethodEntry::call(1)).unwrap();
  assert_eq!(
    registry.register_server_method("chat/send", MethodEntry::call(2)),
    Err(RegisterError::Duplicate(MethodName::parse("chat/send").unwrap()))
  );
  assert_eq!(*registry.server_method("chat/send").unwrap().handler(), 1);
  registry
    .register_client_method("ui/alert", MethodEntry::call(()).docs("first"))
    .unwrap();
  assert!(matches!(
    registry.register_client_method("ui/alert", MethodEntry::notify(())),
    Err(RegisterError::Duplicate(_))
  ));
  assert_eq!(registry.client_method("ui/alert"), Some(&MethodEntry::call(()).docs("first")));
}

#[test]
fn tells_names_apart_by_case() {
  let mut registry = MethodRegistry::new();
  registry.register_server_method("chat/send", MethodEntry::call(1)).unwrap();
  assert!(registry.server_method("chat/Send").is_none());
  registry.register_server_method("chat/Send", MethodEntry::call(2)).unwrap();
  assert_eq!(*registry.server_method("chat/Send").unwrap().handler(), 2);
  assert_eq!(*registry.server_method("chat/send").unwrap().handler(), 1);
}

#[test]
fn keeps_server_and_client_methods_apart() {
  let mut registry = MethodRegistry::new();
  registry.register_client_method("ui/alert", MethodEntry::notify(())).unwrap();
  assert!(registry.server_method("ui/alert").is_none());
  registry.register_server_method("ui/alert", MethodEntry::call(2)).unwrap();
  assert_eq!(registry.client_method("ui/alert").unwrap().kind(), Kind::Notify);
  assert_eq!(*registry.server_method("ui/alert").unwrap().handler(), 2);
}

#[test]
fn records_kind_shape_and_idempotence() {
  let mut registry = MethodRegistry::new();
  registry
    .register_server_method("chat/typing", MethodEntry::notify(1))
    .unwrap();
  registry
    .register_server_method(
      "chat/history",
      MethodEntry::call(2).with_shape(Shape::ServerStream).idempotent(),
    )
    .unwrap();
  assert_eq!(registry.server_method("chat/typing").unwrap().kind(), Kind::Notify);
  assert_eq!(
    registry.server_method("chat/history").unwrap().kind(),
    Kind::Call {
      shape: Shape::ServerStream,
      idempotent: true
    }
  );
  assert_eq!(
    MethodEntry::call(()).idempotent().with_shape(Shape::Bidirectional).kind(),
    Kind::Call {
      shape: Shape::Bidirectional,
      idempotent: true
    }
  );
}

#[test]
fn gives_a_notify_method_no_shape_and_no_retries() {
  let method = MethodEntry::notify(1).with_shape(Shape::ServerStream).idempotent();
  assert_eq!(method.kind(), Kind::Notify);
}

#[test]
fn lists_the_methods_of_each_side() {
  let mut registry = MethodRegistry::new();
  registry.register_server_method("chat/send", MethodEntry::call(1)).unwrap();
  registry
    .register_server_method("chat/typing", MethodEntry::notify(2))
    .unwrap();
  registry.register_client_method("ui/alert", MethodEntry::notify(())).unwrap();
  let mut server: Vec<_> = registry
    .server_methods()
    .map(|(name, method)| (name.as_str(), *method.handler()))
    .collect();
  server.sort_unstable();
  assert_eq!(server, [("chat/send", 1), ("chat/typing", 2)]);
  let client: Vec<_> = registry
    .client_methods()
    .map(|(name, method)| (name.as_str(), method.kind()))
    .collect();
  assert_eq!(client, [("ui/alert", Kind::Notify)]);
}

#[test]
fn explains_what_went_wrong() {
  assert_eq!(
    RegisterError::Duplicate(MethodName::parse("chat/send").unwrap()).to_string(),
    "method chat/send is already registered"
  );
  assert!(InvalidMethodName("chat".into()).to_string().contains("\"chat\""));
}

#[test]
fn shows_how_many_parameters_a_handler_takes() {
  let handler = Handler::new(2, |_| async { Value::Null });
  assert_eq!(handler.params(), 2);
  assert_eq!(format!("{handler:?}"), "Handler { params: 2, .. }");
}

#[test]
fn keeps_the_status_and_message_of_a_deliberate_error() {
  let not_found = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
  let error = StatusError::new(not_found, "no such user");
  assert_eq!((error.code(), error.msg()), (not_found, "no such user"));
}

impl crate::service::ServiceError for crate::test_support::Status {
  fn into_status(self) -> StatusError<Self> {
    StatusError::new(ErrorStatus::try_from(StatusCode::InvalidArgument).unwrap(), "invalid").with_detail(self)
  }
}

#[test]
fn converts_declared_details_without_losing_status_or_trailers() {
  use crate::__private::Failure;
  use crate::service::ServiceError;
  use crate::test_support::Status;

  let code = ErrorStatus::try_from(StatusCode::NotFound).unwrap();
  let plain = StatusError::new(code, "missing").with_meta(Default::default());
  let bare: HandlerError = plain.clone().into();
  let typed: HandlerError<Status> = plain.clone().without_detail().into();
  for error in [bare.into_handler_error(), typed.into_handler_error()] {
    let HandlerError::Status(error) = error else { panic!() };
    assert_eq!(error.into_parts(), (code, "missing".into(), None, Some(Default::default())));
  }
  let typed: HandlerError<Status> = plain.with_detail(Status::Idle).into();
  let HandlerError::Status(error) = typed.into_handler_error() else {
    panic!()
  };
  assert_eq!(
    error.into_parts(),
    (
      code,
      "missing".into(),
      Some(Value::Text("Idle".into())),
      Some(Default::default())
    )
  );
  let bad: HandlerError<Status> = Status::Unknown("New".into()).into_status().into();
  assert!(matches!(bad.into_handler_error(), HandlerError::Unexpected(_)));
  let closed: HandlerError<Status> = AcceptError::Closed.into();
  assert!(matches!(closed.into_handler_error(), HandlerError::Closed));
  let fault = HandlerError::<Status>::unexpected("unavailable");
  assert!(matches!(fault.into_handler_error(), HandlerError::Unexpected(_)));
}

#[test]
fn takes_an_anyhow_error_as_unexpected_with_its_chain() {
  let error = anyhow::anyhow!("connection reset").context("saving the user");
  let HandlerError::Unexpected(boxed) = HandlerError::<crate::service::NoDetail>::unexpected(error) else {
    panic!("expected an unexpected error");
  };
  assert_eq!(boxed.to_string(), "saving the user");
  assert_eq!(boxed.source().map(ToString::to_string).as_deref(), Some("connection reset"));
}

#[test]
fn group_changes_without_a_registered_session_are_no_ops() {
  let (context, _) = context(Codec::Cbor);
  let name = GroupName::parse("g").unwrap();
  assert_eq!(context.join_group(&name), Ok(false));
  assert!(!context.leave_group(name.as_str()));
}

#[test]
fn follows_join_and_leave_of_the_calling_session() {
  let registry = Registry::new();
  let id = SessionId::parse("s_a").unwrap();
  let codec = Codec::Cbor;
  let registration = registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec,
    },
    session_channel().0,
  );
  let (caller, _) = context_in(codec, registry, Some(id));
  let room = GroupName::parse("room:42").unwrap();
  assert!(!caller.is_in_group(&room));
  assert_eq!(caller.join_group(&room), Ok(true));
  assert!(caller.is_in_group(&room));
  assert!(caller.leave_group(room.as_str()));
  assert!(!caller.is_in_group(&room));
  assert_eq!(caller.join_group(&room), Ok(true));
  assert!(caller.is_in_group(&room));
  drop(registration);
  assert!(!caller.is_in_group(&room));

  let (unregistered, _) = context(Codec::Cbor);
  assert!(!unregistered.is_in_group(&room));
}

#[test]
fn a_handler_reaches_its_endpoint_context() {
  let registry = Registry::new();
  let id = SessionId::parse("s_a").unwrap();
  let group = GroupName::parse("g").unwrap();
  let _registration = registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Cbor,
    },
    session_channel().0,
  );
  let (context, _) = context_in(Codec::Cbor, registry.clone(), Some(id.clone()));
  assert_eq!(context.endpoint().add_to_group(&id, &group), Ok(true));
  assert_eq!(registry.group_members("g"), [id]);
  assert_eq!(context.join_group(&group), Ok(true));
  assert!(context.leave_group("g"));
  assert!(registry.group_members("g").is_empty());
}

#[test]
fn handler_context_debug_shows_only_the_calling_session() {
  let registry = Registry::new();
  let codec = Codec::Cbor;
  let caller = SessionId::parse("s_a").unwrap();
  let other = SessionId::parse("s_b").unwrap();
  let _first = registry.register(
    Welcomed {
      id: caller.clone(),
      user: None,
      codec,
    },
    session_channel().0,
  );
  let _second = registry.register(
    Welcomed {
      id: other.clone(),
      user: None,
      codec,
    },
    session_channel().0,
  );
  assert!(registry.add_to_group(&other, &GroupName::parse("secret").unwrap()).unwrap());
  let (context, _) = context_in(codec, registry, Some(caller));
  let text = format!("{context:?}");
  assert!(text.contains("s_a"), "{text}");
  assert!(!text.contains("s_b"), "{text}");
  assert!(!text.contains("secret"), "{text}");
}

fn context(codec: Codec) -> (HandlerContext, mpsc::Receiver<Queued>) {
  context_in(codec, Registry::new(), None)
}

fn context_in(codec: Codec, registry: Registry, id: Option<SessionId>) -> (HandlerContext, mpsc::Receiver<Queued>) {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method("ui/progress", MethodEntry::notify(()).param::<u64>("percent"))
    .unwrap();
  methods
    .registry
    .register_client_method("ui/confirm", MethodEntry::call(()).returns::<bool>())
    .unwrap();
  let (handle, inbox) = session_channel();
  let mut config = SessionConfig::default();
  config.codecs = vec![codec];
  let config = crate::websocket::Config::new("/rt", &config.validate().unwrap());
  let endpoint = EndpointContext::new(registry, &methods, &config);
  (
    HandlerContext::new(
      handle,
      codec,
      DataLimits::default(),
      endpoint,
      id.map(Arc::new),
      Arc::new(Principal::anonymous()),
    ),
    inbox.commands,
  )
}

fn progress() -> MethodName {
  MethodName::parse("ui/progress").unwrap()
}

#[tokio::test]
async fn queues_a_notification_with_its_arguments_in_the_session_codec() {
  for (codec, data) in [(Codec::Cbor, &[0x81, 0x18, 50][..]), (Codec::Json, b"[50]")] {
    let (context, mut commands) = context(codec);
    assert!(context.notify(&progress(), vec![Value::Unsigned(50)]).await.unwrap());
    assert_eq!(
      commands.try_recv().unwrap(),
      Queued::CheckedNotify {
        method: "ui/progress".to_owned(),
        data: Bytes::copy_from_slice(data),
      }
    );
  }
}

#[tokio::test]
async fn returns_false_and_sends_nothing_once_the_session_has_ended() {
  let (context, commands) = context(Codec::Cbor);
  drop(commands);
  let handler = Handler::with_context(0, |context: HandlerContext, _| async move {
    let delivered = context.notify(&progress(), vec![Value::Unsigned(100)]).await;
    Ok(Value::Bool(delivered.unwrap()))
  });
  let (yields, _) = yields(Codec::Cbor);
  assert!(matches!(
    handler.run(context, yields, Accepts::closed(Codec::Cbor), Vec::new()).await,
    Ok(Finished::Result(Value::Bool(false)))
  ));
}

#[tokio::test]
async fn returns_false_and_queues_nothing_for_an_undeclared_method_kind_or_argument_count() {
  let (context, mut commands) = context(Codec::Cbor);
  let missing = MethodName::parse("ui/missing").unwrap();
  assert_eq!(context.notify(&missing, vec![Value::Unsigned(50)]).await, Ok(false));
  let too_deep = nested(16);
  assert_eq!(context.notify(&missing, vec![too_deep.clone()]).await, Ok(false));
  assert_eq!(context.notify(&progress(), vec![too_deep]).await, Err(EncodeError::TooDeep));
  let confirm = MethodName::parse("ui/confirm").unwrap();
  assert_eq!(context.notify(&confirm, Vec::new()).await, Ok(false));
  assert_eq!(context.notify(&progress(), Vec::new()).await, Ok(false));
  assert_eq!(
    context
      .notify(&progress(), vec![Value::Unsigned(50), Value::Unsigned(1)])
      .await,
    Ok(false)
  );
  assert!(commands.try_recv().is_err());
}

#[test]
fn checks_the_shape_of_a_server_call_before_its_argument_count() {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method(
      "ui/feed",
      MethodEntry::call(()).with_shape(Shape::ServerStream).param::<String>("room"),
    )
    .unwrap();
  assert_eq!(
    Undeclared::check_call(methods.registry.client_declarations(), "ui/feed", 0),
    Err(Undeclared::NotUnary {
      shape: Shape::ServerStream
    })
  );
}

#[test]
fn refuses_a_server_call_to_a_client_method_of_any_streaming_shape() {
  let mut methods = Services::new();
  for (name, shape) in [
    ("ui/unary", Shape::Unary),
    ("ui/feed", Shape::ServerStream),
    ("ui/upload", Shape::ClientStream),
    ("ui/chat", Shape::Bidirectional),
  ] {
    methods
      .registry
      .register_client_method(name, MethodEntry::call(()).with_shape(shape))
      .unwrap();
  }
  let client = methods.registry.client_declarations();
  assert_eq!(Undeclared::check_call(client, "ui/unary", 0), Ok(()));
  for (name, shape) in [
    ("ui/feed", Shape::ServerStream),
    ("ui/upload", Shape::ClientStream),
    ("ui/chat", Shape::Bidirectional),
  ] {
    assert_eq!(
      Undeclared::check_call(client, name, 0),
      Err(Undeclared::NotUnary { shape }),
      "{name}"
    );
  }
  assert_eq!(
    Undeclared::NotUnary {
      shape: Shape::Bidirectional
    }
    .to_string(),
    "the client method is a bidi call; server calls are unary only"
  );
}

#[test]
fn checks_a_call_or_notification_against_the_declared_name_kind_and_param_count() {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method("ui/ask", MethodEntry::call(()).param::<String>("prompt"))
    .unwrap();
  methods
    .registry
    .register_client_method("ui/show", MethodEntry::notify(()).param::<String>("text"))
    .unwrap();
  let client = methods.registry.client_declarations();
  assert_eq!(Undeclared::check_call(client, "ui/ask", 1), Ok(()));
  assert_eq!(Undeclared::check_notify(client, "ui/show", 1), Ok(()));
  assert_eq!(Undeclared::check_call(client, "ui/Ask", 1), Err(Undeclared::Method));
  assert_eq!(Undeclared::check_notify(client, "ui/Show", 1), Err(Undeclared::Method));
  assert_eq!(Undeclared::check_call(client, "ui/show", 1), Err(Undeclared::NotACall));
  assert_eq!(
    Undeclared::check_notify(client, "ui/ask", 1),
    Err(Undeclared::NotANotification)
  );
  assert_eq!(
    Undeclared::check_call(client, "ui/ask", 2),
    Err(Undeclared::Count { declared: 1, given: 2 })
  );
  assert_eq!(
    Undeclared::check_notify(client, "ui/show", 0),
    Err(Undeclared::Count { declared: 1, given: 0 })
  );
  assert_eq!(
    Undeclared::Count { declared: 1, given: 2 }.to_string(),
    "expected 1 arguments, got 2"
  );
  assert_eq!(Undeclared::NotACall.to_string(), "the client method takes NOTIFY, not CALL");
  assert_eq!(
    Undeclared::NotANotification.to_string(),
    "the client method takes CALL, not NOTIFY"
  );
}

#[tokio::test]
async fn refuses_arguments_the_session_codec_cannot_encode_and_sends_nothing() {
  let (context, mut commands) = context(Codec::Cbor);
  assert!(context.notify(&progress(), vec![Value::Simple(25)]).await.is_err());
  assert!(commands.try_recv().is_err());
}

#[test]
fn compares_signatures_by_their_rust_types_and_names() {
  let entry = || MethodEntry::call(1).param::<u8>("a").returns::<String>();
  assert_eq!(entry(), entry());
  assert_ne!(entry(), MethodEntry::call(1).param::<u16>("a").returns::<String>());
  assert_ne!(entry(), MethodEntry::call(1).param::<u8>("b").returns::<String>());
  assert_ne!(entry(), entry().docs("Gets."));
  assert_ne!(entry(), entry().yields::<u8>());
  assert_ne!(entry(), entry().accepts::<u8>());
  assert!(format!("{:?}", entry()).contains("alloc::string::String"));
}

#[test]
fn says_whether_a_method_declares_an_error_type() {
  assert!(!MethodEntry::call(1).declares_error());
  assert!(MethodEntry::call(1).error::<String>().declares_error());
  assert!(MethodEntry::notify(1).error::<String>().declares_error());
}

fn yields(codec: Codec) -> (Yields, mpsc::Receiver<Yielded>) {
  yields_with_typing(codec, None)
}

fn yields_with_typing(codec: Codec, typing: Option<Arc<super::Typing>>) -> (Yields, mpsc::Receiver<Yielded>) {
  let (sender, receiver) = mpsc::channel(1);
  (Yields::new(2, codec, sender, typing), receiver)
}

fn streaming(count: u64) -> Handler {
  Handler::server_stream(0, move |_, mut yields: Yields, _| async move {
    for item in 0..count {
      yields.send(Value::Unsigned(item)).await?;
    }
    Ok(())
  })
}

fn accepting() -> Handler {
  Handler::client_stream(0, |_, mut accepts: Accepts, _| async move {
    let mut count = 0;
    while accepts.next().await?.is_some() {
      count += 1;
    }
    Ok(Value::Unsigned(count))
  })
}

#[test]
fn serves_only_the_shape_of_a_client_stream_body() {
  let handler = accepting();
  for shape in [Shape::Unary, Shape::ServerStream, Shape::ClientStream, Shape::Bidirectional] {
    assert_eq!(handler.serves(shape), shape == Shape::ClientStream, "{shape:?}");
  }
}

fn bidiing() -> Handler {
  Handler::bidi(0, |_, mut yields: Yields, mut accepts: Accepts, _| async move {
    yields.send(Value::Unsigned(5)).await?;
    let taken = accepts.next().await?;
    yields.send(taken.unwrap_or(Value::Null)).await?;
    Ok(())
  })
}

#[test]
fn serves_only_the_shape_of_a_bidi_body() {
  let handler = bidiing();
  for shape in [Shape::Unary, Shape::ServerStream, Shape::ClientStream, Shape::Bidirectional] {
    assert_eq!(handler.serves(shape), shape == Shape::Bidirectional, "{shape:?}");
  }
}

#[tokio::test]
async fn runs_a_bidi_body_with_its_sink_and_its_source() {
  let (yields, mut session) = yields(Codec::Cbor);
  let Source {
    accepts,
    mut pulls,
    delivery,
    ..
  } = source();
  let (context, _) = context(Codec::Cbor);
  let running = tokio::spawn(bidiing().run(context, yields, accepts, Vec::new()));
  let first = tokio::time::timeout(EXPECT_WITHIN, session.recv())
    .await
    .expect("the first item from the bidi body")
    .unwrap();
  assert_eq!((first.stream, first.data.as_ref()), (2, &[0x05][..]));
  first.reply.send(Ok(())).unwrap();
  let pull = tokio::time::timeout(EXPECT_WITHIN, pulls.recv())
    .await
    .expect("a request for the next item");
  assert_eq!(pull, Some(2));
  delivery.send(item(1)).await.unwrap();
  let second = tokio::time::timeout(EXPECT_WITHIN, session.recv())
    .await
    .expect("the second item from the bidi body")
    .unwrap();
  assert_eq!(second.data.as_ref(), &[0x01][..]);
  second.reply.send(Ok(())).unwrap();
  let finished = tokio::time::timeout(EXPECT_WITHIN, running)
    .await
    .expect("the bidi body to finish");
  assert!(matches!(finished.unwrap(), Ok(Finished::End)));
}

#[tokio::test]
async fn answers_closed_to_every_take_of_an_accepts_with_no_call() {
  let mut accepts = Accepts::closed(Codec::Cbor);
  for _ in 0..2 {
    assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
  }
}

struct Source {
  accepts: Accepts,
  pulls: mpsc::Receiver<u64>,
  delivery: mpsc::Sender<Delivered>,
  input: Arc<InputState>,
}

fn assert_input_failure(input: &InputState, expected: ItemFailure) {
  assert_eq!(input.failure(), Some(expected));
  assert_eq!(input.failed().now_or_never(), Some(()));
  assert_eq!(input.failed().now_or_never(), None);
}

fn source() -> Source {
  source_within(DataLimits::default())
}

fn source_within(limits: DataLimits) -> Source {
  source_with_typing(Codec::Cbor, limits, None)
}

fn source_with_typing(codec: Codec, limits: DataLimits, typing: Option<Arc<super::Typing>>) -> Source {
  let (asking, pulls) = mpsc::channel(4);
  let (delivery, delivered) = mpsc::channel(1);
  let input = Arc::new(InputState::default());
  let accepts = Accepts::new(2, codec, limits, asking, delivered, Arc::clone(&input), typing);
  Source {
    accepts,
    pulls,
    delivery,
    input,
  }
}

#[tokio::test]
async fn compatible_items_accept_new_data_but_never_yield_a_catch_all() {
  use crate::test_support::{Event, Status, newer_event, received_event};

  for codec in [Codec::Cbor, Codec::Json] {
    let mut source = source_with_typing(codec, DataLimits::default(), Some(client_stream_typing::<Event>()));
    let mut data = Vec::new();
    pavia_proto::data::encode(&newer_event(codec), codec, &mut data).unwrap();
    source.delivery.try_send(Delivered::Item(data.into())).unwrap();
    assert_eq!(source.accepts.next().await.unwrap(), Some(received_event()));
    assert_eq!(source.input.failure(), None);
    assert_eq!(source.pulls.try_recv(), Ok(2));
    let error = typed_yield_error::<Status>(codec, Value::Text("New".into())).await;
    assert!(
      matches!(error, ItemError::Typed(e) if matches!(e.problem(), pavia_codec::Problem::Value(pavia_contract::ValueError::UnknownVariant(name)) if name == "New"))
    );
  }
}

#[tokio::test]
async fn service_streams_convert_items_but_never_queue_a_catch_all() {
  use crate::service;
  use crate::test_support::Status;

  for codec in [Codec::Cbor, Codec::Json] {
    let source = source_with_typing(codec, DataLimits::default(), Some(client_stream_typing::<Status>()));
    let mut accepts = service::Accepts::<Status>::new(source.accepts);
    let mut data = Vec::new();
    pavia_proto::data::encode(&Value::Text("New".into()), codec, &mut data).unwrap();
    source.delivery.try_send(Delivered::Item(data.into())).unwrap();
    assert!(matches!(accepts.next().await.unwrap(), Some(Status::Unknown(name)) if name == "New"));
    source.delivery.try_send(Delivered::Ended).unwrap();
    assert!(accepts.next().await.unwrap().is_none());

    let mut closed = service::Yields::new(Yields::closed(codec));
    assert!(matches!(
      closed.send(Status::Unknown("Idle".into())).await,
      Err(ItemError::Refused(ItemRefused::Closed))
    ));

    let (raw, mut session) = yields(codec);
    let mut sink = service::Yields::<Status>::new(raw);
    for name in ["New", "Idle"] {
      let error = tokio::time::timeout(EXPECT_WITHIN, sink.send(Status::Unknown(name.into())))
        .await
        .unwrap()
        .unwrap_err();
      assert!(
        matches!(error, ItemError::Typed(e) if matches!(e.problem(), pavia_codec::Problem::Value(pavia_contract::ValueError::CatchAllNotEncodable)))
      );
      assert!(matches!(session.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }
  }
}

#[test]
fn service_arguments_share_one_budget_and_distinguish_faults_from_limits() {
  use crate::__private::read_arguments;
  let (mut ctx, _) = context(Codec::Cbor);
  ctx.limits.max_decoded = size_of::<u64>();
  let arg = || Value::Array(vec![Value::Unsigned(7)]);
  assert_eq!(read_arguments::<(Vec<u64>,)>(&ctx, vec![arg()]).unwrap().0, [7]);
  let error = read_arguments::<(Vec<u64>, Vec<u64>)>(&ctx, vec![arg(), arg()]).unwrap_err();
  let HandlerError::Status(status) = error else { panic!() };
  assert_eq!(StatusCode::from(status.code()), StatusCode::InvalidArgument);
  assert!(matches!(
    read_arguments::<(String,)>(&ctx, vec![arg()]),
    Err(HandlerError::Unexpected(_))
  ));
}

#[tokio::test]
async fn a_gate_valid_item_can_exhaust_the_conversion_depth() {
  #[derive(Contract)]
  struct Link {
    #[pavia(optional)]
    next: Option<Box<Link>>,
  }

  let limits = DataLimits {
    max_depth: pavia_proto::data::DEPTH_CEILING,
    ..DataLimits::default()
  };
  let mut source = source_with_typing(Codec::Json, limits, Some(client_stream_typing::<Link>()));
  let data = format!("{}{{}}{}", r#"{"next":"#.repeat(86), "}".repeat(86));
  source.delivery.try_send(Delivered::Item(data.into())).unwrap();
  let mut accepts = crate::service::Accepts::<Link>::new(source.accepts);
  let Err(AcceptError::Typed(error)) = accepts.next().await else {
    panic!()
  };
  assert_eq!(
    error.problem(),
    &pavia_codec::Problem::Value(pavia_contract::ValueError::TooDeep)
  );
  assert_input_failure(&source.input, ItemFailure::Undecodable);
  assert_eq!(source.pulls.try_recv(), Ok(2));
  assert_eq!(source.pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
}

#[tokio::test]
async fn a_conversion_mismatch_is_a_server_fault() {
  let mut source = source_with_typing(Codec::Cbor, DataLimits::default(), Some(client_stream_typing::<u64>()));
  source.delivery.try_send(item(1)).unwrap();
  let mut accepts = crate::service::Accepts::<String>::new(source.accepts);
  assert!(matches!(accepts.next().await, Err(AcceptError::Conversion(_))));
  assert_input_failure(&source.input, ItemFailure::Conversion);
  assert_eq!(source.pulls.try_recv(), Ok(2));
  assert_eq!(source.pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
}

async fn typed_source_error(byte: u8) -> AcceptError {
  let Source {
    mut accepts,
    mut pulls,
    delivery,
    input,
  } = source_with_typing(Codec::Cbor, DataLimits::default(), Some(client_stream_typing::<u64>()));
  delivery.try_send(item(byte)).unwrap();
  let error = accepts.next().await.unwrap_err();
  assert_input_failure(&input, ItemFailure::Undecodable);
  assert_eq!(pulls.try_recv(), Ok(2));
  assert_eq!(pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
  error
}

#[tokio::test]
async fn a_typed_source_marks_a_mismatched_item_undecodable() {
  let error = typed_source_error(0xf5).await;
  assert!(matches!(error, AcceptError::Typed(_)), "{error:?}");
  assert_eq!(
    error.to_string(),
    "the item does not match the declared input type or exceeds a conversion limit"
  );
}

#[tokio::test]
async fn a_typed_source_reports_truncated_cbor_as_undecodable() {
  let error = typed_source_error(0x18).await;
  assert!(matches!(error, AcceptError::Undecodable(DecodeError::Malformed)), "{error:?}");
}

fn item(number: u8) -> Delivered {
  Delivered::Item(Bytes::from(vec![number]))
}

#[tokio::test]
async fn keeps_the_item_the_session_delivered_to_a_take_that_was_dropped() {
  let Source {
    mut accepts,
    mut pulls,
    delivery,
    ..
  } = source();
  tokio::select! {
    biased;
    _ = accepts.next() => panic!("nothing was delivered yet"),
    () = std::future::ready(()) => {}
  }
  assert_eq!(pulls.try_recv(), Ok(2));
  delivery.try_send(item(1)).unwrap();
  assert_eq!(accepts.next().await.unwrap(), Some(Value::Unsigned(1)));
  assert_eq!(pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  for number in [2, 3] {
    delivery.try_send(item(number)).unwrap();
    assert_eq!(accepts.next().await.unwrap(), Some(Value::Unsigned(u64::from(number))));
    assert_eq!(pulls.try_recv(), Ok(2));
  }
  delivery.try_send(Delivered::Ended).unwrap();
  assert_eq!(accepts.next().await.unwrap(), None);
  assert_eq!(pulls.try_recv(), Ok(2));
}

#[tokio::test]
async fn answers_none_to_every_take_after_the_end() {
  let Source {
    mut accepts,
    mut pulls,
    delivery,
    ..
  } = source();
  delivery.try_send(Delivered::Ended).unwrap();
  for _ in 0..3 {
    assert_eq!(accepts.next().await.unwrap(), None);
  }
  assert_eq!(pulls.try_recv(), Ok(2));
  assert_eq!(pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn stops_at_an_item_that_does_not_decode_and_answers_closed_after_it() {
  let Source {
    mut accepts,
    mut pulls,
    delivery,
    input,
  } = source();
  delivery.try_send(item(0xff)).unwrap();
  assert!(matches!(accepts.next().await, Err(AcceptError::Undecodable(_))));
  assert_input_failure(&input, ItemFailure::Undecodable);
  assert_eq!(pulls.try_recv(), Ok(2));
  assert_eq!(pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
  for _ in 0..2 {
    assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
  }
  assert_eq!(pulls.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn stops_at_an_item_past_the_decoded_size_limit() {
  let three_values = 3 * 32;
  let at = DataLimits {
    max_decoded: three_values,
    ..DataLimits::default()
  };
  let two_items = Delivered::Item(Bytes::from_static(&[0x82, 0x00, 0x00]));
  let Source {
    mut accepts,
    delivery,
    pulls: _pulls,
    ..
  } = source_within(at);
  delivery.try_send(two_items).unwrap();
  assert_eq!(
    accepts.next().await.unwrap(),
    Some(Value::Array(vec![Value::Unsigned(0), Value::Unsigned(0)]))
  );
  let below = DataLimits {
    max_decoded: three_values - 1,
    ..DataLimits::default()
  };
  let Source {
    mut accepts,
    delivery,
    input,
    pulls: _pulls,
  } = source_within(below);
  delivery
    .try_send(Delivered::Item(Bytes::from_static(&[0x82, 0x00, 0x00])))
    .unwrap();
  assert!(matches!(
    accepts.next().await,
    Err(AcceptError::Undecodable(DecodeError::OverBudget))
  ));
  assert_input_failure(&input, ItemFailure::Undecodable);
}

#[tokio::test]
async fn answers_closed_when_the_session_stopped_listening_for_pulls() {
  let Source { mut accepts, pulls, .. } = source();
  drop(pulls);
  assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
}

#[tokio::test]
async fn answers_closed_when_the_session_dropped_the_slot_of_the_call() {
  let Source {
    mut accepts,
    mut pulls,
    delivery,
    ..
  } = source();
  drop(delivery);
  assert!(matches!(accepts.next().await, Err(AcceptError::Closed)));
  assert_eq!(pulls.try_recv(), Ok(2));
}

#[tokio::test]
async fn makes_a_handler_stop_at_closed_with_the_question_mark() {
  assert!(matches!(
    HandlerError::<Value>::from(AcceptError::Closed),
    HandlerError::Closed
  ));
  let (context, _) = context(Codec::Cbor);
  let finished = accepting()
    .run(context, Yields::closed(Codec::Cbor), Accepts::closed(Codec::Cbor), Vec::new())
    .await;
  assert!(matches!(finished, Err(HandlerError::Closed)));
}

#[test]
fn serves_only_the_shape_of_its_body() {
  let unary = Handler::new(0, |_| async { Value::Null });
  let stream = streaming(0);
  for shape in [Shape::Unary, Shape::ServerStream, Shape::ClientStream, Shape::Bidirectional] {
    assert_eq!(unary.serves(shape), shape == Shape::Unary, "unary, {shape:?}");
    assert_eq!(stream.serves(shape), shape == Shape::ServerStream, "server stream, {shape:?}");
  }
  assert_eq!(stream.params(), 0);
}

#[tokio::test]
async fn hands_each_item_to_the_session_encoded_and_returns_its_answer() {
  for (codec, data) in [(Codec::Cbor, &[0x18, 50][..]), (Codec::Json, b"50")] {
    let (mut yields, mut session) = yields(codec);
    let answering = tokio::spawn(async move {
      let mut seen = Vec::new();
      for answer in [Ok(()), Err(ItemRefused::TooLarge { length: 9, limit: 8 })] {
        let Yielded { stream, data, reply } = session.recv().await.unwrap();
        seen.push((stream, data));
        reply.send(answer).unwrap();
      }
      seen
    });
    assert!(matches!(yields.send(Value::Unsigned(50)).await, Ok(())), "{codec:?}");
    assert!(
      matches!(
        yields.send(Value::Unsigned(50)).await,
        Err(ItemError::Refused(ItemRefused::TooLarge { length: 9, limit: 8 }))
      ),
      "{codec:?}"
    );
    let item = (2, Bytes::copy_from_slice(data));
    assert_eq!(answering.await.unwrap(), [item.clone(), item], "{codec:?}");
  }
}

fn typed_yield_sink<T: Contract>(codec: Codec) -> (Yields, mpsc::Receiver<Yielded>) {
  let mut methods = Services::new();
  let entry = MethodEntry::call(streaming(0)).with_shape(Shape::ServerStream).yields::<T>();
  register_typed(&mut methods, "chat/feed", entry).unwrap();
  let typing = methods.registry.server_method("chat/feed").unwrap().typing().cloned();
  yields_with_typing(codec, typing)
}

async fn typed_yield_error<T: Contract>(codec: Codec, item: Value) -> ItemError {
  let (mut sink, mut session) = typed_yield_sink::<T>(codec);
  let error = tokio::time::timeout(EXPECT_WITHIN, sink.send(item))
    .await
    .expect("the item to be refused")
    .unwrap_err();
  assert!(matches!(session.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
  error
}

#[tokio::test]
async fn typed_yields_distinguish_codec_failures_from_type_mismatches() {
  let mismatch = typed_yield_error::<u64>(Codec::Cbor, Value::Bool(true)).await;
  assert!(
    matches!(&mismatch, ItemError::Typed(error) if matches!(error.problem(), pavia_codec::Problem::Value(pavia_contract::ValueError::Expected(_)))),
    "{mismatch:?}"
  );
  let error = typed_yield_error::<f64>(Codec::Json, Value::Float(f64::NAN)).await;
  assert!(matches!(error, ItemError::Encode(EncodeError::NotJson)), "{error:?}");
}

#[tokio::test]
async fn typed_yields_report_the_codec_failure_of_an_unencodable_item() {
  struct AnyItem;

  impl Contract for AnyItem {
    fn name() -> String {
      "any".into()
    }

    fn contract_type(_: &mut pavia_contract::TypeTable) -> Type {
      Type::from(Primitive::Any)
    }
  }

  let value = Value::Map(vec![
    (Value::Text("k".into()), Value::Unsigned(1)),
    (Value::Text("k".into()), Value::Unsigned(2)),
  ]);
  let error = typed_yield_error::<AnyItem>(Codec::Cbor, value).await;
  assert!(matches!(error, ItemError::Encode(EncodeError::DuplicateKey)), "{error:?}");
}

#[tokio::test]
async fn typed_yields_refuse_a_too_deep_item_as_an_encode_failure() {
  #[derive(Contract)]
  struct Nest {
    children: Vec<Nest>,
  }

  for codec in [Codec::Cbor, Codec::Json] {
    let nest = |children| Value::Map(vec![(Value::Text("children".into()), Value::Array(children))]);
    let (chain, value) = (0..8).fold((Nest { children: vec![] }, nest(vec![])), |(chain, value), _| {
      (Nest { children: vec![chain] }, nest(vec![value]))
    });
    assert_eq!(
      pavia_codec::to_value(&chain).unwrap_err().problem(),
      &pavia_codec::Problem::Value(pavia_contract::ValueError::TooDeep)
    );
    let (sink, mut session) = typed_yield_sink::<Nest>(codec);
    let mut items = crate::service::Yields::<Nest>::new(sink);
    let sent = tokio::time::timeout(EXPECT_WITHIN, items.send(chain))
      .await
      .expect("a depth error for the nested item");
    assert!(
      matches!(sent, Err(ItemError::Encode(EncodeError::TooDeep))),
      "{codec:?} {sent:?}"
    );
    assert!(matches!(session.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

    let error = typed_yield_error::<Nest>(codec, value).await;
    assert!(
      matches!(error, ItemError::Encode(EncodeError::TooDeep)),
      "{codec:?} {error:?}"
    );
  }
}

#[tokio::test]
async fn refuses_an_item_that_does_not_encode_and_hands_nothing_to_the_session() {
  let (mut yields, mut session) = yields(Codec::Cbor);
  let too_deep = nested(17);
  let sent = tokio::time::timeout(EXPECT_WITHIN, yields.send(too_deep))
    .await
    .expect("a depth error for the nested item");
  assert!(matches!(sent, Err(ItemError::Encode(EncodeError::TooDeep))));
  let (mut yields, mut json_session) = self::yields(Codec::Json);
  let sent = tokio::time::timeout(EXPECT_WITHIN, yields.send(Value::Float(f64::NAN)))
    .await
    .expect("a JSON encoding error for NaN");
  assert!(matches!(sent, Err(ItemError::Encode(_))));
  assert!(session.try_recv().is_err());
  assert!(json_session.try_recv().is_err());
}

#[tokio::test]
async fn refuses_an_item_once_the_session_is_gone() {
  let (mut yields, session) = yields(Codec::Cbor);
  drop(session);
  assert!(matches!(
    yields.send(Value::Null).await,
    Err(ItemError::Refused(ItemRefused::Closed))
  ));
  let (mut yields, mut session) = self::yields(Codec::Cbor);
  let dropping = tokio::spawn(async move { drop(session.recv().await) });
  assert!(matches!(
    yields.send(Value::Null).await,
    Err(ItemError::Refused(ItemRefused::Closed))
  ));
  dropping.await.unwrap();
}

#[test]
fn ends_the_call_internal_for_an_item_error_and_quietly_once_closed() {
  let encode: HandlerError = ItemError::Encode(EncodeError::TooDeep).into();
  let HandlerError::Unexpected(error) = encode else {
    panic!("expected an unexpected error");
  };
  assert_eq!(error.to_string(), "the item does not encode");
  assert!(error.source().is_some());
  let too_large: HandlerError = ItemError::Refused(ItemRefused::TooLarge { length: 9, limit: 8 }).into();
  let HandlerError::Unexpected(error) = too_large else {
    panic!("expected an unexpected error");
  };
  assert_eq!(error.to_string(), "the session did not send the item");
  assert_eq!(
    error.source().map(ToString::to_string).as_deref(),
    Some("the ITEM frame is 9 bytes, above the client's limit of 8")
  );
  assert!(matches!(
    HandlerError::<Value>::from(ItemError::Refused(ItemRefused::Closed)),
    HandlerError::Closed
  ));
}

#[tokio::test]
async fn ends_a_server_stream_with_end_after_its_items() {
  let (context, _) = context(Codec::Cbor);
  let (yields, mut session) = yields(Codec::Cbor);
  let answering = tokio::spawn(async move {
    let mut streams = Vec::new();
    while let Some(Yielded { stream, reply, .. }) = session.recv().await {
      streams.push(stream);
      reply.send(Ok(())).unwrap();
    }
    streams
  });
  let finished = streaming(3)
    .run(context, yields, Accepts::closed(Codec::Cbor), Vec::new())
    .await;
  assert!(matches!(finished, Ok(Finished::End)));
  assert_eq!(answering.await.unwrap(), [2, 2, 2]);
}

#[tokio::test]
async fn refuses_every_item_of_a_sink_with_no_call() {
  let mut yields = Yields::closed(Codec::Cbor);
  assert!(matches!(
    yields.send(Value::Null).await,
    Err(ItemError::Refused(ItemRefused::Closed))
  ));
  assert!(matches!(
    yields.send(nested(17)).await,
    Err(ItemError::Refused(ItemRefused::Closed))
  ));
}

#[tokio::test]
async fn keeps_an_answer_the_session_gave_before_it_ended() {
  for _ in 0..32 {
    let (mut yields, mut session) = yields(Codec::Cbor);
    let answering = tokio::spawn(async move {
      let yielded = tokio::time::timeout(EXPECT_WITHIN, session.recv())
        .await
        .expect("an item for the session to answer")
        .unwrap();
      yielded.reply.send(Ok(())).unwrap();
    });
    let sending = yields.send(Value::Null);
    let (sent, answered) = tokio::join!(sending, answering);
    answered.unwrap();
    assert!(sent.is_ok());
  }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_an_item_whose_session_ends_while_it_encodes() {
  let (sender, receiver) = mpsc::channel(1);
  let queue = sender.clone();
  let mut yields = Yields::new(2, Codec::Cbor, sender, None);
  let large = Value::Array(vec![Value::Null; 1_000_000]);
  let sending = tokio::spawn(async move { yields.send(large).await });
  let reserved = async {
    while queue.capacity() > 0 {
      tokio::task::yield_now().await;
    }
  };
  tokio::time::timeout(Duration::from_secs(10), reserved)
    .await
    .expect("send reserves a slot");
  drop(receiver);
  let answered = tokio::time::timeout(Duration::from_secs(10), sending).await;
  assert!(matches!(answered, Ok(Ok(Err(ItemError::Refused(ItemRefused::Closed))))));
}

#[tokio::test]
async fn refuses_an_item_that_does_not_encode_once_the_session_is_gone() {
  let (mut yields, session) = yields(Codec::Cbor);
  drop(session);
  assert!(matches!(
    yields.send(nested(17)).await,
    Err(ItemError::Refused(ItemRefused::Closed))
  ));
}

#[test]
fn notify_declared_logs_each_refusal_and_accepts_a_matching_notification() {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method("ui/ask", MethodEntry::call(()))
    .unwrap();
  methods
    .registry
    .register_client_method("ui/show", MethodEntry::notify(()).param::<String>("text"))
    .unwrap();
  for (name, count, accepted) in [
    ("ui/missing", 0, false),
    ("ui/ask", 0, false),
    ("ui/show", 0, false),
    ("ui/show", 1, true),
  ] {
    let (log, _guard) = crate::test_support::capture_log();
    let method = MethodName::parse(name).unwrap();
    assert_eq!(
      super::notify_declared(methods.registry.client_declarations(), &method, count, None),
      accepted
    );
    let text = log.text();
    assert_eq!(
      text
        .lines()
        .filter(|line| line.contains("notification to the client refused") && line.contains(name))
        .count(),
      usize::from(!accepted),
      "{text}"
    );
  }
}
