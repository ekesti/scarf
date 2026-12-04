pub mod hash;
pub mod parse;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_SYSCALL_ARGS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub module_name: String,
    pub pods: Vec<PodStruct>,
    pub records: Vec<RecordStruct>,
    pub enums: Vec<EnumDef>,
    pub objects: Vec<ObjectDef>,
    pub callbacks: Vec<CallbackDef>,
    pub functions: Vec<FuncDef>,
}

impl Schema {
    pub fn hash(&self) -> u64 {
        hash::schema_hash(self)
    }

    pub fn is_pod(&self, name: &str) -> bool {
        self.pods.iter().any(|p| p.name == name)
    }

    pub fn is_record(&self, name: &str) -> bool {
        self.records.iter().any(|r| r.name == name)
    }

    pub fn is_enum(&self, name: &str) -> bool {
        self.enums.iter().any(|e| e.name == name)
    }

    pub fn is_object(&self, name: &str) -> bool {
        self.objects.iter().any(|o| o.name == name)
    }

    pub fn is_callback(&self, name: &str) -> bool {
        self.callbacks.iter().any(|c| c.name == name)
    }

    pub fn uses_callbacks_or_async(&self) -> bool {
        !self.callbacks.is_empty()
            || self
                .functions
                .iter()
                .chain(self.objects.iter().flat_map(|o| o.methods.iter()))
                .any(|f| f.is_async)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    pub ty: TypeRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PodStruct {
    pub name: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordStruct {
    pub name: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<VariantDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantDef {
    pub name: String,
    pub kind: VariantKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VariantKind {
    Unit,
    Tuple(TypeRef),
    Struct(Vec<FieldDef>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectDef {
    pub name: String,
    pub methods: Vec<FuncDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackDef {
    pub name: String,
    pub methods: Vec<CallbackMethodDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackMethodDef {
    pub name: String,
    pub params: Vec<ParamDef>,
    pub ret: TypeRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamDef {
    pub name: String,
    pub ty: TypeRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuncDef {
    pub owner: Option<String>,
    pub name: String,
    pub has_self: bool,
    pub is_async: bool,
    pub params: Vec<ParamDef>,
    pub ret: TypeRef,
}

impl FuncDef {
    pub fn symbol_name(&self) -> String {
        match &self.owner {
            Some(owner) => format!("__rb_method_{owner}_{}", self.name),
            None => format!("__rb_fn_{}", self.name),
        }
    }

    pub fn has_wire_params(&self) -> bool {
        self.params.iter().any(|p| p.ty.is_wire_param())
    }

    pub fn has_cancel_token(&self) -> bool {
        self.params
            .iter()
            .any(|p| matches!(p.ty, TypeRef::CancelToken))
    }

    pub fn return_kind(&self) -> ReturnKind<'_> {
        match &self.ret {
            TypeRef::Unit => ReturnKind::Unit,
            TypeRef::Scalar(_) | TypeRef::Object(_) => ReturnKind::Scalar(&self.ret),
            TypeRef::OwnedBytes => ReturnKind::OwnedBytes,
            TypeRef::Result(ok, err) => ReturnKind::Result(ok, err),
            other => ReturnKind::Wire(other),
        }
    }

    pub fn c_arg_count(&self) -> usize {
        let mut n = usize::from(self.has_self);
        for p in &self.params {
            n += p.ty.direct_arg_slots();
        }
        if self.has_wire_params() {
            n += 2; // wire_ptr, wire_len
        }
        if self.is_async {
            // cb_id + optional out_cancel_handle + out_err
            n += 2 + usize::from(self.has_cancel_token());
        } else {
            n += match self.return_kind() {
                ReturnKind::Unit => 1,         // out_err
                ReturnKind::Scalar(_) => 2,    // out_ret, out_err
                ReturnKind::OwnedBytes => 1,   // out_buf
                ReturnKind::Wire(_) => 1,      // out_buf
                ReturnKind::Result(_, _) => 1, // out_buf
            };
        }
        n
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnKind<'a> {
    Unit,
    Scalar(&'a TypeRef),
    OwnedBytes,
    Wire(&'a TypeRef),
    Result(&'a TypeRef, &'a TypeRef),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarKind {
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
}

impl ScalarKind {
    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::I8 => "i8",
            Self::U8 => "u8",
            Self::I16 => "i16",
            Self::U16 => "u16",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
            Self::Isize => "isize",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeRef {
    Unit,
    Scalar(ScalarKind),
    String,
    StrRef,
    BytesRef,
    BytesMutRef,
    PodSliceRef(String),
    PodSliceMutRef(String),
    OwnedBytes,
    Vec(Box<TypeRef>),
    Option(Box<TypeRef>),
    Pod(String),
    Record(String),
    Enum(String),
    Object(String),
    ObjectRef(String),
    CallbackRef(String),
    CallbackOwned(String),
    CancelToken,
    Result(Box<TypeRef>, Box<TypeRef>),
}

impl TypeRef {
    pub fn is_direct_param(&self) -> bool {
        matches!(
            self,
            Self::Scalar(_)
                | Self::StrRef
                | Self::BytesRef
                | Self::BytesMutRef
                | Self::PodSliceRef(_)
                | Self::PodSliceMutRef(_)
                | Self::ObjectRef(_)
                | Self::CallbackRef(_)
                | Self::CallbackOwned(_)
        )
    }

    pub fn is_wire_param(&self) -> bool {
        !self.is_direct_param() && !matches!(self, Self::CancelToken)
    }

    pub fn direct_arg_slots(&self) -> usize {
        match self {
            Self::Scalar(_)
            | Self::ObjectRef(_)
            | Self::CallbackRef(_)
            | Self::CallbackOwned(_) => 1,
            Self::StrRef
            | Self::BytesRef
            | Self::BytesMutRef
            | Self::PodSliceRef(_)
            | Self::PodSliceMutRef(_) => 2,
            _ => 0,
        }
    }

    pub fn canonical_name(&self) -> String {
        match self {
            Self::Unit => "()".to_string(),
            Self::Scalar(s) => s.canonical_name().to_string(),
            Self::String => "String".to_string(),
            Self::StrRef => "&str".to_string(),
            Self::BytesRef => "&[u8]".to_string(),
            Self::BytesMutRef => "&mut [u8]".to_string(),
            Self::PodSliceRef(n) => format!("&[{n}]"),
            Self::PodSliceMutRef(n) => format!("&mut [{n}]"),
            Self::OwnedBytes => "OwnedBytes".to_string(),
            Self::Vec(t) => format!("Vec<{}>", t.canonical_name()),
            Self::Option(t) => format!("Option<{}>", t.canonical_name()),
            Self::Pod(n) => format!("pod:{n}"),
            Self::Record(n) => format!("record:{n}"),
            Self::Enum(n) => format!("enum:{n}"),
            Self::Object(n) => format!("object:{n}"),
            Self::ObjectRef(n) => format!("&object:{n}"),
            Self::CallbackRef(n) => format!("&dyn:{n}"),
            Self::CallbackOwned(n) => format!("Box<dyn:{n}>"),
            Self::CancelToken => "CancelToken".to_string(),
            Self::Result(ok, err) => {
                format!("Result<{},{}>", ok.canonical_name(), err.canonical_name())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub message: String,
}

impl SchemaError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SchemaError {}

pub fn validate(schema: &Schema) -> Result<(), SchemaError> {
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
            return Err(SchemaError::new(format!(
                "duplicate bridged type name: {name}"
            )));
        }
    }

    let pod_map: BTreeMap<&str, &PodStruct> =
        schema.pods.iter().map(|p| (p.name.as_str(), p)).collect();

    for pod in &schema.pods {
        if pod.fields.is_empty() {
            return Err(SchemaError::new(format!(
                "#[rb_pod] struct {} must have at least one field",
                pod.name
            )));
        }
        let mut visiting = BTreeSet::new();
        validate_pod_fields(pod, &pod_map, &mut visiting)?;
    }

    for rec in &schema.records {
        for f in &rec.fields {
            validate_value_type(&f.ty, schema, &format!("record {}.{}", rec.name, f.name))?;
        }
    }

    for en in &schema.enums {
        if en.variants.is_empty() {
            return Err(SchemaError::new(format!(
                "#[rb_enum] {} must have at least one variant",
                en.name
            )));
        }
        for v in &en.variants {
            match &v.kind {
                VariantKind::Unit => {}
                VariantKind::Tuple(ty) => {
                    validate_value_type(ty, schema, &format!("enum {}::{}", en.name, v.name))?;
                }
                VariantKind::Struct(fields) => {
                    for f in fields {
                        validate_value_type(
                            &f.ty,
                            schema,
                            &format!("enum {}::{}.{}", en.name, v.name, f.name),
                        )?;
                    }
                }
            }
        }
    }

    for cb in &schema.callbacks {
        if cb.methods.is_empty() {
            return Err(SchemaError::new(format!(
                "#[rb_callback] trait {} must have at least one method",
                cb.name
            )));
        }
        let mut method_names = BTreeSet::new();
        for m in &cb.methods {
            if !method_names.insert(m.name.as_str()) {
                return Err(SchemaError::new(format!(
                    "duplicate method {} in #[rb_callback] trait {}",
                    m.name, cb.name
                )));
            }
            for p in &m.params {
                validate_callback_param_type(
                    &p.ty,
                    schema,
                    &format!("param {} of {}::{}", p.name, cb.name, m.name),
                )?;
            }
            validate_callback_return_type(
                &m.ret,
                schema,
                &format!("return type of {}::{}", cb.name, m.name),
            )?;
        }
    }

    let mut symbols = BTreeSet::new();
    for f in schema
        .functions
        .iter()
        .chain(schema.objects.iter().flat_map(|o| o.methods.iter()))
    {
        let sym = f.symbol_name();
        if !symbols.insert(sym.clone()) {
            return Err(SchemaError::new(format!(
                "duplicate exported symbol: {sym}"
            )));
        }
        if f.c_arg_count() > MAX_SYSCALL_ARGS {
            return Err(SchemaError::new(format!(
                "function {} requires {} C args, exceeding purego SyscallN max of {}",
                f.name,
                f.c_arg_count(),
                MAX_SYSCALL_ARGS
            )));
        }
        let mut cancel_count = 0usize;
        for p in &f.params {
            if matches!(p.ty, TypeRef::CancelToken) {
                cancel_count += 1;
                if !f.is_async {
                    return Err(SchemaError::new(format!(
                        "CancelToken param in {} is only allowed on #[rb_export(async)] functions",
                        f.name
                    )));
                }
                continue;
            }
            if f.is_async {
                validate_async_param_type(
                    &p.ty,
                    schema,
                    &format!("param {} of {}", p.name, f.name),
                )?;
            } else {
                validate_param_type(&p.ty, schema, &format!("param {} of {}", p.name, f.name))?;
            }
        }
        if cancel_count > 1 {
            return Err(SchemaError::new(format!(
                "function {} may have at most one CancelToken parameter",
                f.name
            )));
        }
        validate_return_type(&f.ret, schema, &format!("return type of {}", f.name))?;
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
            "recursive #[rb_pod] definition involving {}",
            pod.name
        )));
    }
    for f in &pod.fields {
        match &f.ty {
            TypeRef::Scalar(_) => {}
            TypeRef::Pod(name) => {
                let nested = pods.get(name.as_str()).ok_or_else(|| {
                    SchemaError::new(format!(
                        "#[rb_pod] {}.{} references unknown pod {}",
                        pod.name, f.name, name
                    ))
                })?;
                validate_pod_fields(nested, pods, visiting)?;
            }
            other => {
                return Err(SchemaError::new(format!(
                    "#[rb_pod] {}.{} must be a scalar or #[rb_pod], found {}",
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

fn validate_async_param_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::ObjectRef(n) if schema.is_object(n) => Ok(()),
        TypeRef::CallbackOwned(n) if schema.is_callback(n) => Ok(()),
        TypeRef::StrRef
        | TypeRef::BytesRef
        | TypeRef::BytesMutRef
        | TypeRef::PodSliceRef(_)
        | TypeRef::PodSliceMutRef(_)
        | TypeRef::CallbackRef(_) => Err(SchemaError::new(format!(
            "borrowed type {} in {ctx} is not allowed in #[rb_export(async)] (use owned String/Vec/Box<dyn ...>)",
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
        other => validate_value_type(other, schema, ctx),
    }
}

fn validate_result_ok_type(ty: &TypeRef, schema: &Schema, ctx: &str) -> Result<(), SchemaError> {
    match ty {
        TypeRef::Unit | TypeRef::OwnedBytes => Ok(()),
        TypeRef::Object(n) if schema.is_object(n) => Ok(()),
        other => validate_value_type(other, schema, ctx),
    }
}
