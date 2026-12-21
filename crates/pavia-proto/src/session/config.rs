//! Session settings (§7.2, §16): what the application chooses, and the validated form a session
//! is built from.

use std::time::Duration;

use thiserror::Error;

use crate::contract::{ContractPolicy, Fingerprint};
use crate::data::{Codec, DataLimits, decoded_budget, frame_text_cost};
use crate::frame::{Limits, ServerLimits};

use crate::wire::envelope::{self, DEFAULT_MAX_FRAME};
use crate::wire::header::HeaderLimits;

/// The `max_calls` a peer accepts when it advertises no limit, and the server's default
/// for both `max_calls` and `max_server_calls` (§16).
pub(super) const DEFAULT_MAX_CALLS: u64 = 100;
/// The `window` a peer that advertises none grants, and this server's default (§16).
pub(super) const DEFAULT_WINDOW: u64 = 256 << 10;

/// Session settings chosen by the application. [`Config::validate`] turns them into the
/// [`ValidConfig`] a session is built from, so a WELCOME never advertises a value the spec
/// forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
  /// How long the handshake may take, from transport accept until WELCOME, REJECT or CLOSE is sent
  /// (§7.1). Default 10 s. Before the upgrade, the endpoint reads no new HTTP request
  /// after this deadline and ends a blocked 101 write at it.
  pub handshake_timeout: Duration,
  /// The protocol major versions this server speaks. Default `[1]`.
  pub versions: Vec<u64>,
  /// The data-section codecs this server supports, in its order of preference. Default
  /// `[Codec::Cbor]`; add [`Codec::Json`] to offer `json` too.
  pub codecs: Vec<Codec>,
  /// WELCOME `hb`, the heartbeat interval (§7.4). Default 15 s.
  pub heartbeat: Duration,
  /// WELCOME `idle`, the idle timeout (§7.4). Default 45 s.
  pub idle_timeout: Duration,
  /// How long a WebSocket write may take after WELCOME and how long a sender waits for room
  /// in a session's command or call queue (§4.3, §13.5). Default 5 s. This setting is local to the server.
  /// Until the WebSocket takes over, each HTTP response write gets this grace period from
  /// its first blocked write. The handshake deadline also caps the 101 response.
  /// Inbound pauses (§4.3, #42) and the outbound queue (§13.5, #105) will use the same grace period.
  ///
  /// Once the send buffer fills, the peer must read at least the message size divided by the
  /// grace per second. At the default, a 1 MiB message requires about 1.68 Mbit/s and a message
  /// twice the largest allowed `max_frame` (2^31 bytes) requires about 6.87 Gbit/s.
  pub slow_consumer_grace: Duration,
  /// Deadline for a unary call from the client that carries none (§8.6). Defaults to `None`,
  /// so the call gets [`Self::max_deadline`] alone. The maximum also clamps this default.
  pub default_deadline: Option<Duration>,
  /// Maximum time from receipt of a unary client call, even when neither the client nor
  /// [`Self::default_deadline`] sets a deadline. Defaults to 60 seconds. Set this to `None`
  /// to allow calls without a deadline. Explicit deadlines still stop at [`Self::MAX_DURATION`].
  pub max_deadline: Option<Duration>,
  /// WELCOME `max_calls`: concurrent calls the client may open. Default 100.
  pub max_calls: u64,
  /// Maximum concurrent server calls per session. The lower of this limit and the client's
  /// HELLO `max_calls` applies (§6.5). Default 100.
  /// This limit is local to the server and never sent to the client.
  pub max_server_calls: u64,
  /// How many notifications may wait behind the one being authorized or handled (§9.1).
  /// Default 1,000. Exceeding this local limit closes the session with LIMIT_EXCEEDED (§14).
  pub max_pending_notifications: usize,
  /// How many bytes of notifications may wait per session. Default 4 MiB. Each counts 256 bytes
  /// plus its method name, encoded data and metadata names and values, with another 64 bytes per
  /// metadata entry. Text counts in UTF-8 bytes. Arguments are decoded when their turn starts.
  /// The first waiter fits at any positive limit. From the second waiter on, exceeding this
  /// local limit closes the session with LIMIT_EXCEEDED (§14).
  pub max_pending_notify_bytes: usize,
  /// WELCOME `max_frame`: the largest frame payload this server accepts, in bytes, at least
  /// 64 KiB (§4.1). Default 1 MiB.
  pub max_frame: u64,
  /// WELCOME `max_subs`: concurrent channel subscriptions per session. Default 256.
  pub max_subs: u64,
  /// WELCOME `max_dgram`: the largest datagram payload, in bytes. Default 1,100.
  pub max_dgram: u64,
  /// WELCOME `window`: the initial per-stream WebSocket credit, in bytes, at least 64 KiB
  /// (§4.1). Default 256 KiB. It may be smaller than `max_frame` (§6.4).
  pub window: u64,
  /// The longest header this server reads from the client, in bytes (§5.4.1, §16). Default
  /// 16 KiB, which is also the floor: a server may raise it, never lower it, since a client
  /// assumes every peer takes the default. What the server sends stays within the default. A
  /// header travels inside a frame, so no header longer than `max_frame` (64 KiB before WELCOME,
  /// §4.1) arrives, whatever this allows.
  pub max_header: usize,
  /// How deep arrays and maps may nest in a header or a data section from the client, one limit
  /// for both (§5.4.1, §12.3, §16), and how many tags a `cbor` data section may hold on the path
  /// from its root to any item ([`DataLimits`]). Default 16, which is also the floor, as for
  /// [`max_header`](Self::max_header), and at most [`Config::DEPTH_CEILING`], 127: decoding,
  /// checking and dropping a value recurse once per level and up to once per tag on a path, and
  /// 127 of each fit a 2 MiB thread stack, the default of a Rust thread and of a tokio worker. What
  /// the server sends stays within the default.
  pub max_depth: usize,
  /// How many bytes a data section from the client may decode to: the sum, over every value in it,
  /// of the protocol's 32 bytes and the bytes of its text or byte string, with the slots an array
  /// or map reserves counted as values (§12.3, §14, [`DataLimits::max_decoded`]). `None`, the
  /// default, is 8 × [`max_frame`](Self::max_frame), 8 MiB at the default `max_frame`, and follows
  /// it when it is raised; `Some(bytes)` sets it,
  /// at least what a string of `max_frame` less one bytes decodes to, so that any string a frame
  /// can carry decodes. A local setting: no handshake field advertises it.
  pub max_decoded: Option<usize>,
  /// The ERROR `msg` sent for an unexpected handler failure, whose own text may hold SQL, paths
  /// or hostnames (§8.4, §14). Default `"internal error"`, at most
  /// [`Config::MAX_INTERNAL_ERROR_MESSAGE`] bytes.
  pub internal_error_message: String,
  /// Development mode: send an unexpected failure's own text as the ERROR `msg` instead of
  /// [`internal_error_message`](Self::internal_error_message), cut to
  /// [`Config::MAX_INTERNAL_ERROR_MESSAGE`] bytes. Off by default; never in production.
  pub disclose_internal_errors: bool,
  /// The fingerprint of the contract this server runs, sent in WELCOME (§7.2, §12.5). Without
  /// one, WELCOME omits it and no HELLO fingerprint is ever a mismatch. Default none.
  pub contract: Option<Fingerprint>,
  /// What to do when a HELLO's fingerprint differs from [`contract`](Self::contract) or is
  /// missing. Default [`ContractPolicy::Warn`].
  pub contract_policy: ContractPolicy,
}

impl Default for Config {
  fn default() -> Self {
    let header = HeaderLimits::default();
    Self {
      handshake_timeout: Duration::from_secs(10),
      versions: vec![1],
      codecs: vec![Codec::Cbor],
      heartbeat: Duration::from_secs(15),
      idle_timeout: Duration::from_secs(45),
      slow_consumer_grace: Duration::from_secs(5),
      default_deadline: None,
      max_deadline: Some(Duration::from_secs(60)),
      max_calls: DEFAULT_MAX_CALLS,
      max_server_calls: DEFAULT_MAX_CALLS,
      max_pending_notifications: 1_000,
      max_pending_notify_bytes: 4 * 1024 * 1024,
      max_frame: DEFAULT_MAX_FRAME,
      max_subs: 256,
      max_dgram: 1_100,
      window: DEFAULT_WINDOW,
      max_header: header.max_size,
      max_depth: header.max_depth,
      max_decoded: None,
      internal_error_message: "internal error".to_owned(),
      disclose_internal_errors: false,
      contract: None,
      contract_policy: ContractPolicy::Warn,
    }
  }
}

impl Config {
  /// The longest duration a setting may have: 2^31 − 1 ms, about 24.8 days, the largest delay a
  /// browser timer accepts. A longer `hb` or `idle` in WELCOME would make a browser client's timer
  /// fire at once.
  pub const MAX_DURATION: Duration = Duration::from_millis(2_147_483_647);

  /// The longest `internal_error_message`, in bytes, and the length the error text sent in
  /// development mode is cut to. An ERROR with it stays far below the 16 KiB header limit
  /// (§5.4.1).
  pub const MAX_INTERNAL_ERROR_MESSAGE: usize = 1024;

  /// The highest [`max_depth`](Self::max_depth) a server may configure: a data section at this
  /// limit, 127 arrays and maps and 127 tags along one path, decodes and drops within a 2 MiB
  /// thread stack, and deeper input would recurse past it. It is also the deepest `json` data
  /// section the `json` decoder reads at all: it refuses a 128th level as malformed input, not as
  /// [`DecodeError::TooDeep`](crate::data::DecodeError::TooDeep).
  pub const DEPTH_CEILING: usize = crate::data::DEPTH_CEILING;

  /// Checks every setting: every duration from 1 ms to [`Self::MAX_DURATION`], `idle_timeout`
  /// longer than `heartbeat` in whole milliseconds, no zero limit, no empty version or codec list,
  /// an `internal_error_message` of 1 to [`Self::MAX_INTERNAL_ERROR_MESSAGE`] bytes (§8.4),
  /// `max_frame` and `window` at or above the 64 KiB floor (§4.1, §16), and `max_header` and
  /// `max_depth` at or above their defaults (§5.4.1, §16), `max_depth` at most
  /// [`Self::DEPTH_CEILING`], and a `max_decoded` that is unset or holds one string of `max_frame`
  /// less one bytes.
  ///
  /// ```
  /// use pavia_proto::session::{Config, ConfigError};
  ///
  /// let mut config = Config::default();
  /// config.window = 65_535;
  /// assert_eq!(config.validate().err(), Some(ConfigError::BelowFloor("window")));
  /// ```
  ///
  /// # Errors
  ///
  /// The first [`ConfigError`] found, naming the setting.
  pub fn validate(self) -> Result<ValidConfig, ConfigError> {
    let durations = [
      ("handshake_timeout", Some(self.handshake_timeout)),
      ("heartbeat", Some(self.heartbeat)),
      ("idle_timeout", Some(self.idle_timeout)),
      ("slow_consumer_grace", Some(self.slow_consumer_grace)),
      ("default_deadline", self.default_deadline),
      ("max_deadline", self.max_deadline),
    ];
    let mut durations = durations
      .into_iter()
      .filter_map(|(name, duration)| duration.map(|d| (name, millis(d))));
    if let Some((name, _)) = durations.clone().find(|(_, ms)| *ms == 0) {
      return Err(ConfigError::TooShort(name));
    }
    if let Some((name, _)) = durations.find(|(_, ms)| *ms > millis(Self::MAX_DURATION)) {
      return Err(ConfigError::TooLong(name));
    }
    if millis(self.idle_timeout) <= millis(self.heartbeat) {
      return Err(ConfigError::IdleNotAboveHeartbeat);
    }
    let counts = [
      ("max_calls", self.max_calls),
      ("max_server_calls", self.max_server_calls),
      ("max_subs", self.max_subs),
      ("max_dgram", self.max_dgram),
    ];
    if let Some((name, _)) = counts.iter().find(|(_, count)| *count == 0) {
      return Err(ConfigError::Zero(name));
    }
    let pending = [
      ("max_pending_notifications", self.max_pending_notifications),
      ("max_pending_notify_bytes", self.max_pending_notify_bytes),
    ];
    if let Some((name, _)) = pending.iter().find(|(_, value)| *value == 0) {
      return Err(ConfigError::Zero(name));
    }
    let floored = [("max_frame", self.max_frame), ("window", self.window)];
    if let Some((name, _)) = floored.iter().find(|(_, bytes)| *bytes < Limits::FLOOR) {
      return Err(ConfigError::BelowFloor(name));
    }
    let defaults = Self::default();
    let raised = [
      ("max_header", self.max_header, defaults.max_header),
      ("max_depth", self.max_depth, defaults.max_depth),
    ];
    if let Some(&(setting, _, floor)) = raised.iter().find(|(_, value, floor)| value < floor) {
      return Err(ConfigError::BelowDefault { setting, floor });
    }
    let capped = [
      ("max_frame", self.max_frame, Limits::MAX_FRAME),
      ("window", self.window, Limits::MAX_WINDOW),
    ];
    if let Some(&(setting, _, ceiling)) = capped.iter().find(|(_, value, ceiling)| value > ceiling) {
      return Err(ConfigError::AboveCeiling {
        setting,
        ceiling: usize::try_from(ceiling).expect("both ceilings fit a 32-bit usize"),
      });
    }
    if self.max_depth > Self::DEPTH_CEILING {
      return Err(ConfigError::AboveCeiling {
        setting: "max_depth",
        ceiling: Self::DEPTH_CEILING,
      });
    }
    if let Some(max_decoded) = self.max_decoded {
      let floor = frame_text_cost(self.max_frame);
      if max_decoded < floor {
        return Err(ConfigError::BelowFrame {
          setting: "max_decoded",
          floor,
        });
      }
    }
    if self.versions.is_empty() {
      return Err(ConfigError::Empty("versions"));
    }
    if self.codecs.is_empty() {
      return Err(ConfigError::Empty("codecs"));
    }
    if self.internal_error_message.is_empty() {
      return Err(ConfigError::Empty("internal_error_message"));
    }
    if self.internal_error_message.len() > Self::MAX_INTERNAL_ERROR_MESSAGE {
      return Err(ConfigError::TooLarge("internal_error_message"));
    }
    Ok(ValidConfig(self))
  }
}

/// A [`Config`] that passed [`Config::validate`]. Its default is the default [`Config`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidConfig(pub(super) Config);

impl ValidConfig {
  /// The number of notifications that may wait ([`Config::max_pending_notifications`]).
  #[must_use]
  pub const fn max_pending_notifications(&self) -> usize {
    self.0.max_pending_notifications
  }

  /// The byte budget for waiting notifications ([`Config::max_pending_notify_bytes`]).
  #[must_use]
  pub const fn max_pending_notify_bytes(&self) -> usize {
    self.0.max_pending_notify_bytes
  }

  /// The largest WebSocket message the session accepts, `2 × max_frame` bytes (§4.3). The
  /// transport must refuse a longer message before buffering it and report
  /// [`Input::MessageTooLarge`](super::Input::MessageTooLarge).
  #[must_use]
  pub fn max_message(&self) -> u64 {
    envelope::message_limit(self.0.max_frame)
  }

  /// The ERROR `msg` for an unexpected handler failure outside development mode.
  #[must_use]
  pub fn internal_error_message(&self) -> &str {
    &self.0.internal_error_message
  }

  /// Whether an unexpected failure's own text goes into the ERROR `msg` (development mode).
  #[must_use]
  pub const fn disclose_internal_errors(&self) -> bool {
    self.0.disclose_internal_errors
  }

  /// The grace period for a slow consumer (§13.5).
  #[must_use]
  pub const fn slow_consumer_grace(&self) -> Duration {
    self.0.slow_consumer_grace
  }

  /// How long the handshake may take from transport accept (§7.1).
  #[must_use]
  pub const fn handshake_timeout(&self) -> Duration {
    self.0.handshake_timeout
  }

  /// The data-section codecs this server offers, in its order of preference.
  #[must_use]
  pub fn codecs(&self) -> &[Codec] {
    &self.0.codecs
  }

  /// The limits this session decodes the client's data sections with: `max_depth`, and
  /// `max_decoded`, which is 8 × `max_frame` when the setting is unset.
  #[must_use]
  pub fn data_limits(&self) -> DataLimits {
    DataLimits {
      max_depth: self.0.max_depth,
      max_decoded: self.0.max_decoded.unwrap_or_else(|| decoded_budget(self.0.max_frame)),
    }
  }

  /// The contract fingerprint sent in WELCOME, if configured (§7.2, §12.5).
  #[must_use]
  pub const fn contract(&self) -> Option<Fingerprint> {
    self.0.contract
  }

  pub(super) const fn header_limits(&self) -> HeaderLimits {
    HeaderLimits {
      max_size: self.0.max_header,
      max_depth: self.0.max_depth,
    }
  }

  pub(super) fn limits(&self) -> ServerLimits {
    ServerLimits {
      max_calls: self.0.max_calls,
      max_frame: self.0.max_frame,
      max_subs: self.0.max_subs,
      max_dgram: self.0.max_dgram,
      window: Some(self.0.window),
    }
  }

  pub(super) fn call_deadline(&self, requested: Option<u64>) -> Option<Duration> {
    let maximum = self.0.max_deadline;
    requested
      .map(Duration::from_millis)
      .or(self.0.default_deadline)
      .map(|duration| duration.min(maximum.unwrap_or(Config::MAX_DURATION)))
      .or(maximum)
  }

  pub(super) fn heartbeat_ms(&self) -> u64 {
    millis(self.0.heartbeat)
  }

  pub(super) fn idle_ms(&self) -> u64 {
    millis(self.0.idle_timeout)
  }
}

/// A [`Config`] setting the spec does not allow, or one this version does not support yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ConfigError {
  /// A duration under 1 ms; WELCOME carries durations in whole milliseconds.
  #[error("{0} must be at least 1 ms")]
  TooShort(&'static str),
  /// A duration above [`Config::MAX_DURATION`].
  #[error("{0} must be at most {max} ms", max = Config::MAX_DURATION.as_millis())]
  TooLong(&'static str),
  /// An `idle_timeout` no longer than `heartbeat` in whole milliseconds, as WELCOME carries them,
  /// so a quiet but healthy peer would time out before the next PING is due (§7.4).
  #[error("idle_timeout must be longer than heartbeat")]
  IdleNotAboveHeartbeat,
  /// A zero limit.
  #[error("{0} must not be zero")]
  Zero(&'static str),
  /// `max_frame` or `window` below the 64 KiB floor, [`Limits::FLOOR`] (§4.1).
  #[error("{0} must be at least {floor} bytes", floor = Limits::FLOOR)]
  BelowFloor(&'static str),
  /// `max_header` or `max_depth` below its protocol default, which every client assumes a peer
  /// takes (§5.4.1, §16).
  #[error("{setting} must be at least {floor}, the protocol default")]
  BelowDefault {
    /// The setting.
    setting: &'static str,
    /// Its default, the lowest value allowed.
    floor: usize,
  },
  /// `max_depth` above [`Config::DEPTH_CEILING`], deeper than the decoders can recurse on a
  /// 2 MiB thread stack; `window` above [`Limits::MAX_WINDOW`] or `max_frame` above
  /// [`Limits::MAX_FRAME`] (§6.4, §7.2).
  #[error("{setting} must be at most {ceiling}")]
  AboveCeiling {
    /// The setting.
    setting: &'static str,
    /// The highest value allowed.
    ceiling: usize,
  },
  /// `max_decoded` below what a data section of `max_frame` bytes of text decodes to: a string
  /// the frame carries would not decode.
  #[error("{setting} must be at least {floor} bytes, what decoding one frame of text takes")]
  BelowFrame {
    /// The setting.
    setting: &'static str,
    /// The least it may be: `max_frame` less one byte, plus one decoded value.
    floor: usize,
  },
  /// No protocol version, no codec, or an empty `internal_error_message`.
  #[error("{0} must not be empty")]
  Empty(&'static str),
  /// An `internal_error_message` above [`Config::MAX_INTERNAL_ERROR_MESSAGE`] bytes.
  #[error("{0} must be at most {max} bytes", max = Config::MAX_INTERNAL_ERROR_MESSAGE)]
  TooLarge(&'static str),
}

pub(super) fn millis(duration: Duration) -> u64 {
  u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
