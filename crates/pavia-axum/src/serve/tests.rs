#[cfg(unix)]
#[path = "../../tests/support/log.rs"]
mod log;

use std::io::{Error, ErrorKind};
use std::time::Duration;

use super::{AcceptAction, accept, accept_action};

#[test]
fn skips_connection_errors() {
  for kind in [
    ErrorKind::ConnectionAborted,
    ErrorKind::ConnectionReset,
    ErrorKind::ConnectionRefused,
  ] {
    assert_eq!(accept_action(&Error::from(kind)), AcceptAction::Skip);
  }
}

#[cfg(unix)]
#[test]
fn waits_for_resources() {
  for code in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
    assert_eq!(accept_action(&Error::from_raw_os_error(code)), AcceptAction::Wait);
  }
}

#[test]
fn returns_other_accept_errors() {
  for kind in [ErrorKind::InvalidInput, ErrorKind::PermissionDenied] {
    assert_eq!(accept_action(&Error::from(kind)), AcceptAction::Return);
  }
  #[cfg(unix)]
  assert_eq!(accept_action(&Error::from_raw_os_error(libc::EBADF)), AcceptAction::Return);
}

#[tokio::test(start_paused = true)]
async fn retries_a_connection_error_without_delay() {
  let mut attempts = [Err(Error::from(ErrorKind::ConnectionReset)), Ok(())].into_iter();
  let start = tokio::time::Instant::now();
  accept(|| std::future::ready(attempts.next().unwrap())).await.unwrap();
  assert_eq!(start.elapsed(), Duration::ZERO);
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn waits_on_each_resource_error_and_logs_once_per_burst() {
  let (log, _guard) = log::capture_log();
  for burst in 1..=2 {
    let mut attempts = [
      Err(Error::from_raw_os_error(libc::EMFILE)),
      Err(Error::from_raw_os_error(libc::ENOBUFS)),
      Ok(()),
    ]
    .into_iter();
    let start = tokio::time::Instant::now();
    let mut times = Vec::new();
    accept(|| {
      times.push(start.elapsed());
      std::future::ready(attempts.next().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(times, [Duration::ZERO, Duration::from_secs(1), Duration::from_secs(2)]);
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert_eq!(
      text
        .lines()
        .filter(|line| line.contains("ERROR") && line.contains("accept failed, retrying"))
        .count(),
      burst,
      "{text}"
    );
  }
}
