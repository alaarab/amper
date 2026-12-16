use crate::attr::{self, Attr};
use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Generics, Member, Result, Type, WherePredicate};

#[derive(Clone, Copy)]
pub enum Mode {
    Wire,
    Delta,
}

impl Mode {
    fn codec(self) -> TokenStream {
        match self {
            Self::Wire => quote!(::amper_core::wire::field::WireField),
            Self::Delta => quote!(::amper_core::wire::field::DeltaField),
        }
    }
}

struct Field<'a> {
    ty: &'a Type,
    member: Member,
    attr: Attr,
    codec: TokenStream,
}

impl Field<'_> {
    fn plan<'a>(fields: &'a Fields, adapters: &mut Vec<TokenStream>) -> Result<Vec<Field<'a>>> {
        fields
            .iter()
            .zip(fields.members())
            .map(|(field, member)| {
                let attr = Attr::read(&field.attrs)?;
                let codec = if attr.skip {
                    TokenStream::new()
                } else {
                    attr.codec(&field.ty, adapters)?
                };
                Ok(Field {
                    ty: &field.ty,
                    member,
                    attr,
                    codec,
                })
            })
            .collect()
    }

    fn method(&self, mode: Mode, name: &str) -> TokenStream {
        let codec = &self.codec;
        let field_trait = mode.codec();
        let ty = self.ty;
        let method = format_ident!("{name}");
        quote_spanned!(ty.span()=> <#codec as #field_trait<#ty>>::#method)
    }

    fn fingerprint(&self, mode: Mode, labels: &mut Vec<u64>, nested: &mut Vec<TokenStream>) {
        labels.push(hash(&self.member.to_token_stream().to_string()));
        labels.push(hash(&self.ty.to_token_stream().to_string()));
        labels.extend(self.attr.fingerprint());
        if !self.attr.skip {
            let mode = if self.attr.spawn { Mode::Wire } else { mode };
            nested.push(self.method(mode, "SCHEMA"));
        }
    }

    fn bound(&self, mode: Mode) -> Option<WherePredicate> {
        let ty = self.ty;
        if self.attr.skip {
            return match mode {
                Mode::Wire => Some(syn::parse_quote!(#ty: ::core::default::Default)),
                Mode::Delta => None,
            };
        }
        let codec = &self.codec;
        let mode = if self.attr.spawn { Mode::Wire } else { mode };
        let field_trait = mode.codec();
        Some(syn::parse_quote!(#codec: #field_trait<#ty>))
    }

    fn read_full(&self) -> TokenStream {
        if self.attr.skip {
            let ty = self.ty;
            quote!(<#ty as ::core::default::Default>::default())
        } else {
            let read = self.method(Mode::Wire, "read");
            quote!(#read(reader, cx)?)
        }
    }
}

pub fn derive(input: &DeriveInput, mode: Mode, delta_enum: bool) -> Result<TokenStream> {
    let mut adapters = Vec::new();
    let implementation = match &input.data {
        Data::Struct(strct) if !delta_enum => {
            attr::forbid(&input.attrs)?;
            let fields = Field::plan(&strct.fields, &mut adapters)?;
            match mode {
                Mode::Wire => wire_struct(input, &strct.fields, &fields),
                Mode::Delta => delta_struct(input, &fields),
            }
        }
        Data::Enum(enumeration) => {
            if enumeration.variants.is_empty() {
                return Err(syn::Error::new(
                    input.ident.span(),
                    "wire enums need at least one variant",
                ));
            }
            let bits = Attr::tag_bits(&input.attrs, enumeration.variants.len())?;
            let plans = enumeration
                .variants
                .iter()
                .map(|variant| Field::plan(&variant.fields, &mut adapters))
                .collect::<Result<Vec<_>>>()?;
            if plans.iter().flatten().any(|f| f.attr.spawn) {
                return Err(syn::Error::new(
                    input.ident.span(),
                    "spawn is only supported on struct fields",
                ));
            }
            if matches!(mode, Mode::Delta)
                && enumeration
                    .variants
                    .iter()
                    .any(|v| !matches!(v.fields, Fields::Unit))
            {
                return Err(syn::Error::new(
                    input.ident.span(),
                    "delta enums must be fieldless",
                ));
            }
            let wire = wire_enum(input, enumeration, bits, &plans);
            match mode {
                Mode::Wire => wire,
                Mode::Delta => {
                    let delta = delta_enum_impl(input, enumeration, bits, &plans);
                    if delta_enum {
                        quote!(#wire #delta)
                    } else {
                        delta
                    }
                }
            }
        }
        _ => {
            return Err(syn::Error::new(
                input.ident.span(),
                "expected a wire struct or enum",
            ));
        }
    };
    Ok(quote! {
        const _: () = {
            #(#adapters)*
            #implementation
        };
    })
}

fn generics<'a>(
    input: &DeriveInput,
    fields: impl IntoIterator<Item = &'a Field<'a>>,
    mode: Mode,
) -> Generics {
    let mut generics = input.generics.clone();
    if !generics.params.is_empty() {
        let predicates = &mut generics.make_where_clause().predicates;
        predicates.extend(fields.into_iter().filter_map(|field| field.bound(mode)));
        if matches!(mode, Mode::Delta) {
            predicates
                .push(syn::parse_quote!(Self: ::core::clone::Clone + ::core::default::Default));
        }
    }
    generics
}

fn hash(label: &str) -> u64 {
    label
        .bytes()
        .fold(14_695_981_039_346_656_037u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(1_099_511_628_211)
        })
}

fn schema(labels: &[u64], nested: &[TokenStream]) -> TokenStream {
    quote!(::amper_core::wire::schema_fold(&[#(#labels,)* #(#nested,)*]))
}

fn struct_schema(fields: &[Field<'_>], mode: Mode) -> TokenStream {
    let tag = match mode {
        Mode::Wire => 20,
        Mode::Delta => 21,
    };
    let mut labels = vec![tag, fields.len() as u64];
    let mut nested = Vec::new();
    for field in fields {
        field.fingerprint(mode, &mut labels, &mut nested);
    }
    schema(&labels, &nested)
}

fn construct(path: TokenStream, shape: &Fields, fields: &[Field<'_>]) -> TokenStream {
    let read = fields.iter().map(Field::read_full);
    match shape {
        Fields::Named(_) => {
            let names = fields.iter().map(|field| &field.member);
            quote!(#path { #(#names: #read),* })
        }
        Fields::Unnamed(_) => quote!(#path(#(#read),*)),
        Fields::Unit => path,
    }
}

fn wire_struct(input: &DeriveInput, shape: &Fields, fields: &[Field<'_>]) -> TokenStream {
    let write = fields.iter().filter(|f| !f.attr.skip).map(|field| {
        let member = &field.member;
        let write = field.method(Mode::Wire, "write");
        quote!(#write(&self.#member, writer, cx)?;)
    });
    let read = construct(quote!(Self), shape, fields);
    let fingerprint = struct_schema(fields, Mode::Wire);
    wire_impl(
        input,
        &generics(input, fields, Mode::Wire),
        fingerprint,
        quote!(#(#write)* ::core::result::Result::Ok(())),
        quote!(::core::result::Result::Ok(#read)),
    )
}

fn wire_impl(
    input: &DeriveInput,
    generics: &Generics,
    fingerprint: TokenStream,
    write: TokenStream,
    read: TokenStream,
) -> TokenStream {
    let name = &input.ident;
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    quote! {
        impl #impl_generics ::amper_core::wire::Wire for #name #type_generics #where_clause {
            const SCHEMA: u64 = #fingerprint;

            fn write(&self, writer: &mut ::amper_core::wire::BitWriter<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<(), ::amper_core::wire::Full> {
                #write
            }

            fn read(reader: &mut ::amper_core::wire::BitReader<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<Self, ::amper_core::wire::Bad> {
                #read
            }
        }
    }
}

fn delta_struct(input: &DeriveInput, fields: &[Field<'_>]) -> TokenStream {
    let name = &input.ident;
    let generics = generics(input, fields, Mode::Delta);
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let fingerprint = struct_schema(fields, Mode::Delta);
    let active: Vec<_> = fields
        .iter()
        .filter(|f| !f.attr.skip && !f.attr.spawn)
        .collect();
    let equality = active.iter().map(|field| {
        let same = field.method(Mode::Delta, "same");
        let member = &field.member;
        quote!(#same(&self.#member, &base.#member))
    });

    let mut write_masks = Vec::new();
    let mut read_masks = Vec::new();
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    for (chunk_index, chunk) in active.chunks(64).enumerate() {
        let mask = format_ident!("__wire_mask_{chunk_index}");
        let count = chunk.len() as u8;
        let mut flags = Vec::new();
        for (bit, field) in chunk.iter().enumerate() {
            let member = &field.member;
            let same = field.method(Mode::Delta, "same");
            let write = field.method(Mode::Delta, "write");
            let read = field.method(Mode::Delta, "read");
            flags.push(quote!((u64::from(!#same(&self.#member, &base.#member)) << #bit)));
            writes.push(quote! {
                if #mask & (1u64 << #bit) != 0 {
                    #write(&self.#member, &base.#member, writer, cx)?;
                }
            });
            reads.push(quote! {
                if #mask & (1u64 << #bit) != 0 {
                    value.#member = #read(&base.#member, reader, cx)?;
                }
            });
        }
        write_masks.push(quote! {
            let #mask = #(#flags)|*;
            writer.write_bits(#mask, #count)?;
        });
        read_masks.push(quote!(let #mask = reader.read_bits(#count)?;));
    }
    let spawn: Vec<_> = fields.iter().filter(|f| f.attr.spawn).collect();
    let spawn_impl = if spawn.is_empty() {
        TokenStream::new()
    } else {
        let write_spawn = spawn.iter().map(|field| {
            let member = &field.member;
            let write = field.method(Mode::Wire, "write");
            quote!(#write(&self.#member, writer, cx)?;)
        });
        let read_spawn = spawn.iter().map(|field| {
            let member = &field.member;
            let read = field.method(Mode::Wire, "read");
            quote!(base.#member = #read(reader, cx)?;)
        });
        quote! {
            fn write_spawn(&self, writer: &mut ::amper_core::wire::BitWriter<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<(), ::amper_core::wire::Full> {
                #(#write_spawn)*
                <Self as ::amper_core::wire::Delta>::write_change(self,
                    &<Self as ::core::default::Default>::default(), writer, cx)
            }

            fn read_spawn(reader: &mut ::amper_core::wire::BitReader<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<Self, ::amper_core::wire::Bad> {
                let mut base = <Self as ::core::default::Default>::default();
                #(#read_spawn)*
                <Self as ::amper_core::wire::Delta>::read_change(&base, reader, cx)
            }

            fn write_new(&self, writer: &mut ::amper_core::wire::BitWriter<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<(), ::amper_core::wire::Full> {
                <Self as ::amper_core::wire::Delta>::write_spawn(self, writer, cx)
            }

            fn read_new(reader: &mut ::amper_core::wire::BitReader<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<Self, ::amper_core::wire::Bad> {
                <Self as ::amper_core::wire::Delta>::read_spawn(reader, cx)
            }
        }
    };
    // In the empty case there are no assignments and therefore no mutable binding.
    let mutable = (!active.is_empty()).then(|| quote!(mut));
    quote! {
        impl #impl_generics ::amper_core::wire::Delta for #name #type_generics #where_clause {
            const SCHEMA: u64 = #fingerprint;

            fn same(&self, base: &Self) -> bool {
                true #(&& #equality)*
            }

            fn write_change(&self, base: &Self, writer: &mut ::amper_core::wire::BitWriter<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<(), ::amper_core::wire::Full> {
                #(#write_masks)*
                #(#writes)*
                ::core::result::Result::Ok(())
            }

            fn read_change(base: &Self, reader: &mut ::amper_core::wire::BitReader<'_>, cx: &::amper_core::wire::WireCx)
                -> ::core::result::Result<Self, ::amper_core::wire::Bad> {
                #(#read_masks)*
                let #mutable value = <Self as ::core::clone::Clone>::clone(base);
                #(#reads)*
                ::core::result::Result::Ok(value)
            }

            #spawn_impl
        }
    }
}

fn enum_schema(
    data: &syn::DataEnum,
    bits: u8,
    plans: &[Vec<Field<'_>>],
    mode: Mode,
) -> TokenStream {
    let mut labels = vec![22, u64::from(bits), data.variants.len() as u64];
    let mut nested = Vec::new();
    for (variant, fields) in data.variants.iter().zip(plans) {
        labels.push(hash(&variant.ident.to_string()));
        labels.push(match variant.fields {
            Fields::Unit => 0,
            Fields::Named(_) => 1,
            Fields::Unnamed(_) => 2,
        });
        labels.push(fields.len() as u64);
        for field in fields {
            field.fingerprint(mode, &mut labels, &mut nested);
        }
    }
    schema(&labels, &nested)
}

fn wire_enum(
    input: &DeriveInput,
    data: &syn::DataEnum,
    bits: u8,
    plans: &[Vec<Field<'_>>],
) -> TokenStream {
    let mut write_arms = Vec::new();
    let mut read_arms = Vec::new();
    for (index, (variant, fields)) in data.variants.iter().zip(plans).enumerate() {
        let tag = index as u64;
        let ident = &variant.ident;
        let path = quote!(Self::#ident);
        let bindings: Vec<_> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if f.attr.skip {
                    quote!(_)
                } else {
                    let binding = format_ident!("__wire_field_{i}");
                    quote!(#binding)
                }
            })
            .collect();
        let pattern = match &variant.fields {
            Fields::Unit => path.clone(),
            Fields::Named(_) => {
                let names = fields.iter().map(|f| &f.member);
                quote!(#path { #(#names: #bindings),* })
            }
            Fields::Unnamed(_) => quote!(#path(#(#bindings),*)),
        };
        let writes = fields
            .iter()
            .zip(&bindings)
            .filter(|(f, _)| !f.attr.skip)
            .map(|(field, binding)| {
                let write = field.method(Mode::Wire, "write");
                quote!(#write(#binding, writer, cx)?;)
            });
        let read = construct(path, &variant.fields, fields);
        write_arms.push(quote! {
            #pattern => {
                writer.write_bits(#tag, #bits)?;
                #(#writes)*
                ::core::result::Result::Ok(())
            }
        });
        read_arms.push(quote!(#tag => ::core::result::Result::Ok(#read)));
    }
    wire_impl(
        input,
        &generics(input, plans.iter().flatten(), Mode::Wire),
        enum_schema(data, bits, plans, Mode::Wire),
        quote!(match self { #(#write_arms),* }),
        quote! {
            match reader.read_bits(#bits)? {
                #(#read_arms,)*
                _ => ::core::result::Result::Err(::amper_core::wire::Bad),
            }
        },
    )
}

fn delta_enum_impl(
    input: &DeriveInput,
    data: &syn::DataEnum,
    bits: u8,
    plans: &[Vec<Field<'_>>],
) -> TokenStream {
    let name = &input.ident;
    let generics = generics(input, [], Mode::Delta);
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let fingerprint = enum_schema(data, bits, plans, Mode::Delta);
    let tags = data.variants.iter().enumerate().map(|(index, variant)| {
        let ident = &variant.ident;
        let tag = index as u64;
        quote!(Self::#ident => #tag)
    });
    let values = data.variants.iter().enumerate().map(|(index, variant)| {
        let ident = &variant.ident;
        let tag = index as u64;
        quote!(#tag => ::core::result::Result::Ok(Self::#ident))
    });
    quote! {
        impl #impl_generics ::amper_core::wire::Delta for #name #type_generics #where_clause {
            const SCHEMA: u64 = #fingerprint;

            fn same(&self, base: &Self) -> bool {
                ::core::mem::discriminant(self) == ::core::mem::discriminant(base)
            }

            fn write_change(&self, _: &Self, writer: &mut ::amper_core::wire::BitWriter<'_>, _: &::amper_core::wire::WireCx)
                -> ::core::result::Result<(), ::amper_core::wire::Full> {
                writer.write_bits(match self { #(#tags),* }, #bits)
            }

            fn read_change(_: &Self, reader: &mut ::amper_core::wire::BitReader<'_>, _: &::amper_core::wire::WireCx)
                -> ::core::result::Result<Self, ::amper_core::wire::Bad> {
                match reader.read_bits(#bits)? {
                    #(#values,)*
                    _ => ::core::result::Result::Err(::amper_core::wire::Bad),
                }
            }
        }
    }
}
