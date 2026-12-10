//! The decoded-size accounting of data sections (§12.3, §14), written once for both codecs.
//!
//! A decoder spends a [`Budget`], the receiver's `max_decoded`, as it reads: [`VALUE_COST`], the
//! protocol's unit, for each value, map key and tag, the bytes of each text or byte string, and
//! the slots each array and map reserves, [`ENTRY_COST`] for an entry of a map. Every charge is
//! made before the allocation it pays for, so a refusal leaves nothing allocated past the limit.
//! The budget holds its count in a [`Cell`], so the seeds of the `json` decoder, which are
//! `Copy`, share one.
//!
//! Three steps carry a rule of their own, and each is written here and nowhere else:
//!
//! - [`Budget::grow`], the growth of an array or map whose length is not known: the old block and
//!   the new one are held together while the contents move, so the step charges both and gives the
//!   old block back. The `cbor` decoder of an indefinite length and the `json` decoder use it
//!   through [`Budget::grow_slots`], and `cbor` for the entries of a map and their digests.
//! - [`Budget::check_keys`], the check of a map for a key twice: it sorts a record for each key
//!   of a map past [`PAIRWISE_KEYS`], [`key_records`] bytes charged for as long as the check runs,
//!   with [`repeats_a_plain_key`] for keys that compare by value.
//! - [`frame_text_cost`], the least `max_decoded` a session accepts, which `max_frame` fixes.
//!
//! The decoders keep their prices through these, so a number here is a number of the protocol.
//!
//! `cbor` uses this module and this module uses `cbor`'s [`repeats_a_key_of`], which compares the
//! keys of a larger map through the encoder: a dependency between two siblings inside `data`, kept
//! on purpose, since the check needs the encoder's bytes and every other charge here is the
//! decoders' shared one.

use std::cell::Cell;

use super::cbor::repeats_a_key_of;
use super::{DecodeError, Value};
use crate::wire::header::{Key, PAIRWISE_KEYS};

/// How many bytes a receiver lets a data section decode to, in frames: 8 × its `max_frame`.
const DECODED_PER_FRAME: u64 = 8;

/// The default decoded-size limit of a receiver with this `max_frame`, 8 × `max_frame` (§16),
/// saturating where a `usize` is narrower.
pub(crate) fn decoded_budget(max_frame: u64) -> usize {
  usize::try_from(max_frame.saturating_mul(DECODED_PER_FRAME)).unwrap_or(usize::MAX)
}

/// The least `max_decoded` a receiver with this `max_frame` may set: one frame less a byte of text
/// and the value that holds it, so the largest frame it accepts still decodes.
pub(crate) fn frame_text_cost(max_frame: u64) -> usize {
  usize::try_from(max_frame.saturating_sub(1))
    .unwrap_or(usize::MAX)
    .saturating_add(VALUE_COST)
}

/// What one value costs a decoder against `max_decoded`, whatever it is and wherever the decoder
/// keeps it: the protocol's unit of §12.3, 32 bytes, for each value, map key and tag, apart from the
/// bytes of its text or byte string. It is a number of the protocol, not the size of [`Value`], so a
/// receiver in any language charges the same; the assertion below fails the build when a layout of
/// [`Value`] outgrows it, since the charge would then be less than what is held.
pub(crate) const VALUE_COST: usize = 32;

/// What a map entry costs: the key and the value it holds.
pub(crate) const ENTRY_COST: usize = 2 * VALUE_COST;

const _: () = assert!(std::mem::size_of::<Value>() <= VALUE_COST);
const _: () = assert!(std::mem::size_of::<(Value, Value)>() <= ENTRY_COST);

/// The bytes of one record that `repeats_a_key` of the header layer sorts for a key of a map past
/// [`PAIRWISE_KEYS`] keys.
pub(crate) const KEY_RECORD: usize = std::mem::size_of::<(Key<'static>, usize)>();

/// What the check for a repeated key of a map of `keys` keys holds while it runs: a sorted record
/// for each key when the map is past [`PAIRWISE_KEYS`], which allocates exactly that many, and
/// nothing otherwise, since a smaller map compares its keys in place. Both codecs charge it for
/// that long and copy no key.
pub(crate) fn key_records(keys: usize) -> usize {
  if keys > PAIRWISE_KEYS {
    keys.saturating_mul(KEY_RECORD)
  } else {
    0
  }
}

/// The slots an array or a map reserves first when its length is not known in advance.
const FIRST_SLOTS: usize = 4;

/// How many slots a full array or map of `capacity` slots grows by, which doubles it: the decoders
/// of `cbor` with an indefinite length and of `json` charge exactly these before reserving them,
/// from `FIRST_SLOTS` slots on, so what they hold is what they charged, and the capacity they
/// replace, for the time it takes to move the contents.
pub(crate) fn growth(capacity: usize) -> usize {
  capacity.max(FIRST_SLOTS)
}

/// A charge that would pass `max_decoded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OverBudget;

impl From<OverBudget> for DecodeError {
  fn from(_: OverBudget) -> Self {
    Self::OverBudget
  }
}

/// What a decode may still spend of `max_decoded`, shared by every part of the decode that reads.
#[derive(Debug)]
pub(super) struct Budget {
  remaining: Cell<usize>,
}

impl Budget {
  /// A budget of `max_decoded` bytes.
  pub(super) fn new(max_decoded: usize) -> Self {
    Self {
      remaining: Cell::new(max_decoded),
    }
  }

  /// Spends `bytes`, or refuses when fewer are left, spending nothing.
  pub(super) fn charge(&self, bytes: usize) -> Result<(), OverBudget> {
    let left = self.remaining.get().checked_sub(bytes).ok_or(OverBudget)?;
    self.remaining.set(left);
    Ok(())
  }

  #[cfg(test)]
  pub(super) fn remaining(&self) -> usize {
    self.remaining.get()
  }

  /// Gives `bytes` back, saturating.
  pub(super) fn release(&self, bytes: usize) {
    self.remaining.set(self.remaining.get().saturating_add(bytes));
  }

  /// The growth of a full block of `capacity` slots of `slot` bytes each, whose `held` bytes stay
  /// held while the contents move: charges [`growth`] more slots and the `held` bytes before
  /// `reserve` makes room for them, then gives the `held` bytes back, so the step is charged for
  /// the old block and the new one together and what remains is the new block alone.
  pub(super) fn grow(&self, capacity: usize, slot: usize, held: usize, reserve: impl FnOnce(usize)) -> Result<(), OverBudget> {
    let more = growth(capacity);
    self.charge(more.saturating_mul(slot).saturating_add(held))?;
    reserve(more);
    self.release(held);
    Ok(())
  }

  /// [`grow`](Self::grow) for the full vector `items` of slots of `size` bytes.
  pub(super) fn grow_slots<T>(&self, items: &mut Vec<T>, size: usize) -> Result<(), OverBudget> {
    let capacity = items.capacity();
    self.grow(capacity, size, capacity.saturating_mul(size), |more| {
      items.reserve_exact(more)
    })
  }

  /// Whether `repeats` finds a key twice in a map of `keys` keys, with [`key_records`] of them
  /// charged while it runs and given back after.
  pub(super) fn check_keys(&self, keys: usize, repeats: impl FnOnce() -> bool) -> Result<bool, OverBudget> {
    let records = key_records(keys);
    self.charge(records)?;
    let repeated = repeats();
    self.release(records);
    Ok(repeated)
  }
}

/// Whether `entries` repeat a key that is an integer, text or a byte string. A map of up to
/// [`PAIRWISE_KEYS`] keys compares each pair by value in place, as `repeats_a_key` does, without
/// building a [`Key`] for each comparison, which cost `data/decode/cbor` 1.87% more instructions;
/// a larger one goes through [`repeats_a_key_of`].
pub(super) fn repeats_a_plain_key(entries: &[(Value, Value)]) -> bool {
  if entries.len() > PAIRWISE_KEYS {
    return repeats_a_key_of(entries, &[]);
  }
  entries
    .iter()
    .enumerate()
    .any(|(index, (key, _))| entries[..index].iter().any(|(earlier, _)| same_plain_key(earlier, key)))
}

fn same_plain_key(a: &Value, b: &Value) -> bool {
  match (a, b) {
    (Value::Unsigned(x), Value::Unsigned(y)) | (Value::Negative(x), Value::Negative(y)) => x == y,
    (Value::Text(x), Value::Text(y)) => same_bytes(x.as_bytes(), y.as_bytes()),
    (Value::Bytes(x), Value::Bytes(y)) => same_bytes(x, y),
    _ => false,
  }
}

/// Whether `x` and `y` hold the same bytes. Keys of one length that differ in their first byte
/// are told apart without a call to `memcmp`, which cut `data/encode/cbor` by 1.7% of its
/// instructions per pass. The last test compares only the bytes after the first: `x == y` there
/// would decide the result alone, whatever the first-byte test said. Comparing the tail costs 1.3%
/// of the instructions of `data/encode/cbor` and 0.3% of `data/decode/cbor` against `x == y`, the
/// median of three counts each.
fn same_bytes(x: &[u8], y: &[u8]) -> bool {
  x.len() == y.len() && x.first() == y.first() && x.get(1..) == y.get(1..)
}
