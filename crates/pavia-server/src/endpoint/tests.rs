use http_body_util::BodyExt;
use hyper::body::Body;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, StatusCode, Version};
use pavia_proto::contract::Fingerprint;

use super::{Published, Route, contract_response, route};

const PATH: &str = "/rt";
const CONTRACT: &str = "/rt/.well-known/pavia/contract";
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
