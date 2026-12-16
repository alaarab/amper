//! Derive macros for the compact and delta wire encodings in `amper_core::wire`.
//!
//! `#[derive(Wire)]` generates the full-record `Wire` implementation,
//! `#[derive(Delta)]` generates the baseline-delta `Delta` implementation and a matching
//! `Wire`, and
//! `#[derive(DeltaEnum)]` implements both for a fieldless enum. A server encodes
//! snapshots as deltas against the last acknowledged baseline, so most replicated
//! structs derive `Delta`.
//!
//! Use `#[delta(...)]` or `#[wire(...)]` on fields. Both spellings have the same
//! meaning. A field may combine one encoding with `spawn` or `skip`.
//!
//! - `bits = n`, `var(a, b, c), abs = n`, `pos(x)`, `pos(y)`, `tick`, `xor`
//! - `id`, `net_id` (inferred for `Id` and `NetId`); `tick` is also inferred for `Tick`
//! - `list` for an `ArrayVec<T, N>`, `str(max_bytes)` for a bounded UTF-8 string
//! - `spawn` for spawn-only delta fields; `skip` for fields omitted from the wire
//! - `#[wire(bits = n)]` on an enum to set its tag width (defaults to the minimum).
//!
//! Positional pairs can use `pos` to select x and y widths respectively. Integer and
//! XOR encodings also apply to elements of arrays, options and bounded lists.
//! Full var fields use the classes on the absolute unsigned value or on a
//! signed value relative to zero. Delta var fields zigzag the difference and
//! use the absolute field value for class 3.
//! The fieldless `DeltaEnum` derive implements both traits. Pick it on its own.
//!
//! # Features
//!
//! This crate has no Cargo features.
//!
//! # Example
//!
//! ```
//! use amper_core::wire::{BitReader, BitWriter, Delta, Wire, WireCx};
//! use amper_derive::Delta;
//!
//! #[derive(Clone, Default, Delta)]
//! struct State {
//!     #[delta(var(4, 8, 12), abs = 16)]
//!     x: i16,
//!     #[delta(bits = 2)]
//!     flags: u8,
//! }
//!
//! let cx = WireCx::default();
//! let before = State::default();
//! let after = State { x: 300, flags: 1 };
//! let mut buf = [0u8; 16];
//! let mut writer = BitWriter::new(&mut buf);
//! after.write_change(&before, &mut writer, &cx).unwrap();
//! let mut reader = BitReader::new(writer.as_bytes());
//! let read = State::read_change(&before, &mut reader, &cx).unwrap();
//! assert_eq!(read.x, after.x);
//! assert_eq!(read.flags, after.flags);
//! ```

mod attr;
mod expand;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

#[proc_macro_derive(Wire, attributes(delta, wire))]
pub fn derive_wire(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    emit(expand::derive(&input, expand::Mode::Wire, false))
}

#[proc_macro_derive(Delta, attributes(delta, wire))]
pub fn derive_delta(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    emit(expand::derive(&input, expand::Mode::Delta, false))
}

#[proc_macro_derive(DeltaEnum, attributes(delta, wire))]
pub fn derive_delta_enum(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    emit(expand::derive(&input, expand::Mode::Delta, true))
}

fn emit(result: syn::Result<proc_macro2::TokenStream>) -> TokenStream {
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Reflect named scalar fields with optional #[edit(range(low, high))].
/// Derive on a unit enum to expose its choices.
#[proc_macro_derive(Edit, attributes(edit))]
pub fn derive_edit(input: TokenStream) -> TokenStream {
    emit(edit(parse_macro_input!(input as DeriveInput)))
}

fn edit(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    use quote::quote;
    let name = &input.ident;
    let mut root: syn::Path = syn::parse_quote!(::amper_edit);
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("edit")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("crate_path") {
                return Err(meta.error("expected crate_path = path"));
            }
            root = meta.value()?.parse()?;
            Ok(())
        })?;
    }
    let (imp, ty, bounds) = input.generics.split_for_impl();
    match &input.data {
        syn::Data::Enum(data) => {
            let mut variants = Vec::new();
            for v in &data.variants {
                if !matches!(v.fields, syn::Fields::Unit) {
                    return Err(syn::Error::new_spanned(v, "expected unit variant"));
                }
                variants.push(&v.ident);
            }
            Ok(quote! {
                impl #imp #root::Reflect for #name #ty #bounds {
                    fn reflect(&self)->#root::Value {
                        #root::Value::Choice{
                            selected:match self { #(Self::#variants=>stringify!(#variants).into(),)* },
                            variants:vec![#(stringify!(#variants).into()),*],
                        }
                    }
                }
            })
        }
        syn::Data::Struct(data) => {
            let mut fields = Vec::new();
            for f in &data.fields {
                let id = f
                    .ident
                    .as_ref()
                    .ok_or_else(|| syn::Error::new_spanned(f, "expected named field"))?;
                let t = &f.ty;
                let mut lines = Vec::new();
                for a in &f.attrs {
                    if a.path().is_ident("doc")
                        && let syn::Meta::NameValue(pair) = &a.meta
                        && let syn::Expr::Lit(literal) = &pair.value
                        && let syn::Lit::Str(line) = &literal.lit
                    {
                        lines.push(line.value().trim().to_owned());
                    }
                }
                let doc = lines.join("\n");
                let doc = if doc.is_empty() {
                    quote!(None)
                } else {
                    quote!(Some(#doc.into()))
                };
                let mut unit = quote!(None);
                let mut range = quote!(None);
                let mut value = quote!(#root::Reflect::reflect(&self.#id));
                for a in f.attrs.iter().filter(|a| a.path().is_ident("edit")) {
                    a.parse_nested_meta(|meta| {
                        if meta.path.is_ident("unit"){
                            let suffix:syn::LitStr=meta.value()?.parse()?;
                            unit=quote!(Some(#suffix.into()));
                            return Ok(());
                        }
                        if meta.path.is_ident("color") {
                            value=quote!(#root::Value::Color(self.#id.into()));
                            return Ok(());
                        }
                        if meta.path.is_ident("asset") {
                            let args;
                            syn::parenthesized!(args in meta.input);
                            let extensions:Vec<_>=args.parse_terminated(|p|p.parse::<syn::LitStr>(),syn::Token![,])?.into_iter().collect();
                            value=quote!(#root::Value::Asset{path:self.#id.clone().into(),extensions:vec![#(#extensions.into()),*]});
                            return Ok(());
                        }
                        if !meta.path.is_ident("range") {
                            return Err(meta.error("expected range(low, high)"));
                        }
                        let args;
                        syn::parenthesized!(args in meta.input);
                        let low: syn::Expr = args.parse()?;
                        args.parse::<syn::Token![,]>()?;
                        let high: syn::Expr = args.parse()?;
                        range = quote!(Some([(#low) as f64,(#high) as f64]));
                        Ok(())
                    })?;
                }
                fields.push(quote! {#root::Field{
                    doc:#doc,kind:#root::FieldKind::from(<#t as #root::Reflect>::kind()).with_unit(#unit),range:#range,value:#value
                }.insert(&mut fields,stringify!(#id));});
            }
            Ok(quote! {
                impl #imp #root::Edit for #name #ty #bounds {
                    fn fields(&self)->#root::Component {
                        let mut fields=#root::Component::new();
                        #(#fields)*
                        fields
                    }
                }
                impl #imp #root::Reflect for #name #ty #bounds {
                    fn reflect(&self)->#root::Value {
                        #root::Value::Group(#root::Edit::fields(self))
                    }
                }
            })
        }
        _ => Err(syn::Error::new_spanned(
            name,
            "expected struct or unit enum",
        )),
    }
}
