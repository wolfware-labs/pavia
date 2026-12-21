//! Lane 0, the control stream: the client's notifications, run one at a time in delivery order
//! (§9.1, §9.2).
//!
//! The lane drops unknown and wrong-kind methods on arrival. It queues encoded arguments
//! and metadata in delivery order. At the head of the queue it decodes the arguments, drops
//! invalid notifications with a warning and runs the authorizer before the handler. The next
//! notification still runs after a panic. See the [session's failure rules](super::failures).
//! A notification never gets an answer.

use std::collections::VecDeque;
use std::sync::Arc;

use bytes::Bytes;
use pavia_proto::data::{DataLimits, Value};
use pavia_proto::frame::{Meta, MetaValue, Notify};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::ValidConfig;
use pavia_proto::session_id::SessionId;
use tokio::task::{JoinError, JoinSet};

use super::failures::{Caught, Failure, FailureLog, Fault, Scope};
use super::{Refusal, Refused, arguments, authorize};
use crate::auth::{Authorizer, MethodRequest};
use crate::methods::{Accepts, Handler, HandlerContext, HandlerError, Kind, MethodEntry, MethodName, MethodRegistry, Yields};

pub(super) enum Notified {
  Done,
  Denied(Refusal),
  Status { code: StatusCode, msg: String },
  Closed,
  Faulted(Fault),
}

const NOTIFY_ENTRY_BYTES: usize = 256;
const NOTIFY_META_ENTRY_BYTES: usize = 64;

fn notification_bytes(notify: &Notify) -> Option<usize> {
  let mut bytes = NOTIFY_ENTRY_BYTES
    .checked_add(notify.method.len())?
    .checked_add(notify.data.len())?;
  if let Some(meta) = &notify.meta {
    for (name, value) in meta {
      let len = match value {
        MetaValue::Text(text) => text.len(),
        MetaValue::Bytes(data) => data.len(),
      };
      bytes = bytes
        .checked_add(NOTIFY_META_ENTRY_BYTES)?
        .checked_add(name.as_str().len())?
        .checked_add(len)?;
    }
  }
  Some(bytes)
}

struct Waiting<'a> {
  name: &'a MethodName,
  method: &'a MethodEntry<Handler>,
  context: HandlerContext,
  data: Bytes,
  meta: Option<Meta>,
  bytes: usize,
}

pub(super) struct Lane<'a> {
  max_pending: usize,
  max_bytes: usize,
  queued_bytes: usize,
  waiting: VecDeque<Waiting<'a>>,
  running: JoinSet<Notified>,
  current: Option<&'a MethodName>,
}

impl<'a> Lane<'a> {
  pub(super) fn new(config: &ValidConfig) -> Self {
    Self {
      max_pending: config.max_pending_notifications(),
      max_bytes: config.max_pending_notify_bytes(),
      queued_bytes: 0,
      waiting: VecDeque::new(),
      running: JoinSet::new(),
      current: None,
    }
  }

  fn check_capacity(&self, bytes: usize) -> Result<usize, CloseCode> {
    let total = self.queued_bytes.checked_add(bytes).ok_or(CloseCode::LimitExceeded)?;
    if self.waiting.len() >= self.max_pending || (!self.waiting.is_empty() && total > self.max_bytes) {
      return Err(CloseCode::LimitExceeded);
    }
    Ok(total)
  }

  pub(super) fn end(&mut self) {
    drop(std::mem::take(&mut self.running));
    drop(std::mem::take(&mut self.waiting));
    self.queued_bytes = 0;
    self.current.take();
  }

  pub(super) fn receive<Z: Authorizer + 'static>(
    &mut self,
    notify: Notify,
    methods: &'a MethodRegistry<Handler>,
    context: HandlerContext,
    limits: &DataLimits,
    authorizer: &Arc<Z>,
  ) -> Result<(), CloseCode> {
    let session = context.session_id().map(SessionId::as_str);
    let Some((name, method)) = methods
      .server_entry(&notify.method)
      .filter(|(_, method)| matches!(method.kind(), Kind::Notify))
    else {
      tracing::warn!(session, method = notify.method, "notification to an unknown method dropped");
      return Ok(());
    };
    let bytes = notification_bytes(&notify).ok_or(CloseCode::LimitExceeded)?;
    let total = self.check_capacity(bytes)?;
    let data = if self.running.is_empty() {
      notify.data
    } else {
      Bytes::copy_from_slice(&notify.data)
    };
    self.waiting.push_back(Waiting {
      name,
      method,
      context,
      data,
      meta: notify.meta,
      bytes,
    });
    self.queued_bytes = total;
    self.start_next(limits, authorizer);
    Ok(())
  }

  pub(super) async fn join(&mut self) -> Option<Result<Notified, JoinError>> {
    self.running.join_next().await
  }

  pub(super) fn finished<Z: Authorizer + 'static>(
    &mut self,
    session: Option<&str>,
    failures: &mut FailureLog,
    joined: Result<Notified, JoinError>,
    limits: &DataLimits,
    authorizer: &Arc<Z>,
  ) {
    let name = self.current.take().expect("a joined notification was started");
    let method = name.as_str();
    let outcome = joined.unwrap_or_else(|error| Fault::joined(error).map_or(Notified::Closed, Notified::Faulted));
    match outcome {
      Notified::Done | Notified::Closed => {}
      Notified::Denied(refusal) => failures.denied_notification(session, name, &refusal),
      Notified::Status { code, msg } => {
        tracing::warn!(session, method, code = ?code, msg, "notification handler returned an error");
      }
      Notified::Faulted(fault) => failures.report(session, Scope::Notification { method: name }, &fault),
    }
    self.start_next(limits, authorizer);
  }

  fn start_next<Z: Authorizer + 'static>(&mut self, limits: &DataLimits, authorizer: &Arc<Z>) {
    while self.running.is_empty()
      && let Some(next) = self.waiting.pop_front()
    {
      self.queued_bytes -= next.bytes;
      let arguments = match arguments(&next.data, next.context.codec(), limits, next.method) {
        Ok(arguments) => arguments,
        Err(refusal) => {
          tracing::warn!(
            session = next.context.session_id().map(SessionId::as_str),
            method = next.name.as_str(),
            reason = refusal.msg,
            "notification with bad arguments dropped"
          );
          continue;
        }
      };
      self.current = Some(next.name);
      self.running.spawn(run(
        next.name.clone(),
        next.method.handler().clone(),
        next.context,
        arguments,
        next.meta,
        Arc::clone(authorizer),
      ));
    }
  }
}

async fn run<Z: Authorizer>(
  method_name: MethodName,
  handler: Handler,
  context: HandlerContext,
  arguments: Vec<Value>,
  meta: Option<Meta>,
  authorizer: Arc<Z>,
) -> Notified {
  let request = MethodRequest::new(context.principal(), &method_name)
    .with_meta(meta.as_ref())
    .with_arguments(&arguments);
  match authorize(&*authorizer, request, None).await {
    Ok(()) => {}
    Err(Refused::Denied(refusal)) => return Notified::Denied(refusal),
    Err(Refused::Faulted(fault)) => return Notified::Faulted(fault),
  }
  drop(meta);
  let (yields, accepts) = (Yields::closed(context.codec()), Accepts::closed(context.codec()));
  let running = Caught::start(Failure::HandlerPanic, None, || {
    handler.run(context, yields, accepts, arguments)
  });
  match running.await {
    Ok(Ok(_)) => Notified::Done,
    Ok(Err(HandlerError::Status(status))) => {
      let (code, msg, _, _) = status.into_parts();
      Notified::Status { code: code.into(), msg }
    }
    Ok(Err(HandlerError::Unexpected(error))) => Notified::Faulted(Fault::error(Failure::Unexpected, error)),
    Ok(Err(HandlerError::Closed)) => Notified::Closed,
    Err(fault) => Notified::Faulted(fault),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn notification_queue_limits_refuse_a_byte_counter_overflow() {
    let mut lane = Lane::new(&ValidConfig::default());
    lane.queued_bytes = usize::MAX - 1;
    assert_eq!(lane.check_capacity(2), Err(CloseCode::LimitExceeded));
  }
}
