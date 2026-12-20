use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use scarf_schema::parse::{ScarfAttr, is_scarf_attr, parse_bridge_mod, parse_scarf_attr};
use scarf_schema::{
    CallbackDef, EnumDef, FieldDef, FuncDef, PodStruct, ReturnKind, ScalarKind, Schema, TypeRef,
    VariantKind,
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
    let schema = parse_bridge_mod(item_mod).map_err(|e| {
        if let Some(span) = e.span {
            syn::Error::new(span, e.message)
        } else {
            syn::Error::new_spanned(&item_mod.ident, e.message)
        }
    })?;

    let (_, items) = item_mod
        .content
        .as_mut()
        .ok_or_else(|| syn::Error::new_spanned(&item_mod.ident, "expected inline module"))?;

    // Strip #[scarf(...)] attributes, enforce #[repr(C)] on #[scarf(pod)], and
    // suppress needless_pass_by_value on #[scarf(export)] FFI boundaries.
    for item in items.iter_mut() {
        match item {
            Item::Struct(s) => {
                let is_pod = matches!(parse_scarf_attr(&s.attrs), Ok(Some(ScarfAttr::Pod)));
                strip_scarf_attrs(&mut s.attrs);
                if is_pod && !has_repr_c(&s.attrs) {
                    s.attrs.push(syn::parse_quote!(#[repr(C)]));
                }
            }
            Item::Enum(e) => strip_scarf_attrs(&mut e.attrs),
            Item::Trait(tr) => strip_scarf_attrs(&mut tr.attrs),
            Item::Fn(f) => clean_export_attrs(&mut f.attrs),
            Item::Impl(imp) => {
                for impl_item in &mut imp.items {
                    if let ImplItem::Fn(m) = impl_item {
                        clean_export_attrs(&mut m.attrs);
                    }
                }
            }
            _ => {}
        }
    }

    let ffi_item: Item = syn::parse2(generate_ffi_module(&schema))?;
    items.push(ffi_item);

    Ok(quote!(#item_mod))
}

fn strip_scarf_attrs(attrs: &mut Vec<Attribute>) {
    attrs.retain(|a| !is_scarf_attr(a));
}

fn clean_export_attrs(attrs: &mut Vec<Attribute>) {
    let is_export = matches!(parse_scarf_attr(attrs), Ok(Some(ScarfAttr::Export)));
    strip_scarf_attrs(attrs);
    if is_export {
        attrs.push(syn::parse_quote!(#[allow(clippy::needless_pass_by_value)]));
    }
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

    let struct_codecs: Vec<_> = schema
        .pods
        .iter()
        .map(|p| gen_struct_codec(&p.name, &p.fields))
        .chain(
            schema
                .records
                .iter()
                .map(|r| gen_struct_codec(&r.name, &r.fields)),
        )
        .collect();
    let enum_codecs: Vec<_> = schema.enums.iter().map(gen_enum_codec).collect();
    let callback_proxies: Vec<_> = schema.callbacks.iter().map(gen_callback_proxy).collect();
    let (pod_field_consts, pod_layout_entries): (Vec<_>, Vec<_>) =
        schema.pods.iter().map(gen_pod_layout).unzip();

    let object_drops: Vec<_> = schema
        .objects
        .iter()
        .map(|o| {
            let drop_fn = format_ident!("{}", schema.object_drop_symbol(&o.name));
            let obj_ty = format_ident!("{}", o.name);
            quote! {
                #[unsafe(no_mangle)]
                pub unsafe extern "C" fn #drop_fn(handle: u64) {
                    unsafe { ::scarf::__private::handle::drop_handle::<super::#obj_ty>(handle) };
                }
            }
        })
        .collect();

    let fn_exports: Vec<_> = schema
        .all_functions()
        .map(|f| gen_func_export(schema, f))
        .collect();

    let sym_abi_info = format_ident!("{}", schema.runtime_symbol("abi_info"));
    let sym_pod_layout = format_ident!("{}", schema.runtime_symbol("pod_layout"));
    let sym_free = format_ident!("{}", schema.runtime_symbol("free"));
    let sym_set_trampoline = format_ident!("{}", schema.runtime_symbol("set_trampoline"));
    let sym_future_poll = format_ident!("{}", schema.runtime_symbol("future_poll"));
    let sym_future_drop = format_ident!("{}", schema.runtime_symbol("future_drop"));
    let sym_lookup = format_ident!("{}", schema.runtime_symbol("lookup"));

    let mut lookup_arms: Vec<TokenStream2> = Vec::new();
    for suffix in [
        "abi_info",
        "pod_layout",
        "free",
        "set_trampoline",
        "future_poll",
        "future_drop",
    ] {
        let name = schema.runtime_symbol(suffix);
        let name_bytes = syn::LitByteStr::new(name.as_bytes(), proc_macro2::Span::call_site());
        let ident = format_ident!("{name}");
        lookup_arms.push(quote!(#name_bytes => #ident as *const () as usize,));
    }
    for o in &schema.objects {
        let name = schema.object_drop_symbol(&o.name);
        let name_bytes = syn::LitByteStr::new(name.as_bytes(), proc_macro2::Span::call_site());
        let ident = format_ident!("{name}");
        lookup_arms.push(quote!(#name_bytes => #ident as *const () as usize,));
    }
    for f in schema.all_functions() {
        let name = schema.func_symbol(f);
        let name_bytes = syn::LitByteStr::new(name.as_bytes(), proc_macro2::Span::call_site());
        let ident = format_ident!("{name}");
        lookup_arms.push(quote!(#name_bytes => #ident as *const () as usize,));
    }

    quote! {
        #[doc(hidden)]
        #[allow(non_snake_case, non_upper_case_globals, clippy::all)]
        mod __scarf_ffi {
            use super::*;

            #(#struct_codecs)*
            #(#enum_codecs)*
            #(#callback_proxies)*

            #(#pod_field_consts)*

            static __SCARF_POD_LAYOUTS: &[::scarf::__private::PodLayout] = &[
                #(#pod_layout_entries,)*
            ];

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_abi_info(out: *mut ::scarf::__private::AbiInfo) {
                if !out.is_null() {
                    unsafe {
                        *out = ::scarf::__private::AbiInfo {
                            protocol_version: ::scarf::__private::PROTOCOL_VERSION,
                            pod_count: #pod_count,
                            schema_hash: #schema_hash,
                        };
                    }
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_pod_layout(
                idx: usize,
                out: *mut ::scarf::__private::PodLayout,
            ) -> usize {
                if let Some(layout) = __SCARF_POD_LAYOUTS.get(idx) {
                    if !out.is_null() {
                        unsafe { *out = *layout };
                    }
                    1
                } else {
                    0
                }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_free(ptr: *mut u8, len: usize, cap: usize) {
                unsafe { ::scarf::__private::free_buf(ptr, len, cap) };
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn #sym_set_trampoline(fn_ptr: usize) {
                ::scarf::__private::callback::set_trampoline(fn_ptr);
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_future_poll(
                handle: usize,
                wake_cb_id: u64,
                out_buf: *mut ::scarf::__private::ScarfBuf,
            ) -> usize {
                unsafe { ::scarf::__private::future::poll_future_handle(handle, wake_cb_id, out_buf) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_future_drop(handle: usize) {
                unsafe { ::scarf::__private::future::drop_future_handle(handle) };
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn #sym_lookup(name_ptr: *const u8, name_len: usize) -> usize {
                if name_ptr.is_null() {
                    return 0;
                }
                let name = unsafe { ::core::slice::from_raw_parts(name_ptr, name_len) };
                match name {
                    #(#lookup_arms)*
                    _ => 0,
                }
            }

            #(#object_drops)*
            #(#fn_exports)*
        }
    }
}

fn gen_callback_proxy(cb: &CallbackDef) -> TokenStream2 {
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

fn gen_struct_codec(name: &str, fields: &[FieldDef]) -> TokenStream2 {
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

fn gen_pod_layout(pod: &PodStruct) -> (TokenStream2, TokenStream2) {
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

struct PreparedCall {
    c_params: Vec<TokenStream2>,
    prep_stmts: Vec<TokenStream2>,
    invoke: TokenStream2,
}

fn prepare_call(f: &FuncDef) -> PreparedCall {
    let fn_ident = format_ident!("{}", f.name);
    let mut c_params = Vec::new();
    let mut prep_stmts = Vec::new();
    let mut call_args = Vec::new();

    if f.has_self {
        let owner = format_ident!("{}", f.owner.as_deref().unwrap());
        c_params.push(quote!(__scarf_self: usize));
        if f.is_async {
            prep_stmts.push(quote! {
                let __scarf_self_val = unsafe { ::scarf::__private::handle::clone_handle::<super::#owner>(__scarf_self as u64) };
            });
        } else {
            prep_stmts.push(quote! {
                let __scarf_self_val = unsafe { ::scarf::__private::handle::borrow_handle::<super::#owner>(__scarf_self as u64) };
            });
        }
    }

    for (i, p) in f.params.iter().enumerate() {
        let local = format_ident!("__scarf_arg_{i}");
        match &p.ty {
            TypeRef::Scalar(k) => {
                let raw = format_ident!("__scarf_p_{i}");
                c_params.push(quote!(#raw: usize));
                let conv = decode_scalar_from_usize(*k, &raw);
                prep_stmts.push(quote!(let #local = #conv;));
                call_args.push(quote!(#local));
            }
            TypeRef::StrRef => {
                let (ptr, len) = push_slice_params(&mut c_params, i);
                prep_stmts.push(quote! {
                    let #local: &str = if #len == 0 {
                        ""
                    } else {
                        let bytes = unsafe { std::slice::from_raw_parts(#ptr as *const u8, #len) };
                        std::str::from_utf8(bytes).expect("scarf: invalid UTF-8 &str argument")
                    };
                });
                call_args.push(quote!(#local));
            }
            TypeRef::BytesRef => {
                let (ptr, len) = push_slice_params(&mut c_params, i);
                prep_stmts.push(slice_ref_stmt(&local, &quote!(u8), &ptr, &len, false));
                call_args.push(quote!(#local));
            }
            TypeRef::BytesMutRef => {
                let (ptr, len) = push_slice_params(&mut c_params, i);
                prep_stmts.push(slice_ref_stmt(&local, &quote!(u8), &ptr, &len, true));
                call_args.push(quote!(#local));
            }
            TypeRef::PodSliceRef(pod_name) => {
                let pod_ty = format_ident!("{pod_name}");
                let (ptr, len) = push_slice_params(&mut c_params, i);
                prep_stmts.push(slice_ref_stmt(
                    &local,
                    &quote!(super::#pod_ty),
                    &ptr,
                    &len,
                    false,
                ));
                call_args.push(quote!(#local));
            }
            TypeRef::PodSliceMutRef(pod_name) => {
                let pod_ty = format_ident!("{pod_name}");
                let (ptr, len) = push_slice_params(&mut c_params, i);
                prep_stmts.push(slice_ref_stmt(
                    &local,
                    &quote!(super::#pod_ty),
                    &ptr,
                    &len,
                    true,
                ));
                call_args.push(quote!(#local));
            }
            TypeRef::ObjectRef(obj_name) => {
                let obj_ty = format_ident!("{obj_name}");
                let raw = format_ident!("__scarf_p_{i}");
                c_params.push(quote!(#raw: usize));
                if f.is_async {
                    prep_stmts.push(quote! {
                        let #local = unsafe { ::scarf::__private::handle::clone_handle::<super::#obj_ty>(#raw as u64) };
                    });
                    call_args.push(quote!(&*#local));
                } else {
                    prep_stmts.push(quote! {
                        let #local: &super::#obj_ty = unsafe { ::scarf::__private::handle::borrow_handle::<super::#obj_ty>(#raw as u64) };
                    });
                    call_args.push(quote!(#local));
                }
            }
            TypeRef::CallbackRef(cb_name) => {
                let trait_ty = format_ident!("{cb_name}");
                let proxy_ty = format_ident!("__ScarfCbProxy_{cb_name}");
                let raw = format_ident!("__scarf_p_{i}");
                let proxy_var = format_ident!("__scarf_cb_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #proxy_var = #proxy_ty { cb_id: #raw as u64, owned: false };
                    let #local: &dyn super::#trait_ty = &#proxy_var;
                });
                call_args.push(quote!(#local));
            }
            TypeRef::CallbackOwned(cb_name) => {
                let trait_ty = format_ident!("{cb_name}");
                let proxy_ty = format_ident!("__ScarfCbProxy_{cb_name}");
                let raw = format_ident!("__scarf_p_{i}");
                c_params.push(quote!(#raw: usize));
                prep_stmts.push(quote! {
                    let #local: Box<dyn super::#trait_ty> = Box::new(#proxy_ty { cb_id: #raw as u64, owned: true });
                });
                call_args.push(quote!(#local));
            }
            _ => call_args.push(quote!(#local)),
        }
    }

    if f.has_wire_params() {
        c_params.push(quote!(__scarf_wire_ptr: usize));
        c_params.push(quote!(__scarf_wire_len: usize));
        prep_stmts.push(quote! {
            let __scarf_wire_bytes: &[u8] = if __scarf_wire_len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(__scarf_wire_ptr as *const u8, __scarf_wire_len) }
            };
            let mut __scarf_reader = ::scarf::__private::wire::WireReader::new(__scarf_wire_bytes);
        });
        for (i, p) in f.params.iter().enumerate() {
            if p.ty.is_wire_param() {
                let local = format_ident!("__scarf_arg_{i}");
                let rust_ty = rust_type_tokens(&p.ty);
                prep_stmts.push(quote! {
                    let #local: #rust_ty = ::scarf::__private::wire::WireDecode::wire_decode(&mut __scarf_reader)
                        .unwrap_or_else(|e| ::scarf::__private::wire_decode_panic(e));
                });
            }
        }
    }

    let invoke = match (&f.owner, f.has_self) {
        (None, _) => quote!(super::#fn_ident(#(#call_args),*)),
        (Some(_), true) => quote!(__scarf_self_val.#fn_ident(#(#call_args),*)),
        (Some(owner), false) => {
            let owner_ty = format_ident!("{owner}");
            quote!(super::#owner_ty::#fn_ident(#(#call_args),*))
        }
    };

    PreparedCall {
        c_params,
        prep_stmts,
        invoke,
    }
}

fn push_slice_params(c_params: &mut Vec<TokenStream2>, i: usize) -> (syn::Ident, syn::Ident) {
    let ptr = format_ident!("__scarf_p_{i}_ptr");
    let len = format_ident!("__scarf_p_{i}_len");
    c_params.push(quote!(#ptr: usize));
    c_params.push(quote!(#len: usize));
    (ptr, len)
}

fn slice_ref_stmt(
    local: &syn::Ident,
    elem_ty: &TokenStream2,
    ptr: &syn::Ident,
    len: &syn::Ident,
    is_mut: bool,
) -> TokenStream2 {
    if is_mut {
        quote! {
            let #local: &mut [#elem_ty] = if #len == 0 {
                &mut []
            } else {
                unsafe { std::slice::from_raw_parts_mut(#ptr as *mut #elem_ty, #len) }
            };
        }
    } else {
        quote! {
            let #local: &[#elem_ty] = if #len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(#ptr as *const #elem_ty, #len) }
            };
        }
    }
}

fn encode_wire_vec(val: &TokenStream2) -> TokenStream2 {
    quote! {{
        let mut __scarf_w = ::scarf::__private::wire::WireWriter::new();
        ::scarf::__private::wire::WireEncode::wire_encode(&#val, &mut __scarf_w);
        __scarf_w.into_vec()
    }}
}

fn gen_func_export(schema: &Schema, f: &FuncDef) -> TokenStream2 {
    let sym = format_ident!("{}", schema.func_symbol(f));
    let mut prep = prepare_call(f);

    if f.is_async || f.is_stream() {
        return finish_handle_export(f, &sym, &mut prep);
    }

    let invoke = &prep.invoke;
    let (out_buf_ident, body) = match f.return_kind() {
        ReturnKind::Unit => {
            prep.c_params
                .push(quote!(__scarf_out_err: *mut ::scarf::__private::ScarfBuf));
            (
                quote!(__scarf_out_err),
                quote! {
                    #invoke;
                    ::scarf::__private::STATUS_OK
                },
            )
        }
        ReturnKind::Scalar(ty) => {
            prep.c_params.push(quote!(__scarf_out_ret: *mut usize));
            prep.c_params
                .push(quote!(__scarf_out_err: *mut ::scarf::__private::ScarfBuf));
            let encode_ret = encode_scalar_to_usize(ty, &quote!(__scarf_res));
            (
                quote!(__scarf_out_err),
                quote! {
                    let __scarf_res = #invoke;
                    if !__scarf_out_ret.is_null() {
                        unsafe { *__scarf_out_ret = #encode_ret; }
                    }
                    ::scarf::__private::STATUS_OK
                },
            )
        }
        ReturnKind::OwnedBytes => {
            prep.c_params
                .push(quote!(__scarf_out_buf: *mut ::scarf::__private::ScarfBuf));
            (
                quote!(__scarf_out_buf),
                quote! {
                    let __scarf_res: ::scarf::OwnedBytes = #invoke;
                    unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, __scarf_res.into_vec()); }
                    ::scarf::__private::STATUS_OK
                },
            )
        }
        ReturnKind::Wire(_) => {
            prep.c_params
                .push(quote!(__scarf_out_buf: *mut ::scarf::__private::ScarfBuf));
            let encoded = encode_wire_vec(&quote!(__scarf_res));
            (
                quote!(__scarf_out_buf),
                quote! {
                    let __scarf_res = #invoke;
                    unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, #encoded); }
                    ::scarf::__private::STATUS_OK
                },
            )
        }
        ReturnKind::Result(ok_ty, _) => {
            prep.c_params
                .push(quote!(__scarf_out_buf: *mut ::scarf::__private::ScarfBuf));
            let ok_arm = match ok_ty {
                TypeRef::Unit => quote! {},
                TypeRef::OwnedBytes => quote! {
                    unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, __scarf_ok.into_vec()); }
                },
                TypeRef::Object(_) => quote! {
                    let __scarf_bytes = ::scarf::__private::handle::into_handle(__scarf_ok).to_le_bytes().to_vec();
                    unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, __scarf_bytes); }
                },
                _ => {
                    let encoded = encode_wire_vec(&quote!(__scarf_ok));
                    quote! {
                        unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, #encoded); }
                    }
                }
            };
            let err_encoded = encode_wire_vec(&quote!(__scarf_err));
            (
                quote!(__scarf_out_buf),
                quote! {
                    match #invoke {
                        Ok(__scarf_ok) => {
                            #ok_arm
                            ::scarf::__private::STATUS_OK
                        }
                        Err(__scarf_err) => {
                            unsafe { ::scarf::__private::write_out_buf(__scarf_out_buf, #err_encoded); }
                            ::scarf::__private::STATUS_ERR
                        }
                    }
                },
            )
        }
    };

    let c_params = &prep.c_params;
    let prep_stmts = &prep.prep_stmts;
    quote! {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn #sym(#(#c_params),*) -> usize {
            unsafe {
                ::scarf::__private::catch_ffi(#out_buf_ident, || {
                    #(#prep_stmts)*
                    #body
                })
            }
        }
    }
}

fn finish_handle_export(f: &FuncDef, sym: &syn::Ident, prep: &mut PreparedCall) -> TokenStream2 {
    prep.c_params.push(quote!(__scarf_out_handle: *mut usize));
    prep.c_params
        .push(quote!(__scarf_out_err: *mut ::scarf::__private::ScarfBuf));

    let invoke = &prep.invoke;
    let create_handle = if f.is_async {
        let encoded = encode_future_result(&f.ret, &quote!(__scarf_res));
        quote! {
            let __scarf_fut = async move {
                let __scarf_res = #invoke.await;
                #encoded
            };
            ::scarf::__private::future::into_future_handle(__scarf_fut)
        }
    } else {
        match &f.ret {
            TypeRef::Iter(item_ty) => {
                let encode_item = encode_future_result(item_ty, &quote!(__scarf_item));
                quote! {
                    let __scarf_iter = #invoke;
                    ::scarf::__private::future::into_iter_handle(__scarf_iter, |__scarf_item| {
                        #encode_item
                    })
                }
            }
            TypeRef::Stream(item_ty) => {
                let encode_item = encode_future_result(item_ty, &quote!(__scarf_item));
                quote! {
                    let __scarf_stream = ::scarf::__private::future::with_runtime(|| #invoke);
                    ::scarf::__private::future::into_stream_handle(__scarf_stream, |__scarf_item| {
                        #encode_item
                    })
                }
            }
            _ => unreachable!("finish_handle_export called on non-async/non-stream function"),
        }
    };

    let c_params = &prep.c_params;
    let prep_stmts = &prep.prep_stmts;

    quote! {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn #sym(#(#c_params),*) -> usize {
            unsafe {
                ::scarf::__private::catch_ffi(__scarf_out_err, || {
                    #(#prep_stmts)*
                    let __scarf_handle = { #create_handle };
                    if !__scarf_out_handle.is_null() {
                        unsafe { *__scarf_out_handle = __scarf_handle; }
                    }
                    ::scarf::__private::STATUS_OK
                })
            }
        }
    }
}

fn encode_async_ok_value(ty: &TypeRef, val: &TokenStream2) -> TokenStream2 {
    match ty {
        TypeRef::Unit => quote!(Vec::<u8>::new()),
        TypeRef::OwnedBytes => quote!(#val.into_vec()),
        TypeRef::Object(_) => {
            quote!(::scarf::__private::handle::into_handle(#val).to_le_bytes().to_vec())
        }
        _ => encode_wire_vec(val),
    }
}

fn encode_future_result(ty: &TypeRef, val: &TokenStream2) -> TokenStream2 {
    match ty {
        TypeRef::Result(ok_ty, _) => {
            let ok_bytes = encode_async_ok_value(ok_ty, &quote!(__scarf_ok));
            let err_bytes = encode_wire_vec(&quote!(__scarf_err));
            quote! {
                match #val {
                    Ok(__scarf_ok) => ::scarf::__private::future::FutureResult::ok(#ok_bytes),
                    Err(__scarf_err) => ::scarf::__private::future::FutureResult::err(#err_bytes),
                }
            }
        }
        other => {
            let ok_bytes = encode_async_ok_value(other, val);
            quote!(::scarf::__private::future::FutureResult::ok(#ok_bytes))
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

fn encode_scalar_to_usize(ty: &TypeRef, val: &TokenStream2) -> TokenStream2 {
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

fn rust_type_tokens(ty: &TypeRef) -> TokenStream2 {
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
