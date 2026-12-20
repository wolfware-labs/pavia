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
use std::{env, fs};

use pavia_codegen::typescript::{Naming, generate_with};
use pavia_contract::manifest::Manifest;

fn root() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn keeps_current(manifest: &str, naming: Naming, modules: &[&str]) {
  let update = update_requested(env::var_os("PAVIA_UPDATE_GENERATED").as_deref());
  let manifest = fs::read_to_string(root().join(manifest)).unwrap();
  let code = generate_with(&Manifest::read(&manifest).unwrap(), naming).unwrap();
  for module in modules {
    let committed = root().join(module);
    if update {
      fs::write(&committed, &code).unwrap();
    }
    assert_eq!(
      fs::read_to_string(&committed).unwrap_or_else(|error| panic!("{module}: {error}")),
      code,
      "{module}: regenerate with PAVIA_UPDATE_GENERATED=1"
    );
  }
}

fn update_requested(value: Option<&OsStr>) -> bool {
  value == Some(OsStr::new("1"))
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
