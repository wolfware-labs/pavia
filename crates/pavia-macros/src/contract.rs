//! The `Contract` and `OptionValue` impls `#[derive(Contract)]` writes.
//!
//! Each field type is checked where its contract type is added, `table.add::<T>()`, spanned at the field,
//! so an unsupported type (`HashMap<u32, T>`, `Option<()>`) fails there with the marker trait's message.
//! A type parameter is bounded by `OptionValue`, so `Option<T>`, `Vec<T>` and `Box<T>` fields need no
//! further bound; a recursive generic type would loop on a where clause per field. An alias of `unit`, such
//! as `struct Nothing(())`, is an `OptionValue` too: a bound on the aliased type would loop on a recursive
//! alias (`struct Chain(Option<Box<Chain>>)`), so `TypeTable::finish` reports an `Option` of it instead.

mod attr;
mod value;

use proc_macro_crate::{Error, FoundCrate, crate_name};
use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DataEnum, DeriveInput, Fields, FieldsNamed, FieldsUnnamed, GenericParam, Ident, Path, Type, parse_quote};

use self::attr::Attrs;
use crate::name;

struct Expansion<T> {
  schema: TokenStream,
  value: T,
}

enum Shape {
  Struct(Payload),
  Enum(Vec<ValueVariant>, Option<CatchAll>),
}

struct CatchAll {
  ident: Ident,
  span: Span,
}

struct ValueVariant {
  ident: Ident,
  name: String,
  payload: Payload,
}

enum Payload {
  Unit,
  Named(Vec<ValueField>),
  Unnamed(Vec<Type>),
}

struct ValueField {
  ident: Ident,
  name: String,
  ty: Type,
  optional: bool,
}

/// The impls for `input`, or the first thing that keeps it from being a contract type.
pub(super) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
  let attrs = Attrs::parse(&input.attrs)?;
  attrs.refuse_optional("a type")?;
  attrs.refuse_catch_all("a type")?;
  let name = name::of(&input.ident, attrs.rename.as_ref())?;
  let krate = contract_path(
    attrs.krate.as_ref().map(|krate| &krate.path),
    crate_name("pavia-contract"),
    crate_name("pavia-server"),
  );
  let Expansion {
    schema: definition,
    value,
  } = match &input.data {
    Data::Struct(data) => {
      attrs.refuse_open("a struct")?;
      structure(&krate, &data.fields)?
    }
    Data::Enum(data) => enumeration(&krate, data, attrs.open)?,
    Data::Union(data) => {
      return Err(syn::Error::new(
        data.union_token.span(),
        "a union has no contract type (spec 12.1)",
      ));
    }
  };

  let mut generics = input.generics.clone();
  let mut arguments = Vec::new();
  for param in &mut generics.params {
    match param {
      GenericParam::Type(param) => {
        param.bounds.push(parse_quote!(#krate::OptionValue));
        arguments.push(param.ident.clone());
      }
      GenericParam::Lifetime(param) => {
        return Err(syn::Error::new(
          param.span(),
          "a contract type cannot borrow: lifetime parameters are not supported",
        ));
      }
      GenericParam::Const(param) => {
        return Err(syn::Error::new(
          param.span(),
          "const parameters are not supported: a monomorphized name is built from type arguments (spec 12.1)",
        ));
      }
    }
  }
  let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
  let ident = &input.ident;
  let conversion = value::value_impl(&krate, ident, &generics, &value);
  let type_name = monomorphized(&krate, &name, &arguments);
  let define = if arguments.is_empty() {
    quote!(define)
  } else {
    quote!(define_instance)
  };

  Ok(quote! {
    #[automatically_derived]
    impl #impl_generics #krate::Contract for #ident #type_generics #where_clause {
      fn name() -> ::std::string::String {
        #type_name
      }

      fn contract_type(__pavia_table: &mut #krate::TypeTable) -> #krate::schema::Type {
        __pavia_table.#define::<Self>(|__pavia_table| #definition)
      }
    }

    #[automatically_derived]
    impl #impl_generics #krate::OptionValue for #ident #type_generics #where_clause {}

    #conversion
  })
}

fn contract_path(explicit: Option<&Path>, contract: Result<FoundCrate, Error>, server: Result<FoundCrate, Error>) -> Path {
  if let Some(path) = explicit {
    return path.clone();
  }
  match (contract, server) {
    (Ok(FoundCrate::Name(name)), _) => {
      let ident = dependency_ident(&name);
      parse_quote!(::#ident)
    }
    (Err(_), Ok(FoundCrate::Name(name))) => {
      let ident = dependency_ident(&name);
      parse_quote!(::#ident::contract)
    }
    _ => parse_quote!(::pavia_contract),
  }
}

fn dependency_ident(name: &str) -> Ident {
  syn::parse_str(name).unwrap_or_else(|_| Ident::new_raw(name, Span::call_site()))
}

fn monomorphized(krate: &Path, name: &str, arguments: &[Ident]) -> TokenStream {
  if arguments.is_empty() {
    return quote!(::std::string::String::from(#name));
  }
  quote! {
    let mut __pavia_name = ::std::string::String::from(#name);
    #(
      __pavia_name.push('_');
      __pavia_name.push_str(&<#arguments as #krate::Contract>::name());
    )*
    __pavia_name
  }
}

fn structure(krate: &Path, fields: &Fields) -> syn::Result<Expansion<Shape>> {
  let Expansion { schema, value } = payload(krate, fields)?;
  let definition = match value {
    Payload::Unnamed(_) => quote!(#krate::schema::Definition::Alias(#schema)),
    _ => quote!(#krate::schema::Definition::Struct(#schema)),
  };
  Ok(Expansion {
    schema: definition,
    value: Shape::Struct(value),
  })
}

fn payload(krate: &Path, fields: &Fields) -> syn::Result<Expansion<Payload>> {
  match fields {
    Fields::Named(fields) => named(krate, fields),
    Fields::Unnamed(fields) => unnamed(krate, fields),
    Fields::Unit => Ok(Expansion {
      schema: quote!(#krate::schema::Struct::new(::std::vec::Vec::new())),
      value: Payload::Unit,
    }),
  }
}

fn enumeration(krate: &Path, data: &DataEnum, open: Option<Span>) -> syn::Result<Expansion<Shape>> {
  let mut catch_all = None;
  let mut names = Vec::new();
  let mut variants = Vec::new();
  let mut values = Vec::new();
  for variant in &data.variants {
    let attrs = Attrs::parse(&variant.attrs)?;
    attrs.refuse_optional("a variant")?;
    attrs.refuse_open("a variant")?;
    attrs.refuse_crate("a variant")?;
    if let Some(span) = attrs.catch_all {
      if open.is_none() {
        return Err(syn::Error::new(span, "`catch_all` requires an open enum (spec 12.1)"));
      }
      if catch_all.is_some() {
        return Err(syn::Error::new(span, "an open enum has only one `catch_all` variant"));
      }
      if let Some(rename) = attrs.rename {
        return Err(syn::Error::new(
          rename.span,
          "a `catch_all` variant has no wire name to rename",
        ));
      }
      catch_all = Some(check_catch_all(variant)?);
      continue;
    }
    let name = name::of(&variant.ident, attrs.rename.as_ref())?;
    if open.is_some() && name == "Unknown" {
      let span = attrs.rename.map_or_else(|| variant.ident.span(), |rename| rename.span);
      return Err(syn::Error::new(
        span,
        "`Unknown` is reserved for the catch-all of an open enum (spec 12.1)",
      ));
    }
    unique(&mut names, &name, variant.ident.span(), "variants")?;
    let Expansion { schema, value } = payload(krate, &variant.fields)?;
    variants.push(match value {
      Payload::Unit => quote!(#krate::schema::Variant::unit(#name)),
      Payload::Unnamed(_) => quote!(#krate::schema::Variant::new(#name, #schema)),
      Payload::Named(_) => quote!(#krate::schema::Variant::new(#name, #krate::schema::Type::Struct(#schema))),
    });
    values.push(ValueVariant {
      ident: variant.ident.clone(),
      name,
      payload: value,
    });
  }
  if let Some(span) = open
    && catch_all.is_none()
  {
    return Err(syn::Error::new(
      span,
      "an open enum needs a `#[pavia(catch_all)]` variant with one String field",
    ));
  }
  let open = open.map(|_| quote!(.open()));
  let (marked, check) = catch_all.unzip();
  Ok(Expansion {
    schema: quote! {{
      #check
      #krate::schema::Definition::Enum(#krate::schema::Enum::new(::std::vec![#(#variants),*])#open)
    }},
    value: Shape::Enum(values, marked),
  })
}

fn check_catch_all(variant: &syn::Variant) -> syn::Result<(CatchAll, TokenStream)> {
  let field = match &variant.fields {
    Fields::Unnamed(fields) if fields.unnamed.len() == 1 => &fields.unnamed[0],
    _ => {
      return Err(syn::Error::new(
        variant.ident.span(),
        "a `catch_all` must be a tuple variant with one String field",
      ));
    }
  };
  check_tuple_field(field)?;
  let ty = &field.ty;
  let check = quote_spanned! {ty.span()=> let _ = |__pavia_value: #ty| -> ::std::string::String { __pavia_value }; };
  let marked = CatchAll {
    ident: variant.ident.clone(),
    span: ty.span(),
  };
  Ok((marked, check))
}

fn named(krate: &Path, fields: &FieldsNamed) -> syn::Result<Expansion<Payload>> {
  let mut values = Vec::new();
  let mut names = Vec::new();
  let mut items = Vec::new();
  for (field, ident) in fields
    .named
    .iter()
    .filter_map(|field| field.ident.as_ref().map(|ident| (field, ident)))
  {
    let attrs = Attrs::parse(&field.attrs)?;
    attrs.refuse_open("a field")?;
    attrs.refuse_crate("a field")?;
    attrs.refuse_catch_all("a field")?;
    let name = name::of(ident, attrs.rename.as_ref())?;
    unique(&mut names, &name, ident.span(), "fields")?;
    let ty = &field.ty;
    let added = add(ty);
    let optional = attrs.optional.is_some();
    items.push(if optional {
      let bound = respanned(krate, ty.span());
      quote_spanned! {ty.span()=>
        #krate::schema::Field::new(#name, {
          fn optional<T: #bound::OptionField + ?::std::marker::Sized>() {}
          optional::<#ty>();
          #added
        })
        .optional()
      }
    } else {
      quote!(#krate::schema::Field::new(#name, #added))
    });
    values.push(ValueField {
      ident: ident.clone(),
      name,
      ty: ty.clone(),
      optional,
    });
  }
  Ok(Expansion {
    schema: quote!(#krate::schema::Struct::new(::std::vec![#(#items),*])),
    value: Payload::Named(values),
  })
}

fn check_tuple_field(field: &syn::Field) -> syn::Result<()> {
  let attrs = Attrs::parse(&field.attrs)?;
  attrs.refuse_optional("a tuple field")?;
  attrs.refuse_open("a field")?;
  attrs.refuse_crate("a field")?;
  attrs.refuse_catch_all("a field")?;
  if let Some(rename) = &attrs.rename {
    return Err(syn::Error::new(
      rename.span,
      "`rename` applies to a named field: a tuple field has no name",
    ));
  }
  Ok(())
}

fn unnamed(krate: &Path, fields: &FieldsUnnamed) -> syn::Result<Expansion<Payload>> {
  if fields.unnamed.is_empty() {
    return Err(syn::Error::new(
      fields.paren_token.span.join(),
      "empty parentheses have no contract type: drop them for a unit struct or variant (spec 12.1)",
    ));
  }
  let mut items = Vec::new();
  for field in &fields.unnamed {
    check_tuple_field(field)?;
    items.push(add(&field.ty));
  }
  let schema = match items.as_slice() {
    [single] => single.clone(),
    _ => quote!(#krate::schema::Type::Tuple(::std::vec![#(#items),*])),
  };
  Ok(Expansion {
    schema,
    value: Payload::Unnamed(fields.unnamed.iter().map(|field| field.ty.clone()).collect()),
  })
}

/// `krate` with every token moved to `span`: an unmet bound written through it is then reported at `span`.
fn respanned(krate: &Path, span: Span) -> TokenStream {
  krate
    .to_token_stream()
    .into_iter()
    .map(|mut token| {
      token.set_span(span);
      token
    })
    .collect()
}

fn add(ty: &Type) -> TokenStream {
  quote_spanned!(ty.span()=> __pavia_table.add::<#ty>())
}

fn unique(names: &mut Vec<String>, name: &str, span: Span, what: &str) -> syn::Result<()> {
  if names.iter().any(|seen| seen == name) {
    return Err(syn::Error::new(span, format!("two {what} are named `{name}`")));
  }
  names.push(name.to_owned());
  Ok(())
}

#[cfg(test)]
mod tests;
