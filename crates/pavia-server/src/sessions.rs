//! The session registry (§13.2, §13.3, §13.4): every established session of one endpoint, by session ID.
//!
//! The [endpoint](crate::websocket::Endpoint::serving) registers a session once the WELCOME that establishes
//! it is written. The session leaves the registry when it ends, before the driver writes any final frames.
//! Before WELCOME a session is not reachable from here (§14), so a command sent to it through the
//! registry can never arrive ahead of WELCOME. [`EndpointContext::call`](crate::methods::EndpointContext::call)
//! and [`Handle::call`] call a method of a session's client (§8.8).
//!
//! ```text
//!  HELLO ─▶ authenticator ─▶ WELCOME written: register ─▶ … ─▶ session ends: removed
//!                          ╰─▶ REJECT or close: never registered
//! ```
//!
//! Borrow the registry through [`EndpointContext::sessions`](crate::methods::EndpointContext::sessions).
//! Get the context from [`Endpoint::context`](crate::websocket::Endpoint::context) or, in a handler,
//! [`HandlerContext::endpoint`](crate::methods::HandlerContext::endpoint).
//!
//! Each endpoint owns one [`Registry`], so every target uses the same client declarations
//! and offered codecs as its sender. A [`Target`] selects all sessions, one session, a set of sessions, or the
//! union of group memberships, or the sessions of one or more authenticated users. [`Target::except`]
//! removes sessions after that union. Resolution skips unknown names and ended sessions. A handler sends through
//! [`HandlerContext::notify_target`](crate::methods::HandlerContext::notify_target).
//! The registry subscribes to a broker topic when its first local member arrives.
//! It unsubscribes when the last local member leaves.
//!
//! The registry indexes group memberships under the same lock as registrations (§13.2).
//! [`GroupName`] accepts 1 to 255 bytes from the channel name character set (§10.1).
//! Names compare byte for byte. The default limit is 256 groups per session ([`DEFAULT_MAX_GROUPS`]).
//! [`Config::max_groups`](crate::websocket::Config::max_groups) sets a different cap.
//! A repeated join succeeds even at the cap.
//! A successful change is visible to the next [`Registry::group_members`] call.
//!
//! [`Registry::user_sessions`] returns the live sessions of an authenticated user (§13.3).
//! The registry indexes the [`UserId`] from the principal as soon as WELCOME is written.
//! IDs contain 1 to 255 UTF-8 bytes and compare byte for byte. Anonymous sessions have no user entry.
//! Ending a session removes its ID from the user's set and drops the set when it becomes empty.
//!
//! When a session leaves the registry, its memberships disappear. Later joins or leaves for
//! that session return false, even while the driver is still writing the closing frames.
//!
//! Group joins staged by the on-connect hook will commit under the same lock as the registration
//! (§13.4, #104), so no observer sees one without the other.

use std::collections::hash_map::Entry as MapEntry;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::join_all;
use pavia_proto::data::{Codec, Value};
use pavia_proto::session::Command;
use pavia_proto::session_id::SessionId;
use tokio::sync::mpsc::error::SendError;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, timeout_at};

use crate::broker::memory::InMemory;
use crate::broker::{Broker, Envelope, MessageId, NodeId, Topic};
use crate::methods::{MethodName, Typing};

mod call;
mod groups;
mod members;
mod target;

pub use call::{CallError, CallOptions, DEFAULT_CALL_DEADLINE};
pub use groups::{GroupName, InvalidGroupName, TooManyGroups};
use members::{Edge, Members};
pub use pavia_proto::user_id::{InvalidUserId, MAX_USER_ID_BYTES, UserId};
pub use target::Target;

/// The default number of distinct groups a session may join (§16).
pub const DEFAULT_MAX_GROUPS: usize = 256;

/// How many messages each channel into a session's task holds before its senders wait: the
/// commands and server calls of a [`Handle`], and the items of the session's server-stream calls.
pub(crate) const QUEUE: usize = 32;

/// A handle to one running session: commands sent through it reach the session's task in order,
/// and [`call`](Self::call) calls a method of its client.
#[derive(Debug, Clone)]
pub struct Handle {
  commands: mpsc::Sender<Queued>,
  grace: Duration,
  overflowed: Arc<Notify>,
  calls: mpsc::Sender<Calling>,
  abandoned: mpsc::UnboundedSender<u64>,
  tokens: Arc<AtomicU64>,
}

/// The receiving side of a [`Handle`], read by the session's task.
#[derive(Debug)]
pub(crate) struct Inbox {
  pub(crate) commands: mpsc::Receiver<Queued>,
  pub(crate) overflowed: Arc<Notify>,
  pub(crate) calls: mpsc::Receiver<Calling>,
  pub(crate) abandoned: mpsc::UnboundedReceiver<u64>,
}

impl Inbox {
  /// Refuses everything sent from now on; what is already queued can still be read.
  pub(crate) fn close(&mut self) {
    self.commands.close();
    self.calls.close();
    self.abandoned.close();
  }

  /// Fails the calls still queued, which were never sent, as calls to an ended session.
  ///
  /// The inbox is closed first, so nothing new is queued after this, except by a caller that had
  /// already been given room in the queue on another thread: its call is dropped with the inbox and
  /// fails with UNAVAILABLE, which claims less than NOT_FOUND with `nx`.
  pub(crate) fn refuse_queued_calls(&mut self) {
    while let Ok(calling) = self.calls.try_recv() {
      let _ = calling.reply.send(Err(CallError::ended()));
    }
  }
}

/// A command on its way to the session's task, as sent through [`Handle::send`], or a NOTIFY
/// [`HandlerContext::notify`](crate::methods::HandlerContext::notify) has already checked against
/// the client declarations, which the session passes on without checking it again.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Queued {
  /// A command as the application sent it.
  Raw(Command),
  /// A NOTIFY of the client method `method` with the data section `data`, whose method, kind and
  /// argument count are already checked.
  CheckedNotify {
    /// The client method.
    method: String,
    /// The arguments, encoded as one array in the session codec.
    data: Bytes,
  },
}

impl Queued {
  /// The command the session acts on.
  pub(crate) fn into_command(self) -> Command {
    match self {
      Self::Raw(command) => command,
      Self::CheckedNotify { method, data } => Command::Notify { method, data },
    }
  }
}

/// A server call on its way to the session's task.
#[derive(Debug)]
pub(crate) struct Calling {
  pub(crate) token: u64,
  pub(crate) method: MethodName,
  pub(crate) arguments: Vec<Value>,
  pub(crate) typing: Option<Arc<Typing>>,
  pub(crate) deadline: Option<Instant>,
  pub(crate) claim: Claim,
  pub(crate) reply: oneshot::Sender<Result<Value, CallError<Value>>>,
}

/// Who reached a queued server call first: the session task opening it, or its caller giving it up.
/// Exactly one of them wins, so a caller that gives up first knows the CALL never went out.
#[derive(Debug, Clone, Default)]
pub(crate) struct Claim(Arc<AtomicU8>);

impl Claim {
  const QUEUED: u8 = 0;
  const OPENED: u8 = 1;
  const ABANDONED: u8 = 2;

  /// Claims the call for sending; false once its caller has given it up.
  pub(crate) fn open(&self) -> bool {
    self.settle(Self::OPENED)
  }

  /// Gives the call up before it is sent; false once the session task has opened it.
  pub(crate) fn abandon(&self) -> bool {
    self.settle(Self::ABANDONED)
  }

  fn settle(&self, to: u8) -> bool {
    self
      .0
      .compare_exchange(Self::QUEUED, to, Ordering::AcqRel, Ordering::Acquire)
      .is_ok()
  }
}

/// The outcome of waiting for space in a session's command or call queue.
enum Room<'a, T> {
  /// The sender holds a slot in the queue.
  Ready(mpsc::Permit<'a, T>),
  /// The session closed the queue.
  Ended,
  /// The caller's deadline passed without a slot.
  Expired,
  /// The grace period passed without a slot and the sender requested a SLOW_CONSUMER close.
  Overflowed,
}

impl Handle {
  /// A handle and the inbox its session's task reads.
  pub(crate) fn channel(grace: Duration) -> (Self, Inbox) {
    let overflowed = Arc::new(Notify::new());
    let (commands, command_inbox) = mpsc::channel(QUEUE);
    let (calls, call_inbox) = mpsc::channel(QUEUE);
    let (abandoned, abandoned_inbox) = mpsc::unbounded_channel();
    let handle = Self {
      commands,
      grace,
      overflowed: Arc::clone(&overflowed),
      calls,
      abandoned,
      tokens: Arc::default(),
    };
    let inbox = Inbox {
      commands: command_inbox,
      overflowed,
      calls: call_inbox,
      abandoned: abandoned_inbox,
    };
    (handle, inbox)
  }

  /// Sends `command` to the session. A full command queue holds the sender for at most one
  /// slow-consumer grace period. On expiry the sender requests a SLOW_CONSUMER close. The
  /// driver handles the request when it next polls the inbox. A write already in progress
  /// can delay that poll by up to one more grace period.
  ///
  /// The session drops a [`Command::Notify`] whose method its method registry does not declare as
  /// a client `notify` method, or whose data is not an array of that method's declared params in
  /// the session codec, within the client's limits, and logs it as a warning; nothing is sent
  /// (§9.1). [`HandlerContext::notify`](crate::methods::HandlerContext::notify) makes the same
  /// check before it queues and says so; the session does not check its notifications again.
  ///
  /// # Errors
  ///
  /// Gives the command back if the session has ended or the wait for queue space expires.
  pub async fn send(&self, command: Command) -> Result<(), SendError<Command>> {
    self.queue(Queued::Raw(command)).await
  }

  /// Sends a NOTIFY of `method` with `data`, already checked against the client declarations,
  /// which the session does not check again.
  pub(crate) async fn send_checked(&self, method: String, data: Bytes) -> Result<(), SendError<Command>> {
    self.queue(Queued::CheckedNotify { method, data }).await
  }

  /// Waits for a slot until the earlier of the caller's deadline and the end of one grace
  /// period. If the caller's deadline expires first or both expire together, this returns
  /// [`Room::Expired`] without requesting a close. The sender calls [`Notify::notify_one`]
  /// to request a close only if the grace period expires and the caller's deadline is
  /// later or absent.
  async fn room<'a, T>(&self, queue: &'a mpsc::Sender<T>, deadline: Option<Instant>) -> Room<'a, T> {
    let grace = Instant::now() + self.grace;
    let bound = deadline.map_or(grace, |due| due.min(grace));
    match before(Some(bound), queue.reserve()).await {
      Some(Ok(permit)) => Room::Ready(permit),
      Some(Err(_)) => Room::Ended,
      None if deadline.is_some_and(|due| due <= grace) => Room::Expired,
      None => {
        self.overflowed.notify_one();
        Room::Overflowed
      }
    }
  }

  async fn queue(&self, queued: Queued) -> Result<(), SendError<Command>> {
    let Room::Ready(permit) = self.room(&self.commands, None).await else {
      return Err(SendError(queued.into_command()));
    };
    permit.send(queued);
    Ok(())
  }

  /// Calls the client method `method` of this session with `arguments`, encoded as one array in
  /// the session codec, and returns its RESULT decoded (§8.8). The client must have been granted
  /// `server-calls`. The lower of the client's HELLO `max_calls` and the server's
  /// `max_server_calls` limits how many server calls can be open at once (§6.5).
  ///
  /// A full call queue holds the caller for at most one slow-consumer grace period. If the
  /// caller's [`deadline`](CallOptions::deadline) expires first or at the same time, the call
  /// fails with DEADLINE_EXCEEDED. Otherwise, when the grace period expires, the caller requests
  /// a SLOW_CONSUMER close and the call fails as if the session had ended.
  ///
  /// A [`deadline`](CallOptions::deadline) covers the wait for queue space and for the answer.
  /// The CALL carries the time left. At the deadline ([`DEFAULT_CALL_DEADLINE`] by default),
  /// an unanswered call fails with DEADLINE_EXCEEDED. At the deadline or when the caller drops
  /// the future, the server sends CANCEL for an open call (§8.6). The call counts toward both
  /// limits until the client sends RESULT or ERROR or the session ends.
  /// Use [`CallOptions::without_deadline`] to wait for the answer without a deadline.
  ///
  /// # Errors
  ///
  /// The client's ERROR, as given. Locally, with [`nx`](CallError::nx) set since nothing was sent:
  /// NOT_FOUND if the session has ended or the call queue stays full for a grace period,
  /// UNIMPLEMENTED for a method the session's method registry does not declare as a client
  /// method or declares with a streaming shape (the server only sends unary calls),
  /// FAILED_PRECONDITION without
  /// `server-calls`, RESOURCE_EXHAUSTED at either call limit or for a CALL above the client's
  /// `max_frame`, and INVALID_ARGUMENT for a method declared as a notification (§8.2 check 3), for
  /// another number of arguments than the method's declared params, for arguments the session codec
  /// cannot encode or that nest deeper than the client decodes (§12.3), or for a deadline too far
  /// away to count down to. Without `nx`: UNAVAILABLE when the session ends before the answer,
  /// DEADLINE_EXCEEDED, and INTERNAL for a RESULT or an ERROR detail that does not decode (§8.10).
  /// DEADLINE_EXCEEDED sets `nx` when the deadline passed before the session task took the call up,
  /// so no CALL was sent.
  pub async fn call(
    &self,
    method: &MethodName,
    arguments: Vec<Value>,
    options: CallOptions,
  ) -> Result<Value, CallError<Value>> {
    self.call_with_typing(method, arguments, options, None).await
  }

  pub(crate) async fn call_with_typing(
    &self,
    method: &MethodName,
    arguments: Vec<Value>,
    options: CallOptions,
    typing: Option<Arc<Typing>>,
  ) -> Result<Value, CallError<Value>> {
    let deadline = match options.deadline {
      Some(deadline) => Some(Instant::now().checked_add(deadline).ok_or_else(CallError::deadline_too_far)?),
      None => None,
    };
    let permit = match self.room(&self.calls, deadline).await {
      Room::Ready(permit) => permit,
      Room::Ended | Room::Overflowed => return Err(CallError::ended()),
      Room::Expired => return Err(CallError::deadline_exceeded(true)),
    };
    let (reply, answer) = oneshot::channel();
    let token = self.tokens.fetch_add(1, Ordering::Relaxed);
    let claim = Claim::default();
    let calling = Calling {
      token,
      method: method.clone(),
      arguments,
      typing,
      deadline,
      claim: claim.clone(),
      reply,
    };
    permit.send(calling);
    let mut pending = Pending {
      abandoned: &self.abandoned,
      token: Some(token),
      claim,
    };
    let Some(answered) = before(deadline, answer).await else {
      return Err(CallError::deadline_exceeded(pending.abandon()));
    };
    pending.token = None;
    answered.unwrap_or_else(|_| Err(CallError::unavailable()))
  }
}

/// Waits for `future`, or gives `None` once `deadline` passes.
pub(crate) async fn before<F: Future>(deadline: Option<Instant>, future: F) -> Option<F::Output> {
  match deadline {
    Some(deadline) => timeout_at(deadline, future).await.ok(),
    None => Some(future.await),
  }
}

/// A queued call the caller still waits for. Given up before the session task opened it, the
/// call is never sent; given up after, the session task is told to cancel it with CANCEL.
struct Pending<'a> {
  abandoned: &'a mpsc::UnboundedSender<u64>,
  token: Option<u64>,
  claim: Claim,
}

impl Pending<'_> {
  /// Gives the call up now; true when it was never sent.
  fn abandon(&mut self) -> bool {
    let unsent = self.claim.abandon();
    if unsent {
      self.token = None;
    }
    unsent
  }
}

impl Drop for Pending<'_> {
  fn drop(&mut self) {
    if let Some(token) = self.token
      && !self.abandon()
    {
      let _ = self.abandoned.send(token);
    }
  }
}

/// Every established session of one endpoint. Cloning it gives another view of the same sessions.
///
/// [`EndpointContext::sessions`](crate::methods::EndpointContext::sessions) borrows the registry.
/// Only the endpoint can create a registry.
///
/// ```compile_fail,E0624
/// use pavia_server::sessions::Registry;
/// let registry = Registry::new();
/// ```
///
/// ```compile_fail,E0277
/// let registry: pavia_server::sessions::Registry = Default::default();
/// ```
///
/// ```compile_fail,E0624
/// let registry = pavia_server::sessions::Registry::with_max_groups(0);
/// ```
///
/// ```compile_fail,E0624
/// use pavia_server::methods::EndpointContext;
/// use pavia_server::proto::session_id::SessionId;
/// use pavia_server::sessions::GroupName;
/// fn join(context: &EndpointContext, id: &SessionId, group: &GroupName) {
///     let _ = context.sessions().add_to_group(id, group);
/// }
/// ```
///
/// ```compile_fail,E0624
/// use pavia_server::methods::EndpointContext;
/// use pavia_server::proto::session_id::SessionId;
/// fn leave(context: &EndpointContext, id: &SessionId) {
///     context.sessions().remove_from_group(id, "room");
/// }
/// ```
///
/// ```compile_fail,E0624
/// use pavia_server::methods::{EndpointContext, MethodName};
/// use pavia_server::proto::session_id::SessionId;
/// use pavia_server::sessions::CallOptions;
/// async fn call(context: &EndpointContext, id: &SessionId, method: &MethodName) {
///     let _ = context.sessions().call(id, method, vec![], CallOptions::default()).await;
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Registry {
  local: Local,
  broker: Arc<dyn Broker>,
  messages: Arc<AtomicU64>,
}

/// Sharing only the local index keeps the broker from owning itself.
#[derive(Debug, Clone)]
pub(crate) struct Local(Arc<Mutex<Inner>>);

impl Local {
  #[cfg(test)]
  pub(crate) fn is_locked(&self) -> bool {
    self.0.try_lock().is_err()
  }

  fn lock(&self) -> MutexGuard<'_, Inner> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }

  pub(crate) fn codec(&self, id: &SessionId) -> Option<Codec> {
    self.lock().sessions.get(id).map(|entry| entry.codec)
  }

  /// Resolves under the lock, then polls all queues together. A closed queue drops its notification.
  pub(crate) async fn deliver(&self, envelope: &Envelope) {
    let recipients = self.lock().resolve(&envelope.target);
    enqueue(recipients, envelope).await;
  }
}

async fn enqueue(recipients: Vec<Recipient>, envelope: &Envelope) {
  join_all(recipients.into_iter().filter_map(|recipient| {
    let data = envelope.data.get(recipient.codec)?;
    Some(async move {
      let _ = recipient
        .handle
        .send_checked(envelope.method.as_str().to_owned(), data.clone())
        .await;
    })
  }))
  .await;
}

/// Registration data from the WELCOME that the driver is about to write.
pub(crate) struct Welcomed {
  /// The established session's ID.
  pub(crate) id: SessionId,
  /// The user named in WELCOME, if any.
  pub(crate) user: Option<UserId>,
  /// The negotiated data-section codec.
  pub(crate) codec: Codec,
}

/// Both directions of each membership index change under the registry lock. Each group's nonempty
/// set contains a session exactly when its entry contains that group. Each user's nonempty set
/// contains a session exactly when its entry names that user. Updates call no application code
/// between index writes, so recovering the lock after a panic preserves this invariant.
#[derive(Debug)]
struct Inner {
  /// The current registration for each established session.
  sessions: HashMap<SessionId, Entry>,
  /// The last registration number assigned by this registry.
  registrations: u64,
  /// The number of contract mismatches seen by this registry.
  contract_mismatches: u64,
  /// The live sessions in each group.
  groups: Members<GroupName>,
  /// The live sessions of each authenticated user.
  users: Members<UserId>,
  /// The maximum number of distinct groups one session can join.
  max_groups: usize,
}

impl Default for Inner {
  fn default() -> Self {
    Self {
      sessions: HashMap::new(),
      registrations: 0,
      contract_mismatches: 0,
      groups: Members::default(),
      users: Members::default(),
      max_groups: DEFAULT_MAX_GROUPS,
    }
  }
}

impl Inner {
  /// Resolves live memberships, then applies exclusions and clones each remaining recipient.
  fn resolve(&self, target: &Target) -> Vec<Recipient> {
    let ids: HashSet<&SessionId> = match &target.selection {
      target::Selection::All => self.sessions.keys().collect(),
      target::Selection::Session(id) => HashSet::from([id]),
      target::Selection::Sessions(ids) => ids.iter().collect(),
      target::Selection::Groups(names) => names.iter().filter_map(|name| self.groups.get(name)).flatten().collect(),
      target::Selection::Users(users) => users.iter().filter_map(|user| self.users.get(user)).flatten().collect(),
    };
    ids
      .into_iter()
      .filter(|id| !target.excludes(id))
      .filter_map(|id| self.sessions.get(id))
      .map(|entry| Recipient {
        handle: entry.handle.clone(),
        codec: entry.codec,
      })
      .collect()
  }

  /// Removes the registration still current for this ID and all of its group and user memberships.
  fn remove(&mut self, id: &SessionId, registration: u64, broker: &dyn Broker) {
    if let Some(entry) = self.sessions.get(id)
      && entry.registration == registration
      && let Some(removed) = self.sessions.remove(id)
    {
      let mut emptied = Vec::new();
      if let Some(user) = removed.user
        && self.users.remove(user.clone(), id) == Edge::Last
      {
        emptied.push(Topic::User(user));
      }
      for name in removed.groups {
        if self.groups.remove(name.clone(), id) == Edge::Last {
          emptied.push(Topic::Group(name));
        }
      }
      broker.unsubscribe(&Topic::Session(id.clone()));
      for topic in emptied {
        broker.unsubscribe(&topic);
      }
      if self.sessions.is_empty() {
        broker.unsubscribe(&Topic::All);
      }
    }
  }
}

/// A live session selected for a notification.
#[derive(Debug)]
struct Recipient {
  /// The session's command queue.
  handle: Handle,
  /// The codec for data sent through this handle.
  codec: Codec,
}

#[derive(Debug)]
struct Entry {
  /// The codec negotiated by the original session.
  codec: Codec,
  /// The handle for commands sent to this session.
  handle: Handle,
  /// The number that distinguishes this registration from an earlier one under the same ID.
  registration: u64,
  /// The groups to leave when this session ends.
  groups: HashSet<GroupName>,
  /// The user whose index entry to clear when this session ends.
  user: Option<UserId>,
}

impl Registry {
  /// An empty registry.
  #[must_use]
  pub(crate) fn new() -> Self {
    Self::with_max_groups(DEFAULT_MAX_GROUPS)
  }

  /// An empty registry allowing at most `max` distinct groups per session. Zero disables joins.
  #[must_use]
  pub(crate) fn with_max_groups(max: usize) -> Self {
    Self::build(max, |local| Arc::new(InMemory { node: NodeId(0), local }))
  }

  #[cfg(test)]
  pub(crate) fn with_broker(broker: impl FnOnce(Local) -> Arc<dyn Broker>) -> Self {
    Self::build(DEFAULT_MAX_GROUPS, broker)
  }

  fn build(max: usize, broker: impl FnOnce(Local) -> Arc<dyn Broker>) -> Self {
    let local = Local(Arc::new(Mutex::new(Inner {
      max_groups: max,
      ..Inner::default()
    })));
    Self {
      broker: broker(local.clone()),
      local,
      messages: Arc::new(AtomicU64::new(0)),
    }
  }

  /// Adds a live session to a group. Returns true if it is now a member, including a repeated join.
  /// Returns false if the session is unknown or has ended.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  ///
  /// # Errors
  ///
  /// Returns [`TooManyGroups`] if a new membership would exceed the cap. Existing memberships stay intact.
  pub(crate) fn add_to_group(&self, id: &SessionId, group: &GroupName) -> Result<bool, TooManyGroups> {
    let mut inner = self.lock();
    let max = inner.max_groups;
    let Some(entry) = inner.sessions.get_mut(id) else {
      return Ok(false);
    };
    if entry.groups.contains(group) {
      return Ok(true);
    }
    if entry.groups.len() >= max {
      return Err(TooManyGroups { limit: max });
    }
    entry.groups.insert(group.clone());
    if inner.groups.insert(group.clone(), id.clone()) == Edge::First {
      self.broker.subscribe(&Topic::Group(group.clone()));
    }
    Ok(true)
  }

  /// Removes the session from a group. Returns true if it was a member.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  pub(crate) fn remove_from_group(&self, id: &SessionId, group: &str) -> bool {
    let mut inner = self.lock();
    let Some(name) = inner.sessions.get_mut(id).and_then(|entry| entry.groups.take(group)) else {
      return false;
    };
    if inner.groups.remove(name.clone(), id) == Edge::Last {
      self.broker.unsubscribe(&Topic::Group(name));
    }
    true
  }

  /// Returns true if the session is live and belongs to `group`.
  pub(crate) fn is_in_group(&self, id: &SessionId, group: &GroupName) -> bool {
    self.lock().sessions.get(id).is_some_and(|entry| entry.groups.contains(group))
  }

  /// The group's current sessions, in no particular order. An unknown group has no members.
  #[must_use]
  pub fn group_members(&self, group: &str) -> Vec<SessionId> {
    self
      .lock()
      .groups
      .get(group)
      .map(|members| members.iter().cloned().collect())
      .unwrap_or_default()
  }

  /// The user's current sessions, in no particular order. An unknown user has no sessions.
  #[must_use]
  pub fn user_sessions(&self, user: &str) -> Vec<SessionId> {
    self
      .lock()
      .users
      .get(user)
      .map(|sessions| sessions.iter().cloned().collect())
      .unwrap_or_default()
  }

  /// Counts users with at least one session.
  #[cfg(test)]
  pub(crate) fn user_count(&self) -> usize {
    self.lock().users.len()
  }

  /// Counts the groups that currently have at least one session.
  #[cfg(test)]
  pub(crate) fn group_count(&self) -> usize {
    self.lock().groups.len()
  }

  /// Counts one more HELLO whose contract fingerprint differs from this endpoint's, or is missing, and
  /// returns the count so far.
  pub(crate) fn count_contract_mismatch(&self) -> u64 {
    let mut inner = self.lock();
    inner.contract_mismatches += 1;
    inner.contract_mismatches
  }

  /// The number of established sessions.
  #[must_use]
  pub fn len(&self) -> usize {
    self.lock().sessions.len()
  }

  /// Whether no session is established.
  #[must_use]
  pub fn is_empty(&self) -> bool {
    self.lock().sessions.is_empty()
  }

  /// Returns the handle of the established session `id` until it ends.
  #[must_use]
  pub fn get(&self, id: &SessionId) -> Option<Handle> {
    self.lock().sessions.get(id).map(|entry| entry.handle.clone())
  }

  pub(crate) fn broker(&self) -> &dyn Broker {
    self.broker.as_ref()
  }

  pub(crate) fn next_message(&self) -> MessageId {
    MessageId(self.messages.fetch_add(1, Ordering::Relaxed))
  }

  /// Calls the client method `method` of the established session `id`, as
  /// [`Handle::call`] does.
  /// With default options, the call fails with DEADLINE_EXCEEDED if it has no answer
  /// by [`DEFAULT_CALL_DEADLINE`].
  /// Use [`CallOptions::without_deadline`] to wait for the answer without a deadline.
  /// A full call queue still holds the caller for at most one slow-consumer grace period.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  ///
  /// # Errors
  ///
  /// NOT_FOUND with [`nx`](CallError::nx) unless session `id` is established and not yet ended
  /// (§8.8), and the errors of [`Handle::call`].
  pub(crate) async fn call(
    &self,
    id: &SessionId,
    method: &MethodName,
    arguments: Vec<Value>,
    options: CallOptions,
  ) -> Result<Value, CallError<Value>> {
    let handle = self.get(id).ok_or_else(CallError::ended)?;
    handle.call(method, arguments, options).await
  }

  /// Registers `welcomed.id` with `handle` until the returned guard drops. A session with a
  /// `welcomed.user` is also indexed under that user.
  ///
  /// Registering an existing ID replaces its handle and keeps its user, groups and negotiated codec. Resumption
  /// requires an equal principal (§7.5), which has the same user ID (§13.3).
  pub(crate) fn register(&self, Welcomed { id, user, codec }: Welcomed, handle: Handle) -> Registration {
    let mut inner = self.lock();
    inner.registrations += 1;
    let registration = inner.registrations;
    match inner.sessions.entry(id.clone()) {
      MapEntry::Occupied(mut slot) => {
        let current = slot.get_mut();
        current.handle = handle;
        current.registration = registration;
      }
      MapEntry::Vacant(slot) => {
        slot.insert(Entry {
          codec,
          handle,
          registration,
          groups: HashSet::new(),
          user: user.clone(),
        });
        let mut first_user = None;
        if let Some(user) = user
          && inner.users.insert(user.clone(), id.clone()) == Edge::First
        {
          first_user = Some(user);
        }
        self.broker.subscribe(&Topic::Session(id.clone()));
        if let Some(user) = first_user {
          self.broker.subscribe(&Topic::User(user));
        }
        if inner.sessions.len() == 1 {
          self.broker.subscribe(&Topic::All);
        }
      }
    }
    Registration {
      registry: self.clone(),
      id,
      registration,
    }
  }

  fn lock(&self) -> MutexGuard<'_, Inner> {
    self.local.lock()
  }
}

/// A registered session. Dropping it removes the session, once, and only the entry this
/// registration made: a later registration under the same ID stays, even with the same handle.
#[derive(Debug)]
#[must_use = "dropping the registration removes the session"]
pub(crate) struct Registration {
  registry: Registry,
  id: SessionId,
  registration: u64,
}

impl Drop for Registration {
  fn drop(&mut self) {
    self
      .registry
      .lock()
      .remove(&self.id, self.registration, self.registry.broker());
  }
}

#[cfg(test)]
mod tests;
