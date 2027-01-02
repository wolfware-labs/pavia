//! What a server call takes and how it fails (§8.4, §8.6, §8.8).

use std::fmt;
use std::time::Duration;

use pavia_proto::registry::StatusCode;
use pavia_proto::session::CallRefused;

/// The default deadline covers both the wait for queue space and the wait for the answer.
/// A full call queue can end the wait sooner, after one slow-consumer grace period.
pub const DEFAULT_CALL_DEADLINE: Duration = Duration::from_secs(30);

/// How a server call is made. The default deadline is [`DEFAULT_CALL_DEADLINE`] (30 seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallOptions {
  /// How long the call may take, including time in the queue. The CALL carries the time left (§8.6).
  /// Defaults to [`DEFAULT_CALL_DEADLINE`]. Use [`Self::without_deadline`] to set this to `None`.
  /// With `None`, the caller waits for the answer without a deadline, but still waits at most
  /// one slow-consumer grace period for room in the call queue.
  /// Even after cancellation, an open call counts toward `max_server_calls` and the client's
  /// `max_calls` until the client sends RESULT or ERROR or the session ends.
  pub deadline: Option<Duration>,
}

impl Default for CallOptions {
  fn default() -> Self {
    Self {
      deadline: Some(DEFAULT_CALL_DEADLINE),
    }
  }
}

impl CallOptions {
  /// Sets [`deadline`](Self::deadline).
  #[must_use]
  pub const fn with_deadline(mut self, deadline: Duration) -> Self {
    self.deadline = Some(deadline);
    self
  }

  /// Clears the [`deadline`](Self::deadline) for the answer. The wait for room in a full
  /// call queue still ends after one slow-consumer grace period.
  #[must_use]
  pub const fn without_deadline(mut self) -> Self {
    self.deadline = None;
    self
  }
}

/// How a server call failed: the client's ERROR, or a local failure (§8.4).
#[derive(Debug, Clone, PartialEq)]
pub struct CallError<D = crate::service::NoDetail> {
  code: StatusCode,
  msg: String,
  nx: bool,
  detail: Option<D>,
}

impl<D> CallError<D> {
  pub(crate) fn new(code: StatusCode, msg: impl Into<String>, nx: bool, detail: Option<D>) -> Self {
    Self {
      code,
      msg: msg.into(),
      nx,
      detail,
    }
  }

  pub(crate) fn map_detail<T, E>(self, convert: impl FnOnce(D) -> Result<T, E>) -> Result<CallError<T>, E> {
    Ok(CallError::new(
      self.code,
      self.msg,
      self.nx,
      self.detail.map(convert).transpose()?,
    ))
  }

  pub(crate) fn undecodable(section: &str) -> Self {
    Self::new(
      StatusCode::Internal,
      format!("the client's {section} does not decode"),
      false,
      None,
    )
  }

  pub(crate) fn refused(refused: CallRefused) -> Self {
    Self::new(refused.code(), refused.msg(), true, None)
  }

  pub(crate) fn ended() -> Self {
    Self::refused(CallRefused::NotEstablished)
  }

  pub(crate) fn unavailable() -> Self {
    Self::new(StatusCode::Unavailable, "the session ended before the answer", false, None)
  }

  pub(crate) fn deadline_too_far() -> Self {
    Self::new(
      StatusCode::InvalidArgument,
      "the deadline is too far away to count down to",
      true,
      None,
    )
  }

  pub(crate) fn deadline_exceeded(unsent: bool) -> Self {
    Self::new(
      StatusCode::DeadlineExceeded,
      "the deadline passed before the answer",
      unsent,
      None,
    )
  }

  /// The status code.
  #[must_use]
  pub const fn code(&self) -> StatusCode {
    self.code
  }

  /// The message.
  #[must_use]
  pub fn msg(&self) -> &str {
    &self.msg
  }

  /// `nx`: the client's handler never ran. Every local failure that came before the CALL was sent
  /// sets it (§8.4).
  #[must_use]
  pub const fn nx(&self) -> bool {
    self.nx
  }

  /// The typed error detail of the client's ERROR, decoded, if it carried one.
  #[must_use]
  pub const fn detail(&self) -> Option<&D> {
    self.detail.as_ref()
  }
}

impl<D> fmt::Display for CallError<D> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(formatter, "{:?}: {}", self.code, self.msg)
  }
}

impl<D: fmt::Debug> std::error::Error for CallError<D> {}
