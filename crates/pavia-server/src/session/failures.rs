//! Each application stage runs inside [`Caught`] on the task that owns it. The guard starts,
//! polls and drops the future. After a panic it never polls that future again. If dropping
//! a completed future panics, the panic takes precedence over the value it returned. A call
//! aborted at a deadline or by CANCEL leaves a drop failure in its slot for the session to
//! report. A pending authenticator uses the same mechanism at session end.
//!
//! The task encodes its answer and converts each failure into a [`Fault`] before returning.
//! It renders the error and its sources once, tracking where the error's own text ends.
//! [`Bounded`] keeps one character past the byte limit so the log can mark a cut. Once full,
//! it refuses that write and every later write with [`fmt::Error`]. A formatting panic and
//! a formatter that returns an error before the limit leave distinct suffixes within the
//! limit. [`drop_or_forget`] catches a panic while dropping an application value and leaks
//! that second payload to avoid another panic on drop.
//!
//! A formatter that never returns can still block its task. The writer cannot limit
//! memory the formatter allocates internally.
//! A recursive formatter that writes nothing at each level can still overflow the stack
//! and abort the process before the writer sees any text.
//! Even if every error in a source chain writes nothing, the `: ` separator at each level
//! fills the writer within 513 levels.
//!
//! The session uses [`FailureLog::report`] to combine the scope and failure phrase into
//! one line. Each registered method has separate counters by side and failure kind.
//! [`FailureLog::denied_notification`] logs five warnings and one suppression notice per
//! method and session. Denials have their own budget, independent of policy faults.
//! Authentication happens once and uses [`report_authentication`] without a counter.
//! [`super::Disclosure`] chooses the message for the single answer. A stop takes precedence.

use std::any::Any;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use pavia_contract::manifest::escaped_within;
use pavia_proto::session::Config as SessionConfig;

use crate::methods::MethodName;

const MAX_FAILURES_LOGGED: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Failure {
  HandlerPanic,
  AuthorizerPanic,
  AuthorizerError,
  Unexpected,
  Unencodable,
  AuthenticatorPanic,
  ServerPanic,
}

impl Failure {
  fn phrase(self) -> &'static str {
    match self {
      Self::HandlerPanic => "handler panicked",
      Self::AuthorizerPanic => "authorizer panicked",
      Self::AuthorizerError => "authorizer failed",
      Self::Unexpected | Self::Unencodable => "failed unexpectedly",
      Self::AuthenticatorPanic => "panicked",
      Self::ServerPanic => "panicked in server code",
    }
  }
}

#[derive(Debug)]
pub(super) struct Fault {
  failure: Failure,
  text: String,
  own: usize,
}

const LIMIT: usize = SessionConfig::MAX_INTERNAL_ERROR_MESSAGE;
const FALLBACK: &str = "the error panicked while formatted";
const REFUSED: &str = "the error failed to format";

#[derive(Default)]
struct Bounded(String);

impl Write for Bounded {
  fn write_str(&mut self, text: &str) -> fmt::Result {
    self.check_limit()?;
    let end = text.ceil_char_boundary(LIMIT + 1 - self.0.len());
    self.0.push_str(&text[..end]);
    self.check_limit()
  }
}

impl Bounded {
  fn check_limit(&self) -> fmt::Result {
    if self.0.len() > LIMIT { Err(fmt::Error) } else { Ok(()) }
  }

  fn fallback(&mut self, suffix: &str) -> usize {
    self.0.truncate(self.0.floor_char_boundary(LIMIT - suffix.len() - 2));
    let kept = self.0.len();
    if kept != 0 {
      self.0.push_str(": ");
    }
    self.0.push_str(suffix);
    kept
  }
}

impl Fault {
  pub(super) fn error(failure: Failure, error: Box<dyn Error + Send + Sync>) -> Self {
    let mut text = Bounded::default();
    let mut own = None;
    let rendered = catch_unwind(AssertUnwindSafe(|| {
      write!(text, "{error}")?;
      own = Some(text.0.len());
      let mut current: &(dyn Error + 'static) = &*error;
      while text.check_limit().is_ok()
        && let Some(cause) = current.source()
      {
        write!(text, ": {cause}")?;
        current = cause;
      }
      Ok::<_, fmt::Error>(())
    }));
    let fallback = match rendered {
      Err(payload) => {
        drop_or_forget(payload);
        Some(FALLBACK)
      }
      Ok(Err(_)) if text.check_limit().is_ok() => Some(REFUSED),
      _ => None,
    };
    if let Some(suffix) = fallback {
      let kept = text.fallback(suffix);
      own = own.map(|end| end.min(kept));
    }
    drop_or_forget(error);
    let text = text.0;
    let own = own.unwrap_or(text.len()).min(text.len());
    Self { failure, text, own }
  }

  pub(super) fn panic(failure: Failure, payload: Box<dyn Any + Send>) -> Self {
    let mut text = Bounded::default();
    let _ = text.write_str(if failure == Failure::ServerPanic {
      "server code panicked"
    } else {
      panic_message(&*payload)
    });
    drop_or_forget(payload);
    Self {
      failure,
      own: text.0.len(),
      text: text.0,
    }
  }

  pub(super) fn message(&self) -> &str {
    &self.text[..self.own]
  }

  pub(super) fn joined(error: tokio::task::JoinError) -> Option<Self> {
    error
      .try_into_panic()
      .ok()
      .map(|payload| Self::panic(Failure::ServerPanic, payload))
  }
}

fn dropped<T>(value: T) -> std::thread::Result<()> {
  catch_unwind(AssertUnwindSafe(|| drop(value)))
}

fn drop_or_forget<T>(value: T) {
  if let Err(payload) = dropped(value) {
    std::mem::forget(payload);
  }
}

type Stage<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(super) struct Caught<'a, T> {
  stage: Option<Result<Stage<'a, T>, Fault>>,
  failure: Failure,
  slot: Option<Arc<OnceLock<Fault>>>,
}

impl<'a, T> Caught<'a, T> {
  pub(super) fn start(failure: Failure, slot: Option<Arc<OnceLock<Fault>>>, start: impl FnOnce() -> Stage<'a, T>) -> Self {
    let stage = catch_unwind(AssertUnwindSafe(start)).map_err(|payload| Fault::panic(failure, payload));
    Self {
      stage: Some(stage),
      failure,
      slot,
    }
  }
}

impl<T> Future for Caught<'_, T> {
  type Output = Result<T, Fault>;

  fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    let mut stage = self.stage.take().expect("a stage is polled only until ready")?;
    match catch_unwind(AssertUnwindSafe(|| stage.as_mut().poll(cx))) {
      Ok(Poll::Pending) => {
        self.stage = Some(Ok(stage));
        Poll::Pending
      }
      Ok(Poll::Ready(value)) => match dropped(stage) {
        Ok(()) => Poll::Ready(Ok(value)),
        Err(payload) => {
          drop_or_forget(value);
          Poll::Ready(Err(Fault::panic(self.failure, payload)))
        }
      },
      Err(payload) => {
        drop_or_forget(stage);
        Poll::Ready(Err(Fault::panic(self.failure, payload)))
      }
    }
  }
}

impl<T> Drop for Caught<'_, T> {
  fn drop(&mut self) {
    if let Some(Ok(stage)) = self.stage.take()
      && let Err(payload) = dropped(stage)
    {
      let fault = Fault::panic(self.failure, payload);
      if let Some(slot) = &self.slot {
        let _ = slot.set(fault);
      }
    }
  }
}

pub(super) enum Scope<'a> {
  Call { stream: u64, method: &'a MethodName },
  Notification { method: &'a MethodName },
}

pub(super) fn report_authentication(fault: &Fault) {
  tracing::error!(panic = %log_text(&fault.text), "authenticator {}", fault.failure.phrase());
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Category {
  Fault(Failure),
  Denied,
}

#[derive(Default)]
pub(super) struct FailureLog {
  counts: HashMap<(&'static str, MethodName, Category), u8>,
}

impl FailureLog {
  pub(super) fn denied_notification(&mut self, session: Option<&str>, method: &MethodName, refusal: &super::Refusal) {
    if self.admit(session, method, Category::Denied, "notification") {
      tracing::warn!(
        session,
        method = method.as_str(),
        reason = refusal.msg,
        "notification not authorized, dropped"
      );
    }
  }

  pub(super) fn report(&mut self, session: Option<&str>, scope: Scope<'_>, fault: &Fault) {
    let (what, method, stream) = match scope {
      Scope::Call { stream, method } => ("call", method, Some(stream)),
      Scope::Notification { method } => ("notification", method, None),
    };
    if !self.admit(session, method, Category::Fault(fault.failure), what) {
      return;
    }
    let method = method.as_str();
    let text = log_text(&fault.text);
    let phrase = fault.failure.phrase();
    match fault.failure {
      Failure::AuthorizerError | Failure::Unexpected | Failure::Unencodable => {
        tracing::error!(session, stream, method, error = %text, "{what} {phrase}")
      }
      Failure::HandlerPanic | Failure::AuthorizerPanic | Failure::AuthenticatorPanic | Failure::ServerPanic => {
        tracing::error!(session, stream, method, panic = %text, "{what} {phrase}")
      }
    }
  }

  fn admit(&mut self, session: Option<&str>, method: &MethodName, category: Category, what: &'static str) -> bool {
    let count = self.counts.entry((what, method.clone(), category)).or_default();
    if *count < MAX_FAILURES_LOGGED {
      *count += 1;
      return true;
    }
    if *count == MAX_FAILURES_LOGGED {
      *count += 1;
      let method = method.as_str();
      match category {
        Category::Fault(failure) => {
          tracing::error!(session, method, what, failure = ?failure, "no more of these failures are logged")
        }
        Category::Denied => tracing::warn!(
          session,
          method,
          what,
          failure = "Denied",
          "no more of these failures are logged"
        ),
      }
    }
    false
  }
}

fn log_text(text: &str) -> impl fmt::Display + '_ {
  escaped_within(text, SessionConfig::MAX_INTERNAL_ERROR_MESSAGE)
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
  if let Some(text) = payload.downcast_ref::<&str>() {
    text
  } else if let Some(text) = payload.downcast_ref::<String>() {
    text
  } else {
    "the panic payload is not text"
  }
}
