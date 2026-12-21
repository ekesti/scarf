use std::collections::BTreeSet;

use scarf_schema::{
    CallbackDef, EnumDef, FieldDef, FuncDef, ObjectDef, ScalarKind, Schema, TypeRef, VariantKind,
};

use super::wire::{DecodeFail, emit_wire_decode, emit_wire_encode};

pub fn emit_callback_interface(out: &mut String, cb: &CallbackDef) {
    let go_name = to_pascal(&cb.name);
    ln!(out, "type {go_name} interface {{");
    for m in &cb.methods {
        let mname = to_pascal(&m.name);
        let params: Vec<String> = m
            .params
            .iter()
            .map(|p| format!("{} {}", go_param_name(&p.name), go_type(&p.ty)))
            .collect();
        let ret = go_return_decl(&m.ret);
        if ret.is_empty() {
            ln!(out, "\t{mname}({})", params.join(", "));
        } else {
            ln!(out, "\t{mname}({}) {ret}", params.join(", "));
        }
    }
    ln!(out, "}}\n");

    ln!(out, "func register{go_name}(impl {go_name}) uint64 {{");
    ln!(out, "\tif impl == nil {{");
    ln!(out, "\t\tpanic(\"scarf: nil {go_name} callback\")");
    ln!(out, "\t}}");
    ln!(
        out,
        "\treturn scarf.RegisterCallback(func(methodID uintptr, req []byte, w *scarf.WireWriter) error {{"
    );
    ln!(out, "\t\tswitch methodID {{");
    for (mid, m) in cb.methods.iter().enumerate() {
        let mname = to_pascal(&m.name);
        ln!(out, "\t\tcase {mid}:");
        let mut arg_names = Vec::with_capacity(m.params.len());
        if !m.params.is_empty() {
            ln!(out, "\t\t\tr := scarf.NewWireReader(req)");
            ln!(out, "\t\t\tvar err error");
        }
        for (pi, p) in m.params.iter().enumerate() {
            let vname = format!("arg{pi}");
            ln!(out, "\t\t\tvar {vname} {}", go_type(&p.ty));
            emit_wire_decode(out, &p.ty, &vname, "\t\t\t", DecodeFail::Return(""));
            arg_names.push(vname);
        }
        match &m.ret {
            TypeRef::Unit => {
                ln!(out, "\t\t\timpl.{mname}({})", arg_names.join(", "));
            }
            TypeRef::Result(ok_ty, err_ty) => {
                let is_unit_ok = matches!(ok_ty.as_ref(), TypeRef::Unit);
                if is_unit_ok {
                    ln!(out, "\t\t\tcbErr := impl.{mname}({})", arg_names.join(", "));
                } else {
                    ln!(
                        out,
                        "\t\t\tres, cbErr := impl.{mname}({})",
                        arg_names.join(", ")
                    );
                }
                ln!(out, "\t\t\tif cbErr != nil {{");
                match err_ty.as_ref() {
                    TypeRef::String => {
                        ln!(out, "\t\t\t\tw.WriteU8(1)");
                        ln!(out, "\t\t\t\tw.WriteString(cbErr.Error())");
                    }
                    TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n) => {
                        let gn = to_pascal(n);
                        ln!(out, "\t\t\t\tvar typedErr {gn}");
                        ln!(out, "\t\t\t\tif !errors.As(cbErr, &typedErr) {{");
                        ln!(out, "\t\t\t\t\treturn cbErr");
                        ln!(out, "\t\t\t\t}}");
                        ln!(out, "\t\t\t\tw.WriteU8(1)");
                        ln!(out, "\t\t\t\ttypedErr.wireEncode(w)");
                    }
                    other => {
                        panic!(
                            "unexpected callback Result error type: {}",
                            other.canonical_name()
                        )
                    }
                }
                ln!(out, "\t\t\t\treturn nil");
                ln!(out, "\t\t\t}}");
                ln!(out, "\t\t\tw.WriteU8(0)");
                if !is_unit_ok {
                    emit_wire_encode(out, ok_ty, "res", "\t\t\t");
                }
            }
            other => {
                ln!(out, "\t\t\tres := impl.{mname}({})", arg_names.join(", "));
                emit_wire_encode(out, other, "res", "\t\t\t");
            }
        }
        ln!(out, "\t\t\treturn nil");
    }
    ln!(out, "\t\tdefault:");
    ln!(
        out,
        "\t\t\treturn fmt.Errorf(\"scarf: unknown {go_name} method %d\", methodID)"
    );
    ln!(out, "\t\t}}");
    ln!(out, "\t}})");
    ln!(out, "}}\n");
}

pub fn emit_struct(out: &mut String, name: &str, fields: &[FieldDef], is_pod: bool, is_err: bool) {
    let go_name = to_pascal(name);
    ln!(out, "type {go_name} struct {{");
    if is_pod {
        ln!(out, "\t_ structs.HostLayout");
    }
    for f in fields {
        ln!(out, "\t{} {}", to_pascal(&f.name), go_type(&f.ty));
    }
    ln!(out, "}}\n");

    if is_err {
        ln!(
            out,
            "func (e {go_name}) Error() string {{ type plain {go_name}; return fmt.Sprintf(\"{go_name}: %+v\", plain(e)) }}\n"
        );
    }

    ln!(out, "func (v {go_name}) wireEncode(w *scarf.WireWriter) {{");
    for f in fields {
        emit_wire_encode(out, &f.ty, &format!("v.{}", to_pascal(&f.name)), "\t");
    }
    ln!(out, "}}\n");

    ln!(
        out,
        "func decode{go_name}(r *scarf.WireReader) ({go_name}, error) {{"
    );
    ln!(out, "\tvar out {go_name}");
    if !fields.is_empty() {
        ln!(out, "\tvar err error");
    }
    for f in fields {
        let target = format!("out.{}", to_pascal(&f.name));
        emit_wire_decode(out, &f.ty, &target, "\t", DecodeFail::Return("out, "));
    }
    ln!(out, "\treturn out, nil");
    ln!(out, "}}\n");
}

pub fn emit_enum(out: &mut String, en: &EnumDef, is_err: bool) {
    let go_name = to_pascal(&en.name);
    if !en.variants.is_empty()
        && en
            .variants
            .iter()
            .all(|v| matches!(v.kind, VariantKind::Unit))
    {
        ln!(out, "type {go_name} uint32\n");
        ln!(out, "const (");
        for (idx, v) in en.variants.iter().enumerate() {
            let v_name = format!("{go_name}{}", to_pascal(&v.name));
            ln!(out, "\t{v_name} {go_name} = {idx}");
        }
        ln!(out, ")\n");

        ln!(out, "func (v {go_name}) String() string {{");
        ln!(out, "\tswitch v {{");
        for v in &en.variants {
            let v_name = format!("{go_name}{}", to_pascal(&v.name));
            ln!(out, "\tcase {v_name}:");
            ln!(out, "\t\treturn {v_name:?}");
        }
        ln!(out, "\tdefault:");
        ln!(out, "\t\treturn fmt.Sprintf(\"{go_name}(%d)\", uint32(v))");
        ln!(out, "\t}}");
        ln!(out, "}}\n");

        if is_err {
            ln!(
                out,
                "func (v {go_name}) Error() string {{ return v.String() }}\n"
            );
        }

        ln!(
            out,
            "func (v {go_name}) wireEncode(w *scarf.WireWriter) {{ w.WriteU32(uint32(v)) }}\n"
        );
        ln!(
            out,
            "func decode{go_name}(r *scarf.WireReader) ({go_name}, error) {{"
        );
        ln!(out, "\ttag, err := r.ReadU32()");
        ln!(out, "\tif err != nil {{");
        ln!(out, "\t\treturn 0, err");
        ln!(out, "\t}}");
        ln!(out, "\tif tag >= {} {{", en.variants.len());
        ln!(
            out,
            "\t\treturn 0, fmt.Errorf(\"unknown {go_name} variant tag: %d\", tag)"
        );
        ln!(out, "\t}}");
        ln!(out, "\treturn {go_name}(tag), nil");
        ln!(out, "}}\n");
        return;
    }

    let marker = format!("is{go_name}");
    ln!(out, "type {go_name} interface {{");
    if is_err {
        ln!(out, "\terror");
    }
    ln!(out, "\t{marker}()");
    ln!(out, "\twireEncode(w *scarf.WireWriter)");
    ln!(out, "}}\n");

    for (idx, v) in en.variants.iter().enumerate() {
        let v_type = format!("{go_name}{}", to_pascal(&v.name));
        match &v.kind {
            VariantKind::Unit => {
                ln!(out, "type {v_type} struct{{}}\n");
                ln!(out, "func ({v_type}) {marker}() {{}}");
                if is_err {
                    ln!(
                        out,
                        "func ({v_type}) Error() string {{ return {v_type:?} }}"
                    );
                }
                ln!(
                    out,
                    "func ({v_type}) wireEncode(w *scarf.WireWriter) {{ w.WriteU32({idx}) }}\n"
                );
            }
            VariantKind::Tuple(ty) => {
                ln!(out, "type {v_type} struct {{");
                ln!(out, "\tValue {}", go_type(ty));
                ln!(out, "}}\n");
                ln!(out, "func ({v_type}) {marker}() {{}}");
                if is_err {
                    ln!(
                        out,
                        "func (v {v_type}) Error() string {{ return fmt.Sprintf(\"{v_type}: %v\", v.Value) }}"
                    );
                }
                ln!(out, "func (v {v_type}) wireEncode(w *scarf.WireWriter) {{");
                ln!(out, "\tw.WriteU32({idx})");
                emit_wire_encode(out, ty, "v.Value", "\t");
                ln!(out, "}}\n");
            }
            VariantKind::Struct(fields) => {
                ln!(out, "type {v_type} struct {{");
                for f in fields {
                    ln!(out, "\t{} {}", to_pascal(&f.name), go_type(&f.ty));
                }
                ln!(out, "}}\n");
                ln!(out, "func ({v_type}) {marker}() {{}}");
                if is_err {
                    ln!(
                        out,
                        "func (v {v_type}) Error() string {{ type plain {v_type}; return fmt.Sprintf(\"{v_type}: %+v\", plain(v)) }}"
                    );
                }
                ln!(out, "func (v {v_type}) wireEncode(w *scarf.WireWriter) {{");
                ln!(out, "\tw.WriteU32({idx})");
                for f in fields {
                    emit_wire_encode(out, &f.ty, &format!("v.{}", to_pascal(&f.name)), "\t");
                }
                ln!(out, "}}\n");
            }
        }
    }

    ln!(
        out,
        "func decode{go_name}(r *scarf.WireReader) ({go_name}, error) {{"
    );
    ln!(out, "\ttag, err := r.ReadU32()");
    ln!(out, "\tif err != nil {{");
    ln!(out, "\t\treturn nil, err");
    ln!(out, "\t}}");
    ln!(out, "\tswitch tag {{");
    for (idx, v) in en.variants.iter().enumerate() {
        let v_type = format!("{go_name}{}", to_pascal(&v.name));
        ln!(out, "\tcase {idx}:");
        match &v.kind {
            VariantKind::Unit => ln!(out, "\t\treturn {v_type}{{}}, nil"),
            VariantKind::Tuple(ty) => {
                ln!(out, "\t\tvar out {v_type}");
                emit_wire_decode(out, ty, "out.Value", "\t\t", DecodeFail::Return("nil, "));
                ln!(out, "\t\treturn out, nil");
            }
            VariantKind::Struct(fields) => {
                ln!(out, "\t\tvar out {v_type}");
                for f in fields {
                    let target = format!("out.{}", to_pascal(&f.name));
                    emit_wire_decode(out, &f.ty, &target, "\t\t", DecodeFail::Return("nil, "));
                }
                ln!(out, "\t\treturn out, nil");
            }
        }
    }
    ln!(out, "\tdefault:");
    ln!(
        out,
        "\t\treturn nil, fmt.Errorf(\"unknown {go_name} variant tag: %d\", tag)"
    );
    ln!(out, "\t}}");
    ln!(out, "}}\n");
}

pub fn func_signature_parts(f: &FuncDef, receiver: Option<&ObjectDef>) -> (String, String, String) {
    match (receiver, &f.owner) {
        (Some(obj), _) => (
            format!("(o *{})", to_pascal(&obj.name)),
            "o.lib".to_string(),
            to_pascal(&f.name),
        ),
        (None, Some(owner)) => {
            let oname = to_pascal(owner);
            let mname = if f.name == "new" {
                format!("New{oname}")
            } else {
                format!("{oname}{}", to_pascal(&f.name))
            };
            ("(l *Library)".to_string(), "l".to_string(), mname)
        }
        (None, None) => (
            "(l *Library)".to_string(),
            "l".to_string(),
            to_pascal(&f.name),
        ),
    }
}

pub fn go_scalar(k: ScalarKind) -> &'static str {
    match k {
        ScalarKind::Bool => "bool",
        ScalarKind::I8 => "int8",
        ScalarKind::U8 => "uint8",
        ScalarKind::I16 => "int16",
        ScalarKind::U16 => "uint16",
        ScalarKind::I32 => "int32",
        ScalarKind::U32 => "uint32",
        ScalarKind::I64 => "int64",
        ScalarKind::U64 => "uint64",
        ScalarKind::Isize => "int",
        ScalarKind::Usize => "uint",
        ScalarKind::F32 => "float32",
        ScalarKind::F64 => "float64",
    }
}

pub fn go_type(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Unit => String::new(),
        TypeRef::Scalar(k) => go_scalar(*k).to_string(),
        TypeRef::String | TypeRef::StrRef => "string".to_string(),
        TypeRef::BytesRef | TypeRef::BytesMutRef => "[]byte".to_string(),
        TypeRef::PodSliceRef(n) | TypeRef::PodSliceMutRef(n) => format!("[]{}", to_pascal(n)),
        TypeRef::OwnedBytes => "*scarf.OwnedBytes".to_string(),
        TypeRef::Vec(inner) => format!("[]{}", go_type(inner)),
        TypeRef::Option(inner) => format!("*{}", go_type(inner)),
        TypeRef::Pod(n)
        | TypeRef::Record(n)
        | TypeRef::Enum(n)
        | TypeRef::CallbackRef(n)
        | TypeRef::CallbackOwned(n) => to_pascal(n),
        TypeRef::Object(n) | TypeRef::ObjectRef(n) => format!("*{}", to_pascal(n)),
        TypeRef::Result(..) | TypeRef::Iter(..) | TypeRef::Stream(..) => {
            unreachable!("Result/Iter/Stream handled by function emitter")
        }
    }
}

pub fn go_return_decl(ty: &TypeRef) -> String {
    match ty {
        TypeRef::Unit => String::new(),
        TypeRef::Result(ok, _) => match ok.as_ref() {
            TypeRef::Unit => "error".to_string(),
            other => format!("({}, error)", go_type(other)),
        },
        other => go_type(other),
    }
}

pub fn go_zero_expr(ty: &TypeRef, unit_enums: &BTreeSet<String>) -> String {
    match ty {
        TypeRef::Scalar(ScalarKind::Bool) => "false".to_string(),
        TypeRef::Scalar(_) => "0".to_string(),
        TypeRef::String => "\"\"".to_string(),
        TypeRef::Pod(n) | TypeRef::Record(n) => format!("{}{{}}", to_pascal(n)),
        TypeRef::Enum(n) if unit_enums.contains(n) => "0".to_string(),
        _ => "nil".to_string(),
    }
}

pub fn collect_unit_enum_names(schema: &Schema) -> BTreeSet<String> {
    schema
        .enums
        .iter()
        .filter(|en| {
            !en.variants.is_empty()
                && en
                    .variants
                    .iter()
                    .all(|v| matches!(v.kind, VariantKind::Unit))
        })
        .map(|en| en.name.clone())
        .collect()
}

pub fn result_err_type(ty: &TypeRef) -> Option<&TypeRef> {
    match ty {
        TypeRef::Result(_, err) => Some(err.as_ref()),
        TypeRef::Iter(inner) | TypeRef::Stream(inner) => match inner.as_ref() {
            TypeRef::Result(_, err) => Some(err.as_ref()),
            _ => None,
        },
        _ => None,
    }
}

pub fn collect_error_type_names(schema: &Schema) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let rets = schema.all_functions().map(|f| &f.ret).chain(
        schema
            .callbacks
            .iter()
            .flat_map(|c| c.methods.iter().map(|m| &m.ret)),
    );
    for ret in rets {
        if let Some(TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n)) = result_err_type(ret)
        {
            set.insert(n.clone());
        }
    }
    set
}

pub fn default_env_var(lib_name: &str) -> String {
    let upper: String = lib_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("SCARF_{upper}_LIB")
}

pub fn sym_field_name(f: &FuncDef) -> String {
    match &f.owner {
        Some(o) => format!("sym{}{}", to_pascal(o), to_pascal(&f.name)),
        None => format!("symFn{}", to_pascal(&f.name)),
    }
}

pub fn to_pascal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for part in s.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

pub fn go_param_name(s: &str) -> String {
    let p = to_pascal(s);
    let mut chars = p.chars();
    let camel = match chars.next() {
        Some(c) => c.to_lowercase().to_string() + chars.as_str(),
        None => "arg".to_string(),
    };
    match camel.as_str() {
        "type" | "func" | "map" | "chan" | "range" | "select" | "interface" | "struct"
        | "package" | "import" | "var" | "const" | "go" | "defer" | "return" | "len" | "cap"
        | "err" | "frame" | "w" | "r" | "l" | "o" | "ctx" | "res" | "outBuf" | "futHandle"
        | "status" | "scarf" | "yield" | "stream" | "streamHandle" | "startStatus"
        | "startErrBuf" => {
            format!("{camel}Arg")
        }
        _ => camel,
    }
}
