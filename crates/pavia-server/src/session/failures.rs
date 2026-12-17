use std::any::Any;
use std::collections::HashMap;

use crate::methods::MethodName;

const MAX_FAILURES_LOGGED: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Failure {
  Panic,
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

pub(super) fn panic_message(payload: &(dyn Any + Send)) -> &str {
  if let Some(text) = payload.downcast_ref::<&str>() {
    text
  } else if let Some(text) = payload.downcast_ref::<String>() {
    text
  } else {
    "the panic payload is not text"
  }
}
