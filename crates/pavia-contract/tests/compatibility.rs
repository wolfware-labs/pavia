use std::fs;
use std::path::Path;

use pavia_contract::fingerprint::{Deviation, DeviationKind, FingerprintError, fingerprint};
use pavia_contract::manifest::{Document, Manifest, ReadError, Rule, Segment};
use serde_json::{Value, json};

#[path = "support/large_diff.rs"]
mod large_diff;

#[test]
fn compares_every_fixture_and_checks_both_source_fingerprints() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compatibility");
  let mut pairs = 0;
  for entry in fs::read_dir(root).unwrap() {
    let folder = entry.unwrap().path();
    pairs += 1;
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
    assert_eq!(report.fingerprints(), (old.fingerprint(), new.fingerprint()));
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
  assert!(pairs >= 62, "only {pairs} fixture pairs");
}

#[test]
fn only_the_document_reader_requires_canonical_input() {
  let mut cases = 0;
  for path in pavia_vectors::files("fingerprints") {
    for case in pavia_vectors::load(&path)["cases"].as_array().unwrap() {
      let input = &case["manifest"];
      let text = input.to_string();
      if let (Ok(_), Err(error)) = (Manifest::read(&text), fingerprint(input)) {
        let FingerprintError::NotCanonical(error) = error else {
          panic!("{} passed the reader", case["id"])
        };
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
  assert_eq!(
    Document::read(incomplete).unwrap_err(),
    ReadError::NotCanonical(Deviation {
      kind: DeviationKind::Missing,
      at: "$.channels".into()
    })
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

#[test]
fn a_breaking_change_after_the_limit_is_counted_and_shown() {
  let (old, new) = large_diff::manifests(1001);
  let old = Document::read(&old).unwrap();
  let new = Document::read(&new).unwrap();
  let report = old.diff(&new).unwrap();
  assert_eq!(report.changes().len(), 1000);
  assert_eq!(report.omitted(), 2);
  assert!(report.is_breaking());
  assert!(report.changes()[..999].iter().all(|change| !change.is_breaking()));
  let last = &report.changes()[999];
  assert!(last.is_breaking());
  assert_eq!(last.rule(), Rule::Removed);
  assert_eq!(last.path(), &[Segment::Key("types"), Segment::Key("T")]);
  assert!(old.diff(&old).unwrap().changes().is_empty());

  let empty = Document::read(&Manifest::new("app").render().unwrap()).unwrap();
  let additions = empty.diff(&new).unwrap();
  assert!(!additions.is_breaking());
  assert_eq!(additions.omitted(), 1);
  assert_eq!(additions.changes().len(), 1000);
  let removals = new.diff(&empty).unwrap();
  assert!(removals.is_breaking());
  assert_eq!(removals.omitted(), 1);
  assert_eq!(
    removals.changes()[999].path(),
    &[Segment::Key("services"), Segment::Key("s0999")]
  );
}

#[test]
fn exactly_one_thousand_changes_fit() {
  let (old, new) = large_diff::manifests(999);
  let old = Document::read(&old).unwrap();
  let new = Document::read(&new).unwrap();
  let report = old.diff(&new).unwrap();
  assert_eq!(report.changes().len(), 1000);
  assert_eq!(report.omitted(), 0);
  assert!(report.is_breaking());
}
