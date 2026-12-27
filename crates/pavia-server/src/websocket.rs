//! The WebSocket binding (§4.3): an HTTP/1.1 upgrade on the endpoint path that selects the
//! `pavia.1` subprotocol, then one task per transport that moves whole binary messages.
//!
//! The driver never looks inside a message. The session applies the `WsFrame` envelope (§5.4) to
//! incoming binary messages and hands [`Transport::send`] messages it already built.
//!
//! ```text
//!  {path}/.well-known/pavia/contract, publication disabled          ──▶ 404
//!  GET or HEAD on the published contract path                       ──▶ 200, JSON and ETag
//!  matching If-None-Match on the published contract path            ──▶ 304, ETag
//!  other methods on the published contract path                     ──▶ 405, Allow: GET, HEAD
//!  request on {path} with Early-Data                                ──▶ 425
//!  HTTP/2 or HTTP/3 on {path}, any method except CONNECT            ──▶ 405, Allow: CONNECT
//!  HTTP/1.1 upgrade with a disallowed or repeated Origin            ──▶ 403, Connection: close
//!  HTTP/2 or HTTP/3 CONNECT with a disallowed or repeated Origin    ──▶ 403
//!  otherwise valid upgrade above the 64 KiB header limit            ──▶ 431
//!  valid upgrade without a server upgrade handle                    ──▶ 500
//!  GET {path}, Upgrade: websocket, Sec-WebSocket-Protocol: pavia.1  ──▶ 101, pavia.1 echoed
//!  GET {path}, upgrade without pavia.1                              ──▶ 400
//!  {path}, no upgrade, HTTP/1.0, or HTTP/2 or HTTP/3 CONNECT        ──▶ 426, Upgrade: websocket
//!  any other path                                                   ──▶ 404
//! ```

use std::convert::Infallible;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::{Body, Frame, SizeHint};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper::{Method, Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use pavia_contract::manifest::{Manifest, ManifestError};
use pavia_proto::contract::Fingerprint;
use pavia_proto::registry::CloseCode;
use pavia_proto::session::ValidConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::time::{Instant, Sleep, sleep_until};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::CapacityError;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as WsCloseCode;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};

use crate::auth::{Authenticator, Authorizer, RequestContext, headers_fit};
use crate::methods::EndpointContext;
use crate::origin::AllowedOrigins;
use crate::service::Services;
use crate::sessions::{DEFAULT_MAX_GROUPS, Registry};

/// The WebSocket subprotocol of framing version 1 (§4.3).
pub const SUBPROTOCOL: &str = "pavia.1";

const CONTRACT_PATH: &str = "/.well-known/pavia/contract";
const EARLY_DATA: HeaderName = HeaderName::from_static("early-data");
const WEBSOCKET_VERSION: &str = "13";
const CLOSE_CODE_OFFSET: u16 = 4000;
const MAX_CLOSE_REASON: usize = 123;
/// Total time for a closing session's final messages and WebSocket close.
pub(crate) const CLOSE_FLUSH: Duration = Duration::from_secs(1);
const LINGER: Duration = Duration::from_secs(1);

#[derive(Clone, PartialEq, Eq)]
struct Published {
  body: Bytes,
  etag: HeaderValue,
}

impl fmt::Debug for Published {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Published")
      .field("etag", &self.etag)
      .field("bytes", &self.body.len())
      .finish()
  }
}

/// Why the endpoint cannot publish a manifest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PublishError {
  /// The manifest is invalid or too large to render.
  #[error("{}", crate::manifest::lines(.0))]
  Manifest(Vec<ManifestError>),
  /// The published contract would differ from the one announced in WELCOME.
  #[error("manifest fingerprint {published} differs from the configured fingerprint {configured}")]
  Mismatch {
    /// The fingerprint configured for the session.
    configured: Fingerprint,
    /// The fingerprint of the supplied manifest.
    published: Fingerprint,
  },
}

/// Where the endpoint listens.
///
/// Contract publication is off by default. With [`Config::with_manifest`], anyone who can
/// reach the endpoint can read the manifest and its documentation.
///
/// [`Endpoint::serving`] uses one [`ValidConfig`] for the transport's message cap
/// and the session's limits. Only [`Config::new`] sets that configuration.
///
/// ```compile_fail,E0616
/// use pavia_proto::session::ValidConfig;
/// use pavia_server::websocket::Config;
///
/// let mut config = Config::new("/rt", &ValidConfig::default());
/// config.session = ValidConfig::default();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Config {
  /// The endpoint path, for example `/rt` (§3).
  pub path: String,
  /// How long a connection may take to send the request head before it is dropped, so a client
  /// that stalls before the upgrade holds no socket for long (§14). Default 10 s.
  ///
  /// This is an HTTP bound, separate from the session's handshake timeout: before the upgrade
  /// there is no WebSocket to carry CLOSE HANDSHAKE_TIMEOUT, so hyper drops the connection. The
  /// handshake deadline still counts from accept ([`Transport::accepted`]), so time spent here
  /// comes out of it; keep this at or below the handshake timeout.
  pub header_read_timeout: Duration,
  /// Maximum distinct groups per session on an [endpoint](Endpoint::serving).
  /// Defaults to [`DEFAULT_MAX_GROUPS`]. Zero disables group joins.
  pub max_groups: usize,
  /// The configuration of the sessions on this endpoint, read with [`Config::session`].
  session: ValidConfig,
  /// The contract published by [`Config::with_manifest`].
  published: Option<Published>,
  /// The policy set by [`Config::with_origins`]. By default it denies every present Origin.
  origins: AllowedOrigins,
}

impl Config {
  /// An endpoint on `path` whose sessions are built from `session`.
  #[must_use]
  pub fn new(path: impl Into<String>, session: &ValidConfig) -> Self {
    Self {
      path: path.into(),
      header_read_timeout: Duration::from_secs(10),
      max_groups: DEFAULT_MAX_GROUPS,
      session: session.clone(),
      published: None,
      origins: AllowedOrigins::default(),
    }
  }

  /// Sets the browser origins allowed to upgrade on this endpoint (§4.1).
  /// By default every upgrade carrying Origin is refused. Requests without
  /// Origin bypass the check. Keep all Origin fields intact through proxies.
  #[must_use]
  pub fn with_origins(mut self, origins: AllowedOrigins) -> Self {
    self.origins = origins;
    self
  }

  /// Publishes `manifest` as JSON at `{path}/.well-known/pavia/contract` (§12.6).
  /// The endpoint renders it once. The ETag is the contract fingerprint, which leaves out docs
  /// and the contract name, so a change to those alone keeps the tag and a client that
  /// revalidates keeps its cached docs.
  ///
  /// Publication is off by default. When enabled, the endpoint answers this path before
  /// the WebSocket upgrade and before running the authenticator. Anyone who can reach the
  /// endpoint can read the manifest, including every `docs` string. To keep it private,
  /// leave publication off or restrict the path at a reverse proxy.
  ///
  /// # Errors
  ///
  /// [`PublishError::Manifest`] if the manifest is invalid or too large to render.
  /// [`PublishError::Mismatch`] if [`ValidConfig::contract`] specifies a different fingerprint.
  pub fn with_manifest(mut self, manifest: &Manifest) -> Result<Self, PublishError> {
    let body = manifest.render().map_err(PublishError::Manifest)?;
    let published = Fingerprint::new(manifest.fingerprint().map_err(PublishError::Manifest)?);
    if let Some(configured) = self.session.contract()
      && configured != published
    {
      return Err(PublishError::Mismatch { configured, published });
    }
    let etag = HeaderValue::from_str(&format!("\"{published}\"")).expect("a quoted hex fingerprint is a valid header value");
    self.published = Some(Published {
      body: Bytes::from(body),
      etag,
    });
    Ok(self)
  }

  fn contract_base(&self) -> &str {
    self.path.strip_suffix('/').unwrap_or(&self.path)
  }

  /// The contract path (§12.6), joining the endpoint and `.well-known/pavia/contract`
  /// with one slash. The path is reserved even when publication is off.
  #[must_use]
  pub fn contract_path(&self) -> String {
    format!("{}{CONTRACT_PATH}", self.contract_base())
  }

  /// The configuration of the sessions on this endpoint.
  #[must_use]
  pub fn session(&self) -> &ValidConfig {
    &self.session
  }

  /// The largest WebSocket message a transport reads, in bytes: the session's
  /// [`ValidConfig::max_message`], `2 × max_frame` (§4.3). A WebSocket frame announcing more is
  /// refused from its header, before its payload is buffered. A fragmented message is checked as each
  /// fragment arrives whole, so a connection holds at most `2 × max_message` bytes of it before the
  /// refusal.
  #[must_use]
  pub fn max_message(&self) -> usize {
    usize::try_from(self.session.max_message()).unwrap_or(usize::MAX)
  }
}

mod sealed {
  pub trait Sealed {}
}

impl sealed::Sealed for Serving {}

impl<H, F> sealed::Sealed for H
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
}

/// Handles an accepted transport.
///
/// [`Endpoint::serving`] builds a [`Serving`] handler that implements this trait.
/// Closures of the form `Fn(Transport) -> impl Future<Output = ()>` also implement it
/// when they meet the bounds of [`Endpoint::new`]. Other crates cannot implement it directly.
///
/// ```compile_fail,E0277
/// use pavia_server::websocket::{Accept, Transport};
/// use std::future::{Future, ready};
///
/// #[derive(Clone)]
/// struct Custom;
///
/// impl Accept for Custom {
///     fn accept(&self, _: Transport) -> impl Future<Output = ()> + Send + 'static {
///         ready(())
///     }
/// }
/// ```
pub trait Accept: sealed::Sealed + Clone + Send + Sync + 'static {
  /// Runs one connection until it ends.
  fn accept(&self, transport: Transport) -> impl Future<Output = ()> + Send + 'static;
}

impl<H, F> Accept for H
where
  H: Fn(Transport) -> F + Clone + Send + Sync + 'static,
  F: Future<Output = ()> + Send + 'static,
{
  fn accept(&self, transport: Transport) -> impl Future<Output = ()> + Send + 'static {
    self(transport)
  }
}

/// The session handler that [`Endpoint::serving`] builds.
#[derive(Clone)]
pub struct Serving {
  context: EndpointContext,
  start: Arc<dyn Fn(Transport, EndpointContext) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl fmt::Debug for Serving {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Serving")
      .field("context", &self.context)
      .finish_non_exhaustive()
  }
}

impl Accept for Serving {
  fn accept(&self, transport: Transport) -> impl Future<Output = ()> + Send + 'static {
    (self.start)(transport, self.context.clone())
  }
}

/// A WebSocket endpoint that hands each accepted transport to its own task.
///
/// [`Endpoint::serving`] creates a separate session registry per endpoint.
/// Clones of an endpoint share that registry. Custom transport handlers built
/// with [`Endpoint::new`] should finish with [`Transport::linger`].
///
/// The endpoint runs each session internally.
///
/// ```compile_fail,E0603
/// use pavia_server::session::run_session;
/// ```
///
/// A closure can still handle a transport directly.
///
/// ```
/// use pavia_server::websocket::{Accept, Config, Endpoint};
/// use pavia_server::proto::session::ValidConfig;
///
/// fn store<H: Accept>(endpoint: Endpoint<H>) -> Endpoint<H> {
///   endpoint.clone()
/// }
///
/// let config = Config::new("/rt", &ValidConfig::default());
/// let _endpoint = store(Endpoint::new(config, |transport| async move {
///   transport.linger().await;
/// }));
/// ```
#[derive(Debug)]
pub struct Endpoint<H> {
  config: Arc<Config>,
  handler: H,
}

impl<H: Clone> Clone for Endpoint<H> {
  fn clone(&self) -> Self {
    Self {
      config: Arc::clone(&self.config),
      handler: self.handler.clone(),
    }
  }
}

impl Endpoint<Serving> {
  /// Serves the complete set of methods with a fresh session registry.
  /// Each accepted connection uses the same services and authentication policies.
  ///
  /// The session driver feeds each message, transport event, command sent through the session's
  /// [`Handle`](crate::sessions::Handle) and handler answer into the session. It flushes CLOSE before closing the transport
  /// (§7.7). Each session reports its [`Ending`](pavia_proto::session::Ending) to the driver once
  /// (§13.4). A separate task runs [`Transport::linger`] so the peer can read the close before
  /// the connection drops.
  ///
  /// The session joins the endpoint's registry once its WELCOME is written and leaves when it ends, before
  /// the final writes (§13.4). In between, call [`Registry::get`] on the registry
  /// borrowed through [`EndpointContext::sessions`].
  /// Before WELCOME nothing can reach it (§14), and a session whose WELCOME cannot be written never
  /// joins.
  ///
  /// Each CALL from the client runs the server method of that name from `services` on a task of its
  /// own, so a slow handler holds up no other call, and its value goes back as RESULT (§8.2, §8.4).
  /// A unary client call's deadline runs from receipt (§8.6). The server applies
  /// [`pavia_proto::session::Config::default_deadline`] and [`pavia_proto::session::Config::max_deadline`]. At expiry the
  /// server aborts the handler task and answers DEADLINE_EXCEEDED once the future has been
  /// dropped. A CANCEL before the answer takes precedence (§8.5). A handler must yield for
  /// the abort to take effect. Work it spawned or moved to a blocking task keeps running
  /// unless the handler ties that work to the call.
  ///
  /// Before the handler runs, the callee checks of §8.2 run in order and the first that fails
  /// answers ERROR with `nx`. The checks cover more than `max_calls` calls open (RESOURCE_EXHAUSTED, checked by the
  /// session), an unknown method (UNIMPLEMENTED), a NOTIFY method or a shape other than the method's
  /// (INVALID_ARGUMENT), arguments that are not an array in the session codec within the
  /// configured `max_depth` and `max_decoded`, a wrong argument count or, with capability `idempotency`, a
  /// `pavia-idempotency-key` above 128 bytes (INVALID_ARGUMENT), and last `authorizer`, on the
  /// call's task (UNAUTHENTICATED for an anonymous session, PERMISSION_DENIED otherwise). An
  /// authorizer panic answers INTERNAL with `nx`. Once the handler starts, no answer carries `nx`.
  /// A call whose shape the method's handler does not serve is answered UNIMPLEMENTED with `nx` right after
  /// the shape check. A client-stream handler reads the caller's items in order.
  /// Each read asks the session for the next item. The session takes that item out of
  /// the call's queue and grants the caller's credit back
  /// (§6.4), so a handler that stops taking items stops the caller once its starting credit is spent.
  /// The item is decoded on the handler's task in the session codec within the configured
  /// `max_depth` and `max_decoded`. The handler's return answers the call, early or not. An early RESULT or ERROR frees
  /// the call's `max_calls` slot and its queue, and the ITEMs and END still in flight are ignored. An
  /// ITEM that fails to decode or exceeds a conversion limit answers INVALID_ARGUMENT without
  /// a log entry. Other Rust conversion failures are logged and answer INTERNAL. Either failure
  /// stops the handler and decides the answer without `nx` even if the handler ignores the error
  /// (§8.10). Handler panics, including panics on drop, are logged independently. Cancellation
  /// and deadline expiry take precedence. A server-stream handler sends items to the session.
  /// The session sends each ITEM in order or refuses it to the
  /// handler, sending nothing, when it does not encode or is above the client's `max_frame` (§6.4,
  /// §12.3), and the call stays open. Its return ends the call with END after the last item, or with
  /// ERROR as a unary handler's error would (§8.3). An item the client's credit on the call does not
  /// cover waits in the session, its `send` still pending, and goes out once a CREDIT covers it
  /// (§6.4). Nothing times the wait out until a deadline bounds the call (#91), so a handler
  /// should not hold pooled resources while sending an item. A waiting item whose call is canceled
  /// or answered, or whose `send` was already dropped when the credit covers it, is never sent. A
  /// `send` dropped while that credit arrives may still have its item sent. A handler's
  /// [`StatusError`](crate::methods::StatusError) is answered as
  /// given, with its `meta`, and with its detail when the method declares an error type. Otherwise the
  /// detail is dropped and logged, and ERROR carries an empty data section (§8.4).
  ///
  /// An unexpected handler error, an application panic or an encoding failure (§12.3) produces
  /// an INTERNAL answer. The client gets the configured generic message. In development
  /// mode it gets the error's own text or the panic text, cut at a
  /// character boundary within [`pavia_proto::session::Config::MAX_INTERNAL_ERROR_MESSAGE`] bytes (§8.4, §14).
  /// A non-text panic payload reads as `the panic payload is not text`.
  ///
  /// In both modes the log joins an error and its sources with `: `, then cuts and escapes
  /// that text or the panic text using the same byte limit. For each method and failure kind
  /// (authorizer panic, handler panic, unexpected error, encoding failure or server panic),
  /// the session logs five failures and one final notice. It counts calls and notifications
  /// separately. Each call still gets its answer.
  ///
  /// A bidirectional handler uses both streams. It takes the caller's items and sends its
  /// own, and the two halves of the call close independently. Its `Ok(())` sends END and closes only
  /// the response half. The call stays open, holding its `max_calls` slot, until the caller's END or
  /// CANCEL (§6.3). The caller's items the handler did not take, those queued at that END and those
  /// arriving later, are discarded and their credit granted back, so a caller that is still sending
  /// is never stalled. The session sends at most three CREDITs before END for items queued then and
  /// at most three for each later message, never more than one per ITEM. A caller that sends one
  /// ITEM per message gets one CREDIT per message. Items behind an empty ITEM, which the session
  /// drops, are granted back the same way. An error ends the call with ERROR at once, frees its slot
  /// and its queue, and the caller's items and END still in flight are ignored. A handler that
  /// dropped its input stream while it runs takes nothing more, and the caller stalls at its starting
  /// credit until the handler returns (§6.4). An item that does not decode answers
  /// ERROR INVALID_ARGUMENT after the items the handler already sent, and a CANCEL before the
  /// handler's END answers CANCELLED.
  /// A handler can notify the client through its
  /// [`HandlerContext`](crate::methods::HandlerContext) while it runs. Each NOTIFY goes out on the control
  /// stream in the order the handler sent it, with nothing ordering it against the call's answer (§8.9, §9.1). The
  /// application calls a method of the client through the session's [`Handle`](crate::sessions::Handle), or a handler through
  /// its context. The call goes out on the next odd stream and waits for the client's answer, and a
  /// call still waiting when the session ends fails with UNAVAILABLE (§8.8). A call or notification
  /// to a client method `services` does not declare as a method of that kind, or with another number
  /// of arguments than its declared params, is refused before anything is sent. The call fails with
  /// `nx`, UNIMPLEMENTED for an undeclared name and INVALID_ARGUMENT for a method declared as a
  /// notification or a wrong count, as a callee answers them (§8.2), and UNIMPLEMENTED for a method
  /// declared with a streaming shape, since server calls go out unary. The notification is dropped
  /// with a warning with the session ID, the method and the reason. That holds for a
  /// [`Command::Notify`](pavia_proto::session::Command::Notify) sent through the [`Handle`](crate::sessions::Handle) too,
  /// and for one whose data is not an array in the session codec within the client's limits.
  /// When the session decides to end, it aborts its running handlers, releases queued items and
  /// refuses new commands through its [`Handle`](crate::sessions::Handle) before it writes its final frames.
  /// A CANCEL from the client on a call not answered yet drops that call's handler, and once it is
  /// dropped the call is answered ERROR CANCELLED in place of whatever the handler returned. A
  /// failure it had already hit is still logged (§8.5).
  /// A NOTIFY on the control stream runs its `notify` method and is never answered. An unknown
  /// method, a `call` method, arguments that do not fit, a refusal by the authorizer or a failing
  /// handler is logged with the session ID and the method and dropped. Notification handlers run one
  /// at a time, in delivery order, each after the previous one has completed (§9.1, §9.2).
  ///
  /// When the session's configuration names a contract fingerprint and the client's HELLO carries
  /// another one, or none, the session goes on and the mismatch is logged as a warning with the
  /// session ID and both fingerprints in hex (§7.2).
  ///
  /// `authenticator` runs once, after HELLO (§7.5). The transport keeps being read while it runs,
  /// so a CLOSE, a transport loss or the handshake deadline still ends the session. When it
  /// accepts, the session gets a new ID and sends WELCOME. If the operating system cannot supply
  /// the ID's randomness, the session closes with INTERNAL instead.
  /// An authenticator panic is logged and closes the session with INTERNAL before registration.
  /// If the authenticator panics as the session ends, the session logs the panic and keeps
  /// its original close reason. The application remains responsible for shared state, including
  /// state in the authenticator and authorizer.
  ///
  /// The session takes the request context from the transport and releases it when authentication
  /// ends, before WELCOME or REJECT. A panic while dropping the context is logged as
  /// `request context drop panicked`, unless an authenticator panic is already being handled; then
  /// only the authenticator's panic is logged. The session closes with INTERNAL when the drop
  /// follows an authenticator that returned, whatever it answered, or that panicked while running.
  /// In every other ending the session ends as it would have without the drop panic: with
  /// HANDSHAKE_TIMEOUT at the handshake deadline, with the close code of a bad HELLO, or with no
  /// close frame when the connection is lost.
  ///
  /// When a deadline has passed and a whole message is already readable, the message goes in
  /// first. A late poll of this task does not mean the peer was silent. Past the idle deadline, a waiting
  /// message moves it instead of ending the session with IDLE_TIMEOUT, and a waiting CLOSE is
  /// mirrored. Past the handshake deadline the session still closes with HANDSHAKE_TIMEOUT
  /// (§7.1). The handshake deadline also bounds the write of WELCOME. A stalled WELCOME never
  /// registers the session. If the socket drains during the closing writes, the peer can still
  /// receive the buffered WELCOME followed by CLOSE HANDSHAKE_TIMEOUT.
  ///
  /// After WELCOME, each write gets its own slow-consumer grace period, including the PONG
  /// owed for a WebSocket PING (§4.3, §13.5). A stalled write ends the session with SLOW_CONSUMER.
  /// A batch of writes can delay the idle check by one grace period per write. A sender that
  /// waits one grace period for command or call queue space requests a SLOW_CONSUMER close.
  /// The final frames and WebSocket close then share one second.
  ///
  /// At or past a call deadline the session applies the input before expiring calls,
  /// so an answer the input brings still goes out.
  ///
  /// The session is built from the configuration of the transport's endpoint
  /// ([`Config::session`]), so its limits and the transport's
  /// message cap come from one value. The handshake timer starts at [`Transport::accepted`], before
  /// the upgrade. The clock is tokio's, so a test that pauses time drives the session's timers too.
  #[must_use]
  pub fn serving(
    config: Config,
    services: Services,
    authenticator: impl Authenticator + 'static,
    authorizer: impl Authorizer + 'static,
  ) -> Self {
    let registry = Registry::with_max_groups(config.max_groups);
    let context = EndpointContext::new(registry, &services, &config);
    let state = Arc::new((services, authenticator, Arc::new(authorizer)));
    let start = Arc::new(move |transport, context: EndpointContext| -> BoxFuture<'static, ()> {
      let state = Arc::clone(&state);
      Box::pin(async move {
        let (services, authenticator, authorizer) = &*state;
        crate::session::run_with_context(transport, &context, services, authenticator, authorizer).await;
      })
    });
    Self::with_handler(config, Serving { context, start })
  }

  /// Borrows this endpoint's handle. Clone it for work outside a session.
  #[must_use]
  pub fn context(&self) -> &EndpointContext {
    &self.handler.context
  }
}

impl<H: Accept> Endpoint<H> {
  /// An endpoint for `config` that runs `handler` once per accepted transport.
  pub fn new<F>(config: Config, handler: H) -> Self
  where
    H: Fn(Transport) -> F,
    F: Future<Output = ()> + Send + 'static,
  {
    Self::with_handler(config, handler)
  }

  fn with_handler(config: Config, handler: H) -> Self {
    Self {
      config: Arc::new(config),
      handler,
    }
  }

  /// Sets the [browser origin policy](Config::with_origins) for this endpoint.
  /// Existing clones keep their policy. This leaves the handler and its state unchanged.
  #[must_use]
  pub fn with_origins(mut self, origins: AllowedOrigins) -> Self {
    Arc::make_mut(&mut self.config).origins = origins;
    self
  }

  /// The current endpoint configuration.
  pub fn config(&self) -> &Config {
    &self.config
  }

  /// Accepts connections on `listener` until accepting fails, serving each on its own task.
  ///
  /// This serves plain `ws://`. Spec §4.1 allows that only on loopback for development; anywhere
  /// else, terminate TLS in front of it or pass TLS streams to
  /// [`serve_connection`](Self::serve_connection), whose early-data rules apply in either case.
  ///
  /// It turns off Nagle's algorithm on each accepted socket and ignores a failure to do so, so one bad
  /// socket never stops the accept loop. The session writes small messages back to back (on a
  /// bidirectional echo, the CREDIT for the caller's item and then the echoed ITEM), and with Nagle on
  /// the second one waits for the peer's delayed ACK, about 40 ms on Linux.
  ///
  /// # Errors
  ///
  /// The error from [`TcpListener::accept`].
  pub async fn serve(self, listener: TcpListener) -> io::Result<()> {
    loop {
      let (stream, peer) = listener.accept().await?;
      let _ = stream.set_nodelay(true);
      let endpoint = self.clone();
      tokio::spawn(async move {
        let _ = endpoint.serve_connection(stream, Some(peer)).await;
      });
    }
  }

  /// Serves HTTP/1.1 on one connection: a TCP stream, a TLS stream, or an in-memory pipe.
  /// `peer` is the remote address the authenticator sees, when the connection has one.
  ///
  /// A TLS stream must deliver application data only after the TLS handshake completes. Disable
  /// TLS 1.3 early data at the listener. A TLS-terminating proxy must reject early requests or
  /// forward them with `Early-Data: 1`. The endpoint answers 425 for any request on its path that
  /// carries the header, before any other refusal. The well-known sub-path is exempt.
  ///
  /// A caller that passes a TCP stream, or a TLS stream over one, calls `TcpStream::set_nodelay(true)` on
  /// the socket first, as [`serve`](Self::serve) does.
  ///
  /// At the handshake deadline counted from accept, the endpoint stops reading new HTTP
  /// requests. It closes an idle connection immediately. If a response is in progress,
  /// the endpoint finishes it and then closes the connection.
  ///
  /// Each response gets one slow-consumer grace period from its first blocked write.
  /// The handshake deadline also caps the 101 response. If the 101 is still blocked then,
  /// the endpoint drops the connection. No WebSocket exists yet to carry HANDSHAKE_TIMEOUT.
  ///
  /// A response in progress can therefore keep the connection open for one grace period
  /// beyond the deadline. A first request head already arriving can take until
  /// [`Config::header_read_timeout`] from accept. Keep that timeout at or below the
  /// handshake timeout.
  ///
  /// # Errors
  ///
  /// Returns hyper's error if the connection fails before the response is written, including
  /// when a blocked write times out.
  pub async fn serve_connection<I>(&self, io: I, peer: Option<SocketAddr>) -> Result<(), hyper::Error>
  where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
  {
    let accepted = Instant::now();
    let deadline = accepted + self.config.session().handshake_timeout();
    let (io, handover) = HttpWrites::with_state(
      io,
      HandoverState {
        all: true,
        ..Default::default()
      },
    );
    handover.set_grace(self.config.session().slow_consumer_grace());
    let endpoint = self.clone();
    let service = service_fn(move |mut request: Request<_>| {
      request.extensions_mut().insert(handover.clone());
      let response = endpoint.respond(request, accepted, peer);
      std::future::ready(Ok::<_, Infallible>(response))
    });
    let mut connection = pin!(
      http1::Builder::new()
        .writev(true)
        .timer(TokioTimer::new())
        .header_read_timeout(self.config.header_read_timeout)
        .serve_connection(TokioIo::new(io), service)
        .with_upgrades()
    );
    tokio::select! {
      biased;
      () = sleep_until(deadline) => {
        connection.as_mut().graceful_shutdown();
        connection.await
      }
      result = &mut connection => result,
    }
  }

  /// Answers a request from an HTTP server without reading its body.
  ///
  /// Pass the instant the server accepted the connection and its remote address, if available.
  /// The handshake deadline counts from `accepted`. The host must support upgrades, enforce a
  /// request head timeout and follow the TLS and early data rules of [`Self::serve_connection`].
  ///
  /// Wrap the connection with [`HttpWrites::new`] and insert its [`Handover`] into each request's
  /// extensions, or bound response writes in the host. With that wrapper and extension, each
  /// endpoint applies its own grace from the first blocked write through flush for the contract,
  /// refusals and 101. Middleware can collect or replace the body without losing the bound
  /// except in the two cases described in [`Handover`]. The handshake deadline also caps the
  /// 101. The host bounds its own routes. Pipelined responses that share a flush with an
  /// endpoint response share its bound.
  ///
  /// The response table in [`crate::websocket`] covers the endpoint, the contract
  /// and other paths. An otherwise valid upgrade without an [`OnUpgrade`] extension gets 500.
  /// A successful upgrade starts the transport handler on a separate task.
  /// On upgrade, every extension left on the request moves into the `RequestContext`, so hyper's
  /// `preserve_header_case` map can keep the entire read buffer alive until authentication ends.
  ///
  /// # Panics
  ///
  /// Panics if called outside a Tokio runtime for a successful upgrade.
  pub fn respond<B>(
    &self,
    mut request: Request<B>,
    accepted: Instant,
    peer: Option<SocketAddr>,
  ) -> Response<impl Body<Data = Bytes, Error = Infallible> + Send + 'static + use<B, H>> {
    let handover = request.extensions_mut().remove::<Handover>();
    if let Some(handover) = &handover {
      handover.pending(self.config.session().slow_consumer_grace());
    }
    self
      .http_response(request, accepted, peer, handover.as_ref())
      .map(|inner| AnswerBody { inner, handover })
  }

  fn http_response<B>(
    &self,
    mut request: Request<B>,
    accepted: Instant,
    peer: Option<SocketAddr>,
    handover: Option<&Handover>,
  ) -> Response<Full<Bytes>> {
    match route(&self.config, request.uri().path()) {
      Some(Route::Endpoint) => {}
      Some(Route::Contract) => return contract_response(self.config.published.as_ref(), &request),
      None => return status(StatusCode::NOT_FOUND),
    }
    let accept = match answer(&request, &self.config.origins) {
      Ok(accept) => accept,
      Err(refusal) => return refusal.map(|()| Full::default()),
    };
    if !headers_fit(request.headers().iter()) {
      return status(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
    }
    let Some(upgrade) = request.extensions_mut().remove::<OnUpgrade>() else {
      return status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let task_handover = handover.cloned();
    if let Some(handover) = &task_handover {
      handover.switching(accepted + self.config.session().handshake_timeout());
    }
    let (parts, _) = request.into_parts();
    let context = RequestContext::new(&parts.headers, parts.extensions, peer);
    let handler = self.handler.clone();
    let config = Arc::clone(&self.config);
    let limits = WebSocketConfig::default()
      .max_message_size(Some(self.config.max_message()))
      .max_frame_size(Some(self.config.max_message()));
    tokio::spawn(async move {
      if let Ok(io) = upgrade.await {
        if let Some(handover) = task_handover {
          handover.upgraded();
        }
        let socket = WebSocketStream::from_raw_socket(TokioIo::new(io), Role::Server, Some(limits)).await;
        handler
          .accept(Transport {
            socket,
            pong_owed: false,
            accepted,
            context: Some(context),
            config,
          })
          .await;
      }
    });
    switching_protocols(&accept)
  }
}

/// Links one connection's [`HttpWrites`] to the endpoints that answer on it.
/// Insert a clone into each request's extensions. Each endpoint supplies the grace for its own
/// response. The bound starts at [`Endpoint::respond`]. After the body drops, the stream must
/// write at least one byte and complete a flush before the bound ends. Middleware that
/// collects or replaces the body keeps the bound, except as follows.
///
/// Middleware that keeps a replaced Pavia response body after that response was written bounds
/// the next response on the connection once. With pipelining, middleware that collects a Pavia
/// response body and then awaits can lose the bound while an earlier pipelined response is still
/// flushing. The client can then stall that one response on its own connection, no longer than it
/// can already stall a host route.
#[derive(Clone, Debug)]
pub struct Handover(Arc<HandoverState>);

#[derive(Debug, Default)]
struct HandoverState {
  grace_ns: AtomicU64,
  answer: AtomicU8,
  all: bool,
  cap: OnceLock<Instant>,
  upgraded: AtomicBool,
}

impl Handover {
  const IDLE: u8 = 0;
  const PENDING: u8 = 1;
  const QUEUED: u8 = 2;
  const WRITTEN: u8 = 3;

  fn set_grace(&self, grace: Duration) {
    let nanos = u64::try_from(grace.as_nanos()).unwrap_or(u64::MAX);
    self.0.grace_ns.store(nanos, Ordering::Relaxed);
  }

  fn pending(&self, grace: Duration) {
    self.set_grace(grace);
    self.0.answer.store(Self::PENDING, Ordering::Release);
  }

  fn written(&self) {
    let _ = self.transition(Self::QUEUED, Self::WRITTEN);
  }

  fn switching(&self, cap: Instant) {
    let _ = self.0.cap.set(cap);
  }

  fn upgraded(&self) {
    self.0.upgraded.store(true, Ordering::Release);
  }

  fn transition(&self, from: u8, to: u8) -> Result<u8, u8> {
    self.0.answer.compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
  }
}

struct AnswerBody {
  inner: Full<Bytes>,
  handover: Option<Handover>,
}

impl Body for AnswerBody {
  type Data = Bytes;
  type Error = Infallible;

  fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
    Pin::new(&mut self.inner).poll_frame(cx)
  }

  fn is_end_stream(&self) -> bool {
    self.inner.is_end_stream()
  }

  fn size_hint(&self) -> SizeHint {
    self.inner.size_hint()
  }
}

impl Drop for AnswerBody {
  fn drop(&mut self) {
    if let Some(handover) = &self.handover {
      let _ = handover.transition(Handover::PENDING, Handover::QUEUED);
    }
  }
}

/// Bounds HTTP/1.1 response writes from the first blocked write through flush.
/// After a WebSocket upgrade the session owns write timing.
#[derive(Debug)]
pub struct HttpWrites<I> {
  inner: I,
  timer: Option<Pin<Box<Sleep>>>,
  handover: Handover,
}

impl<I> HttpWrites<I> {
  /// Wraps one HTTP/1.1 connection so [`Endpoint::respond`] can bound its own response writes.
  ///
  /// Insert the returned [`Handover`] into every request's extensions on this connection.
  /// With that extension, each endpoint bounds its contract, refusals and 101 from the first
  /// blocked write through flush. An empty flush after middleware collects the body leaves
  /// the bound in place.
  ///
  /// Middleware that keeps a replaced Pavia response body after that response was written bounds
  /// the next response on the connection once. With pipelining, middleware that collects a Pavia
  /// response body and then awaits can lose the bound while an earlier pipelined response is
  /// still flushing. The client can then stall that one response on its own connection, no longer
  /// than it can already stall a host route.
  ///
  /// The handshake deadline also caps the 101. The host controls writes on other routes.
  /// Pipelined responses that share a flush with an endpoint response share its bound.
  pub fn new(io: I) -> (Self, Handover) {
    Self::with_state(io, HandoverState::default())
  }

  fn with_state(io: I, state: HandoverState) -> (Self, Handover) {
    let handover = Handover(Arc::new(state));
    let writer = Self {
      inner: io,
      timer: None,
      handover: handover.clone(),
    };
    (writer, handover)
  }

  fn mark_written(&self, result: &Poll<io::Result<usize>>) {
    if matches!(result, Poll::Ready(Ok(n)) if *n > 0) {
      self.handover.written();
    }
  }

  fn bound_write<T>(&mut self, cx: &mut Context<'_>, result: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
    let state = &self.handover.0;
    if state.upgraded.load(Ordering::Acquire) {
      self.timer = None;
    } else if result.is_pending() && (state.all || state.answer.load(Ordering::Acquire) != Handover::IDLE) {
      let timer = self.timer.get_or_insert_with(|| {
        let grace = Duration::from_nanos(state.grace_ns.load(Ordering::Relaxed));
        let end = Instant::now() + grace;
        let until = state.cap.get().map_or(end, |&cap| end.min(cap));
        Box::pin(sleep_until(until))
      });
      if timer.as_mut().poll(cx).is_ready() {
        return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
      }
    }
    result
  }

  fn bound_flush(&mut self, cx: &mut Context<'_>, result: Poll<io::Result<()>>) -> Poll<io::Result<()>> {
    if matches!(result, Poll::Ready(Ok(()))) {
      let _ = self.handover.transition(Handover::WRITTEN, Handover::IDLE);
      self.timer = None;
    }
    self.bound_write(cx, result)
  }
}

impl<I: AsyncRead + Unpin> AsyncRead for HttpWrites<I> {
  fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
    Pin::new(&mut self.inner).poll_read(cx, buf)
  }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for HttpWrites<I> {
  fn is_write_vectored(&self) -> bool {
    self.inner.is_write_vectored()
  }

  fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
    let result = Pin::new(&mut self.inner).poll_write(cx, buf);
    self.mark_written(&result);
    self.bound_write(cx, result)
  }

  fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
    let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
    self.mark_written(&result);
    self.bound_write(cx, result)
  }

  fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    let result = Pin::new(&mut self.inner).poll_flush(cx);
    self.bound_flush(cx, result)
  }

  fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    let result = Pin::new(&mut self.inner).poll_shutdown(cx);
    self.bound_flush(cx, result)
  }
}

#[derive(Debug, PartialEq, Eq)]
enum Route {
  /// The endpoint path itself, [`Config::path`].
  Endpoint,
  /// The manifest path (§12.6) joins [`Config::path`] and `/.well-known/pavia/contract` with one slash.
  /// It returns 404 while publication is disabled.
  Contract,
}

fn route(config: &Config, path: &str) -> Option<Route> {
  if path == config.path {
    return Some(Route::Endpoint);
  }
  (path.strip_prefix(config.contract_base()) == Some(CONTRACT_PATH)).then_some(Route::Contract)
}

fn contract_response<B>(published: Option<&Published>, request: &Request<B>) -> Response<Full<Bytes>> {
  let Some(published) = published else {
    return status(StatusCode::NOT_FOUND);
  };
  if !matches!(*request.method(), Method::GET | Method::HEAD) {
    return status_with(StatusCode::METHOD_NOT_ALLOWED, header::ALLOW, "GET, HEAD");
  }
  let mut response = if not_modified(request.headers(), &published.etag) {
    status(StatusCode::NOT_MODIFIED)
  } else {
    let mut response = status_with(StatusCode::OK, header::CONTENT_TYPE, "application/json");
    *response.body_mut() = Full::new(published.body.clone());
    response
  };
  response.headers_mut().insert(header::ETAG, published.etag.clone());
  response
}

/// Matches a lone wildcard or weakly compares tags across all If-None-Match lines (RFC 9110 §5.3, §13.1.2).
/// Empty list elements are ignored, but a malformed tag invalidates the field (§5.6.1.2, §8.8.3).
fn not_modified(headers: &HeaderMap, etag: &HeaderValue) -> bool {
  let mut lines = headers.get_all(header::IF_NONE_MATCH).iter().enumerate();
  let mut matched = false;
  while let Some((index, value)) = lines.next() {
    let line = skip_ows(value.as_bytes());
    if let Some(rest) = line.strip_prefix(b"*") {
      return index == 0 && lines.next().is_none() && skip_ows(rest).is_empty();
    }
    let Some(found) = entity_tags_match(line, etag.as_bytes()) else {
      return false;
    };
    matched |= found;
  }
  matched
}

fn skip_ows(mut bytes: &[u8]) -> &[u8] {
  while let [b' ' | b'\t', rest @ ..] = bytes {
    bytes = rest;
  }
  bytes
}

fn entity_tags_match(mut line: &[u8], etag: &[u8]) -> Option<bool> {
  let mut matched = false;
  while !line.is_empty() {
    if !line.starts_with(b",") {
      let tag = line.strip_prefix(b"W/").unwrap_or(line);
      let opaque = tag.strip_prefix(b"\"")?;
      let end = opaque
        .iter()
        .position(|byte| !matches!(byte, b'!' | b'#'..=b'~' | 0x80..=0xff))?;
      let rest = opaque[end..].strip_prefix(b"\"")?;
      matched |= &tag[..end + 2] == etag;
      line = skip_ows(rest);
      if line.is_empty() {
        break;
      }
    }
    line = skip_ows(line.strip_prefix(b",")?);
  }
  Some(matched)
}

/// Decides the response to `request`: `Ok` with the `Sec-WebSocket-Accept` value for an upgrade
/// that offers `pavia.1`, `Err` with the refusal otherwise. Nothing is upgraded before this runs.
///
/// Expects a request that [`route`] already matched to the endpoint. It does not read the path.
/// Early data gets 425 first. On HTTP/2 and HTTP/3, methods other than CONNECT get 405.
/// A disallowed Origin on a handshake gets 403 before [`http1_upgrade`] checks the headers.
fn answer<B>(request: &Request<B>, origins: &AllowedOrigins) -> Result<String, Response<()>> {
  if request.headers().contains_key(EARLY_DATA) {
    return Err(status(StatusCode::TOO_EARLY));
  }
  let http2_or_http3 = matches!(request.version(), Version::HTTP_2 | Version::HTTP_3);
  if http2_or_http3 && request.method() != Method::CONNECT {
    return Err(status_with(StatusCode::METHOD_NOT_ALLOWED, header::ALLOW, "CONNECT"));
  }
  let headers = request.headers();
  let upgrade = is_upgrade(request);
  let handshake = upgrade || http2_or_http3;
  if handshake && !origins.allows(headers.get_all(header::ORIGIN).iter().map(HeaderValue::as_bytes)) {
    return Err(if upgrade {
      status_with(StatusCode::FORBIDDEN, header::CONNECTION, "close")
    } else {
      status(StatusCode::FORBIDDEN)
    });
  }
  if !upgrade {
    return Err(status_with(StatusCode::UPGRADE_REQUIRED, header::UPGRADE, "websocket"));
  }
  http1_upgrade(headers)
}

fn http1_upgrade(headers: &HeaderMap) -> Result<String, Response<()>> {
  if headers.get(header::SEC_WEBSOCKET_VERSION).map(HeaderValue::as_bytes) != Some(WEBSOCKET_VERSION.as_bytes()) {
    return Err(status_with(
      StatusCode::UPGRADE_REQUIRED,
      header::SEC_WEBSOCKET_VERSION,
      WEBSOCKET_VERSION,
    ));
  }
  let Some(key) = headers.get(header::SEC_WEBSOCKET_KEY).filter(|key| is_key(key.as_bytes())) else {
    return Err(status(StatusCode::BAD_REQUEST));
  };
  if !offers(headers, SUBPROTOCOL) {
    return Err(status(StatusCode::BAD_REQUEST));
  }
  Ok(derive_accept_key(key.as_bytes()))
}

fn is_upgrade<B>(request: &Request<B>) -> bool {
  request.method() == Method::GET
    && request.version() == Version::HTTP_11
    && has_token(request.headers(), &header::CONNECTION, "upgrade")
    && has_token(request.headers(), &header::UPGRADE, "websocket")
}

fn has_token(headers: &HeaderMap, name: &HeaderName, token: &str) -> bool {
  list(headers, name).any(|value| value.eq_ignore_ascii_case(token))
}

/// Whether the client lists `subprotocol` in `Sec-WebSocket-Protocol`, which may span several
/// header lines, each a comma-separated list (RFC 6455 §11.3.4). Subprotocol names are compared
/// exactly.
fn offers(headers: &HeaderMap, subprotocol: &str) -> bool {
  list(headers, &header::SEC_WEBSOCKET_PROTOCOL).any(|value| value == subprotocol)
}

fn list<'h>(headers: &'h HeaderMap, name: &HeaderName) -> impl Iterator<Item = &'h str> {
  headers
    .get_all(name)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(|value| value.split(','))
    .map(str::trim)
}

/// A `Sec-WebSocket-Key` is 16 bytes in base64: 22 characters and `==` (RFC 6455 §4.1).
fn is_key(key: &[u8]) -> bool {
  key.len() == 24
    && key.ends_with(b"==")
    && key[..22]
      .iter()
      .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

fn status<B: Default>(code: StatusCode) -> Response<B> {
  let mut response = Response::new(B::default());
  *response.status_mut() = code;
  response
}

fn status_with<B: Default>(code: StatusCode, name: HeaderName, value: &'static str) -> Response<B> {
  let mut response = status(code);
  response.headers_mut().insert(name, HeaderValue::from_static(value));
  response
}

/// Builds the 101 response without `Sec-WebSocket-Extensions`, regardless of the client's offer (§4.3).
fn switching_protocols(accept: &str) -> Response<Full<Bytes>> {
  let mut response = status(StatusCode::SWITCHING_PROTOCOLS);
  let headers = response.headers_mut();
  headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
  headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
  headers.insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(SUBPROTOCOL));
  if let Ok(accept) = HeaderValue::from_str(accept) {
    headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
  }
  response
}

/// What [`Transport::recv`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Received {
  /// One whole binary message: one or more `WsFrame`s (§5.4).
  Binary(Bytes),
  /// A text message, which the session answers with PROTOCOL_ERROR (§4.3).
  Text,
  /// A message above [`Config::max_message`], refused before it was buffered whole: from a frame
  /// header, or from a fragment that takes it past the limit. The session answers it with
  /// PROTOCOL_ERROR (§4.3); nothing more can be read.
  TooLarge,
}

/// What [`Transport::next_inbound`] took from the WebSocket.
#[derive(Debug)]
pub(crate) enum Inbound {
  /// A data message or a refusal of an oversized message.
  Received(Received),
  /// A WebSocket PING whose PONG the transport owes.
  Ping,
}

/// Error from the WebSocket connection under a [`Transport`].
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct TransportError(#[from] tungstenite::Error);

/// One accepted WebSocket transport. Exactly one session runs on it (§4.1).
#[derive(Debug)]
pub struct Transport {
  socket: WebSocketStream<TokioIo<Upgraded>>,
  pong_owed: bool,
  accepted: Instant,
  context: Option<RequestContext>,
  config: Arc<Config>,
}

impl Transport {
  /// When the connection under this transport was accepted, on tokio's clock. The handshake
  /// timer starts here, before the HTTP upgrade (§7.1).
  #[must_use]
  pub const fn accepted(&self) -> Instant {
    self.accepted
  }

  #[must_use]
  pub(crate) fn config(&self) -> &Config {
    &self.config
  }

  /// The configuration of the session this transport is for, from its endpoint's [`Config`].
  #[must_use]
  pub(crate) fn session(&self) -> &ValidConfig {
    self.config.session()
  }

  /// Moves out the upgrade request this transport arrived on, for the one session that runs on it.
  #[must_use]
  pub(crate) fn take_context(&mut self) -> RequestContext {
    self.context.take().expect("one session per transport")
  }

  /// The next data message, or `None` once the peer closed the WebSocket or the connection ended.
  /// The reply to a peer's close goes out at once when the socket can take it. When the send buffer
  /// is full at that moment, the reply and anything still queued are dropped with the transport,
  /// even if the peer would read them a moment later.
  ///
  /// A WebSocket PING must get its PONG before the next read. The peer is slow to read in this
  /// case, so the idle timer keeps running. Only backpressure from unprocessed input pauses
  /// that timer (§4.3). WebSocket PING and PONG are separate from Pavia's heartbeat (§7.4).
  ///
  /// This call sets no deadline, even when it flushes an owed PONG. A timeout around
  /// [`recv`](Self::recv) cannot distinguish a stalled PONG flush from a quiet peer.
  /// [`Endpoint::serving`] limits each live write after WELCOME to one
  /// slow-consumer grace period (§13.5). A handler driving the transport directly must
  /// decide when to end the wait under its own idle policy.
  ///
  /// # Cancel safety
  ///
  /// Dropping this future loses no data message or close. A pending PONG stays with the
  /// transport so the next call finishes flushing it before reading.
  ///
  /// # Errors
  ///
  /// A [`TransportError`] when the connection fails or the peer breaks RFC 6455.
  pub async fn recv(&mut self) -> Option<Result<Received, TransportError>> {
    loop {
      if self.pong_owed
        && let Err(error) = self.flush_pong().await
      {
        return Some(Err(error));
      }
      match self.next_inbound().await? {
        Ok(Inbound::Received(message)) => return Some(Ok(message)),
        Ok(Inbound::Ping) => {}
        Err(error) => return Some(Err(error)),
      }
    }
  }

  /// Flushes everything the WebSocket buffered, including the owed PONG. Only a successful
  /// flush clears the flag that records the PONG.
  pub(crate) async fn flush_pong(&mut self) -> Result<(), TransportError> {
    self.socket.flush().await?;
    self.pong_owed = false;
    Ok(())
  }

  /// Returns the next data message or WebSocket PING, skipping PONGs and raw frames.
  /// A PING marks its PONG as owed and returns at once. On Close, the transport tries to
  /// flush the reply without waiting and returns `None`, as it does at end of stream.
  ///
  /// # Cancel safety
  ///
  /// The transport awaits nothing after it takes a data message, PING or Close. Dropping
  /// the future loses no message, and any owed PONG stays with the transport.
  pub(crate) async fn next_inbound(&mut self) -> Option<Result<Inbound, TransportError>> {
    loop {
      match self.socket.next().await? {
        Ok(Message::Binary(message)) => return Some(Ok(Inbound::Received(Received::Binary(message)))),
        Ok(Message::Text(_)) => return Some(Ok(Inbound::Received(Received::Text))),
        Ok(Message::Close(_)) => {
          let _ = self.socket.flush().now_or_never();
          return None;
        }
        Ok(Message::Ping(_)) => {
          self.pong_owed = true;
          return Some(Ok(Inbound::Ping));
        }
        Ok(Message::Pong(_) | Message::Frame(_)) => {}
        Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong { .. })) => {
          return Some(Ok(Inbound::Received(Received::TooLarge)));
        }
        Err(error) => return Some(Err(error.into())),
      }
    }
  }

  /// Sends one binary message, built by the session with the `WsFrame` envelope applied.
  ///
  /// This call sets no deadline. [`Endpoint::serving`] uses the handshake
  /// deadline through WELCOME and limits each subsequent live write to one slow-consumer
  /// grace period (§13.5). A handler driving the transport directly must bound this call
  /// itself, for example with [`tokio::time::timeout`] and the configured grace period.
  ///
  /// # Cancel safety
  ///
  /// If this future is dropped, the WebSocket may still flush the entire buffered message.
  /// The session sends only its closing frames after it cancels a send.
  ///
  /// # Errors
  ///
  /// A [`TransportError`] when the connection fails or is already closed.
  pub async fn send(&mut self, message: Bytes) -> Result<(), TransportError> {
    Ok(self.socket.send(Message::Binary(message)).await?)
  }

  /// Closes the WebSocket with the session close `code` as `4000 + code` (§4.3, §15.1) and
  /// `reason` cut to the 123 bytes a close frame holds, on a character boundary (§7.7).
  ///
  /// # Errors
  ///
  /// A [`TransportError`] when the close frame cannot be written.
  pub async fn close(&mut self, code: CloseCode, reason: &str) -> Result<(), TransportError> {
    let frame = CloseFrame {
      code: WsCloseCode::from(CLOSE_CODE_OFFSET + u16::from(code)),
      reason: reason[..reason.floor_char_boundary(MAX_CLOSE_REASON)].into(),
    };
    Ok(self.socket.close(Some(frame)).await?)
  }

  /// Shuts down the write side so the peer reads everything sent and then end of stream, then
  /// reads and drops what the peer still sends until it closes. Shutdown and draining together
  /// have at most one second. Dropping a TCP connection with unread bytes makes the operating system reset it,
  /// and the peer can lose a close frame it has not read yet, as after a message refused for
  /// its size.
  pub async fn linger(mut self) {
    let io = self.socket.get_mut();
    let _ = tokio::time::timeout(LINGER, async {
      let _ = io.shutdown().await;
      let mut discarded = [0; 4096];
      while matches!(io.read(&mut discarded).await, Ok(1..)) {}
    })
    .await;
  }
}

#[cfg(test)]
mod tests;
