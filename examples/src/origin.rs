use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use pavia_server::origin::AllowedOrigins;

/// Allows the bound address and port, plus `localhost` on that port for 127.0.0.1 and ::1.
pub(super) fn for_listener(address: SocketAddr) -> AllowedOrigins {
  let ip = address.ip();
  let socket = SocketAddr::new(ip, address.port());
  let mut entries = vec![format!("http://{socket}")];
  if ip == Ipv4Addr::LOCALHOST || ip == Ipv6Addr::LOCALHOST {
    entries.push(format!("http://localhost:{}", address.port()));
  }
  AllowedOrigins::new(entries).expect("a bound loopback socket is a valid HTTP origin")
}

#[cfg(test)]
mod tests;
