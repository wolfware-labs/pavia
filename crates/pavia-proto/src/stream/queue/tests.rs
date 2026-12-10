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
  let mut queue = ItemQueue::new();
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
  let mut queue = ItemQueue::new();
  assert!(queue.is_pending());
  assert_eq!(queue.take(), Take::Pending);
  queue.push(&[7]);
  assert!(!queue.is_pending());
  assert_eq!(queue.take(), item(&[7]));
  assert!(queue.is_pending());
}

#[test]
fn stores_the_first_empty_item_and_drops_every_later_one() {
  let mut queue = ItemQueue::new();
  queue.push(&[1]);
  queue.push(&[2, 2]);
  queue.push(&[]);
  queue.push(&[3]);
  queue.push(&[]);
  assert_eq!(queue.stored(), 2 + 3 + 1);
  assert_eq!(queue.take(), item(&[1]));
  assert_eq!(queue.take(), item(&[2, 2]));
  assert_eq!(queue.take(), item(&[]));
  assert_eq!(queue.take(), Take::Pending);
  queue.push(&[4]);
  assert_eq!(queue.take(), Take::Pending, "the cut stays after the empty item was taken");
}

#[test]
fn ends_after_the_last_item_on_every_later_take() {
  let mut queue = ItemQueue::new();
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
  let mut queue = ItemQueue::new();
  queue.end();
  assert!(!queue.is_pending());
  for _ in 0..3 {
    assert_eq!(queue.take(), Take::Ended);
  }
}

#[test]
fn holds_at_most_twice_the_item_count_for_one_byte_items() {
  let mut queue = ItemQueue::new();
  let count = 1_000;
  for _ in 0..count {
    queue.push(&[9]);
  }
  assert!(queue.stored() <= 2 * count, "{} bytes for {count} items", queue.stored());
}

#[test]
fn forgets_its_items_when_cleared() {
  let mut queue = ItemQueue::new();
  queue.push(&[1]);
  queue.push(&[2]);
  queue.clear();
  assert_eq!(queue.stored(), 0);
  assert_eq!(queue.take(), Take::Pending);
}

#[test]
fn hands_out_data_that_pins_nothing_of_the_queue() {
  let mut queue = ItemQueue::new();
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
