//! The ITEM data a call received and its application has not taken yet (§6.4, §8.3), packed in
//! one buffer.
//!
//! Each item is its length as a QUIC varint, then its data, so N one-byte items take 2N bytes and
//! the whole queue is bounded by the credit the receiver granted. [`ItemQueue::push`] copies the
//! data in: the slice a frame hands over belongs to the whole received message, and keeping it
//! would pin up to `max_message` bytes per item, outside any credit. [`ItemQueue::take`] copies
//! the front item out for the same reason.
//!
//! A zero-byte item costs no credit, so a caller could send any number of them. The first one is
//! stored, since it fails to decode wherever it is taken, and cuts the queue: every later item is
//! dropped.
//!
//! ```text
//!   push(a) push(b) push(empty) push(c) end()
//!   [len a][a][len b][b][0]            cut: c is dropped      ended
//!   take: a, b, empty, then Ended
//! ```

use bytes::{Bytes, BytesMut};

use crate::wire::varint::{self, DecodeValue};

/// What [`ItemQueue::take`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Take {
  /// The front item's data.
  Item(Bytes),
  /// The caller's END came and every item before it was taken.
  Ended,
  /// Nothing is queued and no END came: wait for the next ITEM or END.
  Pending,
}

/// One call's received ITEM data, its END and its cut.
#[derive(Debug, Default)]
pub(crate) struct ItemQueue {
  /// Every queued item: its length as a varint, then its data.
  items: BytesMut,
  /// The caller's END came.
  ended: bool,
  /// A zero-byte item was stored; later items are dropped.
  cut: bool,
}

impl ItemQueue {
  /// An empty queue that has not ended.
  #[must_use]
  pub(crate) fn new() -> Self {
    Self::default()
  }

  /// Copies `data` in as the next item, unless an earlier zero-byte item cut the queue. A
  /// zero-byte `data` is stored and cuts it.
  pub(crate) fn push(&mut self, data: &[u8]) {
    if self.cut {
      return;
    }
    let length = u64::try_from(data.len()).expect("a slice length fits u64");
    varint::encode(length, &mut self.items).expect("an item is far below 2^62 bytes");
    self.items.extend_from_slice(data);
    self.cut = data.is_empty();
  }

  /// Records the caller's END: [`take`](Self::take) answers [`Take::Ended`] once the items are
  /// taken.
  pub(crate) fn end(&mut self) {
    self.ended = true;
  }

  /// Drops every queued item, for a call whose caller cancelled: nothing will take them.
  pub(crate) fn clear(&mut self) {
    self.items.clear();
  }

  /// Takes the front item as data of its own, [`Take::Ended`] once END came and nothing is left,
  /// or [`Take::Pending`].
  pub(crate) fn take(&mut self) -> Take {
    if self.items.is_empty() {
      return if self.ended { Take::Ended } else { Take::Pending };
    }
    let Ok(DecodeValue::Value { value, consumed_length }) = varint::decode(&self.items, varint::MAX) else {
      unreachable!("the queue holds whole items");
    };
    let length = usize::try_from(value).expect("a queued length fits usize");
    let _ = self.items.split_to(consumed_length);
    let data = self.items.split_to(length);
    Take::Item(Bytes::copy_from_slice(&data))
  }

  /// Whether [`take`](Self::take) would answer [`Take::Pending`].
  #[must_use]
  pub(crate) fn is_pending(&self) -> bool {
    self.items.is_empty() && !self.ended
  }

  /// The bytes the queue holds.
  #[cfg(test)]
  pub(crate) fn stored(&self) -> usize {
    self.items.len()
  }
}

#[cfg(test)]
mod tests;
