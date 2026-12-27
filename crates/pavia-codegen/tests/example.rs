//! The TypeScript modules of the committed manifests, kept where the client package's typecheck and
//! tests and the browser specs read them, and compared here with what the generator writes now: the
//! example app's, a corpus with every type form, every place a client sends or receives a value, and
//! names TypeScript treats apart, and the manifests of the `ts-peer` and `demo` example servers. The
//! example app's module has a second copy in the `@pavia/example-chat` package, the one the
//! exit-criterion job regenerates, and a third generated under the camelCase naming policy.
//!
//! After a deliberate change to the generator or a manifest, regenerate the files with
//! `PAVIA_UPDATE_GENERATED=1 cargo test -p pavia-codegen --test example`.
//! As in `pavia_server::manifest::check_committed`, only the exact value `1` requests an update.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use std::{env, fs, io};

use pavia_codegen::typescript::{Naming, generate_with};
use pavia_contract::manifest::Manifest;

fn root() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn keeps_current(manifest: &str, naming: Naming, modules: &[&str]) {
  keeps_current_in(&root(), manifest, naming, modules)
}

fn keeps_current_in(root: &Path, manifest: &str, naming: Naming, modules: &[&str]) {
  let update = update_requested(env::var_os("PAVIA_UPDATE_GENERATED").as_deref());
  let manifest = fs::read_to_string(root.join(manifest)).unwrap();
  let code = generate_with(&Manifest::read(&manifest).unwrap(), naming).unwrap();
  for module in modules {
    check_module(&root.join(module), module, &code, update);
  }
}

fn check_module(committed: &Path, module: &str, code: &str, update: bool) {
  let mut actual = fs::read_to_string(committed);
  if update && actual.as_deref().ok() != Some(code) {
    fs::write(committed, code).unwrap();
    actual = fs::read_to_string(committed);
  }
  assert_eq!(
    actual.unwrap_or_else(|error| panic!("{module}: {error}")),
    code,
    "{module}: regenerate with PAVIA_UPDATE_GENERATED=1"
  );
}

fn update_requested(value: Option<&OsStr>) -> bool {
  value == Some(OsStr::new("1"))
}

#[test]
fn leaves_a_current_module_untouched_on_update() -> io::Result<()> {
  let dir = tempfile::tempdir()?;
  let path = dir.path().join("contract.ts");
  let code = "export {};\n";
  fs::write(&path, code)?;
  let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
  fs::File::options().write(true).open(&path)?.set_modified(modified)?;

  check_module(&path, "contract.ts", code, true);

  assert_eq!(fs::metadata(&path)?.modified()?, modified);
  Ok(())
}

#[test]
fn updates_only_for_an_explicit_one() {
  for (value, expected) in [
    (None, false),
    (Some(""), false),
    (Some("0"), false),
    (Some("1"), true),
    (Some(" 1"), false),
    (Some("true"), false),
  ] {
    assert_eq!(update_requested(value.map(OsStr::new)), expected, "{value:?}");
  }
}

#[cfg(unix)]
#[test]
fn ignores_a_non_utf8_update_request() {
  use std::os::unix::ffi::OsStrExt;

  assert!(!update_requested(Some(OsStr::from_bytes(b"1\xff"))));
}

#[test]
fn keeps_the_module_named_by_the_parent_current() {
  let Some(dir) = env::var_os("PAVIA_GENERATED_CHILD") else {
    return;
  };
  keeps_current_in(Path::new(&dir), "manifest.json", Naming::Identity, &["contract.ts"]);
}

#[test]
fn reads_the_generated_update_request_from_the_environment() {
  for value in [None, Some(""), Some("0"), Some("1")] {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("manifest.json");
    let module = dir.path().join("contract.ts");
    fs::copy(root().join("crates/pavia-server/tests/manifest/example.json"), &manifest).unwrap();
    fs::write(&module, "stale").unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
      .args([
        "--exact",
        "keeps_the_module_named_by_the_parent_current",
        "--test-threads",
        "1",
      ])
      .env("PAVIA_GENERATED_CHILD", dir.path())
      .env_remove("RUST_TEST_NOCAPTURE")
      .env_remove("PAVIA_UPDATE_GENERATED");
    if let Some(v) = value {
      child.env("PAVIA_UPDATE_GENERATED", v);
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("running 1 test"), "{value:?}");
    assert_eq!(output.status.success(), value == Some("1"), "{value:?}");
    let actual = fs::read_to_string(&module).unwrap();
    if value == Some("1") {
      let text = fs::read_to_string(&manifest).unwrap();
      let expected = generate_with(&Manifest::read(&text).unwrap(), Naming::Identity).unwrap();
      assert_eq!(actual, expected, "{value:?}");
    } else {
      assert!(
        stdout.contains("contract.ts: regenerate with PAVIA_UPDATE_GENERATED=1"),
        "{value:?}"
      );
      assert_eq!(actual, "stale", "{value:?}");
    }
  }
}

#[test]
fn keeps_the_committed_typescript_modules_current() {
  keeps_current(
    "crates/pavia-server/tests/manifest/example.json",
    Naming::Identity,
    &[
      "clients/typescript/packages/client/test/generated/contract.ts",
      "clients/typescript/packages/example-chat/src/contract.ts",
    ],
  );
}

#[test]
fn keeps_the_committed_corpus_module_current() {
  keeps_current(
    "crates/pavia-codegen/tests/manifest/corpus.json",
    Naming::Identity,
    &["clients/typescript/packages/client/test/generated/corpus.ts"],
  );
}

#[test]
fn keeps_the_committed_camel_case_module_current() {
  keeps_current(
    "crates/pavia-server/tests/manifest/example.json",
    Naming::Camel,
    &["clients/typescript/packages/client/test/generated/contract-camel.ts"],
  );
}

#[test]
fn keeps_the_committed_ts_peer_module_current() {
  keeps_current(
    "crates/pavia-server/tests/manifest/ts-peer.json",
    Naming::Identity,
    &["clients/typescript/packages/e2e/src/contract.ts"],
  );
}

#[test]
fn keeps_the_committed_demo_module_current() {
  keeps_current(
    "crates/pavia-server/tests/manifest/demo.json",
    Naming::Identity,
    &["clients/typescript/packages/demo/src/contract.ts"],
  );
}

#[test]
fn keeps_the_committed_examples_modules_current() {
  for name in ["upload", "chat", "dashboard"] {
    keeps_current(
      &format!("examples/{name}/manifest.json"),
      Naming::Identity,
      &[&format!("examples/{name}/web/src/contract.ts")],
    );
  }
}
