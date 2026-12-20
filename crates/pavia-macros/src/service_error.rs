use std::collections::BTreeMap;

use proc_macro_crate::crate_name;
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Fields, Ident, LitStr, Path, Token, Variant};

use crate::contract::Attrs;
use crate::krate::server_root;

pub(super) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
  let name = &input.ident;
  let Data::Enum(data) = &input.data else {
    return Err(Error::new(name.span(), "ServiceError can only be derived for an enum"));
  };
  if !input.generics.params.is_empty() {
    return Err(Error::new_spanned(&input.generics, "ServiceError requires a nongeneric enum"));
  }
  let mut explicit = None;
  for attr in mappings(&input.attrs) {
    attr.parse_nested_meta(|meta| {
      if !meta.path.is_ident("server") {
        return Err(unknown(&meta));
      }
      let path = unique(&meta, &explicit)?.parse::<LitStr>()?;
      explicit = Some(path.parse()?);
      Ok(())
    })?;
  }
  let server = server_root(explicit.as_ref(), crate_name("pavia-server"));
  let arms = data
    .variants
    .iter()
    .map(|variant| arm(&server, variant))
    .collect::<syn::Result<Vec<_>>>()?;
  Ok(quote! {
    impl #server::service::ServiceError for #name {
      fn into_status(self) -> #server::methods::StatusError<Self> {
        match &self {
          #(#arms),*
        }
      }
    }
  })
}

fn mappings(attrs: &[Attribute]) -> impl Iterator<Item = &Attribute> {
  attrs.iter().filter(|attr| attr.path().is_ident("service_error"))
}

fn unknown(meta: &ParseNestedMeta<'_>) -> Error {
  Error::new(meta.path.span(), "unknown service_error attribute")
}

fn unique<'a, T>(meta: &ParseNestedMeta<'a>, value: &Option<T>) -> syn::Result<ParseStream<'a>> {
  if value.is_some() {
    return Err(Error::new(meta.path.span(), "duplicate service_error attribute"));
  }
  meta.value()
}

fn mapping(variant: &Variant) -> syn::Result<(Ident, LitStr)> {
  let mut status = None;
  let mut msg = None;
  for attr in mappings(&variant.attrs) {
    attr.parse_nested_meta(|meta| {
      if meta.path.is_ident("status") {
        let input = unique(&meta, &status)?;
        let invalid = Error::new(input.span(), "expected a bare status identifier");
        let Ok(code) = input.parse::<Ident>() else {
          return Err(invalid);
        };
        if !input.is_empty() && !input.peek(Token![,]) {
          return Err(invalid);
        }
        if code.unraw() == "Ok" {
          return Err(Error::new(code.span(), "Ok is not an error status"));
        }
        status = Some(code);
      } else if meta.path.is_ident("msg") {
        msg = Some(unique(&meta, &msg)?.parse::<LitStr>()?);
      } else {
        return Err(unknown(&meta));
      }
      Ok(())
    })?;
  }
  let span = variant.ident.span();
  Ok((
    status.ok_or_else(|| Error::new(span, "missing status for this error variant"))?,
    msg.ok_or_else(|| Error::new(span, "missing public message for this error variant"))?,
  ))
}

fn checked_status(server: &Path, code: &Ident) -> TokenStream {
  let status = quote_spanned!(code.span()=> #server::proto::registry::StatusCode::#code);
  quote! {
    const {
      match #server::proto::error::ErrorStatus::try_new(#status) {
        ::core::result::Result::Ok(value) => value,
        ::core::result::Result::Err(_) => ::core::panic!("Ok is not an error status"),
      }
    }
  }
}

fn arm(server: &Path, variant: &Variant) -> syn::Result<TokenStream> {
  let name = &variant.ident;
  for field in &variant.fields {
    if let Some(attr) = mappings(&field.attrs).next() {
      return Err(Error::new_spanned(attr, "unknown service_error attribute"));
    }
  }
  if Attrs::parse(&variant.attrs)?.catch_all.is_some() {
    if let Some(attr) = mappings(&variant.attrs).next() {
      return Err(Error::new_spanned(attr, "a catch-all cannot declare an error mapping"));
    }
    let code = checked_status(server, &Ident::new("Internal", name.span()));
    return Ok(quote! {
      Self::#name(..) => #server::methods::StatusError::new(#code, "internal error").without_detail()
    });
  }
  let (status, msg) = mapping(variant)?;
  let code = checked_status(server, &status);
  let used = placeholders(&msg, &variant.fields)?;
  let mut bindings = Vec::new();
  let mut args = Vec::new();
  for (index, field) in used.values().enumerate() {
    let binding = format_ident!("__pavia_field_{index}", span = Span::mixed_site().located_at(field.span()));
    bindings.push(quote!(#field: #binding));
    args.push(quote_spanned!(field.span()=> #field = #binding));
  }
  let pattern = match &variant.fields {
    Fields::Named(_) => quote!({ #(#bindings,)* .. }),
    Fields::Unnamed(_) => quote!((..)),
    Fields::Unit => quote!(),
  };
  Ok(quote! {
    Self::#name #pattern => #server::methods::StatusError::new(#code, ::std::format!(#msg #(, #args)*)).with_detail(self)
  })
}

fn placeholders<'a>(msg: &LitStr, fields: &'a Fields) -> syn::Result<BTreeMap<String, &'a Ident>> {
  let mut used = BTreeMap::new();
  let text = msg.value();
  let mut rest = text.as_str();
  let error = |message| Error::new(msg.span(), message);
  while let Some(index) = rest.find(['{', '}']) {
    rest = &rest[index..];
    if rest.starts_with("{{") || rest.starts_with("}}") {
      rest = &rest[2..];
      continue;
    }
    let Some((name, tail)) = rest.strip_prefix('{').and_then(|s| s.split_once('}')) else {
      return Err(error("unmatched brace in public message"));
    };
    rest = tail;
    if name.bytes().all(|byte| byte.is_ascii_digit()) {
      return Err(error("expected a named field in public message"));
    }
    if name.contains(':') {
      return Err(error("format specifiers are not supported in public messages"));
    }
    if !matches!(fields, Fields::Named(_)) {
      return Err(error("public message placeholders require named fields"));
    }
    let Some(field) = fields.iter().filter_map(|f| f.ident.as_ref()).find(|id| id.unraw() == name) else {
      if !crate::name::is_valid(name) {
        return Err(error("expected a field name in public message"));
      }
      return Err(error("unknown field in public message"));
    };
    used.insert(name.to_owned(), field);
  }
  Ok(used)
}
