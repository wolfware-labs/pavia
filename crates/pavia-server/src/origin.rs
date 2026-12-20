//! Exact browser origin policies for transport handshakes (§4.1).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};

use thiserror::Error;

const MAX_ORIGIN: usize = 267;

/// An invalid entry in a configured origin list. [`AllowedOrigins::new`]
/// retains at most the first 267 bytes, ending at a character boundary.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid origin {0:?}: expected null or http(s)://host[:port] with an ASCII host")]
pub struct InvalidOrigin(pub String);

/// The browser origins an endpoint accepts. The default denies every present
/// `Origin` field. Requests without the field bypass this check.
///
/// This check does not authenticate clients. A proxy must preserve all Origin
/// fields unchanged. An explicit `null` entry trusts every opaque origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowedOrigins {
  entries: HashSet<String>,
  development: bool,
}

impl AllowedOrigins {
  /// Lists exact HTTP and HTTPS origins, or `null`. Use a host name,
  /// decimal IPv4 or bracketed IPv6. Host labels may contain ASCII letters,
  /// digits, `-` and `_`, including hyphens at either end. Use `xn--` labels
  /// for international names.
  ///
  /// Browsers try to parse a host as IPv4 if its final label consists entirely
  /// of digits or of `0x` or `0X` followed by zero or more hexadecimal digits.
  /// Such labels are invalid at the end of a domain name (`app.123`,
  /// `foo.0xab`) but allowed earlier (`123.0xab.example`).
  ///
  /// `new` refuses the whole list with [`InvalidOrigin`] if an entry has a host
  /// name with an empty label (including a trailing dot), a label longer than
  /// 63 bytes, or more than 253 bytes in total.
  ///
  /// Case and the presence of a default port do not affect matching.
  /// A non-default port must match exactly. Entries and fields are limited
  /// to 267 bytes. The server checks ASCII labels without decoding Punycode.
  ///
  /// # Errors
  ///
  /// [`InvalidOrigin`] for the first invalid entry, including a wildcard,
  /// path, trailing slash, credentials or a port outside 1 through 65535.
  pub fn new(entries: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self, InvalidOrigin> {
    let mut policy = Self::default();
    for entry in entries {
      let entry = entry.as_ref();
      policy
        .insert(entry)
        .ok_or_else(|| InvalidOrigin(entry[..entry.floor_char_boundary(MAX_ORIGIN)].to_owned()))?;
    }
    Ok(policy)
  }

  fn insert(&mut self, entry: &str) -> Option<()> {
    let lower = entry.to_ascii_lowercase();
    if lower == "null" {
      self.entries.insert(lower);
      return Some(());
    }
    let (scheme, host, port) = parts(&lower)?;
    let host = if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
      ipv6_host(ip.parse().ok()?)
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
      ip.to_string()
    } else if dns_name(host) {
      host.to_owned()
    } else {
      return None;
    };
    let default = if scheme == "https" { 443 } else { 80 };
    let port = port.unwrap_or(default);
    if port == default {
      self.entries.insert(format!("{scheme}://{host}"));
    }
    self.entries.insert(format!("{scheme}://{host}:{port}"));
    Some(())
  }

  /// Also accepts HTTP and HTTPS origins on localhost, 127.0.0.0/8 and `[::1]`
  /// on any valid port. Never enable this on a deployed server, including
  /// behind a proxy that connects over loopback.
  #[must_use]
  pub fn allow_loopback_for_development(mut self) -> Self {
    self.development = true;
    self
  }

  /// Checks the raw values of all Origin fields, one slice per field.
  /// A missing field passes. Multiple fields always fail. The value must
  /// match a serialization without trimming, URL repair or DNS resolution.
  #[must_use]
  pub fn allows<'a>(&self, fields: impl IntoIterator<Item = &'a [u8]>) -> bool {
    let mut fields = fields.into_iter();
    let Some(first) = fields.next() else {
      return true;
    };
    let multiple = fields.next().is_some();
    if !multiple && first.len() <= MAX_ORIGIN && first.is_ascii() {
      let mut buffer = [0; MAX_ORIGIN];
      let value = &mut buffer[..first.len()];
      value.copy_from_slice(first);
      value.make_ascii_lowercase();
      let origin = std::str::from_utf8(value).expect("ASCII origin");
      if self.entries.contains(origin) || (self.development && loopback(origin)) {
        return true;
      }
    }
    tracing::debug!(
      fields = if multiple { "2+" } else { "1" },
      origin = %format_args!("\"{}\"", first[..first.len().min(MAX_ORIGIN)].escape_ascii()),
      "refused Origin"
    );
    false
  }
}

fn parts(origin: &str) -> Option<(&str, &str, Option<u16>)> {
  let (scheme, authority) = origin.split_once("://")?;
  if !matches!(scheme, "http" | "https") {
    return None;
  }
  if !authority.ends_with(']')
    && let Some((host, port)) = authority.rsplit_once(':')
  {
    if port.starts_with('0') || !port.bytes().all(|byte| byte.is_ascii_digit()) {
      return None;
    }
    return Some((scheme, host, Some(port.parse().ok()?)));
  }
  Some((scheme, authority, None))
}

fn loopback(origin: &str) -> bool {
  let Some((_, host, _)) = parts(origin) else {
    return false;
  };
  matches!(host, "localhost" | "[::1]") || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

fn dns_name(host: &str) -> bool {
  if host.len() > 253 {
    return false;
  }
  let last = host.rsplit('.').next().unwrap_or_default();
  if last.bytes().all(|b| b.is_ascii_digit())
    || last
      .strip_prefix("0x")
      .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
  {
    return false;
  }
  host.split('.').all(|label| {
    (1..=63).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
  })
}

fn ipv6_host(ip: Ipv6Addr) -> String {
  let segments = ip.segments();
  let mut longest = 0..0;
  let mut start = 0;
  for (index, segment) in segments.iter().enumerate() {
    if *segment != 0 {
      start = index + 1;
    } else if index > start && index + 1 - start > longest.len() {
      longest = start..index + 1;
    }
  }
  let mut host = String::from("[");
  for (index, segment) in segments.iter().enumerate() {
    if longest.contains(&index) {
      if index == longest.start {
        host.push_str("::");
      }
    } else {
      if index != 0 && index != longest.end {
        host.push(':');
      }
      write!(host, "{segment:x}").expect("writing to a String");
    }
  }
  host.push(']');
  host
}

#[cfg(test)]
mod tests;
