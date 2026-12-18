//! Lane 0, the control stream: the client's notifications, run one at a time in delivery order
//! (§9.1, §9.2).
//!
//! A NOTIFY is checked when it arrives and dropped with a log line when it names no `notify`
//! method or its arguments do not fit. The rest wait in order; each runs the authorizer and then
//! the handler, and the next starts only once that has completed. The next notification still
//! runs after a panic. The log joins an unexpected error and its sources with `: `. It cuts
//! that text or the panic text to `MAX_INTERNAL_ERROR_MESSAGE` bytes before escaping it.
//! For each method, authorizer panics, handler panics and unexpected errors each get five log
//! lines and one final notice per session, counted apart from calls. Nothing is ever sent back.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use pavia_proto::data::DataLimits;
use pavia_proto::frame::Notify;
use pavia_proto::registry::StatusCode;
use pavia_proto::session_id::SessionId;
use tokio::task::{JoinError, JoinSet};

use super::failures::{Failure, FailureLog, Fault, Scope};
use super::{Failed, Refusal, Refused, arguments, authorized};
use crate::auth::Authorizer;
use crate::methods::{Accepts, Handler, HandlerContext, HandlerError, Kind, MethodName, MethodRegistry, Yields};

type Notifying = Pin<Box<dyn Future<Output = Result<(), Failed<Refused>>> + Send>>;

#[derive(Default)]
pub(super) struct Lane {
  waiting: VecDeque<(MethodName, Notifying)>,
  running: JoinSet<Result<(), Failed<Refused>>>,
  current: Option<MethodName>,
}

impl Lane {
  pub(super) fn end(&mut self) {
    let Self {
      waiting,
      running,
      current,
    } = self;
    drop(std::mem::take(running));
    drop(std::mem::take(waiting));
    current.take();
  }

  pub(super) fn receive<Z: Authorizer + 'static>(
    &mut self,
    notify: &Notify,
    methods: &MethodRegistry<Handler>,
    context: HandlerContext,
    limits: &DataLimits,
    authorizer: &Arc<Z>,
  ) {
    let session = context.session_id().map(SessionId::as_str);
    let Some((name, method)) = methods
      .server_entry(&notify.method)
      .filter(|(_, method)| matches!(method.kind, Kind::Notify))
    else {
      tracing::warn!(session, method = notify.method, "notification to an unknown method dropped");
      return;
    };
    let arguments = match arguments(&notify.data, context.codec(), limits, method) {
      Ok(arguments) => arguments,
      Err(refusal) => {
        tracing::warn!(
          session,
          method = name.as_str(),
          reason = refusal.msg,
          "notification with bad arguments dropped"
        );
        return;
      }
    };
    let (method_name, handler) = (name.clone(), method.handler.clone());
    let authorizer = Arc::clone(authorizer);
    let notifying = Box::pin(async move {
      match authorized(&*authorizer, context.principal(), &method_name).await {
        Ok(true) => {}
        Ok(false) => return Err(Failed::Refused(Refused::Denied(Refusal::denied(context.principal())))),
        Err(payload) => return Err(Failed::Refused(Refused::AuthorizerPanicked(payload))),
      }
      let (yields, accepts) = (Yields::closed(context.codec()), Accepts::closed(context.codec()));
      handler
        .run(context, yields, accepts, arguments)
        .await
        .map(drop)
        .map_err(Failed::Handler)
    });
    self.waiting.push_back((name.clone(), notifying));
    self.start_next();
  }

  pub(super) async fn join(&mut self) -> Option<Result<Result<(), Failed<Refused>>, JoinError>> {
    self.running.join_next().await
  }

  pub(super) fn finished(
    &mut self,
    session: Option<&str>,
    failures: &mut FailureLog,
    joined: Result<Result<(), Failed<Refused>>, JoinError>,
  ) {
    let name = self.current.take().expect("a joined notification was started");
    let method = name.as_str();
    let mut report = |fault: Fault| failures.report(session, Scope::Notification { method: &name }, &fault);
    match joined {
      Ok(Ok(())) => {}
      Ok(Err(Failed::Refused(Refused::Denied(refusal)))) => {
        tracing::warn!(session, method, reason = refusal.msg, "notification not authorized, dropped");
      }
      Ok(Err(Failed::Refused(Refused::AuthorizerPanicked(payload)))) => {
        report(Fault::panic(Failure::AuthorizerPanic, payload));
      }
      Ok(Err(Failed::Handler(HandlerError::Status(status)))) => {
        let code = StatusCode::from(status.code());
        tracing::warn!(
          session,
          method,
          code = ?code,
          msg = status.msg(),
          "notification handler returned an error"
        );
      }
      Ok(Err(Failed::Handler(HandlerError::Unexpected(error)))) => {
        report(Fault::error(Failure::Unexpected, error));
      }
      Ok(Err(Failed::Handler(HandlerError::Closed))) => {}
      Err(error) => {
        if let Ok(payload) = error.try_into_panic() {
          report(Fault::panic(Failure::HandlerPanic, payload));
        }
      }
    }
    self.start_next();
  }

  fn start_next(&mut self) {
    if self.running.is_empty()
      && let Some((method, notifying)) = self.waiting.pop_front()
    {
      self.current = Some(method);
      self.running.spawn(notifying);
    }
  }
}
