//! The registries of spec §15: session close codes (§15.1), call status codes (§15.2),
//! unsubscribe reasons (§15.3) and presence kinds (§15.4), with their numeric wire values.

use thiserror::Error;

/// A session close code (§15.1), carried by REJECT, GOAWAY and CLOSE.
///
/// On WebSocket the transport close code is `4000 + code`.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u16)]
pub enum CloseCode {
  /// Normal closure.
  Normal = 0,
  /// Malformed or disallowed frame.
  ProtocolError = 1,
  /// No common protocol version or codec.
  UnsupportedVersion = 2,
  /// Missing, invalid or expired credentials.
  Unauthenticated = 3,
  /// Authenticated but not allowed.
  Forbidden = 4,
  /// Nothing received for `idle` ms.
  IdleTimeout = 5,
  /// Outbound queue full too long.
  SlowConsumer = 6,
  /// Server draining.
  GoingAway = 7,
  /// Unexpected server failure.
  Internal = 8,
  /// Frame exceeds `max_frame`.
  FrameTooLarge = 9,
  /// Server capacity or a session limit exceeded.
  LimitExceeded = 10,
  /// Resumption not possible.
  ResumeFailed = 11,
  /// Handshake not completed in time (§7.1).
  HandshakeTimeout = 12,
  /// Strict contract policy rejected the client.
  ContractMismatch = 13,
}

/// A call status code (§15.2), carried by ERROR, REQUEST_ERROR and AUTH_RESULT.
///
/// Values and meanings follow the gRPC status codes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u16)]
pub enum StatusCode {
  /// Success; never sent in ERROR.
  Ok = 0,
  /// Caller cancelled.
  Cancelled = 1,
  /// Unknown error.
  Unknown = 2,
  /// Bad arguments, shape mismatch or invalid channel name.
  InvalidArgument = 3,
  /// Deadline expired.
  DeadlineExceeded = 4,
  /// Application-level "not found".
  NotFound = 5,
  /// Duplicate subscription or application conflict.
  AlreadyExists = 6,
  /// Authorization failed.
  PermissionDenied = 7,
  /// A limit was hit: concurrency, subscriptions or sizes.
  ResourceExhausted = 8,
  /// Application precondition not met.
  FailedPrecondition = 9,
  /// Concurrency conflict.
  Aborted = 10,
  /// Application range error.
  OutOfRange = 11,
  /// Unknown method.
  Unimplemented = 12,
  /// Unexpected failure.
  Internal = 13,
  /// Draining server or transport loss.
  Unavailable = 14,
  /// Unrecoverable data loss.
  DataLoss = 15,
  /// Missing, invalid or expired credentials.
  Unauthenticated = 16,
}

/// Why the server ended a subscription (§15.3).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u16)]
pub enum UnsubscribeReason {
  /// Normal end.
  Normal = 0,
  /// The subscriber lost permission.
  PermissionRevoked = 1,
  /// The subscriber should subscribe again.
  ResubscribeRequired = 2,
  /// The channel was closed.
  ChannelClosed = 3,
}

/// The kind of a presence event (§15.4).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u16)]
pub enum PresenceKind {
  /// All current members.
  Snapshot = 0,
  /// Members that joined.
  Join = 1,
  /// Members that left.
  Leave = 2,
  /// Members whose `info` changed without leaving.
  Update = 3,
}

/// A number that is not registered in one of the §15 registries.
///
/// Each variant names the registry and carries the rejected number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum UnknownCode {
  /// A number outside the session close codes (§15.1).
  #[error("unknown close code {0}")]
  Close(u16),
  /// A number outside the call status codes (§15.2).
  #[error("unknown status code {0}")]
  Status(u16),
  /// A number outside the unsubscribe reasons (§15.3).
  #[error("unknown unsubscribe reason {0}")]
  UnsubscribeReason(u16),
  /// A number outside the presence kinds (§15.4).
  #[error("unknown presence kind {0}")]
  PresenceKind(u16),
}

impl CloseCode {
  /// Every registered code, in registry order.
  pub const ALL: [Self; 14] = [
    Self::Normal,
    Self::ProtocolError,
    Self::UnsupportedVersion,
    Self::Unauthenticated,
    Self::Forbidden,
    Self::IdleTimeout,
    Self::SlowConsumer,
    Self::GoingAway,
    Self::Internal,
    Self::FrameTooLarge,
    Self::LimitExceeded,
    Self::ResumeFailed,
    Self::HandshakeTimeout,
    Self::ContractMismatch,
  ];

  /// Maps a received number to a code, never failing: an unknown number becomes
  /// [`CloseCode::Internal`], so codes added by later drafts do not break older receivers (§15).
  pub fn from_u16_lossy(value: u16) -> Self {
    Self::try_from(value).unwrap_or(Self::Internal)
  }

  /// [`from_u16_lossy`](Self::from_u16_lossy) for the `code` field of a frame, which holds any
  /// varint: a number above `u16::MAX` is unknown too.
  #[must_use]
  pub fn from_u64_lossy(value: u64) -> Self {
    u16::try_from(value).map_or(Self::Internal, Self::from_u16_lossy)
  }
}

impl From<CloseCode> for u16 {
  fn from(code: CloseCode) -> Self {
    code as u16
  }
}

impl From<CloseCode> for u64 {
  fn from(code: CloseCode) -> Self {
    Self::from(u16::from(code))
  }
}

impl TryFrom<u16> for CloseCode {
  type Error = UnknownCode;

  fn try_from(value: u16) -> Result<Self, Self::Error> {
    Self::ALL
      .into_iter()
      .find(|code| u16::from(*code) == value)
      .ok_or(UnknownCode::Close(value))
  }
}

impl StatusCode {
  /// Every registered code, in registry order.
  pub const ALL: [Self; 17] = [
    Self::Ok,
    Self::Cancelled,
    Self::Unknown,
    Self::InvalidArgument,
    Self::DeadlineExceeded,
    Self::NotFound,
    Self::AlreadyExists,
    Self::PermissionDenied,
    Self::ResourceExhausted,
    Self::FailedPrecondition,
    Self::Aborted,
    Self::OutOfRange,
    Self::Unimplemented,
    Self::Internal,
    Self::Unavailable,
    Self::DataLoss,
    Self::Unauthenticated,
  ];

  /// Maps a received number to a code, never failing: an unknown number becomes
  /// [`StatusCode::Unknown`], so codes added by later drafts do not break older receivers (§15).
  pub fn from_u16_lossy(value: u16) -> Self {
    Self::try_from(value).unwrap_or(Self::Unknown)
  }

  /// [`from_u16_lossy`](Self::from_u16_lossy) for the `code` field of a frame, which holds any
  /// varint: a number above `u16::MAX` is unknown too.
  #[must_use]
  pub fn from_u64_lossy(value: u64) -> Self {
    u16::try_from(value).map_or(Self::Unknown, Self::from_u16_lossy)
  }
}

impl From<StatusCode> for u16 {
  fn from(code: StatusCode) -> Self {
    code as u16
  }
}

impl From<StatusCode> for u64 {
  fn from(code: StatusCode) -> Self {
    Self::from(u16::from(code))
  }
}

impl TryFrom<u16> for StatusCode {
  type Error = UnknownCode;

  fn try_from(value: u16) -> Result<Self, Self::Error> {
    Self::ALL
      .into_iter()
      .find(|code| u16::from(*code) == value)
      .ok_or(UnknownCode::Status(value))
  }
}

impl UnsubscribeReason {
  /// Every registered reason, in registry order.
  pub const ALL: [Self; 4] = [
    Self::Normal,
    Self::PermissionRevoked,
    Self::ResubscribeRequired,
    Self::ChannelClosed,
  ];

  /// Maps a received number to a code, never failing: an unknown number becomes
  /// [`UnsubscribeReason::ResubscribeRequired`], so codes added by later drafts do not break older receivers (§15).
  pub fn from_u16_lossy(value: u16) -> Self {
    Self::try_from(value).unwrap_or(Self::ResubscribeRequired)
  }
}

impl From<UnsubscribeReason> for u16 {
  fn from(reason: UnsubscribeReason) -> Self {
    reason as u16
  }
}

impl TryFrom<u16> for UnsubscribeReason {
  type Error = UnknownCode;

  fn try_from(value: u16) -> Result<Self, Self::Error> {
    Self::ALL
      .into_iter()
      .find(|reason| u16::from(*reason) == value)
      .ok_or(UnknownCode::UnsubscribeReason(value))
  }
}

impl PresenceKind {
  /// Every registered kind, in registry order.
  pub const ALL: [Self; 4] = [Self::Snapshot, Self::Join, Self::Leave, Self::Update];
}

impl From<PresenceKind> for u16 {
  fn from(kind: PresenceKind) -> Self {
    kind as u16
  }
}

impl TryFrom<u16> for PresenceKind {
  type Error = UnknownCode;

  fn try_from(value: u16) -> Result<Self, Self::Error> {
    Self::ALL
      .into_iter()
      .find(|kind| u16::from(*kind) == value)
      .ok_or(UnknownCode::PresenceKind(value))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::fmt::Debug;

  const CLOSE_CODES: [(u16, CloseCode); 14] = [
    (0, CloseCode::Normal),
    (1, CloseCode::ProtocolError),
    (2, CloseCode::UnsupportedVersion),
    (3, CloseCode::Unauthenticated),
    (4, CloseCode::Forbidden),
    (5, CloseCode::IdleTimeout),
    (6, CloseCode::SlowConsumer),
    (7, CloseCode::GoingAway),
    (8, CloseCode::Internal),
    (9, CloseCode::FrameTooLarge),
    (10, CloseCode::LimitExceeded),
    (11, CloseCode::ResumeFailed),
    (12, CloseCode::HandshakeTimeout),
    (13, CloseCode::ContractMismatch),
  ];

  const STATUS_CODES: [(u16, StatusCode); 17] = [
    (0, StatusCode::Ok),
    (1, StatusCode::Cancelled),
    (2, StatusCode::Unknown),
    (3, StatusCode::InvalidArgument),
    (4, StatusCode::DeadlineExceeded),
    (5, StatusCode::NotFound),
    (6, StatusCode::AlreadyExists),
    (7, StatusCode::PermissionDenied),
    (8, StatusCode::ResourceExhausted),
    (9, StatusCode::FailedPrecondition),
    (10, StatusCode::Aborted),
    (11, StatusCode::OutOfRange),
    (12, StatusCode::Unimplemented),
    (13, StatusCode::Internal),
    (14, StatusCode::Unavailable),
    (15, StatusCode::DataLoss),
    (16, StatusCode::Unauthenticated),
  ];

  const UNSUBSCRIBE_REASONS: [(u16, UnsubscribeReason); 4] = [
    (0, UnsubscribeReason::Normal),
    (1, UnsubscribeReason::PermissionRevoked),
    (2, UnsubscribeReason::ResubscribeRequired),
    (3, UnsubscribeReason::ChannelClosed),
  ];

  const PRESENCE_KINDS: [(u16, PresenceKind); 4] = [
    (0, PresenceKind::Snapshot),
    (1, PresenceKind::Join),
    (2, PresenceKind::Leave),
    (3, PresenceKind::Update),
  ];

  fn registered<T: Copy>(table: &[(u16, T)], code: u16) -> Option<T> {
    table.iter().find(|(number, _)| *number == code).map(|&(_, value)| value)
  }

  fn assert_converts_to_numbers<T>(table: &[(u16, T)])
  where
    T: Copy + Debug,
    u16: From<T>,
  {
    for &(number, value) in table {
      assert_eq!(u16::from(value), number, "{value:?} should be {number}");
    }
  }

  fn assert_parses_strictly<T>(table: &[(u16, T)], unknown: fn(u16) -> UnknownCode)
  where
    T: Copy + Debug + PartialEq + TryFrom<u16, Error = UnknownCode>,
  {
    for code in 0..=u16::MAX {
      let expected = registered(table, code).ok_or(unknown(code));
      assert_eq!(T::try_from(code), expected, "code {code}");
    }
  }

  fn assert_parses_leniently<T>(table: &[(u16, T)], lossy: fn(u16) -> T, fallback: T)
  where
    T: Copy + Debug + PartialEq,
  {
    for code in 0..=u16::MAX {
      let expected = registered(table, code).unwrap_or(fallback);
      assert_eq!(lossy(code), expected, "code {code}");
    }
  }

  fn assert_converts_to_frame_fields<T>(table: &[(u16, T)])
  where
    T: Copy + Debug,
    u64: From<T>,
  {
    for &(number, value) in table {
      assert_eq!(u16::try_from(u64::from(value)), Ok(number), "{value:?} should be {number}");
    }
  }

  fn assert_lists_in_registry_order<T>(all: &[T], table: &[(u16, T)])
  where
    T: Copy + Debug + PartialEq,
  {
    let registered: Vec<T> = table.iter().map(|&(_, value)| value).collect();
    assert_eq!(all, registered.as_slice());
  }

  #[test]
  fn lists_every_close_code_in_registry_order() {
    assert_lists_in_registry_order(&CloseCode::ALL, &CLOSE_CODES);
  }

  #[test]
  fn lists_every_status_code_in_registry_order() {
    assert_lists_in_registry_order(&StatusCode::ALL, &STATUS_CODES);
  }

  #[test]
  fn lists_every_unsubscribe_reason_in_registry_order() {
    assert_lists_in_registry_order(&UnsubscribeReason::ALL, &UNSUBSCRIBE_REASONS);
  }

  #[test]
  fn lists_every_presence_kind_in_registry_order() {
    assert_lists_in_registry_order(&PresenceKind::ALL, &PRESENCE_KINDS);
  }

  #[test]
  fn converts_close_codes_to_numbers() {
    assert_converts_to_numbers(&CLOSE_CODES);
    assert_converts_to_frame_fields(&CLOSE_CODES);
  }

  #[test]
  fn converts_status_codes_to_numbers() {
    assert_converts_to_numbers(&STATUS_CODES);
    assert_converts_to_frame_fields(&STATUS_CODES);
  }

  #[test]
  fn converts_unsubscribe_reasons_to_numbers() {
    assert_converts_to_numbers(&UNSUBSCRIBE_REASONS);
  }

  #[test]
  fn converts_presence_kinds_to_numbers() {
    assert_converts_to_numbers(&PRESENCE_KINDS);
  }

  #[test]
  fn parses_close_codes_strictly() {
    assert_parses_strictly(&CLOSE_CODES, UnknownCode::Close);
  }

  #[test]
  fn parses_status_codes_strictly() {
    assert_parses_strictly(&STATUS_CODES, UnknownCode::Status);
  }

  #[test]
  fn parses_unsubscribe_reasons_strictly() {
    assert_parses_strictly(&UNSUBSCRIBE_REASONS, UnknownCode::UnsubscribeReason);
  }

  #[test]
  fn parses_presence_kinds_strictly() {
    assert_parses_strictly(&PRESENCE_KINDS, UnknownCode::PresenceKind);
  }

  #[test]
  fn rejects_the_first_unregistered_number() {
    assert_eq!(CloseCode::try_from(14), Err(UnknownCode::Close(14)));
    assert_eq!(StatusCode::try_from(17), Err(UnknownCode::Status(17)));
    assert_eq!(UnsubscribeReason::try_from(4), Err(UnknownCode::UnsubscribeReason(4)));
    assert_eq!(PresenceKind::try_from(4), Err(UnknownCode::PresenceKind(4)));
  }

  #[test]
  fn maps_unknown_close_codes_to_internal() {
    assert_parses_leniently(&CLOSE_CODES, CloseCode::from_u16_lossy, CloseCode::Internal);
  }

  #[test]
  fn maps_unknown_status_codes_to_unknown() {
    assert_parses_leniently(&STATUS_CODES, StatusCode::from_u16_lossy, StatusCode::Unknown);
  }

  #[test]
  fn maps_frame_code_fields_above_u16_like_unknown_numbers() {
    for value in [0, 13, 14, u64::from(u16::MAX), 1 << 16, u64::MAX] {
      let narrow = u16::try_from(value).unwrap_or(u16::MAX);
      assert_eq!(CloseCode::from_u64_lossy(value), CloseCode::from_u16_lossy(narrow), "{value}");
      assert_eq!(
        StatusCode::from_u64_lossy(value),
        StatusCode::from_u16_lossy(narrow),
        "{value}"
      );
    }
    assert_eq!(CloseCode::from_u64_lossy(1 << 16), CloseCode::Internal);
    assert_eq!(StatusCode::from_u64_lossy(1 << 16), StatusCode::Unknown);
  }

  #[test]
  fn maps_unknown_unsubscribe_reasons_to_resubscribe_required() {
    assert_parses_leniently(
      &UNSUBSCRIBE_REASONS,
      UnsubscribeReason::from_u16_lossy,
      UnsubscribeReason::ResubscribeRequired,
    );
  }

  #[test]
  fn keeps_unauthenticated_apart_in_each_registry() {
    assert_eq!(u16::from(CloseCode::Unauthenticated), 3);
    assert_eq!(u16::from(StatusCode::Unauthenticated), 16);
    assert_eq!(StatusCode::try_from(3), Ok(StatusCode::InvalidArgument));
    assert_eq!(CloseCode::try_from(16), Err(UnknownCode::Close(16)));
  }

  #[test]
  fn names_the_registry_in_error_messages() {
    assert_eq!(UnknownCode::Close(14).to_string(), "unknown close code 14");
    assert_eq!(UnknownCode::Status(17).to_string(), "unknown status code 17");
    assert_eq!(UnknownCode::UnsubscribeReason(4).to_string(), "unknown unsubscribe reason 4");
    assert_eq!(UnknownCode::PresenceKind(4).to_string(), "unknown presence kind 4");
  }
}
