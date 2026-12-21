use scarf_schema::{ScalarKind, TypeRef};

use super::types::{go_scalar, go_type, to_pascal};

pub fn emit_wire_encode(out: &mut String, ty: &TypeRef, expr: &str, indent: &str) {
    match ty {
        TypeRef::Unit => {}
        TypeRef::Scalar(k) => ln!(out, "{indent}w.{}({expr})", wire_write_method(*k)),
        TypeRef::String | TypeRef::StrRef => ln!(out, "{indent}w.WriteString({expr})"),
        TypeRef::BytesRef => ln!(out, "{indent}w.WriteBytes({expr})"),
        TypeRef::Pod(_) | TypeRef::Record(_) | TypeRef::Enum(_) => {
            if expr.starts_with('*') {
                ln!(out, "{indent}({expr}).wireEncode(w)");
            } else {
                ln!(out, "{indent}{expr}.wireEncode(w)");
            }
        }
        TypeRef::Option(inner) => {
            ln!(out, "{indent}if {expr} == nil {{");
            ln!(out, "{indent}\tw.WriteU8(0)");
            ln!(out, "{indent}}} else {{");
            ln!(out, "{indent}\tw.WriteU8(1)");
            emit_wire_encode(out, inner, &format!("*{expr}"), &format!("{indent}\t"));
            ln!(out, "{indent}}}");
        }
        TypeRef::Vec(inner) => {
            if matches!(inner.as_ref(), TypeRef::Scalar(ScalarKind::U8)) {
                ln!(out, "{indent}w.WriteBytes({expr})");
            } else {
                ln!(out, "{indent}w.WriteU32(uint32(len({expr})))");
                ln!(out, "{indent}for _, item := range {expr} {{");
                emit_wire_encode(out, inner, "item", &format!("{indent}\t"));
                ln!(out, "{indent}}}");
            }
        }
        other => panic!("unexpected wire encode type: {}", other.canonical_name()),
    }
}

#[derive(Clone, Copy)]
pub enum DecodeFail<'a> {
    Return(&'a str),
    Panic,
    StreamYieldErr { zero: &'a str, free_stmt: &'a str },
    StreamPanic { free_stmt: &'a str },
}

impl DecodeFail<'_> {
    fn emit(self, out: &mut String, indent: &str) {
        ln!(out, "{indent}if err != nil {{");
        match self {
            Self::Return(prefix) => ln!(out, "{indent}\treturn {prefix}err"),
            Self::Panic => ln!(out, "{indent}\tpanic(err)"),
            Self::StreamYieldErr { zero, free_stmt } => {
                ln!(out, "{indent}\t{free_stmt}");
                ln!(out, "{indent}\tyield({zero}, err)");
                ln!(out, "{indent}\treturn");
            }
            Self::StreamPanic { free_stmt } => {
                ln!(out, "{indent}\t{free_stmt}");
                ln!(out, "{indent}\tpanic(err)");
            }
        }
        ln!(out, "{indent}}}");
    }
}

pub fn emit_wire_decode(
    out: &mut String,
    ty: &TypeRef,
    target: &str,
    indent: &str,
    fail: DecodeFail<'_>,
) {
    match ty {
        TypeRef::Unit => {}
        TypeRef::Scalar(k) => {
            ln!(out, "{indent}{target}, err = r.{}()", wire_read_method(*k));
            fail.emit(out, indent);
        }
        TypeRef::String | TypeRef::StrRef => {
            ln!(out, "{indent}{target}, err = r.ReadString()");
            fail.emit(out, indent);
        }
        TypeRef::BytesRef => {
            ln!(out, "{indent}{target}, err = r.ReadBytesCopy()");
            fail.emit(out, indent);
        }
        TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n) => {
            ln!(out, "{indent}{target}, err = decode{}(r)", to_pascal(n));
            fail.emit(out, indent);
        }
        TypeRef::Option(inner) => {
            ln!(out, "{indent}{{");
            ln!(out, "{indent}\tvar tag uint8");
            ln!(out, "{indent}\ttag, err = r.ReadU8()");
            fail.emit(out, &format!("{indent}\t"));
            ln!(out, "{indent}\tif tag == 1 {{");
            ln!(out, "{indent}\t\tvar innerVal {}", go_type(inner));
            emit_wire_decode(out, inner, "innerVal", &format!("{indent}\t\t"), fail);
            ln!(out, "{indent}\t\t{target} = &innerVal");
            ln!(out, "{indent}\t}}");
            ln!(out, "{indent}}}");
        }
        TypeRef::Vec(inner) => {
            if matches!(inner.as_ref(), TypeRef::Scalar(ScalarKind::U8)) {
                ln!(out, "{indent}{target}, err = r.ReadBytesCopy()");
                fail.emit(out, indent);
            } else {
                ln!(out, "{indent}{{");
                ln!(out, "{indent}\tvar n uint32");
                ln!(out, "{indent}\tn, err = r.ReadU32()");
                fail.emit(out, &format!("{indent}\t"));
                ln!(out, "{indent}\tslice := make([]{}, n)", go_type(inner));
                ln!(out, "{indent}\tfor i := range slice {{");
                emit_wire_decode(out, inner, "slice[i]", &format!("{indent}\t\t"), fail);
                ln!(out, "{indent}\t}}");
                ln!(out, "{indent}\t{target} = slice");
                ln!(out, "{indent}}}");
            }
        }
        other => panic!("unexpected wire decode type: {}", other.canonical_name()),
    }
}

fn wire_write_method(k: ScalarKind) -> &'static str {
    match k {
        ScalarKind::Bool => "WriteBool",
        ScalarKind::I8 => "WriteI8",
        ScalarKind::U8 => "WriteU8",
        ScalarKind::I16 => "WriteI16",
        ScalarKind::U16 => "WriteU16",
        ScalarKind::I32 => "WriteI32",
        ScalarKind::U32 => "WriteU32",
        ScalarKind::I64 => "WriteI64",
        ScalarKind::U64 => "WriteU64",
        ScalarKind::Isize => "WriteIsize",
        ScalarKind::Usize => "WriteUsize",
        ScalarKind::F32 => "WriteF32",
        ScalarKind::F64 => "WriteF64",
    }
}

fn wire_read_method(k: ScalarKind) -> &'static str {
    match k {
        ScalarKind::Bool => "ReadBool",
        ScalarKind::I8 => "ReadI8",
        ScalarKind::U8 => "ReadU8",
        ScalarKind::I16 => "ReadI16",
        ScalarKind::U16 => "ReadU16",
        ScalarKind::I32 => "ReadI32",
        ScalarKind::U32 => "ReadU32",
        ScalarKind::I64 => "ReadI64",
        ScalarKind::U64 => "ReadU64",
        ScalarKind::Isize => "ReadIsize",
        ScalarKind::Usize => "ReadUsize",
        ScalarKind::F32 => "ReadF32",
        ScalarKind::F64 => "ReadF64",
    }
}

pub fn encode_go_scalar_to_uintptr(k: ScalarKind, expr: &str) -> String {
    match k {
        ScalarKind::Bool => format!("scarf.BoolToUintptr({expr})"),
        ScalarKind::F32 => format!("uintptr(math.Float32bits({expr}))"),
        ScalarKind::F64 => format!("uintptr(math.Float64bits({expr}))"),
        _ => format!("uintptr({expr})"),
    }
}

pub fn decode_go_scalar_from_uintptr(ty: &TypeRef, expr: &str, lib_expr: &str) -> String {
    match ty {
        TypeRef::Scalar(ScalarKind::Bool) => format!("{expr} != 0"),
        TypeRef::Scalar(ScalarKind::F32) => format!("math.Float32frombits(uint32({expr}))"),
        TypeRef::Scalar(ScalarKind::F64) => format!("math.Float64frombits(uint64({expr}))"),
        TypeRef::Scalar(k) => format!("{}({expr})", go_scalar(*k)),
        TypeRef::Object(n) => format!("new{}({lib_expr}, uint64({expr}))", to_pascal(n)),
        _ => unreachable!(),
    }
}
