#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use pavia_proto::data::{Codec, Value};
use pavia_proto::registry::StatusCode;
use pavia_proto::session::{Config as SessionConfig, ValidConfig};
use pavia_proto::session_id::SessionId;
use pavia_server::__private::{MethodEntry, register_client_method};
use pavia_server::auth::AllowAll;
use pavia_server::methods::{EndpointContext, MethodName};
use pavia_server::service::Services;
use pavia_server::sessions::{CallOptions, DEFAULT_CALL_DEADLINE, GroupName, Registry, Target, UserId};
use pavia_server::websocket::{Config, Endpoint};
use tokio::time::timeout;

use support::{EXPECT_WITHIN, Socket, TestUser, endpoint, receive, send, until, welcomed, welcomed_with_codec};

async fn peers(first: Codec) -> (Registry, EndpointContext, [(Socket, SessionId); 2]) {
  let registry = pavia_server::__private::session_registry();
  let mut methods = Services::new();
  register_client_method(&mut methods, "ui/value", MethodEntry::notify(()).param::<u64>("value")).unwrap();
  register_client_method(&mut methods, "ui/confirm", MethodEntry::call(()).returns::<bool>()).unwrap();
  let methods = Arc::new(methods);
  let mut config = SessionConfig::default();
  if first == Codec::Json {
    config.codecs = vec![Codec::Json, Codec::Cbor];
  }
  let endpoint = endpoint(registry.clone(), Arc::clone(&methods), config);
  let context = pavia_server::__private::endpoint_context(registry.clone(), &methods, endpoint.config());
  let a = welcomed_with_codec(&endpoint, &registry, 1, Some("ana"), first).await;
  let b = welcomed(&endpoint, &registry, 1, None).await;
  (registry, context, [a, b])
}

async fn quiet(socket: &mut Socket) {
  assert!(timeout(Duration::from_millis(15), socket.next()).await.is_err());
}

async fn expect_frame(socket: &mut Socket, stream: u64, kind: u8, method: &str, data: &[u8]) {
  let frames = timeout(EXPECT_WITHIN, receive(socket)).await.unwrap();
  let [frame] = frames.as_slice() else {
    panic!("expected one frame, got {frames:?}");
  };
  assert_eq!((frame.stream, frame.frame_type, frame.data.as_slice()), (stream, kind, data));
  let header = frame.header.as_ref().unwrap().as_map().unwrap();
  assert!(header.contains(&(2.into(), method.into())));
}

async fn notify(context: &EndpointContext, target: Target) {
  let method = MethodName::parse("ui/value").unwrap();
  context.notify(&target, &method, vec![Value::Unsigned(7)]).await.unwrap();
}

async fn notify_both(first: Codec, first_data: &[u8]) {
  let (_, context, mut clients) = peers(first).await;
  let group = GroupName::parse("g").unwrap();
  for (_, id) in &clients {
    assert_eq!(context.add_to_group(id, &group), Ok(true));
  }
  check_target(
    &context,
    &mut clients,
    Target::group(group),
    [Some(first_data), Some(&[0x81, 7])],
  )
  .await;
}

async fn check_target(
  context: &EndpointContext,
  clients: &mut [(Socket, SessionId); 2],
  target: Target,
  expected: [Option<&[u8]>; 2],
) {
  let sender = context.clone();
  let task = tokio::spawn(async move { notify(&sender, target).await });
  timeout(EXPECT_WITHIN, task).await.unwrap().unwrap();
  for ((socket, _), data) in clients.iter_mut().zip(expected) {
    if let Some(data) = data {
      expect_frame(socket, 0, 0x20, "ui/value", data).await;
    }
    quiet(socket).await;
  }
}

#[tokio::test]
async fn the_endpoint_context_lists_live_sessions_by_user_and_group() {
  let config = Config::new("/rt", &ValidConfig::default());
  let endpoint = Endpoint::serving(config, Services::new(), TestUser::Bearer, AllowAll);
  let context = endpoint.context();
  let sessions = context.sessions();
  let group = GroupName::parse("lobby").unwrap();
  let (other, _) = welcomed(&endpoint, sessions, 1, Some("bo")).await;
  assert!(sessions.user_sessions("ana").is_empty());
  assert!(sessions.group_members(group.as_str()).is_empty());

  let (first, a) = welcomed(&endpoint, sessions, 1, Some("ana")).await;
  assert_eq!(context.add_to_group(&a, &group), Ok(true));
  assert_eq!(sessions.user_sessions("ana"), std::slice::from_ref(&a));
  assert_eq!(sessions.group_members(group.as_str()), std::slice::from_ref(&a));

  let (second, b) = welcomed(&endpoint, sessions, 1, Some("ana")).await;
  assert_eq!(context.add_to_group(&b, &group), Ok(true));
  for ids in [sessions.user_sessions("ana"), sessions.group_members(group.as_str())] {
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&a) && ids.contains(&b));
  }

  assert_eq!(sessions.len(), 3);
  drop((first, second, other));
  timeout(EXPECT_WITHIN, until(|| sessions.is_empty())).await.unwrap();
  assert_eq!(sessions.len(), 0);
  assert!(sessions.user_sessions("ana").is_empty());
  assert!(sessions.group_members(group.as_str()).is_empty());
}

#[tokio::test]
async fn a_spawned_task_notifies_exactly_the_sessions_selected_by_each_target() {
  let (_, context, mut clients) = peers(Codec::Json).await;
  let a = clients[0].1.clone();
  let b = clients[1].1.clone();
  let x = GroupName::parse("x").unwrap();
  let y = GroupName::parse("y").unwrap();
  assert_eq!(context.add_to_group(&a, &x), Ok(true));
  assert_eq!(context.add_to_group(&a, &y), Ok(true));
  assert_eq!(context.add_to_group(&b, &y), Ok(true));
  let ana = UserId::parse("ana").unwrap();
  let json = Some(b"[7]".as_slice());
  let cbor = Some([0x81, 7].as_slice());
  for (target, expected) in [
    (Target::all(), [json, cbor]),
    (Target::session(a.clone()), [json, None]),
    (Target::sessions([b.clone(), b]), [None, cbor]),
    (Target::groups([x, y]), [json, cbor]),
    (Target::user(ana.clone()), [json, None]),
    (Target::users([ana, UserId::parse("missing").unwrap()]), [json, None]),
    (Target::all().except([a]), [None, cbor]),
  ] {
    check_target(&context, &mut clients, target, expected).await;
  }
}

#[tokio::test]
async fn an_endpoint_offering_json_first_notifies_its_json_sessions_through_the_handle() {
  notify_both(Codec::Json, b"[7]").await;
}

#[test]
fn the_handle_is_clone_send_sync_and_static() {
  fn handle<T: Clone + Send + Sync + 'static>() {}
  handle::<EndpointContext>();
}

#[tokio::test]
async fn a_spawned_task_notifies_a_group_and_each_member_receives_one_notify() {
  notify_both(Codec::Cbor, &[0x81, 7]).await;
}

#[tokio::test]
async fn a_spawned_task_adds_a_session_to_a_group_and_its_notify_reaches_it() {
  let (_, context, [(mut member, id), (mut outside, other)]) = peers(Codec::Cbor).await;
  let task = tokio::spawn(async move {
    let group = GroupName::parse("g").unwrap();
    let missing = SessionId::parse("s_missing").unwrap();
    assert_eq!(context.add_to_group(&missing, &group), Ok(false));
    assert!(!context.remove_from_group(&missing, "g"));
    assert_eq!(context.add_to_group(&id, &group), Ok(true));
    assert_eq!(context.add_to_group(&other, &group), Ok(true));
    assert!(context.remove_from_group(&other, "g"));
    notify(&context, Target::group(group)).await;
  });
  timeout(EXPECT_WITHIN, task).await.unwrap().unwrap();
  expect_frame(&mut member, 0, 0x20, "ui/value", &[0x81, 7]).await;
  quiet(&mut outside).await;
}

fn confirm() -> MethodName {
  MethodName::parse("ui/confirm").unwrap()
}

#[tokio::test]
async fn a_spawned_task_calls_one_session_and_gets_its_result() {
  let (_, context, [(mut client, id), (mut other, _)]) = peers(Codec::Cbor).await;
  let task = tokio::spawn(async move { context.call(&id, &confirm(), Vec::new(), CallOptions::default()).await });
  expect_frame(&mut client, 1, 0x10, "ui/confirm", &[0x80]).await;
  send(&mut client, 1, 0x13, vec![], vec![0xf5]).await;
  assert_eq!(timeout(EXPECT_WITHIN, task).await.unwrap().unwrap(), Ok(Value::Bool(true)));
  quiet(&mut other).await;
}

#[tokio::test(start_paused = true)]
async fn without_deadline_accepts_a_late_reply_through_the_endpoint() {
  let (_, context, [(mut client, id), _]) = peers(Codec::Cbor).await;
  let options = CallOptions::default().without_deadline();
  let task = tokio::spawn(async move { context.call(&id, &confirm(), Vec::new(), options).await });
  expect_frame(&mut client, 1, 0x10, "ui/confirm", &[0x80]).await;
  tokio::time::sleep(DEFAULT_CALL_DEADLINE + Duration::from_secs(1)).await;
  send(&mut client, 1, 0x13, vec![], vec![0xf5]).await;
  assert_eq!(timeout(EXPECT_WITHIN, task).await.unwrap().unwrap(), Ok(Value::Bool(true)));
}

async fn expect_not_found(context: &EndpointContext, id: &SessionId) {
  let error = timeout(
    EXPECT_WITHIN,
    context.call(id, &confirm(), Vec::new(), CallOptions::default()),
  )
  .await
  .unwrap()
  .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
}

#[tokio::test]
async fn a_call_to_an_unknown_session_fails_locally_with_not_found_and_nx() {
  let (_, context, mut clients) = peers(Codec::Cbor).await;
  expect_not_found(&context, &SessionId::parse("s_missing").unwrap()).await;
  for (socket, _) in &mut clients {
    quiet(socket).await;
  }
}

#[tokio::test]
async fn a_call_to_a_session_that_ended_with_close_fails_like_an_unknown_one() {
  let (registry, context, [(mut ended, id), (mut other, _)]) = peers(Codec::Cbor).await;
  send(&mut ended, 0, 0x07, vec![(6.into(), 0.into())], vec![]).await;
  timeout(EXPECT_WITHIN, until(|| registry.get(&id).is_none())).await.unwrap();
  expect_not_found(&context, &id).await;
  quiet(&mut other).await;
}
