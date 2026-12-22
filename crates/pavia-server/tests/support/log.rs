use std::io;
use std::sync::{Arc, Mutex, OnceLock};

use tracing::dispatcher::DefaultGuard;
use tracing::subscriber::NoSubscriber;
use tracing::{Dispatch, Level};

#[derive(Clone, Default)]
pub(crate) struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
  pub(crate) fn text(&self) -> String {
    String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
  }
}

impl io::Write for Captured {
  fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
    self.0.lock().unwrap().extend_from_slice(bytes);
    Ok(bytes.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

/// Captures this thread's log until the guard drops.
///
/// tracing-core asks only the current thread's subscriber for a new callsite's
/// interest while one dispatcher is registered, so a test without a subscriber
/// that reaches a callsite first would disable it for every test. The idle
/// dispatcher kept in `OTHER` makes it ask every registered subscriber instead.
pub(crate) fn capture_log() -> (Captured, DefaultGuard) {
  capture_log_at(Level::INFO)
}

pub(crate) fn capture_log_at(level: Level) -> (Captured, DefaultGuard) {
  static OTHER: OnceLock<Dispatch> = OnceLock::new();
  OTHER.get_or_init(|| Dispatch::new(NoSubscriber::default()));
  let log = Captured::default();
  let writer = log.clone();
  let subscriber = tracing_subscriber::fmt()
    .with_max_level(level)
    .with_ansi(false)
    .with_writer(move || writer.clone())
    .finish();
  (log, tracing::subscriber::set_default(subscriber))
}
