#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_batch, fd_get, fd_set, list_length, struct_size,
};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::{inlines, invoke};
use crate::plan::host::{operations, pg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::float4;
#[repr(C)]
struct NullableDatum {
    value: u64,
    isnull: bool,
}
#[repr(C)]
struct ApHugeBytes {
    cx: *mut c_void,
    buf: *mut u8,
    len: usize,
    cap: usize,
}
#[repr(C)]
struct AggGenCol {
    att: c_int,
    vec: c_int,
    typid: u32,
    scale: c_int,
}
#[repr(C)]
struct ApI128 {
    lo: u64,
    hi: i64,
}
#[repr(C, align(16))]
struct ApStrView {
    len: u32,
    prefix: [u8; 4],
    u: *mut c_void,
}
#[inline]
fn strview_bytes(sv: &ApStrView) -> *const PgNode {
    if sv.len <= 12 {
        sv.prefix.as_ptr().cast()
    } else {
        sv.u.cast_const().cast()
    }
}
use crate::hooks::{
    group_int_datum, sift_agg_scaled_numeric_export as sift_agg_scaled_numeric,
    sift_col_nan_numeric,
};
use crate::pg::externs::GetUserId;
use crate::plan::host::externs::{CreateStandaloneExprContext, getTypeInputInfo};
use crate::plan::node::datum::sift_agg_dict_text;
use sift_pg_agg_abi::externs::{
    MemoryContextAllocExtended, aclcheck_error, cstring_to_text_with_len, datumEstimateSpace,
    datumRestore, datumSerialize, get_func_name, pg_detoast_datum_packed,
};
unsafe extern "C" {
    fn object_aclcheck(classid: u32, objid: u32, roleid: u32, mode: u32) -> c_int;
    fn get_aggregate_argtypes(aggref: *mut c_void, input_types: *mut u32) -> c_int;
    fn resolve_aggregate_transtype(
        aggfnoid: u32,
        aggtranstype: u32,
        input_types: *const u32,
        num_args: c_int,
    ) -> u32;
    fn build_aggregate_transfn_expr(
        argtypes: *const u32,
        nargs: c_int,
        ndirect: c_int,
        variadic: bool,
        transtype: u32,
        coll: u32,
        transfn: u32,
        inv: u32,
        out_expr: *mut *mut c_void,
        inv_out: *mut *mut c_void,
    );
    fn build_aggregate_finalfn_expr(
        argtypes: *const u32,
        nfinal: c_int,
        transtype: u32,
        rettype: u32,
        coll: u32,
        finalfn: u32,
        out_expr: *mut *mut c_void,
    );
    fn build_aggregate_serialfn_expr(serialfn: u32, out_expr: *mut *mut c_void);
    fn build_aggregate_deserialfn_expr(deserialfn: u32, out_expr: *mut *mut c_void);
    fn OidInputFunctionCall(fnid: u32, s: *mut c_void, iop: u32, tm: i32) -> u64;
    fn text_to_cstring(t: *const c_void) -> *mut c_void;
    fn DeleteExpandedObject(d: u64);
    fn repalloc_extended(p: *mut c_void, sz: usize, flags: c_int) -> *mut c_void;
}
fn hbytes_room(b: *mut ApHugeBytes, more: usize) -> Result<*mut u8, SiftError> {
    let hb = unsafe { &mut *b };
    let need = hb.len + more;
    if need > hb.cap {
        let mut ncap = hb.cap.max(1024);
        while ncap < need {
            ncap = if ncap <= usize::MAX / 2 {
                ncap * 2
            } else {
                need
            };
        }
        hb.cap = ncap;
        hb.buf = if hb.buf.is_null() {
            invoke::ptr_ptr_size_int(
                MemoryContextAllocExtended as *mut PgNode,
                hb.cx.cast(),
                ncap as u64,
                1,
            )?
            .cast()
        } else {
            invoke::ptr_ptr_size_int(
                repalloc_extended as *mut PgNode,
                hb.buf.cast(),
                ncap as u64,
                1,
            )?
            .cast()
        };
    }
    Ok(if hb.buf.is_null() {
        ptr::null_mut()
    } else {
        unsafe { hb.buf.add(hb.len) }
    })
}
fn hbytes_put(b: *mut ApHugeBytes, src: *const u8, n: usize) -> Result<(), SiftError> {
    if n > 0 {
        let dst = hbytes_room(b, n)?;
        unsafe { ptr::copy_nonoverlapping(src, dst, n) };
    }
    unsafe { (*b).len += n };
    Ok(())
}
#[inline]
fn fc_set_arg(fc: *mut PgNode, idx: usize, val: u64, isnull: bool) {
    let base = fd_addr(fc, FD_FUNCTIONCALLINFOBASEDATA_ARGS).cast::<NullableDatum>();
    unsafe {
        (*base.add(idx)).value = val;
        (*base.add(idx)).isnull = isnull;
    }
}
fn gen_init_fn(
    fnid: u64,
    expr: *mut PgNode,
    fi: *mut PgNode,
    nargs: i64,
    coll: u64,
    as_p: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let mut ra = crate::plan::host::operations::ApStarBuild {
        action: 7,
        final_fn: fnid,
        combine_fn: coll,
        kind: nargs,
        aggregate: expr.cast(),
        context: fi.cast(),
        input: as_p.cast(),
        ..Default::default()
    };
    operations::pg_star_build(&mut ra)?;
    Ok(ra.aggregate.cast())
}
fn gen_invoke(
    gn: *mut PgNode,
    ga: *mut PgNode,
    fc: *mut PgNode,
    is_final: bool,
    sw_tmp: bool,
) -> Result<(u64, bool), SiftError> {
    let mut ra = crate::plan::host::operations::ApStarBuild {
        action: 8,
        aggregate: gn.cast(),
        context: ga.cast(),
        input: fc.cast(),
        final_fn: u64::from(is_final),
        combine_fn: u64::from(sw_tmp),
        ..Default::default()
    };
    operations::pg_star_build(&mut ra)?;
    Ok((ra.action, ra.final_fn != 0))
}
#[inline]
fn varsize_any(p: *const u8) -> usize {
    unsafe {
        let b0 = *p;
        if (b0 & 1) != 0 {
            if b0 == 1 { 18 } else { (b0 >> 1) as usize }
        } else {
            (u32::from_ne_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]) >> 2) as usize
        }
    }
}
pub fn handle(a: &mut crate::plan::host::operations::ApStarBuild) -> Result<bool, SiftError> {
    let sub = a.action;
    let (gn, ga) = (a.aggregate, a.context);
    match sub {
        0 => {
            let ref_p = a.context;
            let j = a.final_fn as i64;
            let ntrans = a.combine_fn as i64;
            let gcx = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_CX);
            let gspec = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_SPEC);
            let gas = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_AS);
            let gagg = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_AGG);
            let gsort = fd_get(gn.cast_const().cast(), FD_AGGGEN_SORTED);
            let old = pg::switch(gcx);
            let nga = pg::alloc_zero(struct_size(SZ_AGGGENAGG))?;
            let [fnoid, args, akind, adist, aord, aty, adir, avar, icoll] = {
                let b1 = fd_batch(
                    ref_p.cast_const().cast(),
                    [
                        FD_AGGREF_AGGFNOID,
                        FD_AGGREF_ARGS,
                        FD_AGGREF_AGGKIND,
                        FD_AGGREF_AGGDISTINCT,
                        FD_AGGREF_AGGORDER,
                        FD_AGGREF_AGGTYPE,
                        FD_AGGREF_AGGDIRECTARGS,
                        FD_AGGREF_AGGVARIADIC,
                    ],
                );
                [
                    b1[0],
                    b1[1],
                    b1[2],
                    b1[3],
                    b1[4],
                    b1[5],
                    b1[6],
                    b1[7],
                    fd_get(ref_p.cast_const().cast(), FD_AGGREF_INPUTCOLLID),
                ]
            };
            let mut cat = crate::plan::host::operations::ApStarBuild {
                action: 0,
                final_fn: fnoid,
                ..Default::default()
            };
            operations::pg_star_build(&mut cat)?;
            let [tfn_id, ffn, cfn, sfn, dfn, ag_tty, fextra, owner] = [
                cat.action,
                cat.final_fn,
                cat.combine_fn,
                cat.serialize_fn,
                cat.deserialize_fn,
                cat.transition_type,
                cat.final_extra,
                cat.owner,
            ];
            let (init_txt, init_null) = (cat.kind as u64, cat.index != 0);
            let (aggregate, function) = (cat.object_aggregate as u64, cat.object_function as u64);
            let uid = invoke::u32(GetUserId as *mut PgNode)?;
            let ar0 =
                invoke::int_u32_u32_u32_u32(object_aclcheck as *mut PgNode, 1255, fnoid, uid, 128)?
                    as i64;
            if ar0 != 0 {
                let nm = invoke::ptr_u32(get_func_name as *mut PgNode, fnoid)?;
                invoke::void_int_int_ptr(aclcheck_error as *mut PgNode, ar0 as u64, aggregate, nm)?;
            }
            for f in [tfn_id, ffn] {
                if f != 0 {
                    let ar = invoke::int_u32_u32_u32_u32(
                        object_aclcheck as *mut PgNode,
                        1255,
                        f,
                        owner,
                        128,
                    )? as i64;
                    if ar != 0 {
                        let nm = invoke::ptr_u32(get_func_name as *mut PgNode, f)?;
                        invoke::void_int_int_ptr(
                            aclcheck_error as *mut PgNode,
                            ar as u64,
                            function,
                            nm,
                        )?;
                    }
                }
            }
            let mut in_t = [0u32; 100];
            let n_a = invoke::int_ptr_ptr(
                get_aggregate_argtypes as *mut PgNode,
                ref_p.cast(),
                in_t.as_mut_ptr().cast(),
            )? as i64;
            let nargs = list_length(u2p(args).cast()) as i64;
            let ndirect = list_length(u2p(adir).cast()) as i64;
            let spec_j =
                fd_get(gspec, FD_SIFTAGGSPEC_AGG) + (j as u64) * struct_size(SZ_SIFTAGGCALL);
            let arg_arr = pg::alloc_zero((nargs.max(1) as u64) * struct_size(SZ_AGGGENARG))?;
            let ordered = (akind as u8) != b'n';
            let hyp = (akind as u8) == b'h';
            let distinct = adist != 0;
            let sorted = ordered || distinct || aord != 0;
            let tty = invoke::u32_u32_u32_ptr_int(
                resolve_aggregate_transtype as *mut PgNode,
                fnoid,
                ag_tty,
                in_t.as_ptr().cast_mut().cast(),
                n_a as u64,
            )?;
            let t_ti = pg::type_layout(tty as u32)?;
            let r_ti = pg::type_layout(aty as u32)?;
            fd_set(nga, FD_AGGGENAGG_J, j as u64);
            fd_set(nga, FD_AGGGENAGG_SPEC, spec_j);
            fd_set_ptr(nga, FD_AGGGENAGG_REF, ref_p);
            fd_set(nga, FD_AGGGENAGG_NARGS, nargs as u64);
            fd_set(nga, FD_AGGGENAGG_NTRANS, ntrans as u64);
            fd_set_ptr(nga, FD_AGGGENAGG_ARG, arg_arr);
            fd_set(nga, FD_AGGGENAGG_ORDERED, u64::from(ordered));
            fd_set(nga, FD_AGGGENAGG_HYP, u64::from(hyp));
            fd_set(nga, FD_AGGGENAGG_DISTINCT, u64::from(distinct));
            fd_set(nga, FD_AGGGENAGG_SORTED, u64::from(sorted));
            fd_set(nga, FD_AGGGENAGG_TRANSTYPE, tty);
            fd_set(nga, FD_AGGGENAGG_TLEN, t_ti.len as u64);
            fd_set(nga, FD_AGGGENAGG_TBYVAL, t_ti.byval);
            fd_set(nga, FD_AGGGENAGG_RLEN, r_ti.len as u64);
            fd_set(nga, FD_AGGGENAGG_RBYVAL, r_ti.byval);
            fd_set(nga, FD_AGGGENAGG_NDIRECT, ndirect as u64);
            let mut e: *mut PgNode = ptr::null_mut();
            invoke::void_ptr_int_int_bool_u32_u32_u32_u32_ptr_ptr(
                build_aggregate_transfn_expr as *mut PgNode,
                in_t.as_ptr().cast_mut().cast(),
                n_a as u64,
                ndirect as u64,
                u64::from(avar != 0),
                tty,
                icoll,
                tfn_id,
                0,
                (&raw mut e).cast(),
                ptr::null_mut(),
            )?;
            let tfc = gen_init_fn(
                tfn_id,
                e,
                fd_addr(nga, FD_AGGGENAGG_TRANSFN),
                1 + ntrans,
                icoll,
                gas,
            )?;
            let strict = fd_get(nga, FD_AGGGENAGG_TRANSFN_FN_STRICT);
            fd_set_ptr(nga, FD_AGGGENAGG_TFC, tfc);
            fd_set(nga, FD_AGGGENAGG_STRICT, strict);
            fd_set(nga, FD_AGGGENAGG_INITNULL, u64::from(init_null));
            fd_set_ptr(nga, FD_AGGGENAGG_PERTRANS_AGGREF, ref_p);
            if ffn != 0 {
                let nfinal = if fextra != 0 { n_a + 1 } else { ndirect + 1 };
                invoke::void_ptr_int_u32_u32_u32_u32_ptr(
                    build_aggregate_finalfn_expr as *mut PgNode,
                    in_t.as_ptr().cast_mut().cast(),
                    nfinal as u64,
                    tty,
                    aty,
                    icoll,
                    ffn,
                    (&raw mut e).cast(),
                )?;
                let ffc = gen_init_fn(
                    ffn,
                    e,
                    fd_addr(nga, FD_AGGGENAGG_FINALFN),
                    nfinal,
                    icoll,
                    gas,
                )?;
                fd_set(nga, FD_AGGGENAGG_HAS_FINAL, 1);
                fd_set(nga, FD_AGGGENAGG_NFINAL, nfinal as u64);
                fd_set_ptr(nga, FD_AGGGENAGG_FFC, ffc);
            }
            if cfn != 0 {
                let cfc = gen_init_fn(
                    cfn,
                    ptr::null_mut(),
                    fd_addr(nga, FD_AGGGENAGG_COMBINEFN),
                    2,
                    icoll,
                    gas,
                )?;
                fd_set(nga, FD_AGGGENAGG_HAS_COMBINE, 1);
                fd_set_ptr(nga, FD_AGGGENAGG_CFC, cfc);
            }
            if sfn != 0 {
                invoke::void_u32_ptr(
                    build_aggregate_serialfn_expr as *mut PgNode,
                    sfn,
                    (&raw mut e).cast(),
                )?;
                let sfc = gen_init_fn(sfn, e, fd_addr(nga, FD_AGGGENAGG_SERIALFN), 1, 0, gas)?;
                invoke::void_u32_ptr(
                    build_aggregate_deserialfn_expr as *mut PgNode,
                    dfn,
                    (&raw mut e).cast(),
                )?;
                let dfc = gen_init_fn(dfn, e, fd_addr(nga, FD_AGGGENAGG_DESERIALFN), 2, 0, gas)?;
                fd_set_ptr(nga, FD_AGGGENAGG_SFC, sfc);
                fd_set_ptr(nga, FD_AGGGENAGG_DFC, dfc);
            }
            if !init_null {
                let (mut infn, mut iop) = (0u32, 0u32);
                invoke::void_u32_ptr_ptr(
                    getTypeInputInfo as *mut PgNode,
                    tty,
                    (&raw mut infn).cast(),
                    (&raw mut iop).cast(),
                )?;
                let cs = invoke::ptr_ptr(
                    text_to_cstring as *mut PgNode,
                    init_txt as usize as *mut PgNode,
                )?;
                let iv = invoke::u64_u32_ptr_u32_i32(
                    OidInputFunctionCall as *mut PgNode,
                    u64::from(infn),
                    cs,
                    u64::from(iop),
                    (-1i64) as u64,
                )?;
                fd_set(nga, FD_AGGGENAGG_INITVAL, iv);
            }
            let dir = pg::alloc_zero((ndirect.max(1) as u64) * 8)?;
            let dirnull = pg::alloc_zero(ndirect.max(1) as u64)?;
            let ec = invoke::ptr(CreateStandaloneExprContext as *mut PgNode)?;
            fd_set_ptr(nga, FD_AGGGENAGG_DIR, dir);
            fd_set_ptr(nga, FD_AGGGENAGG_DIRNULL, dirnull);
            fd_set_ptr(nga, FD_AGGGENAGG_CX, ec);
            fd_set_ptr(nga, FD_AGGGENAGG_PERAGG_AGGREF, ref_p);
            arr_rw(gagg, 8, j as u64, true, (nga) as usize as u64);
            fd_set(gn.cast(), FD_AGGGEN_SORTED, u64::from(gsort != 0 || sorted));
            let _ = pg::switch(old);
            a.aggregate = nga.cast();
            Ok(true)
        }
        1 if a.kind != 0 => {
            if a.kind == 1 {
                let tfc = field_pointer(ga, FD_AGGGENAGG_TFC);
                fc_set_arg(
                    tfc.cast(),
                    a.final_fn as usize,
                    a.combine_fn,
                    a.serialize_fn != 0,
                );
                return Ok(true);
            }
            let acc = a.input;
            let fc = field_pointer(
                ga,
                if a.kind == 2 {
                    FD_AGGGENAGG_TFC
                } else {
                    FD_AGGGENAGG_CFC
                },
            );
            let ov = fd_get(acc.cast_const().cast(), FD_AGGACC_V0);
            let f = a.index;
            fc_set_arg(fc.cast(), 0, ov, (f & 2) != 0);
            if a.kind == 3 {
                fc_set_arg(fc.cast(), 1, a.final_fn, a.combine_fn != 0);
            }
            let (mut nv, nl) = gen_invoke(gn.cast(), ga.cast(), fc.cast(), false, true)?;
            let tbv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TBYVAL);
            let tlen = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TLEN);
            let gacx = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_CX);
            if tbv == 0 && nv != ov {
                let ptm = fd_ptr(gacx, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                if !nl {
                    let old = pg::switch(ptm);
                    let mut ea = crate::plan::host::operations::ApStarBuild {
                        action: 9,
                        final_fn: nv,
                        kind: tlen as i64,
                        aggregate: ptm.cast(),
                        ..Default::default()
                    };
                    operations::pg_star_build(&mut ea)?;
                    if ea.action == 0 {
                        nv = pg::copy_datum(nv, 0, tlen as i64)?;
                    }
                    let _ = pg::switch(old);
                }
                if (f & 2) == 0 {
                    let mut ea = crate::plan::host::operations::ApStarBuild {
                        action: 9,
                        final_fn: ov,
                        kind: tlen as i64,
                        ..Default::default()
                    };
                    operations::pg_star_build(&mut ea)?;
                    if ea.final_fn != 0 {
                        invoke::void_u64(DeleteExpandedObject as *mut PgNode, ov)?;
                    } else {
                        let _ = pg::free(u2p(ov))?;
                    }
                }
            }
            fd_set(acc.cast(), FD_AGGACC_V0, nv);
            fd_set(
                acc.cast(),
                FD_AGGACC_N,
                ((f & !6) | if nl { 2 } else { 0 }) as u64,
            );
            fd_set(acc.cast(), FD_AGGACC_V0, nv);
            if a.kind == 3 {
                inlines::reset_expr_context(field_pointer(gn.cast_const().cast(), FD_AGGGEN_TMP))?;
            }
            Ok(true)
        }
        2 if a.kind == 1
            || a.kind == 2
            || (a.kind == 0 && fd_get(ga.cast_const().cast(), FD_AGGGENAGG_HAS_FINAL) == 0) =>
        {
            if a.kind == 0 {
                let base = a.input;
                let v0 = fd_get(base.cast_const().cast(), FD_AGGACC_V0);
                let n = fd_get(base.cast_const().cast(), FD_AGGACC_N);
                *a = crate::plan::host::operations::ApStarBuild::default()
                    .with_u(&[v0, u64::from((n & 2) != 0)]);
                return Ok(true);
            }
            if a.kind == 1 {
                let ffc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_FFC);
                let ndir = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_NDIRECT);
                let dir = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DIR);
                let dnl = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DIRNULL);
                let idx = a.final_fn as usize;
                let (v, nl) = if idx <= ndir as usize {
                    (
                        arr_rw(dir, 8, (idx - 1) as u64, false, 0),
                        arr_rw(dnl, 1, (idx - 1) as u64, false, 0) != 0,
                    )
                } else {
                    (0, true)
                };
                fc_set_arg(ffc, idx, v, nl);
            } else {
                let ffc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_FFC);
                let rbv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_RBYVAL);
                let rlen = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_RLEN);
                let (mut res, nl) = gen_invoke(gn.cast(), ga.cast(), ffc, true, a.final_fn != 0)?;
                if a.final_fn == 0 && !nl && rbv == 0 {
                    res = pg::copy_datum(res, 0, rlen as i64)?;
                }
                *a = crate::plan::host::operations::ApStarBuild::default()
                    .with_u(&[res, u64::from(nl)]);
            }
            Ok(true)
        }
        3 => {
            let tmp = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_TMP);
            let ptm = fd_ptr(tmp, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let old = pg::switch(ptm);
            if a.kind == 0 {
                let buf = a.input.cast::<ApHugeBytes>();
                let sfc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_SFC);
                let tbv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TBYVAL);
                let tlen = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TLEN);
                if !sfc.is_null() {
                    fc_set_arg(sfc, 0, a.final_fn, false);
                    let (raw, _) = gen_invoke(gn.cast(), ga.cast(), sfc, false, false)?;
                    let r = invoke::ptr_ptr(
                        pg_detoast_datum_packed as *mut PgNode,
                        raw as usize as *mut PgNode,
                    )?;
                    let len = varsize_any(r.cast()) as u32;
                    hbytes_put(buf, (&raw const len).cast(), 4)?;
                    hbytes_put(buf, r.cast(), len as usize)?;
                } else {
                    let sz = invoke::size_u64_bool_bool_int(
                        datumEstimateSpace as *mut PgNode,
                        a.final_fn,
                        0,
                        tbv,
                        tlen,
                    )? as usize;
                    let len = sz as u32;
                    hbytes_put(buf, (&raw const len).cast(), 4)?;
                    let mut at = hbytes_room(buf, sz)?;
                    invoke::void_u64_bool_bool_int_ptr(
                        datumSerialize as *mut PgNode,
                        a.final_fn,
                        0,
                        tbv,
                        tlen,
                        (&raw mut at).cast(),
                    )?;
                    unsafe { (*buf).len += sz };
                }
                let _ = pg::switch(old);
                inlines::reset_expr_context(tmp)?;
            } else {
                let mut tail = a.input.cast::<u8>();
                let mut len = 0u32;
                unsafe {
                    ptr::copy_nonoverlapping(tail, (&raw mut len).cast::<u8>(), 4);
                    tail = tail.add(4);
                }
                let dfc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DFC);
                let v = if !dfc.is_null() {
                    let cp = pg::alloc(u64::from(len))?;
                    unsafe { ptr::copy_nonoverlapping(tail, cp.cast::<u8>(), len as usize) };
                    fc_set_arg(dfc, 0, (cp) as usize as u64, false);
                    fc_set_arg(dfc, 1, 0, false);
                    gen_invoke(gn.cast(), ga.cast(), dfc, false, false)?.0
                } else {
                    let mut at = tail.cast_const();
                    let mut nl = false;
                    invoke::u64_ptr_ptr(
                        datumRestore as *mut PgNode,
                        (&raw mut at).cast(),
                        (&raw mut nl).cast(),
                    )?
                };
                let _ = pg::switch(old);
                *a = crate::plan::host::operations::ApStarBuild::default()
                    .ptrs((unsafe { tail.add(len as usize) },))
                    .with_u(&[v]);
            }
            Ok(true)
        }
        4 => {
            let col = unsafe { &*a.aggregate.cast::<AggGenCol>() };
            let v = a.context;
            let r = a.final_fn as usize;
            let vty = fd_get(v.cast_const().cast(), FD_SIFTVEC_TYPE);
            let vdata = fd_ptr(v.cast_const().cast(), FD_SIFTVEC_DATA);
            let av = fd_get(v.cast_const().cast(), FD_SIFTVEC_ALL_VALID);
            let vval = fd_ptr(v.cast_const().cast(), FD_SIFTVEC_VALID);
            let vnan = fd_ptr(v.cast_const().cast(), FD_SIFTVEC_NAN);
            let valid = av != 0
                || (!vval.is_null()
                    && ((unsafe { *vval.cast::<u64>().add(r >> 6) } >> (r & 63)) & 1) != 0);
            let is_nan = !vnan.is_null()
                && ((unsafe { *vnan.cast::<u64>().add(r >> 6) } >> (r & 63)) & 1) != 0;
            let (d, nl) = if !valid {
                if !is_nan {
                    (0u64, true)
                } else {
                    (invoke::u64(sift_col_nan_numeric as *mut PgNode)?, false)
                }
            } else {
                let d_val = match vty {
                    3 => {
                        let fv = unsafe { *vdata.cast::<f64>().add(r) };
                        if col.typid == 700 {
                            u64::from(float4::narrow(fv).to_bits())
                        } else {
                            fv.to_bits()
                        }
                    }
                    5 => {
                        let i128v = unsafe { &*vdata.cast::<ApI128>().add(r) };
                        invoke::u64_wide_int(
                            sift_agg_scaled_numeric as *mut PgNode,
                            i128v.lo,
                            i128v.hi as u64,
                            col.scale as u64,
                        )?
                    }
                    7 => {
                        let sv = unsafe { &*vdata.cast::<ApStrView>().add(r) };
                        (invoke::ptr_ptr_int(
                            cstring_to_text_with_len as *mut PgNode,
                            strview_bytes(sv).cast_mut(),
                            u64::from(sv.len),
                        )?) as usize as u64
                    }
                    8 => {
                        invoke::u64_ptr_u16(sift_agg_dict_text as *mut PgNode, v.cast(), r as u64)?
                    }
                    10 => unsafe { *vdata.cast::<u64>().add(r) },
                    _ => {
                        let x: i64 = if vty == 1 {
                            i64::from(unsafe { *vdata.cast::<i32>().add(r) })
                        } else if vty == 0 {
                            i64::from(unsafe { *vdata.cast::<u8>().add(r) })
                        } else {
                            unsafe { *vdata.cast::<i64>().add(r) }
                        };
                        if col.typid == 1700 {
                            invoke::u64_wide_int(
                                sift_agg_scaled_numeric as *mut PgNode,
                                x as u64,
                                if x < 0 { u64::MAX } else { 0 },
                                col.scale as u64,
                            )?
                        } else {
                            invoke::u64_u32_u64(
                                group_int_datum as *mut PgNode,
                                u64::from(col.typid),
                                x as u64,
                            )?
                        }
                    }
                };
                (d_val, false)
            };
            *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[d, u64::from(nl)]);
            Ok(true)
        }
        6 if a.kind == 0 => {
            let base = a.aggregate;
            let cs = fd_get(base.cast_const().cast(), FD_AGGGENAGG_COMBINEFN_FN_STRICT);
            let sfc = fd_ptr(base.cast_const().cast(), FD_AGGGENAGG_SFC);
            let dfc = fd_ptr(base.cast_const().cast(), FD_AGGGENAGG_DFC);
            let arg = fd_ptr(base.cast_const().cast(), FD_AGGGENAGG_ARG);
            let var = fd_get(arg, FD_AGGGENARG_VARIES);
            let ty = fd_get(arg, FD_AGGGENARG_TYPID);
            *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[
                cs,
                u64::from(!sfc.is_null() && !dfc.is_null()),
                var,
                ty,
            ]);
            Ok(true)
        }
        _ => Ok(false),
    }
}
