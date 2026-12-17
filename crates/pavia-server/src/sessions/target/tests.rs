use crate::sessions::{GroupName, Target};
use pavia_proto::session_id::SessionId;

#[test]
fn except_accumulates_unique_sessions() {
  let a = SessionId::parse("s_a").unwrap();
  let b = SessionId::parse("s_b").unwrap();
  let target = Target::all().except([a.clone()]).except(vec![a.clone(), b.clone()]);
  assert_eq!(target, Target::all().except([b, a]));
  assert_ne!(target, Target::all());
}

#[test]
fn one_session_and_a_set_of_sessions_are_distinct_routes() {
  let a = SessionId::parse("s_a").unwrap();
  assert_ne!(Target::session(a.clone()), Target::sessions([a.clone()]));
  assert_eq!(Target::sessions([a.clone(), a.clone()]), Target::sessions(std::iter::once(a)));
}

#[test]
fn repeated_group_names_select_one_group() {
  let room = GroupName::parse("room").unwrap();
  assert_eq!(Target::groups(vec![room.clone(), room.clone()]), Target::group(room));
}
