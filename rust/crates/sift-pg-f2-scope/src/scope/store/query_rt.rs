use super::INVALID_BLOCK_NUMBER;
use super::caches::{CSiftScopeSpan, sift_rs_f2b_tid_granules};
use super::map_cells::{
    CMapDispatch, CSiftScopeMapMeasure, CSiftStrCell, SiftRsF2bGranuleCellsArgs,
    sift_rs_f2b_granule_cells,
};
use super::pg_leaf::{
    sift_host_current_mcxt, sift_pg_invariant_fail, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::structs::{CScopeDv, CScopeHandle, CScopeParts, CScopeRowSet, CScopeSlot};
use crate::c::{sift_host_alloc, sift_host_free, sift_host_hash_bytes};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeOwnersC, SiftScopeQueryNeedsC, SiftScopeReadMaskC,
};
use crate::f2::cube::cube::{
    sift_rs_f2a_scube_add_row, sift_rs_f2a_scube_merge, sift_scube_dset_append, sift_scube_free,
};
use crate::f2::cube::dayblock::sift_scube_flatten_leaves;
use crate::f2::cube::delta::sift_rs_f2a_scope_cube_take_out;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};
pub(crate) use crate::f2::scope::common::{
    SIFT_PART_READ_PAGE_SIZE, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP,
};
use crate::scope::store::delta::rt::{
    sift_host_pg_mcxt_reset, sift_pg_call_added_cube, sift_pg_mcxt_of, sift_pg_over_pairs_get,
    sift_pg_over_slot_part,
};
use crate::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::store::over::core::{
    CSiftF2ScopeCell, CSiftPendDelIndex, CSiftScopeNewest, CSiftScopeOwners, CSiftScopeShape,
};
pub(crate) use crate::scope::store::pg::{
    SiftPgGranuleDecodeColArgs, SiftPgGranuleOpenColsArgs, SiftPgPreaggGranStepArgs,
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
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use std::ffi::CString;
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
pub(crate) use crate::host::sift_vis_snap_xmin as sift_pg_vis_snap_xmin;
#[inline]
pub(crate) unsafe fn sift_pg_vis_part_inserts_settled(d: *const c_void, xmin: u64) -> bool {
    unsafe { crate::host::sift_vis_part_inserts_settled(d.cast(), xmin) }
}
pub(crate) use crate::scope::store::over::delta_rt::sift_f2s_snap_cacheable as sift_pg_over_snap_cacheable;
pub(crate) use crate::scope::store::over::rt::sift_f2s_overlay_cap as sift_pg_over_overlay_cap;
#[inline]
pub(crate) fn rmask_want(m: &SiftScopeReadMaskC, g: u32) -> bool {
    if m.want.is_null() {
        return true;
    }
    if g >= m.n {
        return false;
    }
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
pub(crate) unsafe fn sift_f2b_hook_scube_free(cube: *mut c_void) {
    unsafe { sift_scube_free(cube.cast()) };
}
pub(crate) unsafe fn sift_f2b_hook_scube_add_row(
    c: *mut c_void,
    r: *const c_void,
    i: u32,
    bin_cut: *const [f64; 2],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2a_scube_add_row(c.cast(), r.cast(), i, ptr::null(), bin_cut, err) }
}
pub(crate) unsafe fn sift_f2b_hook_sink_day_invariant(
    at: i64,
    nd: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let msg = format!("scope overlay: a row of day {at} of {nd}");
    let cmsg = CString::new(msg).unwrap_or_default();
    unsafe { sift_pg_invariant_fail(cmsg.as_ptr(), err) }
}
pub(crate) unsafe fn sift_f2b_hook_mcxt_alloc_of(
    owner: *const crate::scope::store::structs::CScopeParts,
    bytes: usize,
    zero: bool,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cx = sift_pg_mcxt_of(owner);
        let p = sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, zero, err);
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        *out = p;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_allocset_create(
    name: *const c_char,
    cx: &mut *mut HostMemCtx,
    cur: &mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let c = sift_host_current_mcxt();
    *cur = c;
    unsafe { sift_pg_mcxt_create(c, name, false, cx, err) }
}
pub(crate) unsafe fn sift_f2b_hook_spm_owners(
    pm: *const c_void,
    m: i64,
    it: *mut CSiftScopeOwners,
) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe {
        sift_rs_f2a_spm_owners(pm.cast(), m, &mut *it.cast::<SiftScopeOwnersC>(), &mut eb)
    };
}
pub(crate) unsafe fn sift_f2b_hook_spm_next(it: *mut CSiftScopeOwners, ord: &mut u32) -> bool {
    let mut has = false;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe {
        sift_rs_f2a_spm_next(&mut *it.cast::<SiftScopeOwnersC>(), ord, &mut has, &mut eb)
    };
    has
}
pub(crate) unsafe fn sift_f2b_hook_spm_key_of(pm: *const c_void, ord: u32) -> i64 {
    let mut key = 0i64;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_rs_f2a_spm_key_of(pm.cast(), ord, &mut key, &mut eb) };
    key
}
pub(crate) unsafe fn sift_f2b_hook_rowset_set_index(
    a_ptr: *mut CScopeRowSet,
    nk: u32,
    kv: *mut i64,
    ko: *mut u32,
    kr: *mut u32,
) {
    let a = unsafe { &mut *a_ptr };
    a.nkeys = nk;
    a.key_val = kv;
    a.key_off = ko;
    a.key_run = kr;
}
pub(crate) unsafe fn sift_f2b_hook_sc_parts(
    sc: *const CScopeHandle,
) -> *mut crate::scope::store::structs::CScopeParts {
    unsafe { (*sc).entity.arg }
}
pub(crate) unsafe fn sift_f2b_hook_parts_slot_ptr(p: *mut CScopeParts, idx: i32) -> *mut c_void {
    unsafe { (*p).s.add(idx as usize).cast() }
}
pub(crate) unsafe fn sift_f2b_hook_slot_bridge_dead(
    s: *const CScopeSlot,
) -> *const CSiftPendDelIndex {
    unsafe { (*s).bridge_dead.cast() }
}
pub(crate) unsafe fn sift_f2b_hook_string_bucket(key: *const c_char, len: u32) -> u32 {
    unsafe { sift_host_hash_bytes(key.cast(), len as usize) % (2 * (SIFT_SCOPE_MEAS_CAP as u32)) }
}
pub(crate) unsafe fn sift_f2b_hook_gone_cacheable(
    p_ptr: *const crate::scope::store::structs::CScopeParts,
) -> bool {
    unsafe {
        let p = &*p_ptr;
        p.pair_gen != 0 && p.nchanged == 0 && sift_pg_over_snap_cacheable(p)
    }
}
pub(crate) fn sift_f2b_hook_gone_rowset(p: &CScopeParts) -> *mut c_void {
    p.gone.cast()
}
pub(crate) fn sift_f2b_hook_added_rowset(p: &CScopeParts) -> *mut c_void {
    p.added.cast()
}
pub(crate) unsafe fn sift_f2b_hook_scube_row_count(c: *const SiftScopeCubeAccC) -> u64 {
    unsafe { (*c).row_count }
}
pub(crate) unsafe fn sift_f2b_hook_scube_flatten_leaves(c: *mut c_void) {
    unsafe { sift_scube_flatten_leaves(c.cast()) };
}
pub(crate) unsafe fn sift_f2b_hook_scube_merge(
    dst: *mut c_void,
    src: *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2a_scube_merge(dst.cast(), src.cast(), ptr::null(), err) }
}
pub(crate) unsafe fn sift_f2b_hook_scube_time_info(
    c_ptr: *const SiftScopeCubeAccC,
    ht: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
) {
    let c = unsafe { &*c_ptr };
    *ht = c.has_time;
    *tmin = c.time_min;
    *tmax = c.time_max;
}
pub(crate) unsafe fn sift_f2b_hook_scube_dset_append(
    out: *mut c_void,
    d: u32,
    id: i64,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_scube_dset_append(out.cast(), d, &id, 1) };
    SiftStatus::Ok
}
pub(crate) fn sift_f2b_hook_gone_set_span(p: &mut CScopeParts, sp: CSiftScopeSpan) {
    p.gone_span = sp;
}
pub(crate) fn sift_f2b_hook_gone_mark_clean(p: &mut CScopeParts) {
    p.gone_loaded = CSiftScopeSpan {
        lo: 0,
        hi: 0,
        all: true,
        hi_open: false,
        pad: [0; 6],
    };
    p.gone_read = true;
}
pub(crate) unsafe fn sift_f2b_hook_delta_mode_dirty(sc_ptr: *const CScopeHandle) -> bool {
    unsafe {
        let sc = &*sc_ptr;
        let p = &*sc.entity.arg;
        sc.nchanged > 0 || !p.added.is_null() || p.any_dirty
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_shape(
    sc_ptr: *const CScopeHandle,
    sh: *mut CSiftScopeShape,
) {
    unsafe {
        let sc = &*sc_ptr;
        let p = &*sc.entity.arg;
        ptr::write(sh, (*p.sc).shape);
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_added_rank_info(
    sc_ptr: *const CScopeHandle,
    has: &mut bool,
) {
    unsafe {
        let sc = &*sc_ptr;
        let p = &*sc.entity.arg;
        *has = !p.added.is_null();
    }
}
pub(crate) unsafe fn sift_f2b_hook_delta_take_out(
    d: *mut c_void,
    s: *const c_void,
    q: *const CSiftScopeQueryNeeds,
    ok: &mut bool,
    err: &mut SiftErrBuf,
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
    sc_ptr: *mut CScopeHandle,
    k: i64,
    sp: CSiftScopeSpan,
    out: *mut c_void,
    has: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sc = &*sc_ptr;
        if sc.entity.added_cube.is_null() {
            *has = false;
            return SiftStatus::Ok;
        }
        sift_pg_call_added_cube(sc.entity.added_cube, sc.entity.arg, k, sp, out, has, err)
    }
}
pub(crate) unsafe fn sift_f2b_hook_dv_gran_id(dv: *const CScopeDv, idx: i32) -> u32 {
    unsafe { (*(*dv).gran.add(idx as usize)).granule_id }
}
/* ---- Rowset / px / keys_mask / map_dispatch / cells / dv / gone ---- */
pub(crate) unsafe fn sift_f2b_hook_rowset_index_prep(
    p_ptr: *mut c_void,
    a_ptr: *mut CScopeRowSet,
    nr: &mut u32,
    rf: &mut *const u32,
    mem: &mut *const i64,
    pm_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let a = &*a_ptr;
        *nr = a.nruns;
        *rf = a.run_first;
        *mem = a.member;
        *pm_out = ptr::null_mut();
        if a.nruns == 0 {
            return SiftStatus::Ok;
        }
        let mut x = ptr::null_mut();
        crate::try_status!(sift_pg_over_pairs_get(p_ptr, &mut x, err));
        let p = &*p_ptr.cast::<CScopeParts>();
        *pm_out = if !(*x).base.is_null() {
            p.pm_object
        } else {
            x.cast()
        };
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_rowset_run_info(
    a_ptr: *const CScopeRowSet,
    run: u32,
    f: &mut u32,
    l: &mut u32,
    t: &mut *const i64,
    tn: &mut *const u8,
    r: &mut *const c_void,
) {
    unsafe {
        let a = &*a_ptr;
        *f = *a.run_first.add(run as usize);
        *l = *a.run_first.add(run as usize + 1);
        *t = a.time;
        *tn = a.time_null;
        *r = (&raw const a.rows).cast();
    }
}
pub(crate) unsafe fn sift_f2b_hook_px_slot_state(
    s_ptr: *const CScopeSlot,
    px: *mut *const CSiftPendDelIndex,
    built: &mut bool,
    slab: &mut bool,
    g: &mut *const u32,
    ng: &mut u32,
) {
    unsafe {
        let s = &*s_ptr;
        *px = s.px.cast();
        *built = s.px_gran_built;
        *slab = (s.d.ext_flags & SIFT_PART_EXT_SLAB) != 0;
        *g = s.px_gran;
        *ng = s.px_ngran;
    }
}
pub(crate) unsafe fn sift_f2b_hook_px_build_granules(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    tids: *mut u64,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &mut *s_ptr.cast::<CScopeSlot>();
        s.px_gran_built = true;
        if (s.d.ext_flags & SIFT_PART_EXT_SLAB) != 0 {
            return SiftStatus::Ok;
        }
        let pcx = sift_pg_mcxt_of(p_ptr);
        let old = sift_pg_mcxt_switch(pcx);
        let mut ok = false;
        let st = crate::guard::run_ffi(err, || {
            sift_rs_f2b_tid_granules(
                p_ptr,
                s_ptr,
                tids,
                n,
                &mut s.px_gran,
                &mut s.px_ngran,
                &mut ok,
            )
        });
        let _ = sift_pg_mcxt_switch(old);
        st
    }
}
pub(crate) unsafe fn sift_f2b_hook_pend_need_mask(
    p_ptr: *const CScopeParts,
    mr_ptr: *const c_void,
) -> bool {
    unsafe {
        let p = &*p_ptr;
        let xmin = sift_pg_vis_snap_xmin(p.snap);
        let mr_n = *mr_ptr.byte_add(8).cast::<i32>();
        for k in 0..(mr_n.max(0) as usize) {
            if (*p.tails.add(k)).pd_head != INVALID_BLOCK_NUMBER {
                return true;
            }
        }
        for s in opt_slice(p.s, p.n.max(0) as usize) {
            if !(sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin)) {
                return true;
            }
        }
        false
    }
}
pub(crate) fn sift_f2b_hook_keys_mask_lookup_or_slot(
    p_ptr: &mut CScopeParts,
    sp_ptr: &CSiftScopeSpan,
    found: &mut *const c_void,
    slot: &mut i32,
) {
    let (p, sp) = (&mut *p_ptr, sp_ptr);
    *found = ptr::null();
    for km in &p.keys_mask {
        let a = km.span;
        if !km.mask.want.is_null()
            && a.all == sp.all
            && (a.all || (a.lo == sp.lo && a.hi_open == sp.hi_open && (a.hi_open || a.hi == sp.hi)))
        {
            *found = (&raw const km.mask).cast();
            return;
        }
    }
    let idx = (p.keys_mask_next % 2) as i32;
    p.keys_mask_next = p.keys_mask_next.wrapping_add(1);
    *slot = idx;
}
pub(crate) unsafe fn sift_f2b_hook_keys_mask_fill(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    slot: i32,
    sp: *const CSiftScopeSpan,
    out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *p_ptr;
        let k = &mut p.keys_mask[slot as usize];
        if !k.mask.want.is_null() {
            sift_host_free(k.mask.want);
        }
        k.mask = SiftScopeReadMaskC {
            n: 0,
            want: ptr::null_mut(),
            kept: 0,
        };
        k.span = *sp;
        let pcx = sift_pg_mcxt_of(p_ptr);
        let old = sift_pg_mcxt_switch(pcx);
        let st = sift_pg_over_read_mask(p_ptr, sp, &mut k.mask, err);
        let _ = sift_pg_mcxt_switch(old);
        if st == SiftStatus::Ok {
            *out = (&raw const k.mask).cast();
        }
        st
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_strings_get_or_init(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    ex: &mut *const CMapDispatch,
    n: &mut i32,
    ent: &mut *const CSiftScopeMapMeasure,
    al: &mut *mut CMapDispatch,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *p_ptr;
        *ex = p.map_strings.cast();
        *al = ptr::null_mut();
        if !p.map_strings.is_null() {
            return SiftStatus::Ok;
        }
        let ptr_md = sift_pg_base::try_status!(value, alloc_map_dispatch(p_ptr, err));
        p.map_strings = ptr_md;
        let mm = &*(*p.sc).map_meas.cast::<MapMeasuresPrefix>();
        *n = i32::from(mm.n);
        *ent = &raw const mm.first_entry;
        *al = ptr_md.cast();
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_map_part_code_get(
    s_ptr: *const CScopeSlot,
    slot: u16,
    known: &mut bool,
    code: &mut i32,
) {
    let s = unsafe { &*s_ptr };
    let k = s.map_code_known.test(u32::from(slot));
    *known = k;
    *code = if k { s.map_code[usize::from(slot)] } else { -1 };
}
pub(crate) unsafe fn sift_f2b_hook_map_part_dict_code(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    s_ptr: *mut c_void,
    m_ptr: *const CSiftScopeMapMeasure,
    key_leaf: i32,
    code_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut part = ptr::null_mut();
        crate::try_status!(sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part, err));
        let (rel, m) = ((*p_ptr).rel, &*m_ptr);
        let mut code = -1i32;
        let st = sift_pg_part_dict_code(rel, part, key_leaf, m.key.as_ptr().cast(), &mut code, err);
        sift_pg_base::try_status!(st);
        let s = &mut *s_ptr.cast::<CScopeSlot>();
        let slot_u = usize::from(m.slot);
        s.map_code[slot_u] = code;
        if s.map_codes.is_null() {
            s.map_codes = match alloc_map_dispatch(p_ptr, err) {
                Ok(m) => m,
                Err(st) => return st,
            };
        }
        if code >= 0 {
            let bkt = ((code as u32) % (2 * (SIFT_SCOPE_MEAS_CAP as u32))) as usize;
            (*s.map_codes.cast::<CMapDispatch>()).bucket[bkt].set(u32::from(m.slot));
        }
        s.map_code_known.set(u32::from(m.slot));
        *code_out = code;
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookGranuleOpenForCellsArgs<'a0> {
    pub(crate) p_ptr: *mut crate::scope::store::structs::CScopeParts,
    pub(crate) s_ptr: *mut c_void,
    pub(crate) g: u32,
    pub(crate) leaves: *const i32,
    pub(crate) nleaves: i32,
    pub(crate) nrows_out: *mut i32,
    pub(crate) v_buf: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_granule_open_for_cells(
    SiftF2bHookGranuleOpenForCellsArgs {
        p_ptr,
        s_ptr,
        g,
        leaves,
        nleaves,
        nrows_out,
        v_buf,
        err,
    }: SiftF2bHookGranuleOpenForCellsArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut part = ptr::null_mut();
        crate::try_status!(sift_pg_over_slot_part(p_ptr, s_ptr.cast(), &mut part, err));
        let rel = (*p_ptr).rel;
        sift_pg_granule_open_cols(SiftPgGranuleOpenColsArgs {
            rel,
            part,
            g,
            leaves,
            nleaves,
            nrows_out,
            v_buf,
            err,
        })
    }
}
pub(crate) unsafe fn sift_f2b_hook_leaf_store_kind(
    p_ptr: *mut CScopeParts,
    leaf: i32,
    kind: *mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rel = (*p_ptr).rel;
        sift_pg_leaf_store_kind(rel, leaf, kind, err)
    }
}
pub(crate) struct SiftF2bHookGranuleDecodeColArgs<'a0> {
    pub(crate) v_buf: *const c_void,
    pub(crate) leaf: i32,
    pub(crate) _kind: i32,
    pub(crate) iv: *mut i64,
    pub(crate) fv: *mut f64,
    pub(crate) sv: *mut CSiftStrCell,
    pub(crate) nl: *mut bool,
    pub(crate) tag: *mut u8,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_granule_decode_col(
    SiftF2bHookGranuleDecodeColArgs {
        v_buf,
        leaf,
        _kind,
        iv,
        fv,
        sv,
        nl,
        tag,
        err,
    }: SiftF2bHookGranuleDecodeColArgs<'_>,
) -> SiftStatus {
    unsafe {
        sift_pg_granule_decode_col(SiftPgGranuleDecodeColArgs {
            v_buf,
            leaf,
            iv,
            fv,
            sv,
            nl,
            tag,
            err,
        })
    }
}
pub(crate) unsafe fn sift_f2b_hook_copy_cstr_in(
    out_cx: *mut HostMemCtx,
    src: *const u8,
    len: u32,
    copy_out: *mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = (crate::f2::scope::store::common::host_alloc_in(
            out_cx,
            (len as usize) + 1,
            false,
            err,
        ))
        .cast::<u8>();
        if c.is_null() {
            return SiftStatus::ErrOom;
        }
        if len > 0 {
            ptr::copy_nonoverlapping(src, c, len as usize);
        }
        *c.add(len as usize) = 0;
        *copy_out = c.cast();
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookScopeCellsRunGroupArgs<'a0> {
    pub(crate) sc_ptr: *mut CScopeHandle,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) out_cx: *mut HostMemCtx,
    pub(crate) ord: *const *const CSiftScopeNewest,
    pub(crate) cnt: i32,
    pub(crate) rows: *const CSiftScopeNewest,
    pub(crate) leaves: *const i32,
    pub(crate) nl: i32,
    pub(crate) cells: *mut CSiftF2ScopeCell,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_scope_cells_run_group(
    SiftF2bHookScopeCellsRunGroupArgs {
        sc_ptr,
        cx,
        out_cx,
        ord,
        cnt,
        rows,
        leaves,
        nl,
        cells,
        err,
    }: SiftF2bHookScopeCellsRunGroupArgs<'_>,
) -> SiftStatus {
    unsafe {
        let p_ptr = (*sc_ptr).entity.arg;
        let (mut slot, mut g) = (ptr::null_mut(), 0u32);
        crate::try_status!(sift_pg_over_slot_of(
            p_ptr,
            (**ord).gidx,
            &mut slot,
            &mut g,
            err
        ));
        crate::try_status!(sift_host_pg_mcxt_reset(cx, err));
        let old = sift_pg_mcxt_switch(cx);
        let st = crate::guard::run_ffi(err, || {
            sift_rs_f2b_granule_cells(SiftRsF2bGranuleCellsArgs {
                p: p_ptr,
                s: slot,
                g,
                rows: ord,
                nrows: cnt,
                base: rows,
                leaves,
                nleaves: nl,
                cells,
                out_cx,
            })
        });
        let _ = sift_pg_mcxt_switch(old);
        st
    }
}
pub(crate) use super::dv_rt::*;
unsafe fn alloc_map_dispatch(
    p_ptr: *mut crate::scope::store::structs::CScopeParts,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let pcx = sift_pg_mcxt_of(p_ptr);
        let md = super::common::host_alloc_in(pcx, size_of::<CMapDispatch>(), true, err);
        if md.is_null() {
            Err(SiftStatus::ErrOom)
        } else {
            Ok(md)
        }
    }
}
