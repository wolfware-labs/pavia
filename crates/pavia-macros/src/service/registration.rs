use std::collections::HashSet;

use proc_macro2::{TokenStream, TokenTree};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{DeriveInput, Ident, ItemTrait, parse_quote};

use super::{Injection, Method, Side};
use crate::contract;
use crate::krate::ServerPaths;

pub(super) fn expand(paths: &ServerPaths, mut item: ItemTrait, methods: &[Method], side: Side) -> syn::Result<TokenStream> {
  let hub = &paths.hub;
  let vis = &item.vis;
  let name = &item.ident;
  let mut names = HashSet::new();
  let mut pending = vec![quote!(#item #hub)];
  while let Some(tokens) = pending.pop() {
    for token in tokens {
      match token {
        TokenTree::Ident(ident) => {
          names.insert(ident.unraw());
        }
        TokenTree::Group(group) => pending.push(group.stream()),
        _ => {}
      }
    }
  }
  let fresh = |mut ident: Ident| {
    while names.contains(&ident) {
      ident = format_ident!("{ident}_");
    }
    ident
  };
  let implementation = fresh(format_ident!("__PaviaService"));
  let arguments = fresh(format_ident!("__PaviaArgs"));
  let service = quote!(<#implementation as #name>);
  let entries = methods
    .iter()
    .map(|method| registration(paths, &service, &arguments, method, side))
    .collect::<syn::Result<Vec<_>>>()?;
  if side == Side::Client {
    let companion = format_ident!("{}Client", name.unraw());
    let target = fresh(format_ident!("__PaviaTarget"));
    let proxy = super::proxy::expand_proxy(hub, &item, methods, &companion, &target);
    return Ok(quote! {
      /// Client methods declared for this endpoint.
      #vis struct #companion;

      #proxy

      impl #hub::Service for #companion {
        fn into_batch(self) -> #hub::Batch {
          #hub::register_typed_client::<Self>(::std::vec![#(#entries),*])
        }
      }
    });
  }
  let companion = format_ident!("{}Service", name.unraw());
  item.supertraits = parse_quote!(::std::marker::Send + ::std::marker::Sync + 'static);
  Ok(quote! {
    #item

    /// A service implementation ready to register on an endpoint.
    #vis struct #companion<#implementation>(::std::sync::Arc<#implementation>);

    impl<#implementation: #name> #companion<#implementation> {
      /// Share one implementation across all calls to this service.
      #[must_use]
      #vis fn new(value: #implementation) -> Self {
        Self(::std::sync::Arc::new(value))
      }
    }

    impl<#implementation: #name> ::std::convert::From<::std::sync::Arc<#implementation>> for #companion<#implementation> {
      fn from(value: ::std::sync::Arc<#implementation>) -> Self {
        Self(value)
      }
    }

    impl<#implementation: #name> #hub::Service for #companion<#implementation> {
      fn into_batch(self) -> #hub::Batch {
        #hub::Batch::Server(::std::vec![#(#entries),*])
      }
    }
  })
}

fn registration(
  paths: &ServerPaths,
  service: &TokenStream,
  arguments: &Ident,
  method: &Method,
  side: Side,
) -> syn::Result<TokenStream> {
  let hub = &paths.hub;
  let path = &method.path;
  let params = method
    .params
    .iter()
    .map(|(name, ty)| quote_spanned!(ty.span()=> .param::<#ty>(#name)));
  let success = &method.success;
  let input = method.injection(Injection::Accepts);
  let output = method.injection(Injection::Yields);
  let (shape, constructor) = match (input, output) {
    (None, None) => (quote!(), quote!(with_context)),
    (Some(_), None) => (quote!(.with_shape(#hub::Shape::ClientStream)), quote!(client_stream)),
    (None, Some(_)) => (quote!(.with_shape(#hub::Shape::ServerStream)), quote!(server_stream)),
    (Some(_), Some(_)) => (quote!(.with_shape(#hub::Shape::Bidirectional)), quote!(bidi)),
  };
  let handler = match side {
    Side::Server => handler(paths, service, arguments, method, constructor)?,
    Side::Client => quote!(()),
  };
  let accepts = input.map(|ty| quote_spanned!(ty.span()=> .accepts::<<#ty as #hub::Input>::Item>()));
  let yields = output.map(|ty| quote_spanned!(ty.span()=> .yields::<<#ty as #hub::Output>::Item>()));
  let returns = (!method.notify && output.is_none()).then(|| quote_spanned!(success.span()=> .returns::<#success>()));
  let idempotent = method.idempotent.then(|| quote!(.idempotent()));
  let docs = method.docs.as_ref().map(|docs| quote!(.docs(#docs)));
  let constructor = if method.notify { quote!(notify) } else { quote!(call) };
  let mut entry = quote! {
    #hub::MethodEntry::#constructor(#handler) #shape #(#params)* #accepts #yields #returns #idempotent #docs
  };
  let mut checks = TokenStream::new();
  if side == Side::Client && (input.is_some() || output.is_some()) {
    let contract = &paths.contract;
    checks.extend(quote!(fn __pavia_value<T: #contract::ContractValue>() {}));
    let detail = method.failure.iter().map(|(_, error)| error);
    for ty in method.params.iter().map(|(_, ty)| ty).chain([success]).chain(detail) {
      checks.extend(quote_spanned!(ty.span()=> let _ = __pavia_value::<#ty>;));
    }
  }
  if let Some((result, error)) = &method.failure {
    entry = match side {
      Side::Server => quote_spanned!(error.span()=> <#error as #hub::Failure>::declare(#entry)),
      Side::Client => {
        checks.extend(quote_spanned!(result.span()=>
          let _ = <#result as #hub::Settle<#success, #error>>::into_result;
        ));
        quote_spanned!(error.span()=> #entry.error::<#error>())
      }
    };
  }
  Ok(quote! {{ #checks (#path, #entry) }})
}

fn handler(
  paths: &ServerPaths,
  service: &TokenStream,
  arguments: &Ident,
  method: &Method,
  constructor: TokenStream,
) -> syn::Result<TokenStream> {
  let hub = &paths.hub;
  let name = &method.ident;
  let count = method.params.len();
  let args: Vec<_> = (0..count).map(|i| format_ident!("__pavia_arg{i}")).collect();
  let read = match method.params.as_slice() {
    [] => quote!(),
    [(_, ty)] => quote! {
      let (#(#args,)*) = #hub::read_arguments::<(#ty,)>(&__pavia_context, __pavia_args)?;
    },
    params => {
      let types = params.iter().map(|(_, ty)| ty);
      let input: DeriveInput = parse_quote!(struct #arguments(#(#types),*););
      let conversion = contract::expand_at(&input, paths.contract.clone())?;
      quote! {
        #input
        #conversion
        let #arguments(#(#args),*) = #hub::read_arguments(&__pavia_context, __pavia_args)?;
      }
    }
  };
  let input = method.injection(Injection::Accepts);
  let output = method.injection(Injection::Yields);
  let source = input.map(|_| quote!(__pavia_source,));
  let sink = output.map(|_| quote!(__pavia_sink,));
  let injected = method.injected.iter().map(|(kind, ty)| match kind {
    Injection::Context => quote_spanned!(ty.span()=> <#ty as #hub::Context>::from_context(__pavia_context)),
    Injection::Accepts => quote_spanned!(ty.span()=> <#ty as #hub::Input>::from_stream(__pavia_source)),
    Injection::Yields => quote_spanned!(ty.span()=> <#ty as #hub::Output>::from_stream(__pavia_sink)),
  });
  let settle = method.failure.as_ref().map(|(result, error)| {
    let success = &method.success;
    let checked = quote_spanned!(result.span()=> <#result as #hub::Settle<#success, #error>>::into_result(__pavia_result));
    let mapped = quote_spanned!(error.span()=> __pavia_result.map_err(<#error as #hub::Failure>::into_handler_error)?);
    quote! {
      let __pavia_result = #checked;
      let __pavia_result = #mapped;
    }
  });
  let finish = if output.is_some() {
    quote!(::std::result::Result::Ok(__pavia_result))
  } else {
    quote!(#hub::to_value(&__pavia_result).map_err(#hub::HandlerError::unexpected))
  };
  Ok(quote! {{
    let __pavia_shared = ::std::sync::Arc::clone(&self.0);
    #hub::Handler::#constructor(#count, move |__pavia_context, #sink #source __pavia_args| {
      let __pavia_this = ::std::sync::Arc::clone(&__pavia_shared);
      async move {
        #read
        let __pavia_result = #service::#name(
          &*__pavia_this, #(#injected,)* #(#args),*
        ).await;
        #settle
        #finish
      }
    })
  }})
}
