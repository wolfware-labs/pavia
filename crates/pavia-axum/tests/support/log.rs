use std::sync::{Arc, Mutex, OnceLock};

use tracing::Dispatch;
use tracing::subscriber::NoSubscriber;

pub fn capture_log() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
  static OTHER: OnceLock<Dispatch> = OnceLock::new();
  OTHER.get_or_init(|| Dispatch::new(NoSubscriber::default()));
  let log = Arc::new(Mutex::new(Vec::new()));
  let writer = Arc::clone(&log);
  let subscriber = tracing_subscriber::fmt()
    .with_ansi(false)
    .with_writer(move || Log(Arc::clone(&writer)))
    .finish();
  (log, tracing::subscriber::set_default(subscriber))
}

struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
    self.0.lock().unwrap().extend_from_slice(bytes);
    Ok(bytes.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}
