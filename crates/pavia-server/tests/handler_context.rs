//! Handler reads of the calling session: its principal and its own group membership (§7.5, §13.2, §13.3).

#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;

use std::sync::Arc;

use ciborium::Value as Cbor;
use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_server::__private::{Handler, MethodEntry, register_server_method};
use pavia_server::methods::{HandlerContext, HandlerError};
use pavia_server::service::Services;
use pavia_server::sessions::GroupName;
use tokio::time::timeout;

use support::{EXPECT_WITHIN, Socket, endpoint, receive, send, welcomed};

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
  let registry = pavia_server::__private::session_registry();
  let mut methods = Services::new();
  let whoami = Handler::with_context(0, |context: HandlerContext, _| async move {
    Ok(
      context
        .principal()
        .user()
        .map_or(Value::Null, |user| Value::Text(user.to_owned())),
    )
  });
  register_server_method(&mut methods, "room/whoami", MethodEntry::call(whoami)).unwrap();
  let endpoint = endpoint(registry.clone(), Arc::new(methods), SessionConfig::default());
  let (mut ana, _) = welcomed(&endpoint, &registry, 1, Some("ana")).await;
  let (mut anonymous, _) = welcomed(&endpoint, &registry, 1, None).await;
  assert_eq!(call(&mut ana, 2, "room/whoami").await, Cbor::Text("ana".to_owned()));
  assert_eq!(call(&mut anonymous, 2, "room/whoami").await, Cbor::Null);
}

#[tokio::test]
async fn tells_each_client_whether_its_own_session_is_in_the_room() {
  let registry = pavia_server::__private::session_registry();
  let mut methods = Services::new();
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
  register_server_method(&mut methods, "room/join", MethodEntry::call(join)).unwrap();
  register_server_method(&mut methods, "room/leave", MethodEntry::call(leave)).unwrap();
  register_server_method(&mut methods, "room/inside", MethodEntry::call(inside)).unwrap();
  let endpoint = endpoint(registry.clone(), Arc::new(methods), SessionConfig::default());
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
