//! Per-stream WebSocket credit (§6.4): what a sender may still send on a call stream, and what a
//! receiver has let in, holds and owes back.
//!
//! Only ITEM data sections count. Each direction of a call starts at [`initial_credit`] of the
//! receiver's advertised `window` and `max_frame`, so every ITEM that can be framed fits a fresh
//! window, and a receiver that grants back what the application consumed meets the grant
//! obligation of §6.4.
//!
//! ```text
//!   sender                                  receiver
//!   SendWindow { remaining }                ReceiveWindow { remaining, buffered, owed }
//!     spend(d)   --- ITEM, d data bytes -->   receive(d): remaining -= d, buffered += d
//!                                             consumed(n): buffered -= n, owed += n
//!     grant(c)  <---- CREDIT {25: c} -----    owed reaches initial/2, or buffered is 0:
//!                                               remaining += owed, CREDIT owed
//! ```
//!
//! The values are plain numbers: the session task owns every call, so nothing here is shared or
//! locked.

use crate::error::ProtocolError;
use crate::frame::Limits;

/// A call stream's starting credit toward a receiver that advertised `window` and `max_frame`:
/// `max(window, max_frame − 1)`. `max_frame − 1` is the largest data section a frame within
/// `max_frame` carries, an ITEM with an empty header having a payload one byte longer (§5.2).
#[must_use]
pub(crate) fn initial_credit(window: u64, max_frame: u64) -> u64 {
  max_frame.saturating_sub(1).max(window)
}

/// The send side of one call stream: the credit left and the size of an ITEM waiting for more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SendWindow {
  /// The data bytes the receiver still admits, at most [`Limits::MAX_WINDOW`].
  remaining: u64,
  /// The data size of the newest ITEM refused for lack of credit, until a grant covers it, another
  /// ITEM is spent, or the marker is cleared.
  blocked: Option<u64>,
}

impl SendWindow {
  /// A window holding `initial` bytes, from [`initial_credit`].
  #[must_use]
  pub(crate) const fn new(initial: u64) -> Self {
    Self {
      remaining: initial,
      blocked: None,
    }
  }

  /// The data bytes that may still be sent.
  #[must_use]
  pub(crate) const fn remaining(&self) -> u64 {
    self.remaining
  }

  /// Whether an ITEM of `bytes` data bytes fits the credit left.
  #[must_use]
  pub(crate) const fn admits(&self, bytes: u64) -> bool {
    bytes <= self.remaining
  }

  /// Spends the credit of an ITEM [`admits`](Self::admits) accepted, and forgets any ITEM
  /// [`block`](Self::block) recorded: the sender sent another instead, so no grant reports it.
  ///
  /// # Panics
  ///
  /// If `bytes` is more than the credit left, which `admits` rules out.
  pub(crate) fn spend(&mut self, bytes: u64) {
    self.remaining = self.remaining.checked_sub(bytes).expect("spent only after admits");
    self.blocked = None;
  }

  /// Records that an ITEM of `bytes` data bytes waits for credit, in place of any recorded before;
  /// [`grant`](Self::grant) reports when it fits, unless a [`spend`](Self::spend) or
  /// [`clear_blocked`](Self::clear_blocked) comes first.
  pub(crate) fn block(&mut self, bytes: u64) {
    self.blocked = Some(bytes);
  }

  /// Forgets any ITEM [`block`](Self::block) recorded: the sender tried another instead, so no
  /// grant reports it.
  pub(crate) fn clear_blocked(&mut self) {
    self.blocked = None;
  }

  /// Adds a CREDIT increment. `Ok(true)` once the window covers the blocked ITEM, a single time per
  /// [`block`](Self::block), however many small grants it takes; never once a
  /// [`spend`](Self::spend) or [`clear_blocked`](Self::clear_blocked) has followed the block.
  ///
  /// # Errors
  ///
  /// [`ProtocolError::CreditWindowTooLarge`] when the window would pass [`Limits::MAX_WINDOW`]
  /// (§6.4); the window is unchanged.
  pub(crate) fn grant(&mut self, credit: u64) -> Result<bool, ProtocolError> {
    self.remaining = self
      .remaining
      .checked_add(credit)
      .filter(|remaining| *remaining <= Limits::MAX_WINDOW)
      .ok_or(ProtocolError::CreditWindowTooLarge)?;
    let fits = self.blocked.is_some_and(|blocked| blocked <= self.remaining);
    if fits {
      self.blocked = None;
    }
    Ok(fits)
  }
}

/// The receive side of one call stream. `remaining + buffered + owed` always equals the initial
/// credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReceiveWindow {
  /// The starting credit, which the three counters below always sum to.
  initial: u64,
  /// The data bytes the sender may still send.
  remaining: u64,
  /// Data bytes received and not yet consumed by the application.
  buffered: u64,
  /// Data bytes consumed and not yet granted back.
  owed: u64,
}

impl ReceiveWindow {
  /// A window granting `initial` bytes, from [`initial_credit`].
  #[must_use]
  pub(crate) const fn new(initial: u64) -> Self {
    Self {
      initial,
      remaining: initial,
      buffered: 0,
      owed: 0,
    }
  }

  /// Counts an ITEM of `bytes` data bytes received.
  ///
  /// # Errors
  ///
  /// [`ProtocolError::ItemBeyondCreditWindow`] when it exceeds the credit the sender had (§6.4).
  pub(crate) fn receive(&mut self, bytes: u64) -> Result<(), ProtocolError> {
    self.remaining = self
      .remaining
      .checked_sub(bytes)
      .ok_or(ProtocolError::ItemBeyondCreditWindow)?;
    self.buffered += bytes;
    Ok(())
  }

  /// Records that the application consumed `bytes` data bytes, at most what is buffered. Returns the
  /// CREDIT increment to send once half the initial credit is owed or nothing is left buffered,
  /// `None` while the grant waits for more.
  pub(crate) fn consumed(&mut self, bytes: u64) -> Option<u64> {
    let bytes = bytes.min(self.buffered);
    self.buffered -= bytes;
    self.owed += bytes;
    if self.owed == 0 || (self.owed < self.initial / 2 && self.buffered > 0) {
      return None;
    }
    let grant = std::mem::take(&mut self.owed);
    self.remaining += grant;
    Some(grant)
  }
}

#[cfg(test)]
mod tests;
