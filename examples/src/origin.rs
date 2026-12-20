use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use pavia_server::origin::{AllowedOrigins, InvalidOrigin};

pub(super) fn for_listener(address: SocketAddr) -> Result<AllowedOrigins, InvalidOrigin> {
  let ip = address.ip();
  let socket = SocketAddr::new(ip, address.port());
  let mut entries = vec![format!("http://{socket}")];
  if ip == Ipv4Addr::LOCALHOST || ip == Ipv6Addr::LOCALHOST {
    entries.push(format!("http://localhost:{}", address.port()));
  }
  AllowedOrigins::new(entries)
}

#[cfg(test)]
mod tests;
