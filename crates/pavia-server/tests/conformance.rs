#[path = "support/log.rs"]
mod log;
#[path = "conformance/methods.rs"]
mod methods;
mod runner;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{env, fs, io};

use pavia_proto::session::ValidConfig;
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::service::Services;
use pavia_server::websocket::{Config, Endpoint, Transport};
use pavia_vectors::diag::{self, Diag};
use runner::steps::{expect_error, script, send_call};
use runner::{Mode, Script, Verdict};
use serde_json::{Value, json};

type Paths = BTreeSet<(&'static str, String)>;

fn paths_match(expected: &Paths, actual: &Paths, docs: &str) -> bool {
  let documented: BTreeSet<_> = docs
    .lines()
    .filter_map(|line| line.strip_prefix("| `")?.split_once("` |").map(|(path, _)| path))
    .collect();
  expected == actual && documented == actual.iter().map(|(_, path)| path.as_str()).collect()
}

#[test]
fn checks_registered_paths_by_direction_and_documentation() {
  let expected = Paths::from([("send", "probe/a".into())]);
  let reversed = Paths::from([("expect", "probe/a".into())]);
  let docs = "| `probe/a` | Unary | Answer |";
  assert!(paths_match(&expected, &expected, docs));
  assert!(!paths_match(&expected, &Paths::new(), docs));
  assert!(!paths_match(&Paths::new(), &expected, docs));
  assert!(!paths_match(&expected, &reversed, docs));
  assert!(!paths_match(&expected, &expected, ""));
}

fn server_cases() -> Vec<(String, Value)> {
  let mut cases = Vec::new();
  for path in pavia_vectors::files("scripts") {
    let doc = pavia_vectors::load(&path);
    match doc.get("runner").map(Value::as_str) {
      Some(Some("client")) => continue,
      None | Some(Some("server")) => {}
      _ => panic!("unknown runner in {}", path.display()),
    }
    let name = path.file_name().unwrap().to_str().unwrap();
    for case in doc["cases"].as_array().unwrap() {
      let id = format!("scripts/{name}#{}", case["id"].as_str().unwrap());
      cases.push((id, case.clone()));
    }
  }
  cases
}

fn registered_paths_match_scripts(cases: &[(String, Value)]) {
  let mut expected = Paths::new();
  for (id, case) in cases {
    for step in case["steps"].as_array().unwrap() {
      for verb in ["send", "expect"] {
        let frame = &step[verb];
        if !matches!(frame["type"].as_u64(), Some(16 | 32)) {
          continue;
        }
        let Diag::Map { entries, .. } = diag::parse(frame["header"].as_str().unwrap()).unwrap() else {
          panic!("{id} needs a method header")
        };
        let mut paths = entries.into_iter().filter(|(key, _)| *key == Diag::Uint(2));
        let Some((_, Diag::Text(path))) = paths.next() else {
          panic!("{id} needs a concrete method path")
        };
        assert!(paths.next().is_none(), "duplicate method in {id}");
        expected.insert((verb, path));
      }
    }
  }
  let mut actual = Paths::new();
  let manifest = pavia_server::manifest::manifest("conformance", &methods::services()).unwrap();
  for service in manifest.services() {
    for (verb, methods) in [("send", service.server_methods()), ("expect", service.client_methods())] {
      for method in methods {
        actual.insert((verb, format!("{}/{}", service.name(), method.name())));
      }
    }
  }
  let readme = fs::read_to_string(pavia_vectors::vectors_dir().join("README.md")).unwrap();
  let (_, section) = readme.split_once("**Server methods.**").unwrap();
  let (docs, _) = section.split_once("**Client scripts.**").unwrap();
  assert!(
    paths_match(&expected, &actual, docs),
    "scripts {expected:?}, services {actual:?}, docs {docs}"
  );
}

fn observed(case: &Value, result: Result<Verdict, runner::Failure>) -> Value {
  let mut row = match result {
    Ok(Verdict::Passed) => json!({"status": "passed"}),
    Ok(Verdict::Skipped(reason)) => json!({"status": "skipped", "reason": reason}),
    Err(failure) => json!({
      "status": "failed", "step": failure.step, "verb": failure.verb, "message": failure.message,
    }),
  };
  row["binding"] = json!("ws");
  row["codec"] = case["codec"].clone();
  row
}

fn check_known_failures(rows: &[Value], known: &Value) -> Vec<String> {
  let Some(pins) = known["failures"].as_array() else {
    return vec!["malformed known-failures.json".into()];
  };
  if known["version"] != 1 || known.as_object().is_none_or(|obj| obj.len() != 2) {
    return vec!["malformed known-failures.json".into()];
  }
  let mut expected = BTreeMap::new();
  for (index, pin) in pins.iter().enumerate() {
    let Some(id) = pin["id"].as_str() else {
      return vec![format!("missing id for pin {index}")];
    };
    if pin.as_object().is_none_or(|obj| obj.len() != 5)
      || pin["issue"].as_u64().unwrap_or_default() == 0
      || pin["step"].as_u64().unwrap_or_default() == 0
      || pin["verb"].as_str().is_none_or(str::is_empty)
      || pin["cause"].as_str().is_none_or(str::is_empty)
    {
      return vec![format!("malformed pin {id}")];
    }
    if expected.insert(id, pin).is_some() {
      return vec![format!("duplicate pin {id}")];
    }
  }
  let mut differences = Vec::new();
  let mut seen = BTreeSet::new();
  for (index, row) in rows.iter().enumerate() {
    let Some(id) = row["id"].as_str() else {
      differences.push(format!("missing id for result {index}"));
      continue;
    };
    if !seen.insert(id) {
      differences.push(format!("duplicate result {id}"));
      continue;
    }
    match (row["status"].as_str(), expected.remove(id)) {
      (Some("passed"), None) => {}
      (Some("passed"), Some(_)) => differences.push(format!("stale pin {id}")),
      (Some("failed"), None) => differences.push(format!("unlisted failure {id}")),
      (Some("failed"), Some(pin)) => {
        for (field, key) in [("step", "step"), ("verb", "verb"), ("message", "cause")] {
          if row[field] != pin[key] {
            differences.push(format!("changed {field} {id}"));
          }
        }
      }
      _ => differences.push(format!("unexpected status {id}")),
    }
  }
  differences.extend(expected.keys().map(|id| format!("stale pin {id}")));
  differences
}

fn write_results(path: &Path, rows: &[Value]) -> io::Result<()> {
  if !path.is_absolute() {
    return Err(io::Error::new(
      io::ErrorKind::InvalidInput,
      "expected an absolute results path",
    ));
  }
  let mut file = fs::File::create_new(path)?;
  serde_json::to_writer(&mut file, &json!({"version": 1, "cases": rows}))?;
  file.sync_all()
}

fn sample() -> Value {
  json!({
    "id": "sample", "binding": "any", "codec": "cbor",
    "steps": [
      {"send": {"stream": 0, "type": 1, "header": "{14: [1], 16: [\"cbor\"]}", "data": null}},
      {"expect": {"stream": 0, "type": 2, "header": "{15: 1, 17: \"cbor\", ...}", "data": null}}
    ]
  })
}

#[test]
fn records_success_skips_mismatches_and_lost_connections() {
  let config = Config::new("/rt", &ValidConfig::default());
  let endpoint = Endpoint::serving(config.clone(), Services::new(), Permissive, AllowAll);
  let mut case = sample();
  let run = |case: &Value| {
    let result = runner::run(&Script::parse(case).unwrap(), Mode::Socket, endpoint.clone(), &["calls"]);
    observed(case, result)
  };
  assert_eq!(run(&case)["status"], "passed");
  case["requires"] = json!(["resume"]);
  assert_eq!(run(&case)["status"], "skipped");
  case["requires"] = json!(["calls"]);
  case["steps"][1]["expect"]["header"] = json!("{15: 77, ...}");
  let wrong = run(&case);
  assert_eq!(wrong["status"], "failed");
  assert_eq!(wrong["step"], 2);
  assert_eq!(wrong["verb"], "expect");
  assert!(wrong["message"].as_str().unwrap().contains("header"));
  let dropper = Endpoint::new(config, |_: Transport| std::future::ready(()));
  let result = runner::run(&Script::parse(&case).unwrap(), Mode::Socket, dropper, &["calls"]);
  assert_eq!(observed(&case, result)["status"], "failed");
}

#[test]
fn missing_notification_returns_an_error_without_panicking() {
  let mut case = sample();
  case["steps"] = script(
    "cbor",
    "",
    [
      send_call(2, "probe/seen", "[]", 0, "cbor"),
      expect_error(2, r#"{6: 13, 7: "internal error"}"#),
    ],
  )
  .into();
  let config = Config::new("/rt", &ValidConfig::default());
  let endpoint = Endpoint::serving(config, methods::services(), Permissive, AllowAll);
  let (log, _guard) = log::capture_log();
  let result = runner::run(
    &Script::parse(&case).unwrap(),
    Mode::InMemory,
    endpoint,
    &["calls", "streams"],
  );
  assert_eq!(result, Ok(Verdict::Passed));
  let text = log.text();
  assert!(!text.contains("handler panicked"), "{text}");
  assert!(text.contains("call failed unexpectedly"), "{text}");
  assert!(text.contains("notification did not arrive"), "{text}");
}

#[test]
fn checks_failure_details_and_membership_both_ways() {
  let row = json!({"id": "scripts/sample.json#sample", "status": "failed", "step": 2, "verb": "expect", "message": "wrong"});
  let known = json!({"version": 1, "failures": [
    {"id": row["id"], "step": 2, "verb": "expect", "cause": "wrong", "issue": 1}
  ]});
  let empty = json!({"version": 1, "failures": []});
  let rows = std::slice::from_ref(&row);
  let id = row["id"].as_str().unwrap();
  assert!(check_known_failures(rows, &known).is_empty());
  assert!(check_known_failures(&[], &empty).is_empty());
  assert_eq!(check_known_failures(&[], &known), [format!("stale pin {id}")]);
  assert_eq!(check_known_failures(rows, &empty), [format!("unlisted failure {id}")]);
  assert_eq!(
    check_known_failures(&[row.clone(), row.clone()], &known),
    [format!("duplicate result {id}")]
  );
  let mut duplicate = known.clone();
  duplicate["failures"]
    .as_array_mut()
    .unwrap()
    .push(known["failures"][0].clone());
  assert_eq!(check_known_failures(rows, &duplicate), [format!("duplicate pin {id}")]);
  for invalid in [json!(null), json!({"version": 1, "failures": false})] {
    assert_eq!(check_known_failures(rows, &invalid), ["malformed known-failures.json"]);
  }
  let mut invalid = known.clone();
  invalid["version"] = json!(2);
  assert_eq!(check_known_failures(rows, &invalid), ["malformed known-failures.json"]);
  invalid = known.clone();
  invalid["failures"][0]["id"] = json!(null);
  assert_eq!(check_known_failures(rows, &invalid), ["missing id for pin 0"]);
  assert_eq!(check_known_failures(&[json!({})], &empty), ["missing id for result 0"]);
  invalid = known.clone();
  invalid["failures"][0]["issue"] = json!(0);
  assert_eq!(check_known_failures(rows, &invalid), [format!("malformed pin {id}")]);
  for (key, changed, difference) in [
    ("step", json!(1), "changed step"),
    ("verb", json!("send"), "changed verb"),
    ("message", json!("wrong again"), "changed message"),
    ("status", json!("passed"), "stale pin"),
    ("status", json!("skipped"), "unexpected status"),
  ] {
    let mut changed_row = row.clone();
    changed_row[key] = changed;
    assert_eq!(check_known_failures(&[changed_row], &known), [format!("{difference} {id}")]);
  }
  let mut other = row.clone();
  other["id"] = json!("other");
  assert_eq!(
    check_known_failures(&[other], &known),
    [String::from("unlisted failure other"), format!("stale pin {id}")]
  );
}

#[test]
fn writes_once_to_a_new_absolute_file() {
  let work = tempfile::tempdir().unwrap();
  let file = work.path().join("server.json");
  for bad in [Path::new(""), Path::new("relative"), work.path()] {
    assert!(write_results(bad, &[]).is_err());
  }
  let rows = [json!({"status": "failed"}), json!({"status": "passed"})];
  write_results(&file, &rows).unwrap();
  assert!(write_results(&file, &[]).is_err());
  assert_eq!(pavia_vectors::load(&file), json!({"version": 1, "cases": rows}));
}

#[test]
fn record_scripts() {
  let cases = server_cases();
  registered_paths_match_scripts(&cases);
  let mut rows = Vec::new();
  for (id, case) in cases {
    let script = Script::parse(&case).unwrap_or_else(|error| panic!("{id}: {error}"));
    let levels = case["levels"].as_array().unwrap();
    if script.binding == "wt"
      || !levels
        .iter()
        .any(|v| matches!(v.as_str(), Some("Core" | "Streaming" | "Server calls")))
    {
      continue;
    }
    let config = Config::new("/rt", &ValidConfig::default());
    let endpoint = Endpoint::serving(config, methods::services(), Permissive, AllowAll);
    let result = runner::run(&script, Mode::Socket, endpoint, &["calls", "streams", "server-calls"]);
    let mut row = observed(&case, result);
    row["id"] = json!(id);
    rows.push(row);
  }
  assert!(!rows.is_empty());
  if let Some(path) = env::var_os("PAVIA_CONFORMANCE_SERVER") {
    write_results(Path::new(&path), &rows).unwrap();
  }
  let known = pavia_vectors::load(&pavia_vectors::vectors_dir().join("../conformance/known-failures.json"));
  let differences = check_known_failures(&rows, &known);
  assert!(differences.is_empty(), "{}", differences.join("\n"));
}
