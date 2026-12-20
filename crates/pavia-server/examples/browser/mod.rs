use std::net::SocketAddr;

use pavia_server::origin::AllowedOrigins;

pub(super) fn origins(address: SocketAddr) -> AllowedOrigins {
  let policy = AllowedOrigins::default();
  if address.ip().is_loopback() {
    policy.allow_loopback_for_development()
  } else {
    policy
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn accepts_a_separate_loopback_page_only_on_loopback_listeners() {
    for (listener, allowed) in [
      ("127.0.0.1:8000", true),
      ("[::1]:8000", true),
      ("127.0.0.2:8000", true),
      ("0.0.0.0:8000", false),
      ("[::]:8000", false),
      ("192.0.2.1:8000", false),
    ] {
      let policy = super::origins(listener.parse().unwrap());
      assert_eq!(policy.allows([b"http://localhost:5173".as_slice()]), allowed, "{listener}");
      assert!(!policy.allows([b"http://foreign.example".as_slice()]));
    }
  }
}
