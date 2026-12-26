use std::net::SocketAddr;

use hyper::HeaderMap;
use hyper::header::{self, HeaderValue};
use pavia_proto::frame::{Auth, Token};

use super::{Authenticator, Permissive, Principal, RequestContext};

fn context(cookies: &[&'static str]) -> RequestContext {
  let mut headers = HeaderMap::new();
  headers.insert("x-pavia-test", HeaderValue::from_static("yes"));
  for &cookie in cookies {
    headers.append(header::COOKIE, HeaderValue::from_static(cookie));
  }
  RequestContext::new(
    &headers,
    hyper::http::Extensions::new(),
    Some(SocketAddr::from(([192, 0, 2, 7], 40_000))),
  )
}

#[test]
fn compares_principals_by_stable_id_and_user() {
  let equal = [
    (Principal::for_user("u-42"), Principal::for_user("u-42")),
    (
      Principal::for_user("u-1").with_id("key-7"),
      Principal::for_user("u-1").with_id("key-7"),
    ),
    (Principal::anonymous(), Principal::anonymous()),
  ];
  for (left, right) in equal {
    assert_eq!(left, right);
  }
  let different = [
    (
      Principal::for_user("u-1").with_id("key-7"),
      Principal::for_user("u-1").with_id("key-8"),
    ),
    (Principal::anonymous().with_id("a"), Principal::anonymous().with_id("b")),
    (
      Principal::for_user("u-1").with_id("key-7"),
      Principal::for_user("u-2").with_id("key-7"),
    ),
    (Principal::for_user("u-42"), Principal::for_user("u-43")),
    (Principal::for_user("u-42"), Principal::anonymous()),
    (
      Principal::for_user("u-42").with_id("key-7"),
      Principal::anonymous().with_id("key-7"),
    ),
  ];
  for (left, right) in different {
    assert_ne!(left, right);
  }
}

#[test]
fn reports_an_anonymous_principal() {
  let anonymous = Principal::anonymous();
  assert!(anonymous.is_anonymous());
  assert_eq!((anonymous.id(), anonymous.user()), (None, None));
  let user = Principal::for_user("u-42").with_id("key-7");
  assert!(!user.is_anonymous());
  assert_eq!((user.id(), user.user()), (Some("key-7"), Some("u-42")));
}

#[test]
fn reads_headers_cookies_and_the_peer() {
  let context = context(&["theme=dark; session=c00kie", "flag=x=y"]);
  assert_eq!(context.header("X-Pavia-Test"), Some(&b"yes"[..]));
  assert_eq!(context.header("x-missing"), None);
  assert_eq!(context.header("not a header name"), None);
  assert_eq!(context.cookie("session"), Some("c00kie"));
  assert_eq!(context.cookie("theme"), Some("dark"));
  assert_eq!(context.cookie("flag"), Some("x=y"));
  assert_eq!(context.cookie("sess"), None);
  assert_eq!(context.peer(), Some(SocketAddr::from(([192, 0, 2, 7], 40_000))));
}

#[test]
fn reads_an_inserted_extension_by_type() {
  let mut extensions = hyper::http::Extensions::new();
  extensions.insert(7_u64);
  let context = RequestContext::new(&HeaderMap::new(), extensions, None);
  assert_eq!(context.extension::<u64>(), Some(&7));
  assert_eq!(context.extension::<u128>(), None);
}

#[test]
fn uses_first_cookie_and_skips_invalid_lines() {
  let mut headers = HeaderMap::new();
  headers.append(header::COOKIE, HeaderValue::from_bytes(b"sid=ignored; x=\xff").unwrap());
  headers.append(header::COOKIE, HeaderValue::from_static("theme=light; sid=first"));
  headers.append(header::COOKIE, HeaderValue::from_static("sid=second"));
  let context = RequestContext::new(&headers, hyper::http::Extensions::new(), None);
  assert_eq!(context.cookie("sid"), Some("first"));
  assert_eq!(context.cookie("x"), None);
}

#[test]
fn stops_at_first_excess() {
  let name = header::COOKIE;
  let empty = HeaderValue::from_static("");
  let width = 32 + name.as_str().len();
  assert_eq!(super::MAX_REQUEST_HEADER_BYTES, 65536);
  let fill = HeaderValue::from_bytes(&vec![b'a'; 65536 - 2 * width]).unwrap();
  let exact = [(&name, &fill), (&name, &empty)];
  assert!(super::headers_fit(exact.into_iter()));
  let fields = exact
    .into_iter()
    .chain([(&name, &empty)])
    .chain(std::iter::from_fn(|| panic!("read past excess")));
  assert!(!super::headers_fit(fields));
}

#[test]
fn preserves_order_bytes_and_sensitivity() {
  let mut headers = HeaderMap::new();
  let mut first = HeaderValue::from_bytes(b"first\xff").unwrap();
  first.set_sensitive(true);
  headers.append("x-value", first);
  headers.append("x-value", HeaderValue::from_static(""));
  headers.append("x-value", HeaderValue::from_static("last"));
  let copied = super::copy_headers(&headers);
  let mut values = copied.get_all("x-value").iter();
  let first = values.next().unwrap();
  assert_eq!(first.as_bytes(), b"first\xff");
  assert!(first.is_sensitive());
  assert_eq!(values.next().unwrap(), "");
  let last = values.next().unwrap();
  assert_eq!(last, "last");
  assert!(!last.is_sensitive());
  assert!(values.next().is_none());
}

#[test]
fn never_prints_credentials() {
  let mut request = context(&["session=c00kie", "next=second-marker"]);
  request
    .headers
    .insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer auth-marker"));
  for printed in [format!("{request:?}"), format!("{request:#?}")] {
    assert!(
      printed.trim_end().strip_suffix('}').unwrap().trim_end().ends_with(".."),
      "{printed}"
    );
    assert!(printed.contains("cookie") && printed.contains("x-pavia-test"));
    for value in ["c00kie", "second-marker", "auth-marker", "yes"] {
      assert!(!printed.contains(value));
    }
  }
  let auth = Auth {
    scheme: "bearer".into(),
    token: Token::Text("t0ken-value".into()),
  };
  assert!(!format!("{auth:?}").contains("t0ken-value"));
}

#[tokio::test]
async fn accepts_everyone_as_anonymous_with_the_permissive_authenticator() {
  let auth = Auth {
    scheme: "bearer".into(),
    token: Token::Text("anything".into()),
  };
  for auth in [None, Some(&auth)] {
    let principal = Permissive.authenticate(auth, &context(&[])).await;
    assert_eq!(principal.map(|principal| principal.is_anonymous()), Ok(true));
  }
  assert!(Permissive.schemes().is_empty());
}
