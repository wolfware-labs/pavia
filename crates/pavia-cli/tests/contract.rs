use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use data_encoding::HEXLOWER;
use pavia_contract::manifest::{Document, MAX_MANIFEST_BYTES, MAX_TYPE_DEPTH};
use serde_json::{Value, json};

#[path = "../../pavia-contract/tests/support/large_diff.rs"]
mod large_diff;
mod support;
use support::{pavia, stderr};

fn fixture(case: &str) -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("../pavia-contract/tests/compatibility")
    .join(case)
}

fn diff(old: &Path, new: &Path) -> Output {
  pavia(&[
    "contract".as_ref(),
    "diff".as_ref(),
    old.as_os_str(),
    new.as_os_str(),
    "--json".as_ref(),
  ])
}

#[test]
fn reports_the_exact_changes_and_status_for_every_pair() {
  let mut pairs = 0;
  for entry in fs::read_dir(fixture("")).unwrap() {
    let folder = entry.unwrap().path();
    pairs += 1;
    let old = folder.join("old.json");
    let new = folder.join("new.json");
    let expected: Vec<Value> = serde_json::from_str(&fs::read_to_string(folder.join("expected.json")).unwrap()).unwrap();
    let breaking = expected.iter().any(|change| change["verdict"] == "breaking");
    let output = diff(&old, &new);
    assert_eq!(
      output.status.code(),
      Some(i32::from(breaking)),
      "{folder:?}: {}",
      stderr(&output)
    );
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    let hex = |path| HEXLOWER.encode(&Document::read(&fs::read_to_string(path).unwrap()).unwrap().fingerprint());
    assert_eq!(
      serde_json::from_slice::<Value>(&output.stdout).unwrap(),
      json!({
        "format":1, "breaking":breaking, "omitted":0, "fingerprints":{"old":hex(old),"new":hex(new)}, "changes":expected
      }),
      "{folder:?}"
    );
  }
  assert!(pairs >= 64, "only {pairs} fixture pairs");
}

#[cfg(target_os = "linux")]
#[test]
fn exits_with_three_when_stdout_fails() {
  let folder = fixture("mixed-breaking");
  for flags in [&[][..], &["--json"]] {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pavia"))
      .args(["contract", "diff"])
      .arg(folder.join("old.json"))
      .arg(folder.join("new.json"))
      .args(flags)
      .stdout(fs::File::create("/dev/full").unwrap())
      .output()
      .unwrap();
    assert_eq!(output.status.code(), Some(3), "{flags:?}: {}", stderr(&output));
    let message = stderr(&output);
    assert!(message.starts_with("pavia: cannot write report"), "{flags:?}: {message}");
  }
}

#[test]
fn prints_one_line_per_change_and_keeps_namespaces_whole() {
  for (case, code, text) in [
    ("identity", 0, ""),
    ("docs", 0, "compatible $ docs_or_name_edited\n"),
    (
      "param-type",
      1,
      "breaking services.chat.server_methods.send.params[1].type type_shape_or_kind_changed\n",
    ),
    ("punctuation", 0, "compatible channels[\"a.b/c@d\"].history history_enabled\n"),
    (
      "mixed-breaking",
      1,
      concat!(
        "compatible services.chat.server_methods.send.idempotent idempotent_enabled\n",
        "breaking channels.room.publication type_shape_or_kind_changed\n"
      ),
    ),
  ] {
    let folder = fixture(case);
    let output = pavia(&[
      "contract",
      "diff",
      folder.join("old.json").to_str().unwrap(),
      folder.join("new.json").to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(code), "{case}: {}", stderr(&output));
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, text.as_bytes(), "{case}");
  }
}

#[test]
fn accepts_a_manifest_path_starting_with_one_dash() {
  let dir = tempfile::tempdir().unwrap();
  let folder = fixture("docs");
  fs::copy(folder.join("old.json"), dir.path().join("-old.json")).unwrap();
  let output = std::process::Command::new(env!("CARGO_BIN_EXE_pavia"))
    .current_dir(dir.path())
    .args(["contract", "diff", "-old.json"])
    .arg(folder.join("new.json"))
    .output()
    .unwrap();
  assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
  assert!(output.stderr.is_empty());
  assert_eq!(output.stdout, b"compatible $ docs_or_name_edited\n");
}

#[test]
fn checks_arity_and_options_before_reading_either_file() {
  for args in [
    &["contract"][..],
    &["contract", "ts", "a", "b"],
    &["contract", "fetch", "a", "b"],
    &["contract", "diff"],
    &["contract", "diff", "one"],
    &["contract", "diff", "one", "two", "three"],
    &["contract", "diff", "a", "b", "--json", "--json"],
    &["contract", "diff", "--out", "a", "b"],
    &["contract", "diff", "a", "--other"],
    &["contract", "diff", "a", "b", "--names", "camel"],
  ] {
    let output = pavia(args);
    assert_eq!(output.status.code(), Some(2), "{args:?}");
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("pavia contract diff"), "{args:?}");
  }
}

#[test]
fn refuses_cross_command_flags_with_valid_path_counts() {
  for args in [
    ["contract", "diff", "a", "b", "--out", "x"],
    ["codegen", "ts", "m.json", "--out", "x", "--json"],
  ] {
    let output = pavia(&args);
    assert_eq!(output.status.code(), Some(2), "{args:?}");
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("usage: pavia"), "{args:?}");
  }
}

fn invalid(path: &Path) {
  let valid = fixture("identity").join("old.json");
  for (left, right) in [(path, valid.as_path()), (valid.as_path(), path)] {
    let output = diff(left, right);
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    let message = stderr(&output);
    assert!(message.starts_with("pavia: "));
    assert!(
      !message
        .trim_end_matches('\n')
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{202e}'))
    );
  }
}

#[test]
fn rejects_invalid_inputs_without_partial_output() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("invalid.json");
  invalid(&file);
  for text in [
    r#"{"pavia":1,"name":"app"}"#,
    r#"{"pavia":1,"name":"app","name":"other"}"#,
    r#"{"pavia":1,"name":"app","future":0}"#,
    r#"{"pavia":1,"name":"app","services":[],"types":{},"channels":[],"datagrams":[],"docs":null}"#,
  ] {
    fs::write(&file, text).unwrap();
    invalid(&file);
  }
  fs::write(&file, [0xff]).unwrap();
  invalid(&file);
  let mut source: Value = serde_json::from_str(&fs::read_to_string(fixture("optional").join("new.json")).unwrap()).unwrap();
  for name in ["field\u{1b}[2J", "foo\n::error", "a\u{2028}b", "a\u{202e}b"] {
    source["types"]["T"]["struct"]["fields"][0]["name"] = json!(name);
    fs::write(&file, source.to_string()).unwrap();
    invalid(&file);
  }
  for (key, value) in [
    ("optional", json!(false)),
    ("type", json!("u8")),
    ("type", json!({"option":{"ref":"missing"}})),
  ] {
    source["types"]["T"]["struct"]["fields"][0]["name"] = json!("a");
    let mut changed = source.clone();
    changed["types"]["T"]["struct"]["fields"][1][key] = value;
    fs::write(&file, changed.to_string()).unwrap();
    invalid(&file);
  }
  for second in ["a", "b"] {
    source["services"] =
      json!([{"name":"b","server_methods":[],"client_methods":[]},{"name":second,"server_methods":[],"client_methods":[]}]);
    fs::write(&file, source.to_string()).unwrap();
    invalid(&file);
  }
}

#[test]
fn enforces_byte_and_type_bounds() {
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join("bound.json");
  let mut ty = json!("u8");
  for _ in 1..MAX_TYPE_DEPTH {
    ty = json!({"list":ty});
  }
  let mut source = json!({"pavia":1,"name":"app","services":[],"types":{"T":{"alias":ty}},"channels":[],"datagrams":[]});
  let mut bytes = source.to_string().into_bytes();
  bytes.resize(MAX_MANIFEST_BYTES, b' ');
  fs::write(&file, &bytes).unwrap();
  assert!(diff(&file, &file).status.success());
  bytes.push(b' ');
  fs::write(&file, bytes).unwrap();
  invalid(&file);
  source["types"]["T"]["alias"] = json!({"list":ty});
  fs::write(&file, source.to_string()).unwrap();
  invalid(&file);
}

#[cfg(unix)]
#[test]
fn accepts_non_utf8_paths() {
  use std::ffi::OsStr;
  use std::os::unix::ffi::OsStrExt;
  let dir = tempfile::tempdir().unwrap();
  let file = dir.path().join(OsStr::from_bytes(b"bad\xffname"));
  fs::copy(fixture("identity").join("old.json"), &file).unwrap();
  assert!(diff(&file, &file).status.success());
}

#[test]
fn both_reports_keep_a_late_breaking_change_and_count_the_rest() {
  let dir = tempfile::tempdir().unwrap();
  let old = dir.path().join("old.json");
  let new = dir.path().join("new.json");
  let (before, after) = large_diff::manifests(1001);
  fs::write(&old, before).unwrap();
  fs::write(&new, after).unwrap();

  let output = diff(&old, &new);
  assert_eq!(output.status.code(), Some(1));
  assert!(output.stderr.is_empty());
  let report: Value = serde_json::from_slice(&output.stdout).unwrap();
  assert_eq!(report["breaking"], true);
  assert_eq!(report["omitted"], 2);
  let changes = report["changes"].as_array().unwrap();
  assert_eq!(changes.len(), 1000);
  assert_eq!(
    changes[999],
    json!({"path":["types","T"],"rule":"removed","verdict":"breaking"})
  );

  let text = pavia(&["contract".as_ref(), "diff".as_ref(), old.as_os_str(), new.as_os_str()]);
  assert_eq!(text.status.code(), Some(1));
  assert!(text.stderr.is_empty());
  let stdout = String::from_utf8(text.stdout).unwrap();
  let lines: Vec<_> = stdout.lines().collect();
  assert_eq!(lines.len(), 1001);
  assert_eq!(lines[999], "breaking types.T removed");
  assert_eq!(lines[1000], "2 more changes not shown");
}
