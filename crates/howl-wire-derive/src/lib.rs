//! `#[derive(Wire)]`: the exact layout of a type at each wire revision.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Attribute, Data, DeriveInput, Fields, LitInt, parse_macro_input};

#[proc_macro_derive(Wire, attributes(wire))]
pub fn derive_wire(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// The revisions a field or variant is on the wire: `since..until`.
#[derive(Default)]
struct Gate {
    since: Option<u16>,
    until: Option<u16>,
}

impl Gate {
    fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut gate = Gate::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("wire")) {
            attr.parse_nested_meta(|meta| {
                let n: u16 = meta.value()?.parse::<LitInt>()?.base10_parse()?;
                if n < 2 {
                    return Err(meta.error("revision 1 is the first; gate on 2 or later"));
                }
                if meta.path.is_ident("since") {
                    gate.since = Some(n);
                } else if meta.path.is_ident("until") {
                    gate.until = Some(n);
                } else {
                    return Err(meta.error("expected `since` or `until`"));
                }
                Ok(())
            })?;
        }
        if let (Some(s), Some(u)) = (gate.since, gate.until)
            && s >= u
        {
            return Err(syn::Error::new_spanned(
                &attrs[0],
                "`since` must be below `until`",
            ));
        }
        Ok(gate)
    }

    /// The test on `rev`, or `None` when always on the wire.
    fn cond(&self) -> Option<TokenStream> {
        let since = self.since.map(|s| quote!(rev >= #s));
        let until = self.until.map(|u| quote!(rev < #u));
        match (since, until) {
            (None, None) => None,
            (Some(a), None) | (None, Some(a)) => Some(a),
            (Some(a), Some(b)) => Some(quote!(#a && #b)),
        }
    }

    /// Records every declared gate on `s`, even when inactive at `s.rev()`.
    fn record(&self, ty: &str, item: &str) -> TokenStream {
        let since = self.since.map(|n| quote!(s.gate(#ty, #item, "since", #n);));
        let until = self.until.map(|n| quote!(s.gate(#ty, #item, "until", #n);));
        quote!(#since #until)
    }
}

struct Field {
    /// The binding in a pattern, and the member in `self.member`.
    bind: syn::Ident,
    member: syn::Member,
    label: String,
    ty: syn::Type,
    gate: Gate,
}

fn fields(fields: &Fields) -> syn::Result<Vec<Field>> {
    fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let (bind, member, label) = match &f.ident {
                Some(id) => (id.clone(), syn::Member::Named(id.clone()), id.to_string()),
                None => (
                    format_ident!("f{i}"),
                    syn::Member::Unnamed(i.into()),
                    i.to_string(),
                ),
            };
            Ok(Field {
                bind,
                member,
                label,
                ty: f.ty.clone(),
                gate: Gate::parse(&f.attrs)?,
            })
        })
        .collect()
}

fn encode_field(value: TokenStream, f: &Field) -> TokenStream {
    let enc = quote!(::howl_proto::wire::Wire::encode(#value, w)?;);
    match f.gate.cond() {
        None => enc,
        Some(c) => quote!(if #c { #enc }),
    }
}

/// Whether the revision has every variant in the field, or leaves the
/// field out.
fn holds_field(value: TokenStream, f: &Field) -> TokenStream {
    let holds = quote!(::howl_proto::wire::Wire::holds(#value, rev));
    match f.gate.cond() {
        None => holds,
        Some(c) => quote!((!(#c) || #holds)),
    }
}

fn decode_field(f: &Field) -> TokenStream {
    let dec = quote!(<_ as ::howl_proto::wire::Wire>::decode(r)?);
    match f.gate.cond() {
        None => dec,
        Some(c) => quote!(if #c { #dec } else { ::core::default::Default::default() }),
    }
}

/// Records every `#[wire(since|until = N)]` gate on `fs`, even inside an
/// inactive variant.
fn record_fields(fs: &[Field], ty_name: &str, prefix: &str) -> TokenStream {
    let records = fs.iter().map(|f| {
        let item = if prefix.is_empty() {
            f.label.clone()
        } else {
            format!("{prefix}.{}", f.label)
        };
        f.gate.record(ty_name, &item)
    });
    quote!(#(#records)*)
}

/// Pushes `indent label: <type>` for each field on the wire at `rev`.
fn schema_fields(fs: &[Field], indent: &str) -> TokenStream {
    let lines = fs.iter().map(|f| {
        let ty = &f.ty;
        let text = format!("{indent}{}: {{}}", f.label);
        let push =
            quote!(lines.push(format!(#text, <#ty as ::howl_proto::wire::Wire>::schema(s))););
        match f.gate.cond() {
            None => push,
            Some(c) => quote!(if #c { #push }),
        }
    });
    quote!(#(#lines)*)
}

/// `Self { a, b }`, `Self(f0, f1)` or `Self` from the decoded fields.
fn construct(path: TokenStream, kind: &Fields, fs: &[Field]) -> TokenStream {
    let decs = fs.iter().map(decode_field);
    match kind {
        Fields::Named(_) => {
            let names = fs.iter().map(|f| &f.bind);
            quote!(#path { #(#names: #decs),* })
        }
        Fields::Unnamed(_) => quote!(#path(#(#decs),*)),
        Fields::Unit => path,
    }
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let name = &input.ident;
    let name_str = name.to_string();
    let (impl_g, ty_g, where_g) = input.generics.split_for_impl();
    let (kind, encode, holds, decode, schema) = match &input.data {
        Data::Struct(data) => {
            let fs = fields(&data.fields)?;
            let encs = fs.iter().map(|f| {
                let m = &f.member;
                encode_field(quote!(&self.#m), f)
            });
            let holds = fs.iter().map(|f| {
                let m = &f.member;
                holds_field(quote!(&self.#m), f)
            });
            let built = construct(quote!(Self), &data.fields, &fs);
            let records = record_fields(&fs, &name_str, "");
            let lines = schema_fields(&fs, "");
            (
                "struct",
                quote!(#(#encs)* Ok(())),
                quote!(true #(&& #holds)*),
                quote!(Ok(#built)),
                quote!(#records #lines),
            )
        }
        Data::Enum(data) => {
            let mut enc_arms = Vec::new();
            let mut hold_arms = Vec::new();
            let mut dec_arms = Vec::new();
            let mut lines = Vec::new();
            for (i, v) in data.variants.iter().enumerate() {
                let index = i as u32;
                let vname = &v.ident;
                let vstr = vname.to_string();
                let gate = Gate::parse(&v.attrs)?;
                let fs = fields(&v.fields)?;
                let binds = fs.iter().map(|f| &f.bind);
                let pat = match &v.fields {
                    Fields::Named(_) => quote!(Self::#vname { #(#binds),* }),
                    Fields::Unnamed(_) => quote!(Self::#vname(#(#binds),*)),
                    Fields::Unit => quote!(Self::#vname),
                };
                let encs = fs.iter().map(|f| {
                    let b = &f.bind;
                    encode_field(quote!(#b), f)
                });
                let holds = fs.iter().map(|f| {
                    let b = &f.bind;
                    holds_field(quote!(#b), f)
                });
                let open = gate.cond().unwrap_or(quote!(true));
                hold_arms.push(quote!(#pat => #open #(&& #holds)*,));
                let refuse = gate.cond().map(|c| {
                    quote!(if !(#c) {
                        return Err(::howl_proto::wire::WireError::NotInRev {
                            ty: #name_str, variant: #vstr, rev,
                        });
                    })
                });
                enc_arms.push(quote!(#pat => {
                    #refuse
                    w.variant(#index);
                    #(#encs)*
                }));
                let built = construct(quote!(Self::#vname), &v.fields, &fs);
                let guard = gate.cond().map(|c| quote!(if #c));
                dec_arms.push(quote!(#index #guard => #built,));
                let head = format!("{index} {vstr}");
                let record = gate.record(&name_str, &vstr);
                let field_records = record_fields(&fs, &name_str, &vstr);
                let field_lines = schema_fields(&fs, "  ");
                let push = quote!(lines.push(#head.to_string()); #field_lines);
                let emit = match gate.cond() {
                    None => push,
                    Some(c) => quote!(if #c { #push }),
                };
                lines.push(quote!(#record #field_records #emit));
            }
            (
                "enum",
                quote!(match self { #(#enc_arms)* } Ok(())),
                quote!(match self { #(#hold_arms)* }),
                quote!(Ok(match r.variant()? {
                    #(#dec_arms)*
                    index => return Err(::howl_proto::wire::WireError::UnknownVariant {
                        ty: #name_str, index,
                    }),
                })),
                quote!(#(#lines)*),
            )
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                input,
                "Wire does not derive for unions",
            ));
        }
    };
    Ok(quote! {
        impl #impl_g ::howl_proto::wire::Wire for #name #ty_g #where_g {
            #[allow(unused_variables)]
            fn encode(&self, w: &mut ::howl_proto::wire::Writer) -> ::core::result::Result<(), ::howl_proto::wire::WireError> {
                let rev = w.rev();
                #encode
            }
            #[allow(unused_variables)]
            fn holds(&self, rev: u16) -> bool {
                #holds
            }
            #[allow(unused_variables)]
            fn decode(r: &mut ::howl_proto::wire::Reader<'_>) -> ::core::result::Result<Self, ::howl_proto::wire::WireError> {
                let rev = r.rev();
                #decode
            }
            #[allow(unused_variables, unused_mut)]
            fn schema(s: &mut ::howl_proto::wire::Schema) -> ::std::string::String {
                s.define(#name_str, ::core::any::type_name::<Self>(), #kind, |s| {
                    let rev = s.rev();
                    let mut lines = ::std::vec::Vec::new();
                    #schema
                    lines
                })
            }
        }
    })
}
