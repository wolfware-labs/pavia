use std::{env, fs, panic};

use pavia_examples::{Page, keep_current};
use pavia_server::methods::MethodRegistry;

#[test]
fn keep_current_checks_the_manifest_for_the_named_example() {
  let dir = tempfile::Builder::new()
    .prefix("sample_")
    .tempdir_in(env!("CARGO_MANIFEST_DIR"))
    .unwrap();
  let name = dir.path().file_name().unwrap().to_str().unwrap();
  let path = dir.path().join("manifest.json");
  fs::write(&path, "stale").unwrap();

  if env::var_os("PAVIA_UPDATE_MANIFEST").is_some() {
    let methods = MethodRegistry::new();
    keep_current(name, &methods);
    assert_eq!(
      fs::read_to_string(path).unwrap(),
      pavia_server::manifest::render(name, &methods).unwrap()
    );
  } else {
    let panic = panic::catch_unwind(|| keep_current(name, &MethodRegistry::new())).unwrap_err();
    let message = panic.downcast_ref::<String>().unwrap();
    assert!(message.contains(&format!("{} is out of date", path.display())), "{message}");
    assert_eq!(fs::read_to_string(path).unwrap(), "stale");
  }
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
