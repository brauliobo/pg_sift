//! Pure Rust field accessors and C-ABI callback-pointer providers replacing
//! legacy `f2a_cube_*_pg.c` trampoline helpers.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::{
    SIFT_L2_REL_OFF, SIFT_SCOPE_META_VER_V3, SIFT_SCOPE_ROLLUPS_CAP, SIFT_SMETA_DICT64,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_PART_ALIGNED, ScopeRootV3C,
    SiftOptStreamCacheC, SiftPairIterC, SiftPairRunC, SiftScopeGranRefC, SiftScopeL2RootC,
    SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePoolC, SiftScopeRollupDefC, SiftScopeSectionC,
    SiftScopeSortC, SiftScopeWriteC,
};
use crate::f2::cube::route_api::{rs_out, rs_void};

#[inline]
pub(crate) unsafe fn sift_f2a_rjob_free(job: *mut crate::cube::abi::RustRefreshJob) {
    // SAFETY: `job` was allocated with `palloc0` in the PG memory context.
    unsafe { crate::f2::cube::pfree(job) };
}

#[inline]
pub(crate) unsafe fn sift_f2a_section_len(sec: *const SiftScopeSectionC) -> u64 {
    if sec.is_null() {
        return 0;
    }
    // SAFETY: `sec` points to a valid `SiftScopeSectionC`.
    unsafe { (*sec).len }
}

#[inline]
pub(crate) unsafe fn sift_f2a_write_len(out: *const SiftScopeWriteC) -> u64 {
    // SAFETY: `out` points to a valid `SiftScopeWriteC`.
    unsafe { (*out).len }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_len(p: *const SiftScopePoolC) -> u64 {
    // SAFETY: `p` points to a valid `SiftScopePoolC`.
    unsafe { (*p).len }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scpool_set_limit(p: *mut SiftScopePoolC, limit: u64) {
    // SAFETY: `p` points to a valid `SiftScopePoolC`.
    unsafe {
        (*p).limit = limit;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_len(s: *const SiftScopeSortC) -> u64 {
    // SAFETY: `s` points to a valid `SiftScopeSortC`.
    unsafe { (*s).n as u64 }
}

#[inline]
pub(crate) unsafe fn sift_f2a_scsort_cap(s: *const SiftScopeSortC) -> u64 {
    // SAFETY: `s` points to a valid `SiftScopeSortC`.
    unsafe { (*s).cap as u64 }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_em_sec(
    meta: *const SiftScopeMetaC,
) -> *const crate::cube::abi::SiftScopeSectionC {
    let m = meta;
    // SAFETY: field projection within valid `SiftScopeMetaC`.
    unsafe { ptr::addr_of!((*m).entity_month) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_dict_info(
    meta: *const SiftScopeMetaC,
    sec_out: &mut *const crate::cube::abi::SiftScopeSectionC,
    wide_out: &mut bool,
) {
    let m = meta;
    // SAFETY: `meta`, `sec_out`, `wide_out` are valid pointers.
    unsafe {
        *sec_out = ptr::addr_of!((*m).dict);
        *wide_out = ((*m).hdr.flags & SIFT_SMETA_DICT64) != 0;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_excl_info(
    meta: *const SiftScopeMetaC,
    sec_out: &mut *const crate::cube::abi::SiftScopeSectionC,
    flags_out: &mut u32,
) {
    let m = meta;
    // SAFETY: `meta`, `sec_out`, `flags_out` are valid pointers.
    unsafe {
        *sec_out = ptr::addr_of!((*m).excl);
        *flags_out = (*m).hdr.flags;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_rmask_counts(
    meta: *const SiftScopeMetaC,
    total_granules: &mut u64,
    nkeys: &mut u32,
    nparts: &mut u32,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *total_granules = (*m).hdr.total_granules;
        *nkeys = (*m).hdr.nkeys;
        *nparts = (*m).hdr.nparts;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_dayblock_emit_secs(
    meta: *const SiftScopeMetaC,
    l2_year: &mut *const crate::cube::abi::SiftScopeSectionC,
    dayblocks: &mut *const crate::cube::abi::SiftScopeSectionC,
    excl: &mut *const crate::cube::abi::SiftScopeSectionC,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *l2_year = ptr::addr_of!((*m).l2_year);
        *dayblocks = ptr::addr_of!((*m).dayblocks);
        *excl = ptr::addr_of!((*m).excl);
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_v3_set_root(meta: *mut SiftScopeMetaC, root_v3: &ScopeRootV3C) {
    // SAFETY: `meta` and `root_v3` are valid pointers.
    unsafe {
        (*meta).root_v3 = *root_v3;
    }
}

unsafe extern "C" fn merge_entries_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_merge_entries_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_merge_entries_read(
                arg.cast(),
                off,
                len,
                dst.cast(),
                eb,
            )
        });
    }
}

unsafe extern "C" fn merge_sliced_tr(arg: *mut c_void, rf: SiftScopeGranRefC) -> SiftScopeGranRefC {
    // SAFETY: delegates to `merge::sift_rs_f2a_merge_sliced_ref`.
    unsafe { crate::f2::cube::merge::sift_rs_f2a_merge_sliced_ref(arg, rf) }
}

unsafe extern "C" fn merge_sec_win_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_merge_sec_win_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_merge_sec_win_read(arg.cast(), off, len, dst, eb)
        });
    }
}

unsafe extern "C" fn merge_win_l1_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_merge_win_l1_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_merge_win_l1_read(arg.cast(), off, len, dst, eb)
        });
    }
}

unsafe extern "C" fn merge_win_excl_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_merge_win_excl_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_merge_win_excl_read(arg.cast(), off, len, dst, eb)
        });
    }
}

unsafe extern "C" fn par_stitch_shards_tr(
    job: *const SiftScopeMergeJobC,
    sb: *const u32,
    wide: bool,
    st: *mut c_void,
    rcx: *mut HostMemCtx,
    arg: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `merge_par::finish::sift_rs_f2a_par_stitch_shards`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge_par::finish::sift_rs_f2a_par_stitch_shards(
                job,
                sb,
                wide,
                st.cast(),
                rcx,
                arg.cast(),
                eb,
            )
        });
    }
}

unsafe extern "C" fn par_stitch_members_tr(out: *mut SiftScopeWriteC, arg: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `merge_par::finish::sift_rs_f2a_par_stitch_members`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge_par::finish::sift_rs_f2a_par_stitch_members(out, arg, eb)
        });
    }
}

unsafe extern "C" fn sec_cursor_read_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `assemble::sift_rs_f2a_sec_cursor_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::assemble::sift_rs_f2a_sec_cursor_read(arg.cast(), off, len, dst, eb)
        });
    }
}

unsafe extern "C" fn ranked_ref_tr(arg: *mut c_void, rf: SiftScopeGranRefC) -> SiftScopeGranRefC {
    // SAFETY: delegates to `assemble::sift_rs_f2a_ranked_ref`.
    unsafe { crate::f2::cube::assemble::sift_rs_f2a_ranked_ref(arg.cast(), rf) }
}

unsafe extern "C" fn topk_read_blocks_tr(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `ring_io::blocks::sift_rs_f2a_scope_topk_read_blocks`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::ring_io::blocks::sift_rs_f2a_scope_topk_read_blocks(
                arg.cast(),
                off,
                len,
                dst,
                eb,
            )
        });
    }
}

#[inline]
pub(crate) fn sift_f2a_merge_entries_cb() -> *const c_void {
    merge_entries_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_merge_sliced_ref_cb() -> *const c_void {
    merge_sliced_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_merge_sec_win_cb() -> *const c_void {
    merge_sec_win_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_merge_win_l1_cb() -> *const c_void {
    merge_win_l1_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_merge_win_excl_cb() -> *const c_void {
    merge_win_excl_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_par_stitch_shards_cb() -> *const c_void {
    par_stitch_shards_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_par_stitch_members_cb() -> *const c_void {
    par_stitch_members_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_scpool_write_cb_fn() -> *const c_void {
    crate::f2::cube::api_io::sift_scpool_write_cb as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_scpool_borrow_fn() -> *const c_void {
    crate::f2::cube::api_build::sift_scpool_borrow as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_scpool_read_fn() -> *const c_void {
    crate::f2::cube::api_build::sift_scpool_read as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_scope_write_flat_fn() -> *const c_void {
    crate::f2::cube::api_build::sift_scope_write_flat as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_topk_read_blocks_fn() -> *const c_void {
    topk_read_blocks_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_sec_cursor_cb() -> *const c_void {
    sec_cursor_read_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_ranked_ref_cb() -> *const c_void {
    ranked_ref_tr as *const c_void
}

#[inline]
pub(crate) fn sift_f2a_refresh_mpost_hit_cb() -> *const c_void {
    crate::f2::cube::refresh::sift_rs_f2a_refresh_mpost_hit as *const c_void
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_opt_info(
    meta: *const SiftScopeMetaC,
    dset_sec: &mut *const SiftScopeSectionC,
    group_sec: &mut *const SiftScopeSectionC,
    opt_dir: &mut *const SiftScopeSectionC,
    cache0: &mut *mut SiftOptStreamCacheC,
    cache1: &mut *mut SiftOptStreamCacheC,
) {
    let m = meta.cast_mut();
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *dset_sec = ptr::addr_of!((*m).dset_streams);
        *group_sec = ptr::addr_of!((*m).lazy_groups);
        *opt_dir = ptr::addr_of!((*m).opt_dir);
        *cache0 = ptr::addr_of_mut!((*m).opt_cache[0]);
        *cache1 = ptr::addr_of_mut!((*m).opt_cache[1]);
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_rollups_info(
    meta: *const SiftScopeMetaC,
    nrollups_out: &mut u8,
    defs_out: *mut SiftScopeRollupDefC,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *nrollups_out = (*m).nrollups_meta;
        ptr::copy_nonoverlapping((*m).rollup_def.as_ptr(), defs_out, SIFT_SCOPE_ROLLUPS_CAP);
    }
}

#[inline]
unsafe fn is_native_v3(m: *const SiftScopeMetaC) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` is non-null and valid per caller contract.
    let mr = unsafe { &*m };
    mr.hdr.version == SIFT_SCOPE_META_VER_V3
        && (mr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
        && mr.part_dir.len >= core::mem::size_of::<ScopeRootV3C>() as u64
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2a_meta_v3_info(
    meta: *const SiftScopeMetaC,
    is_v3: *mut bool,
    nparts: *mut u32,
    root_v3: *mut ScopeRootV3C,
    part_dir: *mut *const crate::cube::abi::SiftScopeSectionC,
    key_part_route: *mut *const crate::cube::abi::SiftScopeSectionC,
    part_cubes: *mut *const crate::cube::abi::SiftScopeSectionC,
    partmap: *mut *const crate::cube::abi::SiftScopeSectionC,
    part_owner: *mut *const crate::cube::abi::SiftScopeSectionC,
    part_contrib: *mut *const crate::cube::abi::SiftScopeSectionC,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *is_v3 = is_native_v3(m);
        *nparts = (*m).hdr.nparts;
        *root_v3 = (*m).root_v3;
        *part_dir = ptr::addr_of!((*m).part_dir);
        *key_part_route = ptr::addr_of!((*m).key_part_route);
        *part_cubes = ptr::addr_of!((*m).part_cubes);
        *partmap = ptr::addr_of!((*m).partmap);
        *part_owner = ptr::addr_of!((*m).part_owner);
        *part_contrib = ptr::addr_of!((*m).part_contrib);
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_pcontrib_info(
    meta: *const SiftScopeMetaC,
    is_part_aligned: *mut bool,
    has_time: *mut bool,
    dual: *mut bool,
    l2_sec: *mut *const crate::cube::abi::SiftScopeSectionC,
    excl_len: *mut u64,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        if m.is_null() {
            *is_part_aligned = false;
            *has_time = false;
            *dual = false;
            *l2_sec = ptr::null();
            *excl_len = 0;
        } else {
            *is_part_aligned = is_native_v3(m)
                || (((*m).hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0
                    && (*m).part_owner.len == u64::from((*m).hdr.nparts) * 8);
            *has_time = (*m).hdr.time_leaf >= 0;
            *dual = ((*m).hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
            *l2_sec = ptr::addr_of!((*m).l2);
            *excl_len = (*m).excl.len;
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_topk_get(
    meta: *const SiftScopeMetaC,
    topk: &mut SiftScopeSectionC,
    topk_raw: &mut *mut c_char,
    topk_packed: &mut bool,
    nkeys: &mut u32,
    ntopk_rings: &mut u32,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        *topk = (*m).topk;
        *topk_raw = (*m).topk_raw;
        *topk_packed = (*m).topk_packed;
        *nkeys = (*m).hdr.nkeys;
        *ntopk_rings = (*m).ntopk_rings;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_meta_topk_set(
    meta: *mut SiftScopeMetaC,
    topk: &SiftScopeSectionC,
    topk_cx: *mut HostMemCtx,
    topk_stored: u64,
    topk_packed: bool,
) {
    let m = meta;
    // SAFETY: pointers are valid per caller contract.
    unsafe {
        (*m).topk = *topk;
        (*m).topk_cx = topk_cx;
        (*m).topk_stored = topk_stored;
        (*m).topk_packed = topk_packed;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_l2_month_dir_off(r: *const SiftScopeL2RootC) -> u64 {
    // SAFETY: `r` points to a valid `SiftScopeL2RootC`.
    let rr = unsafe { &*r };
    if (rr.flags & SIFT_L2_REL_OFF) != 0 {
        let base = ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off);
        base + u64::from(rr.month_dir_off)
    } else {
        u64::from(rr.month_dir_off)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2a_ring_offset(r: *const SiftScopeL2RootC) -> u64 {
    // SAFETY: `r` points to a valid `SiftScopeL2RootC`.
    let rr = unsafe { &*r };
    (u64::from(rr.reserved0) << 32) | u64::from(rr.topk_off)
}

#[repr(C)]
struct F2aIterBox {
    base: SiftPairIterC,
    rs_state: *mut c_void,
}

#[inline]
unsafe fn iter_box_next(
    arg: *mut F2aIterBox,
    out: *mut SiftPairRunC,
    f: unsafe extern "C" fn(
        *mut c_void,
        *mut SiftPairRunC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
) -> bool {
    let b = arg;
    // SAFETY: delegates via `rs_out` to the pair iterator step function.
    unsafe { rs_out(false, |h, eb| f((*b).rs_state, out, h, eb)) }
}

#[inline]
unsafe fn iter_box_close(arg: *mut F2aIterBox, close: unsafe extern "C" fn(*mut c_void)) {
    let b = arg;
    // SAFETY: closes Rust state and frees PG-allocated `F2aIterBox`.
    unsafe {
        close((*b).rs_state);
        crate::f2::cube::pfree(b);
    }
}

unsafe extern "C" fn pck2_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    // SAFETY: delegates to `pck2_iter_next`.
    unsafe {
        iter_box_next(
            arg.cast(),
            out,
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_next,
        )
    }
}

unsafe extern "C" fn pck2_it_close(arg: *mut c_void) {
    // SAFETY: delegates to `pck2_iter_close`.
    unsafe {
        iter_box_close(
            arg.cast(),
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_pck2_iter_close,
        )
    }
}

unsafe extern "C" fn spm_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    // SAFETY: delegates to `spm_iter_next`.
    unsafe {
        iter_box_next(
            arg.cast(),
            out,
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_spm_iter_next,
        )
    }
}

unsafe extern "C" fn spm_it_close(arg: *mut c_void) {
    // SAFETY: delegates to `spm_iter_close`.
    unsafe {
        iter_box_close(
            arg.cast(),
            crate::f2::cube::pair_ckpt::iter::sift_rs_f2a_spm_iter_close,
        )
    }
}

unsafe extern "C" fn route_it_next(arg: *mut c_void, out: *mut SiftPairRunC) -> bool {
    // SAFETY: delegates to `route_iter_next`.
    unsafe {
        iter_box_next(
            arg.cast(),
            out,
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_route_iter_next,
        )
    }
}

unsafe extern "C" fn route_it_close(arg: *mut c_void) {
    // SAFETY: delegates to `route_iter_close`.
    unsafe {
        iter_box_close(
            arg.cast(),
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_route_iter_close,
        )
    }
}

unsafe fn iter_box_alloc(
    state: *mut c_void,
    next_fn: unsafe extern "C" fn(*mut c_void, *mut SiftPairRunC) -> bool,
    close_fn: unsafe extern "C" fn(*mut c_void),
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `F2aIterBox` in current PG `MemoryContext`.
    let p = unsafe { crate::f2::cube::palloc(core::mem::size_of::<F2aIterBox>(), true) };
    if p.is_null() {
        return crate::f2::cube::set_err(err, SiftStatus::ErrOom, "palloc failed");
    }
    let b = p.cast::<F2aIterBox>();
    // SAFETY: `b` and `out` are valid pointers.
    unsafe {
        (*b).base.next = next_fn as *const c_void;
        (*b).base.close = close_fn as *const c_void;
        (*b).base.arg = b.cast();
        (*b).rs_state = state;
        *out = ptr::addr_of_mut!((*b).base);
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_iter(
    state: *mut c_void,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs `F2aIterBox` backed by `pck2_it_*`.
    unsafe { iter_box_alloc(state, pck2_it_next, pck2_it_close, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_spm_iter(
    state: *mut c_void,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs `F2aIterBox` backed by `spm_it_*`.
    unsafe { iter_box_alloc(state, spm_it_next, spm_it_close, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2a_pck2_make_ent_route_iter(
    state: *mut c_void,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs `F2aIterBox` backed by `route_it_*`.
    unsafe { iter_box_alloc(state, route_it_next, route_it_close, out, err) }
}
