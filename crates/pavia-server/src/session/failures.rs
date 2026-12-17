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
}

#[derive(Default)]
pub(super) struct FailureLog {
  counts: HashMap<(MethodName, Failure), u8>,
}

impl FailureLog {
  pub(super) fn admit(&mut self, session: Option<&str>, method: &MethodName, failure: Failure, what: &'static str) -> bool {
    let count = self.counts.entry((method.clone(), failure)).or_default();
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

pub(super) fn log_text(text: &str) -> impl fmt::Display + '_ {
  escaped_within(text, SessionConfig::MAX_INTERNAL_ERROR_MESSAGE)
}

pub(super) fn error_chain(error: &(dyn Error + 'static)) -> String {
  let mut text = error.to_string();
  let mut current = error;
  while text.len() <= SessionConfig::MAX_INTERNAL_ERROR_MESSAGE
    && let Some(cause) = current.source()
  {
    write!(text, ": {cause}").expect("writing to a string cannot fail");
    current = cause;
  }
  text
}

pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
  if let Some(text) = payload.downcast_ref::<&str>() {
    text
  } else if let Some(text) = payload.downcast_ref::<String>() {
    text
  } else {
    "the panic payload is not text"
  }
}
