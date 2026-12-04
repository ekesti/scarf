use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use rb_schema::{
    CallbackDef, EnumDef, FieldDef, FuncDef, PodStruct, RecordStruct, ReturnKind, ScalarKind,
    Schema, TypeRef, VariantKind,
    parse::{HELPER_ATTRS, has_attr, parse_bridge_mod},
};
use syn::{Attribute, ImplItem, Item, ItemMod, parse_macro_input};

#[proc_macro_attribute]
pub fn bridge(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut item_mod = parse_macro_input!(item as ItemMod);
    match expand_bridge(&mut item_mod) {
        Ok(ts) => ts.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_bridge(item_mod: &mut ItemMod) -> syn::Result<TokenStream2> {
    let schema = parse_bridge_mod(item_mod)
        .map_err(|e| syn::Error::new_spanned(&item_mod.ident, e.message))?;

    let (_, items) = item_mod
        .content
        .as_mut()
        .ok_or_else(|| syn::Error::new_spanned(&item_mod.ident, "expected inline module"))?;

    // Strip bridge helper attributes and enforce #[repr(C)] on #[rb_pod] structs.
    for item in items.iter_mut() {
        match item {
            Item::Struct(s) => {
                let is_pod = has_attr(&s.attrs, "rb_pod");
                strip_helper_attrs(&mut s.attrs);
                if is_pod && !has_repr_c(&s.attrs) {
                    s.attrs.push(syn::parse_quote!(#[repr(C)]));
                }
            }
            Item::Enum(e) => strip_helper_attrs(&mut e.attrs),
            Item::Trait(tr) => strip_helper_attrs(&mut tr.attrs),
            Item::Fn(f) => strip_helper_attrs(&mut f.attrs),
            Item::Impl(imp) => {
                for impl_item in &mut imp.items {
                    if let ImplItem::Fn(m) = impl_item {
                        strip_helper_attrs(&mut m.attrs);
                    }
                }
            }
            _ => {}
        }
    }

    let ffi_mod = generate_ffi_module(&schema);
    let ffi_item: Item = syn::parse2(ffi_mod)?;
    items.push(ffi_item);

    Ok(quote!(#item_mod))
}

fn strip_helper_attrs(attrs: &mut Vec<Attribute>) {
    attrs.retain(|a| !HELPER_ATTRS.iter().any(|h| a.path().is_ident(h)));
}

fn has_repr_c(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        if !a.path().is_ident("repr") {
            return false;
        }
        let mut found = false;
        let _ = a.parse_nested_meta(|meta| {
            if meta.path.is_ident("C") {
                found = true;
            }
            Ok(())
        });
        found
    })
}

fn generate_ffi_module(schema: &Schema) -> TokenStream2 {
    let schema_hash = schema.hash();
    let pod_count = schema.pods.len() as u32;

    let pod_codecs: Vec<_> = schema.pods.iter().map(gen_pod_codec).collect();
    let record_codecs: Vec<_> = schema.records.iter().map(gen_record_codec).collect();
    let enum_codecs: Vec<_> = schema.enums.iter().map(gen_enum_codec).collect();
    let callback_proxies: Vec<_> = schema.callbacks.iter().map(gen_callback_proxy).collect();

    let (pod_field_consts, pod_layout_entries): (Vec<_>, Vec<_>) =
        schema.pods.iter().map(gen_pod_layout).unzip();

    let object_drops: Vec<_> = schema
        .objects
        .iter()
        .map(|o| {
            let drop_fn = format_ident!("__rb_drop_{}", o.name);
            let obj_ty = format_ident!("{}", o.name);
            quote! {
                #[unsafe(no_mangle)]
                pub unsafe extern "C" fn #drop_fn(handle: u64) {
                    unsafe { rb_abi::handle::drop_handle::<super::#obj_ty>(handle) };
                }
            }
        })
        .collect();

    let fn_exports: Vec<_> = schema
        .functions
        .iter()
        .chain(schema.objects.iter().flat_map(|o| o.methods.iter()))
        .map(|f| {
            if f.is_async {
                gen_async_func_export(f)
            } else {
                gen_sync_func_export(f)
            }
        })
        .collect();

    quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, non_upper_case_globals, clippy::all)]
        mod __rb_ffi {
            use super::*;

            #(#pod_codecs)*
            #(#record_codecs)*
            #(#enum_codecs)*
            #(#callback_proxies)*

            #(#pod_field_consts)*

            static __RB_POD_LAYOUTS: &[rb_abi::PodLayout] = &[
                #(#pod_layout_entries,)*
            ];

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __rb_abi_info(out: *mut rb_abi::AbiInfo) {
                if !out.is_null() {
                    unsafe {
                        *out = rb_abi::AbiInfo {
                            protocol_version: rb_abi::PROTOCOL_VERSION,
                            pod_count: #pod_count,
                            schema_hash: #schema_hash,
                        };
                    }
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __rb_pod_layout(idx: usize, out: *mut rb_abi::PodLayout) -> usize {
                if let Some(layout) = __RB_POD_LAYOUTS.get(idx) {
                    if !out.is_null() {
                        unsafe { *out = *layout };
                    }
                    1
                } else {
                    0
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __rb_free(ptr: *mut u8, len: usize, cap: usize) {
                unsafe { rb_abi::free_buf(ptr, len, cap) };
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn __rb_set_trampoline(fn_ptr: usize) {
                rb_abi::callback::set_trampoline(fn_ptr);
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __rb_cancel_token(handle: u64) {
                unsafe { rb_abi::CancelToken::cancel_raw_handle(handle) };
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __rb_drop_cancel_token(handle: u64) {
                unsafe { rb_abi::CancelToken::drop_raw_handle(handle) };
            }

            #(#object_drops)*
            #(#fn_exports)*
        }
    }
}

fn gen_callback_proxy(cb: &CallbackDef) -> TokenStream2 {
    let trait_ident = format_ident!("{}", cb.name);
    let proxy_ident = format_ident!("__RbCbProxy_{}", cb.name);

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
                        _ => quote!(rb_abi::wire::WireEncode::wire_encode(&#pident, w);),
                    }
                })
                .collect();
            let ret_ty = rust_type_tokens(&m.ret);
            let ret_decode = match &m.ret {
                TypeRef::Unit => quote!(()),
                _ => quote! {
                    rb_abi::callback::decode_resp(&resp, |r| {
                        <#ret_ty as rb_abi::wire::WireDecode>::wire_decode(r)
                    })
                },
            };

            quote! {
                fn #mident(&self, #(#params),*) -> #ret_ty {
                    let req = rb_abi::callback::encode_req(|w| {
                        #(#enc_stmts)*
                    });
                    let resp = rb_abi::callback::invoke_callback(self.cb_id, #mid, &req)
                        .unwrap_or_else(|err| panic!("go callback error: {err}"));
                    #ret_decode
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
                    rb_abi::callback::drop_callback(self.cb_id);
                }
            }
        }

        impl super::#trait_ident for #proxy_ident {
            #(#methods)*
        }
    }
}

fn gen_struct_codec(name: &str, fields: &[FieldDef]) -> TokenStream2 {
    let ty = format_ident!("{name}");
    let field_idents: Vec<_> = fields.iter().map(|f| format_ident!("{}", f.name)).collect();
    quote! {
        impl rb_abi::wire::WireEncode for super::#ty {
            fn wire_encode(&self, w: &mut rb_abi::wire::WireWriter) {
                #(rb_abi::wire::WireEncode::wire_encode(&self.#field_idents, w);)*
            }
        }
        impl rb_abi::wire::WireDecode for super::#ty {
            fn wire_decode(r: &mut rb_abi::wire::WireReader<'_>) -> Result<Self, rb_abi::wire::WireError> {
                Ok(Self {
                    #(#field_idents: rb_abi::wire::WireDecode::wire_decode(r)?,)*
                })
            }
        }
    }
}

fn gen_pod_codec(pod: &PodStruct) -> TokenStream2 {
    gen_struct_codec(&pod.name, &pod.fields)
}

fn gen_record_codec(rec: &RecordStruct) -> TokenStream2 {
    gen_struct_codec(&rec.name, &rec.fields)
}

fn gen_enum_codec(en: &EnumDef) -> TokenStream2 {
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
                        rb_abi::wire::WireEncode::wire_encode(__v0, w);
                    }
                },
                VariantKind::Struct(fields) => {
                    let fidents: Vec<_> =
                        fields.iter().map(|f| format_ident!("{}", f.name)).collect();
                    quote! {
                        Self::#vident { #(#fidents,)* } => {
                            w.write_u32(#disc);
                            #(rb_abi::wire::WireEncode::wire_encode(#fidents, w);)*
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
                VariantKind::Unit => quote! {
                    #disc => Ok(Self::#vident),
                },
                VariantKind::Tuple(_) => quote! {
                    #disc => Ok(Self::#vident(rb_abi::wire::WireDecode::wire_decode(r)?)),
                },
                VariantKind::Struct(fields) => {
                    let fidents: Vec<_> =
                        fields.iter().map(|f| format_ident!("{}", f.name)).collect();
                    quote! {
                        #disc => Ok(Self::#vident {
                            #(#fidents: rb_abi::wire::WireDecode::wire_decode(r)?,)*
                        }),
                    }
                }
            }
        })
        .collect();

    quote! {
        impl rb_abi::wire::WireEncode for super::#ty {
            fn wire_encode(&self, w: &mut rb_abi::wire::WireWriter) {
                match self {
                    #(#enc_arms)*
                }
            }
        }
        impl rb_abi::wire::WireDecode for super::#ty {
            fn wire_decode(r: &mut rb_abi::wire::WireReader<'_>) -> Result<Self, rb_abi::wire::WireError> {
                match r.read_u32()? {
                    #(#dec_arms)*
                    tag => Err(rb_abi::wire::WireError::InvalidEnumTag(tag)),
                }
            }
        }
    }
}

fn gen_pod_layout(pod: &PodStruct) -> (TokenStream2, TokenStream2) {
    let ty = format_ident!("{}", pod.name);
    let fields_const = format_ident!("__RB_POD_FIELDS_{}", pod.name);
    let pod_name = &pod.name;
    let field_entries: Vec<_> = pod
        .fields
        .iter()
        .map(|f| {
            let fname = &f.name;
            let fident = format_ident!("{}", f.name);
            quote! {
                rb_abi::PodFieldLayout::new(#fname, std::mem::offset_of!(super::#ty, #fident))
            }
        })
        .collect();

    let const_def = quote! {
        static #fields_const: &[rb_abi::PodFieldLayout] = &[
            #(#field_entries,)*
        ];
    };
    let layout_entry = quote! {
        rb_abi::PodLayout::new(
            #pod_name,
            std::mem::size_of::<super::#ty>(),
            std::mem::align_of::<super::#ty>(),
            #fields_const,
        )
    };
    (const_def, layout_entry)
}

fn gen_sync_func_export(f: &FuncDef) -> TokenStream2 {
    let sym = format_ident!("{}", f.symbol_name());
    let fn_ident = format_ident!("{}", f.name);

    let mut c_params: Vec<TokenStream2> = Vec::new();
    let mut prep_stmts: Vec<TokenStream2> = Vec::new();
    let mut call_args: Vec<TokenStream2> = Vec::new();

    if f.has_self {
        let owner = format_ident!("{}", f.owner.as_deref().unwrap());
        c_params.push(quote!(__rb_self: usize));
        prep_stmts.push(quote! {
            let __rb_self_ref = unsafe { rb_abi::handle::borrow_handle::<super::#owner>(__rb_self as u64) };
        });
    }

    for (i, p) in f.params.iter().enumerate() {
        let local = format_ident!("__rb_arg_{i}");
        match &p.ty {
            TypeRef::Scalar(k) => {
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                let conv = decode_scalar_from_usize(*k, &raw);
                prep_stmts.push(quote!(let #local = #conv;));
                call_args.push(quote!(#local));
            }
            TypeRef::StrRef => {
                let ptr = format_ident!("__rb_p_{i}_ptr");
                let len = format_ident!("__rb_p_{i}_len");
                c_params.push(quote!(#ptr: usize));
                c_params.push(quote!(#len: usize));
                prep_stmts.push(quote! {
                    let #local: &str = if #len == 0 {
                        ""
                    } else {
                        let bytes = unsafe { std::slice::from_raw_parts(#ptr as *const u8, #len) };
                        std::str::from_utf8(bytes).expect("rustbridge: invalid UTF-8 &str argument")
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::BytesRef => {
                let ptr = format_ident!("__rb_p_{i}_ptr");
                let len = format_ident!("__rb_p_{i}_len");
                c_params.push(quote!(#ptr: usize));
                c_params.push(quote!(#len: usize));
                prep_stmts.push(quote! {
                    let #local: &[u8] = if #len == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(#ptr as *const u8, #len) }
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::BytesMutRef => {
                let ptr = format_ident!("__rb_p_{i}_ptr");
                let len = format_ident!("__rb_p_{i}_len");
                c_params.push(quote!(#ptr: usize));
                c_params.push(quote!(#len: usize));
                prep_stmts.push(quote! {
                    let #local: &mut [u8] = if #len == 0 {
                        &mut []
                    } else {
                        unsafe { std::slice::from_raw_parts_mut(#ptr as *mut u8, #len) }
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::PodSliceRef(pod_name) => {
                let pod_ty = format_ident!("{pod_name}");
                let ptr = format_ident!("__rb_p_{i}_ptr");
                let len = format_ident!("__rb_p_{i}_len");
                c_params.push(quote!(#ptr: usize));
                c_params.push(quote!(#len: usize));
                prep_stmts.push(quote! {
                    let #local: &[super::#pod_ty] = if #len == 0 {
                        &[]
                    } else {
                        unsafe { std::slice::from_raw_parts(#ptr as *const super::#pod_ty, #len) }
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::PodSliceMutRef(pod_name) => {
                let pod_ty = format_ident!("{pod_name}");
                let ptr = format_ident!("__rb_p_{i}_ptr");
                let len = format_ident!("__rb_p_{i}_len");
                c_params.push(quote!(#ptr: usize));
                c_params.push(quote!(#len: usize));
                prep_stmts.push(quote! {
                    let #local: &mut [super::#pod_ty] = if #len == 0 {
                        &mut []
                    } else {
                        unsafe { std::slice::from_raw_parts_mut(#ptr as *mut super::#pod_ty, #len) }
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::ObjectRef(obj_name) => {
                let obj_ty = format_ident!("{obj_name}");
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #local: &super::#obj_ty = unsafe { rb_abi::handle::borrow_handle::<super::#obj_ty>(#raw as u64) };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::CallbackRef(cb_name) => {
                let trait_ty = format_ident!("{cb_name}");
                let proxy_ty = format_ident!("__RbCbProxy_{cb_name}");
                let raw = format_ident!("__rb_p_{i}");
                let proxy_var = format_ident!("__rb_cb_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #proxy_var = #proxy_ty { cb_id: #raw as u64, owned: false };
                    let #local: &dyn super::#trait_ty = &#proxy_var;
                });
                call_args.push(quote!(#local));
            }
            TypeRef::CallbackOwned(cb_name) => {
                let trait_ty = format_ident!("{cb_name}");
                let proxy_ty = format_ident!("__RbCbProxy_{cb_name}");
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #local: Box<dyn super::#trait_ty> = Box::new(#proxy_ty { cb_id: #raw as u64, owned: true });
                });
                call_args.push(quote!(#local));
            }
            TypeRef::CancelToken => unreachable!("CancelToken is invalid on sync fn"),
            _ => {
                call_args.push(quote!(#local));
            }
        }
    }

    if f.has_wire_params() {
        c_params.push(quote!(__rb_wire_ptr: usize));
        c_params.push(quote!(__rb_wire_len: usize));
        prep_stmts.push(quote! {
            let __rb_wire_bytes: &[u8] = if __rb_wire_len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(__rb_wire_ptr as *const u8, __rb_wire_len) }
            };
            let mut __rb_reader = rb_abi::wire::WireReader::new(__rb_wire_bytes);
        });
        for (i, p) in f.params.iter().enumerate() {
            if p.ty.is_wire_param() {
                let local = format_ident!("__rb_arg_{i}");
                let rust_ty = rust_type_tokens(&p.ty);
                prep_stmts.push(quote! {
                    let #local: #rust_ty = rb_abi::wire::WireDecode::wire_decode(&mut __rb_reader)
                        .unwrap_or_else(|e| rb_abi::wire_decode_panic(e));
                });
            }
        }
    }

    let invoke = match (&f.owner, f.has_self) {
        (None, _) => quote!(super::#fn_ident(#(#call_args),*)),
        (Some(_), true) => quote!(__rb_self_ref.#fn_ident(#(#call_args),*)),
        (Some(owner), false) => {
            let owner_ty = format_ident!("{owner}");
            quote!(super::#owner_ty::#fn_ident(#(#call_args),*))
        }
    };

    let (out_buf_ident, body) = match f.return_kind() {
        ReturnKind::Unit => {
            c_params.push(quote!(__rb_out_err: *mut rb_abi::RbBuf));
            (
                quote!(__rb_out_err),
                quote! {
                    #invoke;
                    rb_abi::STATUS_OK
                },
            )
        }
        ReturnKind::Scalar(ty) => {
            c_params.push(quote!(__rb_out_ret: *mut usize));
            c_params.push(quote!(__rb_out_err: *mut rb_abi::RbBuf));
            let encode_ret = encode_scalar_to_usize(ty, quote!(__rb_res));
            (
                quote!(__rb_out_err),
                quote! {
                    let __rb_res = #invoke;
                    if !__rb_out_ret.is_null() {
                        unsafe { *__rb_out_ret = #encode_ret; }
                    }
                    rb_abi::STATUS_OK
                },
            )
        }
        ReturnKind::OwnedBytes => {
            c_params.push(quote!(__rb_out_buf: *mut rb_abi::RbBuf));
            (
                quote!(__rb_out_buf),
                quote! {
                    let __rb_res: rb_abi::OwnedBytes = #invoke;
                    unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_res.into_vec()); }
                    rb_abi::STATUS_OK
                },
            )
        }
        ReturnKind::Wire(_) => {
            c_params.push(quote!(__rb_out_buf: *mut rb_abi::RbBuf));
            (
                quote!(__rb_out_buf),
                quote! {
                    let __rb_res = #invoke;
                    let mut __rb_w = rb_abi::wire::WireWriter::new();
                    rb_abi::wire::WireEncode::wire_encode(&__rb_res, &mut __rb_w);
                    unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_w.into_vec()); }
                    rb_abi::STATUS_OK
                },
            )
        }
        ReturnKind::Result(ok_ty, _) => {
            c_params.push(quote!(__rb_out_buf: *mut rb_abi::RbBuf));
            let ok_arm = match ok_ty {
                TypeRef::Unit => quote! {},
                TypeRef::OwnedBytes => quote! {
                    unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_ok.into_vec()); }
                },
                TypeRef::Object(_) => quote! {
                    let mut __rb_w = rb_abi::wire::WireWriter::new();
                    __rb_w.write_u64(rb_abi::handle::into_handle(__rb_ok));
                    unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_w.into_vec()); }
                },
                _ => quote! {
                    let mut __rb_w = rb_abi::wire::WireWriter::new();
                    rb_abi::wire::WireEncode::wire_encode(&__rb_ok, &mut __rb_w);
                    unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_w.into_vec()); }
                },
            };
            (
                quote!(__rb_out_buf),
                quote! {
                    match #invoke {
                        Ok(__rb_ok) => {
                            #ok_arm
                            rb_abi::STATUS_OK
                        }
                        Err(__rb_err) => {
                            let mut __rb_w = rb_abi::wire::WireWriter::new();
                            rb_abi::wire::WireEncode::wire_encode(&__rb_err, &mut __rb_w);
                            unsafe { rb_abi::write_out_buf(__rb_out_buf, __rb_w.into_vec()); }
                            rb_abi::STATUS_ERR
                        }
                    }
                },
            )
        }
    };

    quote! {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn #sym(#(#c_params),*) -> usize {
            unsafe {
                rb_abi::catch_ffi(#out_buf_ident, || {
                    #(#prep_stmts)*
                    #body
                })
            }
        }
    }
}

fn gen_async_func_export(f: &FuncDef) -> TokenStream2 {
    let sym = format_ident!("{}", f.symbol_name());
    let fn_ident = format_ident!("{}", f.name);

    let mut c_params: Vec<TokenStream2> = Vec::new();
    let mut prep_stmts: Vec<TokenStream2> = Vec::new();
    let mut call_args: Vec<TokenStream2> = Vec::new();

    if f.has_self {
        let owner = format_ident!("{}", f.owner.as_deref().unwrap());
        c_params.push(quote!(__rb_self: usize));
        prep_stmts.push(quote! {
            let __rb_self_arc = unsafe { rb_abi::handle::clone_handle::<super::#owner>(__rb_self as u64) };
        });
    }

    for (i, p) in f.params.iter().enumerate() {
        let local = format_ident!("__rb_arg_{i}");
        match &p.ty {
            TypeRef::Scalar(k) => {
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                let conv = decode_scalar_from_usize(*k, &raw);
                prep_stmts.push(quote!(let #local = #conv;));
                call_args.push(quote!(#local));
            }
            TypeRef::ObjectRef(obj_name) => {
                let obj_ty = format_ident!("{obj_name}");
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #local = unsafe { rb_abi::handle::clone_handle::<super::#obj_ty>(#raw as u64) };
                });
                call_args.push(quote!(&*#local));
            }
            TypeRef::CallbackOwned(cb_name) => {
                let trait_ty = format_ident!("{cb_name}");
                let proxy_ty = format_ident!("__RbCbProxy_{cb_name}");
                let raw = format_ident!("__rb_p_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #local: Box<dyn super::#trait_ty> = Box::new(#proxy_ty { cb_id: #raw as u64, owned: true });
                });
                call_args.push(quote!(#local));
            }
            TypeRef::CancelToken => {
                call_args.push(quote!(__rb_cancel_token));
            }
            _ => {
                call_args.push(quote!(#local));
            }
        }
    }

    if f.has_wire_params() {
        c_params.push(quote!(__rb_wire_ptr: usize));
        c_params.push(quote!(__rb_wire_len: usize));
        prep_stmts.push(quote! {
            let __rb_wire_bytes: &[u8] = if __rb_wire_len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(__rb_wire_ptr as *const u8, __rb_wire_len) }
            };
            let mut __rb_reader = rb_abi::wire::WireReader::new(__rb_wire_bytes);
        });
        for (i, p) in f.params.iter().enumerate() {
            if p.ty.is_wire_param() {
                let local = format_ident!("__rb_arg_{i}");
                let rust_ty = rust_type_tokens(&p.ty);
                prep_stmts.push(quote! {
                    let #local: #rust_ty = rb_abi::wire::WireDecode::wire_decode(&mut __rb_reader)
                        .unwrap_or_else(|e| rb_abi::wire_decode_panic(e));
                });
            }
        }
    }

    c_params.push(quote!(__rb_async_cb_id: usize));
    if f.has_cancel_token() {
        c_params.push(quote!(__rb_out_cancel: *mut u64));
        prep_stmts.push(quote! {
            let __rb_cancel_token = rb_abi::CancelToken::new();
            let __rb_cancel_handle = __rb_cancel_token.clone().into_raw_handle();
            if !__rb_out_cancel.is_null() {
                unsafe { *__rb_out_cancel = __rb_cancel_handle; }
            }
        });
    }
    c_params.push(quote!(__rb_out_err: *mut rb_abi::RbBuf));

    let invoke = match (&f.owner, f.has_self) {
        (None, _) => quote!(super::#fn_ident(#(#call_args),*)),
        (Some(_), true) => quote!(__rb_self_arc.#fn_ident(#(#call_args),*)),
        (Some(owner), false) => {
            let owner_ty = format_ident!("{owner}");
            quote!(super::#owner_ty::#fn_ident(#(#call_args),*))
        }
    };

    let worker_body = encode_async_completion(&f.ret, invoke);

    quote! {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn #sym(#(#c_params),*) -> usize {
            unsafe {
                rb_abi::catch_ffi(__rb_out_err, || {
                    #(#prep_stmts)*
                    let __rb_cb = __rb_async_cb_id as u64;
                    std::thread::spawn(move || {
                        let mut __rb_panic_buf = rb_abi::RbBuf::empty();
                        let __rb_st = unsafe {
                            rb_abi::catch_ffi(&mut __rb_panic_buf, || {
                                #worker_body
                                rb_abi::STATUS_OK
                            })
                        };
                        if __rb_st == rb_abi::STATUS_PANIC {
                            let __rb_msg = if !__rb_panic_buf.ptr.is_null() && __rb_panic_buf.len > 0 {
                                unsafe { std::slice::from_raw_parts(__rb_panic_buf.ptr, __rb_panic_buf.len).to_vec() }
                            } else {
                                b"rust async panic".to_vec()
                            };
                            unsafe { rb_abi::free_buf(__rb_panic_buf.ptr, __rb_panic_buf.len, __rb_panic_buf.cap); }
                            rb_abi::callback::complete_async(__rb_cb, rb_abi::STATUS_PANIC, &__rb_msg);
                        }
                    });
                    rb_abi::STATUS_OK
                })
            }
        }
    }
}

fn encode_async_ok_value(ty: &TypeRef, val: TokenStream2) -> TokenStream2 {
    match ty {
        TypeRef::Unit => quote!(Vec::<u8>::new()),
        TypeRef::OwnedBytes => quote! {{
            let __rb_buf = rb_abi::RbBuf::from_vec(#val.into_vec());
            let mut __rb_w = rb_abi::wire::WireWriter::with_capacity(24);
            __rb_w.write_u64(__rb_buf.ptr as usize as u64);
            __rb_w.write_u64(__rb_buf.len as u64);
            __rb_w.write_u64(__rb_buf.cap as u64);
            __rb_w.into_vec()
        }},
        TypeRef::Object(_) => quote! {{
            let mut __rb_w = rb_abi::wire::WireWriter::with_capacity(8);
            __rb_w.write_u64(rb_abi::handle::into_handle(#val));
            __rb_w.into_vec()
        }},
        _ => quote! {{
            let mut __rb_w = rb_abi::wire::WireWriter::new();
            rb_abi::wire::WireEncode::wire_encode(&#val, &mut __rb_w);
            __rb_w.into_vec()
        }},
    }
}

fn encode_async_completion(ret: &TypeRef, invoke: TokenStream2) -> TokenStream2 {
    match ret {
        TypeRef::Result(ok_ty, _) => {
            let ok_bytes = encode_async_ok_value(ok_ty, quote!(__rb_ok));
            quote! {
                match #invoke {
                    Ok(__rb_ok) => {
                        let __rb_payload = #ok_bytes;
                        rb_abi::callback::complete_async(__rb_cb, rb_abi::STATUS_OK, &__rb_payload);
                    }
                    Err(__rb_err) => {
                        let mut __rb_w = rb_abi::wire::WireWriter::new();
                        rb_abi::wire::WireEncode::wire_encode(&__rb_err, &mut __rb_w);
                        let __rb_payload = __rb_w.into_vec();
                        rb_abi::callback::complete_async(__rb_cb, rb_abi::STATUS_ERR, &__rb_payload);
                    }
                }
            }
        }
        other => {
            let ok_bytes = encode_async_ok_value(other, quote!(__rb_res));
            quote! {
                let __rb_res = #invoke;
                let __rb_payload = #ok_bytes;
                rb_abi::callback::complete_async(__rb_cb, rb_abi::STATUS_OK, &__rb_payload);
            }
        }
    }
}

fn decode_scalar_from_usize(kind: ScalarKind, raw: &syn::Ident) -> TokenStream2 {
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

fn encode_scalar_to_usize(ty: &TypeRef, val: TokenStream2) -> TokenStream2 {
    match ty {
        TypeRef::Scalar(ScalarKind::Bool) => quote!(usize::from(#val)),
        TypeRef::Scalar(ScalarKind::F32) => quote!(#val.to_bits() as usize),
        TypeRef::Scalar(ScalarKind::F64) => quote!(#val.to_bits() as usize),
        TypeRef::Scalar(_) => quote!(#val as usize),
        TypeRef::Object(_) => quote!(rb_abi::handle::into_handle(#val) as usize),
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

fn rust_type_tokens(ty: &TypeRef) -> TokenStream2 {
    match ty {
        TypeRef::Unit => quote!(()),
        TypeRef::Scalar(k) => {
            let id = format_ident!("{}", k.canonical_name());
            quote!(#id)
        }
        TypeRef::String => quote!(String),
        TypeRef::OwnedBytes => quote!(rb_abi::OwnedBytes),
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
        _ => unreachable!("unexpected wire type"),
    }
}
