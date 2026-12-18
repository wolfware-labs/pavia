/// Permission to refuse one client CALL before invoking its handler (§8.4).
///
/// This token belongs to the session that issued it in [`Output::Call`](super::Output::Call).
/// The driver owns one session per connection and must never pass a token between sessions.
/// Return it to [`Session::refuse`](super::Session::refuse) or consume it with [`Self::dispatch`].
/// Dropping it makes no claim about whether the handler ran.
///
/// Only the session can issue an admission:
///
/// ```compile_fail,E0451
/// use pavia_proto::session::Admission;
///
/// let admission = Admission { stream: 2 };
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct Admission {
  stream: u64,
}

impl Admission {
  pub(super) fn new(stream: u64) -> Self {
    Self { stream }
  }

  pub(super) fn into_stream(self) -> u64 {
    self.stream
  }

  /// Gives up the right to refuse the call. Consume this token immediately before invoking the handler.
  pub fn dispatch(self) {}
}
