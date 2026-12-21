use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use scarf_schema::{FuncDef, ReturnKind, Schema, TypeRef};

use crate::codecs::{
    decode_scalar_from_usize, encode_scalar_to_usize, encode_wire_vec, rust_type_tokens,
};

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

pub fn gen_func_export(schema: &Schema, f: &FuncDef) -> TokenStream2 {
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
