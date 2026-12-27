mod proxy;
mod registration;

use std::collections::HashSet;

use proc_macro_crate::crate_name;
use proc_macro2::TokenStream;
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
  Attribute, Error, Expr, FnArg, GenericArgument, Ident, ItemTrait, Lit, LitStr, Meta, Pat, Path, PathArguments, ReceiverKind,
  ReturnType, Safety, TraitItem, TraitItemFn, Type, parse_quote,
};

use crate::attr::refuse_repeated;
use crate::krate::server_paths;
use crate::name::{self, Rename};

const MAX_DIAGNOSTICS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
  Server,
  Client,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Injection {
  Context,
  Accepts,
  Yields,
}

struct Method {
  ident: Ident,
  path: String,
  docs: Option<String>,
  notify: bool,
  idempotent: bool,
  injected: Vec<(Injection, Type)>,
  params: Vec<(String, Type)>,
  success: Type,
  failure: Option<(Type, Type)>,
}

impl Method {
  fn injection(&self, kind: Injection) -> Option<&Type> {
    self.injected.iter().find(|(key, _)| *key == kind).map(|(_, ty)| ty)
  }
}

#[derive(Default)]
struct Options {
  rename: Option<Rename>,
  docs: bool,
  notify: bool,
  idempotent: bool,
  lines: Vec<String>,
}

fn options(attrs: &mut Vec<Attribute>, method: bool) -> syn::Result<Options> {
  let mut options = Options::default();
  for attr in attrs.iter() {
    if attr.path().is_ident("doc") {
      let Meta::NameValue(pair) = &attr.meta else {
        return Err(Error::new_spanned(attr, "expected literal documentation"));
      };
      if let Expr::Lit(literal) = &pair.value
        && let Lit::Str(line) = &literal.lit
      {
        let text = line.value();
        options.lines.push(text.strip_prefix(' ').unwrap_or(&text).to_owned());
        continue;
      }
      return Err(Error::new_spanned(&pair.value, "expected a literal documentation string"));
    }
    if !attr.path().is_ident("pavia") {
      return Err(Error::new_spanned(
        attr,
        "only literal documentation and `pavia` attributes are supported",
      ));
    }
    attr.parse_nested_meta(|meta| {
      let slot = if meta.path.is_ident("docs") {
        &mut options.docs
      } else if !method {
        return Err(meta.error("expected `docs` on a trait"));
      } else if meta.path.is_ident("rename") {
        return rename(meta, &mut options.rename);
      } else if meta.path.is_ident("notify") {
        &mut options.notify
      } else if meta.path.is_ident("idempotent") {
        &mut options.idempotent
      } else {
        return Err(
          meta.error("expected `rename`, `docs`, `notify` or `idempotent`. Authorization options are not supported (#165)"),
        );
      };
      refuse_repeated(*slot, &meta)?;
      *slot = true;
      Ok(())
    })?;
  }
  attrs.retain(|attr| attr.path().is_ident("doc"));
  Ok(options)
}

fn injection(attrs: &mut Vec<Attribute>) -> syn::Result<Option<Injection>> {
  let mut found = None;
  for attr in attrs.drain(..) {
    if !attr.path().is_ident("pavia") {
      return Err(Error::new_spanned(
        attr,
        "only `pavia` injections are supported on parameters",
      ));
    }
    attr.parse_nested_meta(|meta| {
      if found.is_some() {
        return Err(meta.error("expected only one injection per parameter"));
      }
      found = Some(if meta.path.is_ident("context") {
        Injection::Context
      } else if meta.path.is_ident("accepts") {
        Injection::Accepts
      } else if meta.path.is_ident("yields") {
        Injection::Yields
      } else {
        return Err(meta.error("expected `context`, `accepts` or `yields`"));
      });
      Ok(())
    })?;
  }
  Ok(found)
}

fn reject_self(ty: &Type) -> syn::Result<()> {
  struct Check(Option<Error>);

  impl Visit<'_> for Check {
    fn visit_type_path(&mut self, ty: &syn::TypePath) {
      if self.0.is_some() {
        return;
      }
      if ty.path.segments.first().is_some_and(|segment| segment.ident == "Self") {
        self.0 = Some(Error::new_spanned(
          ty,
          "`Self` names the generated companion. Name the type explicitly",
        ));
      } else {
        visit::visit_type_path(self, ty);
      }
    }
  }

  let mut check = Check(None);
  check.visit_type(ty);
  check.0.map_or(Ok(()), Err)
}

fn owned(ty: &Type) -> syn::Result<()> {
  if matches!(
    ty,
    Type::Reference(_) | Type::ImplTrait(_) | Type::Infer(_) | Type::TraitObject(_)
  ) {
    return Err(Error::new_spanned(ty, "expected a named, owned contract type"));
  }
  if let Type::Path(path) = ty {
    let mut segments = path.path.segments.iter().rev();
    if segments.next().is_some_and(|s| s.ident == "Value") && segments.next().is_some_and(|s| s.ident == "data") {
      return Err(Error::new_spanned(
        ty,
        "data::Value is untyped. Typed `any` parameters are tracked in #514",
      ));
    }
  }
  reject_self(ty)
}

fn result(ty: &Type) -> syn::Result<Option<(Type, Type)>> {
  let Type::Path(path) = ty else { return Ok(None) };
  let Some(last) = path.path.segments.last().filter(|s| s.ident == "Result") else {
    return Ok(None);
  };
  if let PathArguments::AngleBracketed(args) = &last.arguments {
    let mut args = args.args.iter();
    if let (Some(GenericArgument::Type(ok)), Some(GenericArgument::Type(err)), None) = (args.next(), args.next(), args.next()) {
      return Ok(Some((ok.clone(), err.clone())));
    }
  }
  Err(Error::new_spanned(ty, "spell both types as `Result<Success, Error>`"))
}

fn rename(meta: ParseNestedMeta<'_>, slot: &mut Option<Rename>) -> syn::Result<()> {
  refuse_repeated(slot.is_some(), &meta)?;
  let literal: LitStr = meta.value()?.parse()?;
  *slot = Some(Rename {
    value: literal.value(),
    span: literal.span(),
  });
  Ok(())
}

pub(super) fn expand_trait(args: TokenStream, input: TokenStream, side: Side) -> syn::Result<TokenStream> {
  let mut item: ItemTrait = syn::parse2(input)?;
  let mut renamed = None;
  let mut explicit = None;
  syn::meta::parser(|meta| {
    if meta.path.is_ident("rename") {
      rename(meta, &mut renamed)
    } else if meta.path.is_ident("crate") {
      refuse_repeated(explicit.is_some(), &meta)?;
      let path: LitStr = meta.value()?.parse()?;
      explicit = Some(path.parse_with(Path::parse_mod_style)?);
      Ok(())
    } else {
      Err(meta.error("expected `rename` or `crate`"))
    }
  })
  .parse2(args)?;
  item.modifiers.require_empty()?;
  if item.unsafety.is_some()
    || item.colon_token.is_some()
    || item.generics.lt_token.is_some()
    || item.generics.where_clause.is_some()
  {
    return Err(Error::new(
      item.ident.span(),
      "expected a plain trait without generics, bounds or a where clause",
    ));
  }
  let name = name::of(&item.ident, renamed.as_ref())?;
  let publish = options(&mut item.attrs, false)?.docs;
  let mut errors: Option<Error> = None;
  let mut count = 0;
  let mut methods = Vec::new();
  let mut seen = HashSet::new();
  for member in &mut item.items {
    let parsed = match member {
      TraitItem::Fn(function) => parse_method(function, &name, side, publish, &mut seen),
      _ => Err(Error::new_spanned(member, "expected a method signature")),
    };
    match parsed {
      Ok(method) => methods.push(method),
      Err(error) => {
        if let Some(first) = &mut errors {
          first.combine(error);
        } else {
          errors = Some(error);
        }
        count += 1;
        if count == MAX_DIAGNOSTICS {
          break;
        }
      }
    }
  }
  if let Some(error) = errors {
    return Err(error);
  }
  let paths = server_paths(explicit.as_ref(), crate_name("pavia-server"));
  registration::expand(&paths, item, &methods, side)
}

fn parse_method(
  function: &mut TraitItemFn,
  service: &str,
  side: Side,
  publish: bool,
  seen: &mut HashSet<String>,
) -> syn::Result<Method> {
  function.modifiers.require_empty()?;
  let options = options(&mut function.attrs, true)?;
  let sig = &mut function.sig;
  let name = name::of(&sig.ident, options.rename.as_ref())?;
  if !seen.insert(name.clone()) {
    let span = options.rename.map_or_else(|| sig.ident.span(), |r| r.span);
    return Err(Error::new(span, "duplicate method name"));
  }
  if function.default.is_some()
    || sig.constness.is_some()
    || !matches!(sig.safety, Safety::Default)
    || sig.abi.is_some()
    || sig.variadic.is_some()
    || sig.generics.lt_token.is_some()
    || sig.generics.where_clause.is_some()
  {
    return Err(Error::new(
      sig.ident.span(),
      "expected a required method without modifiers, generics or a body",
    ));
  }
  if sig.asyncness.is_some() != (side == Side::Server) {
    return Err(Error::new(
      sig.ident.span(),
      "service methods must be async and client declarations must be synchronous",
    ));
  }
  let mut args = sig.inputs.iter_mut();
  if side == Side::Server {
    let receiver = matches!(args.next(), Some(FnArg::Receiver(r)) if r.attrs.is_empty() && r.mutability.is_none()
      && matches!(r.kind, ReceiverKind::Reference(_, None, None)));
    if !receiver {
      return Err(Error::new(sig.ident.span(), "expected `&self` as the first argument"));
    }
  }
  let mut injected = Vec::new();
  let mut names = HashSet::new();
  let mut params = Vec::new();
  for arg in args {
    let FnArg::Typed(arg) = arg else {
      return Err(Error::new(arg.span(), "unexpected receiver"));
    };
    let Pat::Ident(pat) = &*arg.pat else {
      return Err(Error::new(arg.pat.span(), "expected a named parameter"));
    };
    if pat.by_ref.is_some() || pat.mutability.is_some() || pat.subpat.is_some() {
      return Err(Error::new(pat.span(), "expected a plain parameter name"));
    }
    if !names.insert(pat.ident.unraw().to_string()) {
      return Err(Error::new(pat.ident.span(), "duplicate parameter name"));
    }
    if let Some(kind) = injection(&mut arg.attrs)? {
      if !params.is_empty() {
        return Err(Error::new(pat.span(), "injections must precede wire parameters"));
      }
      if kind == Injection::Context && (side == Side::Client || !injected.is_empty()) {
        return Err(Error::new(pat.span(), "context is allowed only immediately after `&self`"));
      }
      if injected.iter().any(|(other, _)| *other == kind) {
        return Err(Error::new(pat.span(), "duplicate stream injection"));
      }
      if options.notify && kind != Injection::Context {
        return Err(Error::new(pat.span(), "notifications cannot stream"));
      }
      reject_self(&arg.ty)?;
      injected.push((kind, (*arg.ty).clone()));
    } else {
      owned(&arg.ty)?;
      params.push((name::of(&pat.ident, None)?, (*arg.ty).clone()));
    }
  }
  if options.notify && options.idempotent {
    return Err(Error::new(sig.ident.span(), "notifications cannot be idempotent"));
  }
  let output: Type = match &sig.output {
    ReturnType::Default => parse_quote!(()),
    ReturnType::Type(_, ty) => {
      if options.notify {
        return Err(Error::new_spanned(&sig.output, "notifications must omit the return type"));
      }
      (**ty).clone()
    }
  };
  let (success, failure) = match result(&output)? {
    Some((ok, error)) => {
      reject_self(&output)?;
      (ok, Some((output.clone(), error)))
    }
    None => (output.clone(), None),
  };
  owned(&success)?;
  if injected.iter().any(|(kind, _)| *kind == Injection::Yields)
    && !matches!(&success, Type::Tuple(tuple) if tuple.elems.is_empty())
  {
    return Err(Error::new_spanned(
      &success,
      "a method with `yields` must return unit on success",
    ));
  }
  if side == Side::Server {
    sig.asyncness = None;
    sig.output = parse_quote!(-> impl ::std::future::Future<Output = #output> + ::std::marker::Send);
  }
  Ok(Method {
    ident: sig.ident.clone(),
    path: format!("{service}/{name}"),
    docs: ((publish || options.docs) && !options.lines.is_empty()).then(|| options.lines.join("\n")),
    notify: options.notify,
    idempotent: options.idempotent,
    injected,
    params,
    success,
    failure,
  })
}

#[cfg(test)]
mod tests;
