use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Attribute, GenericArgument, Ident, LitInt, PathArguments, Result, Type, parenthesized};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Encoding {
    #[default]
    Plain,
    Bits(u8),
    Var(u8, u8, u8, u8),
    Pos(usize),
    PosPair,
    Tick,
    Xor,
    Id,
    NetId,
    Text(usize),
}

#[derive(Debug, Default)]
pub struct Attr {
    encoding: Encoding,
    pub spawn: bool,
    pub skip: bool,
    list: bool,
}

impl Attr {
    pub fn read(attrs: &[Attribute]) -> Result<Self> {
        let mut field = Self::default();
        let mut var = None;
        let mut absolute = None;
        for attr in attrs
            .iter()
            .filter(|a| a.path().is_ident("delta") || a.path().is_ident("wire"))
        {
            attr.parse_nested_meta(|meta| {
                let Some(name) = meta.path.get_ident() else {
                    return Err(meta.error("expected a wire attribute name"));
                };
                let encoding = match name.to_string().as_str() {
                    "skip" if !field.skip => {
                        field.skip = true;
                        return Ok(());
                    }
                    "spawn" if !field.spawn => {
                        field.spawn = true;
                        return Ok(());
                    }
                    "list" if !field.list => {
                        field.list = true;
                        return Ok(());
                    }
                    "abs" if absolute.is_none() => {
                        absolute = Some(meta.value()?.parse::<LitInt>()?.base10_parse::<u8>()?);
                        return Ok(());
                    }
                    "var" if var.is_none() => {
                        let content;
                        parenthesized!(content in meta.input);
                        let widths =
                            content.parse_terminated(|i| i.parse::<LitInt>(), syn::Token![,])?;
                        let values = widths
                            .iter()
                            .map(LitInt::base10_parse)
                            .collect::<Result<Vec<u8>>>()?;
                        let [a, b, c] = values.as_slice() else {
                            return Err(meta.error("var requires three widths"));
                        };
                        var = Some((*a, *b, *c));
                        return Ok(());
                    }
                    "bits" => {
                        let bits = meta.value()?.parse::<LitInt>()?;
                        let n = bits.base10_parse()?;
                        if n > 64 {
                            return Err(syn::Error::new_spanned(
                                bits,
                                "bit width must be at most 64",
                            ));
                        }
                        Encoding::Bits(n)
                    }
                    "pos" if meta.input.peek(syn::token::Paren) => {
                        let content;
                        parenthesized!(content in meta.input);
                        let axis: Ident = content.parse()?;
                        if !content.is_empty() {
                            return Err(content.error("expected one position axis"));
                        }
                        match axis.to_string().as_str() {
                            "x" => Encoding::Pos(0),
                            "y" => Encoding::Pos(1),
                            _ => return Err(syn::Error::new_spanned(axis, "expected x or y")),
                        }
                    }
                    "pos" => Encoding::PosPair,
                    "tick" => Encoding::Tick,
                    "xor" => Encoding::Xor,
                    "id" => Encoding::Id,
                    "net_id" => Encoding::NetId,
                    "str" => {
                        let content;
                        parenthesized!(content in meta.input);
                        let len = content.parse::<LitInt>()?.base10_parse()?;
                        if !content.is_empty() {
                            return Err(content.error("expected one maximum byte length"));
                        }
                        Encoding::Text(len)
                    }
                    _ => return Err(meta.error("unknown or repeated wire attribute")),
                };
                if field.encoding != Encoding::Plain {
                    return Err(meta.error("use one wire encoding per field"));
                }
                field.encoding = encoding;
                Ok(())
            })?;
        }
        let error = |message| {
            syn::Error::new_spanned(
                attrs
                    .iter()
                    .find(|a| a.path().is_ident("delta") || a.path().is_ident("wire")),
                message,
            )
        };
        match (var, absolute) {
            (Some((a, b, c)), Some(abs)) if field.encoding == Encoding::Plain => {
                if !(a <= b && b <= c && c <= 32 && abs <= 32) {
                    return Err(error(
                        "var classes must be ordered and all widths at most 32",
                    ));
                }
                field.encoding = Encoding::Var(a, b, c, abs);
            }
            (None, None) => {}
            _ => {
                return Err(error(
                    "var(a, b, c) and abs must specify the field's only encoding",
                ));
            }
        }
        if field.skip && (field.spawn || field.list || field.encoding != Encoding::Plain) {
            return Err(error("skip cannot be combined with other wire attributes"));
        }
        Ok(field)
    }

    pub fn tag_bits(attrs: &[Attribute], variants: usize) -> Result<u8> {
        let attr = Self::read(attrs)?;
        let (Encoding::Plain | Encoding::Bits(_)) = attr.encoding else {
            return Err(syn::Error::new_spanned(
                attrs.first(),
                "only bits is allowed on an enum",
            ));
        };
        if attr.skip || attr.spawn || attr.list {
            return Err(syn::Error::new_spanned(
                attrs.first(),
                "only bits is allowed on an enum",
            ));
        }
        let minimum = (usize::BITS - (variants - 1).leading_zeros()) as u8;
        if let Encoding::Bits(bits) = attr.encoding {
            if bits < minimum {
                return Err(syn::Error::new_spanned(
                    attrs.first(),
                    "enum tag width is too small",
                ));
            }
            Ok(bits)
        } else {
            Ok(minimum)
        }
    }

    pub fn fingerprint(&self) -> [u64; 3] {
        let flags =
            u64::from(self.skip) | (u64::from(self.spawn) << 1) | (u64::from(self.list) << 2);
        let (kind, parameters) = match self.encoding {
            Encoding::Plain => (0, 0),
            Encoding::Bits(n) => (1, u64::from(n)),
            Encoding::Var(a, b, c, abs) => (2, u64::from(u32::from_le_bytes([a, b, c, abs]))),
            Encoding::Pos(axis) => (3, axis as u64),
            Encoding::PosPair => (4, 0),
            Encoding::Tick => (5, 0),
            Encoding::Xor => (6, 0),
            Encoding::Id => (7, 0),
            Encoding::NetId => (8, 0),
            Encoding::Text(max) => (9, max as u64),
        };
        [flags, kind, parameters]
    }

    pub fn codec(&self, ty: &Type, adapters: &mut Vec<TokenStream>) -> Result<TokenStream> {
        codec(ty, self.encoding, self.list, adapters)
    }
}

fn codec(
    ty: &Type,
    encoding: Encoding,
    list: bool,
    adapters: &mut Vec<TokenStream>,
) -> Result<TokenStream> {
    let field = quote!(::amper_core::wire::field);
    let error = |message| syn::Error::new_spanned(ty, message);
    let path = match ty {
        Type::Path(ty) if ty.qself.is_none() => ty.path.segments.last(),
        _ => None,
    };
    let ident = path
        .map(|segment| segment.ident.to_string())
        .unwrap_or_default();

    if ident == "Option" {
        let types = args(ty, path.and_then(|s| s.arguments.get_angle_bracketed()), 1)?;
        let GenericArgument::Type(inner) = &types.args[0] else {
            return Err(error("Option needs an element type"));
        };
        let inner = codec(inner, encoding, list, adapters)?;
        return Ok(quote!(#field::Maybe<#inner>));
    }
    if ident == "ArrayVec" {
        let types = args(ty, path.and_then(|s| s.arguments.get_angle_bracketed()), 2)?;
        let GenericArgument::Type(inner) = &types.args[0] else {
            return Err(error("ArrayVec needs an element type"));
        };
        let capacity = &types.args[1];
        let inner_codec = codec(inner, encoding, false, adapters)?;
        return Ok(quote!(#field::List<#inner, #inner_codec, { #capacity }>));
    }
    if list {
        return Err(error("list requires an ArrayVec<T, N>"));
    }
    if let Type::Array(array) = ty
        && encoding != Encoding::PosPair
    {
        let inner = codec(&array.elem, encoding, false, adapters)?;
        return Ok(quote!(#field::Array<#inner>));
    }
    if let Type::Tuple(tuple) = ty
        && tuple.elems.len() == 2
    {
        let first = codec(&tuple.elems[0], encoding, false, adapters)?;
        let second = codec(&tuple.elems[1], encoding, false, adapters)?;
        return Ok(quote!(#field::Pair<#first, #second>));
    }
    let encoding = match (encoding, ident.as_str()) {
        (Encoding::Plain, "Id") => Encoding::Id,
        (Encoding::Plain, "NetId") => Encoding::NetId,
        (Encoding::Plain, "Tick") => Encoding::Tick,
        (encoding, _) => encoding,
    };
    let tokens = match encoding {
        Encoding::Plain => quote!(#field::Plain),
        Encoding::Bits(n) => quote!(#field::Bits<#n>),
        Encoding::Var(a, b, c, abs) => quote!(#field::Var<#a, #b, #c, #abs>),
        Encoding::Pos(axis) => quote!(#field::Pos<#axis>),
        Encoding::PosPair => quote!(#field::PosPair),
        Encoding::Tick => quote!(#field::Tick),
        Encoding::Xor => quote!(#field::Xor),
        Encoding::NetId => quote!(#field::NetId),
        Encoding::Text(n) => quote!(#field::Text<#n>),
        Encoding::Id if ident == "u16" => quote!(#field::DefId<()>),
        Encoding::Id => {
            let Type::Path(path) = ty else {
                return Err(error("id requires a u16 or a u16 tuple newtype"));
            };
            let adapter = format_ident!("__WireIdRepr{}", adapters.len());
            let constructor = &path.path;
            adapters.push(quote_spanned! {ty.span()=>
                struct #adapter;
                impl #field::IdRepr<#ty> for #adapter {
                    fn raw(value: &#ty) -> u16 { value.0 }
                    fn from_raw(value: u16) -> #ty { #constructor(value) }
                }
            });
            quote!(#field::DefId<#adapter>)
        }
    };
    Ok(tokens)
}

fn args<'a>(
    ty: &Type,
    arguments: Option<&'a syn::AngleBracketedGenericArguments>,
    count: usize,
) -> Result<&'a syn::AngleBracketedGenericArguments> {
    arguments
        .filter(|a| a.args.len() == count)
        .ok_or_else(|| syn::Error::new(ty.span(), format!("expected {count} generic arguments")))
}

trait AngleArguments {
    fn get_angle_bracketed(&self) -> Option<&syn::AngleBracketedGenericArguments>;
}

impl AngleArguments for PathArguments {
    fn get_angle_bracketed(&self) -> Option<&syn::AngleBracketedGenericArguments> {
        if let Self::AngleBracketed(args) = self {
            Some(args)
        } else {
            None
        }
    }
}

pub fn forbid(attrs: &[Attribute]) -> Result<()> {
    for attr in attrs {
        if attr.path().is_ident("delta") || attr.path().is_ident("wire") {
            return Err(syn::Error::new_spanned(
                attr.to_token_stream(),
                "wire attributes belong on fields or on the enum tag",
            ));
        }
    }
    Ok(())
}
