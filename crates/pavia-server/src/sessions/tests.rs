use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::FutureExt;
use pavia_proto::data::{Codec, Value};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::Command;
use pavia_proto::session_id::SessionId;
use tokio::sync::mpsc;

use super::{
  CallOptions, GroupName, Handle, QUEUE, Queued, Recipient, Registry, Target, TooManyGroups, UserId, Welcomed, enqueue,
};
use crate::broker::{Envelope, Location, Topic};
use crate::encoded::admit;
use crate::methods::MethodName;
use crate::test_support::Interest::{Subscribe, Unsubscribe};
use crate::test_support::{EXPECT_WITHIN, Recorder, confirm, session_channel};

fn id(text: &str) -> SessionId {
  SessionId::parse(text).unwrap()
}

fn welcomed(id: SessionId, user: Option<&str>, codec: Codec) -> Welcomed {
  Welcomed {
    id,
    codec,
    user: user.map(|text| UserId::parse(text).unwrap()),
  }
}

fn handle() -> (Handle, mpsc::Receiver<Queued>) {
  let (handle, inbox) = session_channel();
  (handle, inbox.commands)
}

const CLOSE: Command = Command::Close {
  code: CloseCode::Normal,
  msg: None,
};

#[tokio::test]
async fn reaches_a_registered_session_until_its_registration_drops() {
  let registry = Registry::new();
  let (handle, mut commands) = handle();
  let registration = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle);
  assert_eq!(registry.len(), 1);
  assert!(!registry.is_empty());
  registry.get(&id("s_a")).unwrap().send(CLOSE).await.unwrap();
  let received = tokio::time::timeout(EXPECT_WITHIN, commands.recv()).await;
  assert_eq!(received, Ok(Some(Queued::Raw(CLOSE))));
  assert!(registry.get(&id("s_b")).is_none());
  drop(registration);
  assert!(registry.is_empty());
  assert!(registry.get(&id("s_a")).is_none());
}

#[test]
fn dropping_the_registry_frees_a_new_session_index() {
  let registry = Registry::new();
  let weak = Arc::downgrade(&registry.local.0);
  drop(registry);
  assert!(weak.upgrade().is_none());
}

#[test]
fn dropping_the_registry_frees_the_index_after_a_session_ends() {
  let registry = Registry::new();
  let weak = Arc::downgrade(&registry.local.0);
  let registration = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle().0);
  drop(registration);
  drop(registry);
  assert!(weak.upgrade().is_none());
}

#[test]
fn shares_the_sessions_between_clones() {
  let registry = Registry::new();
  let view = registry.clone();
  let _first = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle().0);
  let _second = registry.register(welcomed(id("s_b"), None, Codec::Cbor), handle().0);
  assert_eq!(view.len(), 2);
}

#[test]
fn keeps_a_later_registration_under_the_same_id() {
  let registry = Registry::new();
  let earlier = registry.register(welcomed(id("s_a"), Some("ana"), Codec::Cbor), handle().0);
  let (later_handle, _commands) = handle();
  registry.add_to_group(&id("s_a"), &group("g")).unwrap();
  let later = registry.register(welcomed(id("s_a"), Some("bo"), Codec::Cbor), later_handle);
  drop(earlier);
  assert_eq!(registry.len(), 1);
  assert_eq!(registry.group_members("g"), [id("s_a")]);
  assert_eq!(registry.user_sessions("ana"), [id("s_a")]);
  assert!(registry.user_sessions("bo").is_empty());
  check_group_index(&registry);
  drop(later);
  assert_eq!(registry.user_count(), 0);
  assert_eq!(registry.group_count(), 0);
}

#[test]
fn keeps_a_later_registration_of_the_same_handle() {
  let registry = Registry::new();
  let (handle, _commands) = handle();
  let earlier = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle.clone());
  let _later = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle);
  drop(earlier);
  assert_eq!(registry.len(), 1);
}

#[tokio::test]
async fn gives_the_command_back_once_the_session_has_ended() {
  let registry = Registry::new();
  let (handle, commands) = handle();
  let _registration = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle);
  let kept = registry.get(&id("s_a")).unwrap();
  drop(commands);
  assert_eq!(kept.send(CLOSE).await.unwrap_err().0, CLOSE);
}

#[test]
fn queues_thirty_two_commands_per_session() {
  assert_eq!(QUEUE, 32);
}

fn full_queue(grace: Duration) -> (Handle, super::Inbox) {
  let (handle, inbox) = Handle::channel(grace);
  for _ in 0..QUEUE {
    handle.send(CLOSE).now_or_never().unwrap().unwrap();
  }
  (handle, inbox)
}

#[tokio::test(start_paused = true)]
async fn refuses_a_send_kept_waiting_past_the_grace() {
  let grace = Duration::from_secs(2);
  let (handle, mut inbox) = full_queue(grace);
  let started = tokio::time::Instant::now();
  let command = Command::Notify {
    method: "ui/progress".to_owned(),
    data: bytes::Bytes::from_static(&[0x81, 1]),
  };
  let mut send = Box::pin(handle.send(command.clone()));
  let tick = Duration::from_millis(1);
  assert!(tokio::time::timeout(grace - tick, &mut send).await.is_err());
  assert!(inbox.overflowed.notified().now_or_never().is_none());
  let returned = tokio::time::timeout(EXPECT_WITHIN, send).await.unwrap().unwrap_err();
  assert_eq!(started.elapsed(), grace);
  assert_eq!(returned.0, command);
  assert!(inbox.overflowed.notified().now_or_never().is_some());
  for _ in 0..QUEUE {
    assert_eq!(inbox.commands.try_recv().unwrap(), Queued::Raw(CLOSE));
  }
  assert_eq!(inbox.commands.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test(start_paused = true)]
async fn keeps_one_close_request_made_before_the_session_waits() {
  let grace = Duration::from_secs(2);
  let (handle, inbox) = full_queue(grace);
  let sends = futures_util::future::join(handle.send(CLOSE), handle.send(CLOSE));
  let (first, second) = tokio::time::timeout(EXPECT_WITHIN, sends).await.unwrap();
  assert_eq!(first.unwrap_err().0, CLOSE);
  assert_eq!(second.unwrap_err().0, CLOSE);
  assert!(inbox.overflowed.notified().now_or_never().is_some());
  assert!(inbox.overflowed.notified().now_or_never().is_none());
}

#[test]
fn removes_an_entry_even_after_a_panic_poisoned_the_lock() {
  let registry = Registry::new();
  let registration = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle().0);
  let poisoner = registry.clone();
  let _ = std::thread::spawn(move || {
    let _guard = poisoner.lock();
    panic!("poison the registry lock");
  })
  .join();
  drop(registration);
  assert!(registry.is_empty());
}

#[tokio::test]
async fn sends_no_call_given_up_first_and_cancels_one_opened_first() {
  for opened in [false, true] {
    let (handle, mut inbox) = session_channel();
    let method = confirm();
    let mut call = Box::pin(handle.call(&method, Vec::new(), CallOptions::default()));
    assert!((&mut call).now_or_never().is_none(), "the call to wait for its answer");
    let calling = inbox.calls.try_recv().unwrap();
    assert_eq!(opened && calling.claim.open(), opened);
    drop(call);
    if opened {
      assert_eq!(inbox.abandoned.try_recv().ok(), Some(calling.token));
    } else {
      assert!(!calling.claim.open(), "a call given up was opened");
      assert!(inbox.abandoned.try_recv().is_err(), "a call never sent was cancelled");
    }
  }
}

#[tokio::test(start_paused = true)]
async fn reports_nx_for_a_deadline_that_passes_before_the_call_is_taken_up() {
  let (handle, mut inbox) = session_channel();
  let options = CallOptions::default().with_deadline(Duration::from_millis(50));
  let error = handle.call(&confirm(), Vec::new(), options).await.unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
  let calling = inbox.calls.try_recv().unwrap();
  assert!(!calling.claim.open());
  assert!(inbox.abandoned.try_recv().is_err());
}

#[tokio::test]
async fn refuses_queued_calls_as_calls_to_an_ended_session() {
  let (handle, mut inbox) = session_channel();
  let method = confirm();
  let mut call = Box::pin(handle.call(&method, Vec::new(), CallOptions::default()));
  assert!((&mut call).now_or_never().is_none(), "the call to wait in the queue");
  inbox.refuse_queued_calls();
  let error = tokio::time::timeout(EXPECT_WITHIN, call)
    .await
    .expect("the queued call to be refused")
    .unwrap_err();
  assert_eq!(
    (error.code(), error.nx(), error.msg()),
    (StatusCode::NotFound, true, "the session has ended")
  );
}

fn full_call_queue(grace: Duration) -> (Handle, super::Inbox) {
  let (handle, inbox) = Handle::channel(grace);
  let method = confirm();
  for _ in 0..QUEUE {
    assert!(
      handle
        .call(&method, Vec::new(), CallOptions::default())
        .now_or_never()
        .is_none()
    );
  }
  assert_eq!(inbox.calls.len(), QUEUE);
  (handle, inbox)
}

const CALL_GRACE: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(1);

#[tokio::test(start_paused = true)]
async fn proxy_respects_queue_pressure_and_unsent_refusals() {
  use crate::auth::Principal;
  use crate::methods::{EndpointContext, HandlerContext};
  use crate::service::Services;
  use crate::websocket::Config;
  use pavia_proto::data::DataLimits;
  use pavia_proto::session::ValidConfig;

  #[crate::service::client(crate = "crate")]
  trait Peer {
    fn confirm() -> Result<bool, u64>;
    #[pavia(notify)]
    fn notice();
  }

  let mut services = Services::new();
  services.add(PeerClient).unwrap();
  let config = Config::new("/rt", &ValidConfig::default());
  let endpoint = EndpointContext::new(Registry::new(), &services, &config);
  for codec in [Codec::Cbor, Codec::Json] {
    let context = |handle| {
      HandlerContext::new(
        handle,
        codec,
        DataLimits::default(),
        endpoint.clone(),
        None,
        Arc::new(Principal::anonymous()),
      )
    };
    let (handle, mut inbox) = full_queue(CALL_GRACE);
    let ctx = context(handle);
    let proxy = PeerClient::to(ctx.calling_session());
    assert!(!proxy.notice().await.unwrap());
    assert_eq!(inbox.commands.len(), QUEUE);
    assert!(inbox.overflowed.notified().now_or_never().is_some());

    let options = CallOptions::default();
    let mut pending = Box::pin(proxy.confirm(options));
    assert!((&mut pending).now_or_never().is_none());
    inbox.refuse_queued_calls();
    let error = pending.await.unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));

    let (handle, inbox) = full_call_queue(CALL_GRACE);
    let ctx = context(handle);
    let error = PeerClient::to(ctx.calling_session())
      .confirm(options.with_deadline(TICK))
      .await
      .unwrap_err();
    assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
    assert_eq!(inbox.calls.len(), QUEUE);

    let (handle, mut inbox) = session_channel();
    let ctx = context(handle);
    let proxy = PeerClient::to(ctx.calling_session());
    let mut pending = Box::pin(proxy.confirm(options));
    assert!((&mut pending).now_or_never().is_none());
    let calling = inbox.calls.try_recv().unwrap();
    calling
      .reply
      .send(Err(super::CallError::new(
        StatusCode::Unavailable,
        "session detached",
        true,
        None,
      )))
      .unwrap();
    let error = pending.await.unwrap_err();
    assert_eq!(
      (error.code(), error.nx(), error.detail()),
      (StatusCode::Unavailable, true, None)
    );
  }
}

#[tokio::test(start_paused = true)]
async fn queues_a_call_when_the_command_queue_is_full() {
  let (handle, inbox) = full_queue(CALL_GRACE);
  let method = confirm();
  let mut call = Box::pin(handle.call(&method, Vec::new(), CallOptions::default()));
  assert!((&mut call).now_or_never().is_none(), "the call to wait for its answer");
  assert_eq!(inbox.commands.len(), QUEUE);
  assert_eq!(inbox.calls.len(), 1);
  assert!(inbox.overflowed.notified().now_or_never().is_none());
}

#[tokio::test(start_paused = true)]
async fn fails_a_call_kept_waiting_past_the_grace() {
  let grace = super::DEFAULT_CALL_DEADLINE + CALL_GRACE;
  for options in [
    CallOptions::default().without_deadline(),
    CallOptions::default().with_deadline(grace * 2),
  ] {
    let (handle, inbox) = full_call_queue(grace);
    let method = confirm();
    let started = tokio::time::Instant::now();
    let mut call = Box::pin(handle.call(&method, Vec::new(), options));
    assert!(tokio::time::timeout(grace - TICK, &mut call).await.is_err());
    assert!(inbox.overflowed.notified().now_or_never().is_none());
    let error = tokio::time::timeout(EXPECT_WITHIN, call)
      .await
      .expect("the grace to end the wait")
      .unwrap_err();
    assert_eq!(started.elapsed(), grace);
    assert_eq!((error.code(), error.nx()), (StatusCode::NotFound, true));
    assert!(inbox.overflowed.notified().now_or_never().is_some());
    assert_eq!(inbox.calls.len(), QUEUE);
  }
}

#[tokio::test(start_paused = true)]
async fn sends_a_call_that_gets_room_within_the_grace() {
  let (handle, mut inbox) = full_call_queue(CALL_GRACE);
  let method = confirm();
  let mut call = Box::pin(handle.call(&method, Vec::new(), CallOptions::default()));
  assert!(tokio::time::timeout(CALL_GRACE - TICK, &mut call).await.is_err());
  inbox.calls.try_recv().unwrap();
  assert!((&mut call).now_or_never().is_none());
  assert_eq!(inbox.calls.len(), QUEUE);
  for _ in 1..QUEUE {
    inbox.calls.try_recv().unwrap();
  }
  let calling = inbox.calls.try_recv().unwrap();
  assert!(calling.claim.open());
  assert!(tokio::time::timeout(CALL_GRACE + TICK, &mut call).await.is_err());
  assert!(inbox.overflowed.notified().now_or_never().is_none());
  calling.reply.send(Ok(Value::Bool(true))).unwrap();
  assert_eq!(call.now_or_never().unwrap().unwrap(), Value::Bool(true));
}

async fn check_queue_deadline(deadline: Duration) {
  let (handle, inbox) = full_call_queue(CALL_GRACE);
  let options = CallOptions::default().with_deadline(deadline);
  let started = tokio::time::Instant::now();
  let error = tokio::time::timeout(EXPECT_WITHIN, handle.call(&confirm(), Vec::new(), options))
    .await
    .unwrap()
    .unwrap_err();
  assert_eq!(started.elapsed(), deadline);
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
  assert!(inbox.overflowed.notified().now_or_never().is_none());
  assert_eq!(inbox.calls.len(), QUEUE);
}

#[tokio::test(start_paused = true)]
async fn keeps_the_shorter_caller_deadline_for_queue_space() {
  check_queue_deadline(CALL_GRACE / 2).await;
}

#[tokio::test(start_paused = true)]
async fn keeps_the_caller_deadline_equal_to_the_grace() {
  check_queue_deadline(CALL_GRACE).await;
}

#[tokio::test]
async fn counts_the_wait_for_queue_space_against_the_deadline() {
  let (handle, _inbox) = full_call_queue(CALL_GRACE);
  let method = confirm();
  let options = CallOptions::default().with_deadline(Duration::from_millis(50));
  let error = tokio::time::timeout(EXPECT_WITHIN, handle.call(&method, Vec::new(), options))
    .await
    .expect("the deadline to end the wait for queue space")
    .unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::DeadlineExceeded, true));
}

#[tokio::test]
async fn refuses_a_deadline_too_far_away_to_count_down_to() {
  let (handle, mut inbox) = session_channel();
  let options = CallOptions::default().with_deadline(Duration::MAX);
  let error = handle.call(&confirm(), Vec::new(), options).await.unwrap_err();
  assert_eq!((error.code(), error.nx()), (StatusCode::InvalidArgument, true));
  assert!(inbox.calls.try_recv().is_err());
}

fn group(name: &str) -> GroupName {
  GroupName::parse(name).unwrap()
}

fn check_group_index(registry: &Registry) {
  let inner = registry.lock();
  let mut expected = std::collections::HashMap::<_, std::collections::HashSet<_>>::new();
  for (id, entry) in &inner.sessions {
    for name in &entry.groups {
      expected.entry(name).or_default().insert(id.clone());
    }
  }
  assert_eq!(expected.len(), inner.groups.len());
  for (name, sessions) in expected {
    assert_eq!(inner.groups.get(name), Some(&sessions));
  }
}

#[test]
fn adding_twice_and_removing_once_drops_the_group() {
  let registry = Registry::new();
  let session = id("s_a");
  let _registration = registry.register(welcomed(session.clone(), None, Codec::Cbor), handle().0);
  let lobby = group("lobby");
  assert_eq!(registry.add_to_group(&session, &lobby), Ok(true));
  assert_eq!(registry.add_to_group(&session, &lobby), Ok(true));
  assert_eq!(registry.group_members("lobby"), std::slice::from_ref(&session));
  assert!(registry.remove_from_group(&session, "lobby"));
  assert!(!registry.remove_from_group(&session, "lobby"));
  assert!(registry.group_members("lobby").is_empty());
  assert_eq!(registry.group_count(), 0);
  check_group_index(&registry);
}

#[test]
fn ending_a_session_removes_only_its_memberships() {
  let registry = Registry::new();
  let first = id("s_a");
  let second = id("s_b");
  let registration = registry.register(welcomed(first.clone(), None, Codec::Cbor), handle().0);
  let _other = registry.register(welcomed(second.clone(), None, Codec::Cbor), handle().0);
  for name in ["lobby", "Lobby", "shared"] {
    assert_eq!(registry.add_to_group(&first, &group(name)), Ok(true));
    assert_eq!(registry.group_members(name), std::slice::from_ref(&first));
  }
  assert_eq!(registry.group_count(), 3);
  assert_eq!(registry.add_to_group(&second, &group("shared")), Ok(true));
  drop(registration);
  assert!(registry.get(&first).is_none());
  assert!(registry.group_members("Lobby").is_empty());
  assert!(registry.group_members("lobby").is_empty());
  assert_eq!(registry.group_members("shared"), [second]);
  assert_eq!(registry.group_count(), 1);
  assert_eq!(registry.add_to_group(&first, &group("new")), Ok(false));
  check_group_index(&registry);
}

#[test]
fn the_default_cap_accepts_256_distinct_groups() {
  let registry = Registry::new();
  let session = id("s_a");
  let _registration = registry.register(welcomed(session.clone(), None, Codec::Cbor), handle().0);
  for number in 0..256 {
    assert_eq!(registry.add_to_group(&session, &group(&number.to_string())), Ok(true));
  }
  assert_eq!(
    registry.add_to_group(&session, &group("more")),
    Err(TooManyGroups { limit: 256 })
  );
  assert_eq!(registry.group_count(), 256);
  check_group_index(&registry);
}

#[test]
fn refuses_new_memberships_at_the_cap_without_changing_either_index() {
  for limit in [0, 2] {
    let registry = Registry::with_max_groups(limit);
    let session = id("s_a");
    assert_eq!(registry.add_to_group(&session, &group("g")), Ok(false));
    assert!(!registry.remove_from_group(&session, "g"));
    assert_eq!(registry.group_count(), 0);
    let _registration = registry.register(welcomed(session.clone(), None, Codec::Cbor), handle().0);
    for number in 0..limit {
      assert_eq!(registry.add_to_group(&session, &group(&number.to_string())), Ok(true));
    }
    assert_eq!(registry.add_to_group(&session, &group("more")), Err(TooManyGroups { limit }));
    if limit > 0 {
      assert_eq!(registry.add_to_group(&session, &group("0")), Ok(true));
    }
    assert!(registry.group_members("more").is_empty());
    assert_eq!(registry.group_count(), limit);
    check_group_index(&registry);
  }
}

#[test]
fn answers_whether_a_live_session_is_in_a_group() {
  let registry = Registry::new();
  let first = id("s_a");
  let second = id("s_b");
  let registration = registry.register(welcomed(first.clone(), None, Codec::Cbor), handle().0);
  let _second = registry.register(welcomed(second.clone(), None, Codec::Cbor), handle().0);
  let room = group("room:1");
  assert_eq!(registry.add_to_group(&first, &room), Ok(true));
  assert!(!registry.is_in_group(&id("s_unknown"), &room));
  assert!(registry.is_in_group(&first, &room));
  assert!(!registry.is_in_group(&first, &group("room:2")));
  assert!(!registry.is_in_group(&first, &group("Room:1")));
  assert!(!registry.is_in_group(&second, &room));
  assert!(registry.remove_from_group(&first, room.as_str()));
  assert!(!registry.is_in_group(&first, &room));
  assert_eq!(registry.add_to_group(&first, &room), Ok(true));
  drop(registration);
  assert!(!registry.is_in_group(&first, &room));
}

#[test]
fn group_changes_are_visible_to_the_next_reader() {
  let registry = Registry::new();
  let session = id("s_a");
  let _registration = registry.register(welcomed(session.clone(), None, Codec::Cbor), handle().0);
  let read = || std::thread::scope(|scope| scope.spawn(|| registry.group_members("g")).join().unwrap());
  assert_eq!(registry.add_to_group(&session, &group("g")), Ok(true));
  assert_eq!(read(), std::slice::from_ref(&session));
  assert!(registry.remove_from_group(&session, "g"));
  assert!(read().is_empty());
}

#[test]
fn concurrent_joins_and_session_ends_leave_no_memberships() {
  let registry = Registry::new();
  let sessions: Vec<_> = (0..1000).map(|n| id(&format!("s_{n}"))).collect();
  let registrations: Vec<_> = sessions
    .iter()
    .map(|id| registry.register(welcomed(id.clone(), Some("ana"), Codec::Cbor), handle().0))
    .collect();
  assert_eq!(registry.user_sessions("ana").len(), sessions.len());
  let start = std::sync::Barrier::new(2);
  std::thread::scope(|scope| {
    scope.spawn(|| {
      start.wait();
      for registration in registrations {
        drop(registration);
      }
    });
    start.wait();
    let shared = group("g");
    for session in &sessions {
      registry.add_to_group(session, &shared).unwrap();
    }
  });
  assert!(registry.is_empty());
  assert_eq!(registry.group_count(), 0);
  check_group_index(&registry);
  assert_eq!(registry.user_count(), 0);
}

#[test]
fn indexes_each_session_under_its_user_and_removes_the_last_key() {
  let registry = Registry::new();
  let register = |name, user| registry.register(welcomed(id(name), user, Codec::Cbor), handle().0);
  let first = register("a", Some("ana"));
  let second = register("b", Some("ana"));
  let _bo = register("c", Some("bo"));
  let _anonymous = register("d", None);
  let expected = std::collections::HashSet::from([id("a"), id("b")]);
  assert_eq!(
    registry
      .user_sessions("ana")
      .into_iter()
      .collect::<std::collections::HashSet<_>>(),
    expected
  );
  assert_eq!(registry.user_sessions("bo"), [id("c")]);
  assert_eq!(registry.user_count(), 2);
  assert!(registry.user_sessions("").is_empty());
  drop(first);
  assert_eq!(registry.user_sessions("ana"), [id("b")]);
  drop(second);
  assert!(registry.user_sessions("ana").is_empty());
  assert_eq!(registry.user_count(), 1);
}

#[test]
fn indexes_case_distinct_users_separately() {
  let registry = Registry::new();
  let _lower = registry.register(welcomed(id("a"), Some("ana"), Codec::Cbor), handle().0);
  let _upper = registry.register(welcomed(id("b"), Some("Ana"), Codec::Cbor), handle().0);
  assert_eq!(registry.user_sessions("ana"), [id("a")]);
  assert_eq!(registry.user_sessions("Ana"), [id("b")]);
  assert_eq!(registry.user_count(), 2);
}

#[test]
fn interest_first_join_subscribes_and_last_leave_unsubscribes_a_group() {
  let (registry, recorder) = Recorder::registry();
  let (a, b) = (id("s_a"), id("s_b"));
  let _first = registry.register(welcomed(a.clone(), None, Codec::Cbor), handle().0);
  let _second = registry.register(welcomed(b.clone(), None, Codec::Cbor), handle().0);
  recorder.interest();
  let g = group("g");
  assert_eq!(registry.add_to_group(&a, &g), Ok(true));
  assert_eq!(recorder.interest(), [Subscribe(Topic::Group(g.clone()))]);
  assert_eq!(registry.add_to_group(&a, &g), Ok(true));
  assert_eq!(registry.add_to_group(&b, &g), Ok(true));
  assert!(registry.remove_from_group(&a, "g"));
  assert!(!registry.remove_from_group(&a, "g"));
  assert!(recorder.interest().is_empty());
  assert!(registry.remove_from_group(&b, "g"));
  assert_eq!(recorder.interest(), [Unsubscribe(Topic::Group(g))]);
}

#[test]
fn interest_a_users_first_and_last_session_change_its_user_topic() {
  let (registry, recorder) = Recorder::registry();
  let user = Topic::User(UserId::parse("ana").unwrap());
  let a = registry.register(welcomed(id("s_a"), Some("ana"), Codec::Cbor), handle().0);
  assert_eq!(
    recorder.interest(),
    [
      Subscribe(Topic::Session(id("s_a"))),
      Subscribe(user.clone()),
      Subscribe(Topic::All)
    ]
  );
  let b = registry.register(welcomed(id("s_b"), Some("ana"), Codec::Cbor), handle().0);
  assert_eq!(recorder.interest(), [Subscribe(Topic::Session(id("s_b")))]);
  drop(a);
  assert_eq!(recorder.interest(), [Unsubscribe(Topic::Session(id("s_a")))]);
  drop(b);
  assert_eq!(
    recorder.interest(),
    [
      Unsubscribe(Topic::Session(id("s_b"))),
      Unsubscribe(user),
      Unsubscribe(Topic::All)
    ]
  );
}

#[test]
fn interest_each_session_and_the_first_and_last_session_change_session_and_all_topics() {
  let (registry, recorder) = Recorder::registry();
  let a = Topic::Session(id("s_a"));
  let b = Topic::Session(id("s_b"));
  let first = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle().0);
  assert_eq!(recorder.interest(), [Subscribe(a.clone()), Subscribe(Topic::All)]);
  let second = registry.register(welcomed(id("s_b"), None, Codec::Cbor), handle().0);
  assert_eq!(recorder.interest(), [Subscribe(b.clone())]);
  let replacement = registry.register(welcomed(id("s_a"), None, Codec::Cbor), handle().0);
  drop(first);
  assert!(recorder.interest().is_empty());
  drop(second);
  assert_eq!(recorder.interest(), [Unsubscribe(b)]);
  drop(replacement);
  assert_eq!(recorder.interest(), [Unsubscribe(a), Unsubscribe(Topic::All)]);
}

#[test]
fn interest_ending_a_session_unsubscribes_the_topics_it_held_alone() {
  let (registry, recorder) = Recorder::registry();
  let a = registry.register(welcomed(id("s_a"), Some("ana"), Codec::Cbor), handle().0);
  let _b = registry.register(welcomed(id("s_b"), None, Codec::Cbor), handle().0);
  for session in [id("s_a"), id("s_b")] {
    assert_eq!(registry.add_to_group(&session, &group("shared")), Ok(true));
  }
  assert_eq!(registry.add_to_group(&id("s_a"), &group("private")), Ok(true));
  recorder.interest();
  drop(a);
  assert_eq!(
    recorder.interest(),
    [
      Unsubscribe(Topic::Session(id("s_a"))),
      Unsubscribe(Topic::User(UserId::parse("ana").unwrap())),
      Unsubscribe(Topic::Group(group("private"))),
    ]
  );
}

#[tokio::test]
async fn interest_lookalike_names_give_distinct_topics() {
  let (registry, recorder) = Recorder::registry();
  let mut clients = Vec::new();
  for (session, user, name) in [("a", "*", "x.y"), ("b", "x.y", "x"), ("c", "a", "a")] {
    let (handle, commands) = handle();
    let registration = registry.register(welcomed(id(session), Some(user), Codec::Cbor), handle);
    assert_eq!(registry.add_to_group(&id(session), &group(name)), Ok(true));
    clients.push((registration, commands));
  }
  let changes = recorder.interest();
  assert_eq!(changes.len(), 10, "{changes:?}");
  let mut topics = std::collections::HashSet::new();
  for change in changes {
    let Subscribe(topic) = change else {
      panic!("unexpected change {change:?}");
    };
    assert!(topics.insert(topic));
  }
  for user in ["*", "x.y", "a"] {
    assert!(topics.contains(&Topic::User(UserId::parse(user).unwrap())));
  }
  for name in ["x.y", "x", "a"] {
    assert!(topics.contains(&Topic::Group(group(name))));
  }
  registry
    .broker()
    .publish(notification(&registry, Target::group(group("x.y"))))
    .await
    .unwrap();
  assert!(matches!(clients[0].1.try_recv(), Ok(Queued::CheckedNotify { .. })));
  assert!(clients[1].1.is_empty());
  assert!(clients[2].1.is_empty());
}

#[tokio::test]
async fn the_default_broker_locates_every_registered_session_on_this_node() {
  let registry = Registry::new();
  let broker = registry.broker();
  assert_eq!(broker.locate(&id("s_unknown")).await.unwrap(), None);
  for (session, codec) in [(id("s_a"), Codec::Cbor), (id("s_b"), Codec::Json)] {
    let registration = registry.register(welcomed(session.clone(), None, codec), handle().0);
    assert_eq!(
      broker.locate(&session).await.unwrap(),
      Some(Location {
        node: broker.node(),
        codec
      })
    );
    drop(registration);
    assert_eq!(broker.locate(&session).await.unwrap(), None);
  }
}

fn notification(registry: &Registry, target: Target) -> Envelope {
  Envelope {
    origin: registry.broker().node(),
    id: registry.next_message(),
    target,
    method: MethodName::parse("ui/progress").unwrap(),
    data: admit(&Value::Array(vec![Value::Null]), &[Codec::Cbor], 0).unwrap(),
  }
}

#[tokio::test]
async fn local_delivery_skips_a_recipient_whose_codec_the_envelope_lacks() {
  let registry = Registry::new();
  let (cbor, mut received) = handle();
  let (json, skipped) = handle();
  let _cbor = registry.register(welcomed(id("s_a"), None, Codec::Cbor), cbor);
  let _json = registry.register(welcomed(id("s_b"), None, Codec::Json), json);
  registry.local.deliver(&notification(&registry, Target::all())).await;
  assert!(skipped.is_empty());
  assert_eq!(
    received.try_recv().unwrap(),
    Queued::CheckedNotify {
      method: "ui/progress".to_owned(),
      data: Bytes::from_static(&[0x81, 0xf6]),
    }
  );
}

fn check_enqueue(full_first: bool) {
  let envelope = notification(&Registry::new(), Target::all());
  let (full, _full_inbox) = handle();
  let (left, mut left_inbox) = handle();
  let (right, mut right_inbox) = handle();
  let full_capacity = full.commands.try_reserve_many(QUEUE).unwrap();
  let left_capacity = left.commands.try_reserve_many(QUEUE).unwrap();
  let handles = if full_first {
    [&full, &left, &right]
  } else {
    [&left, &right, &full]
  };
  let recipients = handles
    .into_iter()
    .map(|handle| Recipient {
      handle: handle.clone(),
      codec: Codec::Cbor,
    })
    .collect();
  let mut send = std::pin::pin!(enqueue(recipients, &envelope));
  let expected = Queued::CheckedNotify {
    method: envelope.method.as_str().to_owned(),
    data: Bytes::from_static(&[0x81, 0xf6]),
  };
  assert!(send.as_mut().now_or_never().is_none());
  assert_eq!(right_inbox.try_recv().unwrap(), expected);
  drop(left_capacity);
  assert!(send.as_mut().now_or_never().is_none());
  assert_eq!(left_inbox.try_recv().unwrap(), expected);
  drop(full_capacity);
  assert!(send.now_or_never().is_some());
}

#[tokio::test]
async fn enqueue_polls_healthy_recipients_with_the_full_queue_first() {
  check_enqueue(true);
}

#[tokio::test]
async fn enqueue_polls_healthy_recipients_with_the_full_queue_last() {
  check_enqueue(false);
}

fn assert_recipients(registry: &Registry, target: Target, expected: &[(&Handle, Codec)]) {
  let recipients = registry.lock().resolve(&target);
  assert_eq!(recipients.len(), expected.len(), "{target:?}");
  for (handle, codec) in expected {
    assert_eq!(
      recipients
        .iter()
        .filter(|recipient| { recipient.handle.commands.same_channel(&handle.commands) && recipient.codec == *codec })
        .count(),
      1,
      "{target:?}"
    );
  }
}

#[test]
fn resolve_tracks_the_original_codec_across_a_replacement() {
  let registry = Registry::new();
  let id = id("s_a");
  let (original, _) = handle();
  let (replacement, _) = handle();
  let first = registry.register(welcomed(id.clone(), None, Codec::Json), original.clone());
  assert_recipients(&registry, Target::session(id.clone()), &[(&original, Codec::Json)]);
  let _later = registry.register(welcomed(id.clone(), None, Codec::Cbor), replacement.clone());
  drop(first);
  assert_recipients(&registry, Target::session(id), &[(&replacement, Codec::Json)]);
}

#[test]
fn resolve_unions_live_members_before_applying_exclusions() {
  let registry = Registry::new();
  let (a, b, c) = (id("s_a"), id("s_b"), id("s_c"));
  let (ha, hb, hc) = (handle().0, handle().0, handle().0);
  let ra = registry.register(welcomed(a.clone(), None, Codec::Cbor), ha.clone());
  let _rb = registry.register(welcomed(b.clone(), None, Codec::Json), hb.clone());
  let _rc = registry.register(welcomed(c.clone(), None, Codec::Cbor), hc.clone());
  let (x, y) = (group("x"), group("y"));
  for (session, name) in [(&a, &x), (&a, &y), (&b, &x), (&c, &y)] {
    assert_eq!(registry.add_to_group(session, name), Ok(true));
  }
  let all = [(&ha, Codec::Cbor), (&hb, Codec::Json), (&hc, Codec::Cbor)];
  let groups = Target::groups([x.clone(), y]);
  assert_recipients(&registry, Target::all(), &all);
  assert_recipients(
    &registry,
    Target::sessions([a.clone(), id("s_missing"), a.clone()]),
    &all[..1],
  );
  assert_recipients(&registry, groups.clone(), &all);
  assert_recipients(&registry, groups.clone().except([a.clone()]), &all[1..]);
  assert_recipients(&registry, Target::group(group("nobody")), &[]);
  assert_recipients(&registry, Target::session(id("s_missing")), &[]);
  drop(ra);
  assert_recipients(&registry, Target::all(), &all[1..]);
  assert_recipients(&registry, Target::session(a), &[]);
  assert_recipients(&registry, Target::group(x), &all[1..2]);
  assert_recipients(&registry, groups, &all[1..]);
}

#[test]
fn target_users_resolve_each_known_session_and_skip_anonymous_or_missing_users() {
  let registry = Registry::new();
  let (a, b, c, anonymous) = (handle().0, handle().0, handle().0, handle().0);
  let _a = registry.register(welcomed(id("s_a"), Some("ana"), Codec::Cbor), a.clone());
  let _b = registry.register(welcomed(id("s_b"), Some("ana"), Codec::Json), b.clone());
  let _c = registry.register(welcomed(id("s_c"), Some("bo"), Codec::Cbor), c.clone());
  let _anonymous = registry.register(welcomed(id("s_anon"), None, Codec::Cbor), anonymous);
  let user = |name| UserId::parse(name).unwrap();
  let expected = [(&a, Codec::Cbor), (&b, Codec::Json), (&c, Codec::Cbor)];
  assert_recipients(&registry, Target::user(user("ghost")), &[]);
  assert_recipients(&registry, Target::user(user("ana")), &expected[..2]);
  assert_recipients(&registry, Target::users([user("bo"), user("ana"), user("bo")]), &expected);
  assert_recipients(&registry, Target::user(user("ana")).except([id("s_a")]), &expected[1..2]);
}
