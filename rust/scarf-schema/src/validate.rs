use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::Span;

use crate::{MAX_SYSCALL_ARGS, PodStruct, Schema, SchemaError, TypeRef, VariantKind};

pub fn validate(schema: &Schema) -> Result<(), SchemaError> {
    validate_with_spans(schema, &BTreeMap::new())
}

pub(crate) fn validate_with_spans(
    schema: &Schema,
    spans: &BTreeMap<String, Span>,
) -> Result<(), SchemaError> {
    let span_for = |key: &str| spans.get(key).copied();
    let mut type_names = BTreeSet::new();
    for name in schema
        .pods
        .iter()
        .map(|p| &p.name)
        .chain(schema.records.iter().map(|r| &r.name))
        .chain(schema.enums.iter().map(|e| &e.name))
        .chain(schema.objects.iter().map(|o| &o.name))
        .chain(schema.callbacks.iter().map(|c| &c.name))
    {
        if !type_names.insert(name.as_str()) {
            return Err(
                SchemaError::new(format!("duplicate bridged type name: {name}"))
                    .with_span(span_for(name)),
            );
        }
    }

    let pod_map: BTreeMap<&str, &PodStruct> =
        schema.pods.iter().map(|p| (p.name.as_str(), p)).collect();

    for pod in &schema.pods {
        if pod.fields.is_empty() {
            return Err(SchemaError::new(format!(
                "#[scarf(pod)] struct {} must have at least one field",
                pod.name
            ))
            .with_span(span_for(&pod.name)));
        }
        let mut visiting = BTreeSet::new();
        validate_pod_fields(pod, &pod_map, &mut visiting)
            .map_err(|e| e.with_span(span_for(&pod.name)))?;
    }

    for rec in &schema.records {
        for f in &rec.fields {
            validate_value_type(&f.ty, schema, &format!("record {}.{}", rec.name, f.name))
                .map_err(|e| e.with_span(span_for(&rec.name)))?;
        }
    }

    for en in &schema.enums {
        if en.variants.is_empty() {
            return Err(SchemaError::new(format!(
                "#[scarf(export)] enum {} must have at least one variant",
                en.name
            ))
            .with_span(span_for(&en.name)));
        }
        for v in &en.variants {
            match &v.kind {
                VariantKind::Unit => {}
                VariantKind::Tuple(ty) => {
                    validate_value_type(ty, schema, &format!("enum {}::{}", en.name, v.name))
                        .map_err(|e| e.with_span(span_for(&en.name)))?;
                }
                VariantKind::Struct(fields) => {
                    for f in fields {
                        validate_value_type(
                            &f.ty,
                            schema,
                            &format!("enum {}::{}.{}", en.name, v.name, f.name),
                        )
                        .map_err(|e| e.with_span(span_for(&en.name)))?;
                    }
                }
            }
        }
    }

    for cb in &schema.callbacks {
        if cb.methods.is_empty() {
            return Err(SchemaError::new(format!(
                "#[scarf(callback)] trait {} must have at least one method",
                cb.name
            ))
            .with_span(span_for(&cb.name)));
        }
        let mut method_names = BTreeSet::new();
        for m in &cb.methods {
            let mkey = format!("cb::{}::{}", cb.name, m.name);
            let mspan = span_for(&mkey).or_else(|| span_for(&cb.name));
            if !method_names.insert(m.name.as_str()) {
                return Err(SchemaError::new(format!(
                    "duplicate method {} in #[scarf(callback)] trait {}",
                    m.name, cb.name
                ))
                .with_span(mspan));
            }
            for p in &m.params {
                validate_callback_param_type(
                    &p.ty,
                    schema,
                    &format!("param {} of {}::{}", p.name, cb.name, m.name),
                )
                .map_err(|e| e.with_span(mspan))?;
            }
            validate_callback_return_type(
                &m.ret,
                schema,
                &format!("return type of {}::{}", cb.name, m.name),
            )
            .map_err(|e| e.with_span(mspan))?;
        }
    }

    let mut symbols = BTreeSet::new();
    for f in schema.all_functions() {
        let sym = schema.func_symbol(f);
        let fspan = span_for(&sym);
        if !symbols.insert(sym.clone()) {
            return Err(
                SchemaError::new(format!("duplicate exported symbol: {sym}")).with_span(fspan),
            );
        }
        if f.c_arg_count() > MAX_SYSCALL_ARGS {
            return Err(SchemaError::new(format!(
                "function {} requires {} C args, exceeding purego SyscallN max of {}",
                f.name,
                f.c_arg_count(),
                MAX_SYSCALL_ARGS
            ))
            .with_span(fspan));
        }
        if f.is_async && f.is_stream() {
            return Err(SchemaError::new(format!(
                "stream function {} must not be marked async; return scarf::Stream<T> from a regular fn",
                f.name
            ))
            .with_span(fspan));
        }
        for p in &f.params {
            let pkey = format!("{sym}::{}", p.name);
            let pspan = span_for(&pkey).or(fspan);
            if f.is_async || f.is_stream() {
                validate_owned_param_type(
                    &p.ty,
                    schema,
                    &format!("param {} of {}", p.name, f.name),
                )
                .map_err(|e| e.with_span(pspan))?;
            } else {
                validate_param_type(&p.ty, schema, &format!("param {} of {}", p.name, f.name))
                    .map_err(|e| e.with_span(pspan))?;
            }
        }
        validate_return_type(&f.ret, schema, &format!("return type of {}", f.name))
            .map_err(|e| e.with_span(fspan))?;
    }

    Ok(())
}

fn validate_pod_fields<'a>(
    pod: &'a PodStruct,
    pods: &BTreeMap<&'a str, &'a PodStruct>,
    visiting: &mut BTreeSet<&'a str>,
) -> Result<(), SchemaError> {
    if !visiting.insert(pod.name.as_str()) {
        return Err(SchemaError::new(format!(
            "recursive #[scarf(pod)] definition involving {}",
            pod.name
        )));
    }
    for f in &pod.fields {
        match &f.ty {
            TypeRef::Scalar(_) => {}
            TypeRef::Pod(name) => {
                let nested = pods.get(name.as_str()).ok_or_else(|| {
                    SchemaError::new(format!(
                        "#[scarf(pod)] {}.{} references unknown pod {}",
                        pod.name, f.name, name
                    ))
                })?;
                validate_pod_fields(nested, pods, visiting)?;
            }
            other => {
                return Err(SchemaError::new(format!(
                    "#[scarf(pod)] {}.{} must be a scalar or #[scarf(pod)], found {}",
                    pod.name,
                    f.name,
                    other.canonical_name()
                )));
            }
        }
    }
    visiting.remove(pod.name.as_str());
    Ok(())
}

fn validate_value_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::Scalar(_) | TypeRef::String => Ok(()),
        TypeRef::Vec(inner) | TypeRef::Option(inner) => validate_value_type(inner, schema, ctx),
        TypeRef::Pod(n) if schema.is_pod(n) => Ok(()),
        TypeRef::Record(n) if schema.is_record(n) => Ok(()),
        TypeRef::Enum(n) if schema.is_enum(n) => Ok(()),
        other => Err(SchemaError::new(format!(
            "unsupported value type {} in {ctx}",
            other.canonical_name()
        ))),
    }
}

fn validate_param_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::StrRef | TypeRef::BytesRef | TypeRef::BytesMutRef => Ok(()),
        TypeRef::PodSliceRef(n) | TypeRef::PodSliceMutRef(n) if schema.is_pod(n) => Ok(()),
        TypeRef::ObjectRef(n) if schema.is_object(n) => Ok(()),
        TypeRef::CallbackRef(n) | TypeRef::CallbackOwned(n) if schema.is_callback(n) => Ok(()),
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_owned_param_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::ObjectRef(n) if schema.is_object(n) => Ok(()),
        TypeRef::CallbackOwned(n) if schema.is_callback(n) => Ok(()),
        TypeRef::StrRef
        | TypeRef::BytesRef
        | TypeRef::BytesMutRef
        | TypeRef::PodSliceRef(_)
        | TypeRef::PodSliceMutRef(_)
        | TypeRef::CallbackRef(_) => Err(SchemaError::new(format!(
            "borrowed type {} in {ctx} is not allowed in async fn or stream (use owned String/Vec/Box<dyn ...>)",
            ty.canonical_name()
        ))),
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_callback_param_type(
    ty: &TypeRef,
    schema: &Schema,
    ctx: &str,
) -> Result<(), SchemaError> {
    match ty {
        TypeRef::StrRef | TypeRef::BytesRef => Ok(()),
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_callback_return_type(
    ty: &TypeRef,
    schema: &Schema,
    ctx: &str,
) -> Result<(), SchemaError> {
    match ty {
        TypeRef::Unit => Ok(()),
        TypeRef::Result(ok, err) => {
            if !matches!(ok.as_ref(), TypeRef::Unit) {
                validate_value_type(ok, schema, ctx)?;
            }
            match err.as_ref() {
                TypeRef::String | TypeRef::Pod(_) | TypeRef::Record(_) | TypeRef::Enum(_) => {
                    validate_value_type(err, schema, ctx)
                }
                other => Err(SchemaError::new(format!(
                    "callback Result error type in {ctx} must be String or a bridged pod/record/enum, found {}",
                    other.canonical_name()
                ))),
            }
        }
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_return_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::Unit | TypeRef::OwnedBytes => Ok(()),
        TypeRef::Object(n) if schema.is_object(n) => Ok(()),
        TypeRef::Result(ok, err) => {
            validate_result_ok_type(ok, schema, ctx)?;
            validate_value_type(err, schema, ctx)
        }
        TypeRef::Iter(item) | TypeRef::Stream(item) => validate_stream_item_type(item, schema, ctx),
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_stream_item_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    let ok = match ty {
        TypeRef::Result(ok, err) => {
            validate_value_type(err, schema, ctx)?;
            ok.as_ref()
        }
        other => other,
    };
    if matches!(ok, TypeRef::Unit) {
        return Err(SchemaError::new(format!(
            "stream item type in {ctx} cannot be ()"
        )));
    }

    validate_result_ok_type(ok, schema, ctx)
}

fn validate_result_ok_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::Unit | TypeRef::OwnedBytes => Ok(()),
        TypeRef::Object(n) if schema.is_object(n) => Ok(()),
        other => validate_value_type(other, schema, ctx),
    }
}
