use http_body_util::BodyExt;
use hyper::body::Body;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, StatusCode, Version};
use pavia_proto::contract::Fingerprint;

use super::{Handshake, Published, Route, contract_response, handshake, route};
use crate::origin::AllowedOrigins;
use crate::test_support::{CONTRACT, PATH};

const BODY: &str = r#"{"name":"example"}"#;

fn published() -> Published {
  Published::new(BODY.to_owned(), Fingerprint::new([0xab; 32]))
}

fn etag() -> String {
  format!("\"{}\"", "ab".repeat(32))
}

#[test]
fn selects_only_the_endpoint_and_the_exact_contract_path() {
  let endpoint = PATH;
  assert_eq!(route(endpoint, PATH), Some(Route::Endpoint));
  assert_eq!(route(endpoint, CONTRACT), Some(Route::Contract));
  for path in [
    "/rt/",
    "/rt/.well-known/pavia/contract/",
    "/rt/.well-known/pavia/Contract",
    "/rt/.well-known/pavia/../pavia/contract",
    "/rt/.well-known/pavia/./contract",
    "/rt/%2Ewell-known/pavia/contract",
    "/rtx",
    "/rt/.well-known/pavia/contractx",
    "/other",
  ] {
    assert_eq!(route(endpoint, path), None, "{path}");
  }
}

#[test]
fn joins_a_root_endpoint_and_the_contract_path_with_one_slash() {
  let endpoint = "/";
  assert_eq!(route(endpoint, "/"), Some(Route::Endpoint));
  assert_eq!(route(endpoint, "/.well-known/pavia/contract"), Some(Route::Contract));
  let unexpected: Vec<_> = [
    "//.well-known/pavia/contract",
    "/.well-known/pavia/contract/",
    "/.well-known/pavia/Contract",
    "/%2Ewell-known/pavia/contract",
    "/.well-known/pavia/contractx",
    "/rt",
    "//",
    "/x/.well-known/pavia/contract",
  ]
  .into_iter()
  .filter(|path| route(endpoint, path).is_some())
  .collect();
  assert!(unexpected.is_empty(), "{unexpected:?}");
}

#[test]
fn joins_a_trailing_slash_endpoint_and_the_contract_path_with_one_slash() {
  let endpoint = "/rt/";
  assert_eq!(route(endpoint, "/rt/"), Some(Route::Endpoint));
  assert_eq!(route(endpoint, CONTRACT), Some(Route::Contract));
  for path in ["/rt", "/rt//.well-known/pavia/contract", "/rt/.well-known/pavia/contract/"] {
    assert_eq!(route(endpoint, path), None, "{path}");
  }
}

#[test]
fn keeps_the_extra_slash_in_a_double_slash_endpoint() {
  let endpoint = "/rt//";
  assert_eq!(route(endpoint, CONTRACT), None);
  assert_eq!(route(endpoint, "/rt//.well-known/pavia/contract"), Some(Route::Contract));
}

const ALLOWED: &str = "https://app.example";
const FOREIGN: &str = "https://foreign.example";

#[test]
fn refuses_early_data_before_method_origin_or_upgrade_detection() {
  let origins = AllowedOrigins::default();
  for (version, method) in [
    (Version::HTTP_11, Method::GET),
    (Version::HTTP_2, Method::GET),
    (Version::HTTP_3, Method::POST),
    (Version::HTTP_2, Method::CONNECT),
    (Version::HTTP_3, Method::CONNECT),
  ] {
    let request = Request::builder()
      .uri(PATH)
      .version(version)
      .method(method)
      .header("early-data", "1")
      .header(header::ORIGIN, FOREIGN)
      .body(())
      .unwrap();
    let refusal = handshake(&request, &origins, |_| panic!("checked upgrade before early data")).unwrap_err();
    assert_eq!(refusal.status(), StatusCode::TOO_EARLY, "{request:?}");
    assert!(refusal.headers().is_empty(), "{request:?}");
  }
}

#[test]
fn requires_connect_before_checking_origin() {
  for (version, method) in [(Version::HTTP_2, Method::GET), (Version::HTTP_3, Method::POST)] {
    let request = Request::builder()
      .uri(PATH)
      .version(version)
      .method(method)
      .header(header::ORIGIN, FOREIGN)
      .body(())
      .unwrap();
    let refusal = handshake(&request, &AllowedOrigins::default(), |_| {
      panic!("checked upgrade before method")
    })
    .unwrap_err();
    assert_eq!(refusal.status(), StatusCode::METHOD_NOT_ALLOWED, "{version:?}");
    assert_eq!(refusal.headers().len(), 1);
    assert_eq!(refusal.headers()[header::ALLOW], "CONNECT");
  }
}

#[test]
fn checks_all_origins_before_returning_a_handshake_and_closes_only_an_upgrade() {
  let origins = AllowedOrigins::new([ALLOWED]).unwrap();
  for (version, method, expected) in [
    (Version::HTTP_11, Method::GET, Handshake::Upgrade),
    (Version::HTTP_2, Method::CONNECT, Handshake::Connect),
    (Version::HTTP_3, Method::CONNECT, Handshake::Connect),
  ] {
    for fields in [&[][..], &[ALLOWED], &[FOREIGN], &[ALLOWED, ALLOWED]] {
      let mut request = Request::builder().uri(PATH).version(version).method(method.clone());
      for value in fields {
        request = request.header(header::ORIGIN, *value);
      }
      let request = request.body(()).unwrap();
      let result = handshake(&request, &origins, |r| r.version() == Version::HTTP_11);
      if fields.is_empty() || fields == [ALLOWED] {
        assert_eq!(result.unwrap(), expected, "{version:?} {fields:?}");
      } else {
        let refusal = result.unwrap_err();
        assert_eq!(refusal.status(), StatusCode::FORBIDDEN, "{version:?} {fields:?}");
        if version == Version::HTTP_11 {
          assert_eq!(refusal.headers().len(), 1);
          assert_eq!(refusal.headers()[header::CONNECTION], "close");
        } else {
          assert!(refusal.headers().is_empty(), "{version:?}");
        }
      }
    }
  }
}

#[test]
fn leaves_plain_http1_to_the_binding_without_checking_origin() {
  for version in [Version::HTTP_10, Version::HTTP_11] {
    let request = Request::get(PATH)
      .version(version)
      .header(header::ORIGIN, FOREIGN)
      .body(())
      .unwrap();
    assert_eq!(
      handshake(&request, &AllowedOrigins::default(), |_| false).unwrap(),
      Handshake::None
    );
  }
}

#[test]
fn answers_the_contract_path_alike_on_every_http_version() {
  let published = published();
  let tag = etag();
  for version in [Version::HTTP_10, Version::HTTP_11, Version::HTTP_2, Version::HTTP_3] {
    let request = Request::get(CONTRACT).version(version).body(()).unwrap();
    let response = contract_response(Some(&published), &request);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ETAG], tag);
    for method in [Method::GET, Method::HEAD, Method::POST, Method::CONNECT] {
      let request = Request::builder().method(method).version(version).body(()).unwrap();
      let response = contract_response(None, &request);
      assert_eq!(response.status(), StatusCode::NOT_FOUND);
      assert!(response.body().is_end_stream());
      assert!(!response.headers().contains_key(header::ETAG));
    }
  }
}

#[tokio::test]
async fn ignores_a_malformed_if_none_match_field() {
  let published = published();
  let tag = etag();
  for values in [
    vec!["*,".to_string()],
    vec!["*, \"x\"".to_string()],
    vec!["\"x\", *".to_string()],
    vec![format!("*, {tag}")],
    vec!["*".to_string(), tag.clone()],
    vec![format!("w/\"x\", {tag}")],
    vec![format!("{tag}, \"unterminated")],
    vec![format!("\"x\" {tag}")],
    vec![format!("\"a b\", {tag}")],
    vec![format!("\"x\"tail, {tag}")],
    vec![tag.clone(), "w/\"x\"".to_string()],
    vec!["\"unterminated".to_string(), tag.clone()],
    vec![tag.clone(), "*".to_string()],
  ] {
    let mut request = Request::get(CONTRACT);
    for value in &values {
      request = request.header(header::IF_NONE_MATCH, value);
    }
    let response = contract_response(Some(&published), &request.body(()).unwrap());
    assert_eq!(response.status(), StatusCode::OK, "{values:?}");
    assert_eq!(response.headers()[header::ETAG], tag);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), BODY);
  }
}

#[test]
fn accepts_obs_text_inside_an_if_none_match_tag() {
  let tag = HeaderValue::from_static("\"match\"");
  let mut headers = hyper::HeaderMap::new();
  headers.insert(
    header::IF_NONE_MATCH,
    HeaderValue::from_bytes(b"\"\x80\xff\", \"match\"").unwrap(),
  );
  assert!(super::not_modified(&headers, &tag));
}

#[tokio::test]
async fn serves_the_manifest_when_no_tag_matches() {
  let published = published();
  let tag = etag();
  for value in [
    HeaderValue::from_static("\"different\""),
    HeaderValue::from_str(&tag.to_ascii_uppercase()).unwrap(),
    HeaderValue::from_str(tag.trim_matches('"')).unwrap(),
    HeaderValue::from_str(&format!("w/{tag}")).unwrap(),
    HeaderValue::from_str(&format!("W/W/{tag}")).unwrap(),
    HeaderValue::from_static("**"),
    HeaderValue::from_str(&format!("{tag}x")).unwrap(),
    HeaderValue::from_str(&format!("\" {} \"", tag.trim_matches('"'))).unwrap(),
    HeaderValue::from_static(""),
    HeaderValue::from_bytes(b"\xff").unwrap(),
  ] {
    let request = Request::get(CONTRACT).header(header::IF_NONE_MATCH, value).body(()).unwrap();
    let response = contract_response(Some(&published), &request);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::ETAG], tag);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), BODY);
  }
}

#[test]
fn refuses_other_methods_on_a_published_contract_with_405() {
  let published = published();
  for method in [
    Method::POST,
    Method::PUT,
    Method::DELETE,
    Method::CONNECT,
    Method::from_bytes(b"get").unwrap(),
  ] {
    let request = Request::builder().method(method).body(()).unwrap();
    let response = contract_response(Some(&published), &request);
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
    assert!(response.body().is_end_stream());
  }
}
