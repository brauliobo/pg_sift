//! Pure-Rust overlay, DV-delta, gone-rowset, map-dispatch, and granule-cell
//! helpers (replaces 100% of `src/host_pg/f2_scope_pg_query.c`).

pub(crate) use super::pg_host::{
    sift_pg_granule_decode_col, sift_pg_granule_open_cols, sift_pg_leaf_store_kind,
    sift_pg_over_cx_ensure, sift_pg_over_decode_rows, sift_pg_over_dv_delta_sink,
    sift_pg_over_dv_meta_excludes, sift_pg_over_gcx_reset, sift_pg_over_granule_gone,
    sift_pg_over_key_runs, sift_pg_over_owns_any_fkeys, sift_pg_over_pairs_array,
    sift_pg_over_prime_slots, sift_pg_over_read_mask, sift_pg_over_rowset_append_rows,
    sift_pg_over_rowset_finish, sift_pg_over_rowset_new_room, sift_pg_over_slot_dv,
    sift_pg_over_slot_excl, sift_pg_over_slot_gdir, sift_pg_over_slot_of, sift_pg_part_dict_code,
    sift_pg_part_swap_read_page, sift_pg_pdel_may_hit_granule, sift_pg_preagg_gran_step,
    sift_pg_preagg_ngranules, sift_pg_xs_add_gone,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_hash_bytes};
use crate::f2a_cube_ffi::abi::{
    SiftScopeCubeAccC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopeQueryNeedsC,
    SiftScopeReadMaskC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::f2a_cube_ffi::cube::{
    sift_rs_f2a_scube_add_row, sift_rs_f2a_scube_init, sift_rs_f2a_scube_merge,
    sift_scube_dset_append, sift_scube_free,
};
use crate::f2a_cube_ffi::dayblock::sift_scube_flatten_leaves;
use crate::f2a_cube_ffi::delta::sift_rs_f2a_scope_cube_take_out;
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};

use super::INVALID_BLOCK_NUMBER;
use super::delta_rt::{
    sift_host_pg_mcxt_reset, sift_pg_call_added_cube, sift_pg_mcxt_of, sift_pg_over_pairs_get,
    sift_pg_over_slot_part,
};
use super::delta_serve::CSiftScopeQueryNeeds;
use super::map_cells::{
    CMapDispatch, CSiftScopeMapMeasure, CSiftStrCell, sift_rs_f2b_granule_cells,
};
use super::over_core::{
    CSiftF2ScopeCell, CSiftF2sSink, CSiftPendDelIndex, CSiftScopeNewest, CSiftScopeOwners,
    CSiftScopeShape,
};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_pg_invariant_fail, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::scope_caches::{CSiftScopeSpan, sift_rs_f2b_tid_granules};
use super::scope_structs::{CScopeDv, CScopeHandle, CScopeParts, CScopeRowSet, CScopeSlot};

pub(crate) const SIFT_PART_READ_PAGE_SIZE: usize = 8208;
pub(crate) const SIFT_SCOPE_DIMS_CAP: usize = 8;
pub(crate) const SIFT_SCOPE_MEAS_CAP: usize = 128;

/// Prefix of `SiftScopeMapMeasures` (`uint16 n; uint16 built_n; SiftScopeMapMeasure entry[...]`).
#[repr(C)]
struct MapMeasuresPrefix {
    n: u16,
    _built_n: u16,
    _pad: u32,
    first_entry: CSiftScopeMapMeasure,
}

/// Exact C ABI mirror of `SiftZone` (24 bytes; `nnull` at offset 16).
#[repr(C)]
pub(crate) struct ZoneNnullPrefix {
    _min: i64,
    _max: i64,
    pub(crate) nnull: u32,
    _flags: u32,
}

#[inline]
pub(crate) unsafe fn sift_pg_vis_snap_xmin(snap: *const c_void) -> u64 {
    unsafe { crate::f2d_storage_ffi::part_vis_ffi::sift_vis_snap_xmin(snap) }
}

#[inline]
pub(crate) unsafe fn sift_pg_vis_part_inserts_settled(d: *const c_void, xmin: u64) -> bool {
    unsafe { crate::f2d_storage_ffi::part_vis_ffi::sift_vis_part_inserts_settled(d.cast(), xmin) }
}

#[inline]
pub(crate) unsafe fn sift_pg_over_snap_cacheable(p: *const c_void) -> bool {
    unsafe { super::over_delta_rt::sift_f2s_snap_cacheable(p.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_over_overlay_cap(p: *mut c_void) -> u64 {
    unsafe { super::over_rt::sift_f2s_overlay_cap(p.cast()) }
}

#[inline]
pub(crate) fn rmask_want(m: &SiftScopeReadMaskC, g: u32) -> bool {
    if m.want.is_null() {
        return true;
    }
    if g >= m.n {
        return false;
    }
    // SAFETY: `g < m.n` bounds word index.
    (unsafe { *m.want.add((g >> 6) as usize) } & (1u64 << (g & 63))) != 0
}

#[inline]
pub(crate) fn rmask_want_span(m: &SiftScopeReadMaskC, first: u32, ng: u32) -> bool {
    if m.want.is_null() {
        return true;
    }
    let end = (first + ng).min(m.n);
    for g in first..end {
        if rmask_want(m, g) {
            return true;
        }
    }
    false
}

/* ---- Direct f2a_cube_ffi & pure-Rust struct accessors ---- */

pub(crate) unsafe fn sift_f2b_hook_scube_init(
    out: *mut c_void,
    shape: *const CSiftScopeShape,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = unsafe { *shape.cast::<SiftScopeShapeC>() };
    unsafe { sift_rs_f2a_scube_init(out.cast(), sh, err) }
}

pub(crate) unsafe fn sift_f2b_hook_scube_free(cube: *mut c_void) {
    unsafe { sift_scube_free(cube.cast()) };
}

pub(crate) unsafe fn sift_f2b_hook_scube_add_row(
    c: *mut c_void,
    r: *const c_void,
    i: u32,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2a_scube_add_row(c.cast(), r.cast(), i, ptr::null(), bin_cut.cast(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_sink_day_invariant(
    at: i64,
    nd: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let msg = format!("scope overlay: a row of day {at} of {nd}");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_mcxt_alloc_of(
    owner: *const c_void,
    bytes: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = unsafe { sift_pg_mcxt_of(owner) };
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes.max(1), 0, zero, err) };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { *out = p };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_allocset_create(
    name: *const i8,
    cx: *mut *mut HostMemCtx,
    cur: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = unsafe { sift_host_current_mcxt() };
    unsafe { *cur = c };
    unsafe { sift_pg_mcxt_create(c.cast(), name, false, cx.cast(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_spm_owners(
    pm: *const c_void,
    m: i64,
    it: *mut CSiftScopeOwners,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_f2a_spm_owners(pm.cast(), m, it.cast::<SiftScopeOwnersC>(), &mut eb) };
}

pub(crate) unsafe fn sift_f2b_hook_spm_next(it: *mut CSiftScopeOwners, ord: *mut u32) -> bool {
    let mut has = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_f2a_spm_next(it.cast::<SiftScopeOwnersC>(), ord, &mut has, &mut eb) };
    has
}

pub(crate) unsafe fn sift_f2b_hook_spm_key_of(pm: *const c_void, ord: u32) -> i64 {
    let mut key = 0i64;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_rs_f2a_spm_key_of(pm.cast(), ord, &mut key, &mut eb) };
    key
}

pub(crate) unsafe fn sift_f2b_hook_rowset_set_index(
    a_ptr: *mut c_void,
    nk: u32,
    kv: *mut i64,
    ko: *mut u32,
    kr: *mut u32,
) {
    let a = unsafe { &mut *a_ptr.cast::<CScopeRowSet>() };
    a.nkeys = nk;
    a.key_val = kv;
    a.key_off = ko;
    a.key_run = kr;
}

pub(crate) unsafe fn sift_f2b_hook_cfg_shape_bins(
    sc_ptr: *const c_void,
    sh: *mut CSiftScopeShape,
    bc: *mut *const [f64; 2],
) {
    let sc = unsafe { &*sc_ptr.cast::<super::scope_structs::CScopeCfg>() };
    unsafe {
        ptr::write(sh.cast::<SiftScopeShapeC>(), sc.shape);
        *bc = sc.bin_cut.as_ptr();
    }
}

pub(crate) unsafe fn sift_f2b_hook_parts_cfg(p: *const c_void) -> *const c_void {
    unsafe { (*p.cast::<CScopeParts>()).sc.cast() }
}

pub(crate) unsafe fn sift_f2b_hook_sc_parts(sc: *const c_void) -> *mut c_void {
    unsafe { (*sc.cast::<CScopeHandle>()).entity.arg }
}

pub(crate) unsafe fn sift_f2b_hook_parts_slot_ptr(p: *mut c_void, idx: i32) -> *mut c_void {
    unsafe { (*p.cast::<CScopeParts>()).s.add(idx as usize).cast() }
}

pub(crate) unsafe fn sift_f2b_hook_slot_bridge_dead(s: *const c_void) -> *const CSiftPendDelIndex {
    unsafe { (*s.cast::<CScopeSlot>()).bridge_dead.cast() }
}

pub(crate) unsafe fn sift_f2b_hook_string_bucket(key: *const c_char, len: u32) -> u32 {
    // SAFETY: calls PG `hash_bytes` via `sift_host_hash_bytes`.
    unsafe { sift_host_hash_bytes(key.cast(), len as usize) % (2 * (SIFT_SCOPE_MEAS_CAP as u32)) }
}

pub(crate) unsafe fn sift_f2b_hook_gone_cacheable(p_ptr: *const c_void) -> bool {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    p.pair_gen != 0 && p.nchanged == 0 && unsafe { sift_pg_over_snap_cacheable(p_ptr) }
}

pub(crate) unsafe fn sift_f2b_hook_gone_rowset(p: *const c_void) -> *mut c_void {
    unsafe { (*p.cast::<CScopeParts>()).gone.cast() }
}

pub(crate) unsafe fn sift_f2b_hook_added_rowset(p: *const c_void) -> *mut c_void {
    unsafe { (*p.cast::<CScopeParts>()).added.cast() }
}

pub(crate) unsafe fn sift_f2b_hook_scube_row_count(c: *const c_void) -> u64 {
    unsafe { (*c.cast::<SiftScopeCubeAccC>()).row_count }
}

pub(crate) unsafe fn sift_f2b_hook_scube_flatten_leaves(c: *mut c_void) {
    unsafe { sift_scube_flatten_leaves(c.cast()) };
}

pub(crate) unsafe fn sift_f2b_hook_scube_merge(
    dst: *mut c_void,
    src: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2a_scube_merge(dst.cast(), src.cast(), ptr::null(), err) }
}

pub(crate) unsafe fn sift_f2b_hook_scube_time_info(
    c_ptr: *const c_void,
    ht: *mut bool,
    tmin: *mut i64,
    tmax: *mut i64,
) {
    let c = unsafe { &*c_ptr.cast::<SiftScopeCubeAccC>() };
    unsafe {
        *ht = c.has_time;
        *tmin = c.time_min;
        *tmax = c.time_max;
    }
}

pub(crate) unsafe fn sift_f2b_hook_scube_dset_append(
    out: *mut c_void,
    d: u32,
    id: i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_scube_dset_append(out.cast(), d, &id, 1) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_gone_set_span(p: *mut c_void, sp: CSiftScopeSpan) {
    unsafe { (*p.cast::<CScopeParts>()).gone_span = sp };
}

pub(crate) unsafe fn sift_f2b_hook_gone_mark_clean(p_ptr: *mut c_void) {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    p.gone_loaded = CSiftScopeSpan {
        lo: 0,
        hi: 0,
        all: true,
        hi_open: false,
        pad: [0; 6],
    };
    p.gone_read = true;
}

pub(crate) unsafe fn sift_f2b_hook_delta_mode_dirty(sc_ptr: *const c_void) -> bool {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    sc.nchanged > 0 || !p.added.is_null() || p.any_dirty
}

pub(crate) unsafe fn sift_f2b_hook_delta_shape(sc_ptr: *const c_void, sh: *mut CSiftScopeShape) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    unsafe { ptr::write(sh.cast::<SiftScopeShapeC>(), (*p.sc).shape) };
}

pub(crate) unsafe fn sift_f2b_hook_delta_added_rank_info(sc_ptr: *const c_void, has: *mut bool) {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    let p = unsafe { &*sc.entity.arg.cast::<CScopeParts>() };
    unsafe { *has = !p.added.is_null() };
}

pub(crate) unsafe fn sift_f2b_hook_delta_take_out(
    d: *mut c_void,
    s: *const c_void,
    q: *const CSiftScopeQueryNeeds,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_scope_cube_take_out(
            d.cast(),
            s.cast(),
            q.cast::<SiftScopeQueryNeedsC>(),
            ok,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_delta_added_cube_span(
    sc_ptr: *mut c_void,
    k: i64,
    sp: CSiftScopeSpan,
    out: *mut c_void,
    has: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sc = unsafe { &*sc_ptr.cast::<CScopeHandle>() };
    if sc.entity.added_cube.is_null() {
        unsafe { *has = false };
        return SiftStatus::Ok;
    }
    unsafe { sift_pg_call_added_cube(sc.entity.added_cube, sc.entity.arg, k, sp, out, has, err) }
}

pub(crate) unsafe fn sift_f2b_hook_dv_gran_id(dv: *const c_void, idx: i32) -> u32 {
    unsafe { (*(*dv.cast::<CScopeDv>()).gran.add(idx as usize)).granule_id }
}

/* ---- Rowset / px / keys_mask / map_dispatch / cells / dv / gone ---- */

pub(crate) unsafe fn sift_f2b_hook_rowset_index_prep(
    p_ptr: *mut c_void,
    a_ptr: *mut c_void,
    nr: *mut u32,
    rf: *mut *const u32,
    mem: *mut *const i64,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = unsafe { &*a_ptr.cast::<CScopeRowSet>() };
    unsafe {
        *nr = a.nruns;
        *rf = a.run_first;
        *mem = a.member;
        *pm_out = ptr::null_mut();
    }
    if a.nruns == 0 {
        return SiftStatus::Ok;
    }
    let mut x: *mut SiftScopePairMapC = ptr::null_mut();
    let st = unsafe { sift_pg_over_pairs_get(p_ptr, &mut x, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    unsafe {
        *pm_out = if !(*x).base.is_null() {
            p.pm_object
        } else {
            x.cast()
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_rowset_run_info(
    a_ptr: *const c_void,
    run: u32,
    f: *mut u32,
    l: *mut u32,
    t: *mut *const i64,
    tn: *mut *const u8,
    r: *mut *const c_void,
) {
    let a = unsafe { &*a_ptr.cast::<CScopeRowSet>() };
    unsafe {
        *f = *a.run_first.add(run as usize);
        *l = *a.run_first.add(run as usize + 1);
        *t = a.time;
        *tn = a.time_null;
        *r = (&raw const a.rows).cast();
    }
}

pub(crate) unsafe fn sift_f2b_hook_px_slot_state(
    s_ptr: *const c_void,
    px: *mut *const CSiftPendDelIndex,
    built: *mut bool,
    slab: *mut bool,
    g: *mut *const u32,
    ng: *mut u32,
) {
    let s = unsafe { &*s_ptr.cast::<CScopeSlot>() };
    unsafe {
        *px = s.px.cast();
        *built = s.px_gran_built;
        *slab = (s.d.ext_flags & SIFT_PART_EXT_SLAB) != 0;
        *g = s.px_gran;
        *ng = s.px_ngran;
    }
}

pub(crate) unsafe fn sift_f2b_hook_px_build_granules(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    tids: *mut u64,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlot>() };
    s.px_gran_built = true;
    if (s.d.ext_flags & SIFT_PART_EXT_SLAB) != 0 {
        return SiftStatus::Ok;
    }
    let pcx = unsafe { sift_pg_mcxt_of(p_ptr) };
    let old = unsafe { sift_pg_mcxt_switch(pcx) };
    let mut ok = false;
    let st = unsafe {
        sift_rs_f2b_tid_granules(
            p_ptr,
            s_ptr,
            tids,
            n,
            &mut s.px_gran,
            &mut s.px_ngran,
            &mut ok,
            err,
        )
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    st
}

pub(crate) unsafe fn sift_f2b_hook_pend_need_mask(
    p_ptr: *const c_void,
    mr_ptr: *const c_void,
) -> bool {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let mr_n = unsafe { *mr_ptr.cast::<u8>().add(8).cast::<i32>() };
    for k in 0..(mr_n.max(0) as usize) {
        if unsafe { (*p.tails.add(k)).pd_head } != INVALID_BLOCK_NUMBER {
            return true;
        }
    }
    for i in 0..(p.n.max(0) as usize) {
        let s = unsafe { &*p.s.add(i) };
        if !unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin) } {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn sift_f2b_hook_keys_mask_lookup_or_slot(
    p_ptr: *mut c_void,
    sp_ptr: *const CSiftScopeSpan,
    found: *mut *const c_void,
    slot: *mut i32,
) {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let sp = unsafe { &*sp_ptr };
    unsafe { *found = ptr::null() };
    for km in &p.keys_mask {
        let a = km.span;
        if !km.mask.want.is_null()
            && a.all == sp.all
            && (a.all || (a.lo == sp.lo && a.hi_open == sp.hi_open && (a.hi_open || a.hi == sp.hi)))
        {
            unsafe { *found = (&raw const km.mask).cast() };
            return;
        }
    }
    let idx = (p.keys_mask_next % 2) as i32;
    p.keys_mask_next = p.keys_mask_next.wrapping_add(1);
    unsafe { *slot = idx };
}

pub(crate) unsafe fn sift_f2b_hook_keys_mask_fill(
    p_ptr: *mut c_void,
    slot: i32,
    sp: *const CSiftScopeSpan,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let k = &mut p.keys_mask[slot as usize];
    if !k.mask.want.is_null() {
        unsafe { sift_host_free(k.mask.want.cast()) };
    }
    k.mask = SiftScopeReadMaskC {
        n: 0,
        want: ptr::null_mut(),
        kept: 0,
    };
    k.span = unsafe { *sp };
    let pcx = unsafe { sift_pg_mcxt_of(p_ptr) };
    let old = unsafe { sift_pg_mcxt_switch(pcx) };
    let st = unsafe { sift_pg_over_read_mask(p_ptr, sp, &mut k.mask, err) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = (&raw const k.mask).cast() };
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_map_strings_get_or_init(
    p_ptr: *mut c_void,
    ex: *mut *const CMapDispatch,
    n: *mut i32,
    ent: *mut *const CSiftScopeMapMeasure,
    al: *mut *mut CMapDispatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    unsafe {
        *ex = p.map_strings.cast();
        *al = ptr::null_mut();
    }
    if !p.map_strings.is_null() {
        return SiftStatus::Ok;
    }
    let pcx = unsafe { sift_pg_mcxt_of(p_ptr) };
    let ptr_md = unsafe {
        sift_host_alloc(
            pcx.cast(),
            ptr::null_mut(),
            size_of::<CMapDispatch>(),
            0,
            true,
            err,
        )
    };
    if ptr_md.is_null() {
        return SiftStatus::ErrOom;
    }
    p.map_strings = ptr_md;
    let mm = unsafe { &*(*p.sc).map_meas.cast::<MapMeasuresPrefix>() };
    unsafe {
        *n = i32::from(mm.n);
        *ent = &raw const mm.first_entry;
        *al = ptr_md.cast();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_map_part_code_get(
    s_ptr: *const c_void,
    slot: u16,
    known: *mut bool,
    code: *mut i32,
) {
    let s = unsafe { &*s_ptr.cast::<CScopeSlot>() };
    let k = s.map_code_known.test(u32::from(slot));
    unsafe {
        *known = k;
        *code = if k { s.map_code[usize::from(slot)] } else { -1 };
    }
}

pub(crate) unsafe fn sift_f2b_hook_map_part_dict_code(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    key_leaf: i32,
    code_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut part: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let rel = unsafe { (*p_ptr.cast::<CScopeParts>()).rel };
    let m = unsafe { &*m_ptr };
    let mut code = -1i32;
    let st = unsafe {
        sift_pg_part_dict_code(rel, part, key_leaf, m.key.as_ptr().cast(), &mut code, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlot>() };
    let slot_u = usize::from(m.slot);
    s.map_code[slot_u] = code;
    if s.map_codes.is_null() {
        let pcx = unsafe { sift_pg_mcxt_of(p_ptr) };
        let md = unsafe {
            sift_host_alloc(
                pcx.cast(),
                ptr::null_mut(),
                size_of::<CMapDispatch>(),
                0,
                true,
                err,
            )
        };
        if md.is_null() {
            return SiftStatus::ErrOom;
        }
        s.map_codes = md;
    }
    if code >= 0 {
        let bkt = ((code as u32) % (2 * (SIFT_SCOPE_MEAS_CAP as u32))) as usize;
        unsafe { (*s.map_codes.cast::<CMapDispatch>()).bucket[bkt].set(u32::from(m.slot)) };
    }
    s.map_code_known.set(u32::from(m.slot));
    unsafe { *code_out = code };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_granule_open_for_cells(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    g: u32,
    leaves: *const i32,
    nleaves: i32,
    nrows_out: *mut i32,
    v_buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut part: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let rel = unsafe { (*p_ptr.cast::<CScopeParts>()).rel };
    unsafe { sift_pg_granule_open_cols(rel, part, g, leaves, nleaves, nrows_out, v_buf, err) }
}

pub(crate) unsafe fn sift_f2b_hook_leaf_store_kind(
    p_ptr: *mut c_void,
    leaf: i32,
    kind: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rel = unsafe { (*p_ptr.cast::<CScopeParts>()).rel };
    unsafe { sift_pg_leaf_store_kind(rel, leaf, kind, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_granule_decode_col(
    v_buf: *const c_void,
    leaf: i32,
    _kind: i32,
    iv: *mut i64,
    fv: *mut f64,
    sv: *mut CSiftStrCell,
    nl: *mut bool,
    tag: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_granule_decode_col(v_buf, leaf, iv, fv, sv, nl, tag, err) }
}

pub(crate) unsafe fn sift_f2b_hook_copy_cstr_in(
    out_cx: *mut HostMemCtx,
    src: *const u8,
    len: u32,
    copy_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = unsafe { sift_host_alloc(out_cx, ptr::null_mut(), (len as usize) + 1, 0, false, err) }
        .cast::<u8>();
    if c.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe {
        if len > 0 {
            ptr::copy_nonoverlapping(src, c, len as usize);
        }
        *c.add(len as usize) = 0;
        *copy_out = c.cast();
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_scope_cells_run_group(
    sc_ptr: *mut c_void,
    cx: *mut HostMemCtx,
    out_cx: *mut HostMemCtx,
    ord: *const *const CSiftScopeNewest,
    cnt: i32,
    rows: *const CSiftScopeNewest,
    leaves: *const i32,
    nl: i32,
    cells: *mut CSiftF2ScopeCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p_ptr = unsafe { (*sc_ptr.cast::<CScopeHandle>()).entity.arg };
    let mut slot: *mut c_void = ptr::null_mut();
    let mut g = 0u32;
    let st = unsafe { sift_pg_over_slot_of(p_ptr, (**ord).gidx, &mut slot, &mut g, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sift_host_pg_mcxt_reset(cx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
    let st = unsafe {
        sift_rs_f2b_granule_cells(
            p_ptr, slot, g, ord, cnt, rows, leaves, nl, cells, out_cx, err,
        )
    };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    st
}

pub(crate) use super::dv_rt::*;
