//! Handler reads of the calling session: its principal and its own group membership (§7.5, §13.2, §13.3).

#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;
#[path = "support/test_user.rs"]
mod test_user;

use std::pin::Pin;
use std::sync::Arc;

use ciborium::Value as Cbor;
use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::auth::AllowAll;
use pavia_server::methods::{Handler, HandlerContext, HandlerError, MethodEntry, MethodRegistry};
use pavia_server::sessions::{GroupName, Registry};
use pavia_server::websocket::{Config, Endpoint, Transport};
use test_user::TestUser;
use tokio::time::timeout;

use support::{EXPECT_WITHIN, Socket, receive, send, welcomed};

type Session = Pin<Box<dyn Future<Output = ()> + Send>>;

fn endpoint(sessions: Registry, methods: MethodRegistry<Handler>) -> Endpoint<impl Fn(Transport) -> Session + Clone> {
  let methods = Arc::new(methods);
  Endpoint::new(
    Config::new("/rt", &SessionConfig::default().validate().unwrap()),
    move |transport: Transport| -> Session {
      let sessions = sessions.clone();
      let methods = Arc::clone(&methods);
      Box::pin(async move {
        pavia_server::session::run(transport, &sessions, &methods, &TestUser::Bearer, &Arc::new(AllowAll)).await;
      })
    },
  )
}

async fn call(socket: &mut Socket, stream: u64, method: &str) -> Cbor {
  send(
    socket,
    stream,
    0x10,
    vec![(2.into(), method.into()), (5.into(), 0.into())],
    vec![0x80],
  )
  .await;
  let frames = timeout(EXPECT_WITHIN, receive(socket)).await.unwrap();
  let [result] = frames.as_slice() else {
    panic!("expected one result for {method}: {frames:?}");
  };
  assert_eq!((result.stream, result.frame_type), (stream, 0x13));
  ciborium::de::from_reader(&result.data[..]).unwrap()
}

#[tokio::test]
async fn names_the_caller_from_the_server_side() {
  let registry = Registry::new();
  let mut methods = MethodRegistry::new();
  let whoami = Handler::with_context(0, |context: HandlerContext, _| async move {
    Ok(
      context
        .principal()
        .user()
        .map_or(Value::Null, |user| Value::Text(user.to_owned())),
    )
  });
  methods
    .register_server_method("room/whoami", MethodEntry::call(whoami))
    .unwrap();
  let endpoint = endpoint(registry.clone(), methods);
  let (mut ana, _) = welcomed(&endpoint, &registry, 1, Some("ana")).await;
  let (mut anonymous, _) = welcomed(&endpoint, &registry, 1, None).await;
  assert_eq!(call(&mut ana, 2, "room/whoami").await, Cbor::Text("ana".to_owned()));
  assert_eq!(call(&mut anonymous, 2, "room/whoami").await, Cbor::Null);
}

#[tokio::test]
async fn tells_each_client_whether_its_own_session_is_in_the_room() {
  let registry = Registry::new();
  let mut methods = MethodRegistry::new();
  let join = Handler::with_context(0, |context: HandlerContext, _| async move {
    context
      .join_group(&GroupName::parse("room:42").unwrap())
      .map(Value::Bool)
      .map_err(HandlerError::unexpected)
  });
  let leave = Handler::with_context(0, |context: HandlerContext, _| async move {
    Ok(Value::Bool(context.leave_group("room:42")))
  });
  let inside = Handler::with_context(0, |context: HandlerContext, _| async move {
    Ok(Value::Bool(context.is_in_group(&GroupName::parse("room:42").unwrap())))
  });
  methods.register_server_method("room/join", MethodEntry::call(join)).unwrap();
  methods
    .register_server_method("room/leave", MethodEntry::call(leave))
    .unwrap();
  methods
    .register_server_method("room/inside", MethodEntry::call(inside))
    .unwrap();
  let endpoint = endpoint(registry.clone(), methods);
  let (mut a, _) = welcomed(&endpoint, &registry, 1, None).await;
  let (mut b, b_id) = welcomed(&endpoint, &registry, 1, None).await;
  let (mut c, _) = welcomed(&endpoint, &registry, 1, None).await;
  assert_eq!(call(&mut a, 2, "room/join").await, Cbor::Bool(true));
  assert_eq!(call(&mut b, 2, "room/join").await, Cbor::Bool(true));
  assert_eq!(call(&mut a, 4, "room/inside").await, Cbor::Bool(true));
  assert_eq!(call(&mut c, 2, "room/inside").await, Cbor::Bool(false));
  assert_eq!(call(&mut a, 6, "room/leave").await, Cbor::Bool(true));
  assert_eq!(call(&mut a, 8, "room/inside").await, Cbor::Bool(false));
  assert_eq!(call(&mut b, 4, "room/inside").await, Cbor::Bool(true));
  assert_eq!(registry.group_members("room:42"), [b_id]);
}
