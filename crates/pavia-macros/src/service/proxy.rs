use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Ident, ItemTrait, Path};

use super::{Injection, Method};

pub(super) fn expand_proxy(hub: &Path, item: &ItemTrait, methods: &[Method], companion: &Ident, target: &Ident) -> TokenStream {
  let vis = &item.vis;
  let proxy = format_ident!("{}Proxy", item.ident.unraw());
  let mut calls = Vec::new();
  let mut notifications = Vec::new();
  for method in methods {
    if method.injection(Injection::Accepts).is_some() || method.injection(Injection::Yields).is_some() {
      continue;
    }
    let name = &method.ident;
    let path = &method.path;
    let count = method.params.len();
    let args: Vec<_> = (0..count).map(|i| format_ident!("__pavia_arg{i}")).collect();
    let types = method.params.iter().map(|(_, ty)| ty);
    let values = types
      .clone()
      .zip(&args)
      .map(|(ty, arg)| quote_spanned!(ty.span()=> #hub::to_value::<#ty>(&#arg)?));
    let convert = quote! {
      move || ::std::result::Result::Ok(::std::vec![#(#values),*])
    };
    if method.notify {
      notifications.push(quote! {
        #[doc = "Queue a notification for the proxy target."]
        #vis async fn #name(&self, #(#args: #types),*) -> ::std::result::Result<
          <#target as #hub::NotifyTarget>::Sent, #hub::NotifyError
        > {
          #hub::notify::<#companion, _>(&self.0, #path, #count, #convert).await
        }
      });
    } else {
      let success = &method.success;
      let (detail, decode) = match &method.failure {
        Some((_, ty)) => (
          quote!(#ty),
          quote_spanned!(ty.span()=> ::std::option::Option::Some(#hub::from_value::<#ty>)),
        ),
        None => (quote!(#hub::NoDetail), quote!(::std::option::Option::None)),
      };
      calls.push(quote! {
        #[doc = "Call this method on the proxy's single session."]
        #vis async fn #name(&self, #(#args: #types,)* options: #hub::CallOptions)
          -> ::std::result::Result<#success, #hub::CallError<#detail>>
        {
          #hub::call::<#companion, _, #success, _>(&self.0, #path, #count, #convert, options, #decode).await
        }
      });
    }
  }
  quote! {
    #[doc = "Typed callbacks for a client declaration."]
    #vis struct #proxy<#target>(#target);

    impl #companion {
      #[doc = "Bind this client declaration to a notification or call target."]
      #vis fn to<#target: #hub::NotifyTarget>(target: #target) -> #proxy<#target> {
        #proxy(target)
      }
    }

    impl<#target: #hub::NotifyTarget> #proxy<#target> {
      #(#notifications)*
    }

    impl<#target: #hub::CallTarget> #proxy<#target> {
      #(#calls)*
    }
  }
}
