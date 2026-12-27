use std::ffi::OsStr;
use std::fs;
use std::io;
use std::process::Command;
use std::time::{Duration, SystemTime};

use pavia_contract::schema::Type;
use pavia_contract::{Contract, TypeError, TypeTable};
use pavia_proto::data::Value;
use pavia_proto::stream::Shape;
use serde_json::json;

use super::{
  CheckError, ExportError, Problem, check_committed, check_or_update, export, fingerprint, manifest, render, update_requested,
  write,
};
use crate::methods::{Handler, MethodEntry};
use crate::service::Services;

fn handler(params: usize) -> Handler {
  Handler::new(params, |_| async { Value::Null })
}

fn server(entries: Vec<(&str, MethodEntry<Handler>)>) -> Services {
  let mut methods = Services::new();
  for (name, entry) in entries {
    methods.registry.register_server_method(name, entry).unwrap();
  }
  methods
}

fn exported(methods: &Services) -> serde_json::Value {
  serde_json::from_str(&render("app", methods).unwrap()).unwrap()
}

fn problems(methods: &Services) -> Vec<String> {
  match manifest("app", methods) {
    Err(ExportError::Signatures(errors)) => errors.iter().map(ToString::to_string).collect(),
    other => panic!("{other:?}"),
  }
}

fn streaming(params: usize) -> Handler {
  Handler::server_stream(params, |_, _, _| async { Ok(()) })
}

fn accepting(params: usize) -> Handler {
  Handler::client_stream(params, |_, _, _| async { Ok(Value::Null) })
}

fn bidirectional(params: usize) -> Handler {
  Handler::bidi(params, |_, _, _, _| async { Ok(()) })
}

fn call(shape: Shape) -> MethodEntry<Handler> {
  let handler = match shape {
    Shape::ServerStream => streaming(0),
    Shape::ClientStream => accepting(0),
    Shape::Bidirectional => bidirectional(0),
    Shape::Unary => handler(0),
  };
  MethodEntry::call(handler).with_shape(shape)
}

#[test]
fn resolves_server_signatures_against_the_handler_and_the_method_kind() {
  let name = crate::methods::MethodName::parse("s/method").unwrap();
  for (entry, expected) in [
    (
      call(Shape::ServerStream),
      Problem::Missing {
        shape: "server_stream",
        key: "yields",
      },
    ),
    (
      call(Shape::Unary).accepts::<String>(),
      Problem::Unused {
        what: "unary call".to_owned(),
        key: "accepts",
      },
    ),
    (
      MethodEntry::call(handler(2)).param::<u64>("a"),
      Problem::ParamCount { declared: 1, handler: 2 },
    ),
    (MethodEntry::notify(streaming(0)), Problem::NotifyBody),
  ] {
    let errors = super::resolve_server_method(&name, &entry, &mut TypeTable::new()).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].method(), &name);
    assert_eq!(errors[0].problem(), &expected);
  }
}

#[test]
fn refuses_a_notify_method_whose_handler_is_a_server_stream() {
  let methods = server(vec![
    ("s/poke", MethodEntry::notify(streaming(0))),
    ("s/tap", MethodEntry::notify(handler(0))),
  ]);
  assert_eq!(
    problems(&methods),
    ["server method s/poke: a notify method takes a unary handler"]
  );
  let Err(ExportError::Signatures(errors)) = manifest("app", &methods) else {
    panic!("expected signature errors");
  };
  assert_eq!(errors[0].problem(), &Problem::NotifyBody);
}

#[test]
fn refuses_a_handler_that_does_not_serve_the_shape_of_its_method() {
  let methods = server(vec![
    (
      "s/feed",
      MethodEntry::call(handler(1)).with_shape(Shape::ServerStream).yields::<u8>(),
    ),
    ("s/get", MethodEntry::call(streaming(0))),
    ("s/both", MethodEntry::call(streaming(2)).param::<u8>("a")),
    (
      "s/drain",
      MethodEntry::call(streaming(0))
        .with_shape(Shape::ClientStream)
        .accepts::<u8>(),
    ),
    (
      "s/chat",
      MethodEntry::call(bidirectional(0))
        .with_shape(Shape::Bidirectional)
        .accepts::<u8>()
        .yields::<u8>(),
    ),
    (
      "s/relay",
      MethodEntry::call(streaming(0))
        .with_shape(Shape::Bidirectional)
        .accepts::<u8>()
        .yields::<u8>(),
    ),
    (
      "s/upload",
      MethodEntry::call(handler(0)).with_shape(Shape::ClientStream).accepts::<u8>(),
    ),
    (
      "s/echo",
      MethodEntry::call(accepting(0))
        .with_shape(Shape::Bidirectional)
        .accepts::<u8>()
        .yields::<u8>(),
    ),
    ("s/ping", MethodEntry::notify(accepting(0))),
  ]);
  assert_eq!(
    problems(&methods),
    [
      "server method s/both: the signature declares 1 params, the handler takes 2",
      "server method s/both: the handler does not serve unary calls",
      "server method s/drain: the handler does not serve client_stream calls",
      "server method s/echo: the handler does not serve bidi calls",
      "server method s/feed: the signature declares 0 params, the handler takes 1",
      "server method s/feed: the handler does not serve server_stream calls",
      "server method s/get: the handler does not serve unary calls",
      "server method s/ping: a notify method takes a unary handler",
      "server method s/relay: the handler does not serve bidi calls",
      "server method s/upload: the handler does not serve client_stream calls",
    ]
  );
  let Err(ExportError::Signatures(errors)) = manifest("app", &methods) else {
    panic!("expected signature errors");
  };
  assert_eq!(errors[1].problem(), &Problem::Shape { shape: "unary" });
}

#[test]
fn writes_each_shape_with_the_types_it_carries() {
  let methods = server(vec![
    ("s/unit", call(Shape::Unary)),
    ("s/get", call(Shape::Unary).returns::<String>().error::<u32>().idempotent()),
    ("s/feed", call(Shape::ServerStream).yields::<u8>()),
    ("s/drain", call(Shape::ClientStream).accepts::<u8>()),
    ("s/sum", call(Shape::ClientStream).accepts::<u8>().returns::<u64>()),
    ("s/chat", call(Shape::Bidirectional).accepts::<u8>().yields::<String>()),
    ("s/poke", MethodEntry::notify(handler(0)).docs("Pokes.")),
  ]);
  assert_eq!(
    exported(&methods)["services"][0]["server_methods"],
    json!([
      {"name": "chat", "kind": "call", "shape": "bidi", "accepts": "u8", "yields": "string"},
      {"name": "drain", "kind": "call", "shape": "client_stream", "accepts": "u8"},
      {"name": "feed", "kind": "call", "shape": "server_stream", "yields": "u8"},
      {"name": "get", "kind": "call", "shape": "unary", "returns": "string", "error": "u32", "idempotent": true},
      {"name": "poke", "kind": "notify", "docs": "Pokes."},
      {"name": "sum", "kind": "call", "shape": "client_stream", "accepts": "u8", "returns": "u64"},
      {"name": "unit", "kind": "call", "shape": "unary"}
    ])
  );
}

#[test]
fn groups_methods_by_service_on_both_sides() {
  let mut methods = server(vec![("b/one", call(Shape::Unary)), ("a/two", call(Shape::Unary))]);
  methods
    .registry
    .register_client_method("b/alert", MethodEntry::notify(()).param::<String>("text"))
    .unwrap();
  methods
    .registry
    .register_client_method("c/ask", MethodEntry::call(()))
    .unwrap();
  let services = exported(&methods)["services"].clone();
  assert_eq!(
    services,
    json!([
      {"name": "a", "server_methods": [{"name": "two", "kind": "call", "shape": "unary"}], "client_methods": []},
      {
        "name": "b",
        "server_methods": [{"name": "one", "kind": "call", "shape": "unary"}],
        "client_methods": [{"name": "alert", "kind": "notify", "params": [{"name": "text", "type": "string"}]}]
      },
      {"name": "c", "server_methods": [], "client_methods": [{"name": "ask", "kind": "call", "shape": "unary"}]}
    ])
  );
}

#[test]
fn refuses_types_a_kind_or_shape_does_not_carry() {
  let methods = server(vec![
    (
      "s/notify",
      MethodEntry::notify(handler(0))
        .returns::<u8>()
        .yields::<u8>()
        .accepts::<u8>()
        .error::<u8>(),
    ),
    ("s/unary", call(Shape::Unary).yields::<u8>().accepts::<u8>()),
    ("s/server", call(Shape::ServerStream).yields::<u8>().returns::<u8>()),
    ("s/client", call(Shape::ClientStream).accepts::<u8>().yields::<u8>()),
    (
      "s/bidi",
      call(Shape::Bidirectional).accepts::<u8>().yields::<u8>().returns::<u8>(),
    ),
  ]);
  assert_eq!(
    problems(&methods),
    [
      "server method s/bidi: a bidi call has no `returns`",
      "server method s/client: a client_stream call has no `yields`",
      "server method s/notify: a notification has no `returns`",
      "server method s/notify: a notification has no `yields`",
      "server method s/notify: a notification has no `accepts`",
      "server method s/notify: a notification has no `error`",
      "server method s/server: a server_stream call has no `returns`",
      "server method s/unary: a unary call has no `yields`",
      "server method s/unary: a unary call has no `accepts`",
    ]
  );
}

#[test]
fn refuses_a_streaming_call_without_its_item_types() {
  let mut methods = server(vec![
    ("s/server", call(Shape::ServerStream)),
    ("s/client", call(Shape::ClientStream).returns::<u8>()),
    ("s/bidi", call(Shape::Bidirectional)),
  ]);
  methods
    .registry
    .register_client_method(
      "s/half",
      MethodEntry::call(()).with_shape(Shape::Bidirectional).accepts::<u8>(),
    )
    .unwrap();
  assert_eq!(
    problems(&methods),
    [
      "server method s/bidi: a bidi call needs `accepts`",
      "server method s/bidi: a bidi call needs `yields`",
      "server method s/client: a client_stream call needs `accepts`",
      "server method s/server: a server_stream call needs `yields`",
      "client method s/half: a bidi call needs `yields`",
    ]
  );
}

#[test]
fn refuses_a_unary_handler_on_a_bidi_method() {
  let methods = server(vec![(
    "s/x",
    MethodEntry::call(handler(0))
      .with_shape(Shape::Bidirectional)
      .accepts::<u8>()
      .yields::<u8>(),
  )]);
  assert_eq!(
    problems(&methods),
    ["server method s/x: the handler does not serve bidi calls"]
  );
}

#[test]
fn refuses_a_signature_whose_params_the_handler_does_not_take() {
  let methods = server(vec![
    ("s/fewer", MethodEntry::call(handler(2)).param::<u8>("a")),
    ("s/more", MethodEntry::notify(handler(0)).param::<u8>("a")),
    ("s/fits", MethodEntry::call(handler(1)).param::<u8>("a")),
  ]);
  let Err(ExportError::Signatures(errors)) = manifest("app", &methods) else {
    panic!("expected signature errors");
  };
  assert_eq!(errors.len(), 2);
  assert_eq!(errors[0].method().as_str(), "s/fewer");
  assert_eq!(errors[0].problem(), &Problem::ParamCount { declared: 1, handler: 2 });
  assert_eq!(
    errors[1].to_string(),
    "server method s/more: the signature declares 1 params, the handler takes 0"
  );
}

#[test]
fn takes_the_params_of_a_client_method_from_its_signature_alone() {
  let mut methods = Services::new();
  methods
    .registry
    .register_client_method(
      "ui/show",
      MethodEntry::notify(()).param::<String>("title").param::<u8>("level"),
    )
    .unwrap();
  assert_eq!(
    exported(&methods)["services"][0]["client_methods"],
    json!([{"name": "show", "kind": "notify", "params": [{"name": "title", "type": "string"}, {"name": "level", "type": "u8"}]}])
  );
}

#[derive(pavia_contract::Contract)]
struct Nothing(());

#[derive(pavia_contract::Contract)]
struct Holder(Option<Nothing>);

#[test]
fn reports_types_that_do_not_make_a_types_table() {
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<Holder>())]);
  let error = manifest("app", &methods).unwrap_err();
  let ExportError::Types(errors) = &error else {
    panic!("{error:?}");
  };
  assert_eq!(errors, &[TypeError::OptionOfUnit { name: "Nothing".into() }]);
  assert_eq!(error.to_string(), errors[0].to_string());
}

struct Dangling;

impl Contract for Dangling {
  fn name() -> String {
    "Dangling".into()
  }

  fn contract_type(_: &mut TypeTable) -> Type {
    Type::List(Box::new(Type::Ref("Nowhere".into())))
  }
}

#[test]
fn reports_what_the_manifest_validation_finds() {
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<Dangling>())]);
  let built = manifest("app", &methods).unwrap();
  assert_eq!(built.render().unwrap_err().len(), 1);
  let error = render("app", &methods).unwrap_err();
  let ExportError::Manifest(errors) = &error else {
    panic!("{error:?}");
  };
  assert_eq!(errors.len(), 1);
  assert_eq!(
    error.to_string(),
    "`returns` of server method `s/get` refers to `Nowhere`, which is not in `types`"
  );
}

#[test]
fn fingerprints_only_a_valid_manifest_whatever_its_name() {
  let dangling = server(vec![("s/get", call(Shape::Unary).returns::<Dangling>())]);
  assert!(matches!(fingerprint("app", &dangling), Err(ExportError::Manifest(_))));
  let unfinished = server(vec![("s/feed", call(Shape::ServerStream))]);
  assert!(matches!(fingerprint("app", &unfinished), Err(ExportError::Signatures(_))));
  let fine = server(vec![("s/get", call(Shape::Unary))]);
  assert_eq!(fingerprint("app", &fine).unwrap(), fingerprint("other", &fine).unwrap());
}

#[test]
fn joins_several_errors_one_per_line() {
  let methods = server(vec![("s/a", call(Shape::ServerStream)), ("s/b", call(Shape::ServerStream))]);
  assert_eq!(
    manifest("app", &methods).unwrap_err().to_string(),
    "server method s/a: a server_stream call needs `yields`\nserver method s/b: a server_stream call needs `yields`"
  );
}

#[test]
fn reports_missing_and_stale_manifests_with_the_same_update_command() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  let missing = check_or_update("app", &methods, &path, false).unwrap_err();
  assert!(matches!(&missing, CheckError::Stale { path: file } if file == &path));
  assert!(!path.exists());
  let message = format!(
    "{} is out of date: rerun this test with PAVIA_UPDATE_MANIFEST=1",
    path.display()
  );
  assert_eq!(missing.to_string(), message);
  assert_eq!(format!("{missing:?}"), message);

  let current = render("app", &methods).unwrap();
  let renamed = render("alt", &methods).unwrap();
  let oversized = vec![0; pavia_contract::manifest::MAX_MANIFEST_BYTES + 1];
  for bytes in [
    b"".as_slice(),
    &[0xff],
    renamed.as_bytes(),
    &current.as_bytes()[..current.len() - 1],
    format!("{current} ").as_bytes(),
    &oversized,
  ] {
    fs::write(&path, bytes).unwrap();
    let stale = check_or_update("app", &methods, &path, false).unwrap_err();
    assert!(matches!(stale, CheckError::Stale { .. }));
    assert_eq!(format!("{stale:?}"), message);
    assert_eq!(fs::read(&path).unwrap(), bytes);
  }
}

#[test]
fn creates_or_replaces_the_manifest_with_the_rendered_bytes_on_request() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  let expected = render("app", &methods).unwrap();
  for previous in [None, Some("stale")] {
    if let Some(text) = previous {
      fs::write(&path, text).unwrap();
    }
    check_or_update("app", &methods, &path, true).unwrap();
    assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
    check_or_update("app", &methods, &path, false).unwrap();
    check_committed("app", &methods, &path).unwrap();
  }
}

#[test]
fn leaves_a_current_manifest_untouched_on_update() -> io::Result<()> {
  let dir = tempfile::tempdir()?;
  let path = dir.path().join("manifest.json");
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  fs::write(&path, render("app", &methods).unwrap())?;
  let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
  fs::File::options().write(true).open(&path)?.set_modified(modified)?;

  check_or_update("app", &methods, &path, true).unwrap();

  assert_eq!(fs::metadata(&path)?.modified()?, modified);
  Ok(())
}

#[test]
fn never_creates_or_replaces_a_manifest_for_an_invalid_registry() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  let methods = server(vec![("s/get", MethodEntry::call(handler(2)).param::<u8>("a"))]);
  for previous in [None, Some("unchanged")] {
    if let Some(text) = previous {
      fs::write(&path, text).unwrap();
    }
    for result in [
      check_or_update("app", &methods, &path, true),
      check_committed("app", &methods, &path),
    ] {
      assert!(matches!(result, Err(CheckError::Export(ExportError::Signatures(_)))));
    }
    match previous {
      Some(text) => assert_eq!(fs::read_to_string(&path).unwrap(), text),
      None => assert!(!path.exists()),
    }
  }
}

#[test]
fn distinguishes_manifest_io_errors_from_stale_files() {
  let dir = tempfile::tempdir().unwrap();
  let methods = Services::new();
  let read = check_or_update("app", &methods, dir.path(), false).unwrap_err();
  let CheckError::Read { path, source } = &read else {
    panic!("expected a read error, got {read}");
  };
  assert_eq!(path, dir.path());
  assert_eq!(read.to_string(), format!("cannot read {}: {source}", dir.path().display()));
  assert!(matches!(
    check_or_update("app", &methods, dir.path(), true),
    Err(CheckError::Export(ExportError::Io(_)))
  ));
  assert!(check_committed("app", &methods, dir.path()).is_err());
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
fn checks_the_manifest_named_by_the_parent() {
  let Some(path) = std::env::var_os("PAVIA_MANIFEST_CHILD") else {
    return;
  };
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  check_committed("app", &methods, path).unwrap();
}

#[test]
fn reads_the_update_request_from_the_environment() {
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  for value in [None, Some(""), Some("0"), Some("1")] {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manifest.json");
    fs::write(&path, "stale").unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
      .args([
        "--exact",
        "manifest::tests::checks_the_manifest_named_by_the_parent",
        "--test-threads",
        "1",
      ])
      .env("PAVIA_MANIFEST_CHILD", &path)
      .env_remove("RUST_TEST_NOCAPTURE")
      .env_remove("PAVIA_UPDATE_MANIFEST");
    if let Some(v) = value {
      child.env("PAVIA_UPDATE_MANIFEST", v);
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("running 1 test"), "{value:?}");
    assert_eq!(output.status.success(), value == Some("1"), "{value:?}");
    let actual = fs::read_to_string(&path).unwrap();
    if value == Some("1") {
      assert_eq!(actual, render("app", &methods).unwrap(), "{value:?}");
    } else {
      assert!(
        stdout.contains("is out of date: rerun this test with PAVIA_UPDATE_MANIFEST=1"),
        "{value:?}"
      );
      assert_eq!(actual, "stale", "{value:?}");
    }
  }
}

#[test]
fn writes_the_rendered_manifest_to_a_writer_and_a_file() {
  let methods = server(vec![("s/get", call(Shape::Unary).returns::<u8>())]);
  let text = render("app", &methods).unwrap();
  let mut written = Vec::new();
  write("app", &methods, &mut written).unwrap();
  assert_eq!(written, text.as_bytes());

  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  export("app", &methods, &path).unwrap();
  assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn writes_nothing_for_an_invalid_manifest() {
  let methods = server(vec![("s/feed", call(Shape::ServerStream))]);
  let mut written = Vec::new();
  assert!(matches!(
    write("app", &methods, &mut written),
    Err(ExportError::Signatures(_))
  ));
  assert!(written.is_empty());
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("manifest.json");
  assert!(matches!(export("app", &methods, &path), Err(ExportError::Signatures(_))));
  assert!(!path.exists());
}

#[test]
fn reports_a_write_that_fails() {
  struct Broken;

  impl io::Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
      Err(io::Error::other("disk full"))
    }

    fn flush(&mut self) -> io::Result<()> {
      Ok(())
    }
  }

  let methods = server(vec![("s/get", call(Shape::Unary))]);
  let error = write("app", &methods, &mut Broken).unwrap_err();
  assert_eq!(error.to_string(), "cannot write the manifest: disk full");
  let dir = tempfile::tempdir().unwrap();
  let missing = dir.path().join("missing").join("manifest.json");
  assert!(matches!(export("app", &methods, missing), Err(ExportError::Io(_))));
}
