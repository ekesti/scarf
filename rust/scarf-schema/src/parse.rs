use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::{
    Attribute, Fields, FnArg, GenericArgument, ImplItem, Item, ItemEnum, ItemImpl, ItemMod,
    ItemStruct, ItemTrait, Meta, Pat, PathArguments, ReturnType, TraitItem, Type, TypeParamBound,
};

use crate::{
    CallbackDef, CallbackMethodDef, EnumDef, FieldDef, FuncDef, ObjectDef, ParamDef, PodStruct,
    RecordStruct, ScalarKind, Schema, SchemaError, TypeRef, VariantDef, VariantKind,
    validate_with_spans,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScarfAttr {
    Pod,
    Record,
    Object,
    Callback,
    Export,
}

pub fn is_scarf_attr(attr: &Attribute) -> bool {
    attr.path().is_ident("scarf")
}

pub fn parse_scarf_attr(attrs: &[Attribute]) -> Result<Option<ScarfAttr>, SchemaError> {
    let mut found = None;
    for a in attrs {
        if !a.path().is_ident("scarf") {
            continue;
        }
        let Meta::List(list) = &a.meta else {
            return Err(SchemaError::spanned(
                a,
                "#[scarf(...)] requires an option: pod, record, object, callback, or export",
            ));
        };
        let nested: Meta = syn::parse2(list.tokens.clone()).map_err(|e| {
            SchemaError::spanned(a, format!("invalid #[scarf(...)] attribute: {e}"))
        })?;
        let parsed = match nested {
            Meta::Path(p) if p.is_ident("pod") => ScarfAttr::Pod,
            Meta::Path(p) if p.is_ident("record") => ScarfAttr::Record,
            Meta::Path(p) if p.is_ident("object") => ScarfAttr::Object,
            Meta::Path(p) if p.is_ident("callback") => ScarfAttr::Callback,
            Meta::Path(p) if p.is_ident("export") => ScarfAttr::Export,
            Meta::List(inner) if inner.path.is_ident("export") => {
                return Err(SchemaError::spanned(
                    a,
                    "use standard Rust `async fn` with `#[scarf(export)]` instead of `#[scarf(export(...))]`",
                ));
            }
            _ => {
                return Err(SchemaError::spanned(
                    a,
                    format!("unsupported #[scarf({})] option", list.tokens),
                ));
            }
        };
        if found.is_some() {
            return Err(SchemaError::spanned(
                a,
                "at most one #[scarf(...)] attribute is allowed per item",
            ));
        }
        found = Some(parsed);
    }

    Ok(found)
}

pub fn is_bridge_attr(attr: &Attribute) -> bool {
    attr.path()
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "bridge")
}

/// Parses a Rust source file containing a single `#[scarf::bridge]` module.
pub fn parse_source_file(src: &str) -> Result<Schema, SchemaError> {
    parse_source_file_module(src, None)
}

/// Parses a Rust source file containing one or more `#[scarf::bridge]` modules,
/// optionally selecting a specific module by name.
pub fn parse_source_file_module(src: &str, module: Option<&str>) -> Result<Schema, SchemaError> {
    let file =
        syn::parse_file(src).map_err(|e| SchemaError::new(format!("parse rust file: {e}")))?;
    let mods: Vec<ItemMod> = file
        .items
        .into_iter()
        .filter_map(|item| match item {
            Item::Mod(m) if m.attrs.iter().any(is_bridge_attr) => Some(m),
            _ => None,
        })
        .collect();

    if mods.is_empty() {
        return Err(SchemaError::new(
            "no #[bridge] module found in Rust source file",
        ));
    }

    let item_mod = match module {
        Some(target) => mods
            .into_iter()
            .find(|m| m.ident == target)
            .ok_or_else(|| {
                SchemaError::new(format!(
                    "no #[bridge] module named `{target}` found in Rust source file"
                ))
            })?,
        None => {
            if mods.len() > 1 {
                let names: Vec<String> = mods.iter().map(|m| m.ident.to_string()).collect();
                return Err(SchemaError::new(format!(
                    "multiple #[bridge] modules found ({}); specify --module <name>",
                    names.join(", ")
                )));
            }
            mods.into_iter().next().unwrap()
        }
    };

    parse_bridge_mod(&item_mod)
}

/// Parses an inline `mod` block annotated with `#[scarf::bridge]`.
pub fn parse_bridge_mod(item_mod: &ItemMod) -> Result<Schema, SchemaError> {
    let (_, items) = item_mod.content.as_ref().ok_or_else(|| {
        SchemaError::spanned(
            &item_mod.ident,
            "#[bridge] must be applied to an inline module `mod name { ... }`",
        )
    })?;

    let mod_name = item_mod.ident.to_string();
    let mut type_ctx = TypeContext::default();
    let mut spans: BTreeMap<String, Span> = BTreeMap::new();
    for item in items {
        match item {
            Item::Struct(s) => match parse_scarf_attr(&s.attrs)? {
                Some(ScarfAttr::Pod) => {
                    type_ctx.pods.insert(s.ident.to_string());
                    spans
                        .entry(s.ident.to_string())
                        .or_insert_with(|| s.ident.span());
                }
                Some(ScarfAttr::Record) => {
                    type_ctx.records.insert(s.ident.to_string());
                    spans
                        .entry(s.ident.to_string())
                        .or_insert_with(|| s.ident.span());
                }
                Some(ScarfAttr::Object) => {
                    type_ctx.objects.insert(s.ident.to_string());
                    spans
                        .entry(s.ident.to_string())
                        .or_insert_with(|| s.ident.span());
                }
                Some(other) => {
                    return Err(SchemaError::spanned(
                        &s.ident,
                        format!("unsupported attribute {other:?} on struct {}", s.ident),
                    ));
                }
                None => {}
            },
            Item::Enum(e) => match parse_scarf_attr(&e.attrs)? {
                Some(ScarfAttr::Export) => {
                    type_ctx.enums.insert(e.ident.to_string());
                    spans
                        .entry(e.ident.to_string())
                        .or_insert_with(|| e.ident.span());
                }
                Some(other) => {
                    return Err(SchemaError::spanned(
                        &e.ident,
                        format!(
                            "unsupported attribute {other:?} on enum {} (use #[scarf(export)])",
                            e.ident
                        ),
                    ));
                }
                None => {}
            },
            Item::Trait(tr) => match parse_scarf_attr(&tr.attrs)? {
                Some(ScarfAttr::Callback) => {
                    type_ctx.callbacks.insert(tr.ident.to_string());
                    spans
                        .entry(tr.ident.to_string())
                        .or_insert_with(|| tr.ident.span());
                }
                Some(other) => {
                    return Err(SchemaError::spanned(
                        &tr.ident,
                        format!(
                            "unsupported attribute {other:?} on trait {} (use #[scarf(callback)])",
                            tr.ident
                        ),
                    ));
                }
                None => {}
            },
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
            Item::Struct(s) => match parse_scarf_attr(&s.attrs)? {
                Some(ScarfAttr::Pod) => pods.push(parse_pod_struct(s, &type_ctx)?),
                Some(ScarfAttr::Record) => records.push(parse_record_struct(s, &type_ctx)?),
                Some(ScarfAttr::Object) => objects.push(ObjectDef {
                    name: s.ident.to_string(),
                    methods: Vec::new(),
                }),
                _ => {}
            },
            Item::Enum(e) => {
                if matches!(parse_scarf_attr(&e.attrs)?, Some(ScarfAttr::Export)) {
                    enums.push(parse_enum(e, &type_ctx)?);
                }
            }
            Item::Trait(tr) => {
                if matches!(parse_scarf_attr(&tr.attrs)?, Some(ScarfAttr::Callback)) {
                    callbacks.push(parse_callback_trait(tr, &type_ctx, &mut spans)?);
                }
            }
            Item::Fn(f) => match parse_scarf_attr(&f.attrs)? {
                Some(ScarfAttr::Export) => {
                    functions.push(parse_sig(&f.sig, &mod_name, None, &type_ctx, &mut spans)?);
                }
                Some(other) => {
                    return Err(SchemaError::spanned(
                        &f.sig.ident,
                        format!("unsupported attribute {other:?} on fn {}", f.sig.ident),
                    ));
                }
                None => {}
            },
            Item::Impl(imp) => {
                parse_impl(imp, &mod_name, &mut objects, &type_ctx, &mut spans)?;
            }
            _ => {}
        }
    }

    let schema = Schema {
        module_name: mod_name,
        pods,
        records,
        enums,
        objects,
        callbacks,
        functions,
    };
    validate_with_spans(&schema, &spans)?;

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
        return Err(SchemaError::spanned(
            fields,
            format!("{owner} must use named fields"),
        ));
    };
    let mut out = Vec::with_capacity(named.named.len());
    for f in &named.named {
        let name = f
            .ident
            .as_ref()
            .ok_or_else(|| SchemaError::spanned(f, format!("unnamed field in {owner}")))?
            .to_string();
        let ty = parse_type(&f.ty, None, ctx)?;
        out.push(FieldDef { name, ty });
    }

    Ok(out)
}

fn parse_pod_struct(s: &ItemStruct, ctx: &TypeContext) -> Result<PodStruct, SchemaError> {
    let name = s.ident.to_string();
    let fields = parse_named_fields(&s.fields, ctx, &format!("#[scarf(pod)] struct {name}"))?;

    Ok(PodStruct { name, fields })
}

fn parse_record_struct(s: &ItemStruct, ctx: &TypeContext) -> Result<RecordStruct, SchemaError> {
    let name = s.ident.to_string();
    let fields = parse_named_fields(&s.fields, ctx, &format!("#[scarf(record)] struct {name}"))?;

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
                    return Err(SchemaError::spanned(
                        v,
                        format!("enum {name}::{vname} tuple variant must have exactly 1 field"),
                    ));
                }
                let ty = parse_type(&u.unnamed[0].ty, None, ctx)?;
                VariantKind::Tuple(ty)
            }
            Fields::Named(_) => {
                let fields = parse_named_fields(&v.fields, ctx, &format!("enum {name}::{vname}"))?;
                VariantKind::Struct(fields)
            }
        };
        variants.push(VariantDef { name: vname, kind });
    }

    Ok(EnumDef { name, variants })
}

fn parse_callback_trait(
    tr: &ItemTrait,
    ctx: &TypeContext,
    spans: &mut BTreeMap<String, Span>,
) -> Result<CallbackDef, SchemaError> {
    let name = tr.ident.to_string();
    let mut methods = Vec::new();
    for item in &tr.items {
        let TraitItem::Fn(m) = item else {
            return Err(SchemaError::spanned(
                item,
                format!("#[scarf(callback)] trait {name} may only contain methods"),
            ));
        };
        if m.sig.asyncness.is_some() {
            return Err(SchemaError::spanned(
                &m.sig.ident,
                format!(
                    "#[scarf(callback)] method {name}::{} cannot be async",
                    m.sig.ident
                ),
            ));
        }
        spans.insert(format!("cb::{name}::{}", m.sig.ident), m.sig.ident.span());
        let mut saw_self = false;
        let mut params = Vec::new();
        for input in &m.sig.inputs {
            match input {
                FnArg::Receiver(r) => {
                    if r.reference.is_none() || r.mutability.is_some() {
                        return Err(SchemaError::spanned(
                            r,
                            format!(
                                "#[scarf(callback)] method {name}::{} must take `&self`",
                                m.sig.ident
                            ),
                        ));
                    }
                    saw_self = true;
                }
                FnArg::Typed(pt) => {
                    let pname = match pt.pat.as_ref() {
                        Pat::Ident(pi) => pi.ident.to_string(),
                        _ => {
                            return Err(SchemaError::spanned(
                                &pt.pat,
                                format!(
                                    "parameter in {name}::{} must be a simple identifier",
                                    m.sig.ident
                                ),
                            ));
                        }
                    };
                    let ty = parse_type(&pt.ty, None, ctx)?;
                    params.push(ParamDef { name: pname, ty });
                }
            }
        }
        if !saw_self {
            return Err(SchemaError::spanned(
                &m.sig.ident,
                format!(
                    "#[scarf(callback)] method {name}::{} must take `&self`",
                    m.sig.ident
                ),
            ));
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
    mod_name: &str,
    objects: &mut [ObjectDef],
    ctx: &TypeContext,
    spans: &mut BTreeMap<String, Span>,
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
        if let ImplItem::Fn(m) = item {
            match parse_scarf_attr(&m.attrs)? {
                Some(ScarfAttr::Export) => {
                    let func = parse_sig(&m.sig, mod_name, Some(&owner_name), ctx, spans)?;
                    obj.methods.push(func);
                }
                Some(other) => {
                    return Err(SchemaError::spanned(
                        &m.sig.ident,
                        format!(
                            "unsupported attribute {other:?} on method {owner_name}::{}",
                            m.sig.ident
                        ),
                    ));
                }
                None => {}
            }
        }
    }

    Ok(())
}

fn parse_sig(
    sig: &syn::Signature,
    mod_name: &str,
    owner: Option<&str>,
    ctx: &TypeContext,
    spans: &mut BTreeMap<String, Span>,
) -> Result<FuncDef, SchemaError> {
    let is_async = sig.asyncness.is_some();
    let sym = match owner {
        Some(o) => format!("__scarf_{mod_name}_method_{o}_{}", sig.ident),
        None => format!("__scarf_{mod_name}_fn_{}", sig.ident),
    };
    spans.insert(sym.clone(), sig.ident.span());
    let mut has_self = false;
    let mut params = Vec::new();
    for input in &sig.inputs {
        match input {
            FnArg::Receiver(r) => {
                if owner.is_none() {
                    return Err(SchemaError::spanned(r, "free function cannot take self"));
                }
                if r.reference.is_none() || r.mutability.is_some() {
                    return Err(SchemaError::spanned(
                        r,
                        format!(
                            "#[scarf(object)] method {} must take `&self` (use interior mutability for mutation)",
                            sig.ident
                        ),
                    ));
                }
                has_self = true;
            }
            FnArg::Typed(pt) => {
                let name = match pt.pat.as_ref() {
                    Pat::Ident(pi) => pi.ident.to_string(),
                    _ => {
                        return Err(SchemaError::spanned(
                            &pt.pat,
                            format!("parameter in {} must be a simple identifier", sig.ident),
                        ));
                    }
                };
                spans.insert(format!("{sym}::{name}"), pt.ty.span());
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
                        self_type.ok_or_else(|| SchemaError::spanned(ty, "unexpected &Self"))?
                    } else {
                        ident.as_str()
                    };
                    if !is_mut && ctx.objects.contains(resolved) {
                        return Ok(TypeRef::ObjectRef(resolved.to_string()));
                    }
                    Err(SchemaError::spanned(
                        ty,
                        format!(
                            "unsupported reference type &{}{ident}",
                            if is_mut { "mut " } else { "" }
                        ),
                    ))
                }
                Type::TraitObject(to) if !is_mut => {
                    let trait_name = parse_trait_object_name(to)?;
                    if ctx.callbacks.contains(&trait_name) {
                        Ok(TypeRef::CallbackRef(trait_name))
                    } else {
                        Err(SchemaError::spanned(
                            ty,
                            format!("unknown #[scarf(callback)] trait `{trait_name}`"),
                        ))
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
                        other => Err(SchemaError::spanned(
                            ty,
                            format!(
                                "slice reference only supports u8 or #[scarf(pod)], found {}",
                                other.canonical_name()
                            ),
                        )),
                    }
                }
                _ => Err(SchemaError::spanned(
                    ty,
                    "unsupported reference type in bridge",
                )),
            }
        }
        Type::Path(tp) => {
            let seg = tp
                .path
                .segments
                .last()
                .ok_or_else(|| SchemaError::spanned(ty, "empty type path"))?;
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
                "Stream" => {
                    let arg = single_type_arg(&seg.arguments, "Stream")?;
                    Ok(TypeRef::Stream(Box::new(parse_type(arg, self_type, ctx)?)))
                }
                "Box" => {
                    let arg = single_type_arg(&seg.arguments, "Box")?;
                    let Type::TraitObject(to) = arg else {
                        return Err(SchemaError::spanned(
                            ty,
                            "Box<T> in #[scarf::bridge] only supports Box<dyn CallbackTrait> or Box<dyn Iterator<Item = T>>",
                        ));
                    };
                    if let Some(item_ty) = extract_iterator_item_bound(&to.bounds)? {
                        return Ok(TypeRef::Iter(Box::new(parse_type(
                            item_ty, self_type, ctx,
                        )?)));
                    }
                    let trait_name = parse_trait_object_name(to)?;
                    if ctx.callbacks.contains(&trait_name) {
                        Ok(TypeRef::CallbackOwned(trait_name))
                    } else {
                        Err(SchemaError::spanned(
                            ty,
                            format!("unknown #[scarf(callback)] trait `{trait_name}`"),
                        ))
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
                    let owner = self_type
                        .ok_or_else(|| SchemaError::spanned(ty, "unexpected Self type"))?;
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
                        Err(SchemaError::spanned(
                            ty,
                            format!("unknown bridged type `{other}`"),
                        ))
                    }
                }
            }
        }
        Type::ImplTrait(it) => {
            if let Some(item_ty) = extract_iterator_item_bound(&it.bounds)? {
                return Ok(TypeRef::Iter(Box::new(parse_type(
                    item_ty, self_type, ctx,
                )?)));
            }
            Err(SchemaError::spanned(
                ty,
                "impl Trait in #[scarf::bridge] only supports `impl Iterator<Item = T>`",
            ))
        }
        _ => Err(SchemaError::spanned(
            ty,
            "unsupported Rust type in #[scarf::bridge]",
        )),
    }
}

fn extract_iterator_item_bound(
    bounds: &syn::punctuated::Punctuated<TypeParamBound, syn::Token![+]>,
) -> Result<Option<&Type>, SchemaError> {
    for bound in bounds {
        let TypeParamBound::Trait(tb) = bound else {
            continue;
        };
        let Some(seg) = tb.path.segments.last() else {
            continue;
        };
        if seg.ident != "Iterator" {
            continue;
        }
        let PathArguments::AngleBracketed(ab) = &seg.arguments else {
            return Err(SchemaError::spanned(
                seg,
                "Iterator requires `<Item = T>` associated type",
            ));
        };
        for arg in &ab.args {
            if let GenericArgument::AssocType(assoc) = arg
                && assoc.ident == "Item"
            {
                return Ok(Some(&assoc.ty));
            }
        }
        return Err(SchemaError::spanned(
            seg,
            "Iterator requires `<Item = T>` associated type",
        ));
    }
    Ok(None)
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
    use super::{parse_source_file, parse_source_file_module};

    #[test]
    fn parse_and_hash_stability() {
        let src = r#"
            #[scarf::bridge]
            pub mod demo {
                #[scarf(pod)]
                pub struct Vec2 {
                    pub x: f32,
                    pub y: f32,
                }

                #[scarf(callback)]
                pub trait Listener: Send + Sync {
                    fn on_tick(&self, n: u32, label: &str) -> bool;
                }

                #[scarf(export)]
                pub async fn run_job(n: u32, listener: Box<dyn Listener>) -> Result<u32, String> {
                    Ok(n)
                }
            }
        "#;
        let s1 = parse_source_file(src).unwrap();
        let s2 = parse_source_file(src).unwrap();
        assert_eq!(s1.hash(), s2.hash());
        assert_eq!(s1.callbacks.len(), 1);
        assert!(s1.functions[0].is_async);
        assert_eq!(s1.func_symbol(&s1.functions[0]), "__scarf_demo_fn_run_job");
    }

    #[test]
    fn reject_borrowed_slice_in_async_with_span() {
        let src = r#"
            #[scarf::bridge]
            pub mod bad {
                #[scarf(export)]
                pub async fn bad_async(data: &[u8]) -> u64 { 0 }
            }
        "#;
        let err = parse_source_file(src).unwrap_err();
        assert!(err.span.is_some());
    }

    #[test]
    fn select_module_when_multiple_bridges_exist() {
        let src = r#"
            #[scarf::bridge]
            pub mod alpha {
                #[scarf(export)]
                pub fn one() -> u32 { 1 }
            }
            #[scarf::bridge]
            pub mod beta {
                #[scarf(export)]
                pub fn two() -> u32 { 2 }
            }
        "#;
        assert!(parse_source_file(src).is_err());
        let b = parse_source_file_module(src, Some("beta")).unwrap();
        assert_eq!(b.module_name, "beta");
        assert_eq!(b.func_symbol(&b.functions[0]), "__scarf_beta_fn_two");
    }

    #[test]
    fn parse_iter_and_stream_returns() {
        let src = r#"
            #[scarf::bridge]
            pub mod streaming {
                #[scarf(export)]
                pub enum StreamErr {
                    BadInput,
                }

                #[scarf(export)]
                pub fn count_up(n: u32) -> impl Iterator<Item = u32> {
                    0..n
                }

                #[scarf(export)]
                pub fn boxed_words(s: String) -> Box<dyn Iterator<Item = String> + Send> {
                    Box::new(std::iter::once(s))
                }

                #[scarf(export)]
                pub fn fallible_iter(n: u32) -> impl Iterator<Item = Result<u32, StreamErr>> + Send + 'static {
                    (0..n).map(Ok)
                }

                #[scarf(export)]
                pub fn async_ticks(n: u32) -> scarf::Stream<u32> {
                    todo!()
                }

                #[scarf(export)]
                pub fn async_fallible(q: String) -> Stream<Result<String, StreamErr>> {
                    todo!()
                }
            }
        "#;
        let schema = parse_source_file(src).unwrap();
        assert_eq!(schema.functions.len(), 5);
        assert!(schema.functions[0].is_sync_iter());
        assert!(!schema.functions[0].takes_ctx());
        assert!(schema.functions[1].is_sync_iter());
        assert!(schema.functions[2].is_sync_iter());
        assert!(schema.functions[3].is_async_stream());
        assert!(schema.functions[3].takes_ctx());
        assert!(schema.functions[4].is_async_stream());
    }

    #[test]
    fn reject_invalid_stream_signatures() {
        let async_stream = r#"
            #[scarf::bridge]
            pub mod bad {
                #[scarf(export)]
                pub async fn bad_async_stream() -> scarf::Stream<u32> { todo!() }
            }
        "#;
        assert!(parse_source_file(async_stream).is_err());

        let borrowed_param = r#"
            #[scarf::bridge]
            pub mod bad {
                #[scarf(export)]
                pub fn bad_borrowed(s: &str) -> impl Iterator<Item = u32> { std::iter::empty() }
            }
        "#;
        assert!(parse_source_file(borrowed_param).is_err());

        let unit_item = r#"
            #[scarf::bridge]
            pub mod bad {
                #[scarf(export)]
                pub fn bad_unit() -> impl Iterator<Item = ()> { std::iter::empty() }
            }
        "#;
        assert!(parse_source_file(unit_item).is_err());
    }
}
