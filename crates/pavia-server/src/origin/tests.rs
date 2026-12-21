use std::net::Ipv6Addr;

use tracing::Level;
use url::Url;

use super::{AllowedOrigins, InvalidOrigin, ipv6_host};
use crate::test_support::capture_log_at;

fn accepts(policy: &AllowedOrigins, value: &str) -> bool {
  policy.allows([value.as_bytes()])
}

#[test]
fn stores_entries_in_the_serializations_browsers_send() {
  for (entry, canonical) in [
    ("HTTPS://App.Example:443", "https://app.example"),
    ("http://App.Example:80", "http://app.example"),
    ("https://app.example:80", "https://app.example:80"),
    ("http://127.1.2.3:1", "http://127.1.2.3:1"),
    ("https://[0:0:0:0:0:0:0:1]:65535", "https://[::1]:65535"),
    ("http://[::ffff:127.0.0.1]", "http://[::ffff:7f00:1]"),
    ("http://[2001:DB8::FF00:42:8329]", "http://[2001:db8::ff00:42:8329]"),
    ("https://xn--mnchen-3ya.de", "https://xn--mnchen-3ya.de"),
    ("https://example.1a", "https://example.1a"),
    ("https://123.0xab.example", "https://123.0xab.example"),
    ("https://a-b", "https://a-b"),
    ("http://a_b", "http://a_b"),
    ("http://-a", "http://-a"),
    ("http://a-", "http://a-"),
    ("https://a-.b", "https://a-.b"),
    ("http://web_app:3000", "http://web_app:3000"),
  ] {
    let allowed = AllowedOrigins::new([entry]).unwrap();
    assert_eq!(Url::parse(entry).unwrap().origin().ascii_serialization(), canonical);
    assert!(accepts(&allowed, canonical), "{entry}");
    assert!(accepts(&allowed, &canonical.to_ascii_uppercase()), "{entry}");
  }
  let ascii = "http://xn--a";
  assert!(Url::parse(ascii).is_err());
  assert!(accepts(&AllowedOrigins::new([ascii]).unwrap(), ascii));
}

#[test]
fn serializes_every_ipv6_zero_run_as_browsers_do() {
  for nonzero in [1, 0xffff] {
    for mask in 0..256 {
      let segments: [u16; 8] = std::array::from_fn(|i| if mask & (1 << i) == 0 { 0 } else { nonzero });
      let address = Ipv6Addr::from(segments);
      let expected = Url::parse(&format!("http://[{address}]"))
        .unwrap()
        .origin()
        .ascii_serialization();
      assert_eq!(format!("http://{}", ipv6_host(address)), expected, "{segments:?}");
    }
  }
}

#[test]
fn rejects_the_entire_configuration_on_an_invalid_entry() {
  for entry in [
    "",
    "*",
    "https://*.example",
    "https://",
    "https://:80",
    "wss://host",
    "file://host",
    "https://host/",
    "https://host/a",
    "https://host?",
    "https://host#x",
    "http://u@host",
    "http://a%2eb",
    "https://h\\ost",
    " https://host",
    "http://host ",
    "http://a b",
    "https://münchen.example",
    "http://a.",
    "http://.a",
    "http://a..b",
    "http://a.123",
    "http://foo.0xab",
    "http://foo.0x",
    "http://1.2.3",
    "http://256.1.1.1",
    "http://0177.0.0.1",
    "http://[fe80::1%lo]",
    "https://::1",
    "https://[::1",
    "http://[::1]a",
    "http://[]",
    "http://[127.0.0.1]",
    "http://host:0",
    "http://host:080",
    "http://host:",
    "http://host:65536",
    "http://host:+1",
    "http://host:8080:80",
    "https://host:443:443",
    "http://host\n\u{1b}",
    "null:80",
  ] {
    let error = AllowedOrigins::new(["https://app.example", entry]).unwrap_err();
    assert_eq!(error, InvalidOrigin(entry.to_owned()));
    assert!(error.to_string().contains(&format!("{entry:?}")));
  }
}

#[test]
fn bounds_an_invalid_entry_at_a_character_boundary() {
  for (kept, suffix) in [
    ("a".repeat(267), "Z"),
    (format!("{}é", "a".repeat(265)), "Z"),
    ("a".repeat(266), "é"),
  ] {
    let entry = format!("{kept}{suffix}");
    let error = AllowedOrigins::new([entry]).unwrap_err();
    assert_eq!(error.0, kept);
    assert!(error.to_string().contains(&format!("{kept:?}")));
  }
}

#[test]
fn bounds_labels_hosts_and_field_bytes() {
  let label = "a".repeat(63);
  let host = format!("{label}.{label}.{label}.{}", "b".repeat(61));
  let entry = format!("https://{host}:65535");
  assert_eq!(entry.len(), 267);
  let policy = AllowedOrigins::new([&entry]).unwrap();
  assert!(accepts(&policy, &entry));
  for invalid in [format!("{entry}0"), format!("http://{host}a"), format!("http://{label}a.com")] {
    assert!(AllowedOrigins::new([&invalid]).is_err());
    assert!(!accepts(&policy, &invalid));
  }
}

#[test]
fn matches_default_port_aliases_without_repairing_requests() {
  let policy = AllowedOrigins::new(["http://host:8080", "https://host:443", "http://[::1]", "NULL"]).unwrap();
  for hit in [
    "http://host:8080",
    "https://host",
    "https://HOST:443",
    "http://[::1]:80",
    "null",
    "NULL",
  ] {
    assert!(accepts(&policy, hit), "{hit}");
  }
  for miss in [
    "http://host",
    "https://host:8080",
    "https://host:80",
    "http://host:8080:80",
    "https://host:443:443",
    "https://host:0443",
    "https://host/",
    " https://host",
    "https://host ",
    "https://host\n",
    "http://[0::1]",
    "https://host https://host",
    "https://host, null",
    "https://host.evil",
    "https://a@host",
    "",
    "null ",
  ] {
    assert!(!accepts(&policy, miss), "{miss:?}");
  }
  assert!(!policy.allows([b"https://host\xff".as_slice()]));
  assert!(!accepts(&AllowedOrigins::default(), "NULL"));
  assert!(AllowedOrigins::default().allows([]));
  assert!(policy.allows([]));
}

#[test]
fn opens_only_loopback_origins_in_development() {
  let policy = AllowedOrigins::new(["https://app.example"]).unwrap();
  let development = policy.clone().allow_loopback_for_development();
  for hit in [
    "http://localhost",
    "HTTP://LOCALHOST:1",
    "https://127.0.0.2:65535",
    "http://127.255.255.255",
    "https://[::1]:80",
  ] {
    assert!(!accepts(&policy, hit));
    assert!(accepts(&development, hit), "{hit}");
  }
  assert!(accepts(&development, "https://app.example"));
  for miss in [
    "null",
    "ftp://localhost",
    "http://a.localhost",
    "https://evilapp.example",
    "https://app.example.evil.test",
    "http://localhost.evil.example",
    "https://localhost.",
    "http://127.0.0.1.evil.example:5173",
    "http://[::1].evil.example",
    "http://[::1%lo]",
    "http://[0::1]",
    "http://[::ffff:7f00:1]",
    "http://127.1",
    "http://0177.0.0.1",
    "http://2130706433",
    "http://126.255.255.255",
    "http://128.0.0.0",
    "http://user@localhost",
    "http://localhost/",
    "http://localhost:0",
    "http://localhost:080",
    "http://localhost:80:80",
    "http://localhost:65536",
    "https://[::1]:",
    "http://localhost?x",
    "http://127.0.0.1#x",
  ] {
    assert!(!accepts(&development, miss), "{miss}");
  }
}

#[test]
fn stops_at_the_second_field_and_logs_only_a_bounded_escaped_first_value() {
  let (log, _guard) = capture_log_at(Level::DEBUG);
  let policy = AllowedOrigins::new(["https://app.example"]).unwrap();
  assert!(accepts(&policy, "https://app.example"));
  assert!(policy.allows([]));
  assert!(log.text().is_empty());
  let first = format!("\n\u{1b}{}Ztruncated", "a".repeat(265));
  let fields = [first.as_bytes(), b"second"]
    .into_iter()
    .chain(std::iter::once_with(|| panic!("third field")));
  assert!(!policy.allows(fields));
  let message = log.text();
  assert_eq!(message.lines().count(), 1);
  let expected = format!(r#"fields="2+" origin="\n\x1b{}""#, "a".repeat(265));
  assert!(message.trim_end().ends_with(&expected), "{message}");
  assert!(!message.contains("truncated") && !message.contains("second"));
  assert!(!message.contains('\u{1b}'));
  assert!(!accepts(&policy, "http://foreign.example"));
  let message = log.text();
  assert_eq!(message.lines().count(), 2);
  assert!(
    message.trim_end().ends_with(r#"fields="1" origin="http://foreign.example""#),
    "{message}"
  );
  for (value, expected) in [
    (
      "https://x.example fields=9 origin=forged",
      r#"origin="https://x.example fields=9 origin=forged""#,
    ),
    (r#"https://x.example"quoted"#, r#"origin="https://x.example\"quoted""#),
  ] {
    assert!(!accepts(&policy, value));
    let message = log.text();
    assert_eq!(message.matches(expected).count(), 1, "{message}");
  }
  assert_eq!(log.text().lines().count(), 4);
}
