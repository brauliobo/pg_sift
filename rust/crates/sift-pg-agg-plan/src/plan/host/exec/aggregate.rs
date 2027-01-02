#![cfg(feature = "host-pg")]
use crate::pg::required_node;
use crate::plan::host::invoke::caught;

use super::u2p;
use crate::plan::host::client::{arr_rw, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::{inlines, invoke, operations, pg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_NUM128, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as pg_type;
use sift_pg_sys::pg::{AclResult, GetUserId, NullableDatum, get_func_name, resolve_aggregate_transtype};
#[repr(C)]
struct ApHugeBytes {
    cx: *mut c_void,
    buf: *mut u8,
    len: usize,
    cap: usize,
}
use crate::hooks::sift_col_nan_numeric;
use crate::plan::host::externs::getTypeInputInfo;
use crate::plan::node::datum::{integer_datum, native_datum_res};
use sift_pg_agg_abi::externs::{
    MemoryContextAllocExtended, aclcheck_error, datumEstimateSpace, datumRestore, datumSerialize,
    pg_detoast_datum_packed,
};
use sift_pg_agg_exec::generic::eval::{CAggGen, CAggGenAggHead, CAggGenArg, CAggGenCol};
use sift_pg_sys::pg::{FmgrInfo, FunctionCallInfo};
#[repr(C)]
pub(super) struct AggregateFunctions {
    transfn: FmgrInfo,
    finalfn: FmgrInfo,
    combinefn: FmgrInfo,
    tfc: FunctionCallInfo,
    ffc: FunctionCallInfo,
    cfc: FunctionCallInfo,
    serialfn: FmgrInfo,
    deserialfn: FmgrInfo,
    sfc: FunctionCallInfo,
    dfc: FunctionCallInfo,
    strict: bool,
    has_final: bool,
    has_combine: bool,
    nfinal: i32,
    ndirect: i32,
    transtype: u32,
    pub(super) tlen: i16,
    pub(super) tbyval: bool,
    rlen: i16,
    rbyval: bool,
    initval: usize,
    initnull: bool,
    dir: *mut usize,
    dirnull: *mut bool,
}
const _: () = {
    assert!(core::mem::offset_of!(AggregateFunctions, tfc) == 144);
    assert!(core::mem::offset_of!(AggregateFunctions, strict) == 280);
    assert!(core::mem::offset_of!(AggregateFunctions, dirnull) == 328);
};
pub(super) fn functions(agg: &operations::ApStarBuild) -> &AggregateFunctions {
    unsafe { &*agg.context.cast::<u8>().add(crate::plan::s1::exec::records::GenAgg::transfn_offset()).cast() }
}

unsafe extern "C" {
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
    fn DeleteExpandedObject(d: u64);
}
fn check_execute(oid: u32, role: u32, kind: i32) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL owns the function name for the duration of the guarded ACL check.
    unsafe {
        pg_try_call(|| {
            let result = sift_pg_sys::pg::object_aclcheck(1255, oid, role, 128);
            if result != AclResult::ACLCHECK_OK {
                aclcheck_error(result.0 as c_int, kind, get_func_name(oid));
            }
        })
    }
}
impl ApHugeBytes {
    fn room(&mut self, more: usize) -> Result<&mut [core::mem::MaybeUninit<u8>], SiftError> {
        unsafe {
            let need = self.len + more;
            if need > self.cap {
                let ncap = need.checked_next_power_of_two().unwrap_or(need).max(1024).max(self.cap);
                self.cap = ncap;
                self.buf = if self.buf.is_null() {
                    invoke::caught!(MemoryContextAllocExtended, self.cx.cast(), ncap, 1)?.cast()
                } else {
                    sift_pg_agg_exec::abi::pg_sys::repalloc_huge_try(self.buf, ncap)?
                };
            }
            let buf = sift_pg_base::guard::opt_slice_mut(self.buf.cast(), need);
            Ok(&mut buf[self.len..])
        }
    }
    fn put(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.room(bytes.len())?.write_copy_of_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}
#[inline]
fn fc_set_arg(fc: FunctionCallInfo, idx: usize, val: u64, isnull: bool) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut((*fc).args.as_mut_ptr(), idx + 1)[idx] =
            NullableDatum { value: val as usize, isnull };
    }
}
fn gen_init_fn(
    fnid: u64,
    expr: crate::pg::NodeOpt<'_>,
    fi: &mut FmgrInfo,
    nargs: i64,
    coll: u64,
    as_p: crate::pg::NodeOpt<'_>,
) -> Result<FunctionCallInfo, SiftError> {
    let mut ra = crate::plan::host::operations::ApStarBuild {
        action: 7,
        final_fn: fnid,
        combine_fn: coll,
        kind: nargs,
        aggregate: expr.as_ptr().cast(),
        context: ptr::from_mut(fi).cast(),
        input: as_p.as_ptr().cast(),
        ..Default::default()
    };
    operations::pg_star_build(&mut ra)?;
    Ok(ra.aggregate.cast())
}
fn gen_invoke(
    call: &operations::ApStarBuild,
    fc: FunctionCallInfo,
    is_final: bool,
    sw_tmp: bool,
) -> Result<(u64, bool), SiftError> {
    let mut ra = crate::plan::host::operations::ApStarBuild {
        action: 8,
        aggregate: call.aggregate,
        context: call.context,
        input: fc.cast(),
        final_fn: u64::from(is_final),
        combine_fn: u64::from(sw_tmp),
        ..Default::default()
    };
    operations::pg_star_build(&mut ra)?;
    Ok((ra.action, ra.final_fn != 0))
}
pub fn handle(a: &mut crate::plan::host::operations::ApStarBuild) -> Result<bool, SiftError> {
    unsafe {
        let sub = a.action;
        let (gn, ga) = (a.aggregate, a.context);
        match sub {
            0 => {
                let ref_p = a.context;
                let j = a.final_fn as i64;
                let ntrans = a.combine_fn as i64;
                let gen_ref = { &mut *gn.cast::<sift_pg_agg_exec::generic::eval::CAggGen>() };
                let gcx = gen_ref.cx;
                let gas = gen_ref.r#as.cast::<PgNode>();
                let gagg = gen_ref.agg;
                let gsort = gen_ref.sorted;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx.cast());
                let nga = pg::alloc_zero(struct_size(SZ_AGGGENAGG))?;
                let aggref = ref_p.cast();
                let agg = required_node::<pg_type::Aggref>(&aggref)?;
                let fnoid = u64::from(agg.aggfnoid());
                let aty = agg.aggtype();
                let icoll = u64::from(agg.inputcollid());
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
                let uid = invoke::caught!(GetUserId)?;
                check_execute(fnoid as u32, uid, cat.object_aggregate as i32)?;
                for f in [tfn_id, ffn] {
                    if f != 0 {
                        check_execute(f as u32, owner as u32, cat.object_function as i32)?;
                    }
                }
                let mut in_t = [0u32; 100];
                let n_a = invoke::caught!(get_aggregate_argtypes, ref_p.cast(), in_t.as_mut_ptr())? as i64;
                let nargs = agg.args().len() as i64;
                let ndirect = agg.aggdirectargs().len() as i64;
                let spec = crate::plan::host::invoke::need(
                    crate::plan::host::invoke::live!(gn.cast::<CAggGen>()),
                    "missing CAggGen",
                )?
                .spec();
                let arg_arr = pg::alloc_zero((nargs.max(1) as u64) * size_of::<CAggGenArg>() as u64)?;
                let ordered = agg.aggkind() as u8 != b'n';
                let hyp = agg.aggkind() as u8 == b'h';
                let distinct = !agg.aggdistinct().is_empty();
                let sorted = ordered || distinct || !agg.aggorder().is_empty();
                let tty = invoke::caught!(
                    resolve_aggregate_transtype,
                    fnoid as u32,
                    ag_tty as u32,
                    in_t.as_mut_ptr(),
                    n_a as i32
                )?;
                let t_ti = pg::type_layout(tty as u32)?;
                let r_ti = pg::type_layout(aty as u32)?;
                let head = { &mut *nga.cast::<CAggGenAggHead>() };
                head.j = j as i32;
                head.spec = &spec.calls[j as usize];
                head.r#ref = ref_p.cast();
                head.nargs = nargs as i32;
                head.ntrans = ntrans as i32;
                head.arg = arg_arr.cast();
                head.ordered = ordered;
                head.hyp = hyp;
                head.distinct = distinct;
                head.sorted = sorted;
                let f = {
                    &mut *nga
                        .cast::<u8>()
                        .add(crate::plan::s1::exec::records::GenAgg::transfn_offset())
                        .cast::<AggregateFunctions>()
                };
                f.transtype = tty as u32;
                f.tlen = t_ti.len as i16;
                f.tbyval = t_ti.byval != 0;
                f.rlen = r_ti.len as i16;
                f.rbyval = r_ti.byval != 0;
                f.ndirect = ndirect as i32;
                let mut e: *mut PgNode = ptr::null_mut();
                invoke::caught!(
                    build_aggregate_transfn_expr,
                    in_t.as_mut_ptr(),
                    (n_a as u64) as i32,
                    (ndirect as u64) as i32,
                    agg.aggvariadic(),
                    (tty) as u32,
                    (icoll) as u32,
                    (tfn_id) as u32,
                    (0) as u32,
                    &raw mut e,
                    ptr::null_mut(),
                )?;
                let gas_ref = PgRef::from_raw(gas);
                let tfc = gen_init_fn(tfn_id, PgRef::from_raw(e), &mut f.transfn, 1 + ntrans, icoll, gas_ref)?;
                f.tfc = tfc;
                f.strict = f.transfn.fn_strict;
                f.initnull = init_null;
                (*nga.cast::<crate::plan::s1::exec::records::GenAgg>())
                    .set_aggrefs(sift_pg_base::pg::borrow::PgRef::from_raw(ref_p.cast()));

                if ffn != 0 {
                    let nfinal = if fextra != 0 { n_a + 1 } else { ndirect + 1 };
                    invoke::caught!(
                        build_aggregate_finalfn_expr,
                        in_t.as_mut_ptr(),
                        (nfinal as u64) as i32,
                        (tty) as u32,
                        (aty) as u32,
                        (icoll) as u32,
                        (ffn) as u32,
                        &raw mut e,
                    )?;
                    let ffc = gen_init_fn(ffn, PgRef::from_raw(e), &mut f.finalfn, nfinal, icoll, gas_ref)?;
                    f.has_final = true;
                    f.nfinal = nfinal as i32;
                    f.ffc = ffc;
                }
                if cfn != 0 {
                    let cfc = gen_init_fn(cfn, None, &mut f.combinefn, 2, icoll, gas_ref)?;
                    f.has_combine = true;
                    f.cfc = cfc;
                }
                if sfn != 0 {
                    invoke::caught!(build_aggregate_serialfn_expr, (sfn) as u32, &raw mut e)?;
                    let sfc = gen_init_fn(sfn, PgRef::from_raw(e), &mut f.serialfn, 1, 0, gas_ref)?;
                    invoke::caught!(build_aggregate_deserialfn_expr, (dfn) as u32, &raw mut e)?;
                    let dfc = gen_init_fn(dfn, PgRef::from_raw(e), &mut f.deserialfn, 2, 0, gas_ref)?;
                    f.sfc = sfc;
                    f.dfc = dfc;
                }
                if !init_null {
                    let cs = pg::text_to_cstring(init_txt)?;
                    let iv = {
                        pg_try_call(|| {
                            let (mut infn, mut iop) = (0u32, 0u32);
                            getTypeInputInfo(tty as u32, &raw mut infn, &raw mut iop);
                            OidInputFunctionCall(infn, cs, iop, -1)
                        })
                    }?;
                    f.initval = iv as usize;
                }
                let dir = pg::alloc_zero((ndirect.max(1) as u64) * 8)?;
                let dirnull = pg::alloc_zero(ndirect.max(1) as u64)?;
                let ec = pg::standalone_context()?;
                f.dir = dir.cast();
                f.dirnull = dirnull.cast();
                head.cx = ec.cast();
                arr_rw(gagg.cast(), 8, j as u64, true, (nga) as usize as u64);
                gen_ref.sorted = gsort || sorted;
                a.aggregate = nga.cast();
                Ok(true)
            }
            1 if a.kind != 0 => {
                if a.kind == 1 {
                    let tfc = functions(a).tfc;
                    fc_set_arg(tfc.cast(), a.final_fn as usize, a.combine_fn, a.serialize_fn != 0);
                    return Ok(true);
                }
                let acc = a.input;
                let fc = if a.kind == 2 { functions(a).tfc } else { functions(a).cfc };
                let acc = acc.cast::<sift_abi::acc::Acc>();
                let ov = { (*acc).v0 };
                let f = a.index;
                fc_set_arg(fc.cast(), 0, ov, (f & 2) != 0);
                if a.kind == 3 {
                    fc_set_arg(fc.cast(), 1, a.final_fn, a.combine_fn != 0);
                }
                let (mut nv, nl) = gen_invoke(a, fc.cast(), false, true)?;
                let fns = functions(a);
                let (tbv, tlen) = (fns.tbyval, fns.tlen);
                let gacx = { (*ga.cast::<CAggGenAggHead>()).cx.cast::<PgNode>() };
                if !tbv && nv != ov {
                    let ptm = crate::pg::required_node::<pg_type::ExprContext>(&gacx)?.ecxt_per_tuple_memory();
                    if !nl {
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptm.cast());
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
                            caught!(DeleteExpandedObject, ov)?;
                        } else {
                            let _ = pg::free(u2p(ov))?;
                        }
                    }
                }
                (*acc).v0 = nv;
                (*acc).n = ((f & !6) | if nl { 2 } else { 0 }) as i64;

                if a.kind == 3 {
                    inlines::reset_expr_context({
                        (*gn.cast::<sift_pg_agg_exec::generic::eval::CAggGen>()).tmp.cast()
                    })?;
                }
                Ok(true)
            }
            2 if a.kind == 1 || a.kind == 2 || (a.kind == 0 && !functions(a).has_final) => {
                if a.kind == 0 {
                    let base = a.input;
                    let acc = crate::plan::host::invoke::need(
                        crate::plan::host::invoke::live!(base.cast::<sift_abi::acc::Acc>()),
                        "missing Acc",
                    )?;
                    let (v0, n) = (acc.v0, acc.n as u64);
                    *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[v0, u64::from((n & 2) != 0)]);
                    return Ok(true);
                }
                if a.kind == 1 {
                    let f = functions(a);
                    let (ffc, ndir) = (f.ffc, f.ndirect);
                    let (dir, dnl) = (f.dir.cast(), f.dirnull.cast());
                    let idx = a.final_fn as usize;
                    let (v, nl) = if idx <= ndir as usize {
                        (arr_rw(dir, 8, (idx - 1) as u64, false, 0), arr_rw(dnl, 1, (idx - 1) as u64, false, 0) != 0)
                    } else {
                        (0, true)
                    };
                    fc_set_arg(ffc, idx, v, nl);
                    *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[u64::from(nl)]);
                } else {
                    let f = functions(a);
                    let (ffc, rbv, rlen) = (f.ffc, f.rbyval, f.rlen);
                    let (mut res, nl) = gen_invoke(a, ffc, true, a.final_fn != 0)?;
                    if a.final_fn == 0 && !nl && !rbv {
                        res = pg::copy_datum(res, 0, rlen as i64)?;
                    }
                    *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[res, u64::from(nl)]);
                }
                Ok(true)
            }
            3 => {
                let tmp = { (*gn.cast::<sift_pg_agg_exec::generic::eval::CAggGen>()).tmp.cast() };
                let ptm = crate::pg::required_node::<pg_type::ExprContext>(&tmp)?.ecxt_per_tuple_memory();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptm.cast());
                if a.kind == 0 {
                    let hb = { &mut *a.input.cast::<ApHugeBytes>() };
                    let f = functions(a);
                    let (sfc, tbv, tlen) = (f.sfc, f.tbyval, f.tlen);
                    if !sfc.is_null() {
                        fc_set_arg(sfc, 0, a.final_fn, false);
                        let (raw, _) = gen_invoke(a, sfc, false, false)?;
                        let r = invoke::caught!(pg_detoast_datum_packed, crate::pg::node_ptr(raw).cast())?;
                        let bytes = sift_pg_base::guard::opt_slice(r.cast::<u8>(), pg_type::VARSIZE_ANY(r.cast()));
                        let len = bytes.len() as u32;
                        hb.put(&len.to_ne_bytes())?;
                        hb.put(bytes)?;
                    } else {
                        let sz = invoke::caught!(datumEstimateSpace, a.final_fn, false, tbv, i32::from(tlen))? as usize;
                        let len = sz as u32;
                        hb.put(&len.to_ne_bytes())?;
                        let mut at = hb.room(sz)?.as_mut_ptr().cast::<u8>();
                        invoke::caught!(datumSerialize, a.final_fn, false, tbv, (tlen) as i32, (&raw mut at).cast())?;
                        hb.len += sz;
                    }
                    drop(_mcxt);
                    inlines::reset_expr_context(tmp)?;
                } else {
                    let mut tail = a.input.cast::<u8>();
                    let mut len = 0u32;
                    sift_pg_base::guard::copy_opt(tail, (&raw mut len).cast::<u8>(), 4);
                    tail = tail.add(4);

                    let dfc = functions(a).dfc;
                    let v = if !dfc.is_null() {
                        let cp = pg::alloc(u64::from(len))?;
                        sift_pg_base::guard::copy_opt(tail, cp.cast::<u8>(), len as usize);
                        fc_set_arg(dfc, 0, (cp) as usize as u64, false);
                        fc_set_arg(dfc, 1, 0, false);
                        gen_invoke(a, dfc, false, false)?.0
                    } else {
                        let mut at = tail.cast_const();
                        let mut nl = false;
                        invoke::caught!(datumRestore, (&raw mut at).cast(), (&raw mut nl).cast())? as u64
                    };
                    *a = crate::plan::host::operations::ApStarBuild::default()
                        .ptrs((tail.wrapping_add(len as usize),))
                        .with_u(&[v]);
                }
                Ok(true)
            }
            4 => {
                let (col, vec) = { (&*a.aggregate.cast::<CAggGenCol>(), &*a.context.cast::<CSiftVec>()) };
                let row = a.final_fn as u16;
                let idx = usize::from(row);
                let (word, mask) = (idx >> 6, 1u64 << (idx & 63));
                let valid = vec.all_valid
                    || (!vec.valid_mut_ptr().is_null()
                        && sift_pg_base::guard::opt_slice(vec.valid_mut_ptr(), word + 1)[word] & mask != 0);
                let (d, nl) = if valid {
                    let value = match vec.ty() {
                        SVEC_F64 | SVEC_NUM128 | SVEC_DICT32 | SVEC_DATUM => {
                            native_datum_res(vec, row, col.typid, col.scale)?
                        }
                        SVEC_STRVIEW => native_datum_res(vec, row, sift_abi::pg::TEXTOID, col.scale)?,
                        _ => integer_datum(vec.int_at(idx), col.typid, col.scale)?,
                    };
                    (value as u64, false)
                } else if !vec.nan_ptr().is_null()
                    && sift_pg_base::guard::opt_slice(vec.nan_ptr(), word + 1)[word] & mask != 0
                {
                    (invoke::caught!(sift_col_nan_numeric)? as u64, false)
                } else {
                    (0, true)
                };
                *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[d, u64::from(nl)]);
                Ok(true)
            }
            6 if a.kind == 0 => {
                let base = a.aggregate;
                let (f, arg) = {
                    (
                        &*base
                            .cast::<u8>()
                            .add(crate::plan::s1::exec::records::GenAgg::transfn_offset())
                            .cast::<AggregateFunctions>(),
                        (*base.cast::<CAggGenAggHead>()).arg.as_ref(),
                    )
                };
                *a = crate::plan::host::operations::ApStarBuild::default().with_u(&[
                    u64::from(f.combinefn.fn_strict),
                    u64::from(!f.sfc.is_null() && !f.dfc.is_null()),
                    u64::from(arg.is_some_and(|arg| arg.varies)),
                    arg.map_or(0, |arg| u64::from(arg.typid)),
                ]);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
