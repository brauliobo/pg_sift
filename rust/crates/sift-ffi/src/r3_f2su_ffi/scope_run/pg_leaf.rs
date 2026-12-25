//! Thin Rust FFI bindings and base helpers over `src/host_pg/f2_agg_pg_scope*.c`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    f2s_pg_btree_op, f2s_pg_css_meta, f2s_pg_datum_op, f2s_pg_derived_init, f2s_pg_entity_op,
    f2s_pg_list_op, f2s_pg_live_key_members, f2s_pg_mcxt_switch, f2s_pg_merge_op,
    f2s_pg_merge_sort_io, f2s_pg_phase_visit, f2s_pg_plan_op, f2s_pg_rel_op, f2s_pg_scope_view,
    f2s_pg_state_op, f2s_pg_state_tail, f2s_pg_two_op, f2s_pg_tz_op,
};
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;

use crate::f2_storage::cube::SiftScopeShapeC;
use crate::r3_f2su_ffi::Datum;

use super::abi::{CScopeStateTail, CSiftScopeDerivedDim, ScopeView};

pub use super::cube_ops::*;
pub use super::pg_ops::*;

pub const PV_MAP_DIM: u32 = 0;
pub const PV_MERGE_SORT: u32 = 1;
pub const PV_TWO_LEVEL: u32 = 2;
pub const PV_TWO_PERIOD: u32 = 3;
pub const PV_TWO_SPAN: u32 = 4;
pub const PV_TWO_DIM: u32 = 5;
pub const PV_TWO_FLAT: u32 = 6;
pub const PV_TWO_STAGE: u32 = 7;
pub const PV_TWO_EMIT: u32 = 8;
pub const PV_TWO_TARGET: u32 = 9;

unsafe extern "C" {
    pub fn sift_f2agg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        err: *mut SiftErrBuf,
    ) -> *mut HostMemCtx;
    pub fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2e_pg_varlena_bytes(p: *const c_char, len_out: *mut u32) -> *const c_char;
    pub fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool;
}

#[inline]
pub unsafe fn state_tail<'a>(st: *mut c_void) -> &'a mut CScopeStateTail {
    unsafe { &mut *f2s_pg_state_tail(st) }
}

pub unsafe fn scope_view(sc: *const c_void) -> ScopeView {
    let mut ptrs = [ptr::null::<c_void>(); 15];
    let mut shape = SiftScopeShapeC::default();
    let mut ints = [0i32; 4];
    unsafe { f2s_pg_scope_view(sc, ptrs.as_mut_ptr(), &mut shape, ints.as_mut_ptr()) };
    ScopeView {
        meta: ptrs[0].cast(),
        entity: ptrs[1],
        parts: ptrs[2].cast_mut(),
        rel: ptrs[3].cast_mut(),
        summary: ptrs[4].cast_mut(),
        heap: ptrs[5].cast_mut(),
        snap: ptrs[6].cast_mut(),
        changed: ptrs[7].cast(),
        patched_leaves: ptrs[8].cast(),
        added: ptrs[9],
        gone: ptrs[10],
        bin_cut: ptrs[11].cast(),
        added_rows: ptrs[12],
        added_member: ptrs[13].cast(),
        added_run_first: ptrs[14].cast(),
        parts_shape: shape,
        nchanged: ints[0] as u32,
        dset_filter_meas: ints[1],
        member_leaf: ints[2],
        flags: ints[3] as u32,
    }
}

#[inline]
pub unsafe fn pg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let cx = unsafe { sift_f2agg_mcxt_create(parent.cast(), name, err) };
    if cx.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(cx.cast())
    }
}

#[inline]
pub unsafe fn pg_mcxt_reset(cx: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe { sift_host_pg_mcxt_reset(cx.cast(), eb.as_mut_ptr()) };
}

#[inline]
pub unsafe fn pg_mcxt_delete(cx: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), eb.as_mut_ptr()) };
}

#[inline]
pub unsafe fn pg_pfree(p: *mut c_void) {
    if !p.is_null() {
        unsafe { crate::c_host::sift_host_free(p) };
    }
}

#[inline]
pub unsafe fn pg_alloc_aligned(
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    let p = unsafe {
        crate::c_host::sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            bytes.max(1),
            align,
            zero,
            err,
        )
    };
    if p.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(p.cast())
    }
}

#[inline]
pub unsafe fn pg_alloc(
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe { pg_alloc_aligned(bytes, 8, zero, err) }
}

#[inline]
pub unsafe fn pg_realloc(
    old: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    if old.is_null() {
        return unsafe { pg_alloc(bytes, false, err) };
    }
    let p = unsafe { crate::c_host::sift_host_realloc(old, ptr::null_mut(), bytes.max(1), err) };
    if p.is_null() {
        Err(SiftStatus::ErrHostPropagate)
    } else {
        Ok(p.cast())
    }
}

// ---- List & CSS helpers ----

#[inline]
unsafe fn list_op_raw(
    op: i32,
    l: *const c_void,
    idx: i32,
    j: i32,
) -> (i32, *mut c_void, Datum, bool, i32, i32) {
    let (mut p, mut d, mut b, mut a, mut bi) = (ptr::null_mut(), 0usize, false, 0i32, 0i32);
    let r = unsafe { f2s_pg_list_op(op, l, idx, j, &mut p, &mut d, &mut b, &mut a, &mut bi) };
    (r, p, d, b, a, bi)
}

#[inline]
pub unsafe fn list_len(l: *const c_void) -> i32 {
    unsafe { list_op_raw(0, l, 0, 0).0 }
}
#[inline]
pub unsafe fn list_nth(l: *const c_void, idx: i32) -> *mut c_void {
    unsafe { list_op_raw(1, l, idx, 0).1 }
}
#[inline]
pub unsafe fn list_const(l: *const c_void, idx: i32) -> (Datum, bool) {
    let (_, _, d, b, _, _) = unsafe { list_op_raw(2, l, idx, 0) };
    (d, b)
}
#[inline]
pub unsafe fn list_str(l: *const c_void, idx: i32) -> (*const c_char, u32) {
    let (len, p, _, _, _, _) = unsafe { list_op_raw(3, l, idx, 0) };
    (p.cast(), len.max(0) as u32)
}
#[inline]
pub unsafe fn list_int_pair(l: *const c_void, idx: i32) -> (i32, i32) {
    let (_, _, _, _, a, b) = unsafe { list_op_raw(4, l, idx, 0) };
    (a, b)
}
#[inline]
pub unsafe fn const_lists_equal(l: *const c_void, i: i32, j: i32) -> bool {
    unsafe { list_op_raw(5, l, i, j).3 }
}
#[inline]
pub unsafe fn tlist_varattno(tlist: *const c_void, idx: i32) -> i32 {
    unsafe { list_op_raw(6, tlist, idx, 0).0 }
}

#[derive(Debug)]
pub struct CssMeta {
    pub nps: i32,
    pub nexprs: i32,
    pub ps_list: *const c_void,
    pub expr_list: *const c_void,
    pub tlist: *const c_void,
    pub ec: *mut c_void,
    pub snap: *mut c_void,
    pub ps: *mut c_void,
}

#[inline]
pub unsafe fn css_meta(css: *mut c_void) -> CssMeta {
    let (mut nps, mut nexprs) = (0, 0);
    let mut ptrs = [ptr::null::<c_void>(); 6];
    unsafe { f2s_pg_css_meta(css, &mut nps, &mut nexprs, ptrs.as_mut_ptr()) };
    CssMeta {
        nps,
        nexprs,
        ps_list: ptrs[0],
        expr_list: ptrs[1],
        tlist: ptrs[2],
        ec: ptrs[3].cast_mut(),
        snap: ptrs[4].cast_mut(),
        ps: ptrs[5].cast_mut(),
    }
}

// ---- Plan / Expr / Slot / TypeCache helpers (single dispatcher!) ----

struct PlanOpOut {
    p: *mut c_void,
    d: Datum,
    b: bool,
    oid: u32,
    len: i16,
    byval: bool,
}

#[inline]
unsafe fn plan_op_call(
    op: i32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    i0: i32,
    i1: i32,
    err: *mut SiftErrBuf,
) -> Result<PlanOpOut, SiftStatus> {
    let mut o = PlanOpOut {
        p: ptr::null_mut(),
        d: 0,
        b: false,
        oid: 0,
        len: 0,
        byval: false,
    };
    let st = unsafe {
        f2s_pg_plan_op(
            op,
            a,
            b,
            c,
            i0,
            i1,
            &mut o.p,
            &mut o.d,
            &mut o.b,
            &mut o.oid,
            &mut o.len,
            &mut o.byval,
            err,
        )
    };
    if st != SiftStatus::Ok { Err(st) } else { Ok(o) }
}

#[inline]
pub unsafe fn child_next(
    child: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    Ok(unsafe { plan_op_call(0, child, ptr::null_mut(), ptr::null_mut(), 0, 0, err)? }.p)
}
#[inline]
pub unsafe fn child_rescan(child: *mut c_void, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe { plan_op_call(1, child, ptr::null_mut(), ptr::null_mut(), 0, 0, err)? };
    Ok(())
}
#[inline]
pub unsafe fn slot_col(
    slot: *mut c_void,
    attno: i32,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool, u32, i16, bool), SiftStatus> {
    let o = unsafe { plan_op_call(3, slot, ptr::null_mut(), ptr::null_mut(), attno, 0, err)? };
    Ok((o.d, o.b, o.oid, o.len, o.byval))
}
#[inline]
pub unsafe fn eval_expr(
    es: *mut c_void,
    ec: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let o = unsafe { plan_op_call(4, es, ec, ptr::null_mut(), 0, 0, err)? };
    Ok((o.d, o.b))
}
#[inline]
pub unsafe fn init_expr(
    ps: *mut c_void,
    expr: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, u32), SiftStatus> {
    let o = unsafe { plan_op_call(5, ps, expr, ptr::null_mut(), 0, 0, err)? };
    Ok((o.p, o.oid))
}
#[inline]
pub unsafe fn init_and_eval_expr(
    ps: *mut c_void,
    expr: *mut c_void,
    ec: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool, u32), SiftStatus> {
    let (es, oid) = unsafe { init_expr(ps, expr, err)? };
    let o = unsafe { plan_op_call(4, es, ec, ps, 0, 0, err)? };
    Ok((o.d, o.b, oid))
}
#[inline]
pub unsafe fn type_ops(
    typid: u32,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void, i16, bool, bool), SiftStatus> {
    let (mut eq, mut hash) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
    let o = unsafe {
        plan_op_call(
            7,
            (&raw mut eq).cast(),
            (&raw mut hash).cast(),
            ptr::null_mut(),
            typid as i32,
            0,
            err,
        )?
    };
    Ok((eq, hash, o.len, o.byval, o.b))
}
#[inline]
pub unsafe fn hash1_coll(
    fmgr: *mut c_void,
    coll: u32,
    val: Datum,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    Ok(unsafe {
        plan_op_call(
            8,
            fmgr,
            val as *mut c_void,
            ptr::null_mut(),
            coll as i32,
            0,
            err,
        )?
    }
    .oid)
}
#[inline]
pub unsafe fn eq2_coll(
    fmgr: *mut c_void,
    coll: u32,
    a: Datum,
    b: Datum,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    Ok(unsafe {
        plan_op_call(
            9,
            fmgr,
            a as *mut c_void,
            b as *mut c_void,
            coll as i32,
            0,
            err,
        )?
    }
    .b)
}
#[inline]
pub unsafe fn cmp2_c_coll(
    fmgr: *mut c_void,
    a: Datum,
    b: Datum,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    Ok(
        unsafe { plan_op_call(13, fmgr, a as *mut c_void, b as *mut c_void, 0, 0, err)? }.oid
            as i32,
    )
}
#[inline]
pub unsafe fn datum_copy(
    d: Datum,
    byval: bool,
    len: i16,
    err: *mut SiftErrBuf,
) -> Result<(Datum, usize), SiftStatus> {
    let mut sz = 0usize;
    let o = unsafe {
        plan_op_call(
            10,
            d as *mut c_void,
            (&raw mut sz).cast(),
            ptr::null_mut(),
            i32::from(len),
            i32::from(byval),
            err,
        )?
    };
    Ok((o.d, sz))
}
#[inline]
pub unsafe fn cstring_to_text(
    s: *const c_char,
    len: i32,
    err: *mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    let mut out = 0usize;
    let st = unsafe { f2s_pg_datum_op(7, 0.0, 0, 0, len, 0, 0, s, &mut out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}
#[inline]
pub unsafe fn tz_is_utc() -> bool {
    let mut oi = 0i32;
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        let _ = f2s_pg_tz_op(
            -1,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut oi,
            eb.as_mut_ptr(),
        );
    }
    oi != 0
}
