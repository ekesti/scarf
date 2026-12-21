#![forbid(unsafe_code)]

pub mod hash;
pub mod parse;
mod validate;

use std::fmt;

use proc_macro2::Span;
use syn::spanned::Spanned;

pub use self::validate::validate;
pub(crate) use self::validate::validate_with_spans;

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

    pub fn all_functions(&self) -> impl Iterator<Item = &FuncDef> {
        self.functions
            .iter()
            .chain(self.objects.iter().flat_map(|o| o.methods.iter()))
    }

    pub fn runtime_symbol(&self, suffix: &str) -> String {
        format!("__scarf_{}_{suffix}", self.module_name)
    }

    pub fn object_drop_symbol(&self, object_name: &str) -> String {
        format!("__scarf_{}_drop_{object_name}", self.module_name)
    }

    pub fn func_symbol(&self, f: &FuncDef) -> String {
        match &f.owner {
            Some(owner) => format!("__scarf_{}_method_{owner}_{}", self.module_name, f.name),
            None => format!("__scarf_{}_fn_{}", self.module_name, f.name),
        }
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
    pub fn is_sync_iter(&self) -> bool {
        matches!(self.ret, TypeRef::Iter(_))
    }

    pub fn is_async_stream(&self) -> bool {
        matches!(self.ret, TypeRef::Stream(_))
    }

    pub fn is_stream(&self) -> bool {
        self.is_sync_iter() || self.is_async_stream()
    }

    pub fn takes_ctx(&self) -> bool {
        self.is_async || self.is_async_stream()
    }

    pub fn has_wire_params(&self) -> bool {
        self.params.iter().any(|p| p.ty.is_wire_param())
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
        if self.is_async || self.is_stream() {
            // out_handle, out_err
            n += 2;
        } else {
            n += match self.return_kind() {
                ReturnKind::Scalar(_) => 2, // out_ret, out_err
                ReturnKind::Unit
                | ReturnKind::OwnedBytes
                | ReturnKind::Wire(_)
                | ReturnKind::Result(..) => 1, // out_err / out_buf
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
    Vec(Box<Self>),
    Option(Box<Self>),
    Pod(String),
    Record(String),
    Enum(String),
    Object(String),
    ObjectRef(String),
    CallbackRef(String),
    CallbackOwned(String),
    Result(Box<Self>, Box<Self>),
    Iter(Box<Self>),
    Stream(Box<Self>),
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
        !self.is_direct_param()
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
            Self::Result(ok, err) => {
                format!("Result<{},{}>", ok.canonical_name(), err.canonical_name())
            }
            Self::Iter(t) => format!("Iter<{}>", t.canonical_name()),
            Self::Stream(t) => format!("Stream<{}>", t.canonical_name()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SchemaError {
    pub message: String,
    pub span: Option<Span>,
}

impl SchemaError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            span: None,
        }
    }

    pub fn spanned(node: &impl Spanned, msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            span: Some(node.span()),
        }
    }

    pub fn with_span(mut self, span: Option<Span>) -> Self {
        if self.span.is_none() {
            self.span = span;
        }
        self
    }
}

impl PartialEq for SchemaError {
    fn eq(&self, other: &Self) -> bool {
        self.message == other.message
    }
}

impl Eq for SchemaError {}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SchemaError {}
