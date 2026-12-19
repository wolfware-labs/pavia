use std::{env, fs, panic};

use pavia_examples::keep_current;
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
