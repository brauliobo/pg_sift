#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::client::{arr_rw, fd_addr, fd_batch, fd_get, fd_set, list_length, struct_size};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
use crate::plan::host::{operations, pg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_NUM128, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{GetUserId, get_func_name, resolve_aggregate_transtype};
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
use crate::hooks::sift_col_nan_numeric;
use crate::plan::host::externs::{CreateStandaloneExprContext, getTypeInputInfo};
use crate::plan::node::datum::{integer_datum, native_datum_res};
use sift_pg_agg_abi::externs::{
    MemoryContextAllocExtended, aclcheck_error, datumEstimateSpace, datumRestore, datumSerialize,
    pg_detoast_datum_packed,
};
use sift_pg_agg_exec::generic::eval::CAggGenCol;
unsafe extern "C" {
    fn object_aclcheck(classid: u32, objid: u32, roleid: u32, mode: u32) -> c_int;
    fn get_aggregate_argtypes(aggref: *mut PgNode, input_types: *mut u32) -> c_int;
    fn build_aggregate_transfn_expr(
        argtypes: *mut u32,
        nargs: c_int,
        ndirect: c_int,
        variadic: bool,
        transtype: u32,
        coll: u32,
        transfn: u32,
        inv: u32,
        out_expr: *mut *mut PgNode,
        inv_out: *mut *mut PgNode,
    );
    fn build_aggregate_finalfn_expr(
        argtypes: *mut u32,
        nfinal: c_int,
        transtype: u32,
        rettype: u32,
        coll: u32,
        finalfn: u32,
        out_expr: *mut *mut PgNode,
    );
    fn build_aggregate_serialfn_expr(serialfn: u32, out_expr: *mut *mut PgNode);
    fn build_aggregate_deserialfn_expr(deserialfn: u32, out_expr: *mut *mut PgNode);
    fn OidInputFunctionCall(fnid: u32, s: *mut core::ffi::c_char, iop: u32, tm: i32) -> u64;
    fn text_to_cstring(t: *const PgNode) -> *mut core::ffi::c_char;
    fn DeleteExpandedObject(d: u64);
}
fn check_execute(oid: u32, role: u32, kind: i32) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL owns the function name for the duration of the guarded ACL check.
    unsafe {
        pg_try_call(|| {
            let result = object_aclcheck(1255, oid, role, 128);
            if result != 0 {
                aclcheck_error(result, kind, get_func_name(oid));
            }
        })
    }
}
impl ApHugeBytes {
    fn room(&mut self, more: usize) -> Result<*mut u8, SiftError> {
        let need = self.len + more;
        if need > self.cap {
            let ncap = need.checked_next_power_of_two().unwrap_or(need).max(1024).max(self.cap);
            self.cap = ncap;
            self.buf = if self.buf.is_null() {
                unsafe { pg_try_call(|| MemoryContextAllocExtended(self.cx.cast(), ncap, 1).cast::<u8>()) }?
            } else {
                unsafe { sift_pg_agg_exec::abi::pg_sys::repalloc_huge_try(self.buf, ncap) }?
            };
        }
        Ok(if self.buf.is_null() { ptr::null_mut() } else { unsafe { self.buf.add(self.len) } })
    }
    fn put(&mut self, src: *const u8, n: usize) -> Result<(), SiftError> {
        if n > 0 {
            let dst = self.room(n)?;
            unsafe { sift_pg_base::guard::copy_opt(src, dst, n) };
        }
        self.len += n;
        Ok(())
    }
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
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast()) };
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
            let mut cat =
                crate::plan::host::operations::ApStarBuild { action: 0, final_fn: fnoid, ..Default::default() };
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
            // SAFETY: PostgreSQL supplies the current backend user.
            let uid = unsafe { pg_try_call(|| GetUserId()) }?;
            check_execute(fnoid as u32, uid, cat.object_aggregate as i32)?;
            for f in [tfn_id, ffn] {
                if f != 0 {
                    check_execute(f as u32, owner as u32, cat.object_function as i32)?;
                }
            }
            let mut in_t = [0u32; 100];
            let n_a =
                unsafe { pg_try_call(|| (get_aggregate_argtypes(ref_p.cast(), in_t.as_mut_ptr())) as i64 as u64) }?
                    as i64;
            let nargs = list_length(u2p(args).cast()) as i64;
            let ndirect = list_length(u2p(adir).cast()) as i64;
            let spec_j = fd_get(gspec, FD_SIFTAGGSPEC_AGG) + (j as u64) * struct_size(SZ_SIFTAGGCALL);
            let arg_arr = pg::alloc_zero((nargs.max(1) as u64) * struct_size(SZ_AGGGENARG))?;
            let ordered = (akind as u8) != b'n';
            let hyp = (akind as u8) == b'h';
            let distinct = adist != 0;
            let sorted = ordered || distinct || aord != 0;
            let tty = unsafe {
                pg_try_call(|| {
                    (resolve_aggregate_transtype(
                        (fnoid) as u32,
                        (ag_tty) as u32,
                        in_t.as_mut_ptr(),
                        (n_a as u64) as i32,
                    )) as u64
                })
            }?;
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
            unsafe {
                pg_try_call(|| {
                    build_aggregate_transfn_expr(
                        in_t.as_mut_ptr(),
                        (n_a as u64) as i32,
                        (ndirect as u64) as i32,
                        avar != 0,
                        (tty) as u32,
                        (icoll) as u32,
                        (tfn_id) as u32,
                        (0) as u32,
                        &raw mut e,
                        ptr::null_mut(),
                    );
                })
            }?;
            let tfc = gen_init_fn(tfn_id, e, fd_addr(nga, FD_AGGGENAGG_TRANSFN), 1 + ntrans, icoll, gas)?;
            let strict = fd_get(nga, FD_AGGGENAGG_TRANSFN_FN_STRICT);
            fd_set_ptr(nga, FD_AGGGENAGG_TFC, tfc);
            fd_set(nga, FD_AGGGENAGG_STRICT, strict);
            fd_set(nga, FD_AGGGENAGG_INITNULL, u64::from(init_null));
            fd_set_ptr(nga, FD_AGGGENAGG_PERTRANS_AGGREF, ref_p);
            if ffn != 0 {
                let nfinal = if fextra != 0 { n_a + 1 } else { ndirect + 1 };
                unsafe {
                    pg_try_call(|| {
                        build_aggregate_finalfn_expr(
                            in_t.as_mut_ptr(),
                            (nfinal as u64) as i32,
                            (tty) as u32,
                            (aty) as u32,
                            (icoll) as u32,
                            (ffn) as u32,
                            &raw mut e,
                        );
                    })
                }?;
                let ffc = gen_init_fn(ffn, e, fd_addr(nga, FD_AGGGENAGG_FINALFN), nfinal, icoll, gas)?;
                fd_set(nga, FD_AGGGENAGG_HAS_FINAL, 1);
                fd_set(nga, FD_AGGGENAGG_NFINAL, nfinal as u64);
                fd_set_ptr(nga, FD_AGGGENAGG_FFC, ffc);
            }
            if cfn != 0 {
                let cfc = gen_init_fn(cfn, ptr::null_mut(), fd_addr(nga, FD_AGGGENAGG_COMBINEFN), 2, icoll, gas)?;
                fd_set(nga, FD_AGGGENAGG_HAS_COMBINE, 1);
                fd_set_ptr(nga, FD_AGGGENAGG_CFC, cfc);
            }
            if sfn != 0 {
                unsafe {
                    pg_try_call(|| {
                        build_aggregate_serialfn_expr((sfn) as u32, &raw mut e);
                    })
                }?;
                let sfc = gen_init_fn(sfn, e, fd_addr(nga, FD_AGGGENAGG_SERIALFN), 1, 0, gas)?;
                unsafe {
                    pg_try_call(|| {
                        build_aggregate_deserialfn_expr((dfn) as u32, &raw mut e);
                    })
                }?;
                let dfc = gen_init_fn(dfn, e, fd_addr(nga, FD_AGGGENAGG_DESERIALFN), 2, 0, gas)?;
                fd_set_ptr(nga, FD_AGGGENAGG_SFC, sfc);
                fd_set_ptr(nga, FD_AGGGENAGG_DFC, dfc);
            }
            if !init_null {
                // SAFETY: the catalog supplies non-null initial text and PostgreSQL owns its conversion.
                let iv = unsafe {
                    pg_try_call(|| {
                        let (mut infn, mut iop) = (0u32, 0u32);
                        getTypeInputInfo(tty as u32, &raw mut infn, &raw mut iop);
                        let cs = text_to_cstring(crate::pg::node_ptr(init_txt));
                        OidInputFunctionCall(infn, cs, iop, -1)
                    })
                }?;
                fd_set(nga, FD_AGGGENAGG_INITVAL, iv);
            }
            let dir = pg::alloc_zero((ndirect.max(1) as u64) * 8)?;
            let dirnull = pg::alloc_zero(ndirect.max(1) as u64)?;
            let ec = unsafe { pg_try_call(|| (CreateStandaloneExprContext()).cast::<sift_abi::PgNode>()) }?;
            fd_set_ptr(nga, FD_AGGGENAGG_DIR, dir);
            fd_set_ptr(nga, FD_AGGGENAGG_DIRNULL, dirnull);
            fd_set_ptr(nga, FD_AGGGENAGG_CX, ec);
            fd_set_ptr(nga, FD_AGGGENAGG_PERAGG_AGGREF, ref_p);
            arr_rw(gagg, 8, j as u64, true, (nga) as usize as u64);
            fd_set(gn.cast(), FD_AGGGEN_SORTED, u64::from(gsort != 0 || sorted));
            a.aggregate = nga.cast();
            Ok(true)
        }
        1 if a.kind != 0 => {
            if a.kind == 1 {
                let tfc = field_pointer(ga, FD_AGGGENAGG_TFC);
                fc_set_arg(tfc.cast(), a.final_fn as usize, a.combine_fn, a.serialize_fn != 0);
                return Ok(true);
            }
            let acc = a.input;
            let fc = field_pointer(ga, if a.kind == 2 { FD_AGGGENAGG_TFC } else { FD_AGGGENAGG_CFC });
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
                    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptm.cast()) };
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
                        unsafe {
                            pg_try_call(|| {
                                DeleteExpandedObject(ov);
                            })
                        }?;
                    } else {
                        let _ = pg::free(u2p(ov))?;
                    }
                }
            }
            fd_set(acc.cast(), FD_AGGACC_V0, nv);
            fd_set(acc.cast(), FD_AGGACC_N, ((f & !6) | if nl { 2 } else { 0 }) as u64);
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
                *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[v0, u64::from((n & 2) != 0)]);
                return Ok(true);
            }
            if a.kind == 1 {
                let ffc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_FFC);
                let ndir = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_NDIRECT);
                let dir = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DIR);
                let dnl = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DIRNULL);
                let idx = a.final_fn as usize;
                let (v, nl) = if idx <= ndir as usize {
                    (arr_rw(dir, 8, (idx - 1) as u64, false, 0), arr_rw(dnl, 1, (idx - 1) as u64, false, 0) != 0)
                } else {
                    (0, true)
                };
                fc_set_arg(ffc, idx, v, nl);
                *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[u64::from(nl)]);
            } else {
                let ffc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_FFC);
                let rbv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_RBYVAL);
                let rlen = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_RLEN);
                let (mut res, nl) = gen_invoke(gn.cast(), ga.cast(), ffc, true, a.final_fn != 0)?;
                if a.final_fn == 0 && !nl && rbv == 0 {
                    res = pg::copy_datum(res, 0, rlen as i64)?;
                }
                *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[res, u64::from(nl)]);
            }
            Ok(true)
        }
        3 => {
            let tmp = fd_ptr(gn.cast_const().cast(), FD_AGGGEN_TMP);
            let ptm = fd_ptr(tmp, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptm.cast()) };
            if a.kind == 0 {
                let buf = a.input.cast::<ApHugeBytes>();
                let sfc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_SFC);
                let tbv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TBYVAL);
                let tlen = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TLEN);
                if !sfc.is_null() {
                    fc_set_arg(sfc, 0, a.final_fn, false);
                    let (raw, _) = gen_invoke(gn.cast(), ga.cast(), sfc, false, false)?;
                    let r = unsafe {
                        pg_try_call(|| {
                            (pg_detoast_datum_packed(crate::pg::node_ptr(raw).cast())).cast::<sift_abi::PgNode>()
                        })
                    }?;
                    let len = varsize_any(r.cast()) as u32;
                    let hb = unsafe { &mut *buf };
                    hb.put((&raw const len).cast(), 4)?;
                    hb.put(r.cast(), len as usize)?;
                } else {
                    let sz = unsafe {
                        pg_try_call(|| (datumEstimateSpace(a.final_fn, false, (tbv) != 0, (tlen) as i32)) as u64)
                    }? as usize;
                    let len = sz as u32;
                    let hb = unsafe { &mut *buf };
                    hb.put((&raw const len).cast(), 4)?;
                    let mut at = hb.room(sz)?;
                    unsafe {
                        pg_try_call(|| {
                            datumSerialize(a.final_fn, false, (tbv) != 0, (tlen) as i32, (&raw mut at).cast());
                        })
                    }?;
                    hb.len += sz;
                }
                drop(_mcxt);
                inlines::reset_expr_context(tmp)?;
            } else {
                let mut tail = a.input.cast::<u8>();
                let mut len = 0u32;
                unsafe {
                    sift_pg_base::guard::copy_opt(tail, (&raw mut len).cast::<u8>(), 4);
                    tail = tail.add(4);
                }
                let dfc = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_DFC);
                let v = if !dfc.is_null() {
                    let cp = pg::alloc(u64::from(len))?;
                    unsafe { sift_pg_base::guard::copy_opt(tail, cp.cast::<u8>(), len as usize) };
                    fc_set_arg(dfc, 0, (cp) as usize as u64, false);
                    fc_set_arg(dfc, 1, 0, false);
                    gen_invoke(gn.cast(), ga.cast(), dfc, false, false)?.0
                } else {
                    let mut at = tail.cast_const();
                    let mut nl = false;
                    unsafe { pg_try_call(|| (datumRestore((&raw mut at).cast(), (&raw mut nl).cast())) as u64) }?
                };
                *a = crate::plan::host::operations::ApStarBuild::default()
                    .ptrs((unsafe { tail.add(len as usize) },))
                    .with_u(&[v]);
            }
            Ok(true)
        }
        4 => {
            // SAFETY: action 4 supplies the column and vector covering the selected row.
            let (col, vec) = unsafe { (&*a.aggregate.cast::<CAggGenCol>(), &*a.context.cast::<CSiftVec>()) };
            let row = a.final_fn as u16;
            let idx = usize::from(row);
            let mask = 1u64 << (idx & 63);
            // SAFETY: the vector covers this row, including its possibly unaligned bitmap words.
            let valid = vec.all_valid
                || (!vec.valid_mut_ptr().is_null()
                    && unsafe { vec.valid_mut_ptr().add(idx >> 6).read_unaligned() } & mask != 0);
            let (d, nl) = if valid {
                let value = match vec.ty() {
                    SVEC_F64 | SVEC_NUM128 | SVEC_DICT32 | SVEC_DATUM => {
                        native_datum_res(vec, row, col.typid, col.scale)?
                    }
                    SVEC_STRVIEW => native_datum_res(vec, row, sift_abi::pg::TEXTOID, col.scale)?,
                    _ => {
                        // SAFETY: the selected integer cell is valid and initialized.
                        integer_datum(unsafe { vec.int_at(idx) }, col.typid, col.scale)?
                    }
                };
                (value as u64, false)
            } else if !vec.nan_ptr().is_null() && unsafe { vec.nan_ptr().add(idx >> 6).read_unaligned() } & mask != 0 {
                // SAFETY: the guard catches PostgreSQL allocation errors.
                (unsafe { pg_try_call(|| sift_col_nan_numeric() as u64) }?, false)
            } else {
                (0, true)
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
