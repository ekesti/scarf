use std::collections::BTreeSet;

use syn::{
    Attribute, Fields, FnArg, GenericArgument, ImplItem, Item, ItemEnum, ItemFn, ItemImpl, ItemMod,
    ItemStruct, ItemTrait, Pat, PathArguments, ReturnType, TraitItem, Type, TypeParamBound,
};

use crate::{
    CallbackDef, CallbackMethodDef, EnumDef, FieldDef, FuncDef, ObjectDef, ParamDef, PodStruct,
    RecordStruct, ScalarKind, Schema, SchemaError, TypeRef, VariantDef, VariantKind, validate,
};

pub const HELPER_ATTRS: &[&str] = &[
    "rb_pod",
    "rb_record",
    "rb_enum",
    "rb_object",
    "rb_callback",
    "rb_export",
];

pub fn has_attr(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|a| a.path().is_ident(name))
}

pub fn export_attr_is_async(attrs: &[Attribute]) -> Result<Option<bool>, SchemaError> {
    for a in attrs {
        if !a.path().is_ident("rb_export") {
            continue;
        }
        match &a.meta {
            syn::Meta::Path(_) => return Ok(Some(false)),
            syn::Meta::List(list) => {
                let s = list.tokens.to_string();
                if s.trim() == "async" {
                    return Ok(Some(true));
                }
                return Err(SchemaError::new(format!(
                    "unsupported #[rb_export({s})] option (expected `async`)"
                )));
            }
            syn::Meta::NameValue(_) => {
                return Err(SchemaError::new("unsupported #[rb_export = ...] form"));
            }
        }
    }
    Ok(None)
}

pub fn is_bridge_attr(attr: &Attribute) -> bool {
    attr.path()
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "bridge")
}

/// Parses a Rust source file containing a `#[...::bridge] pub mod ... { ... }` item.
pub fn parse_source_file(src: &str) -> Result<Schema, SchemaError> {
    let file =
        syn::parse_file(src).map_err(|e| SchemaError::new(format!("parse rust file: {e}")))?;
    let mut found = None;
    for item in file.items {
        if let Item::Mod(m) = item
            && m.attrs.iter().any(is_bridge_attr)
        {
            if found.is_some() {
                return Err(SchemaError::new(
                    "multiple #[bridge] modules in one file are not supported",
                ));
            }
            found = Some(m);
        }
    }
    let item_mod =
        found.ok_or_else(|| SchemaError::new("no #[bridge] module found in Rust source file"))?;
    parse_bridge_mod(&item_mod)
}

/// Parses an inline `mod` block annotated with `#[rb_macros::bridge]`.
pub fn parse_bridge_mod(item_mod: &ItemMod) -> Result<Schema, SchemaError> {
    let (_, items) = item_mod.content.as_ref().ok_or_else(|| {
        SchemaError::new("#[bridge] must be applied to an inline module `mod name { ... }`")
    })?;

    let mut type_ctx = TypeContext::default();
    for item in items {
        match item {
            Item::Struct(s) => {
                let name = s.ident.to_string();
                if has_attr(&s.attrs, "rb_pod") {
                    type_ctx.pods.insert(name);
                } else if has_attr(&s.attrs, "rb_record") {
                    type_ctx.records.insert(name);
                } else if has_attr(&s.attrs, "rb_object") {
                    type_ctx.objects.insert(name);
                }
            }
            Item::Enum(e) if has_attr(&e.attrs, "rb_enum") => {
                type_ctx.enums.insert(e.ident.to_string());
            }
            Item::Trait(tr) if has_attr(&tr.attrs, "rb_callback") => {
                type_ctx.callbacks.insert(tr.ident.to_string());
            }
            _ => {}
        }
    }

    let mut pods = Vec::new();
    let mut records = Vec::new();
    let mut enums = Vec::new();
    let mut objects = Vec::new();
    let mut callbacks = Vec::new();
    let mut functions = Vec::new();

    for item in items {
        match item {
            Item::Struct(s) => {
                if has_attr(&s.attrs, "rb_pod") {
                    pods.push(parse_pod_struct(s, &type_ctx)?);
                } else if has_attr(&s.attrs, "rb_record") {
                    records.push(parse_record_struct(s, &type_ctx)?);
                } else if has_attr(&s.attrs, "rb_object") {
                    objects.push(ObjectDef {
                        name: s.ident.to_string(),
                        methods: Vec::new(),
                    });
                }
            }
            Item::Enum(e) if has_attr(&e.attrs, "rb_enum") => {
                enums.push(parse_enum(e, &type_ctx)?);
            }
            Item::Trait(tr) if has_attr(&tr.attrs, "rb_callback") => {
                callbacks.push(parse_callback_trait(tr, &type_ctx)?);
            }
            Item::Fn(f) => {
                if let Some(is_async) = export_attr_is_async(&f.attrs)? {
                    functions.push(parse_fn(f, None, is_async, &type_ctx)?);
                }
            }
            Item::Impl(imp) => {
                parse_impl(imp, &mut objects, &type_ctx)?;
            }
            _ => {}
        }
    }

    let schema = Schema {
        module_name: item_mod.ident.to_string(),
        pods,
        records,
        enums,
        objects,
        callbacks,
        functions,
    };
    validate(&schema)?;
    Ok(schema)
}

#[derive(Default)]
struct TypeContext {
    pods: BTreeSet<String>,
    records: BTreeSet<String>,
    enums: BTreeSet<String>,
    objects: BTreeSet<String>,
    callbacks: BTreeSet<String>,
}

fn parse_named_fields(
    fields: &Fields,
    ctx: &TypeContext,
    owner: &str,
) -> Result<Vec<FieldDef>, SchemaError> {
    let Fields::Named(named) = fields else {
        return Err(SchemaError::new(format!("{owner} must use named fields")));
    };
    let mut out = Vec::with_capacity(named.named.len());
    for f in &named.named {
        let name = f
            .ident
            .as_ref()
            .ok_or_else(|| SchemaError::new(format!("unnamed field in {owner}")))?
            .to_string();
        let ty = parse_type(&f.ty, None, ctx)?;
        out.push(FieldDef { name, ty });
    }
    Ok(out)
}

fn parse_pod_struct(s: &ItemStruct, ctx: &TypeContext) -> Result<PodStruct, SchemaError> {
    let name = s.ident.to_string();
    let fields = parse_named_fields(&s.fields, ctx, &format!("#[rb_pod] struct {name}"))?;
    Ok(PodStruct { name, fields })
}

fn parse_record_struct(s: &ItemStruct, ctx: &TypeContext) -> Result<RecordStruct, SchemaError> {
    let name = s.ident.to_string();
    let fields = parse_named_fields(&s.fields, ctx, &format!("#[rb_record] struct {name}"))?;
    Ok(RecordStruct { name, fields })
}

fn parse_enum(e: &ItemEnum, ctx: &TypeContext) -> Result<EnumDef, SchemaError> {
    let name = e.ident.to_string();
    let mut variants = Vec::with_capacity(e.variants.len());
    for v in &e.variants {
        let vname = v.ident.to_string();
        let kind = match &v.fields {
            Fields::Unit => VariantKind::Unit,
            Fields::Unnamed(u) => {
                if u.unnamed.len() != 1 {
                    return Err(SchemaError::new(format!(
                        "#[rb_enum] {name}::{vname} tuple variant must have exactly 1 field"
                    )));
                }
                let ty = parse_type(&u.unnamed[0].ty, None, ctx)?;
                VariantKind::Tuple(ty)
            }
            Fields::Named(_) => {
                let fields =
                    parse_named_fields(&v.fields, ctx, &format!("#[rb_enum] {name}::{vname}"))?;
                VariantKind::Struct(fields)
            }
        };
        variants.push(VariantDef { name: vname, kind });
    }
    Ok(EnumDef { name, variants })
}

fn parse_callback_trait(tr: &ItemTrait, ctx: &TypeContext) -> Result<CallbackDef, SchemaError> {
    let name = tr.ident.to_string();
    let mut methods = Vec::new();
    for item in &tr.items {
        let TraitItem::Fn(m) = item else {
            return Err(SchemaError::new(format!(
                "#[rb_callback] trait {name} may only contain methods"
            )));
        };
        if m.sig.asyncness.is_some() {
            return Err(SchemaError::new(format!(
                "#[rb_callback] method {name}::{} cannot be async",
                m.sig.ident
            )));
        }
        let mut saw_self = false;
        let mut params = Vec::new();
        for input in &m.sig.inputs {
            match input {
                FnArg::Receiver(r) => {
                    if r.reference.is_none() || r.mutability.is_some() {
                        return Err(SchemaError::new(format!(
                            "#[rb_callback] method {name}::{} must take `&self`",
                            m.sig.ident
                        )));
                    }
                    saw_self = true;
                }
                FnArg::Typed(pt) => {
                    let pname = match pt.pat.as_ref() {
                        Pat::Ident(pi) => pi.ident.to_string(),
                        _ => {
                            return Err(SchemaError::new(format!(
                                "parameter in {name}::{} must be a simple identifier",
                                m.sig.ident
                            )));
                        }
                    };
                    let ty = parse_type(&pt.ty, None, ctx)?;
                    params.push(ParamDef { name: pname, ty });
                }
            }
        }
        if !saw_self {
            return Err(SchemaError::new(format!(
                "#[rb_callback] method {name}::{} must take `&self`",
                m.sig.ident
            )));
        }
        let ret = match &m.sig.output {
            ReturnType::Default => TypeRef::Unit,
            ReturnType::Type(_, ty) => parse_type(ty, None, ctx)?,
        };
        methods.push(CallbackMethodDef {
            name: m.sig.ident.to_string(),
            params,
            ret,
        });
    }
    Ok(CallbackDef { name, methods })
}

fn parse_impl(
    imp: &ItemImpl,
    objects: &mut [ObjectDef],
    ctx: &TypeContext,
) -> Result<(), SchemaError> {
    if imp.trait_.is_some() {
        return Ok(());
    }
    let Type::Path(tp) = imp.self_ty.as_ref() else {
        return Ok(());
    };
    let Some(seg) = tp.path.segments.last() else {
        return Ok(());
    };
    let owner_name = seg.ident.to_string();
    let Some(obj) = objects.iter_mut().find(|o| o.name == owner_name) else {
        return Ok(());
    };

    for item in &imp.items {
        if let ImplItem::Fn(m) = item
            && let Some(is_async) = export_attr_is_async(&m.attrs)?
        {
            let func = parse_sig(&m.sig, Some(&owner_name), is_async, ctx)?;
            obj.methods.push(func);
        }
    }
    Ok(())
}

fn parse_fn(
    f: &ItemFn,
    owner: Option<&str>,
    is_async: bool,
    ctx: &TypeContext,
) -> Result<FuncDef, SchemaError> {
    parse_sig(&f.sig, owner, is_async, ctx)
}

fn parse_sig(
    sig: &syn::Signature,
    owner: Option<&str>,
    is_async: bool,
    ctx: &TypeContext,
) -> Result<FuncDef, SchemaError> {
    if sig.asyncness.is_some() {
        return Err(SchemaError::new(format!(
            "use #[rb_export(async)] on a regular fn `{}` (background worker execution) instead of `async fn`",
            sig.ident
        )));
    }
    let mut has_self = false;
    let mut params = Vec::new();
    for input in &sig.inputs {
        match input {
            FnArg::Receiver(r) => {
                if owner.is_none() {
                    return Err(SchemaError::new("free function cannot take self"));
                }
                if r.reference.is_none() || r.mutability.is_some() {
                    return Err(SchemaError::new(format!(
                        "#[rb_object] method {} must take `&self` (interior mutability for mutation)",
                        sig.ident
                    )));
                }
                has_self = true;
            }
            FnArg::Typed(pt) => {
                let name = match pt.pat.as_ref() {
                    Pat::Ident(pi) => pi.ident.to_string(),
                    _ => {
                        return Err(SchemaError::new(format!(
                            "parameter in {} must be a simple identifier",
                            sig.ident
                        )));
                    }
                };
                let ty = parse_type(&pt.ty, owner, ctx)?;
                params.push(ParamDef { name, ty });
            }
        }
    }

    let ret = match &sig.output {
        ReturnType::Default => TypeRef::Unit,
        ReturnType::Type(_, ty) => parse_type(ty, owner, ctx)?,
    };

    Ok(FuncDef {
        owner: owner.map(str::to_string),
        name: sig.ident.to_string(),
        has_self,
        is_async,
        params,
        ret,
    })
}

fn parse_type(
    ty: &Type,
    self_type: Option<&str>,
    ctx: &TypeContext,
) -> Result<TypeRef, SchemaError> {
    match ty {
        Type::Tuple(t) if t.elems.is_empty() => Ok(TypeRef::Unit),
        Type::Reference(r) => {
            let is_mut = r.mutability.is_some();
            match r.elem.as_ref() {
                Type::Path(tp) => {
                    let ident = last_ident(&tp.path)?;
                    if ident == "str" && !is_mut {
                        return Ok(TypeRef::StrRef);
                    }
                    let resolved = if ident == "Self" {
                        self_type.ok_or_else(|| SchemaError::new("unexpected &Self"))?
                    } else {
                        ident.as_str()
                    };
                    if !is_mut && ctx.objects.contains(resolved) {
                        return Ok(TypeRef::ObjectRef(resolved.to_string()));
                    }
                    Err(SchemaError::new(format!(
                        "unsupported reference type &{}{ident}",
                        if is_mut { "mut " } else { "" }
                    )))
                }
                Type::TraitObject(to) if !is_mut => {
                    let trait_name = parse_trait_object_name(to)?;
                    if ctx.callbacks.contains(&trait_name) {
                        Ok(TypeRef::CallbackRef(trait_name))
                    } else {
                        Err(SchemaError::new(format!(
                            "unknown #[rb_callback] trait `{trait_name}`"
                        )))
                    }
                }
                Type::Slice(sl) => {
                    let inner = parse_type(&sl.elem, self_type, ctx)?;
                    match inner {
                        TypeRef::Scalar(ScalarKind::U8) => Ok(if is_mut {
                            TypeRef::BytesMutRef
                        } else {
                            TypeRef::BytesRef
                        }),
                        TypeRef::Pod(name) => Ok(if is_mut {
                            TypeRef::PodSliceMutRef(name)
                        } else {
                            TypeRef::PodSliceRef(name)
                        }),
                        other => Err(SchemaError::new(format!(
                            "slice reference only supports u8 or #[rb_pod], found {}",
                            other.canonical_name()
                        ))),
                    }
                }
                _ => Err(SchemaError::new("unsupported reference type in bridge")),
            }
        }
        Type::Path(tp) => {
            let seg = tp
                .path
                .segments
                .last()
                .ok_or_else(|| SchemaError::new("empty type path"))?;
            let name = seg.ident.to_string();
            match name.as_str() {
                "bool" => Ok(TypeRef::Scalar(ScalarKind::Bool)),
                "i8" => Ok(TypeRef::Scalar(ScalarKind::I8)),
                "u8" => Ok(TypeRef::Scalar(ScalarKind::U8)),
                "i16" => Ok(TypeRef::Scalar(ScalarKind::I16)),
                "u16" => Ok(TypeRef::Scalar(ScalarKind::U16)),
                "i32" => Ok(TypeRef::Scalar(ScalarKind::I32)),
                "u32" => Ok(TypeRef::Scalar(ScalarKind::U32)),
                "i64" => Ok(TypeRef::Scalar(ScalarKind::I64)),
                "u64" => Ok(TypeRef::Scalar(ScalarKind::U64)),
                "isize" => Ok(TypeRef::Scalar(ScalarKind::Isize)),
                "usize" => Ok(TypeRef::Scalar(ScalarKind::Usize)),
                "f32" => Ok(TypeRef::Scalar(ScalarKind::F32)),
                "f64" => Ok(TypeRef::Scalar(ScalarKind::F64)),
                "String" => Ok(TypeRef::String),
                "OwnedBytes" => Ok(TypeRef::OwnedBytes),
                "CancelToken" => Ok(TypeRef::CancelToken),
                "Box" => {
                    let arg = single_type_arg(&seg.arguments, "Box")?;
                    let Type::TraitObject(to) = arg else {
                        return Err(SchemaError::new(
                            "Box<T> in #[bridge] only supports Box<dyn CallbackTrait>",
                        ));
                    };
                    let trait_name = parse_trait_object_name(to)?;
                    if ctx.callbacks.contains(&trait_name) {
                        Ok(TypeRef::CallbackOwned(trait_name))
                    } else {
                        Err(SchemaError::new(format!(
                            "unknown #[rb_callback] trait `{trait_name}`"
                        )))
                    }
                }
                "Vec" => {
                    let arg = single_type_arg(&seg.arguments, "Vec")?;
                    Ok(TypeRef::Vec(Box::new(parse_type(arg, self_type, ctx)?)))
                }
                "Option" => {
                    let arg = single_type_arg(&seg.arguments, "Option")?;
                    Ok(TypeRef::Option(Box::new(parse_type(arg, self_type, ctx)?)))
                }
                "Result" => {
                    let (ok, err) = two_type_args(&seg.arguments, "Result")?;
                    Ok(TypeRef::Result(
                        Box::new(parse_type(ok, self_type, ctx)?),
                        Box::new(parse_type(err, self_type, ctx)?),
                    ))
                }
                "Self" => {
                    let owner =
                        self_type.ok_or_else(|| SchemaError::new("unexpected Self type"))?;
                    Ok(TypeRef::Object(owner.to_string()))
                }
                other => {
                    if ctx.pods.contains(other) {
                        Ok(TypeRef::Pod(other.to_string()))
                    } else if ctx.records.contains(other) {
                        Ok(TypeRef::Record(other.to_string()))
                    } else if ctx.enums.contains(other) {
                        Ok(TypeRef::Enum(other.to_string()))
                    } else if ctx.objects.contains(other) {
                        Ok(TypeRef::Object(other.to_string()))
                    } else {
                        Err(SchemaError::new(format!("unknown bridged type `{other}`")))
                    }
                }
            }
        }
        _ => Err(SchemaError::new("unsupported Rust type in #[bridge]")),
    }
}

fn parse_trait_object_name(to: &syn::TypeTraitObject) -> Result<String, SchemaError> {
    for bound in &to.bounds {
        if let TypeParamBound::Trait(tb) = bound {
            return last_ident(&tb.path);
        }
    }
    Err(SchemaError::new("dyn trait object missing trait name"))
}

fn last_ident(path: &syn::Path) -> Result<String, SchemaError> {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .ok_or_else(|| SchemaError::new("empty path"))
}

fn single_type_arg<'a>(args: &'a PathArguments, container: &str) -> Result<&'a Type, SchemaError> {
    let PathArguments::AngleBracketed(ab) = args else {
        return Err(SchemaError::new(format!(
            "{container} requires 1 type argument"
        )));
    };
    if ab.args.len() != 1 {
        return Err(SchemaError::new(format!(
            "{container} requires 1 type argument"
        )));
    }
    match &ab.args[0] {
        GenericArgument::Type(t) => Ok(t),
        _ => Err(SchemaError::new(format!(
            "{container} argument must be a type"
        ))),
    }
}

fn two_type_args<'a>(
    args: &'a PathArguments,
    container: &str,
) -> Result<(&'a Type, &'a Type), SchemaError> {
    let PathArguments::AngleBracketed(ab) = args else {
        return Err(SchemaError::new(format!(
            "{container} requires 2 type arguments"
        )));
    };
    if ab.args.len() != 2 {
        return Err(SchemaError::new(format!(
            "{container} requires 2 type arguments"
        )));
    }
    match (&ab.args[0], &ab.args[1]) {
        (GenericArgument::Type(a), GenericArgument::Type(b)) => Ok((a, b)),
        _ => Err(SchemaError::new(format!(
            "{container} arguments must be types"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_hash_stability() {
        let src = r#"
            #[rb_macros::bridge]
            pub mod demo {
                #[rb_pod]
                pub struct Vec2 {
                    pub x: f32,
                    pub y: f32,
                }

                #[rb_callback]
                pub trait Listener: Send + Sync {
                    fn on_tick(&self, n: u32, label: &str) -> bool;
                }

                #[rb_export(async)]
                pub fn run_job(n: u32, listener: Box<dyn Listener>, cancel: CancelToken) -> Result<u32, String> {
                    Ok(n)
                }
            }
        "#;
        let s1 = parse_source_file(src).unwrap();
        let s2 = parse_source_file(src).unwrap();
        assert_eq!(s1.hash(), s2.hash());
        assert_eq!(s1.callbacks.len(), 1);
        assert!(s1.functions[0].is_async);
        assert!(s1.functions[0].has_cancel_token());
    }

    #[test]
    fn reject_borrowed_slice_in_async() {
        let src = r#"
            #[rb_macros::bridge]
            pub mod bad {
                #[rb_export(async)]
                pub fn bad_async(data: &[u8]) -> u64 { 0 }
            }
        "#;
        assert!(parse_source_file(src).is_err());
    }
}
