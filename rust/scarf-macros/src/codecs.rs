use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use scarf_schema::{CallbackDef, EnumDef, FieldDef, PodStruct, ScalarKind, TypeRef, VariantKind};

pub fn gen_callback_proxy(cb: &CallbackDef) -> TokenStream2 {
    let trait_ident = format_ident!("{}", cb.name);
    let proxy_ident = format_ident!("__ScarfCbProxy_{}", cb.name);

    let methods: Vec<_> = cb
        .methods
        .iter()
        .enumerate()
        .map(|(mid, m)| {
            let mident = format_ident!("{}", m.name);
            let params: Vec<_> = m
                .params
                .iter()
                .map(|p| {
                    let pident = format_ident!("{}", p.name);
                    let pty = rust_callback_param_tokens(&p.ty);
                    quote!(#pident: #pty)
                })
                .collect();
            let enc_stmts: Vec<_> = m
                .params
                .iter()
                .map(|p| {
                    let pident = format_ident!("{}", p.name);
                    match &p.ty {
                        TypeRef::StrRef => quote!(w.write_str(#pident);),
                        TypeRef::BytesRef => quote!(w.write_bytes(#pident);),
                        _ => quote!(::scarf::__private::wire::WireEncode::wire_encode(&#pident, w);),
                    }
                })
                .collect();
            let ret_ty = rust_type_tokens(&m.ret);
            let decode_fn = match &m.ret {
                TypeRef::Unit => quote!(|_| Ok(())),
                TypeRef::Result(ok_ty, err_ty) => {
                    let ok_dec = if matches!(ok_ty.as_ref(), TypeRef::Unit) {
                        quote!(Ok(()))
                    } else {
                        let ok_t = rust_type_tokens(ok_ty);
                        quote!(<#ok_t as ::scarf::__private::wire::WireDecode>::wire_decode(r))
                    };
                    let err_t = rust_type_tokens(err_ty);
                    quote! {
                        |r| match r.read_u8()? {
                            0 => Ok(Ok(#ok_dec?)),
                            1 => Ok(Err(<#err_t as ::scarf::__private::wire::WireDecode>::wire_decode(r)?)),
                            tag => Err(::scarf::__private::wire::WireError::InvalidOptionTag(tag)),
                        }
                    }
                }
                _ => quote!(<#ret_ty as ::scarf::__private::wire::WireDecode>::wire_decode),
            };

            quote! {
                fn #mident(&self, #(#params),*) -> #ret_ty {
                    let req = ::scarf::__private::callback::encode_req(|w| {
                        #(#enc_stmts)*
                    });
                    ::scarf::__private::callback::invoke_and_decode(self.cb_id, #mid, &req, #decode_fn)
                }
            }
        })
        .collect();

    quote! {
        struct #proxy_ident {
            cb_id: u64,
            owned: bool,
        }

        impl Drop for #proxy_ident {
            fn drop(&mut self) {
                if self.owned {
                    ::scarf::__private::callback::drop_callback(self.cb_id);
                }
            }
        }

        impl super::#trait_ident for #proxy_ident {
            #(#methods)*
        }
    }
}

pub fn gen_struct_codec(name: &str, fields: &[FieldDef]) -> TokenStream2 {
    let ty = format_ident!("{name}");
    let field_idents: Vec<_> = fields.iter().map(|f| format_ident!("{}", f.name)).collect();
    quote! {
        impl ::scarf::__private::wire::WireEncode for super::#ty {
            fn wire_encode(&self, w: &mut ::scarf::__private::wire::WireWriter) {
                #(::scarf::__private::wire::WireEncode::wire_encode(&self.#field_idents, w);)*
            }
        }
        impl ::scarf::__private::wire::WireDecode for super::#ty {
            fn wire_decode(
                r: &mut ::scarf::__private::wire::WireReader<'_>,
            ) -> Result<Self, ::scarf::__private::wire::WireError> {
                Ok(Self {
                    #(#field_idents: ::scarf::__private::wire::WireDecode::wire_decode(r)?,)*
                })
            }
        }
    }
}

pub fn gen_enum_codec(en: &EnumDef) -> TokenStream2 {
    let ty = format_ident!("{}", en.name);
    let enc_arms: Vec<_> = en
        .variants
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            let disc = idx as u32;
            let vident = format_ident!("{}", v.name);
            match &v.kind {
                VariantKind::Unit => quote! {
                    Self::#vident => { w.write_u32(#disc); }
                },
                VariantKind::Tuple(_) => quote! {
                    Self::#vident(__v0) => {
                        w.write_u32(#disc);
                        ::scarf::__private::wire::WireEncode::wire_encode(__v0, w);
                    }
                },
                VariantKind::Struct(fields) => {
                    let fidents: Vec<_> =
                        fields.iter().map(|f| format_ident!("{}", f.name)).collect();
                    quote! {
                        Self::#vident { #(#fidents,)* } => {
                            w.write_u32(#disc);
                            #(::scarf::__private::wire::WireEncode::wire_encode(#fidents, w);)*
                        }
                    }
                }
            }
        })
        .collect();

    let dec_arms: Vec<_> = en
        .variants
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            let disc = idx as u32;
            let vident = format_ident!("{}", v.name);
            match &v.kind {
                VariantKind::Unit => quote!(#disc => Ok(Self::#vident),),
                VariantKind::Tuple(_) => {
                    quote!(#disc => Ok(Self::#vident(::scarf::__private::wire::WireDecode::wire_decode(r)?)),)
                }
                VariantKind::Struct(fields) => {
                    let fidents: Vec<_> =
                        fields.iter().map(|f| format_ident!("{}", f.name)).collect();
                    quote! {
                        #disc => Ok(Self::#vident {
                            #(#fidents: ::scarf::__private::wire::WireDecode::wire_decode(r)?,)*
                        }),
                    }
                }
            }
        })
        .collect();

    quote! {
        impl ::scarf::__private::wire::WireEncode for super::#ty {
            fn wire_encode(&self, w: &mut ::scarf::__private::wire::WireWriter) {
                match self {
                    #(#enc_arms)*
                }
            }
        }
        impl ::scarf::__private::wire::WireDecode for super::#ty {
            fn wire_decode(
                r: &mut ::scarf::__private::wire::WireReader<'_>,
            ) -> Result<Self, ::scarf::__private::wire::WireError> {
                match r.read_u32()? {
                    #(#dec_arms)*
                    tag => Err(::scarf::__private::wire::WireError::InvalidEnumTag(tag)),
                }
            }
        }
    }
}

pub fn gen_pod_layout(pod: &PodStruct) -> (TokenStream2, TokenStream2) {
    let ty = format_ident!("{}", pod.name);
    let fields_const = format_ident!("__SCARF_POD_FIELDS_{}", pod.name);
    let pod_name = &pod.name;
    let field_entries: Vec<_> = pod
        .fields
        .iter()
        .map(|f| {
            let fname = &f.name;
            let fident = format_ident!("{}", f.name);
            quote! {
                ::scarf::__private::PodFieldLayout::new(#fname, std::mem::offset_of!(super::#ty, #fident))
            }
        })
        .collect();

    let const_def = quote! {
        static #fields_const: &[::scarf::__private::PodFieldLayout] = &[
            #(#field_entries,)*
        ];
    };
    let layout_entry = quote! {
        ::scarf::__private::PodLayout::new(
            #pod_name,
            std::mem::size_of::<super::#ty>(),
            std::mem::align_of::<super::#ty>(),
            #fields_const,
        )
    };
    (const_def, layout_entry)
}

pub fn encode_wire_vec(val: &TokenStream2) -> TokenStream2 {
    quote! {{
        let mut __scarf_w = ::scarf::__private::wire::WireWriter::new();
        ::scarf::__private::wire::WireEncode::wire_encode(&#val, &mut __scarf_w);
        __scarf_w.into_vec()
    }}
}

pub fn decode_scalar_from_usize(kind: ScalarKind, raw: &syn::Ident) -> TokenStream2 {
    match kind {
        ScalarKind::Bool => quote!(#raw != 0),
        ScalarKind::I8 => quote!(#raw as i8),
        ScalarKind::U8 => quote!(#raw as u8),
        ScalarKind::I16 => quote!(#raw as i16),
        ScalarKind::U16 => quote!(#raw as u16),
        ScalarKind::I32 => quote!(#raw as i32),
        ScalarKind::U32 => quote!(#raw as u32),
        ScalarKind::I64 => quote!(#raw as i64),
        ScalarKind::U64 => quote!(#raw as u64),
        ScalarKind::Isize => quote!(#raw as isize),
        ScalarKind::Usize => quote!(#raw),
        ScalarKind::F32 => quote!(f32::from_bits(#raw as u32)),
        ScalarKind::F64 => quote!(f64::from_bits(#raw as u64)),
    }
}

pub fn encode_scalar_to_usize(ty: &TypeRef, val: &TokenStream2) -> TokenStream2 {
    match ty {
        TypeRef::Scalar(ScalarKind::Bool) => quote!(usize::from(#val)),
        TypeRef::Scalar(ScalarKind::F32 | ScalarKind::F64) => quote!(#val.to_bits() as usize),
        TypeRef::Scalar(_) => quote!(#val as usize),
        TypeRef::Object(_) => quote!(::scarf::__private::handle::into_handle(#val) as usize),
        _ => unreachable!("encode_scalar_to_usize called on non-scalar type"),
    }
}

fn rust_callback_param_tokens(ty: &TypeRef) -> TokenStream2 {
    match ty {
        TypeRef::StrRef => quote!(&str),
        TypeRef::BytesRef => quote!(&[u8]),
        other => rust_type_tokens(other),
    }
}

pub fn rust_type_tokens(ty: &TypeRef) -> TokenStream2 {
    match ty {
        TypeRef::Unit => quote!(()),
        TypeRef::Scalar(k) => {
            let id = format_ident!("{}", k.canonical_name());
            quote!(#id)
        }
        TypeRef::String => quote!(String),
        TypeRef::OwnedBytes => quote!(::scarf::OwnedBytes),
        TypeRef::Vec(inner) => {
            let t = rust_type_tokens(inner);
            quote!(Vec<#t>)
        }
        TypeRef::Option(inner) => {
            let t = rust_type_tokens(inner);
            quote!(Option<#t>)
        }
        TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n) | TypeRef::Object(n) => {
            let id = format_ident!("{n}");
            quote!(super::#id)
        }
        TypeRef::Result(ok, err) => {
            let ok_t = rust_type_tokens(ok);
            let err_t = rust_type_tokens(err);
            quote!(Result<#ok_t, #err_t>)
        }
        _ => unreachable!("unexpected wire type"),
    }
}
