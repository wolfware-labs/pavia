use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Generics, Ident, Path, Type, parse_quote};

use super::{CatchAll, Field, Payload, Shape, Variant};

pub(super) fn value_impl(krate: &Path, ident: &Ident, generics: &Generics, shape: &Shape) -> TokenStream {
  let mut generics = generics.clone();
  let mut model = format_ident!("__PaviaModel");
  while model == *ident || generics.type_params().any(|p| p.ident == model) {
    model = format_ident!("{model}_");
  }
  for param in generics.type_params_mut() {
    param.bounds.push(parse_quote!(#krate::ContractValue));
  }
  let (params, args, bounds) = generics.split_for_impl();
  let (read, write) = match shape {
    Shape::Struct(payload) => {
      let Form { read, pattern, write } = form(krate, &model, quote!(Self), payload);
      (read, quote! { let #pattern = self; #write })
    }
    Shape::Enum(variants, marked) => enumeration(krate, &model, variants, marked.as_ref()),
  };
  quote! {
    #[automatically_derived]
    impl #params #krate::ContractValue for #ident #args #bounds {
      fn read<#model: #krate::ValueModel>(
        value: #model::Value, cx: &mut #krate::ValueContext<#model>
      ) -> ::std::result::Result<Self, #krate::ValueError> {
        #read
      }

      fn write<#model: #krate::ValueModel>(
        &self, cx: &mut #krate::ValueContext<#model>
      ) -> ::std::result::Result<#model::Value, #krate::ValueError> {
        #write
      }
    }
  }
}

struct Form {
  read: TokenStream,
  pattern: TokenStream,
  write: TokenStream,
}

fn form(krate: &Path, model: &Ident, constructor: TokenStream, payload: &Payload) -> Form {
  match payload {
    Payload::Unit => named(krate, model, constructor, &[]),
    Payload::Named(fields) => named(krate, model, constructor, fields),
    Payload::Unnamed(types) => tuple(krate, model, constructor, types),
  }
}

fn named(krate: &Path, model: &Ident, constructor: TokenStream, fields: &[Field]) -> Form {
  let slots: Vec<_> = (0..fields.len()).map(|i| format_ident!("__field{i}")).collect();
  let names: Vec<_> = fields.iter().map(|f| &f.name).collect();
  let members: Vec<_> = fields.iter().map(|f| &f.ident).collect();
  let reads = fields.iter().zip(&slots).map(|(field, slot)| {
    let Field { name, ty, optional, .. } = field;
    let read = quote_spanned!(ty.span()=> cx.read::<#ty>(item));
    let missing = if *optional {
      quote!(::std::default::Default::default())
    } else {
      quote!(return ::std::result::Result::Err(#krate::ValueError::MissingField(#name)))
    };
    quote! {
      match #slot {
        ::std::option::Option::Some(item) => cx.field(#name, |cx| #read)?,
        ::std::option::Option::None => #missing,
      }
    }
  });
  let writes = fields.iter().zip(&slots).map(|(field, slot)| {
    let Field { name, ty, optional, .. } = field;
    let write = quote_spanned!(ty.span()=> cx.write::<#ty>(#slot));
    let push = quote! {
      entries.push((#model::join(#krate::Node::Text(::std::string::String::from(#name)))?, item));
    };
    let insert = if *optional {
      quote!(if !#model::is_null(&item) { #push })
    } else {
      push
    };
    quote! {
      let item = cx.field(#name, |cx| #write)?;
      #insert
    }
  });
  let count = fields.len();
  Form {
    read: quote! {
      cx.container(|cx| {
        #(let mut #slots = ::std::option::Option::None;)*
        #krate::ValueContext::<#model>::fields(value, |key, item| match key {
          #(#names => #slots = ::std::option::Option::Some(item),)*
          _ => {}
        })?;
        ::std::result::Result::Ok(#constructor { #(#members: #reads,)* })
      })
    },
    pattern: quote!(#constructor { #(#members: #slots,)* }),
    write: quote! {
      cx.container(|cx| {
        let mut entries = ::std::vec::Vec::with_capacity(#count);
        #(#writes)*
        #model::join(#krate::Node::Map(entries))
      })
    },
  }
}

fn tuple(krate: &Path, model: &Ident, constructor: TokenStream, types: &[Type]) -> Form {
  if let [ty] = types {
    return Form {
      read: quote_spanned!(ty.span()=> cx.read::<#ty>(value).map(#constructor)),
      pattern: quote!(#constructor(inner)),
      write: quote_spanned!(ty.span()=> cx.write::<#ty>(inner)),
    };
  }
  let count = types.len();
  let slots: Vec<_> = (0..count).map(|i| format_ident!("__item{i}")).collect();
  let reads = types.iter().enumerate().map(|(i, ty)| {
    quote_spanned! {ty.span()=>
      cx.index(#i, |cx| cx.read::<#ty>(items.next().ok_or(#krate::ValueError::Expected("tuple item"))?))?
    }
  });
  let writes = types.iter().enumerate().map(|(i, ty)| {
    let slot = &slots[i];
    quote_spanned!(ty.span()=> cx.index(#i, |cx| cx.write::<#ty>(#slot))?)
  });
  Form {
    read: quote! {
      cx.container(|cx| {
        let #krate::Node::Array(items) = #model::split(value)? else {
          return ::std::result::Result::Err(#krate::ValueError::Expected("an array"));
        };
        if items.len() != #count {
          return ::std::result::Result::Err(#krate::ValueError::Expected("tuple arity"));
        }
        let mut items = items.into_iter();
        ::std::result::Result::Ok(#constructor(#(#reads),*))
      })
    },
    pattern: quote!(#constructor(#(#slots),*)),
    write: quote!(cx.container(|cx| #model::join(#krate::Node::Array(::std::vec![#(#writes),*])))),
  }
}

fn enumeration(krate: &Path, model: &Ident, variants: &[Variant], marked: Option<&CatchAll>) -> (TokenStream, TokenStream) {
  let mut reads = Vec::new();
  let mut writes = Vec::new();
  for Variant { ident, name, payload } in variants {
    if matches!(payload, Payload::Unit) {
      reads.push(quote! {
        #name => if payload.is_none() {
          ::std::result::Result::Ok(Self::#ident)
        } else {
          ::std::result::Result::Err(#krate::ValueError::Expected("a unit variant"))
        }
      });
      writes.push(quote! {
        Self::#ident => #model::join(#krate::Node::Text(::std::string::String::from(#name)))
      });
    } else {
      let Form { read, pattern, write } = form(krate, model, quote!(Self::#ident), payload);
      reads.push(quote! {
        #name => cx.field(#name, |cx| {
          let value = payload.ok_or(#krate::ValueError::Expected("a variant payload"))?;
          #read
        })
      });
      writes.push(quote!(#pattern => cx.payload(#name, |cx| #write)));
    }
  }
  if let Some(CatchAll { ident, span }) = marked {
    let argument = quote_spanned!(*span=> name);
    reads.push(quote! {
      _ if payload.is_none() && #krate::name::is_valid_manifest_name(&name) => ::std::result::Result::Ok(Self::#ident(#argument))
    });
    writes.push(quote!(Self::#ident(_) => ::std::result::Result::Err(#krate::ValueError::CatchAllNotEncodable)));
  }
  let read = quote! {
    cx.variant(value, |cx, name, payload| match name.as_str() {
      #(#reads,)*
      _ => ::std::result::Result::Err(#krate::ValueError::UnknownVariant(#krate::manifest::shown(&name).to_string())),
    })
  };
  let write = if writes.is_empty() {
    quote!(match *self {})
  } else {
    quote!(match self { #(#writes,)* })
  };
  (read, write)
}
