//! Live C-ABI cutover for FIFO, lateral registration, window tlist rewrite,
//! pg_exec lifecycle, builtin proc syscache, cube/linear/numeric-paths, and
//! OSA mode/ship (replaces `src/host_pg/agg_exec_misc.c`).

use crate::hooks::pg_fields;
use crate::plan::abi::unnest::PROVOLATILE_VOLATILE;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::snapshot;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem;
use core::ptr;
use sift_pg_agg_abi::core_expr_str;
use sift_pg_base::guard;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::{HostMemCtx, PgList};
use sift_agg_vexpr::agg_root::{BuiltinProcEntry, classify_builtin_pair, parse_pg_int_op};
use sift_host::SiftError;

use super::{
    INT2OID, INT4OID, INT8OID, NUMERICOID, RECORDOID, SAGG_AVG, SAGG_SRC_ATTR, SAGG_SUM,
    SVD_PG_EXPR, pg_alloc_cx, pg_bms_add, pg_free, pg_lappend, pg_lappend_oid, pg_list_len,
    pg_list_nth, pg_list_nth_int, rs_out, rs_void,
};
use crate::hooks::sift_agg_pgexpr_item;
use crate::hooks::{agg_preagg_star_ok_inner, agg_spec_cubeable_inner};
use crate::plan::group::root::{builtin_cache_lookup, builtin_cache_store};
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_cube_approx::CSiftAggLinear;
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;

const PROVOLATILE_IMMUTABLE: i8 = b'i' as i8;
const BUILTIN_NEVER_RAISES: u8 = 1;
const BUILTIN_ALWAYS_RAISES: u8 = 2;

/* ---- 1. Tuplestore FIFO (agg/ffi.h) ---- */

pub use sift_pg_agg_abi::stream_exec::CSiftAggFifo;

pub unsafe extern "C" fn sift_agg_fifo_open(f: *mut CSiftAggFifo, query_cx: *mut HostMemCtx) {
    rs_void(|| {
        let mut a = ca::TupleStore::default();
        a.oid0 = 0;
        a.arg0 = f.cast();
        a.arg1 = query_cx.cast();
        a.execute()
    });
}

pub unsafe extern "C" fn sift_agg_fifo_put(
    f: *mut CSiftAggFifo,
    desc: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `f` is valid.
        let (store, row_cx) = unsafe { ((*f).store, (*f).row_cx) };
        let mut a = ca::TupleStore::default();
        a.oid0 = 1;
        a.index0 = 0;
        a.arg0 = store.cast();
        a.arg1 = desc.cast();
        a.arg2 = values.cast_mut().cast();
        a.arg3 = isnull.cast_mut().cast();
        a.execute()?;
        unsafe { sift_r3_mcxt_reset(row_cx) };
        Ok(())
    });
}

pub unsafe extern "C" fn sift_agg_fifo_get(f: *mut CSiftAggFifo, slot: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let store = unsafe { (*f).store };
        let mc = ca::TupleStore {
            oid0: 1,
            index0: 4,
            arg0: store.cast(),
            ..Default::default()
        }
        .run()?;
        let old = unsafe { sift_r3_mcxt_switch(mc.arg1.cast::<HostMemCtx>()) };
        let mut a = ca::TupleStore::default();
        a.oid0 = 1;
        a.index0 = 1;
        a.arg0 = store.cast();
        a.arg1 = slot.cast();
        let res = a.execute();
        unsafe { sift_r3_mcxt_switch(old) };
        res?;
        if a.flag0 {
            return Ok(slot);
        }
        snapshot::clear_store(store.cast())?;
        Ok(ptr::null_mut())
    })
}

pub unsafe extern "C" fn sift_agg_fifo_clear(f: *mut CSiftAggFifo) {
    rs_void(|| {
        let mut a = ca::TupleStore::default();
        a.oid0 = 1;
        a.index0 = 2;
        a.arg0 = unsafe { (*f).store.cast() };
        a.execute()
    });
}

pub unsafe fn sift_agg_fifo_close(f: *mut CSiftAggFifo) {
    rs_void(|| {
        // SAFETY: caller guarantees `f` is valid.
        let (store, row_cx) = unsafe { ((*f).store, (*f).row_cx) };
        if !store.is_null() {
            snapshot::end_store(store.cast())?;
        }
        if !row_cx.is_null() {
            unsafe { sift_r3_mcxt_delete(row_cx) };
        }
        unsafe {
            (*f).row_cx = ptr::null_mut();
            (*f).store = ptr::null_mut();
        }
        Ok(())
    });
}

/* ---- 2. Lateral RTE registration (agg/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_lateral_register(
    root: *mut sift_abi::HostPlannerInfo,
    dim: *mut c_void,
    plan: *mut c_void,
) {
    rs_void(|| {
        let mut a = ca::Register::default();
        a.arg0 = root.cast();
        a.arg1 = dim.cast();
        a.arg2 = plan.cast();
        a.execute()
    });
}

/* ---- 3. Window EXPLAIN tlist rewrite (agg/win/ffi.h) ---- */

pub unsafe extern "C" fn sift_agg_window_finish_tlist(
    plan: *mut sift_abi::handles::SiftPlanSnapshot,
) {
    let plan: *mut sift_abi::PgNode = plan.cast();
    rs_void(|| {
        let chk = ca::Custom {
            state: plan,
            flag1: true,
            ..Default::default()
        }
        .run()?;
        if !chk.flag2 {
            return Ok(());
        }
        let p1 = snapshot::plan_details(plan)?;
        let orig_tlist = p1.keys;
        let mut out_tlist = ptr::null_mut();
        for i in 0..pg_list_len(orig_tlist.cast())? {
            let te = pg_list_nth(orig_tlist.cast(), i)?;
            let expr = pg_fields::target_expr(te as *const _).cast::<c_void>();
            let new_expr = if pg_fields::tag(expr as *const _) == 13 {
                // WindowFunc -> Aggref via op 25
                let wf = ca::Window {
                    arg0: expr.cast(),
                    ..Default::default()
                }
                .run()?;
                let wargs =
                    native_ast::window_args(expr as *const _) as usize as *const sift_abi::PgNode;
                let mut a_args = ptr::null_mut();
                let mut a_types = ptr::null_mut();
                for j in 0..pg_list_len(wargs.cast())? {
                    let arg = pg_list_nth(wargs.cast(), j)?;
                    let mut ta = ca::Entry::default();

                    ta.index1 = (j + 1) as i32;
                    ta.arg2 = arg;
                    ta.flag2 = true;
                    ta.execute()?;
                    a_args = pg_lappend(a_args, ta.arg3)?.cast();
                    a_types =
                        pg_lappend_oid(a_types, native_ast::expr_type(arg as *const _)? as u32)?
                            .cast();
                }
                let mut ag = ca::Aggref::default();
                ag.oid1 = wf.oid1;
                ag.oid2 = wf.oid2;
                ag.oid3 = wf.oid3;
                ag.oid4 = wf.oid4;
                ag.flag0 = wf.flag0;
                ag.arg0 = wf.arg1;
                ag.arg1 = a_args.cast();
                ag.arg2 = a_types.cast();
                ag.index0 = wf.index0;
                ag.execute()?;
                ag.arg4
            } else {
                ptr::null_mut()
            };
            let mut fc = ca::Custom::default();
            fc.flag3 = true;
            fc.state = te;
            fc.rewritten = new_expr;
            fc.execute()?;
            out_tlist = pg_lappend(out_tlist, fc.targets)?.cast();
        }
        let mut set = ca::Custom::default();
        set.flag0 = true;
        set.state = plan;
        set.rewritten = out_tlist.cast();
        set.execute()
    });
}

/* ---- 4. Spec PG ExprState lifecycle (agg/ffi.h) ---- */

pub use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;

pub fn exec_begin_res(
    spec_ptr: *mut CSiftAggSpec,
    ps: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let qa = ca::Quals {
        arg0: spec_ptr.cast(),
        arg1: ps,
        flag0: true,
        ..Default::default()
    }
    .run()?;
    let cx = qa.arg6;
    let x = pg_alloc_cx(
        cx.cast(),
        size_of::<CSiftAggExec>(),
        align_of::<CSiftAggExec>(),
        true,
    )?
    .cast::<CSiftAggExec>();
    // SAFETY: `spec_ptr` and `x` are valid.
    let spec = unsafe { &mut *spec_ptr };
    let nitems = pg_list_len(spec.pgexpr.cast())?;
    let items = pg_alloc_cx(
        cx.cast(),
        nitems.max(1) * size_of::<*mut sift_abi::PgNode>(),
        8,
        true,
    )?
    .cast::<*mut sift_abi::PgNode>();
    unsafe {
        (*x).ps = ps.cast();
        (*x).qual = qa.arg3.cast();
        (*x).qual_uncast = qa.arg4.cast();
        (*x).heap_qual = qa.arg5.cast();
        (*x).item = items.cast();
    }
    for i in 0..nitems {
        let item = pg_list_nth(spec.pgexpr.cast(), i)?;
        let e0 = pg_list_nth(item.cast(), 0)?;
        let ex = ca::TupleStore {
            oid0: 4,
            index0: 1,
            arg0: e0,
            ..Default::default()
        }
        .run()?;
        if ex.flag0 {
            let mut oa = ca::Expression::default();
            oa.arg0 = spec_ptr.cast();
            oa.arg1 = cx;
            oa.arg2 = ps;
            oa.index0 = i as i32;
            oa.execute()?;
            unsafe { *items.add(i) = oa.arg3 };
        }
    }
    if !spec.ext.is_null() {
        let jexpr = unsafe { (*spec.ext).jexpr };
        let nj = pg_list_len(jexpr.cast())?;
        let mut joined: *mut *mut sift_abi::PgNode = ptr::null_mut();
        for i in 0..nj {
            let e = pg_list_nth(jexpr.cast(), i)?;
            let ex = ca::TupleStore {
                oid0: 4,
                index0: 1,
                arg0: e,
                ..Default::default()
            }
            .run()?;
            if ex.flag0 {
                if joined.is_null() {
                    joined =
                        pg_alloc_cx(cx.cast(), nj * size_of::<*mut sift_abi::PgNode>(), 8, true)?
                            .cast::<*mut sift_abi::PgNode>();
                    unsafe { (*x).joined = joined.cast() };
                }
                let mut ka = ca::Eval::default();
                ka.index0 = 0;
                ka.arg0 = cx;
                ka.arg1 = ps;
                ka.arg2 = spec.ext.cast();
                ka.arg3 = e;
                ka.execute()?;
                unsafe { *joined.add(i) = ka.arg4 };
            }
        }
    }
    spec.exec = x.cast();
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
    for i in 0..pg_list_len(list)? {
        snapshot::reset_expr_cache(unsafe { *arr.add(i) })?;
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
            for j in 0..pg_list_len(ext.jexpr.cast())? {
                snapshot::reset_key(unsafe { (*x.joined.add(j)).cast() })?;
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
        let a = ca::Eval {
            arg0: spec.cast_mut().cast(),
            flag0: true,
            ..Default::default()
        }
        .run()?;
        Ok(a.arg4)
    })
    .cast()
}

pub fn exec_rebind_vqual_res(
    spec_ptr: *mut CSiftAggSpec,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: `spec_ptr` is valid.
    let spec = unsafe { &mut *spec_ptr };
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
    let mut qa = ca::Quals::default();
    qa.arg0 = spec_ptr.cast();
    qa.arg1 = old_x.ps.cast();
    qa.arg2 = cx.cast();
    qa.execute()?;
    unsafe {
        *x = old_x;
        (*x).qual = qa.arg3.cast();
        (*x).qual_uncast = qa.arg4.cast();
    }
    spec.exec = x.cast();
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
    let mut pa = ca::Procedure::default();
    pa.oid1 = fid;
    pa.execute()?;
    // SAFETY: `pa.arg0` (proname) and `pa.arg1` (prosrc) are palloc'd C strings.
    let proname = unsafe { CStr::from_ptr(pa.arg0.cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let prosrc = unsafe { CStr::from_ptr(pa.arg1.cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let cls = classify_builtin_pair(proname, prosrc);
    pg_free(pa.arg0);
    pg_free(pa.arg1);
    let entry = BuiltinProcEntry {
        fid,
        epoch,
        prorettype: pa.oid2,
        cls,
        provolatile: pa.index0 as u8,
        proretset: pa.flag0,
        vol_quiet_noargs: pa.flag1,
    };
    builtin_cache_store(slot, entry);
    Ok(entry)
}

pub(crate) struct BuiltinFidRaisesSliceArgs<'a0> {
    pub(crate) fid: u32,
    pub(crate) args: *mut sift_abi::PgNode,
    pub(crate) result: u32,
    pub(crate) inputcollid: u32,
    pub(crate) unfolded: bool,
    pub(crate) in_body: c_int,
    pub(crate) unrun: bool,
    pub(crate) unplanned: bool,
    pub(crate) quals: *mut sift_abi::PgNode,
    pub(crate) rtable: *mut PgList,
    pub(crate) queries_slice: &'a0 [u64],
    pub(crate) ignore_bc_trunc: bool,
}
pub(crate) fn builtin_fid_raises_slice(
    BuiltinFidRaisesSliceArgs {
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
        queries_slice,
        ignore_bc_trunc,
    }: BuiltinFidRaisesSliceArgs<'_>,
) -> Result<bool, SiftError> {
    builtin_fid_raises_core(BuiltinFidRaisesCoreArgs {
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
        queries: ptr::null_mut(),
        queries_slice: Some(queries_slice),
        ignore_bc_trunc,
    })
}

pub(crate) struct BuiltinFidRaisesImplArgs {
    pub(crate) fid: u32,
    pub(crate) args: *mut sift_abi::PgNode,
    pub(crate) result: u32,
    pub(crate) inputcollid: u32,
    pub(crate) unfolded: bool,
    pub(crate) in_body: c_int,
    pub(crate) unrun: bool,
    pub(crate) unplanned: bool,
    pub(crate) quals: *mut sift_abi::PgNode,
    pub(crate) rtable: *mut PgList,
    pub(crate) queries: *mut PgList,
    pub(crate) ignore_bc_trunc: bool,
}
pub(crate) fn builtin_fid_raises_impl(
    BuiltinFidRaisesImplArgs {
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
        ignore_bc_trunc,
    }: BuiltinFidRaisesImplArgs,
) -> Result<bool, SiftError> {
    builtin_fid_raises_core(BuiltinFidRaisesCoreArgs {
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
        queries_slice: None,
        ignore_bc_trunc,
    })
}

struct BuiltinFidRaisesCoreArgs<'a0> {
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
    queries_slice: Option<&'a0 [u64]>,
    ignore_bc_trunc: bool,
}
fn builtin_fid_raises_core(
    BuiltinFidRaisesCoreArgs {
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
        queries_slice,
        ignore_bc_trunc,
    }: BuiltinFidRaisesCoreArgs<'_>,
) -> Result<bool, SiftError> {
    let e = lookup_builtin_proc(fid)?;
    if unrun {
        let vol_bad = (e.provolatile as i32) == PROVOLATILE_VOLATILE
            && !(e.vol_quiet_noargs && args.is_null());
        if vol_bad {
            return Ok(true);
        }
        if unplanned {
            let mut ua = ca::UserFunction::default();
            ua.index0 = 0;
            ua.oid1 = fid;
            ua.arg0 = args;
            ua.execute()?;
            if ua.flag0 {
                return Ok(true);
            }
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
        for i in 0..pg_list_len(args.cast())? {
            if pg_fields::tag((pg_list_nth(args.cast(), i)?) as *const _) != 2 {
                planned_const = false;
                break;
            }
        }
    }
    if planned_const {
        return Ok(false);
    }
    if e.cls == BUILTIN_NEVER_RAISES {
        let mut ra = ca::UserFunction::default();
        ra.index0 = 1;
        ra.oid1 = result;
        ra.execute()?;
        if ra.flag0 {
            return Ok(true);
        }
        for i in 0..pg_list_len(args.cast())? {
            let t = native_ast::expr_type((pg_list_nth(args.cast(), i)?) as *const _)? as u32;
            let mut ca = ca::UserFunction::default();
            ca.index0 = 2;
            ca.oid1 = t;
            ca.execute()?;
            if ca.flag0 {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if e.cls == BUILTIN_ALWAYS_RAISES {
        return Ok(true);
    }
    let queries_ptr = match queries_slice {
        Some(sl) if !sl.is_empty() => {
            crate::hooks::pg_node_list(sl, false)? as usize as *mut sift_abi::PgNode
        }
        Some(_) => ptr::null_mut(),
        None => queries.cast(),
    };
    let mut qa = ca::Procedure::default();
    qa.oid1 = fid;
    qa.oid3 = result;
    qa.oid4 = inputcollid;
    qa.arg0 = args;
    qa.arg1 = quals;
    qa.arg2 = rtable.cast();
    qa.arg3 = queries_ptr;
    qa.flag2 = true;
    qa.flag4 = ignore_bc_trunc;
    qa.execute()?;
    Ok(qa.flag3)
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
        builtin_fid_raises_impl(BuiltinFidRaisesImplArgs {
            fid,
            args: args.cast(),
            result,
            inputcollid,
            unfolded,
            in_body,
            unrun,
            unplanned,
            quals: quals.cast(),
            rtable,
            queries,
            ignore_bc_trunc,
        })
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
    rs_out(|| {
        // SAFETY: caller guarantees `spec_ptr`, `a_ptr`, `lin_ptr` are valid.
        let (spec, a) = unsafe { (&*spec_ptr, &*a_ptr) };
        if a.arg.derive <= 0 || (a.kind != SAGG_SUM && a.kind != SAGG_AVG) {
            return Ok(false);
        }
        let d = &spec.derive[(a.arg.derive - 1) as usize];
        if d.kind != SVD_PG_EXPR {
            return Ok(false);
        }
        let mut it: CSiftAggPgItem = unsafe { mem::zeroed() };
        unsafe {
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
        let args = pg_fields::op_args(e.cast_const()).cast::<c_void>();
        let opfuncid = (pg_fields::operator(e.cast_const()) >> 32) as u32;
        let res_type = native_ast::expr_type(e.cast_const())? as u32;
        if pg_list_len(args.cast())? != 2 || !oid_is_int(res_type) {
            return Ok(false);
        }
        let mut fa = ca::Column::default();
        fa.oid0 = 1;
        fa.oid4 = opfuncid;
        fa.execute()?;
        if fa.arg1.is_null() {
            return Ok(false);
        }
        let fname = unsafe { CStr::from_ptr(fa.arg1.cast::<c_char>()) }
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
        unsafe {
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

pub unsafe extern "C" fn sift_agg_numeric_paths(
    spec_ptr: *const CSiftAggSpec,
) -> *mut sift_abi::PgBitmapset {
    rs_out(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let mut paths = ptr::null_mut();
        for i in 0..pg_list_len(spec.exact_numeric_paths.cast())? {
            let leaf = pg_list_nth_int(spec.exact_numeric_paths.cast(), i)?;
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
