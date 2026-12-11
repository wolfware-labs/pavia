use bytes::Bytes;

use super::{ItemQueue, Take};

const LARGEST_DEFAULT_ITEM: usize = 1_048_575;

fn item(data: &[u8]) -> Take {
  Take::Item(Bytes::copy_from_slice(data))
}

fn pattern(length: usize) -> Vec<u8> {
  (0..length).map(|index| u8::try_from(index % 251).unwrap()).collect()
}

#[test]
fn gives_items_of_every_varint_width_back_in_order_and_intact() {
  let lengths = [1, 63, 64, 16_383, 16_384, LARGEST_DEFAULT_ITEM];
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  let items: Vec<Vec<u8>> = lengths.iter().map(|length| pattern(*length)).collect();
  for data in &items {
    queue.push(data);
  }
  for (data, length) in items.iter().zip(lengths) {
    assert_eq!(queue.take(), item(data), "item of {length} bytes");
  }
  assert_eq!(queue.take(), Take::Pending);
  assert_eq!(queue.stored(), 0);
}

#[test]
fn answers_pending_until_something_arrives() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  assert!(queue.is_pending());
  assert_eq!(queue.take(), Take::Pending);
  queue.push(&[7]);
  assert!(!queue.is_pending());
  assert_eq!(queue.take(), item(&[7]));
  assert!(queue.is_pending());
}

#[test]
fn stores_the_first_empty_item_and_drops_every_later_one() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  let pushed = [&[1][..], &[2, 2], &[], &[3], &[]].map(|data| queue.push(data));
  assert_eq!(
    pushed,
    [true, true, true, false, false],
    "the empty item is stored, the rest dropped"
  );
  assert_eq!(queue.stored(), 2 + 3 + 1);
  assert_eq!(queue.take(), item(&[1]));
  assert_eq!(queue.take(), item(&[2, 2]));
  assert_eq!(queue.take(), item(&[]));
  assert_eq!(queue.take(), Take::Pending);
  queue.push(&[4]);
  assert_eq!(queue.take(), Take::Pending, "the cut stays after the empty item was taken");
}

#[test]
fn counts_the_bytes_the_cut_drops_until_they_are_taken() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  queue.push(&[1]);
  assert_eq!(queue.take_dropped(), 0, "nothing is dropped before the cut");
  queue.push(&[]);
  queue.push(&[3, 3, 3]);
  queue.push(&[]);
  queue.push(&[4, 4]);
  assert_eq!(queue.take_dropped(), 5);
  assert_eq!(queue.take_dropped(), 0, "the count is handed out once");
  queue.push(&[5]);
  assert_eq!(queue.take_dropped(), 1);
}

#[test]
fn ends_after_the_last_item_on_every_later_take() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  queue.push(&[1]);
  queue.end();
  assert!(!queue.is_pending());
  assert_eq!(queue.take(), item(&[1]));
  for _ in 0..3 {
    assert_eq!(queue.take(), Take::Ended);
  }
  assert!(!queue.is_pending());
}

#[test]
fn ends_at_once_when_end_meets_an_empty_queue() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  queue.end();
  assert!(!queue.is_pending());
  for _ in 0..3 {
    assert_eq!(queue.take(), Take::Ended);
  }
}

#[test]
fn holds_at_most_twice_the_item_count_for_one_byte_items() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  let count = 1_000;
  for _ in 0..count {
    queue.push(&[9]);
  }
  assert!(queue.stored() <= 2 * count, "{} bytes for {count} items", queue.stored());
}

#[test]
fn forgets_its_items_when_cleared() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  queue.push(&[1]);
  queue.push(&[2]);
  queue.clear();
  assert_eq!(queue.stored(), 0);
  assert_eq!(queue.take(), Take::Pending);
}

#[test]
fn hands_out_data_that_pins_nothing_of_the_queue() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  queue.push(&pattern(100));
  queue.push(&[5]);
  let Take::Item(first) = queue.take() else {
    panic!("an item was queued");
  };
  assert_eq!(first.len(), 100);
  assert_eq!(queue.stored(), 2);
  drop(first);
  assert_eq!(queue.take(), item(&[5]));
}

fn churned_capacity(credit: u64) -> usize {
  let mut queue = ItemQueue::new(credit);
  let items = usize::try_from(credit).unwrap();
  let mut queued = 0;
  let mut widest = 0;
  for round in 0..3 * items {
    while queued < items {
      queue.push(&[1]);
      queued += 1;
    }
    widest = widest.max(queue.capacity());
    if round % 3 == 0 {
      assert_eq!(queue.take(), item(&[1]));
      queued -= 1;
    }
  }
  widest
}

#[test]
fn keeps_its_buffer_within_twice_the_credit_while_items_come_and_go() {
  let credits = [65_536, 600_000, 1_048_575];
  let widest: Vec<_> = credits.iter().map(|credit| (*credit, churned_capacity(*credit))).collect();
  let within = widest
    .iter()
    .all(|(credit, capacity)| *capacity <= 2 * usize::try_from(*credit).unwrap());
  assert!(within, "(credit, capacity): {widest:?}");
}

#[test]
fn gives_items_back_intact_while_the_ring_wraps_around_its_end() {
  let mut queue = ItemQueue::new(4_096);
  let mut expected = std::collections::VecDeque::new();
  for round in 0..2_000_usize {
    let length = 1 + round * 37 % 70;
    let data = pattern(length);
    if expected.iter().map(Vec::len).sum::<usize>() + length <= 4_096 {
      queue.push(&data);
      expected.push_back(data);
    }
    if round % 3 != 0 {
      let front = expected.pop_front().unwrap();
      assert_eq!(queue.take(), item(&front), "round {round}");
    }
  }
  assert!(queue.capacity() <= 2 * 4_096);
}

#[test]
fn grows_its_buffer_only_when_an_item_does_not_fit_doubling_up_to_what_it_needs() {
  let mut queue = ItemQueue::new(LARGEST_DEFAULT_ITEM as u64);
  let mut capacities = Vec::new();
  for _ in 0..4 {
    queue.push(&[1]);
    capacities.push(queue.capacity());
  }
  let within = capacities.iter().zip([2, 4, 8, 8]).all(|(capacity, most)| *capacity <= most);
  assert!(within, "capacity after each one-byte item: {capacities:?}");
}
