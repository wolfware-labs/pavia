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
  let methods = MethodRegistry::new();
  pavia_server::manifest::export(name, &methods, &path).unwrap();
  keep_current(name, &methods);
}
