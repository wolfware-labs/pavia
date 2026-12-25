use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Generics, Ident, Path, Type, parse_quote};

use super::{CatchAll, Payload, Shape, ValueField, ValueVariant};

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
        __pavia_value: #model::Value, __pavia_cx: &mut #krate::ValueContext<#model>
      ) -> ::std::result::Result<Self, #krate::ValueError> {
        #read
      }

      fn write<#model: #krate::ValueModel>(
        &self, __pavia_cx: &mut #krate::ValueContext<#model>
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

fn named(krate: &Path, model: &Ident, constructor: TokenStream, fields: &[ValueField]) -> Form {
  let slots: Vec<_> = (0..fields.len()).map(|i| format_ident!("__pavia_field{i}")).collect();
  let names: Vec<_> = fields.iter().map(|f| &f.name).collect();
  let members: Vec<_> = fields.iter().map(|f| &f.ident).collect();
  let reads = fields.iter().zip(&slots).map(|(field, slot)| {
    let ValueField { name, ty, optional, .. } = field;
    let read = quote_spanned!(ty.span()=> __pavia_cx.read::<#ty>(__pavia_item));
    let missing = if *optional {
      quote!(::std::default::Default::default())
    } else {
      quote!(return ::std::result::Result::Err(#krate::ValueError::MissingField(::std::string::String::from(#name))))
    };
    quote! {
      match #slot {
        ::std::option::Option::Some(__pavia_item) => __pavia_cx.field(#name, |__pavia_cx| #read)?,
        ::std::option::Option::None => #missing,
      }
    }
  });
  let writes = fields.iter().zip(&slots).map(|(field, slot)| {
    let ValueField { name, ty, optional, .. } = field;
    let write = quote_spanned!(ty.span()=> __pavia_cx.write::<#ty>(#slot));
    let push = quote! {
      __pavia_entries.push((#model::join(#krate::Node::Text(::std::string::String::from(#name)))?, __pavia_item));
    };
    let insert = if *optional {
      quote!(if !#model::is_null(&__pavia_item) { #push })
    } else {
      push
    };
    quote! {
      let __pavia_item = __pavia_cx.field(#name, |__pavia_cx| #write)?;
      #insert
    }
  });
  let count = fields.len();
  Form {
    read: quote! {
      __pavia_cx.container(|__pavia_cx| {
        #(let mut #slots = ::std::option::Option::None;)*
        #krate::ValueContext::<#model>::fields(__pavia_value, |__pavia_key, __pavia_item| match __pavia_key {
          #(#names => #slots = ::std::option::Option::Some(__pavia_item),)*
          _ => {}
        })?;
        ::std::result::Result::Ok(#constructor { #(#members: #reads,)* })
      })
    },
    pattern: quote!(#constructor { #(#members: #slots,)* }),
    write: quote! {
      __pavia_cx.container(|__pavia_cx| {
        let mut __pavia_entries = ::std::vec::Vec::with_capacity(#count);
        #(#writes)*
        #model::join(#krate::Node::Map(__pavia_entries))
      })
    },
  }
}

fn tuple(krate: &Path, model: &Ident, constructor: TokenStream, types: &[Type]) -> Form {
  if let [ty] = types {
    return Form {
      read: quote_spanned!(ty.span()=> __pavia_cx.read::<#ty>(__pavia_value).map(#constructor)),
      pattern: quote!(#constructor(__pavia_inner)),
      write: quote_spanned!(ty.span()=> __pavia_cx.write::<#ty>(__pavia_inner)),
    };
  }
  let count = types.len();
  let slots: Vec<_> = (0..count).map(|i| format_ident!("__pavia_item{i}")).collect();
  let reads = types.iter().enumerate().map(|(i, ty)| {
    let slot = &slots[i];
    quote_spanned!(ty.span()=> __pavia_cx.index(#i, |__pavia_cx| __pavia_cx.read::<#ty>(#slot))?)
  });
  let writes = types.iter().enumerate().map(|(i, ty)| {
    let slot = &slots[i];
    quote_spanned!(ty.span()=> __pavia_cx.index(#i, |__pavia_cx| __pavia_cx.write::<#ty>(#slot))?)
  });
  Form {
    read: quote! {
      __pavia_cx.tuple::<#count, _>(__pavia_value, |__pavia_cx, [#(#slots),*]| {
        ::std::result::Result::Ok(#constructor(#(#reads),*))
      })
    },
    pattern: quote!(#constructor(#(#slots),*)),
    write: quote!(__pavia_cx.container(|__pavia_cx| #model::join(#krate::Node::Array(::std::vec![#(#writes),*])))),
  }
}

fn enumeration(
  krate: &Path,
  model: &Ident,
  variants: &[ValueVariant],
  marked: Option<&CatchAll>,
) -> (TokenStream, TokenStream) {
  let mut reads = Vec::new();
  let mut writes = Vec::new();
  let unknown = quote!(#krate::ValueError::UnknownVariant(#krate::manifest::shown(&__pavia_name).to_string()));
  for ValueVariant { ident, name, payload } in variants {
    if matches!(payload, Payload::Unit) {
      reads.push(quote! {
        #name => if __pavia_payload.is_none() {
          ::std::result::Result::Ok(Self::#ident)
        } else {
          ::std::result::Result::Err(#unknown)
        }
      });
      writes.push(quote! {
        Self::#ident => #model::join(#krate::Node::Text(::std::string::String::from(#name)))
      });
    } else {
      let Form { read, pattern, write } = form(krate, model, quote!(Self::#ident), payload);
      reads.push(quote! {
        #name => match __pavia_payload {
          ::std::option::Option::Some(__pavia_value) => __pavia_cx.field(#name, |__pavia_cx| #read),
          ::std::option::Option::None => ::std::result::Result::Err(#unknown),
        }
      });
      writes.push(quote!(#pattern => __pavia_cx.payload(#name, |__pavia_cx| #write)));
    }
  }
  if let Some(CatchAll { ident, span }) = marked {
    let argument = quote_spanned!(*span=> __pavia_name);
    reads.push(quote! {
      _ if __pavia_payload.is_none() && #krate::name::is_valid_manifest_name(&__pavia_name) => {
        ::std::result::Result::Ok(Self::#ident(#argument))
      }
    });
    writes.push(quote!(Self::#ident(_) => ::std::result::Result::Err(#krate::ValueError::CatchAllNotEncodable)));
  }
  let read = quote! {
    __pavia_cx.variant(__pavia_value, |__pavia_cx, __pavia_name, __pavia_payload| match __pavia_name.as_str() {
      #(#reads,)*
      _ => ::std::result::Result::Err(#unknown),
    })
  };
  let write = if writes.is_empty() {
    quote!(match *self {})
  } else {
    quote!(match self { #(#writes,)* })
  };
  (read, write)
}
