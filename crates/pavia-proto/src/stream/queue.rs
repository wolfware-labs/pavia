//! The ITEM data a call received and its application has not taken yet (§6.4, §8.3), packed in
//! one ring buffer.
//!
//! Each item is its length as a QUIC varint, then its data, so N one-byte items take 2N bytes and
//! the whole queue is bounded by the credit the receiver granted: at most twice that credit.
//! [`ItemQueue::push`] copies the data in: the slice a frame hands over belongs to the whole
//! received message, and keeping it would pin up to `max_message` bytes per item, outside any
//! credit. [`ItemQueue::take`] copies the front item out for the same reason.
//!
//! The buffer's capacity never passes that same bound, twice the credit the queue was built with.
//! A `BytesMut` fed by `push` and drained by `split_to` grows instead of reclaiming what was
//! taken, and a peer that refills as credit comes back reached 4 to 5.5 times the credit that
//! way. A ring buffer reuses the space taken items leave in O(1), so it only grows while the
//! queue holds more than it ever did, and it grows by doubling but never past the bound.
//!
//! A zero-byte item costs no credit, so a caller could send any number of them. The first one is
//! stored, since it fails to decode wherever it is taken, and cuts the queue: every later item is
//! dropped, and its data length counted for [`ItemQueue::take_dropped`], so a receiver that will
//! never take them can still grant their credit back.
//!
//! ```text
//!   push(a) push(b) push(empty) push(c) end()
//!   [len a][a][len b][b][0]            cut: c is dropped      ended
//!   take: a, b, empty, then Ended
//! ```

use std::collections::VecDeque;

use bytes::Bytes;

use crate::wire::varint;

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
#[derive(Debug)]
pub(crate) struct ItemQueue {
  /// The most bytes the buffer may reserve: twice the call's credit.
  limit: usize,
  /// Every queued item: its length as a varint, then its data.
  items: VecDeque<u8>,
  /// The caller's END came.
  ended: bool,
  /// A zero-byte item was stored; later items are dropped.
  cut: bool,
  /// The data bytes of the items the cut dropped, not yet handed out by
  /// [`take_dropped`](Self::take_dropped).
  dropped: u64,
}

impl ItemQueue {
  /// An empty queue that has not ended, for a call whose receiver granted `credit` data bytes.
  #[must_use]
  pub(crate) fn new(credit: u64) -> Self {
    Self {
      limit: usize::try_from(credit).map_or(usize::MAX, |credit| credit.saturating_mul(2)),
      items: VecDeque::new(),
      ended: false,
      cut: false,
      dropped: 0,
    }
  }

  /// Copies `data` in as the next item and answers `true`, unless an earlier zero-byte item cut
  /// the queue, which drops it, counts its length instead and answers `false`. A zero-byte `data`
  /// is stored and cuts it.
  pub(crate) fn push(&mut self, data: &[u8]) -> bool {
    let length = u64::try_from(data.len()).expect("a slice length fits u64");
    if self.cut {
      self.dropped += length;
      return false;
    }
    let mut prefix = [0; 8];
    let mut out = &mut prefix[..];
    varint::encode(length, &mut out).expect("an item is far below 2^62 bytes");
    let prefix_length = varint::encoded_length(length);
    self.reserve(prefix_length + data.len());
    self.items.extend(&prefix[..prefix_length]);
    self.items.extend(data);
    self.cut = data.is_empty();
    true
  }

  /// Makes room for `additional` more bytes: the buffer doubles, but never past the bound, unless
  /// the bytes themselves need more.
  fn reserve(&mut self, additional: usize) {
    let needed = self.items.len() + additional;
    let capacity = self.items.capacity();
    if needed > capacity {
      let grown = needed.max(capacity.saturating_mul(2)).min(self.limit.max(needed));
      self.items.reserve_exact(grown - self.items.len());
    }
  }

  /// The data bytes the cut dropped since the last call, which nothing will take.
  pub(crate) const fn take_dropped(&mut self) -> u64 {
    std::mem::replace(&mut self.dropped, 0)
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
    let mut prefix = [0; 8];
    for (slot, byte) in prefix.iter_mut().zip(&self.items) {
      *slot = *byte;
    }
    let (value, prefix_length) = varint::decode_padded(&prefix);
    let length = usize::try_from(value).expect("a queued length fits usize");
    self.items.drain(..prefix_length);
    let (front, back) = self.items.as_slices();
    let in_front = front.len().min(length);
    let mut data = Vec::with_capacity(length);
    data.extend_from_slice(&front[..in_front]);
    data.extend_from_slice(&back[..length - in_front]);
    self.items.drain(..length);
    Take::Item(Bytes::from(data))
  }

  /// Whether [`take`](Self::take) would answer [`Take::Pending`].
  #[must_use]
  pub(crate) fn is_pending(&self) -> bool {
    self.items.is_empty() && !self.ended
  }

  /// The bytes the buffer has reserved.
  #[cfg(test)]
  pub(crate) fn capacity(&self) -> usize {
    self.items.capacity()
  }

  /// The bytes the queue holds.
  #[cfg(test)]
  pub(crate) fn stored(&self) -> usize {
    self.items.len()
  }
}

#[cfg(test)]
mod tests;
