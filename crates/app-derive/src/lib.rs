//! `#[derive(Resource)]` for the `app` crate.

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Ident, Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{DeriveInput, parse_macro_input};

/// Implements `Resource`, the only supported way to: its hidden method
/// has no default. A plain type gets a typed slot, a static cell numbered on
/// first use; a generic type gets `None`, so it takes the map path. Each
/// type parameter gets a `'static` bound, as `Resource: 'static`.
#[proc_macro_derive(Resource)]
pub fn derive_resource(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let app = match app_path() {
        Ok(path) => path,
        Err(message) => {
            return syn::Error::new(Span::call_site(), message)
                .to_compile_error()
                .into();
        }
    };
    let name = &input.ident;
    let mut generics = input.generics.clone();
    let params: Vec<_> = generics
        .type_params()
        .map(|param| param.ident.clone())
        .collect();
    let where_clause = generics.make_where_clause();
    for param in params {
        where_clause
            .predicates
            .push(syn::parse_quote!(#param: 'static));
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let body = if input.generics.params.is_empty() {
        // One static per monomorphic type. A generic fn can't hold a
        // static per instantiation, hence the map path above.
        quote! {
            fn __slot() -> ::core::option::Option<&'static #app::__private::SlotCell<Self>> {
                static S: #app::__private::SlotCell<#name> = #app::__private::SlotCell::new();
                ::core::option::Option::Some(&S)
            }
        }
    } else {
        quote! {
            fn __slot() -> ::core::option::Option<&'static #app::__private::SlotCell<Self>> {
                ::core::option::Option::None
            }
        }
    };

    quote! {
        impl #impl_generics #app::Resource for #name #ty_generics #where_clause {
            #body
        }
    }
    .into()
}

/// The path to `app` from the user crate: a direct `app` dependency
/// (under its own name if renamed), else the facade's hidden re-export.
/// `app` itself, its tests and doc tests get `::app`, which its
/// `extern crate self as app;` makes resolve.
fn app_path() -> Result<TokenStream2, String> {
    match (crate_name("app").ok(), crate_name("mecha-wayland").ok()) {
        (Some(FoundCrate::Itself), _) => Ok(quote!(::app)),
        (Some(FoundCrate::Name(name)), _) => {
            let name = Ident::new(&name, Span::call_site());
            Ok(quote!(::#name))
        }
        (None, Some(FoundCrate::Name(name))) => {
            let name = Ident::new(&name, Span::call_site());
            Ok(quote!(::#name::__app))
        }
        // The facade itself depends on `app`, so it never gets here.
        (None, Some(FoundCrate::Itself) | None) => Err(
            "#[derive(Resource)] needs a direct dependency on `app` or `mecha-wayland`".to_owned(),
        ),
    }
}
