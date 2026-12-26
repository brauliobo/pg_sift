//! Live C-ABI cutover for FIFO, lateral registration, window tlist rewrite,
//! pg_exec lifecycle, builtin proc syscache, cube/linear/numeric-paths, and
//! OSA mode/ship (replaces `src/host_pg/agg_exec_misc.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::agg_root::{BuiltinProcEntry, classify_builtin_pair, parse_pg_int_op};
use sift_host::SiftError;

use super::{
    CoreAArgs, INT2OID, INT4OID, INT8OID, NUMERICOID, RECORDOID, SAGG_AVG, SAGG_SRC_ATTR, SAGG_SUM,
    SVD_PG_EXPR, ca_op, pg_alloc_cx, pg_bms_add, pg_free, pg_lappend, pg_lappend_oid, pg_list_len,
    pg_list_nth, pg_list_nth_int, rs_out, rs_void,
};
use crate::f2e_f2agg_ffi::map_kmap_ffi::{CSiftAggPgItem, sift_agg_pgexpr_item};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec};
use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch};
use crate::r3_agv_ffi::cube_approx::{
    CSiftAggLinear, agg_preagg_star_ok_inner, agg_spec_cubeable_inner,
};
use crate::r3_apv_ffi::agg_root_ffi::{builtin_cache_lookup, builtin_cache_store};
use crate::r3_core_ffi::host_cb::pg_op;

const PROVOLATILE_IMMUTABLE: i8 = b'i' as i8;
const PROVOLATILE_VOLATILE: i8 = b'v' as i8;
const BUILTIN_NEVER_RAISES: u8 = 1;
const BUILTIN_ALWAYS_RAISES: u8 = 2;

/* ---- 1. Tuplestore FIFO (agg/fifo.h) ---- */

/// C-ABI mirror of `SiftAggFifo` (`src/agg/fifo.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFifo {
    pub row_cx: *mut c_void,
    pub store: *mut c_void,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fifo_open(f: *mut CSiftAggFifo, query_cx: *mut c_void) {
    rs_void(|| {
        let mut a = CoreAArgs::default();
        a.w[0] = 0;
        a.p[0] = f.cast();
        a.p[1] = query_cx;
        ca_op(31, &mut a)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fifo_put(
    f: *mut CSiftAggFifo,
    desc: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    rs_void(|| {
        // SAFETY: caller guarantees `f` is valid.
        let (store, row_cx) = unsafe { ((*f).store, (*f).row_cx) };
        let mut a = CoreAArgs::default();
        a.w[0] = 1;
        a.s[0] = 0;
        a.p[0] = store;
        a.p[1] = desc;
        a.p[2] = values.cast_mut().cast();
        a.p[3] = isnull.cast_mut().cast();
        ca_op(31, &mut a)?;
        unsafe { sift_r3_mcxt_reset(row_cx.cast::<HostMemCtx>()) };
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fifo_get(f: *mut CSiftAggFifo, slot: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let store = unsafe { (*f).store };
        let mc = super::ca_call(31, 1, 4, store, ptr::null_mut())?;
        let old = unsafe { sift_r3_mcxt_switch(mc.p[1].cast::<HostMemCtx>()) };
        let mut a = CoreAArgs::default();
        a.w[0] = 1;
        a.s[0] = 1;
        a.p[0] = store;
        a.p[1] = slot;
        let res = ca_op(31, &mut a);
        unsafe { sift_r3_mcxt_switch(old) };
        res?;
        if a.b[0] {
            return Ok(slot);
        }
        let _ = super::ca_call(31, 1, 2, store, ptr::null_mut())?;
        Ok(ptr::null_mut())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fifo_clear(f: *mut CSiftAggFifo) {
    rs_void(|| {
        let mut a = CoreAArgs::default();
        a.w[0] = 1;
        a.s[0] = 2;
        a.p[0] = unsafe { (*f).store };
        ca_op(31, &mut a)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fifo_close(f: *mut CSiftAggFifo) {
    rs_void(|| {
        // SAFETY: caller guarantees `f` is valid.
        let (store, row_cx) = unsafe { ((*f).store, (*f).row_cx) };
        if !store.is_null() {
            let _ = super::ca_call(31, 1, 3, store, ptr::null_mut())?;
        }
        if !row_cx.is_null() {
            unsafe { sift_r3_mcxt_delete(row_cx.cast::<HostMemCtx>()) };
        }
        unsafe {
            (*f).row_cx = ptr::null_mut();
            (*f).store = ptr::null_mut();
        }
        Ok(())
    });
}

/* ---- 2. Lateral RTE registration (agg/lateral_plan.h) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lateral_register(
    root: *mut c_void,
    dim: *mut c_void,
    plan: *mut c_void,
) {
    rs_void(|| {
        let mut a = CoreAArgs::default();
        a.w[0] = 0;
        a.p[0] = root;
        a.p[1] = dim;
        a.p[2] = plan;
        ca_op(25, &mut a)
    });
}

/* ---- 3. Window EXPLAIN tlist rewrite (agg/win/window.h) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_finish_tlist(plan: *mut c_void) {
    rs_void(|| {
        let chk = super::ca_call_b(25, 4, 0, plan, ptr::null_mut(), false, true)?;
        if !chk.b[2] {
            return Ok(());
        }
        let p1 = super::ca_call(24, 1, 0, plan, ptr::null_mut())?;
        let orig_tlist = p1.p[4];
        let mut out_tlist = ptr::null_mut();
        for i in 0..pg_list_len(orig_tlist)? {
            let te = pg_list_nth(orig_tlist, i)?;
            let expr = pg_op(18, te as usize as u64, 0, 0)? as usize as *mut c_void;
            let new_expr = if pg_op(9, expr as usize as u64, 0, 0)? == 13 {
                // WindowFunc -> Aggref via op 25
                let wf = super::ca_call_b(25, 7, 0, expr, ptr::null_mut(), false, true)?;
                let wargs = pg_op(24, expr as usize as u64, 0, 7)? as usize as *const c_void;
                let mut a_args = ptr::null_mut();
                let mut a_types = ptr::null_mut();
                for j in 0..pg_list_len(wargs)? {
                    let arg = pg_list_nth(wargs, j)?;
                    let mut ta = CoreAArgs::default();
                    ta.w[0] = 4;
                    ta.s[0] = 2;
                    ta.s[1] = (j + 1) as i32;
                    ta.p[2] = arg;
                    ta.b[2] = true;
                    ca_op(33, &mut ta)?;
                    a_args = pg_lappend(a_args, ta.p[3])?;
                    a_types = pg_lappend_oid(a_types, pg_op(6, arg as usize as u64, 0, 0)? as u32)?;
                }
                let mut ag = CoreAArgs::default();
                ag.w[0] = 1;
                ag.w[1] = wf.w[1];
                ag.w[2] = wf.w[2];
                ag.w[3] = wf.w[3];
                ag.w[4] = wf.w[4];
                ag.b[0] = wf.b[0];
                ag.p[0] = wf.p[1];
                ag.p[1] = a_args;
                ag.p[2] = a_types;
                ag.s[0] = wf.s[0];
                ca_op(25, &mut ag)?;
                ag.p[4]
            } else {
                ptr::null_mut()
            };
            let mut fc = CoreAArgs::default();
            fc.w[0] = 4;
            fc.b[3] = true;
            fc.p[0] = te;
            fc.p[1] = new_expr;
            ca_op(25, &mut fc)?;
            out_tlist = pg_lappend(out_tlist, fc.p[2])?;
        }
        let mut set = CoreAArgs::default();
        set.w[0] = 4;
        set.b[0] = true;
        set.p[0] = plan;
        set.p[1] = out_tlist;
        ca_op(25, &mut set)
    });
}

/* ---- 4. Spec PG ExprState lifecycle (agg/pg_exec.h) ---- */

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftAggExec {
    pub(crate) ps: *mut c_void,
    pub(crate) qual: *mut c_void,
    pub(crate) qual_uncast: *mut c_void,
    pub(crate) item: *mut *mut c_void,
    pub(crate) heap_qual: *mut c_void,
    pub(crate) joined: *mut *mut c_void,
    pub(crate) map_joined: *mut *mut c_void,
    pub(crate) map_resid: *mut *mut c_void,
}

pub(crate) fn exec_begin_res(
    spec_ptr: *mut CSiftAggSpec,
    ps: *mut c_void,
) -> Result<(), SiftError> {
    let qa = super::ca_call_b(31, 2, 0, spec_ptr.cast(), ps, true, false)?;
    let cx = qa.p[6];
    let x = pg_alloc_cx(
        cx,
        size_of::<CSiftAggExec>(),
        align_of::<CSiftAggExec>(),
        true,
    )?
    .cast::<CSiftAggExec>();
    // SAFETY: `spec_ptr` and `x` are valid.
    let spec = unsafe { &mut *spec_ptr };
    let nitems = pg_list_len(spec.pgexpr)?;
    let items =
        pg_alloc_cx(cx, nitems.max(1) * size_of::<*mut c_void>(), 8, true)?.cast::<*mut c_void>();
    unsafe {
        (*x).ps = ps;
        (*x).qual = qa.p[3];
        (*x).qual_uncast = qa.p[4];
        (*x).heap_qual = qa.p[5];
        (*x).item = items;
    }
    for i in 0..nitems {
        let item = pg_list_nth(spec.pgexpr, i)?;
        let e0 = pg_list_nth(item, 0)?;
        let ex = super::ca_call(31, 4, 1, e0, ptr::null_mut())?;
        if ex.b[0] {
            let mut oa = CoreAArgs::default();
            oa.w[0] = 3;
            oa.p[0] = spec_ptr.cast();
            oa.p[1] = cx;
            oa.p[2] = ps;
            oa.s[0] = i as i32;
            ca_op(31, &mut oa)?;
            unsafe { *items.add(i) = oa.p[3] };
        }
    }
    if !spec.ext.is_null() {
        let jexpr = unsafe { (*spec.ext).jexpr };
        let nj = pg_list_len(jexpr)?;
        let mut joined: *mut *mut c_void = ptr::null_mut();
        for i in 0..nj {
            let e = pg_list_nth(jexpr, i)?;
            let ex = super::ca_call(31, 4, 1, e, ptr::null_mut())?;
            if ex.b[0] {
                if joined.is_null() {
                    joined = pg_alloc_cx(cx, nj * size_of::<*mut c_void>(), 8, true)?
                        .cast::<*mut c_void>();
                    unsafe { (*x).joined = joined };
                }
                let mut ka = CoreAArgs::default();
                ka.w[0] = 4;
                ka.s[0] = 0;
                ka.p[0] = cx;
                ka.p[1] = ps;
                ka.p[2] = spec.ext.cast();
                ka.p[3] = e;
                ca_op(31, &mut ka)?;
                unsafe { *joined.add(i) = ka.p[4] };
            }
        }
    }
    spec.exec = x.cast();
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_begin(spec: *mut CSiftAggSpec, ps: *mut c_void) {
    rs_void(|| exec_begin_res(spec, ps));
}

fn reset_pgexpr_arr(arr: *mut *mut c_void, list: *const c_void) -> Result<(), SiftError> {
    if arr.is_null() {
        return Ok(());
    }
    for i in 0..pg_list_len(list)? {
        let _ = super::ca_call(31, 4, 2, unsafe { *arr.add(i) }, ptr::null_mut())?;
    }
    Ok(())
}

pub(crate) fn exec_reset_res(spec_ptr: *const CSiftAggSpec) -> Result<(), SiftError> {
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
        let _ = super::ca_call(31, 4, 2, p, ptr::null_mut())?;
    }
    reset_pgexpr_arr(x.item, spec.pgexpr)?;
    if !spec.ext.is_null() {
        let ext = unsafe { &*spec.ext };
        if !x.joined.is_null() {
            for j in 0..pg_list_len(ext.jexpr)? {
                let _ = super::ca_call(31, 4, 3, unsafe { *x.joined.add(j) }, ptr::null_mut())?;
            }
        }
        reset_pgexpr_arr(x.map_joined, ext.jexpr)?;
        reset_pgexpr_arr(x.map_resid, ext.resid)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_reset(spec: *const CSiftAggSpec) {
    rs_void(|| exec_reset_res(spec));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_context(spec: *const CSiftAggSpec) -> *mut c_void {
    rs_out(|| {
        let a = super::ca_call_b(
            31,
            4,
            0,
            spec.cast_mut().cast(),
            ptr::null_mut(),
            true,
            false,
        )?;
        Ok(a.p[4])
    })
}

pub(crate) fn exec_rebind_vqual_res(
    spec_ptr: *mut CSiftAggSpec,
    cx: *mut c_void,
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
    let mut qa = CoreAArgs::default();
    qa.w[0] = 2;
    qa.p[0] = spec_ptr.cast();
    qa.p[1] = old_x.ps;
    qa.p[2] = cx;
    ca_op(31, &mut qa)?;
    unsafe {
        *x = old_x;
        (*x).qual = qa.p[3];
        (*x).qual_uncast = qa.p[4];
    }
    spec.exec = x.cast();
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_exec_rebind_vqual(spec: *mut CSiftAggSpec, cx: *mut c_void) {
    rs_void(|| exec_rebind_vqual_res(spec, cx));
}

/* ---- 5. Builtin proc syscache leaf (agg/call_raises.h) ---- */

fn lookup_builtin_proc(fid: u32) -> Result<BuiltinProcEntry, SiftError> {
    let ga = super::ca_call(11, 7, 0, ptr::null_mut(), ptr::null_mut())?;
    let epoch = ga.u[0];
    let slot = match builtin_cache_lookup(fid, epoch) {
        Ok(hit) => return Ok(hit),
        Err(s) => s,
    };
    let mut pa = CoreAArgs::default();
    pa.w[1] = fid;
    ca_op(13, &mut pa)?;
    // SAFETY: `pa.p[0]` (proname) and `pa.p[1]` (prosrc) are palloc'd C strings.
    let proname = unsafe { CStr::from_ptr(pa.p[0].cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let prosrc = unsafe { CStr::from_ptr(pa.p[1].cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let cls = classify_builtin_pair(proname, prosrc);
    pg_free(pa.p[0]);
    pg_free(pa.p[1]);
    let entry = BuiltinProcEntry {
        fid,
        epoch,
        prorettype: pa.w[2],
        cls,
        provolatile: pa.s[0] as u8,
        proretset: pa.b[0],
        vol_quiet_noargs: pa.b[1],
    };
    builtin_cache_store(slot, entry);
    Ok(entry)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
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
    rtable: *mut c_void,
    queries: *mut c_void,
    ignore_bc_trunc: bool,
) -> bool {
    rs_out(|| {
        let e = lookup_builtin_proc(fid)?;
        if unrun {
            let vol_bad = (e.provolatile as i8) == PROVOLATILE_VOLATILE
                && !(e.vol_quiet_noargs && args.is_null());
            if vol_bad {
                return Ok(true);
            }
            if unplanned {
                let mut ua = CoreAArgs::default();
                ua.s[0] = 0;
                ua.w[1] = fid;
                ua.p[0] = args;
                ca_op(14, &mut ua)?;
                if ua.b[0] {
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
            for i in 0..pg_list_len(args)? {
                if pg_op(9, pg_list_nth(args, i)? as usize as u64, 0, 0)? != 2 {
                    planned_const = false;
                    break;
                }
            }
        }
        if planned_const {
            return Ok(false);
        }
        if e.cls == BUILTIN_NEVER_RAISES {
            let mut ra = CoreAArgs::default();
            ra.s[0] = 1;
            ra.w[1] = result;
            ca_op(14, &mut ra)?;
            if ra.b[0] {
                return Ok(true);
            }
            for i in 0..pg_list_len(args)? {
                let t = pg_op(6, pg_list_nth(args, i)? as usize as u64, 0, 0)? as u32;
                let mut ca = CoreAArgs::default();
                ca.s[0] = 2;
                ca.w[1] = t;
                ca_op(14, &mut ca)?;
                if ca.b[0] {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if e.cls == BUILTIN_ALWAYS_RAISES {
            return Ok(true);
        }
        let mut qa = CoreAArgs::default();
        qa.w[1] = fid;
        qa.w[3] = result;
        qa.w[4] = inputcollid;
        qa.p[0] = args;
        qa.p[1] = quals;
        qa.p[2] = rtable;
        qa.p[3] = queries;
        qa.b[2] = true;
        qa.b[4] = ignore_bc_trunc;
        ca_op(13, &mut qa)?;
        Ok(qa.b[3])
    })
}

/* ---- 6. Cube / Linear / Numeric Paths (agg/cube.h) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_star_ok(spec: *const CSiftAggSpec) -> bool {
    unsafe { agg_preagg_star_ok_inner(spec) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_cubeable(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_agg_linear(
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
        let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
        unsafe {
            sift_agg_pgexpr_item(
                spec_ptr.cast(),
                (d as *const crate::agg_exec_f2_ffi::expr_str::CSiftAggDerive).cast(),
                &mut it,
            );
        }
        if it.nin != 1
            || it.col[0].src != SAGG_SRC_ATTR
            || it.col[0].jleaf != 0
            || !oid_is_int(it.col[0].typid)
        {
            return Ok(false);
        }
        let e = it.expr as usize as u64;
        if pg_op(9, e, 0, 0)? != 4 {
            return Ok(false);
        }
        let args = pg_op(12, e, 0, 1)? as usize as *const c_void;
        let opfuncid = (pg_op(12, e, 0, 0)? >> 32) as u32;
        let res_type = pg_op(6, e, 0, 0)? as u32;
        if pg_list_len(args)? != 2 || !oid_is_int(res_type) {
            return Ok(false);
        }
        let mut fa = CoreAArgs::default();
        fa.w[0] = 1;
        fa.w[4] = opfuncid;
        ca_op(17, &mut fa)?;
        if fa.p[1].is_null() {
            return Ok(false);
        }
        let fname = unsafe { CStr::from_ptr(fa.p[1].cast::<c_char>()) }
            .to_str()
            .unwrap_or("");
        let o = parse_pg_int_op(fname);
        if o == 0 {
            return Ok(false);
        }
        let l = pg_list_nth(args, 0)?;
        let r = pg_list_nth(args, 1)?;
        let lt = pg_op(9, l as usize as u64, 0, 0)?;
        let rt = pg_op(9, r as usize as u64, 0, 0)?;
        let var_left = lt == 1 && rt == 2;
        if !var_left && !(lt == 2 && rt == 1) {
            return Ok(false);
        }
        let (var, k_node) = if var_left { (l, r) } else { (r, l) };
        let kpk = pg_op(11, k_node as usize as u64, 0, 0)?;
        let ktype = (kpk & 0xffff_ffff) as u32;
        let knull = (kpk >> 32) != 0;
        let vtype = pg_op(6, var as usize as u64, 0, 0)? as u32;
        if knull || !oid_is_int(ktype) || !oid_is_int(vtype) {
            return Ok(false);
        }
        let cv = super::ca_call(22, 5, 0, k_node, ptr::null_mut())?;
        let kv = match ktype {
            INT2OID => i64::from(cv.u[0] as i16),
            INT4OID => i64::from(cv.u[0] as i32),
            _ => cv.u[0] as i64,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_numeric_paths(spec_ptr: *const CSiftAggSpec) -> *mut c_void {
    rs_out(|| {
        // SAFETY: caller guarantees `spec_ptr` is valid.
        let spec = unsafe { &*spec_ptr };
        let mut paths = ptr::null_mut();
        for i in 0..pg_list_len(spec.exact_numeric_paths)? {
            let leaf = pg_list_nth_int(spec.exact_numeric_paths, i)?;
            paths = pg_bms_add(paths, leaf)?;
        }
        for j in 0..(spec.naggs.max(0) as usize) {
            let a = unsafe { &*spec.agg.add(j) };
            if a.arg.typid == NUMERICOID && a.arg.jleaf > 0 {
                paths = pg_bms_add(paths, i32::from(a.arg.jleaf - 1))?;
            }
        }
        Ok(paths)
    })
}
