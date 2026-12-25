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
      let Form { read, pattern, write } = form(krate, Source::Value, quote!(Self), payload);
      (read, quote! { let #pattern = self; #write })
    }
    Shape::Enum(variants, marked) => enumeration(krate, variants, marked.as_ref()),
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

fn record_shape(krate: &Path, fields: &[ValueField]) -> TokenStream {
  let count = fields.len();
  let entries = fields.iter().map(|field| {
    let name = &field.name;
    if field.optional {
      quote!(#krate::FieldShape::optional(#name))
    } else {
      quote!(#krate::FieldShape::required(#name))
    }
  });
  quote! {
    const __PAVIA_SHAPE: #krate::Record<#count> = #krate::Record::new([#(#entries),*]);
  }
}

fn choice_shape(krate: &Path, variants: &[ValueVariant], marked: Option<&CatchAll>) -> TokenStream {
  let count = variants.len();
  let entries = variants.iter().map(|variant| {
    let name = &variant.name;
    match variant.payload {
      Payload::Unit => quote!(#krate::VariantShape::unit(#name)),
      _ => quote!(#krate::VariantShape::data(#name)),
    }
  });
  let open = marked.map(|_| quote!(.open()));
  quote! {
    const __PAVIA_SHAPE: #krate::Choice<#count> = #krate::Choice::new([#(#entries),*])#open;
  }
}

enum Source {
  Value,
  Payload,
}

impl Source {
  fn read(&self, method: TokenStream, args: TokenStream) -> TokenStream {
    match self {
      Self::Value => quote!(__pavia_cx.#method(__pavia_value, #args)),
      Self::Payload => quote!(__pavia_payload.#method(#args)),
    }
  }
}

fn form(krate: &Path, source: Source, constructor: TokenStream, payload: &Payload) -> Form {
  match payload {
    Payload::Unit => named(krate, source, constructor, &[]),
    Payload::Named(fields) => named(krate, source, constructor, fields),
    Payload::Unnamed(types) => tuple(source, constructor, types),
  }
}

fn named(krate: &Path, source: Source, constructor: TokenStream, fields: &[ValueField]) -> Form {
  let shape = record_shape(krate, fields);
  let slots: Vec<_> = (0..fields.len()).map(|i| format_ident!("__pavia_field{i}")).collect();
  let members: Vec<_> = fields.iter().map(|f| &f.ident).collect();
  let reads = fields.iter().enumerate().map(|(index, field)| {
    let ty = &field.ty;
    if field.optional {
      quote_spanned!(ty.span()=> __pavia_fields.optional::<#ty>(#index)?)
    } else {
      quote_spanned!(ty.span()=> __pavia_fields.required::<#ty>(#index)?)
    }
  });
  let writes = fields.iter().zip(&slots).enumerate().map(|(index, (field, slot))| {
    let ty = &field.ty;
    quote_spanned!(ty.span()=> __pavia_fields.put::<#ty>(#index, #slot)?;)
  });
  let read = source.read(
    quote!(read_record),
    quote! {
      &__PAVIA_SHAPE, |__pavia_fields| {
        ::std::result::Result::Ok(#constructor { #(#members: #reads,)* })
      }
    },
  );
  Form {
    read: quote! {{ #shape #read }},
    pattern: quote!(#constructor { #(#members: #slots,)* }),
    write: quote! {{
      #shape
      __pavia_cx.write_record(&__PAVIA_SHAPE, |__pavia_fields| {
        #(#writes)*
        ::std::result::Result::Ok(())
      })
    }},
  }
}

fn tuple(source: Source, constructor: TokenStream, types: &[Type]) -> Form {
  if let [ty] = types {
    let read = source.read(quote_spanned!(ty.span()=> read::<#ty>), quote!());
    return Form {
      read: quote!(#read.map(#constructor)),
      pattern: quote!(#constructor(__pavia_field0)),
      write: quote_spanned!(ty.span()=> __pavia_cx.write::<#ty>(__pavia_field0)),
    };
  }
  let count = types.len();
  let slots: Vec<_> = (0..count).map(|i| format_ident!("__pavia_field{i}")).collect();
  let reads = types
    .iter()
    .map(|ty| quote_spanned!(ty.span()=> __pavia_items.read_next::<#ty>()?));
  let writes = types
    .iter()
    .zip(&slots)
    .map(|(ty, slot)| quote_spanned!(ty.span()=> __pavia_items.put::<#ty>(#slot)?;));
  Form {
    read: source.read(
      quote!(read_tuple::<#count, _>),
      quote! {
        |__pavia_items| ::std::result::Result::Ok(#constructor(#(#reads),*))
      },
    ),
    pattern: quote!(#constructor(#(#slots),*)),
    write: quote! {
      __pavia_cx.write_tuple::<#count>(|__pavia_items| {
        #(#writes)*
        ::std::result::Result::Ok(())
      })
    },
  }
}

fn enumeration(krate: &Path, variants: &[ValueVariant], marked: Option<&CatchAll>) -> (TokenStream, TokenStream) {
  let shape = choice_shape(krate, variants, marked);
  let mut reads = Vec::new();
  let mut writes = Vec::new();
  for (index, ValueVariant { ident, payload, .. }) in variants.iter().enumerate() {
    if matches!(payload, Payload::Unit) {
      reads.push(quote!(#krate::Chosen::Unit(#index) => ::std::result::Result::Ok(Self::#ident)));
      writes.push(quote!(Self::#ident => __pavia_cx.write_unit(&__PAVIA_SHAPE, #index)));
    } else {
      let Form { read, pattern, write } = form(krate, Source::Payload, quote!(Self::#ident), payload);
      reads.push(quote!(#krate::Chosen::Data(#index, __pavia_payload) => #read));
      writes.push(quote!(#pattern => __pavia_cx.write_payload(&__PAVIA_SHAPE, #index, |__pavia_cx| #write)));
    }
  }
  if let Some(CatchAll { ident, span }) = marked {
    let argument = quote_spanned!(*span=> __pavia_name);
    reads.push(quote! {
      #krate::Chosen::CatchAll(__pavia_name) => ::std::result::Result::Ok(Self::#ident(#argument))
    });
    writes.push(quote!(Self::#ident(_) => __pavia_cx.write_catch_all()));
  }
  let read = quote! {
    #shape
    __pavia_cx.read_variant(__pavia_value, &__PAVIA_SHAPE, |__pavia_chosen| match __pavia_chosen {
      #(#reads,)*
      _ => ::core::unreachable!("the shape admits only declared variants"),
    })
  };
  let write = if writes.is_empty() {
    quote!(match *self {})
  } else {
    quote! { #shape match self { #(#writes,)* } }
  };
  (read, write)
}
