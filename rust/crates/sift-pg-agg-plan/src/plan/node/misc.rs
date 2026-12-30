//! Live C-ABI cutover for FIFO, lateral registration, window tlist rewrite,
//! pg_exec lifecycle, builtin proc syscache, cube/linear/numeric-paths, and
//! OSA mode/ship (replaces `src/host_pg/agg_exec_misc.c`).
use sift_pg_base::pg::ast::list_iter_int;

use crate::hooks::pg_fields;
use crate::plan::abi::unnest::PROVOLATILE_VOLATILE;
use crate::plan::node::ca;
use crate::plan::node::snapshot;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_abi::core_expr_str;
use sift_pg_base::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::{HostMemCtx, PgList};
use sift_agg_vexpr::agg_root::{BuiltinProcEntry, classify_builtin_pair, parse_pg_int_op};
use sift_host::SiftError;

use super::{
    INT2OID, INT4OID, INT8OID, NUMERICOID, RECORDOID, SAGG_AVG, SAGG_SRC_ATTR, SAGG_SUM,
    SVD_PG_EXPR, pg_alloc_cx, pg_bms_add, pg_free, pg_lappend, pg_lappend_oid, pg_list_len,
    pg_list_nth, rs_out, rs_void,
};
use crate::hooks::sift_agg_pgexpr_item;
use crate::hooks::{agg_preagg_star_ok_inner, agg_spec_cubeable_inner};
use crate::plan::group::root::{builtin_cache_lookup, builtin_cache_store};
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_cube_approx::CSiftAggLinear;
use sift_pg_agg_abi::externs::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

const PROVOLATILE_IMMUTABLE: i8 = b'i' as i8;
const BUILTIN_NEVER_RAISES: u8 = 1;
const BUILTIN_ALWAYS_RAISES: u8 = 2;

/* ---- 1. Tuplestore FIFO (agg/ffi.h) ---- */

pub use sift_pg_agg_abi::stream_exec::CSiftAggFifo;

pub unsafe extern "C" fn sift_agg_fifo_open(f: *mut CSiftAggFifo, query_cx: *mut HostMemCtx) {
    rs_void(|| super::direct::fifo_init(f.cast(), query_cx.cast()));
}

pub unsafe extern "C" fn sift_agg_fifo_put(
    f: *mut CSiftAggFifo,
    desc: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    unsafe {
        rs_void(|| {
            // SAFETY: caller guarantees `f` is valid.
            let fifo = &*f;
            let (store, row_cx) = (fifo.store, fifo.row_cx);
            super::direct::tuplestore_put(
                store.cast(),
                desc.cast(),
                values as *mut sift_abi::PgNode,
                isnull as *mut sift_abi::PgNode,
            )?;
            sift_r3_mcxt_reset(row_cx);
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_fifo_get(f: *mut CSiftAggFifo, slot: *mut c_void) -> *mut c_void {
    unsafe {
        rs_out(|| {
            let store = (&*f).store;
            let cx = super::direct::chunk_cx(store.cast());
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast::<HostMemCtx>());
            let res = super::direct::tuplestore_get(store.cast(), slot.cast());
            drop(_old_mcxt);
            if res? {
                return Ok(slot);
            }
            snapshot::clear_store(store.cast())?;
            Ok(ptr::null_mut())
        })
    }
}

pub unsafe extern "C" fn sift_agg_fifo_clear(f: *mut CSiftAggFifo) {
    rs_void(|| super::direct::tuplestore_clear_store(unsafe { (&*f).store.cast() }));
}

pub unsafe fn sift_agg_fifo_close(f: *mut CSiftAggFifo) {
    unsafe {
        rs_void(|| {
            // SAFETY: caller guarantees `f` is valid.
            let fifo = &*f;
            let (store, row_cx) = (fifo.store, fifo.row_cx);
            if !store.is_null() {
                snapshot::end_store(store.cast())?;
            }
            if !row_cx.is_null() {
                sift_r3_mcxt_delete(row_cx);
            }
            {
                let fifo = &mut *f;
                fifo.row_cx = ptr::null_mut();
                fifo.store = ptr::null_mut();
            }
            Ok(())
        });
    }
}

/* ---- 2. Lateral RTE registration (agg/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_lateral_register(
    root: *mut sift_abi::HostPlannerInfo,
    dim: *mut c_void,
    plan: *mut c_void,
) {
    rs_void(|| ca::register_dim(root.cast(), dim.cast(), plan.cast()));
}

/* ---- 3. Window EXPLAIN tlist rewrite (agg/win/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_window_finish_tlist(
    plan: *mut sift_abi::handles::SiftPlanSnapshot,
) {
    let plan: *mut sift_abi::PgNode = plan.cast();
    rs_void(|| {
        if !ca::custom_op(false, true, false, false, plan, ptr::null_mut())?.0 {
            return Ok(());
        }
        let p1 = snapshot::plan_details(plan)?;
        let orig_tlist = p1.keys;
        let mut out_tlist = ptr::null_mut();
        for te in crate::plan::node::pg_list_ptrs(orig_tlist.cast()) {
            let expr = pg_fields::target_expr(te as *const _);
            let new_expr = if pg_fields::tag(expr as *const _) == 13 {
                // WindowFunc -> Aggref via op 25
                let (w_flt, w_fn, w_ty, w_coll, w_icoll, w_loc, w_star) =
                    ca::window_info(expr.cast())?;
                let wargs = crate::pg::u64_const::<sift_abi::PgNode>(native_ast::window_args(
                    expr as *const _,
                ));
                let mut a_args = ptr::null_mut();
                let mut a_types = ptr::null_mut();
                for (j, arg) in unsafe {
                    sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(wargs.cast())
                }
                .enumerate()
                {
                    let te_arg = ca::entry_op(
                        false,
                        false,
                        true,
                        ptr::null_mut(),
                        arg,
                        (j + 1) as i32,
                        0,
                        0,
                        0,
                        0,
                        0,
                    )?;
                    a_args = pg_lappend(a_args, te_arg)?.cast();
                    a_types =
                        pg_lappend_oid(a_types, native_ast::expr_type(arg as *const _)? as u32)?
                            .cast();
                }
                ca::aggref(
                    w_star,
                    w_flt,
                    a_args.cast(),
                    a_types.cast(),
                    ptr::null_mut(),
                    w_loc,
                    w_fn,
                    w_ty,
                    w_coll,
                    w_icoll,
                )?
            } else {
                ptr::null_mut()
            };
            let (_, _, targets, _) = ca::custom_op(false, false, true, false, te, new_expr)?;
            out_tlist = pg_lappend(out_tlist, targets)?.cast();
        }
        ca::custom_op(true, false, false, false, plan, out_tlist.cast())?;
        Ok(())
    });
}

/* ---- 4. Spec PG ExprState lifecycle (agg/ffi.h) ---- */

pub use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;

pub fn exec_begin_res(
    spec_ptr: *mut CSiftAggSpec,
    ps: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let (qual, qual_uncast, heap_qual, cx) = ca::quals(true, spec_ptr.cast(), ps, ptr::null_mut())?;
    let x = pg_alloc_cx(
        cx.cast(),
        size_of::<CSiftAggExec>(),
        align_of::<CSiftAggExec>(),
        true,
    )?
    .cast::<CSiftAggExec>();
    // SAFETY: `spec_ptr` and `x` are valid.
    let pgexpr = unsafe { (&*spec_ptr).pgexpr };
    let nitems = pg_list_len(pgexpr.cast())?;
    let items = pg_alloc_cx(
        cx.cast(),
        nitems.max(1) * size_of::<*mut sift_abi::PgNode>(),
        8,
        true,
    )?
    .cast::<*mut sift_abi::PgNode>();
    unsafe {
        let x = &mut *x;
        x.ps = ps.cast();
        x.qual = qual.cast();
        x.qual_uncast = qual_uncast.cast();
        x.heap_qual = heap_qual.cast();
        x.item = items.cast();
    }
    for (i, item) in
        unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgList>(pgexpr.cast()) }
            .take(nitems)
            .enumerate()
    {
        let e0 = pg_list_nth(item, 0)?;
        if super::direct::pgexpr_exec(e0)? {
            let oa = ca::expression(spec_ptr.cast(), cx, ps, i as i32)?;
            unsafe { sift_pg_base::guard::opt_slice_mut(items, nitems)[i] = oa };
        }
    }
    let ext = unsafe { (&*spec_ptr).ext };
    if let Some(extension) = unsafe { ext.as_ref() } {
        let jexpr = extension.jexpr;
        let j_iter =
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(jexpr.cast()) };
        let nj = j_iter.len();
        let mut joined: *mut *mut sift_abi::PgNode = ptr::null_mut();
        for (i, e) in j_iter.enumerate() {
            if super::direct::pgexpr_exec(e)? {
                if joined.is_null() {
                    joined =
                        pg_alloc_cx(cx.cast(), nj * size_of::<*mut sift_abi::PgNode>(), 8, true)?
                            .cast::<*mut sift_abi::PgNode>();
                    unsafe { (&mut *x).joined = joined.cast() };
                }
                let (_, ka) = ca::eval(false, cx, ps, ext.cast(), e, 0)?;
                unsafe { sift_pg_base::guard::opt_slice_mut(joined, nj)[i] = ka };
            }
        }
    }
    unsafe { (&mut *spec_ptr).exec = x.cast() };
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_begin(spec: *mut CSiftAggSpec, ps: *mut c_void) {
    rs_void(|| exec_begin_res(spec, ps.cast()));
}

fn reset_pgexpr_arr(arr: *mut *mut sift_abi::PgNode, list: *const PgList) -> Result<(), SiftError> {
    if arr.is_null() {
        return Ok(());
    }
    for &expr in unsafe { crate::guard::opt_slice(arr, pg_list_len(list)?) } {
        snapshot::reset_expr_cache(expr)?;
    }
    Ok(())
}

pub fn exec_reset_res(spec_ptr: *const CSiftAggSpec) -> Result<(), SiftError> {
    if spec_ptr.is_null() {
        return Ok(());
    }
    // SAFETY: `spec_ptr` is non-null and valid.
    let spec = unsafe { &*spec_ptr };
    if spec.exec.is_null() {
        return Ok(());
    }
    let x = unsafe { &*spec.exec.cast::<CSiftAggExec>() };
    for p in [x.qual, x.qual_uncast] {
        snapshot::reset_expr_cache(p.cast())?;
    }
    reset_pgexpr_arr(x.item.cast(), spec.pgexpr.cast())?;
    if !spec.ext.is_null() {
        let ext = unsafe { &*spec.ext };
        if !x.joined.is_null() {
            for &key in unsafe { crate::guard::opt_slice(x.joined, pg_list_len(ext.jexpr.cast())?) }
            {
                snapshot::reset_key(key.cast())?;
            }
        }
        reset_pgexpr_arr(x.map_joined.cast(), ext.jexpr.cast())?;
        reset_pgexpr_arr(x.map_resid.cast(), ext.resid.cast())?;
    }
    Ok(())
}

pub unsafe extern "C" fn sift_agg_exec_reset(spec: *const CSiftAggSpec) {
    rs_void(|| exec_reset_res(spec));
}

pub unsafe extern "C" fn sift_agg_exec_context(spec: *const CSiftAggSpec) -> *mut c_void {
    rs_out(|| {
        Ok(ca::eval(
            true,
            spec as *mut sift_abi::PgNode,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )?
        .1)
    })
    .cast()
}

pub fn exec_rebind_vqual_res(
    spec_ptr: *mut CSiftAggSpec,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: `spec_ptr` is valid.
    let spec = unsafe { &*spec_ptr };
    if spec.exec.is_null() {
        return Ok(());
    }
    let old_x = unsafe { *spec.exec.cast::<CSiftAggExec>() };
    let x = pg_alloc_cx(
        cx,
        size_of::<CSiftAggExec>(),
        align_of::<CSiftAggExec>(),
        false,
    )?
    .cast::<CSiftAggExec>();
    let (qual, qual_uncast, _, _) = ca::quals(false, spec_ptr.cast(), old_x.ps.cast(), cx.cast())?;
    unsafe {
        x.write(CSiftAggExec {
            qual: qual.cast(),
            qual_uncast: qual_uncast.cast(),
            ..old_x
        });
    }
    unsafe { (&mut *spec_ptr).exec = x.cast() };
    Ok(())
}

/* ---- 5. Builtin proc syscache leaf (agg/ffi.h) ---- */

fn lookup_builtin_proc(fid: u32) -> Result<BuiltinProcEntry, SiftError> {
    unsafe extern "C" {
        fn sift_ca_generation(value0: *mut u64) -> sift_abi::SiftStatus;
    }
    let mut epoch = 0u64;
    // SAFETY: `sift_ca_generation` only reads the current proc-memo generation counter.
    let _ = unsafe { sift_ca_generation(&raw mut epoch) };
    let slot = match builtin_cache_lookup(fid, epoch) {
        Ok(hit) => return Ok(hit),
        Err(s) => s,
    };
    let (p_name, p_src, prorettype, provolatile, proretset, vol_quiet_noargs) =
        ca::procedure_meta(fid)?;
    // SAFETY: `p_name` (proname) and `p_src` (prosrc) are palloc'd C strings.
    let proname = unsafe { sift_pg_base::guard::cstr_or_empty(p_name.cast::<c_char>()) };
    let prosrc = unsafe { sift_pg_base::guard::cstr_or_empty(p_src.cast::<c_char>()) };
    let cls = classify_builtin_pair(proname, prosrc);
    pg_free(p_name);
    pg_free(p_src);
    let entry = BuiltinProcEntry {
        fid,
        epoch,
        prorettype,
        cls,
        provolatile: provolatile as u8,
        proretset,
        vol_quiet_noargs,
    };
    builtin_cache_store(slot, entry);
    Ok(entry)
}

fn builtin_fid_raises_core(
    fid: u32,
    args: *mut sift_abi::PgNode,
    result: u32,
    inputcollid: u32,
    unfolded: bool,
    in_body: c_int,
    unrun: bool,
    unplanned: bool,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
    queries_slice: Option<&[u64]>,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    let e = lookup_builtin_proc(fid)?;
    if unrun {
        let vol_bad = (e.provolatile as i32) == PROVOLATILE_VOLATILE
            && !(e.vol_quiet_noargs && args.is_null());
        if vol_bad {
            return Ok(true);
        }
        if unplanned && crate::ile::call_raises_ops::unplanned_const_call_impl(fid, args)? {
            return Ok(true);
        }
    }
    let mut planned_const = !unfolded
        && in_body <= 0
        && !unplanned
        && (e.provolatile as i8) == PROVOLATILE_IMMUTABLE
        && !e.proretset
        && result != RECORDOID
        && e.prorettype != RECORDOID;
    if planned_const {
        for item in crate::plan::node::pg_list_ptrs(args.cast()) {
            if pg_fields::tag((item) as *const _) != 2 {
                planned_const = false;
                break;
            }
        }
    }
    if planned_const {
        return Ok(false);
    }
    if e.cls == BUILTIN_NEVER_RAISES {
        if crate::ile::call_raises_ops::type_user_range_impl(result)? {
            return Ok(true);
        }
        for item in crate::plan::node::pg_list_ptrs(args.cast()) {
            let t = native_ast::expr_type((item) as *const _)? as u32;
            if crate::ile::call_raises_ops::type_user_compared_impl(t)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if e.cls == BUILTIN_ALWAYS_RAISES {
        return Ok(true);
    }
    let queries_ptr = match queries_slice {
        Some(sl) if !sl.is_empty() => crate::pg::node_ptr(crate::hooks::pg_node_list(sl, false)?),
        Some(_) => ptr::null_mut(),
        None => queries.cast(),
    };
    ca::procedure_quals(
        fid,
        result,
        inputcollid,
        args,
        quals,
        rtable.cast(),
        queries_ptr,
        ignore_bc_trunc,
    )
}

pub unsafe extern "C" fn agg_builtin_fid_raises(
    fid: u32,
    args: *mut c_void,
    result: u32,
    inputcollid: u32,
    unfolded: bool,
    in_body: c_int,
    unrun: bool,
    unplanned: bool,
    quals: *mut c_void,
    rtable: *mut PgList,
    queries: *mut PgList,
    ignore_bc_trunc: bool,
) -> bool {
    rs_out(|| {
        builtin_fid_raises_impl(
            fid,
            args.cast(),
            result,
            inputcollid,
            unfolded,
            in_body,
            unrun,
            unplanned,
            quals.cast(),
            rtable,
            queries,
            ignore_bc_trunc,
        )
    })
}

/* ---- 6. Cube / Linear / Numeric Paths (agg/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_preagg_star_ok(spec: *const CSiftAggSpec) -> bool {
    unsafe { agg_preagg_star_ok_inner(spec) }
}

pub unsafe fn sift_agg_spec_cubeable(
    spec: *const CSiftAggSpec,
    sketches: bool,
    paths: bool,
    sets: bool,
) -> bool {
    unsafe { agg_spec_cubeable_inner(spec, sketches, paths, sets) }
}

#[inline]
const fn oid_is_int(oid: u32) -> bool {
    matches!(oid, INT2OID | INT4OID | INT8OID)
}

pub unsafe fn sift_agg_agg_linear(
    spec_ptr: *const CSiftAggSpec,
    a_ptr: *const CSiftAggCall,
    lin_ptr: *mut CSiftAggLinear,
) -> bool {
    unsafe {
        rs_out(|| {
            // SAFETY: caller guarantees `spec_ptr`, `a_ptr`, `lin_ptr` are valid.
            let (spec, a) = (&*spec_ptr, &*a_ptr);
            if a.arg.derive <= 0 || (a.kind != SAGG_SUM && a.kind != SAGG_AVG) {
                return Ok(false);
            }
            let d = &spec.derive[(a.arg.derive - 1) as usize];
            if d.kind != SVD_PG_EXPR {
                return Ok(false);
            }
            let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
            {
                sift_agg_pgexpr_item(spec_ptr, d as *const core_expr_str::CSiftAggDerive, &mut it);
            }
            if it.nin != 1
                || it.col[0].src != SAGG_SRC_ATTR
                || it.col[0].jleaf != 0
                || !oid_is_int(it.col[0].typid)
            {
                return Ok(false);
            }
            let e = (it.expr).cast::<sift_abi::PgNode>();
            if pg_fields::tag(e.cast_const()) != 4 {
                return Ok(false);
            }
            let args = pg_fields::op_args(e.cast_const());
            let opfuncid = (pg_fields::operator(e.cast_const()) >> 32) as u32;
            let res_type = native_ast::expr_type(e.cast_const())? as u32;
            if pg_list_len(args.cast())? != 2 || !oid_is_int(res_type) {
                return Ok(false);
            }
            let fa = ca::column_op(1, 0, 0, 0, opfuncid, 0)?;
            if fa.arg1.is_null() {
                return Ok(false);
            }
            let fname = CStr::from_ptr(fa.arg1.cast::<c_char>())
                .to_str()
                .unwrap_or("");
            let o = parse_pg_int_op(fname);
            if o == 0 {
                return Ok(false);
            }
            let l = pg_list_nth(args.cast(), 0)?;
            let r = pg_list_nth(args.cast(), 1)?;
            let lt = pg_fields::tag(l as *const _);
            let rt = pg_fields::tag(r as *const _);
            let var_left = lt == 1 && rt == 2;
            if !var_left && !(lt == 2 && rt == 1) {
                return Ok(false);
            }
            let (var, k_node) = if var_left { (l, r) } else { (r, l) };
            let kpk = pg_fields::const_info(k_node as *const _);
            let ktype = (kpk & 0xffff_ffff) as u32;
            let knull = (kpk >> 32) != 0;
            let vtype = native_ast::expr_type(var as *const _)? as u32;
            if knull || !oid_is_int(ktype) || !oid_is_int(vtype) {
                return Ok(false);
            }
            let cv = snapshot::expression(k_node)?;
            let kv = match ktype {
                INT2OID => i64::from(cv.value as i16),
                INT4OID => i64::from(cv.value as i32),
                _ => cv.value as i64,
            };
            if o == b'-' && var_left && kv == i64::MIN {
                return Ok(false);
            }
            {
                *lin_ptr = CSiftAggLinear {
                    mul: if o == b'*' {
                        kv
                    } else if o == b'-' && !var_left {
                        -1
                    } else {
                        1
                    },
                    add: if o == b'*' {
                        0
                    } else if o == b'+' || !var_left {
                        kv
                    } else {
                        -kv
                    },
                    r#type: res_type,
                };
            }
            Ok(true)
        })
    }
}

pub unsafe extern "C" fn sift_agg_numeric_paths(
    spec_ptr: *const CSiftAggSpec,
) -> *mut sift_abi::PgBitmapset {
    rs_out(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let mut paths = ptr::null_mut();
        for i_item in unsafe { list_iter_int(spec.exact_numeric_paths.cast()) } {
            let leaf = i_item;
            paths = pg_bms_add(paths, leaf)?.cast();
        }
        for a in unsafe { guard::opt_slice(spec.agg, spec.naggs.max(0) as usize) } {
            if a.arg.typid == NUMERICOID && a.arg.jleaf > 0 {
                paths = pg_bms_add(paths, i32::from(a.arg.jleaf - 1))?.cast();
            }
        }
        Ok(paths)
    })
}
pub(crate) fn builtin_fid_raises_slice(
    fid: u32,
    args: *mut sift_abi::PgNode,
    result: u32,
    inputcollid: u32,
    unfolded: bool,
    in_body: c_int,
    unrun: bool,
    unplanned: bool,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries_slice: &[u64],
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    builtin_fid_raises_core(
        fid,
        args,
        result,
        inputcollid,
        unfolded,
        in_body,
        unrun,
        unplanned,
        quals,
        rtable,
        ptr::null_mut(),
        Some(queries_slice),
        ignore_bc_trunc,
    )
}
pub(crate) fn builtin_fid_raises_impl(
    fid: u32,
    args: *mut sift_abi::PgNode,
    result: u32,
    inputcollid: u32,
    unfolded: bool,
    in_body: c_int,
    unrun: bool,
    unplanned: bool,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    builtin_fid_raises_core(
        fid,
        args,
        result,
        inputcollid,
        unfolded,
        in_body,
        unrun,
        unplanned,
        quals,
        rtable,
        queries,
        None,
        ignore_bc_trunc,
    )
}
