use proptest::prelude::*;

use super::{ReceiveWindow, SendWindow, initial_credit};
use crate::error::ProtocolError;
use crate::frame::Limits;
use crate::wire::varint;

const KIB: u64 = 1024;

#[test]
fn starts_each_stream_at_the_window_or_the_largest_framable_data_section() {
  let rows = [
    (64 * KIB, 64 * KIB, 65_536, "window and max_frame at the floor"),
    (64 * KIB, 128 * KIB, 131_071, "max_frame above the window"),
    (128 * KIB - 1, 128 * KIB, 131_071, "window one byte below max_frame"),
    (256 * KIB, 1024 * KIB, 1_048_575, "the defaults"),
    (1024 * KIB, 64 * KIB, 1_048_576, "window above max_frame"),
    (Limits::MAX_WINDOW, Limits::MAX_FRAME, Limits::MAX_WINDOW, "the ceilings"),
  ];
  for (window, max_frame, expected, case) in rows {
    assert_eq!(initial_credit(window, max_frame), expected, "{case}");
  }
}

#[test]
fn stalls_after_four_sixteen_kib_items_on_a_sixty_four_kib_window() {
  let mut window = SendWindow::new(64 * KIB);
  for item in 0..4 {
    assert!(window.admits(16 * KIB), "item {item}");
    window.spend(16 * KIB);
  }
  assert_eq!(window.remaining(), 0);
  assert!(!window.admits(16 * KIB));
  assert!(window.admits(0));
}

#[test]
fn unblocks_exactly_when_a_grant_covers_the_blocked_item() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(64 * KIB);
  window.block(16 * KIB);
  assert!(matches!(window.grant(16 * KIB - 1), Ok(false)));
  assert!(matches!(window.grant(1), Ok(true)));
  assert_eq!(window.remaining(), 16 * KIB);
  assert!(matches!(window.grant(1), Ok(false)), "the crossing is reported once");
}

#[test]
fn reports_only_the_newest_blocked_item() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(63 * KIB);
  window.block(16 * KIB);
  window.block(2 * KIB);
  assert!(matches!(window.grant(KIB), Ok(true)));
  assert!(matches!(window.grant(14 * KIB), Ok(false)));
  assert_eq!(window.remaining(), 16 * KIB);
  let mut window = SendWindow::new(64 * KIB);
  window.spend(63 * KIB);
  window.block(2 * KIB);
  window.block(16 * KIB);
  assert!(matches!(window.grant(KIB), Ok(false)));
  assert!(matches!(window.grant(14 * KIB), Ok(true)));
  assert_eq!(window.remaining(), 16 * KIB);
}

#[test]
fn forgets_the_blocked_item_once_a_smaller_item_is_spent() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(60 * KIB);
  window.block(16 * KIB);
  assert!(window.admits(KIB));
  window.spend(KIB);
  assert!(matches!(window.grant(16 * KIB), Ok(false)));
  assert_eq!(window.remaining(), 19 * KIB);
}

#[test]
fn forgets_the_blocked_item_once_an_empty_item_is_spent() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(64 * KIB);
  window.block(16 * KIB);
  window.spend(0);
  assert!(matches!(window.grant(16 * KIB), Ok(false)));
}

#[test]
fn forgets_the_blocked_item_once_cleared() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(64 * KIB);
  window.block(16 * KIB);
  window.clear_blocked();
  assert!(matches!(window.grant(16 * KIB), Ok(false)));
  assert_eq!(window.remaining(), 16 * KIB);
}

#[test]
fn reports_no_crossing_when_nothing_is_blocked() {
  let mut window = SendWindow::new(64 * KIB);
  assert!(matches!(window.grant(1), Ok(false)));
  assert_eq!(window.remaining(), 64 * KIB + 1);
}

#[test]
fn reports_the_crossing_once_over_a_flood_of_one_byte_grants() {
  let mut window = SendWindow::new(64 * KIB);
  window.spend(64 * KIB);
  window.block(16 * KIB);
  let crossings = (0..100_000).filter(|_| matches!(window.grant(1), Ok(true))).count();
  assert_eq!(crossings, 1);
}

#[test]
fn refuses_a_grant_that_takes_the_window_past_its_ceiling() {
  let mut window = SendWindow::new(64 * KIB);
  assert!(matches!(window.grant(Limits::MAX_WINDOW - 64 * KIB), Ok(false)));
  assert_eq!(window.remaining(), Limits::MAX_WINDOW);
  assert!(matches!(window.grant(1), Err(ProtocolError::CreditWindowTooLarge)));
  assert_eq!(window.remaining(), Limits::MAX_WINDOW, "a refused grant changes nothing");
  let mut window = SendWindow::new(64 * KIB);
  let huge = varint::MAX;
  assert!(matches!(window.grant(huge), Err(ProtocolError::CreditWindowTooLarge)));
  assert!(matches!(window.grant(huge), Err(ProtocolError::CreditWindowTooLarge)));
  assert!(matches!(window.grant(u64::MAX), Err(ProtocolError::CreditWindowTooLarge)));
  assert_eq!(window.remaining(), 64 * KIB);
}

#[test]
fn closes_on_an_item_past_the_receive_window() {
  let mut window = ReceiveWindow::new(64 * KIB);
  for item in 0..4 {
    assert!(matches!(window.receive(16 * KIB), Ok(())), "item {item}");
  }
  assert!(matches!(window.receive(1), Err(ProtocolError::ItemBeyondCreditWindow)));
  let mut window = ReceiveWindow::new(64 * KIB);
  assert!(matches!(
    window.receive(64 * KIB + 1),
    Err(ProtocolError::ItemBeyondCreditWindow)
  ));
  assert!(matches!(window.receive(0), Ok(())));
}

#[test]
fn grants_back_at_half_the_initial_credit_owed() {
  let mut window = ReceiveWindow::new(64 * KIB);
  for _ in 0..4 {
    window.receive(16 * KIB).unwrap();
  }
  assert_eq!(window.consumed(16 * KIB), None);
  assert_eq!(window.consumed(16 * KIB), Some(32 * KIB));
  assert!(matches!(window.receive(32 * KIB), Ok(())));
  assert!(matches!(window.receive(1), Err(ProtocolError::ItemBeyondCreditWindow)));
}

#[test]
fn grants_back_whatever_is_owed_once_nothing_is_buffered() {
  let mut window = ReceiveWindow::new(64 * KIB);
  window.receive(1).unwrap();
  assert_eq!(window.consumed(1), Some(1));
  assert_eq!(window.consumed(0), None, "nothing owed, nothing granted");
}

#[test]
fn clamps_consumption_to_what_is_buffered() {
  let mut window = ReceiveWindow::new(64 * KIB);
  window.receive(10).unwrap();
  assert_eq!(window.consumed(1_000), Some(10));
  assert_eq!(window.consumed(1_000), None);
  assert!(matches!(window.receive(64 * KIB), Ok(())));
  assert!(matches!(window.receive(1), Err(ProtocolError::ItemBeyondCreditWindow)));
}

#[test]
fn lets_the_largest_framable_item_through_a_fresh_stream() {
  let initial = initial_credit(64 * KIB, 128 * KIB);
  assert!(matches!(ReceiveWindow::new(initial).receive(128 * KIB - 1), Ok(())));
  let mut send = SendWindow::new(initial);
  assert!(send.admits(128 * KIB - 1));
  send.spend(16 * KIB);
  assert!(!send.admits(128 * KIB - 1));
  assert_eq!(send.remaining(), 114_687);
  send.block(128 * KIB - 1);
  assert!(matches!(send.grant(16 * KIB), Ok(true)));
}

#[test]
fn keeps_the_counters_summing_to_the_initial_credit_after_a_zero_byte_item_on_a_floor_window() {
  let initial = Limits::FLOOR;
  let mut window = ReceiveWindow::new(initial);
  assert!(matches!(window.receive(0), Ok(())));
  assert_eq!(window.remaining + window.buffered + window.owed, initial);
  assert_eq!(window.remaining, initial);
}

#[derive(Debug, Clone, Copy)]
enum Step {
  Receive(u64),
  Consume(u64),
}

fn any_step() -> impl Strategy<Value = Step> {
  prop_oneof![(0u64..40_000).prop_map(Step::Receive), (0u64..40_000).prop_map(Step::Consume),]
}

proptest! {
  #[test]
  fn keeps_remaining_buffered_and_owed_summing_to_the_initial_credit(
    initial in Limits::FLOOR..=Limits::MAX_WINDOW,
    steps in prop::collection::vec(any_step(), 0..64),
  ) {
    let mut window = ReceiveWindow::new(initial);
    let (mut received, mut granted) = (0u64, 0u64);
    for step in steps {
      match step {
        Step::Receive(bytes) => {
          if window.receive(bytes).is_ok() {
            received += bytes;
          }
        }
        Step::Consume(bytes) => granted += window.consumed(bytes).unwrap_or(0),
      }
      prop_assert_eq!(window.remaining + window.buffered + window.owed, initial);
      prop_assert!(received - granted <= initial);
    }
  }

  #[test]
  fn never_grants_on_a_zero_byte_consumption(
    initial in Limits::FLOOR..=Limits::MAX_WINDOW,
    steps in prop::collection::vec(any_step(), 0..64),
  ) {
    let mut window = ReceiveWindow::new(initial);
    for step in steps {
      match step {
        Step::Receive(bytes) => {
          let _ = window.receive(bytes);
        }
        Step::Consume(bytes) => {
          window.consumed(bytes);
        }
      }
      let before = window;
      prop_assert_eq!(window.consumed(0), None);
      prop_assert_eq!(window, before);
    }
  }

  #[test]
  fn never_lets_the_send_window_pass_its_ceiling(
    initial in Limits::FLOOR..=Limits::MAX_WINDOW,
    grants in prop::collection::vec(prop_oneof![1u64..1 << 20, Just(varint::MAX)], 0..32),
  ) {
    let mut window = SendWindow::new(initial);
    for credit in grants {
      let before = window.remaining();
      match window.grant(credit) {
        Ok(_) => prop_assert_eq!(window.remaining(), before + credit),
        Err(error) => {
          prop_assert!(matches!(error, ProtocolError::CreditWindowTooLarge));
          prop_assert_eq!(window.remaining(), before);
        }
      }
      prop_assert!(window.remaining() <= Limits::MAX_WINDOW);
    }
  }
}
