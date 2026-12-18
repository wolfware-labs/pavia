//! Each session counts failures by registered method and failure kind, separately for calls
//! and notifications. The registry bounds the number of method keys. [`FailureLog::admit`]
//! allows five log lines per pair, writes one closing line on the sixth failure and silences
//! later failures for that pair.
//!
//! [`panic_message`] borrows the text of a `&str` or `String` payload and returns a fixed
//! message for any other type.

use std::any::Any;
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{self, Write};

use pavia_contract::manifest::escaped_within;
use pavia_proto::session::Config as SessionConfig;

use crate::methods::MethodName;

const MAX_FAILURES_LOGGED: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Failure {
  HandlerPanic,
  AuthorizerPanic,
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

impl Fault {
  pub(super) fn error(failure: Failure, error: Box<dyn Error + Send + Sync>) -> Self {
    let mut text = error.to_string();
    let own = text.len();
    let mut current: &(dyn Error + 'static) = &*error;
    while text.len() <= SessionConfig::MAX_INTERNAL_ERROR_MESSAGE
      && let Some(cause) = current.source()
    {
      write!(text, ": {cause}").expect("writing to a string cannot fail");
      current = cause;
    }
    Self { failure, text, own }
  }

  pub(super) fn panic(failure: Failure, payload: Box<dyn Any + Send>) -> Self {
    let text = if failure == Failure::ServerPanic {
      "server code panicked"
    } else {
      panic_message(&*payload)
    };
    Self {
      failure,
      text: text.to_owned(),
      own: text.len(),
    }
  }

  pub(super) fn message(&self) -> &str {
    &self.text[..self.own]
  }
}

pub(super) enum Scope<'a> {
  Call { stream: u64, method: &'a MethodName },
  Notification { method: &'a MethodName },
}

pub(super) fn report_authentication(fault: &Fault) {
  tracing::error!(panic = %log_text(&fault.text), "authenticator {}", fault.failure.phrase());
}

#[derive(Default)]
pub(super) struct FailureLog {
  counts: HashMap<(&'static str, MethodName, Failure), u8>,
}

impl FailureLog {
  pub(super) fn report(&mut self, session: Option<&str>, scope: Scope<'_>, fault: &Fault) {
    let (what, method, stream) = match scope {
      Scope::Call { stream, method } => ("call", method, Some(stream)),
      Scope::Notification { method } => ("notification", method, None),
    };
    if !self.admit(session, method, fault.failure, what) {
      return;
    }
    let method = method.as_str();
    let text = log_text(&fault.text);
    let phrase = fault.failure.phrase();
    match fault.failure {
      Failure::Unexpected | Failure::Unencodable => tracing::error!(session, stream, method, error = %text, "{what} {phrase}"),
      _ => tracing::error!(session, stream, method, panic = %text, "{what} {phrase}"),
    }
  }

  fn admit(&mut self, session: Option<&str>, method: &MethodName, failure: Failure, what: &'static str) -> bool {
    let count = self.counts.entry((what, method.clone(), failure)).or_default();
    if *count < MAX_FAILURES_LOGGED {
      *count += 1;
      return true;
    }
    if *count == MAX_FAILURES_LOGGED {
      *count += 1;
      tracing::error!(session, method = method.as_str(), what, failure = ?failure, "no more of these failures are logged");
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
