//! Rust handlers for slimmed `agg_plan_pg_e.c` op `407` (`ap_e_s1_gen`).
#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_op_raw, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_q,
    mem_op, struct_size, tfn,
};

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
    u: u64,
}

#[inline]
fn strview_bytes(sv: &ApStrView) -> *const c_void {
    if sv.len <= 12 {
        sv.prefix.as_ptr().cast()
    } else {
        sv.u as usize as *const c_void
    }
}

use crate::flip7_core_root::col_types::sift_col_nan_numeric;
use crate::r3_apv_ffi::core_a::datum::sift_agg_dict_text;

use crate::agg_plan_ffi::ap_pg_externs::CreateStandaloneExprContext;
use crate::agg_plan_ffi::ap_pg_externs::getTypeInputInfo;
use crate::agg_plan_ffi::ap_pg_externs::group_int_datum;
use crate::agg_pwt_ffi::pg_sys::MemoryContextAllocExtended;
use crate::agg_pwt_ffi::pg_sys::cstring_to_text_with_len;
use crate::agg_pwt_ffi::pg_sys::datumEstimateSpace;
use crate::agg_pwt_ffi::pg_sys::datumRestore;
use crate::agg_pwt_ffi::pg_sys::datumSerialize;
use crate::agg_pwt_ffi::pg_sys::get_func_name;
use crate::agg_pwt_ffi::sift_externs::sift_agg_scaled_numeric;

use crate::bm25::pg_b::pg_syms::aclcheck_error;
use crate::bm25::pg_b::pg_syms::pg_detoast_datum_packed;
use crate::pg::externs::GetUserId;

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
            u2p(tfn(
                380,
                MemoryContextAllocExtended as *mut c_void,
                &[p2u(hb.cx), ncap as u64, 1],
            )?)
            .cast()
        } else {
            u2p(tfn(
                380,
                repalloc_extended as *mut c_void,
                &[p2u(hb.buf.cast()), ncap as u64, 1],
            )?)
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
fn fc_set_arg(fc: *mut c_void, idx: usize, val: u64, isnull: bool) {
    let base = fd_addr(fc, FD_FUNCTIONCALLINFOBASEDATA_ARGS).cast::<NullableDatum>();
    unsafe {
        (*base.add(idx)).value = val;
        (*base.add(idx)).isnull = isnull;
    }
}

fn gen_init_fn(
    fnid: u64,
    expr: *mut c_void,
    fi: *mut c_void,
    nargs: i64,
    coll: u64,
    as_p: u64,
) -> Result<u64, SiftError> {
    let mut ra = SiftApArgs::default();
    ra.u[0] = 7;
    ra.u[1] = fnid;
    ra.u[2] = coll;
    ra.i[0] = nargs;
    ra.p[0] = expr;
    ra.p[1] = fi;
    ra.p[2] = u2p(as_p);
    ap_op_raw(407, &mut ra)?;
    Ok(p2u(ra.p[0]))
}

fn gen_invoke(
    gn: *mut c_void,
    ga: *mut c_void,
    fc: *mut c_void,
    is_final: bool,
    sw_tmp: bool,
) -> Result<(u64, bool), SiftError> {
    let mut ra = SiftApArgs::default();
    ra.u[0] = 8;
    ra.p[0] = gn;
    ra.p[1] = ga;
    ra.p[2] = fc;
    ra.u[1] = u64::from(is_final);
    ra.u[2] = u64::from(sw_tmp);
    ap_op_raw(407, &mut ra)?;
    Ok((ra.u[0], ra.u[1] != 0))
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

pub(super) fn handle(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let (gn, ga) = (a.p[0], a.p[1]);
    match sub {
        0 => {
            let ref_p = a.p[1];
            let j = a.u[1] as i64;
            let ntrans = a.u[2] as i64;
            let [gcx, gspec, gas, gagg, gsort] = fd_batch(
                gn,
                [
                    FD_AGGGEN_CX,
                    FD_AGGGEN_SPEC,
                    FD_AGGGEN_AS,
                    FD_AGGGEN_AGG,
                    FD_AGGGEN_SORTED,
                ],
            );
            let old = mem_op(6, u2p(gcx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            let nga = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_AGGGENAGG),
                0,
                0,
            )?;
            let [fnoid, args, akind, adist, aord, aty, adir, avar, icoll] = {
                let b1 = fd_batch(
                    ref_p,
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
                    fd_get(ref_p, FD_AGGREF_INPUTCOLLID),
                ]
            };
            // Fetch catalog info via tiny C sub 0
            let mut cat = SiftApArgs::default();
            cat.u[0] = 0;
            cat.u[1] = fnoid;
            ap_op_raw(407, &mut cat)?;
            let [tfn_id, ffn, cfn, sfn, dfn, ag_tty, fextra, owner] = cat.u;
            let (init_txt, init_null) = (cat.i[0] as u64, cat.i[1] != 0);
            // ProcedureRelationId == 1255, ACL_EXECUTE == 128, OBJECT_AGGREGATE == 2, OBJECT_FUNCTION == 17
            let uid = tfn(127, GetUserId as *mut c_void, &[])?;
            let ar0 = tfn(
                381,
                object_aclcheck as *mut c_void,
                &[1255, fnoid, uid, 128],
            )? as i64;
            if ar0 != 0 {
                let nm = tfn(67, get_func_name as *mut c_void, &[fnoid])?;
                tfn(382, aclcheck_error as *mut c_void, &[ar0 as u64, 2, nm])?;
            }
            for f in [tfn_id, ffn] {
                if f != 0 {
                    let ar =
                        tfn(381, object_aclcheck as *mut c_void, &[1255, f, owner, 128])? as i64;
                    if ar != 0 {
                        let nm = tfn(67, get_func_name as *mut c_void, &[f])?;
                        tfn(382, aclcheck_error as *mut c_void, &[ar as u64, 17, nm])?;
                    }
                }
            }
            let mut in_t = [0u32; 100];
            let n_a = tfn(
                58,
                get_aggregate_argtypes as *mut c_void,
                &[p2u(ref_p), p2u(in_t.as_mut_ptr().cast())],
            )? as i64;
            let nargs = list_q(0, u2p(args), 0, ptr::null_mut(), 0) as i64;
            let ndirect = list_q(0, u2p(adir), 0, ptr::null_mut(), 0) as i64;
            let spec_j =
                fd_get(u2p(gspec), FD_SIFTAGGSPEC_AGG) + (j as u64) * struct_size(SZ_SIFTAGGCALL);
            let arg_arr = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (nargs.max(1) as u64) * struct_size(SZ_AGGGENARG),
                0,
                0,
            )?;
            // AGGKIND_NORMAL == b'n', AGGKIND_HYPOTHETICAL == b'h'
            let ordered = (akind as u8) != b'n';
            let hyp = (akind as u8) == b'h';
            let distinct = adist != 0;
            let sorted = ordered || distinct || aord != 0;
            let tty = tfn(
                383,
                resolve_aggregate_transtype as *mut c_void,
                &[fnoid, ag_tty, p2u(in_t.as_ptr().cast()), n_a as u64],
            )?;
            let mut t_ti = SiftApArgs::default();
            t_ti.u[0] = 0;
            t_ti.u[1] = tty;
            ap_op(101, &mut t_ti)?;
            let mut r_ti = SiftApArgs::default();
            r_ti.u[0] = 0;
            r_ti.u[1] = aty;
            ap_op(101, &mut r_ti)?;
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_J, j as u64),
                    (FD_AGGGENAGG_SPEC, spec_j),
                    (FD_AGGGENAGG_REF, p2u(ref_p)),
                    (FD_AGGGENAGG_NARGS, nargs as u64),
                ],
            );
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_NTRANS, ntrans as u64),
                    (FD_AGGGENAGG_ARG, p2u(arg_arr)),
                    (FD_AGGGENAGG_ORDERED, u64::from(ordered)),
                    (FD_AGGGENAGG_HYP, u64::from(hyp)),
                ],
            );
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_DISTINCT, u64::from(distinct)),
                    (FD_AGGGENAGG_SORTED, u64::from(sorted)),
                    (FD_AGGGENAGG_TRANSTYPE, tty),
                    (FD_AGGGENAGG_TLEN, t_ti.i[0] as u64),
                ],
            );
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_TBYVAL, t_ti.u[0]),
                    (FD_AGGGENAGG_RLEN, r_ti.i[0] as u64),
                    (FD_AGGGENAGG_RBYVAL, r_ti.u[0]),
                    (FD_AGGGENAGG_NDIRECT, ndirect as u64),
                ],
            );
            let mut e: *mut c_void = ptr::null_mut();
            tfn(
                384,
                build_aggregate_transfn_expr as *mut c_void,
                &[
                    p2u(in_t.as_ptr().cast()),
                    n_a as u64,
                    ndirect as u64,
                    u64::from(avar != 0),
                    tty,
                    icoll,
                    tfn_id,
                    0,
                    p2u((&mut e as *mut *mut c_void).cast()),
                    0,
                ],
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
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_TFC, tfc),
                    (FD_AGGGENAGG_STRICT, strict),
                    (FD_AGGGENAGG_INITNULL, u64::from(init_null)),
                    (FD_AGGGENAGG_PERTRANS_AGGREF, p2u(ref_p)),
                ],
            );
            if ffn != 0 {
                let nfinal = if fextra != 0 { n_a + 1 } else { ndirect + 1 };
                tfn(
                    385,
                    build_aggregate_finalfn_expr as *mut c_void,
                    &[
                        p2u(in_t.as_ptr().cast()),
                        nfinal as u64,
                        tty,
                        aty,
                        icoll,
                        ffn,
                        p2u((&mut e as *mut *mut c_void).cast()),
                    ],
                )?;
                let ffc = gen_init_fn(
                    ffn,
                    e,
                    fd_addr(nga, FD_AGGGENAGG_FINALFN),
                    nfinal,
                    icoll,
                    gas,
                )?;
                fd_set_batch(
                    nga,
                    [
                        (FD_AGGGENAGG_HAS_FINAL, 1),
                        (FD_AGGGENAGG_NFINAL, nfinal as u64),
                        (FD_AGGGENAGG_FFC, ffc),
                        (FD_AGGGENAGG_FFC, ffc),
                    ],
                );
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
                fd_set_batch(
                    nga,
                    [
                        (FD_AGGGENAGG_HAS_COMBINE, 1),
                        (FD_AGGGENAGG_CFC, cfc),
                        (FD_AGGGENAGG_CFC, cfc),
                        (FD_AGGGENAGG_CFC, cfc),
                    ],
                );
            }
            if sfn != 0 {
                tfn(
                    386,
                    build_aggregate_serialfn_expr as *mut c_void,
                    &[sfn, p2u((&mut e as *mut *mut c_void).cast())],
                )?;
                let sfc = gen_init_fn(sfn, e, fd_addr(nga, FD_AGGGENAGG_SERIALFN), 1, 0, gas)?;
                tfn(
                    386,
                    build_aggregate_deserialfn_expr as *mut c_void,
                    &[dfn, p2u((&mut e as *mut *mut c_void).cast())],
                )?;
                let dfc = gen_init_fn(dfn, e, fd_addr(nga, FD_AGGGENAGG_DESERIALFN), 2, 0, gas)?;
                fd_set_batch(
                    nga,
                    [
                        (FD_AGGGENAGG_SFC, sfc),
                        (FD_AGGGENAGG_DFC, dfc),
                        (FD_AGGGENAGG_DFC, dfc),
                        (FD_AGGGENAGG_DFC, dfc),
                    ],
                );
            }
            if !init_null {
                let (mut infn, mut iop) = (0u32, 0u32);
                tfn(
                    343,
                    getTypeInputInfo as *mut c_void,
                    &[
                        tty,
                        p2u((&mut infn as *mut u32).cast()),
                        p2u((&mut iop as *mut u32).cast()),
                    ],
                )?;
                let cs = tfn(21, text_to_cstring as *mut c_void, &[init_txt])?;
                let iv = tfn(
                    387,
                    OidInputFunctionCall as *mut c_void,
                    &[u64::from(infn), cs, u64::from(iop), (-1i64) as u64],
                )?;
                fd_set(nga, FD_AGGGENAGG_INITVAL, iv);
            }
            let dir = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                (ndirect.max(1) as u64) * 8,
                0,
                0,
            )?;
            let dirnull = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ndirect.max(1) as u64,
                0,
                0,
            )?;
            let ec = tfn(69, CreateStandaloneExprContext as *mut c_void, &[])?;
            fd_set_batch(
                nga,
                [
                    (FD_AGGGENAGG_DIR, p2u(dir)),
                    (FD_AGGGENAGG_DIRNULL, p2u(dirnull)),
                    (FD_AGGGENAGG_CX, ec),
                    (FD_AGGGENAGG_PERAGG_AGGREF, p2u(ref_p)),
                ],
            );
            arr_rw(u2p(gagg), 8, j as u64, true, p2u(nga));
            fd_set(gn, FD_AGGGEN_SORTED, u64::from(gsort != 0 || sorted));
            let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            a.p[0] = nga;
            Ok(true)
        }
        1 if a.i[0] != 0 => {
            if a.i[0] == 1 {
                let tfc = u2p(fd_get(ga, FD_AGGGENAGG_TFC));
                fc_set_arg(tfc, a.u[1] as usize, a.u[2], a.u[3] != 0);
                return Ok(true);
            }
            let acc = a.p[2];
            let fc = u2p(fd_get(
                ga,
                if a.i[0] == 2 {
                    FD_AGGGENAGG_TFC
                } else {
                    FD_AGGGENAGG_CFC
                },
            ));
            let ov = fd_get(acc, FD_AGGACC_V0);
            let f = a.i[1];
            fc_set_arg(fc, 0, ov, (f & 2) != 0);
            if a.i[0] == 3 {
                fc_set_arg(fc, 1, a.u[1], a.u[2] != 0);
            }
            let (mut nv, nl) = gen_invoke(gn, ga, fc, false, true)?;
            let [tbv, tlen, gacx] = fd_batch(
                ga,
                [FD_AGGGENAGG_TBYVAL, FD_AGGGENAGG_TLEN, FD_AGGGENAGG_CX],
            );
            if tbv == 0 && nv != ov {
                let ptm = fd_get(u2p(gacx), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                if !nl {
                    let old = mem_op(6, u2p(ptm), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 9;
                    ea.u[1] = nv;
                    ea.i[0] = tlen as i64;
                    ea.p[0] = u2p(ptm);
                    ap_op_raw(407, &mut ea)?;
                    if ea.u[0] == 0 {
                        let mut cp = SiftApArgs::default();
                        cp.u[0] = 1;
                        cp.u[1] = nv;
                        cp.i[0] = 0;
                        cp.i[1] = tlen as i64;
                        ap_op(106, &mut cp)?;
                        nv = cp.u[0];
                    }
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                }
                if (f & 2) == 0 {
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 9;
                    ea.u[1] = ov;
                    ea.i[0] = tlen as i64;
                    ap_op_raw(407, &mut ea)?;
                    if ea.u[1] != 0 {
                        tfn(181, DeleteExpandedObject as *mut c_void, &[ov])?;
                    } else {
                        let _ = mem_op(3, u2p(ov), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    }
                }
            }
            fd_set_batch(
                acc,
                [
                    (FD_AGGACC_V0, nv),
                    (FD_AGGACC_N, ((f & !6) | if nl { 2 } else { 0 }) as u64),
                    (FD_AGGACC_V0, nv),
                    (FD_AGGACC_V0, nv),
                ],
            );
            if a.i[0] == 3 {
                crate::agg_plan_ffi::ap_inlines::reset_expr_context(u2p(fd_get(
                    gn,
                    FD_AGGGEN_TMP,
                )))?;
            }
            Ok(true)
        }
        2 if a.i[0] == 1
            || a.i[0] == 2
            || (a.i[0] == 0 && fd_get(ga, FD_AGGGENAGG_HAS_FINAL) == 0) =>
        {
            if a.i[0] == 0 {
                let [v0, n] = fd_batch(a.p[2], [FD_AGGACC_V0, FD_AGGACC_N]);
                *a = SiftApArgs {
                    u: [v0, u64::from((n & 2) != 0), 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                return Ok(true);
            }
            if a.i[0] == 1 {
                let [ffc, ndir, dir, dnl] = fd_batch(
                    ga,
                    [
                        FD_AGGGENAGG_FFC,
                        FD_AGGGENAGG_NDIRECT,
                        FD_AGGGENAGG_DIR,
                        FD_AGGGENAGG_DIRNULL,
                    ],
                );
                let idx = a.u[1] as usize;
                let (v, nl) = if idx <= ndir as usize {
                    (
                        arr_rw(u2p(dir), 8, (idx - 1) as u64, false, 0),
                        arr_rw(u2p(dnl), 1, (idx - 1) as u64, false, 0) != 0,
                    )
                } else {
                    (0, true)
                };
                fc_set_arg(u2p(ffc), idx, v, nl);
            } else {
                let [ffc, rbv, rlen] = fd_batch(
                    ga,
                    [FD_AGGGENAGG_FFC, FD_AGGGENAGG_RBYVAL, FD_AGGGENAGG_RLEN],
                );
                let (mut res, nl) = gen_invoke(gn, ga, u2p(ffc), true, a.u[1] != 0)?;
                if a.u[1] == 0 && !nl && rbv == 0 {
                    let mut cp = SiftApArgs::default();
                    cp.u[0] = 1;
                    cp.u[1] = res;
                    cp.i[0] = 0;
                    cp.i[1] = rlen as i64;
                    ap_op(106, &mut cp)?;
                    res = cp.u[0];
                }
                *a = SiftApArgs {
                    u: [res, u64::from(nl), 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            Ok(true)
        }
        3 => {
            let tmp = fd_get(gn, FD_AGGGEN_TMP);
            let ptm = fd_get(u2p(tmp), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let old = mem_op(6, u2p(ptm), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            if a.i[0] == 0 {
                let buf = a.p[2].cast::<ApHugeBytes>();
                let [sfc, tbv, tlen] = fd_batch(
                    ga,
                    [FD_AGGGENAGG_SFC, FD_AGGGENAGG_TBYVAL, FD_AGGGENAGG_TLEN],
                );
                if sfc != 0 {
                    fc_set_arg(u2p(sfc), 0, a.u[1], false);
                    let (raw, _) = gen_invoke(gn, ga, u2p(sfc), false, false)?;
                    let r = u2p(tfn(21, pg_detoast_datum_packed as *mut c_void, &[raw])?);
                    let len = varsize_any(r.cast()) as u32;
                    hbytes_put(buf, (&len as *const u32).cast(), 4)?;
                    hbytes_put(buf, r.cast(), len as usize)?;
                } else {
                    let sz = tfn(
                        388,
                        datumEstimateSpace as *mut c_void,
                        &[a.u[1], 0, tbv, tlen],
                    )? as usize;
                    let len = sz as u32;
                    hbytes_put(buf, (&len as *const u32).cast(), 4)?;
                    let mut at = hbytes_room(buf, sz)?;
                    tfn(
                        389,
                        datumSerialize as *mut c_void,
                        &[a.u[1], 0, tbv, tlen, p2u((&mut at as *mut *mut u8).cast())],
                    )?;
                    unsafe { (*buf).len += sz };
                }
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                crate::agg_plan_ffi::ap_inlines::reset_expr_context(u2p(tmp))?;
            } else {
                let mut tail = a.p[2].cast::<u8>();
                let mut len = 0u32;
                unsafe {
                    ptr::copy_nonoverlapping(tail, (&mut len as *mut u32).cast::<u8>(), 4);
                    tail = tail.add(4);
                }
                let dfc = fd_get(ga, FD_AGGGENAGG_DFC);
                let v = if dfc != 0 {
                    let cp = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        u64::from(len),
                        0,
                        0,
                    )?;
                    unsafe { ptr::copy_nonoverlapping(tail, cp.cast::<u8>(), len as usize) };
                    fc_set_arg(u2p(dfc), 0, p2u(cp), false);
                    fc_set_arg(u2p(dfc), 1, 0, false);
                    gen_invoke(gn, ga, u2p(dfc), false, false)?.0
                } else {
                    let mut at = tail.cast_const();
                    let mut nl = false;
                    tfn(
                        390,
                        datumRestore as *mut c_void,
                        &[
                            p2u((&mut at as *mut *const u8).cast()),
                            p2u((&mut nl as *mut bool).cast()),
                        ],
                    )?
                };
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                *a = SiftApArgs {
                    p: [
                        unsafe { tail.add(len as usize) }.cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [v, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            Ok(true)
        }
        4 => {
            let col = unsafe { &*a.p[0].cast::<AggGenCol>() };
            let v = a.p[1];
            let r = a.u[1] as usize;
            let [vty, vdata, av, vval, vnan] = fd_batch(
                v,
                [
                    FD_SIFTVEC_TYPE,
                    FD_SIFTVEC_DATA,
                    FD_SIFTVEC_ALL_VALID,
                    FD_SIFTVEC_VALID,
                    FD_SIFTVEC_NAN,
                ],
            );
            let valid = av != 0
                || (vval != 0
                    && ((unsafe { *u2p(vval).cast::<u64>().add(r >> 6) } >> (r & 63)) & 1) != 0);
            let is_nan = vnan != 0
                && ((unsafe { *u2p(vnan).cast::<u64>().add(r >> 6) } >> (r & 63)) & 1) != 0;
            let (d, nl) = if !valid {
                if !is_nan {
                    (0u64, true)
                } else {
                    (tfn(127, sift_col_nan_numeric as *mut c_void, &[])?, false)
                }
            } else {
                let d_val = match vty {
                    3 => {
                        let fv = unsafe { *u2p(vdata).cast::<f64>().add(r) };
                        if col.typid == 700 {
                            u64::from((fv as f32).to_bits())
                        } else {
                            fv.to_bits()
                        }
                    }
                    5 => {
                        let i128v = unsafe { &*u2p(vdata).cast::<ApI128>().add(r) };
                        tfn(
                            392,
                            sift_agg_scaled_numeric as *mut c_void,
                            &[i128v.lo, i128v.hi as u64, col.scale as u64],
                        )?
                    }
                    7 => {
                        let sv = unsafe { &*u2p(vdata).cast::<ApStrView>().add(r) };
                        tfn(
                            26,
                            cstring_to_text_with_len as *mut c_void,
                            &[p2u(strview_bytes(sv)), u64::from(sv.len)],
                        )?
                    }
                    8 => tfn(393, sift_agg_dict_text as *mut c_void, &[p2u(v), r as u64])?,
                    10 => unsafe { *u2p(vdata).cast::<u64>().add(r) },
                    _ => {
                        let x: i64 = if vty == 1 {
                            i64::from(unsafe { *u2p(vdata).cast::<i32>().add(r) })
                        } else if vty == 0 {
                            i64::from(unsafe { *u2p(vdata).cast::<u8>().add(r) })
                        } else {
                            unsafe { *u2p(vdata).cast::<i64>().add(r) }
                        };
                        if col.typid == 1700 {
                            tfn(
                                392,
                                sift_agg_scaled_numeric as *mut c_void,
                                &[x as u64, if x < 0 { u64::MAX } else { 0 }, col.scale as u64],
                            )?
                        } else {
                            tfn(
                                128,
                                group_int_datum as *mut c_void,
                                &[u64::from(col.typid), x as u64],
                            )?
                        }
                    }
                };
                (d_val, false)
            };
            *a = SiftApArgs {
                u: [d, u64::from(nl), 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            Ok(true)
        }
        6 if a.i[0] == 0 => {
            let [cs, sfc, dfc, arg] = fd_batch(
                a.p[0],
                [
                    FD_AGGGENAGG_COMBINEFN_FN_STRICT,
                    FD_AGGGENAGG_SFC,
                    FD_AGGGENAGG_DFC,
                    FD_AGGGENAGG_ARG,
                ],
            );
            let [var, ty] = fd_batch(u2p(arg), [FD_AGGGENARG_VARIES, FD_AGGGENARG_TYPID]);
            *a = SiftApArgs {
                u: [cs, u64::from(sfc != 0 && dfc != 0), var, ty, 0, 0, 0, 0],
                ..Default::default()
            };
            Ok(true)
        }
        _ => Ok(false),
    }
}
