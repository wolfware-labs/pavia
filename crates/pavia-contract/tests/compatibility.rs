use std::fs;
use std::path::Path;

use pavia_contract::fingerprint::{FingerprintError, fingerprint};
use pavia_contract::manifest::{Document, Manifest, ReadError, Segment};
use serde_json::{Value, json};

#[test]
fn compares_every_fixture_and_checks_both_source_fingerprints() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compatibility");
  for entry in fs::read_dir(root).unwrap() {
    let folder = entry.unwrap().path();
    let [old, new] = ["old.json", "new.json"].map(|file| {
      let path = folder.join(file);
      let text = fs::read_to_string(&path).unwrap();
      let doc = Document::read(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
      let source = serde_json::from_str(&text).unwrap();
      assert_eq!(doc.fingerprint(), fingerprint(&source).unwrap());
      assert_eq!(doc.manifest().fingerprint().unwrap(), doc.fingerprint());
      doc
    });
    let expected: Vec<Value> = serde_json::from_str(&fs::read_to_string(folder.join("expected.json")).unwrap()).unwrap();
    let report = old.diff(&new).unwrap();
    let actual: Vec<_> = report
      .changes()
      .iter()
      .map(|change| {
        let path: Vec<_> = change
          .path()
          .iter()
          .map(|step| match step {
            Segment::Key(name) => json!(name),
            Segment::Index(index) => json!(index),
          })
          .collect();
        json!({"path":path, "rule":change.rule().id(), "verdict": if change.is_breaking() { "breaking" } else { "compatible" }})
      })
      .collect();
    assert_eq!(actual, expected, "{}", folder.display());
    assert_eq!(report.is_breaking(), expected.iter().any(|c| c["verdict"] == "breaking"));
    assert!(old.diff(&old).unwrap().changes().is_empty());
    if old.fingerprint() != new.fingerprint() {
      assert!(
        report.is_breaking() || new.diff(&old).unwrap().is_breaking(),
        "{}",
        folder.display()
      );
    }
  }
}

#[test]
fn only_the_document_reader_requires_canonical_input() {
  let mut cases = 0;
  for path in pavia_vectors::files("fingerprints") {
    for case in pavia_vectors::load(&path)["cases"].as_array().unwrap() {
      let input = &case["manifest"];
      let text = input.to_string();
      if let (Ok(_), Err(error)) = (Manifest::read(&text), fingerprint(input)) {
        assert_eq!(
          Document::read(&text).unwrap_err(),
          ReadError::NotCanonical(error),
          "{}",
          case["id"]
        );
        cases += 1;
      }
    }
  }
  assert!(cases >= 14, "{cases}");
  let incomplete = r#"{"pavia":1,"name":"app"}"#;
  assert!(Manifest::read(incomplete).is_ok());
  assert!(
    matches!(Document::read(incomplete), Err(ReadError::NotCanonical(FingerprintError::Missing {at})) if at == "$.services")
  );
}

#[test]
fn validates_before_canonicalizing() {
  for invalid in [
    json!({"alias":{"ref":"Unknown"}}),
    json!({"alias":{"ref":"T"}}),
    json!({"struct":{"fields":[{"name":"x","type":"u8","optional":true}]}}),
  ] {
    let input = json!({"pavia":1,"name":"app","types":{"T":invalid}});
    assert!(matches!(Document::read(&input.to_string()), Err(ReadError::Invalid(_))));
  }
  for text in [
    r#"{"pavia":1,"pavia":1}"#,
    "null trailing",
    "[]",
    r#"{"pavia":1,"name":"app","x":1}"#,
  ] {
    assert_eq!(Document::read(text).unwrap_err(), Manifest::read(text).unwrap_err());
  }
}

#[test]
fn keeps_docs_that_the_model_drops() {
  let text = include_str!("compatibility/nested-docs/new.json");
  let old = Document::read(include_str!("compatibility/nested-docs/old.json")).unwrap();
  let new = Document::read(text).unwrap();
  assert_eq!(old.manifest(), new.manifest());
  assert_eq!(old.fingerprint(), new.fingerprint());
  assert_ne!(old, new);
  let compact = serde_json::from_str::<Value>(text).unwrap().to_string();
  assert_eq!(new, Document::read(&compact).unwrap());
}
