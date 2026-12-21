mod codecs;
mod export;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use scarf_schema::Schema;
use scarf_schema::parse::{ScarfAttr, is_scarf_attr, parse_bridge_mod, parse_scarf_attr};
use syn::{Attribute, ImplItem, Item, ItemMod, parse_macro_input};

use self::codecs::{gen_callback_proxy, gen_enum_codec, gen_pod_layout, gen_struct_codec};
use self::export::gen_func_export;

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
