use std::collections::BTreeSet;

use scarf_schema::{FuncDef, ObjectDef, ReturnKind, TypeRef};

use super::types::{
    func_signature_parts, go_param_name, go_return_decl, go_type, go_zero_expr, sym_field_name,
    to_pascal,
};
use super::wire::{
    DecodeFail, decode_go_scalar_from_uintptr, emit_wire_decode, emit_wire_encode,
    encode_go_scalar_to_uintptr,
};

pub fn emit_func(
    out: &mut String,
    f: &FuncDef,
    receiver: Option<&ObjectDef>,
    may_reenter: bool,
    unit_enums: &BTreeSet<String>,
) {
    if f.is_async {
        emit_async_func(out, f, receiver, unit_enums);
    } else if f.is_stream() {
        emit_stream_func(out, f, receiver, may_reenter, unit_enums);
    } else {
        emit_sync_func(out, f, receiver, may_reenter, unit_enums);
    }
    if receiver.is_none() {
        emit_pkg_func(out, f, unit_enums);
    }
}

fn stream_parts(f: &FuncDef) -> (bool, &TypeRef, Option<&TypeRef>, bool) {
    let (is_async_stream, item_ty) = match &f.ret {
        TypeRef::Iter(inner) => (false, inner.as_ref()),
        TypeRef::Stream(inner) => (true, inner.as_ref()),
        _ => unreachable!("stream_parts called on non-stream function"),
    };
    let (ok_ty, err_ty) = match item_ty {
        TypeRef::Result(ok, err) => (ok.as_ref(), Some(err.as_ref())),
        other => (other, None),
    };
    let is_seq2 = is_async_stream || err_ty.is_some();
    (is_async_stream, ok_ty, err_ty, is_seq2)
}

fn emit_pkg_func(out: &mut String, f: &FuncDef, unit_enums: &BTreeSet<String>) {
    let (_, _, method_name) = func_signature_parts(f, None);
    let mut param_decls = Vec::new();
    let mut call_args = Vec::new();
    if f.takes_ctx() {
        param_decls.push("ctx context.Context".to_string());
        call_args.push("ctx".to_string());
    }
    for p in &f.params {
        let pname = go_param_name(&p.name);
        param_decls.push(format!("{pname} {}", go_type(&p.ty)));
        call_args.push(pname);
    }

    if f.is_stream() {
        let (_, ok_ty, _, is_seq2) = stream_parts(f);
        let ok_go = go_type(ok_ty);
        if is_seq2 {
            let zero_val = go_zero_expr(ok_ty, unit_enums);
            ln!(
                out,
                "func {method_name}({}) iter.Seq2[{ok_go}, error] {{",
                param_decls.join(", ")
            );
            ln!(out, "\treturn func(yield func({ok_go}, error) bool) {{");
            ln!(out, "\t\tlib, err := loadDefault()");
            ln!(out, "\t\tif err != nil {{");
            ln!(out, "\t\t\tyield({zero_val}, err)");
            ln!(out, "\t\t\treturn");
            ln!(out, "\t\t}}");
            ln!(
                out,
                "\t\tlib.{method_name}({})(yield)",
                call_args.join(", ")
            );
            ln!(out, "\t}}");
            ln!(out, "}}\n");
        } else {
            ln!(
                out,
                "func {method_name}({}) iter.Seq[{ok_go}] {{",
                param_decls.join(", ")
            );
            ln!(
                out,
                "\treturn defaultLibrary().{method_name}({})",
                call_args.join(", ")
            );
            ln!(out, "}}\n");
        }
        return;
    }

    let returns_err = f.is_async || matches!(&f.ret, TypeRef::Result(..));
    let ret_decl = if f.is_async {
        let ok_ty = match &f.ret {
            TypeRef::Result(ok, _) => ok.as_ref(),
            other => other,
        };
        match ok_ty {
            TypeRef::Unit => "error".to_string(),
            other => format!("({}, error)", go_type(other)),
        }
    } else {
        go_return_decl(&f.ret)
    };

    if ret_decl.is_empty() {
        ln!(out, "func {method_name}({}) {{", param_decls.join(", "));
    } else {
        ln!(
            out,
            "func {method_name}({}) {ret_decl} {{",
            param_decls.join(", ")
        );
    }

    if returns_err {
        let ok_ty = match &f.ret {
            TypeRef::Result(ok, _) => ok.as_ref(),
            other => other,
        };
        let zero_ret = result_zero_prefix(ok_ty, unit_enums);
        ln!(out, "\tlib, err := loadDefault()");
        ln!(out, "\tif err != nil {{");
        ln!(out, "\t\treturn {zero_ret}err");
        ln!(out, "\t}}");
        ln!(out, "\treturn lib.{method_name}({})", call_args.join(", "));
    } else if matches!(&f.ret, TypeRef::Unit) {
        ln!(
            out,
            "\tdefaultLibrary().{method_name}({})",
            call_args.join(", ")
        );
    } else {
        ln!(
            out,
            "\treturn defaultLibrary().{method_name}({})",
            call_args.join(", ")
        );
    }
    ln!(out, "}}\n");
}

fn emit_borrow_handles(
    out: &mut String,
    f: &FuncDef,
    closed_stmt: &str,
    nil_stmt: &str,
    defer_release: bool,
    indent: &str,
) -> Vec<String> {
    let mut releases = Vec::new();
    if f.has_self {
        ln!(out, "{indent}selfRaw, ok := o.h.Borrow()");
        ln!(out, "{indent}if !ok {{");
        for line in closed_stmt.lines() {
            ln!(out, "{indent}\t{line}");
        }
        ln!(out, "{indent}}}");
        if defer_release {
            ln!(out, "{indent}defer o.h.Release()");
        } else {
            releases.push("o.h.Release()".to_string());
        }
    }
    for (i, p) in f.params.iter().enumerate() {
        if matches!(p.ty, TypeRef::ObjectRef(_)) {
            let pname = go_param_name(&p.name);
            ln!(out, "{indent}if {pname} == nil {{");
            if !defer_release {
                for rel in &releases {
                    ln!(out, "{indent}\t{rel}");
                }
            }
            for line in nil_stmt.lines() {
                ln!(out, "{indent}\t{line}");
            }
            ln!(out, "{indent}}}");
            ln!(out, "{indent}objRaw{i}, ok{i} := {pname}.h.Borrow()");
            ln!(out, "{indent}if !ok{i} {{");
            if !defer_release {
                for rel in &releases {
                    ln!(out, "{indent}\t{rel}");
                }
            }
            for line in closed_stmt.lines() {
                ln!(out, "{indent}\t{line}");
            }
            ln!(out, "{indent}}}");
            if defer_release {
                ln!(out, "{indent}defer {pname}.h.Release()");
            } else {
                releases.push(format!("{pname}.h.Release()"));
            }
        }
    }
    releases
}

fn emit_marshal_args(out: &mut String, f: &FuncDef, indent: &str) -> (usize, Vec<String>) {
    let mut arg_idx = 0usize;
    let mut keep_alives = Vec::new();
    let mut deferred_unregisters = Vec::new();

    if f.has_self {
        ln!(out, "{indent}frame.Args[{arg_idx}] = uintptr(selfRaw)");
        arg_idx += 1;
    }

    for (i, p) in f.params.iter().enumerate() {
        let pname = go_param_name(&p.name);
        match &p.ty {
            TypeRef::Scalar(k) => {
                ln!(
                    out,
                    "{indent}frame.Args[{arg_idx}] = {}",
                    encode_go_scalar_to_uintptr(*k, &pname)
                );
                arg_idx += 1;
            }
            TypeRef::StrRef => {
                ln!(
                    out,
                    "{indent}frame.Args[{arg_idx}] = scarf.Ptr(unsafe.Pointer(unsafe.StringData({pname})))"
                );
                ln!(
                    out,
                    "{indent}frame.Args[{}] = uintptr(len({pname}))",
                    arg_idx + 1
                );
                keep_alives.push(pname);
                arg_idx += 2;
            }
            TypeRef::BytesRef
            | TypeRef::BytesMutRef
            | TypeRef::PodSliceRef(_)
            | TypeRef::PodSliceMutRef(_) => {
                ln!(
                    out,
                    "{indent}frame.Args[{arg_idx}] = scarf.Ptr(unsafe.Pointer(unsafe.SliceData({pname})))"
                );
                ln!(
                    out,
                    "{indent}frame.Args[{}] = uintptr(len({pname}))",
                    arg_idx + 1
                );
                keep_alives.push(pname);
                arg_idx += 2;
            }
            TypeRef::ObjectRef(_) => {
                ln!(out, "{indent}frame.Args[{arg_idx}] = uintptr(objRaw{i})");
                arg_idx += 1;
            }
            TypeRef::CallbackRef(cb_name) => {
                let gn = to_pascal(cb_name);
                ln!(out, "{indent}cbID{i} := register{gn}({pname})");
                deferred_unregisters.push(format!("defer scarf.UnregisterCallback(cbID{i})"));
                ln!(out, "{indent}frame.Args[{arg_idx}] = uintptr(cbID{i})");
                arg_idx += 1;
            }
            TypeRef::CallbackOwned(cb_name) => {
                let gn = to_pascal(cb_name);
                ln!(out, "{indent}cbID{i} := register{gn}({pname})");
                ln!(out, "{indent}frame.Args[{arg_idx}] = uintptr(cbID{i})");
                arg_idx += 1;
            }
            _ => {}
        }
    }

    for stmt in deferred_unregisters {
        ln!(out, "{indent}{stmt}");
    }

    if f.has_wire_params() {
        ln!(out, "{indent}w := &frame.Wire");
        for p in &f.params {
            if p.ty.is_wire_param() {
                emit_wire_encode(out, &p.ty, &go_param_name(&p.name), indent);
            }
        }
        ln!(out, "{indent}wireBytes := w.Bytes()");
        ln!(
            out,
            "{indent}frame.Args[{arg_idx}] = scarf.Ptr(unsafe.Pointer(unsafe.SliceData(wireBytes)))"
        );
        ln!(
            out,
            "{indent}frame.Args[{}] = uintptr(len(wireBytes))",
            arg_idx + 1
        );
        keep_alives.push("wireBytes".to_string());
        arg_idx += 2;
    }

    (arg_idx, keep_alives)
}

fn emit_sync_func(
    out: &mut String,
    f: &FuncDef,
    receiver: Option<&ObjectDef>,
    may_reenter: bool,
    unit_enums: &BTreeSet<String>,
) {
    let (recv_decl, lib_expr, method_name) = func_signature_parts(f, receiver);
    let param_decls: Vec<String> = f
        .params
        .iter()
        .map(|p| format!("{} {}", go_param_name(&p.name), go_type(&p.ty)))
        .collect();

    ln!(
        out,
        "func {recv_decl} {method_name}({}) {} {{",
        param_decls.join(", "),
        go_return_decl(&f.ret)
    );

    let (closed_stmt, nil_stmt) = match &f.ret {
        TypeRef::Result(ok_ty, _) => {
            let z = result_zero_prefix(ok_ty, unit_enums);
            let ret = format!("return {z}scarf.ErrClosedHandle");
            (ret.clone(), ret)
        }
        _ => (
            "panic(\"object handle is closed\")".to_string(),
            "panic(\"nil object handle\")".to_string(),
        ),
    };
    let _ = emit_borrow_handles(out, f, &closed_stmt, &nil_stmt, true, "\t");

    ln!(out, "\tframe := scarf.AcquireFrame()");
    ln!(out, "\tdefer scarf.ReleaseFrame(frame)");

    let (mut arg_idx, keep_alives) = emit_marshal_args(out, f, "\t");
    let sym_field = sym_field_name(f);

    if matches!(f.return_kind(), ReturnKind::Scalar(_)) {
        ln!(
            out,
            "\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.Ret))"
        );
        arg_idx += 1;
    }
    ln!(
        out,
        "\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.OutBuf))"
    );
    arg_idx += 1;

    let call_fn = if may_reenter { "CallReenter" } else { "Call" };
    ln!(
        out,
        "\tstatus := scarf.{call_fn}({lib_expr}.{sym_field}, frame.Args[:{arg_idx}])"
    );
    for v in &keep_alives {
        ln!(out, "\truntime.KeepAlive({v})");
    }

    match f.return_kind() {
        ReturnKind::Result(ok_ty, err_ty) => {
            let zero_ret = result_zero_prefix(ok_ty, unit_enums);
            ln!(out, "\tswitch status {{");
            ln!(out, "\tcase scarf.StatusOK:");
            emit_ok_decode(out, ok_ty, &lib_expr, &zero_ret, "frame.OutBuf");
            ln!(out, "\tcase scarf.StatusErr:");
            ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf(frame.OutBuf)");
            ln!(out, "\t\tr := scarf.NewWireReader(frame.OutBuf.Bytes())");
            emit_error_decode(out, err_ty, &zero_ret);
            ln!(out, "\tcase scarf.StatusPanic:");
            ln!(
                out,
                "\t\treturn {zero_ret}{lib_expr}.base.TakePanic(frame.OutBuf)"
            );
            ln!(out, "\tdefault:");
            ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf(frame.OutBuf)");
            ln!(
                out,
                "\t\treturn {zero_ret}scarf.UnexpectedStatusError(status)"
            );
            ln!(out, "\t}}");
        }
        kind => {
            ln!(out, "\tif status == scarf.StatusPanic {{");
            ln!(out, "\t\tpanic({lib_expr}.base.TakePanic(frame.OutBuf))");
            ln!(out, "\t}}");
            match kind {
                ReturnKind::Unit => {}
                ReturnKind::Scalar(ty) => {
                    ln!(
                        out,
                        "\treturn {}",
                        decode_go_scalar_from_uintptr(ty, "frame.Ret", &lib_expr)
                    );
                }
                ReturnKind::OwnedBytes => {
                    ln!(out, "\treturn {lib_expr}.base.TakeOwnedBytes(frame.OutBuf)");
                }
                ReturnKind::Wire(ty) => {
                    ln!(out, "\tdefer {lib_expr}.base.FreeBuf(frame.OutBuf)");
                    ln!(out, "\tr := scarf.NewWireReader(frame.OutBuf.Bytes())");
                    ln!(out, "\tvar out {}", go_type(ty));
                    ln!(out, "\tvar err error");
                    emit_wire_decode(out, ty, "out", "\t", DecodeFail::Panic);
                    ln!(out, "\treturn out");
                }
                ReturnKind::Result(..) => unreachable!(),
            }
        }
    }

    ln!(out, "}}\n");
}

fn emit_async_func(
    out: &mut String,
    f: &FuncDef,
    receiver: Option<&ObjectDef>,
    unit_enums: &BTreeSet<String>,
) {
    let (recv_decl, lib_expr, method_name) = func_signature_parts(f, receiver);
    let mut param_decls = vec!["ctx context.Context".to_string()];
    for p in &f.params {
        param_decls.push(format!("{} {}", go_param_name(&p.name), go_type(&p.ty)));
    }

    let (ok_ty, err_ty) = match &f.ret {
        TypeRef::Result(ok, err) => (ok.as_ref(), Some(err.as_ref())),
        other => (other, None),
    };
    let ret_decl = match ok_ty {
        TypeRef::Unit => "error".to_string(),
        other => format!("({}, error)", go_type(other)),
    };
    let zero_ret = result_zero_prefix(ok_ty, unit_enums);

    ln!(
        out,
        "func {recv_decl} {method_name}({}) {ret_decl} {{",
        param_decls.join(", ")
    );
    ln!(out, "\tif err := ctx.Err(); err != nil {{");
    ln!(out, "\t\treturn {zero_ret}err");
    ln!(out, "\t}}");

    let closed_stmt = format!("return {zero_ret}scarf.ErrClosedHandle");
    let releases = emit_borrow_handles(out, f, &closed_stmt, &closed_stmt, false, "\t");

    ln!(out, "\tframe := scarf.AcquireFrame()");
    let (mut arg_idx, keep_alives) = emit_marshal_args(out, f, "\t");

    ln!(
        out,
        "\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.Ret))"
    );
    arg_idx += 1;
    ln!(
        out,
        "\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.OutBuf))"
    );
    arg_idx += 1;

    let sym_field = sym_field_name(f);
    ln!(
        out,
        "\tstartStatus := scarf.Call({lib_expr}.{sym_field}, frame.Args[:{arg_idx}])"
    );
    for v in &keep_alives {
        ln!(out, "\truntime.KeepAlive({v})");
    }
    for rel in releases.into_iter().rev() {
        ln!(out, "\t{rel}");
    }
    ln!(out, "\tfutHandle := uint64(frame.Ret)");
    ln!(out, "\tstartErrBuf := frame.OutBuf");
    ln!(out, "\tscarf.ReleaseFrame(frame)");

    ln!(out, "\tif startStatus == scarf.StatusPanic {{");
    ln!(
        out,
        "\t\treturn {zero_ret}{lib_expr}.base.TakePanic(startErrBuf)"
    );
    ln!(out, "\t}}");

    ln!(
        out,
        "\tstatus, outBuf, err := {lib_expr}.base.AwaitFuture(ctx, futHandle)"
    );
    ln!(out, "\tif err != nil {{");
    ln!(out, "\t\treturn {zero_ret}err");
    ln!(out, "\t}}");

    ln!(out, "\tswitch status {{");
    ln!(out, "\tcase scarf.StatusOK:");
    emit_ok_decode(out, ok_ty, &lib_expr, &zero_ret, "outBuf");
    if let Some(et) = err_ty {
        ln!(out, "\tcase scarf.StatusErr:");
        ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf(outBuf)");
        ln!(out, "\t\tr := scarf.NewWireReader(outBuf.Bytes())");
        emit_error_decode(out, et, &zero_ret);
    }
    ln!(out, "\tcase scarf.StatusPanic:");
    ln!(
        out,
        "\t\treturn {zero_ret}{lib_expr}.base.TakePanic(outBuf)"
    );
    ln!(out, "\tdefault:");
    ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf(outBuf)");
    ln!(
        out,
        "\t\treturn {zero_ret}scarf.UnexpectedStatusError(status)"
    );
    ln!(out, "\t}}");
    ln!(out, "}}\n");
}

fn emit_stream_func(
    out: &mut String,
    f: &FuncDef,
    receiver: Option<&ObjectDef>,
    may_reenter: bool,
    unit_enums: &BTreeSet<String>,
) {
    let (recv_decl, lib_expr, method_name) = func_signature_parts(f, receiver);
    let (is_async_stream, ok_ty, err_ty, is_seq2) = stream_parts(f);
    let ok_go = go_type(ok_ty);
    let zero_val = go_zero_expr(ok_ty, unit_enums);

    let mut param_decls = Vec::new();
    if is_async_stream {
        param_decls.push("ctx context.Context".to_string());
    }
    for p in &f.params {
        param_decls.push(format!("{} {}", go_param_name(&p.name), go_type(&p.ty)));
    }

    let ret_decl = if is_seq2 {
        format!("iter.Seq2[{ok_go}, error]")
    } else {
        format!("iter.Seq[{ok_go}]")
    };
    let yield_sig = if is_seq2 {
        format!("func({ok_go}, error) bool")
    } else {
        format!("func({ok_go}) bool")
    };

    ln!(
        out,
        "func {recv_decl} {method_name}({}) {ret_decl} {{",
        param_decls.join(", ")
    );
    ln!(out, "\treturn func(yield {yield_sig}) {{");

    if is_async_stream {
        ln!(out, "\t\tif err := ctx.Err(); err != nil {{");
        ln!(out, "\t\t\tyield({zero_val}, err)");
        ln!(out, "\t\t\treturn");
        ln!(out, "\t\t}}");
    }

    let (closed_stmt, nil_stmt) = if is_seq2 {
        let s = format!("yield({zero_val}, scarf.ErrClosedHandle)\nreturn");
        (s.clone(), s)
    } else {
        (
            "panic(\"object handle is closed\")".to_string(),
            "panic(\"nil object handle\")".to_string(),
        )
    };
    let releases = emit_borrow_handles(out, f, &closed_stmt, &nil_stmt, false, "\t\t");

    ln!(out, "\t\tframe := scarf.AcquireFrame()");
    let (mut arg_idx, keep_alives) = emit_marshal_args(out, f, "\t\t");

    ln!(
        out,
        "\t\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.Ret))"
    );
    arg_idx += 1;
    ln!(
        out,
        "\t\tframe.Args[{arg_idx}] = uintptr(unsafe.Pointer(&frame.OutBuf))"
    );
    arg_idx += 1;

    let sym_field = sym_field_name(f);
    let call_fn = if may_reenter { "CallReenter" } else { "Call" };
    ln!(
        out,
        "\t\tstartStatus := scarf.{call_fn}({lib_expr}.{sym_field}, frame.Args[:{arg_idx}])"
    );
    for v in &keep_alives {
        ln!(out, "\t\truntime.KeepAlive({v})");
    }
    for rel in releases.into_iter().rev() {
        ln!(out, "\t\t{rel}");
    }
    ln!(out, "\t\tstreamHandle := uint64(frame.Ret)");
    ln!(out, "\t\tstartErrBuf := frame.OutBuf");
    ln!(out, "\t\tscarf.ReleaseFrame(frame)");

    ln!(out, "\t\tif startStatus == scarf.StatusPanic {{");
    emit_stream_abort(
        out,
        "\t\t\t",
        is_seq2,
        &zero_val,
        &format!("{lib_expr}.base.TakePanic(startErrBuf)"),
    );
    ln!(out, "\t\t}}");

    if is_async_stream {
        ln!(
            out,
            "\t\tstream := {lib_expr}.base.NewAsyncStream(streamHandle)"
        );
        ln!(out, "\t\tdefer stream.Close()");
        ln!(out, "\t\tfor {{");
        ln!(out, "\t\t\tstatus, outBuf, err := stream.Next(ctx)");
        ln!(out, "\t\t\tif err != nil {{");
        ln!(out, "\t\t\t\tyield({zero_val}, err)");
        ln!(out, "\t\t\t\treturn");
        ln!(out, "\t\t\t}}");
    } else {
        ln!(out, "\t\tdefer {lib_expr}.base.DropFuture(streamHandle)");
        ln!(out, "\t\tfor {{");
        ln!(
            out,
            "\t\t\tstatus, outBuf := {lib_expr}.base.PollSyncStream(streamHandle)"
        );
    }

    let free_stmt = format!("{lib_expr}.base.FreeBuf(outBuf)");
    ln!(out, "\t\t\tswitch status {{");
    ln!(out, "\t\t\tcase scarf.StatusOK:");
    emit_stream_ok_yield(out, ok_ty, &lib_expr, &zero_val, &free_stmt, is_seq2);
    if let Some(et) = err_ty {
        ln!(out, "\t\t\tcase scarf.StatusErr:");
        emit_stream_err_yield(out, et, &zero_val, &free_stmt);
    }
    ln!(out, "\t\t\tcase scarf.StatusDone:");
    ln!(out, "\t\t\t\treturn");
    ln!(out, "\t\t\tcase scarf.StatusPanic:");
    emit_stream_abort(
        out,
        "\t\t\t\t",
        is_seq2,
        &zero_val,
        &format!("{lib_expr}.base.TakePanic(outBuf)"),
    );
    ln!(out, "\t\t\tdefault:");
    ln!(out, "\t\t\t\t{free_stmt}");
    emit_stream_abort(
        out,
        "\t\t\t\t",
        is_seq2,
        &zero_val,
        "scarf.UnexpectedStatusError(status)",
    );
    ln!(out, "\t\t\t}}");
    ln!(out, "\t\t}}");
    ln!(out, "\t}}");
    ln!(out, "}}\n");
}

fn emit_stream_abort(
    out: &mut String,
    indent: &str,
    is_seq2: bool,
    zero_val: &str,
    err_expr: &str,
) {
    if is_seq2 {
        ln!(out, "{indent}yield({zero_val}, {err_expr})");
        ln!(out, "{indent}return");
    } else {
        ln!(out, "{indent}panic({err_expr})");
    }
}

fn emit_stream_ok_yield(
    out: &mut String,
    ok_ty: &TypeRef,
    lib_expr: &str,
    zero_val: &str,
    free_stmt: &str,
    is_seq2: bool,
) {
    let yield_call = |expr: &str| {
        if is_seq2 {
            format!("yield({expr}, nil)")
        } else {
            format!("yield({expr})")
        }
    };
    match ok_ty {
        TypeRef::OwnedBytes => {
            ln!(
                out,
                "\t\t\t\tif !{} {{",
                yield_call(&format!("{lib_expr}.base.TakeOwnedBytes(outBuf)"))
            );
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
        TypeRef::Object(obj_name) => {
            let oname = to_pascal(obj_name);
            ln!(out, "\t\t\t\tr := scarf.NewWireReader(outBuf.Bytes())");
            ln!(out, "\t\t\t\traw, decErr := r.ReadU64()");
            ln!(out, "\t\t\t\t{free_stmt}");
            ln!(out, "\t\t\t\tif decErr != nil {{");
            emit_stream_abort(out, "\t\t\t\t\t", is_seq2, "nil", "decErr");
            ln!(out, "\t\t\t\t}}");
            ln!(
                out,
                "\t\t\t\tif !{} {{",
                yield_call(&format!("new{oname}({lib_expr}, raw)"))
            );
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
        _ => {
            ln!(out, "\t\t\t\tr := scarf.NewWireReader(outBuf.Bytes())");
            ln!(out, "\t\t\t\tvar out {}", go_type(ok_ty));
            ln!(out, "\t\t\t\tvar err error");
            let fail = if is_seq2 {
                DecodeFail::StreamYieldErr {
                    zero: zero_val,
                    free_stmt,
                }
            } else {
                DecodeFail::StreamPanic { free_stmt }
            };
            emit_wire_decode(out, ok_ty, "out", "\t\t\t\t", fail);
            ln!(out, "\t\t\t\t{free_stmt}");
            ln!(out, "\t\t\t\tif !{} {{", yield_call("out"));
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
    }
}

fn emit_stream_err_yield(out: &mut String, err_ty: &TypeRef, zero_val: &str, free_stmt: &str) {
    ln!(out, "\t\t\t\tr := scarf.NewWireReader(outBuf.Bytes())");
    match err_ty {
        TypeRef::String => {
            ln!(out, "\t\t\t\tmsg, decErr := r.ReadString()");
            ln!(out, "\t\t\t\t{free_stmt}");
            ln!(out, "\t\t\t\tif decErr != nil {{");
            ln!(out, "\t\t\t\t\tyield({zero_val}, decErr)");
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
            ln!(
                out,
                "\t\t\t\tif !yield({zero_val}, &scarf.RustError{{Message: msg}}) {{"
            );
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
        TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n) => {
            let gn = to_pascal(n);
            ln!(out, "\t\t\t\te, decErr := decode{gn}(r)");
            ln!(out, "\t\t\t\t{free_stmt}");
            ln!(out, "\t\t\t\tif decErr != nil {{");
            ln!(out, "\t\t\t\t\tyield({zero_val}, decErr)");
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
            ln!(out, "\t\t\t\tif !yield({zero_val}, e) {{");
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
        other => {
            ln!(out, "\t\t\t\tvar e {}", go_type(other));
            ln!(out, "\t\t\t\tvar err error");
            emit_wire_decode(
                out,
                other,
                "e",
                "\t\t\t\t",
                DecodeFail::StreamYieldErr {
                    zero: zero_val,
                    free_stmt,
                },
            );
            ln!(out, "\t\t\t\t{free_stmt}");
            ln!(
                out,
                "\t\t\t\tif !yield({zero_val}, &scarf.RustError{{Message: fmt.Sprint(e)}}) {{"
            );
            ln!(out, "\t\t\t\t\treturn");
            ln!(out, "\t\t\t\t}}");
        }
    }
}

fn emit_ok_decode(
    out: &mut String,
    ok_ty: &TypeRef,
    lib_expr: &str,
    zero_ret: &str,
    buf_expr: &str,
) {
    match ok_ty {
        TypeRef::Unit => ln!(out, "\t\treturn nil"),
        TypeRef::OwnedBytes => {
            ln!(
                out,
                "\t\treturn {lib_expr}.base.TakeOwnedBytes({buf_expr}), nil"
            );
        }
        TypeRef::Object(obj_name) => {
            let oname = to_pascal(obj_name);
            ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf({buf_expr})");
            ln!(out, "\t\tr := scarf.NewWireReader({buf_expr}.Bytes())");
            ln!(out, "\t\traw, err := r.ReadU64()");
            ln!(out, "\t\tif err != nil {{ return nil, err }}");
            ln!(out, "\t\treturn new{oname}({lib_expr}, raw), nil");
        }
        _ => {
            ln!(out, "\t\tdefer {lib_expr}.base.FreeBuf({buf_expr})");
            ln!(out, "\t\tr := scarf.NewWireReader({buf_expr}.Bytes())");
            ln!(out, "\t\tvar out {}", go_type(ok_ty));
            ln!(out, "\t\tvar err error");
            emit_wire_decode(out, ok_ty, "out", "\t\t", DecodeFail::Return(zero_ret));
            ln!(out, "\t\treturn out, nil");
        }
    }
}

fn result_zero_prefix(ok_ty: &TypeRef, unit_enums: &BTreeSet<String>) -> String {
    match ok_ty {
        TypeRef::Unit => String::new(),
        _ => format!("{}, ", go_zero_expr(ok_ty, unit_enums)),
    }
}

fn emit_error_decode(out: &mut String, err_ty: &TypeRef, zero_ret: &str) {
    match err_ty {
        TypeRef::String => {
            ln!(out, "\t\tmsg, err := r.ReadString()");
            ln!(out, "\t\tif err != nil {{ return {zero_ret}err }}");
            ln!(out, "\t\treturn {zero_ret}&scarf.RustError{{Message: msg}}");
        }
        TypeRef::Pod(n) | TypeRef::Record(n) | TypeRef::Enum(n) => {
            let gn = to_pascal(n);
            ln!(out, "\t\te, err := decode{gn}(r)");
            ln!(out, "\t\tif err != nil {{ return {zero_ret}err }}");
            ln!(out, "\t\treturn {zero_ret}e");
        }
        other => {
            ln!(out, "\t\tvar e {}", go_type(other));
            ln!(out, "\t\tvar err error");
            emit_wire_decode(out, other, "e", "\t\t", DecodeFail::Return(zero_ret));
            ln!(
                out,
                "\t\treturn {zero_ret}&scarf.RustError{{Message: fmt.Sprint(e)}}"
            );
        }
    }
}
