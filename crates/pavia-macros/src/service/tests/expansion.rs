use proc_macro2::TokenStream;
use quote::quote;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
  Block, Expr, ExprCall, ExprMethodCall, Fields, ImplItem, Item, ItemImpl, Lit, Path, ReturnType, Stmt, Token, TraitItem, Type,
};

use super::{Client, Server, Side, expand_trait};

fn last(path: &Path) -> &syn::Ident {
  &path.segments.last().unwrap().ident
}

fn expand(side: Side, input: TokenStream) -> syn::File {
  syn::parse2(expand_trait(quote!(crate = "relay"), input, side).unwrap()).unwrap()
}

fn batch(file: &syn::File, companion: &str, side: Side) -> Vec<Block> {
  let implementation = file
    .items
    .iter()
    .find_map(|item| match item {
      Item::Impl(item) if item.trait_.as_ref().is_some_and(|(path, _)| last(path) == "Service") => Some(item),
      _ => None,
    })
    .expect("Service implementation");
  let Type::Path(target) = &*implementation.self_ty else {
    panic!("expected a companion type")
  };
  assert_eq!(last(&target.path), companion);
  let [ImplItem::Fn(method)] = implementation.items.as_slice() else {
    panic!("expected one method")
  };
  assert_eq!(method.sig.ident, "into_batch");
  let [Stmt::Expr(Expr::Call(call), None)] = method.block.stmts.as_slice() else {
    panic!("expected a batch")
  };
  let Expr::Path(path) = &*call.func else {
    panic!("expected a batch constructor")
  };
  match side {
    Server => assert!(ends_with(&path.path, "Batch", "Server")),
    Client => {
      assert!(ends_with(&path.path, "__private", "register_typed_client"));
      let syn::PathArguments::AngleBracketed(args) = &path.path.segments.last().unwrap().arguments else {
        panic!("expected the client declaration type")
      };
      assert_eq!(args.args.len(), 1);
      assert!(matches!(&args.args[0], syn::GenericArgument::Type(Type::Path(ty)) if ty.path.is_ident("Self")));
    }
  }
  assert_eq!(call.args.len(), 1);
  let Expr::Macro(entries) = &call.args[0] else {
    panic!("expected a vector of entries")
  };
  assert_eq!(last(&entries.mac.path), "vec");
  entries
    .mac
    .parse_body_with(Punctuated::<Block, Token![,]>::parse_terminated)
    .unwrap()
    .into_iter()
    .collect()
}

fn ends_with(path: &Path, owner: &str, name: &str) -> bool {
  let mut parts = path.segments.iter().rev();
  parts.next().is_some_and(|part| part.ident == name) && parts.next().is_some_and(|part| part.ident == owner)
}

#[derive(Default)]
struct Entry<'a> {
  calls: Vec<(&'a Path, &'a ExprCall)>,
  methods: Vec<&'a ExprMethodCall>,
  implementations: Vec<&'a ItemImpl>,
}

impl<'a> Visit<'a> for Entry<'a> {
  fn visit_expr_call(&mut self, call: &'a ExprCall) {
    if let Expr::Path(path) = &*call.func {
      self.calls.push((&path.path, call));
    }
    visit::visit_expr_call(self, call);
  }

  fn visit_expr_method_call(&mut self, method: &'a ExprMethodCall) {
    self.methods.push(method);
    visit::visit_expr_method_call(self, method);
  }

  fn visit_item_impl(&mut self, item: &'a ItemImpl) {
    self.implementations.push(item);
  }
}

impl<'a> Entry<'a> {
  fn read(block: &'a Block) -> Self {
    let mut entry = Self::default();
    entry.visit_block(block);
    entry
  }

  fn call(&self, owner: &str, name: &str) -> &ExprCall {
    self
      .calls
      .iter()
      .find(|(path, _)| ends_with(path, owner, name))
      .unwrap_or_else(|| panic!("missing {owner}::{name}"))
      .1
  }

  fn method(&self, name: &str) -> Option<&ExprMethodCall> {
    self.methods.iter().copied().find(|call| call.method == name)
  }

  fn docs(&self) -> Option<String> {
    let arg = self.method("docs")?.args.first().unwrap();
    let Expr::Lit(value) = arg else { panic!("expected a literal") };
    let Lit::Str(text) = &value.lit else {
      panic!("expected a string")
    };
    Some(text.value())
  }
}

#[test]
fn server_keeps_the_trait_and_derives_the_argument_contract_without_shadowing() {
  let file = expand(
    Server,
    quote! {
      pub trait Store {
        async fn put(&self, key: __PaviaService, value: __PaviaArgs) -> bool;
      }
    },
  );
  let Item::Trait(item) = &file.items[0] else {
    panic!("expected the service trait")
  };
  let TraitItem::Fn(method) = &item.items[0] else {
    panic!("expected put")
  };
  assert!(method.sig.asyncness.is_none());
  assert!(matches!(&method.sig.output, ReturnType::Type(_, ty) if matches!(&**ty, Type::ImplTrait(_))));
  let Item::Struct(companion) = &file.items[1] else {
    panic!("expected a companion")
  };
  assert_eq!(companion.ident, "StoreService");
  assert!(matches!(&companion.fields, Fields::Unnamed(fields) if fields.unnamed.len() == 1));
  assert_ne!(companion.generics.type_params().next().unwrap().ident, "__PaviaService");

  let entries = batch(&file, "StoreService", Server);
  let [entry] = entries.as_slice() else {
    panic!("expected one method")
  };
  let registration = Entry::read(entry);
  assert!(registration.method("returns").is_some());
  assert!(!entry.stmts.iter().any(|stmt| matches!(stmt, Stmt::Item(Item::Fn(_)))));
  for name in ["Contract", "ContractValue"] {
    let implementation = registration
      .implementations
      .iter()
      .find(|item| {
        item
          .trait_
          .as_ref()
          .is_some_and(|(path, _)| ends_with(path, "contract", name))
      })
      .expect("argument conversion");
    let path = &implementation.trait_.as_ref().unwrap().0;
    assert_eq!(quote!(#path).to_string(), format!("relay :: contract :: {name}"));
    let Type::Path(ty) = &*implementation.self_ty else {
      panic!("expected a tuple struct")
    };
    assert_ne!(last(&ty.path), "__PaviaArgs");
  }
}

fn alerts() -> syn::File {
  expand(
    Client,
    quote! {
      #[pavia(docs)]
      pub trait Alerts {
        #[doc = " Read the latest alert."]
        fn latest(id: u64) -> Result<String, Detail>;
        #[pavia(notify)]
        fn reset();
        fn upload(#[pavia(accepts)] stream: Accepts<u8>) -> u64;
      }
    },
  )
}

#[test]
fn alerts_proxy_includes_calls_and_notifications_but_skips_streams() {
  let file = alerts();
  let mut methods = Vec::new();
  for item in &file.items {
    let Item::Impl(item) = item else { continue };
    let Type::Path(target) = &*item.self_ty else { continue };
    if last(&target.path) != "AlertsProxy" {
      continue;
    }
    for member in &item.items {
      if let ImplItem::Fn(method) = member {
        methods.push(method.sig.ident.to_string());
      }
    }
  }
  methods.sort_unstable();
  assert_eq!(methods, ["latest", "reset"]);
}

#[test]
fn client_registers_declarations_with_value_checks_and_no_handler() {
  let file = alerts();
  let Item::Struct(companion) = &file.items[0] else {
    panic!("expected a client declaration")
  };
  assert_eq!(companion.ident, "AlertsClient");
  assert!(matches!(companion.fields, Fields::Unit));
  let entries = batch(&file, "AlertsClient", Client);
  let [call, notify, upload] = entries.as_slice() else {
    panic!("expected a call, a notification and a stream")
  };
  for entry in [call, notify] {
    assert!(
      !entry
        .stmts
        .iter()
        .any(|stmt| matches!(stmt, Stmt::Item(Item::Fn(f)) if f.sig.ident == "__pavia_value"))
    );
  }
  let Stmt::Item(Item::Fn(check)) = &upload.stmts[0] else {
    panic!("expected a value check")
  };
  assert_eq!(check.sig.ident, "__pavia_value");
  assert_eq!(check.sig.generics.params.len(), 1);
  let param = check.sig.generics.type_params().next().unwrap();
  assert_eq!(param.bounds.len(), 1);
  let bound = param.bounds.first().unwrap();
  assert_eq!(quote!(#bound).to_string(), "relay :: contract :: ContractValue");
  assert!(Entry::read(upload).method("accepts").is_some());
  let call = Entry::read(call);
  assert!(matches!(&call.call("MethodEntry", "call").args[0], Expr::Tuple(tuple) if tuple.elems.is_empty()));
  assert!(call.method("returns").is_some());
  assert!(call.method("error").is_some());
  assert_eq!(call.docs().as_deref(), Some("Read the latest alert."));
  let notify = Entry::read(notify);
  notify.call("MethodEntry", "notify");
  assert!(notify.method("returns").is_none());
  assert_eq!(notify.docs(), None);
}

#[test]
fn stream_injections_select_the_handler_and_return_shape() {
  let file = expand(
    Server,
    quote! {
      trait Transfer {
        #[doc = " Private."]
        async fn ping(&self) -> u8;
        #[doc = " Upload."]
        #[pavia(docs)]
        async fn upload(&self, #[pavia(accepts)] input: Accepts<u8>) -> u64;
        async fn download(&self, #[pavia(yields)] output: Yields<u8>);
        async fn pipe(&self, #[pavia(context)] ctx: HandlerContext, #[pavia(yields)] dst: Yields<u8>,
                      #[pavia(accepts)] src: Accepts<u8>);
      }
    },
  );
  let entries = batch(&file, "TransferService", Server);
  let cases = [
    ("with_context", None, false, false),
    ("client_stream", Some("ClientStream"), true, false),
    ("server_stream", Some("ServerStream"), false, true),
    ("bidi", Some("Bidirectional"), true, true),
  ];
  assert_eq!(entries.len(), cases.len());
  for (block, (handler, shape, input, output)) in entries.iter().zip(cases) {
    let entry = Entry::read(block);
    let Expr::Closure(body) = &entry.call("Handler", handler).args[1] else {
      panic!("expected a handler closure")
    };
    assert_eq!(body.inputs.len(), 2 + usize::from(input) + usize::from(output));
    assert_eq!(entry.method("accepts").is_some(), input);
    assert_eq!(entry.method("yields").is_some(), output);
    assert_eq!(entry.method("returns").is_some(), !output);
    let actual = entry.method("with_shape").map(|call| {
      let Expr::Path(path) = &call.args[0] else {
        panic!("expected a shape")
      };
      last(&path.path).to_string()
    });
    assert_eq!(actual.as_deref(), shape);
  }
  assert_eq!(Entry::read(&entries[0]).docs(), None);
  assert_eq!(Entry::read(&entries[1]).docs().as_deref(), Some("Upload."));
  let pipe = Entry::read(&entries[3]);
  pipe.call("Context", "from_context");
  pipe.call("Input", "from_stream");
  pipe.call("Output", "from_stream");
}
