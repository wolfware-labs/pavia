mod expansion;

use super::Side::{Client, Server};
use super::{Side, expand_trait};

const ASYNCNESS: &str = "service methods must be async and client declarations must be synchronous";
const PLAIN_TRAIT: &str = "expected a plain trait without generics, bounds or a where clause";
const RECEIVER: &str = "expected `&self` as the first argument";
const REQUIRED: &str = "expected a required method without modifiers, generics or a body";
const OWNED: &str = "expected a named, owned contract type";
const NAMED: &str = "expected a named parameter";
const NO_SELF: &str = "`Self` names the generated companion. Name the type explicitly";
const ORDER: &str = "injections must precede wire parameters";
const CONTEXT: &str = "context is allowed only immediately after `&self`";
const UNIT: &str = "a method with `yields` must return unit on success";
const NO_RETURN: &str = "notifications must omit the return type";
const NO_STREAM: &str = "notifications cannot stream";
const NO_RETRY: &str = "notifications cannot be idempotent";
const ATTRS: &str = "only literal documentation and `pavia` attributes are supported";
const PARAM_ATTRS: &str = "only `pavia` injections are supported on parameters";
const OPTIONS: &str = "expected `rename`, `docs`, `notify` or `idempotent`. Authorization options are not supported (#165)";
const RESULT: &str = "spell both types as `Result<Success, Error>`";
const UNTYPED: &str = "data::Value is untyped. Typed `any` parameters are tracked in #514";
const TOO_LONG: &str = "a manifest name cannot exceed 255 bytes";
const ITEM: &str = "expected a method signature";
const NON_ASCII: &str = "`café` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)";

fn assert_expansion(side: Side, args: &str, input: &str, expected: &[(&str, &str, &str)]) {
  let result = expand_trait(args.parse().unwrap(), input.parse().unwrap(), side);
  if expected.is_empty() {
    assert!(!result.unwrap_or_else(|err| panic!("{input}: {err}")).is_empty());
    return;
  }
  let Err(errors) = result else {
    panic!("accepted {input}, expected {expected:?}");
  };
  let errors = errors.into_iter().collect::<Vec<_>>();
  assert_eq!(errors.len(), expected.len(), "{input}: {errors:?}");
  for (error, &(case, message, source)) in errors.iter().zip(expected) {
    assert_eq!(error.to_string(), message, "{case}");
    assert_eq!(error.span().source_text().as_deref(), Some(source), "{case}");
  }
}

#[test]
fn checks_declaration_grammar() {
  for side in [Server, Client] {
    for (args, input) in [
      ("", "trait Empty {}"),
      (
        r#"crate = "::relay", rename = "Renamed""#,
        r#"#[doc = " API"] #[pavia(docs)] pub trait Api {}"#,
      ),
      ("", "pub(crate) trait r#type {}"),
    ] {
      assert_expansion(side, args, input, &[]);
    }
    assert_expansion(
      side,
      "",
      "trait Api { const LIMIT: u8; }",
      &[("constant", ITEM, "const LIMIT: u8;")],
    );
    assert_expansion(
      side,
      "rename = 7",
      "trait Api {}",
      &[("literal", "expected string literal", "7")],
    );
    assert_expansion(
      side,
      r#"crate = "bad-name""#,
      "trait Api {}",
      &[("path", "unexpected token", r#""bad-name""#)],
    );
    let method = |arguments: &str, output: &str| match side {
      Server => format!("async fn call(&self, {arguments}) {output};"),
      Client => format!("fn call({arguments}) {output};"),
    };
    for (attrs, args, output) in [
      ("", "", ""),
      ("", "r#type: u8", "-> ()"),
      (
        r#"#[doc = " text"] #[pavia(rename = "fetch", docs, idempotent)]"#,
        "a: u8, b: String",
        "-> u64",
      ),
      ("", "param: Vec<T>", "-> Result<T, E>"),
      ("", "#[pavia(accepts)] src: A, x: u8", "-> ::std::result::Result<u64, E>"),
      ("", "#[pavia(yields)] dst: Y", "-> Result<(), E>"),
      ("", "#[pavia(accepts)] src: A, #[pavia(yields)] dst: Y", "-> ()"),
      ("", "#[pavia(yields)] dst: Y, #[pavia(accepts)] src: A, x: u8", ""),
      ("#[pavia(notify)]", "x: u8", ""),
    ] {
      let declaration = method(args, output);
      assert_expansion(side, "", &format!("trait Api {{ {attrs} {declaration} }}"), &[]);
    }
    for (key, args, output, message, span) in [
      ("extra_result", "", "-> Result<X, Y, Z>", RESULT, "Result<X, Y, Z>"),
      ("infer", "value: _", "", OWNED, "_"),
      ("ref_param", "ref n: u8", "", "expected a plain parameter name", "ref n"),
      ("subpattern", "n @ _: u8", "", "expected a plain parameter name", "n @ _"),
      ("object", "value: dyn Trait", "", OWNED, "dyn Trait"),
      ("duplicate_raw", "n: u8, r#n: u8", "", "duplicate parameter name", "r#n"),
      (
        "unknown_injection",
        "#[pavia(bad)] ctx: C",
        "",
        "expected `context`, `accepts` or `yields`",
        "bad",
      ),
    ] {
      let declaration = method(args, output);
      assert_expansion(side, "", &format!("trait Api {{ {declaration} }}"), &[(key, message, span)]);
    }
    for (key, attr) in [
      ("cfg_trait", "#[cfg(any())]"),
      ("cfg_attr_trait", "#[cfg_attr(any(), allow(unused))]"),
    ] {
      assert_expansion(side, "", &format!("{attr} trait Api {{}}"), &[(key, ATTRS, attr)]);
    }
  }
  assert_expansion(
    Server,
    "",
    "trait Api { async fn get(&self, #[pavia(context)] ctx: C, #[pavia(accepts)] s: A); #[pavia(notify)] async fn tick(&self, #[pavia(context)] c: C); }",
    &[],
  );
  assert_expansion(
    Server,
    "",
    "trait Api { async fn lifetime(&'static self); async fn marked(#[a] &self); async fn missing(); }",
    &[
      ("lifetime", RECEIVER, "lifetime"),
      ("marked", RECEIVER, "marked"),
      ("missing", RECEIVER, "missing"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait Api { extern "C" fn ffi(); fn extra(x: u8, ...); const fn constant(); }"#,
    &[
      ("abi", REQUIRED, "ffi"),
      ("variadic", REQUIRED, "extra"),
      ("const", REQUIRED, "constant"),
    ],
  );
  assert_expansion(
    Client,
    "",
    "trait Api { #[pavia(notify)] fn tick() -> (); #[pavia(notify)] fn receive(#[pavia(accepts)] s: A); }",
    &[("client_unit", NO_RETURN, "-> ()"), ("client_input", NO_STREAM, "s")],
  );
}

#[test]
fn checks_name_boundaries() {
  for side in [Server, Client] {
    let signature = match side {
      Server => "async fn call(&self, n: u8);",
      Client => "fn call(n: u8);",
    };
    for name in ["a", "_1", &"x".repeat(255), &"x".repeat(256)] {
      let literal = format!(r#""{name}""#);
      let rename = format!("rename = {literal}");
      for (args, input, span) in [
        ("", format!("trait {name} {{}}"), name),
        ("", format!("trait Api {{ {} }}", signature.replace("call", name)), name),
        (
          "",
          format!("trait Api {{ {} }}", signature.replace("n:", &format!("{name}:"))),
          name,
        ),
        (rename.as_str(), "trait Api {}".to_owned(), literal.as_str()),
        (
          "",
          format!("trait Api {{ #[pavia({rename})] {signature} }}"),
          literal.as_str(),
        ),
      ] {
        let over = [("name_too_long", TOO_LONG, span)];
        assert_expansion(side, args, &input, if name.len() == 256 { &over } else { &[] });
      }
    }
    for name in ["", "1abc", "x-y", "a/b", "café"] {
      let literal = format!(r#""{name}""#);
      let message = format!("`{name}` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)");
      assert_expansion(
        side,
        &format!("rename = {literal}"),
        "trait Api {}",
        &[("rename", &message, &literal)],
      );
    }
  }
}

#[test]
fn caps_method_diagnostics() {
  let errors = [
    ("cap_1", ASYNCNESS, "one"),
    ("cap_2", ASYNCNESS, "two"),
    ("cap_3", ASYNCNESS, "three"),
    ("cap_4", ASYNCNESS, "four"),
    ("cap_5", ASYNCNESS, "five"),
    ("cap_6", ASYNCNESS, "six"),
    ("cap_7", ASYNCNESS, "seven"),
    ("cap_8", ASYNCNESS, "eight"),
  ];
  let mut methods = String::new();
  for (index, name) in errors.iter().map(|row| row.2).chain(["nine"]).enumerate() {
    methods.push_str(&format!("fn {name}(&self);"));
    assert_expansion(
      Server,
      "",
      &format!("trait TooMany {{ {methods} }}"),
      &errors[..(index + 1).min(8)],
    );
  }
  assert_expansion(
    Server,
    "",
    "trait Mixed { fn sync(&self); type Output; }",
    &[("mixed_sync", ASYNCNESS, "sync"), ("mixed_type", ITEM, "type Output;")],
  );
}

#[test]
fn rejects_attributes() {
  assert_expansion(
    Server,
    "",
    r#"trait Wrong {
    #[pavia(authorization = "admin")] async fn policy(&self);
    #[pavia(optional)] async fn optional(&self);
    #[pavia(rename = "bad/name")] async fn bad(&self);
    #[pavia(idempotent, idempotent)] async fn twice(&self);
    #[cfg(any())] async fn conditional(&self);
    async fn conditional_arg(&self, #[cfg_attr(any(), allow(unused))] arg: u8);
    #[doc = concat!("one", "two")] async fn computed(&self);
    #[pavia(docs)] #[pavia(docs)] async fn repeated(&self);
  }"#,
    &[
      ("server_authorization", OPTIONS, "authorization"),
      ("server_optional", OPTIONS, "optional"),
      (
        "server_bad_rename",
        "`bad/name` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)",
        "\"bad/name\"",
      ),
      ("server_twice_idempotent", "`idempotent` is given twice", "idempotent"),
      ("server_cfg", ATTRS, "#[cfg(any())]"),
      ("server_cfg_attr_param", PARAM_ATTRS, "#[cfg_attr(any(), allow(unused))]"),
      (
        "server_computed_doc",
        "expected a literal documentation string",
        "concat!(\"one\", \"two\")",
      ),
      ("server_twice_docs", "`docs` is given twice", "docs"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait More {
    #[cfg_attr(any(), allow(unused))] fn flag();
    fn arg(#[cfg(any())] n: u8);
    #[pavia(notify, notify)] fn twice();
    #[pavia(autherize)] fn policy();
    #[deprecated] fn old();
    fn wrong(#[pavia(rename = "n")] arg: u32);
  }"#,
    &[
      ("client_cfg_attr", ATTRS, "#[cfg_attr(any(), allow(unused))]"),
      ("client_cfg_param", PARAM_ATTRS, "#[cfg(any())]"),
      ("client_twice_notify", "`notify` is given twice", "notify"),
      ("client_autherize", OPTIONS, "autherize"),
      ("client_deprecated", ATTRS, "#[deprecated]"),
      ("client_param_rename", "expected `context`, `accepts` or `yields`", "rename"),
    ],
  );
}

#[test]
fn rejects_non_literal_trait_documentation() {
  assert_expansion(
    Server,
    "",
    "#[doc(hidden)] trait Api {}",
    &[("hidden", "expected literal documentation", "#[doc(hidden)]")],
  );
}

#[test]
fn rejects_rename_on_the_trait_itself() {
  assert_expansion(
    Server,
    "",
    r#"#[pavia(rename = "x")] trait Api {}"#,
    &[("trait_rename", "expected `docs` on a trait", "rename")],
  );
}

#[test]
fn rejects_result_without_arguments() {
  assert_expansion(
    Server,
    "",
    "trait Api { async fn call(&self) -> Result; }",
    &[("bare_result", RESULT, "Result")],
  );
}

#[test]
fn reports_an_overlong_generated_argument_name() {
  let prefix = "__PaviaArgs";
  let params = (prefix.len()..=255)
    .map(|len| format!("{prefix}{}: u8", "_".repeat(len - prefix.len())))
    .collect::<Vec<_>>()
    .join(", ");
  let input = format!("trait Api {{ async fn call(&self, {params}); }}");
  let error = expand_trait(Default::default(), input.parse().unwrap(), Server).unwrap_err();
  assert_eq!(error.to_string(), TOO_LONG);
}

#[test]
fn rejects_traits() {
  assert_expansion(
    Server,
    "",
    "trait Generic<T> { async fn run(&self); }",
    &[("server_generic_trait", PLAIN_TRAIT, "Generic")],
  );
  assert_expansion(
    Server,
    "",
    "trait Bounds: Send { async fn run(&self); }",
    &[("server_bounds", PLAIN_TRAIT, "Bounds")],
  );
  assert_expansion(
    Client,
    "",
    "trait Where where Self: Sized { fn run(); }",
    &[("client_where", PLAIN_TRAIT, "Where")],
  );
  assert_expansion(
    Client,
    "",
    "trait Item { type Output; }",
    &[("client_item", ITEM, "type Output;")],
  );
  assert_expansion(
    Server,
    "",
    "unsafe trait Unsafe { async fn run(&self); }",
    &[("server_unsafe_trait", PLAIN_TRAIT, "Unsafe")],
  );
  assert_expansion(
    Client,
    "rename = \"bad-name\"",
    "trait Bad {}",
    &[(
      "client_bad_name",
      "`bad-name` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)",
      "\"bad-name\"",
    )],
  );
  assert_expansion(
    Server,
    "",
    "trait Café {}",
    &[(
      "server_non_ascii_trait",
      "`Café` is not a contract name: names match [A-Za-z_][A-Za-z0-9_]* (spec 12.2)",
      "Café",
    )],
  );
  let long = format!(r#""{}""#, "x".repeat(256));
  assert_expansion(
    Client,
    &format!("rename = {long}"),
    "trait Long {}",
    &[("client_long_rename", TOO_LONG, &long)],
  );
  assert_expansion(
    Server,
    "rename = \"one\", rename = \"two\"",
    "trait Twice {}",
    &[("server_repeat_rename", "`rename` is given twice", "rename")],
  );
  assert_expansion(
    Client,
    "crate = \"here\", crate = \"there\"",
    "trait DuplicateCrate {}",
    &[("client_repeat_crate", "`crate` is given twice", "crate")],
  );
  assert_expansion(
    Server,
    "auth = \"admin\"",
    "trait Policy {}",
    &[("server_auth", "expected `rename` or `crate`", "auth")],
  );
  assert_expansion(
    Server,
    "",
    "#[allow(dead_code)] trait Attr {}",
    &[("server_attr", ATTRS, "#[allow(dead_code)]")],
  );
  assert_expansion(
    Server,
    "",
    "trait Duplicate { async fn one(&self); #[pavia(rename = \"one\")] async fn two(&self); }",
    &[("server_duplicate_wire", "duplicate method name", "\"one\"")],
  );
}

#[test]
fn rejects_methods() {
  assert_expansion(
    Server,
    "",
    r#"trait Wrong {
    fn sync(&self);
    async fn owned(self);
    async fn mutable(&mut self);
    async fn typed(self: &Self);
    async fn generic<T>(&self, value: T);
    async fn default(&self) {}
    async fn pattern(&self, (a, b): (u8, u8));
    async fn future(&self) -> impl Future<Output = ()>;
  }"#,
    &[
      ("server_sync", ASYNCNESS, "sync"),
      ("server_owned_self", RECEIVER, "owned"),
      ("server_mut_self", RECEIVER, "mutable"),
      ("server_typed_self", RECEIVER, "typed"),
      ("server_generic_method", REQUIRED, "generic"),
      ("server_body", REQUIRED, "default"),
      ("server_pattern", NAMED, "(a, b)"),
      ("server_impl_future", OWNED, "impl Future<Output = ()>"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait Callback {
    async fn delayed();
    fn receiver(&self);
    fn borrowed(text: &str);
    fn unnamed(_: u8);
    fn duplicate(a: u8, a: u8);
    fn result() -> Result<String>;
    fn wildcard(value: impl Send);
    fn bytes(value: pavia_server::proto::data::Value);
  }"#,
    &[
      ("client_async", ASYNCNESS, "delayed"),
      ("client_receiver", "unexpected receiver", "&self"),
      ("client_borrowed", OWNED, "&str"),
      ("client_unnamed", NAMED, "_"),
      ("client_duplicate", "duplicate parameter name", "a"),
      ("client_short_result", RESULT, "Result<String>"),
      ("client_impl_send", OWNED, "impl Send"),
      ("client_raw_value", UNTYPED, "pavia_server::proto::data::Value"),
    ],
  );
  assert_expansion(
    Server,
    "",
    r#"trait More {
    async fn wrong(&self, mut n: u64);
    async fn unknown(&self, x: u64) -> Result<u64>;
    async fn bytes(&self, value: pavia_server::proto::data::Value);
    async fn broken(&self) where Self: Copy;
    async unsafe fn unchecked(&self);
  }"#,
    &[
      ("server_mut_param", "expected a plain parameter name", "mut n"),
      ("server_short_result", RESULT, "Result<u64>"),
      ("server_raw_value", UNTYPED, "pavia_server::proto::data::Value"),
      ("server_where", REQUIRED, "broken"),
      ("server_unsafe_method", REQUIRED, "unchecked"),
    ],
  );
}

#[test]
fn rejects_injections() {
  assert_expansion(
    Server,
    "",
    r#"trait Wrong {
    async fn late(&self, value: u8, #[pavia(context)] ctx: Context);
    async fn after(&self, #[pavia(yields)] a: A, #[pavia(context)] ctx: Context);
    async fn twice(&self, #[pavia(context)] a: A, #[pavia(context)] b: B);
    async fn args(&self, #[pavia(context, accepts)] a: A);
    async fn repeated(&self, #[pavia(accepts)] a: A, #[pavia(accepts)] b: B);
    async fn output(&self, #[pavia(yields)] y: Y) -> Result<String, Error>;
    async fn extra(&self, value: u8, #[pavia(yields)] y: Y);
  }"#,
    &[
      ("server_late_context", ORDER, "ctx"),
      ("server_context_after_output", CONTEXT, "ctx"),
      ("server_double_context", CONTEXT, "b"),
      ("server_two_markers", "expected only one injection per parameter", "accepts"),
      ("server_double_input", "duplicate stream injection", "b"),
      ("server_nonunit_result_output", UNIT, "String"),
      ("server_late_output", ORDER, "y"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait More {
    fn ctx(#[pavia(context)] a: A);
    fn repeated(#[pavia(yields)] a: A, #[pavia(yields)] b: B);
    fn output(#[pavia(yields)] y: Y) -> u64;
    fn late(n: u32, #[pavia(accepts)] a: A);
  }"#,
    &[
      ("client_context", CONTEXT, "a"),
      ("client_double_output", "duplicate stream injection", "b"),
      ("client_nonunit_output", UNIT, "u64"),
      ("client_late_input", ORDER, "a"),
    ],
  );
}

#[test]
fn rejects_notify() {
  assert_expansion(
    Server,
    "",
    r#"trait Notices {
    #[pavia(notify)] async fn explicit(&self) -> ();
    #[pavia(notify)] async fn value(&self) -> u64;
    #[pavia(notify)] async fn fallible(&self) -> Result<(), String>;
    #[pavia(notify)] async fn input(&self, #[pavia(accepts)] stream: Accepts<u64>);
    #[pavia(notify)] async fn output(&self, #[pavia(yields)] stream: Yields<u64>);
    #[pavia(notify, idempotent)] async fn retry(&self);
  }"#,
    &[
      ("server_notify_unit", NO_RETURN, "-> ()"),
      ("server_notify_value", NO_RETURN, "-> u64"),
      ("server_notify_error", NO_RETURN, "-> Result<(), String>"),
      ("server_notify_input", NO_STREAM, "stream"),
      ("server_notify_output", NO_STREAM, "stream"),
      ("server_notify_idempotent", NO_RETRY, "retry"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait More {
    #[pavia(notify)] fn fallible() -> Result<(), String>;
    #[pavia(notify)] fn output(#[pavia(yields)] stream: Yields<u64>);
    #[pavia(idempotent, notify)] fn retry();
  }"#,
    &[
      ("client_notify_error", NO_RETURN, "-> Result<(), String>"),
      ("client_notify_output", NO_STREAM, "stream"),
      ("client_idempotent_notify", NO_RETRY, "retry"),
    ],
  );
}

#[test]
fn rejects_non_ascii() {
  assert_expansion(
    Server,
    "",
    "trait Shop { async fn café(&self); }",
    &[("server_non_ascii_method", NON_ASCII, "café")],
  );
  assert_expansion(
    Client,
    "",
    "trait Menu { fn f(café: u8); }",
    &[("client_non_ascii_param", NON_ASCII, "café")],
  );
}

#[test]
fn rejects_self() {
  assert_expansion(
    Server,
    "",
    r#"trait Mirror {
    async fn other(&self, value: Self);
    async fn copy(&self) -> Self;
    async fn read(&self) -> Result<Self, pavia_server::methods::HandlerError>;
    async fn many(&self, values: Vec<Self>);
    async fn pair(&self) -> (u32, Self);
    async fn stream(&self, #[pavia(yields)] out: pavia_server::service::Yields<Self>);
  }"#,
    &[
      ("server_self_param", NO_SELF, "Self"),
      ("server_self_success", NO_SELF, "Self"),
      ("server_self_result", NO_SELF, "Self"),
      ("server_self_vec", NO_SELF, "Self"),
      ("server_self_tuple", NO_SELF, "Self"),
      ("server_self_output", NO_SELF, "Self"),
    ],
  );
  assert_expansion(
    Client,
    "",
    r#"trait Callback {
    fn get() -> Result<u8, Self>;
    fn named(value: Self::Value);
    fn alias() -> Self::Result<u8, String>;
  }"#,
    &[
      ("client_self_error", NO_SELF, "Self"),
      ("client_self_path", NO_SELF, "Self::Value"),
      ("client_self_result", NO_SELF, "Self::Result<u8, String>"),
    ],
  );
}
