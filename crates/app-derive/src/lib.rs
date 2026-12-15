//! `#[derive(Resource)]` and `#[derive(Signal)]` for the `app` crate.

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
    derive_slot(input, "Resource")
}

/// Implements `Signal`, the only supported way to, the same way as
/// `#[derive(Resource)]`: a typed slot for a plain type, `None` for a
/// generic one, and a `'static` bound per type parameter. Its cell is a
/// `SignalCell`, numbered from the signal counter, where a resource's is
/// a `SlotCell`. A type that derives both gets two cells, one per trait.
#[proc_macro_derive(Signal)]
pub fn derive_signal(input: TokenStream) -> TokenStream {
    derive_slot(input, "Signal")
}

/// `impl app::<trait_name> for` the input type, whose one method,
/// `__slot`, hands out the type's slot cell.
fn derive_slot(input: TokenStream, trait_name: &str) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let app = match app_path(trait_name) {
        Ok(path) => path,
        Err(message) => {
            return syn::Error::new(Span::call_site(), message)
                .to_compile_error()
                .into();
        }
    };
    let trait_ident = Ident::new(trait_name, Span::call_site());
    // At the derive's call site, so the generated code counts as derive
    // output: rustc skips the deprecation lint there, and a deprecated
    // type can derive without warning about itself.
    let mut name = input.ident.clone();
    name.set_span(Span::call_site());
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

    // Each trait has its own cell type, numbered from its own counter.
    let cell = Ident::new(
        if trait_name == "Signal" {
            "SignalCell"
        } else {
            "SlotCell"
        },
        Span::call_site(),
    );
    let body = if input.generics.params.is_empty() {
        // One static per monomorphic type. A generic fn can't hold a
        // static per instantiation, hence the map path above.
        quote! {
            fn __slot() -> ::core::option::Option<&'static #app::__private::#cell<Self>> {
                static S: #app::__private::#cell<#name> = #app::__private::#cell::new();
                ::core::option::Option::Some(&S)
            }
        }
    } else {
        quote! {
            fn __slot() -> ::core::option::Option<&'static #app::__private::#cell<Self>> {
                ::core::option::Option::None
            }
        }
    };

    quote! {
        impl #impl_generics #app::#trait_ident for #name #ty_generics #where_clause {
            #body
        }
    }
    .into()
}

/// The path to `app` from the user crate: a direct `app` dependency
/// (under its own name if renamed), else the facade's hidden re-export.
/// `app` itself, its tests and doc tests get `::app`, which its
/// `extern crate self as app;` makes resolve.
fn app_path(trait_name: &str) -> Result<TokenStream2, String> {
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
        (None, Some(FoundCrate::Itself) | None) => Err(format!(
            "#[derive({trait_name})] needs a direct dependency on `app` or `mecha-wayland`"
        )),
    }
}
