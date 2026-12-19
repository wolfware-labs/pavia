use std::fs;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt;

use crate::tests::{ADDRESS, page};
use crate::{Page, app};

#[tokio::test]
async fn serves_the_index_and_assets_after_the_build_directory_is_gone() {
  let router = app(Router::new(), page(), ADDRESS);
  for (path, mime, content) in [
    ("/", "text/html", "home"),
    ("/assets/main.js", "text/javascript", "script"),
    ("/assets/main.css", "text/css", "styles"),
    ("/assets/icon.svg", "image/svg+xml", "icon"),
  ] {
    let request = Request::get(path)
      .header(header::ORIGIN, "http://other.example")
      .body(Body::empty())
      .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
    assert_eq!(to_bytes(response.into_body(), 100).await.unwrap(), content);
  }
}

#[tokio::test]
async fn matches_only_exact_page_paths() {
  let router = app(Router::new(), page(), ADDRESS);
  for path in [
    "/assets/main.js/",
    "/index.html",
    "/missing?x=1",
    "/..",
    "/assets/../",
    "/%2e%2e",
    "/assets/%2e%2e/main.js",
    "//assets/main.js",
    "/assets%5cmain.js",
  ] {
    let response = router
      .clone()
      .oneshot(Request::get(path).body(Body::empty()).unwrap())
      .await
      .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
  }
}

#[test]
fn names_an_unknown_file_type_at_startup() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), "home").unwrap();
  fs::write(dir.path().join("private.txt"), "hidden").unwrap();
  let error = Page::load(dir.path()).err().unwrap();
  assert!(error.to_string().contains("private.txt"));
}

#[test]
fn rejects_a_directory_other_than_assets() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), "home").unwrap();
  let other = dir.path().join("private");
  fs::create_dir(&other).unwrap();
  fs::write(other.join("main.js"), "script").unwrap();
  let error = Page::load(dir.path()).err().expect("accepted a private directory");
  assert!(error.to_string().contains(&other.display().to_string()), "{error}");
}

#[test]
fn rejects_a_file_named_assets() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), "home").unwrap();
  let file = dir.path().join("assets");
  fs::write(&file, "script").unwrap();
  let error = Page::load(dir.path()).err().expect("accepted assets as a file");
  assert!(error.to_string().contains(&file.display().to_string()), "{error}");
}

#[test]
fn rejects_unknown_assets_and_nested_folders() {
  let dir = tempfile::tempdir().unwrap();
  fs::write(dir.path().join("index.html"), "home").unwrap();
  let assets = dir.path().join("assets");
  fs::create_dir(&assets).unwrap();
  let path = assets.join("private.txt");
  fs::write(&path, "hidden").unwrap();
  assert!(Page::load(dir.path()).err().unwrap().to_string().contains("private.txt"));
  fs::remove_file(path).unwrap();
  fs::create_dir(assets.join("nested")).unwrap();
  assert!(Page::load(dir.path()).err().unwrap().to_string().contains("nested"));
}

#[test]
fn refuses_a_missing_or_empty_build_directory() {
  let dir = tempfile::tempdir().unwrap();
  for path in [dir.path().to_owned(), dir.path().join("absent")] {
    let error = Page::load(&path).err().unwrap();
    assert!(error.to_string().contains(path.to_str().unwrap()));
  }
}
