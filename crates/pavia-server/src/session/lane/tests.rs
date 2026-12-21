use pavia_proto::registry::CloseCode;
use pavia_proto::session::ValidConfig;

use super::Lane;

#[test]
fn notification_queue_limits_refuse_a_byte_counter_overflow() {
  let mut lane = Lane::new(&ValidConfig::default());
  lane.queued_bytes = usize::MAX - 1;
  assert_eq!(lane.check_capacity(2), Err(CloseCode::LimitExceeded));
}
