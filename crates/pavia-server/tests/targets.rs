//! Notification delivery to exact live recipient sets (§13.1).

#[allow(dead_code, reason = "this binary uses only the script runner's wire codec")]
mod runner;
mod support;
#[path = "support/test_user.rs"]
mod test_user;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use pavia_proto::data::Value;
use pavia_proto::session::Config as SessionConfig;
use pavia_proto::session_id::SessionId;
use pavia_server::auth::AllowAll;
use pavia_server::methods::{Handler, HandlerContext, MethodEntry, MethodName, MethodRegistry};
use pavia_server::sessions::{GroupName, Registry, Target, UserId};
use pavia_server::websocket::{Config, Endpoint, Transport};
use test_user::TestUser;
use tokio::sync::watch;
use tokio::time::timeout;

use support::{EXPECT_WITHIN, Socket, receive, send, until, welcomed};

/// Sends one CALL, then checks every client's full response, including duplicate or unexpected frames.
async fn check_target(
  peers: &mut [(Socket, SessionId)],
  route: &watch::Sender<Target>,
  stream: &mut u64,
  target: Target,
  expected: &[usize],
) {
  route.send_replace(target);
  *stream += 2;
  send(
    &mut peers[0].0,
    *stream,
    0x10,
    vec![(2.into(), "room/send".into()), (5.into(), 0.into())],
    vec![0x80],
  )
  .await;
  for (index, (socket, _)) in peers.iter_mut().enumerate() {
    let count = usize::from(index == 0) + usize::from(expected.contains(&index));
    let mut received = Vec::new();
    while received.len() < count {
      received.extend(
        timeout(EXPECT_WITHIN, receive(socket))
          .await
          .expect("recipient did not receive its frame"),
      );
    }
    received.sort_by_key(|frame| frame.stream);
    assert_eq!(received.len(), count, "client {index}");
    if index == 0 {
      let result = received.pop().unwrap();
      assert_eq!((result.stream, result.frame_type, result.data), (*stream, 0x13, vec![0xf6]));
    }
    if expected.contains(&index) {
      let notify = received.pop().unwrap();
      assert_eq!((notify.stream, notify.frame_type, notify.data), (0, 0x20, vec![0x81, 0x07]));
      let header = notify.header.unwrap();
      assert!(header.as_map().unwrap().contains(&(2.into(), "ui/value".into())));
    }
    assert!(
      timeout(Duration::from_millis(15), socket.next()).await.is_err(),
      "unexpected frame for client {index}"
    );
  }
}

/// Creates one endpoint and welcomes each of its clients with the chosen test identity.
async fn target_peers(users: &[Option<&str>]) -> (Registry, watch::Sender<Target>, Vec<(Socket, SessionId)>) {
  let registry = Registry::new();
  let (route, selected) = watch::channel(Target::all());
  let method = MethodName::parse("ui/value").unwrap();
  let handler = Handler::with_context(0, move |context: HandlerContext, _| {
    let target = selected.borrow().clone();
    let method = method.clone();
    async move {
      context
        .notify_target(&target, &method, vec![Value::Unsigned(7)])
        .await
        .unwrap();
      Ok(Value::Null)
    }
  });
  let mut methods = MethodRegistry::new();
  methods
    .register_server_method("room/send", MethodEntry::call(handler))
    .unwrap();
  methods
    .register_client_method("ui/value", MethodEntry::notify(()).param::<u64>("value"))
    .unwrap();
  let methods = Arc::new(methods);
  let sessions = registry.clone();
  let endpoint = Endpoint::new(
    Config::new("/rt", &SessionConfig::default().validate().unwrap()),
    move |transport: Transport| {
      let sessions = sessions.clone();
      let methods = Arc::clone(&methods);
      async move {
        pavia_server::session::run(transport, &sessions, &methods, &TestUser::Bearer, &Arc::new(AllowAll)).await;
      }
    },
  );
  let mut peers = Vec::new();
  for &bearer in users {
    peers.push(welcomed(&endpoint, &registry, 1, bearer).await);
  }
  (registry, route, peers)
}

#[tokio::test]
async fn delivers_each_target_once_and_treats_missing_or_ended_sessions_as_empty() {
  let (registry, route, mut peers) = target_peers(&[None; 5]).await;
  let ids = peers.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
  let (x, y) = (GroupName::parse("x").unwrap(), GroupName::parse("y").unwrap());
  for (group, indices) in [(&x, [0, 1, 2]), (&y, [1, 2, 3])] {
    for index in indices {
      assert_eq!(registry.add_to_group(&ids[index], group), Ok(true));
    }
  }
  let mut stream = 0;
  for (target, expected) in [
    (Target::all(), vec![0, 1, 2, 3, 4]),
    (Target::session(ids[3].clone()), vec![3]),
    (Target::sessions([ids[0].clone(), ids[4].clone(), ids[4].clone()]), vec![0, 4]),
    (Target::group(x.clone()), vec![0, 1, 2]),
    (Target::groups([x, y]), vec![0, 1, 2, 3]),
  ] {
    check_target(&mut peers, &route, &mut stream, target.clone(), &expected).await;
    let excluded = expected[0];
    check_target(
      &mut peers,
      &route,
      &mut stream,
      target.except([ids[excluded].clone()]),
      &expected[1..],
    )
    .await;
  }
  for target in [
    Target::session(SessionId::parse("s_missing").unwrap()),
    Target::group(GroupName::parse("nobody").unwrap()),
  ] {
    check_target(&mut peers, &route, &mut stream, target, &[]).await;
  }
  let (mut ended, id) = peers.pop().unwrap();
  send(&mut ended, 0, 0x07, vec![(6.into(), 0.into())], vec![]).await;
  timeout(EXPECT_WITHIN, until(|| registry.get(&id).is_none())).await.unwrap();
  check_target(&mut peers, &route, &mut stream, Target::session(id), &[]).await;
}

#[tokio::test]
async fn target_users_select_authenticated_sessions_by_identity() {
  let (_registry, route, mut peers) = target_peers(&[Some("ana"), Some("ana"), Some("bo"), None]).await;
  let user = |name| UserId::parse(name).unwrap();
  let mut stream = 0;
  check_target(&mut peers, &route, &mut stream, Target::user(user("ana")), &[0, 1]).await;
  check_target(
    &mut peers,
    &route,
    &mut stream,
    Target::users([user("ana"), user("bo"), user("ana")]),
    &[0, 1, 2],
  )
  .await;
  let excluded = peers[0].1.clone();
  check_target(
    &mut peers,
    &route,
    &mut stream,
    Target::user(user("ana")).except([excluded]),
    &[1],
  )
  .await;
  check_target(&mut peers, &route, &mut stream, Target::user(user("ghost")), &[]).await;
}
