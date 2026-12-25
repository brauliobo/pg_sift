//! Live Rust replacement for `src/col/f2/cube/assemble.c`.
//!
//! Refresh assembly: drop planning (`sift_plan_drops_ex`), key join helper
//! (`sift_refresh_join_key_stream`), delta journal fast path, and full
//! streaming refresh assembly (`sift_refresh_run`).

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DICT64,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L1_OFF64, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_NULL_FILTERED,
    SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftJoinSrcC,
    SiftKeyPlanC, SiftPartContribWriterC, SiftPcontribCursorC, SiftRefreshJobSnapC,
    SiftRefreshSpecInfoC, SiftScopeDirtyC, SiftScopeGranMaskC, SiftScopeGranRangeC,
    SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopePoolC, SiftScopeSectionC, SiftSliceSwapC, StringInfoDataC, sift_f2a_allocset_create,
    sift_f2a_bytes_read, sift_f2a_mcxt_delete, sift_f2a_mcxt_reset, sift_f2a_mcxt_switch,
    sift_f2a_phase_visit_refresh, sift_f2a_ranked_ref_cb, sift_f2a_rjob_add_stats,
    sift_f2a_rjob_get, sift_f2a_rjob_set_base_order, sift_f2a_rjob_spec_info,
    sift_f2a_rjob_subbuild, sift_f2a_scope_node_at, sift_f2a_scope_ring_depth,
    sift_f2a_sec_cursor_cb, sift_f2a_topk_read_blocks_fn,
};
use crate::f2a_cube_ffi::assemble_em::{
    sift_rs_f2a_refresh_part_local_em, sift_rs_f2a_refresh_partial_em,
    sift_rs_f2a_refresh_try_patch,
};
use crate::f2a_cube_ffi::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_opt, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish,
};
use crate::f2a_cube_ffi::ent_month_read::{
    sift_rs_f2a_em_has_unowned, sift_rs_f2a_em_merge_sections,
};
use crate::f2a_cube_ffi::join::{sift_rs_f2a_join_key_stream, sift_rs_f2a_join_rec_copy_stream};
use crate::f2a_cube_ffi::kept::{
    sift_refresh_pool_inline, sift_rs_f2a_refresh_kept_load, sift_rs_f2a_refresh_kept_spool,
};

pub(super) unsafe fn seek_fresh_key_st(
    fresh: *const SiftScopeMetaC,
    fresh_ik: &mut u32,
    key: i64,
    fbuf: &mut SiftScopeL2RootC,
    status: &mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: delegates to `seek_fresh_key`.
    match unsafe { seek_fresh_key(fresh, fresh_ik, key, fbuf, err) } {
        Ok(v) => v,
        Err(st) => {
            *status = st;
            false
        }
    }
}

/// Advances `*fresh_ik` in `fresh` to the first key `>= key`, storing it in `fbuf` and
/// returning whether an exact match was found.
///
/// # Safety
/// `fresh` and `err` must be valid.
pub(crate) unsafe fn seek_fresh_key(
    fresh: *const SiftScopeMetaC,
    fresh_ik: &mut u32,
    key: i64,
    fbuf: &mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `fresh` is valid.
    let nkeys = unsafe { (*fresh).hdr.nkeys };
    while *fresh_ik < nkeys {
        // SAFETY: peeks fresh root at `*fresh_ik`.
        let st = unsafe { scope_root_at(fresh, *fresh_ik, fbuf, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if fbuf.scope_key >= key {
            return Ok(fbuf.scope_key == key);
        }
        *fresh_ik += 1;
    }
    Ok(false)
}

pub(super) struct PeekStep {
    pub(super) prev_cx: *mut HostMemCtx,
    pub(super) st: SiftStatus,
    pub(super) take_left: bool,
}

pub(super) unsafe fn peek_merge_step(
    meta: *const SiftScopeMetaC,
    idx: u32,
    nkeys: u32,
    buf: &mut SiftScopeL2RootC,
    ip: u32,
    snap: &SiftRefreshJobSnapC,
    key_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<(bool, PeekStep), SiftStatus> {
    let has = idx < nkeys;
    if has {
        // SAFETY: reads root `idx`.
        let st = unsafe { scope_root_at(meta, idx, buf, err) };
        if !st.is_ok() {
            return Err(st);
        }
    }
    // SAFETY: switches into `key_cx` and checks interrupts.
    let prev_cx = unsafe { sift_f2a_mcxt_switch(key_cx) };
    // SAFETY: checks interrupts.
    let st = unsafe { sift_host_check_interrupts(err) };
    let take_left = ip >= snap.nplans
        || (has && {
            // SAFETY: `ip < snap.nplans`.
            buf.scope_key < unsafe { (*snap.plans.add(ip as usize)).key }
        });
    Ok((
        has,
        PeekStep {
            prev_cx,
            st,
            take_left,
        },
    ))
}

/// Joins a planned key without ref-renumbering callbacks into `dst`.
///
/// # Safety
/// All non-null pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn join_key_plain(
    dst: *mut SiftEmitStreamState,
    job: *mut c_void,
    fresh: *const SiftScopeMetaC,
    kp: *const SiftKeyPlanC,
    old_ord: u32,
    fbuf: Option<&SiftScopeL2RootC>,
    wide: bool,
    emitted: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_refresh_join_key_stream`.
    unsafe {
        sift_rs_f2a_refresh_join_key_stream(
            dst,
            job,
            fresh,
            kp,
            old_ord,
            fbuf.map_or(ptr::null(), ptr::from_ref),
            wide,
            ptr::null(),
            ptr::null_mut(),
            emitted,
            err,
        )
    }
}

/// Runs `sift_rs_f2a_mpost_refresh_merge` and turns `!mpok` into `ErrCorruptOtherData`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn merge_mpost_checked(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const c_void,
    mp_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mpok = false;
    // SAFETY: merges member postings into `mp_pool`.
    let st = unsafe {
        crate::f2a_cube_ffi::mpost_read::sift_rs_f2a_mpost_refresh_merge(
            old, fresh, job, mp_pool, out_sec, &mut mpok, err,
        )
    };
    if st.is_ok() && !mpok {
        return set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: malformed member postings section",
        );
    }
    st
}

pub(super) unsafe fn copy_key_and_pcontrib(
    dst: *mut SiftEmitStreamState,
    (src_meta, src_ord, src_root): (*const SiftScopeMetaC, u32, *const SiftScopeL2RootC),
    ref_cb: Option<(*const c_void, *mut c_void)>,
    pcw: Option<(*mut SiftPartContribWriterC, u32, *mut SiftPcontribCursorC)>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (ref_fn, ref_arg) = ref_cb.unwrap_or((ptr::null(), ptr::null_mut()));
    // SAFETY: copies key verbatim from `src_meta`.
    crate::try_status!(unsafe {
        sift_rs_f2a_join_rec_copy_stream(dst, src_meta, src_ord, src_root, ref_fn, ref_arg, err)
    });
    if let Some((w, out_ord, pcur)) = pcw {
        // SAFETY: copies part contributions for key.
        return unsafe {
            crate::f2a_cube_ffi::part_contrib::sift_rs_f2a_pcw_copy_key_filtered(
                w,
                out_ord,
                src_meta,
                src_root,
                src_ord,
                ptr::null(),
                0,
                pcur,
                true,
                err,
            )
        };
    }
    SiftStatus::Ok
}
use crate::f2a_cube_ffi::merge::scope_root_at;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_l0_cube_off, sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_close,
    sift_rs_f2a_scope_meta_ensure_topk, sift_rs_f2a_scope_meta_open_range,
    sift_rs_f2a_scope_meta_trim, sift_rs_f2a_scope_node_refs, sift_rs_f2a_scope_root_ordinal,
    sift_scope_null_filter_leaf,
};
use crate::f2a_cube_ffi::opt_stream::sift_rs_f2a_opt_writers_seed;
use crate::f2a_cube_ffi::pairmap::spm_key_ordinal_res;
use crate::f2a_cube_ffi::part_contrib::{
    sift_rs_f2a_pcontrib_cursor_init, sift_rs_f2a_pcw_add_bytes, sift_rs_f2a_pcw_close,
    sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish, sift_rs_f2a_pcw_init_budget,
    sift_scope_parts_base_order,
};
use crate::f2a_cube_ffi::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_borrow,
    sift_rs_f2a_scpool_init, sift_rs_f2a_scpool_init_entries, sift_scpool_close,
    sift_scpool_section,
};
use crate::f2a_cube_ffi::repair_plan::sift_rs_f2a_plan_key_repair;
use crate::f2a_cube_ffi::row_delta::sift_scope_slice_swaps;
use crate::f2a_cube_ffi::{palloc, palloc_huge, pfree, repalloc_or_alloc, set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

use sift_abi::pg::BLCKSZ;
const SIFT_SCOPE_SPILL_SLOTS_DEFAULT: usize = 2;

#[inline]
pub(crate) fn shape_needs_pcontrib(sh: &crate::f2a_cube_ffi::abi::SiftScopeShapeC) -> bool {
    sh.ndims > 0 || sh.nrollups > 0 || sh.ndsets > 0
}

pub(crate) unsafe fn part_ids_has_multi(part_ids: *const u64, n: u32) -> bool {
    if part_ids.is_null() || n < 2 {
        return false;
    }
    let mut first = 0u64;
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        let pid = unsafe { *part_ids.add(i) };
        if pid == 0 {
            continue;
        }
        if first == 0 {
            first = pid;
        } else if pid != first {
            return true;
        }
    }
    false
}

pub(crate) unsafe fn scope_slice_at(
    m: *const SiftScopeMetaC,
    i: u32,
    out: &mut SiftScopeL0SliceEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if i >= mr.hdr.nl0_slices {
        return set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: slice index out of range",
        );
    }
    if !mr.slices.is_null() {
        // SAFETY: `i < mr.hdr.nl0_slices`.
        *out = unsafe { *mr.slices.add(i as usize) };
        return SiftStatus::Ok;
    }
    let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
    // SAFETY: reads L0 slice entry `i`.
    unsafe {
        crate::f2a_cube_ffi::read_pod_into(
            ptr::from_ref(&mr.l0).cast::<c_void>(),
            mr.slices_off + u64::from(i) * esz,
            out,
            err,
        )
    }
}

unsafe fn bytes_dup(src: *const c_void, len: usize) -> *mut u8 {
    // SAFETY: records phase visit and allocates PG memory.
    unsafe {
        sift_f2a_phase_visit_refresh(0);
        let dst = palloc(len.max(1), false);
        if len > 0 {
            ptr::copy_nonoverlapping(src.cast::<u8>(), dst, len);
        }
        dst
    }
}

unsafe fn dup_typed<T>(src: *const T, n: usize) -> *mut T {
    // SAFETY: duplicates `n * size_of::<T>()` bytes into PG memory context.
    unsafe { bytes_dup(src.cast::<c_void>(), n * size_of::<T>()).cast::<T>() }
}

unsafe fn repair_outputs_keep(p: &mut SiftKeyPlanC) {
    // SAFETY: records phase visit and duplicates repair outputs into current context.
    unsafe {
        sift_f2a_phase_visit_refresh(1);
        let l1c = (*p.old).l1_count as usize;
        if !p.dirty_node.is_null() {
            p.dirty_node = dup_typed(p.dirty_node, l1c);
        }
        if !p.dirty_refs.is_null() {
            p.dirty_refs = dup_typed(p.dirty_refs, l1c);
        }
        if !p.rebuilt_parts.is_null() {
            p.rebuilt_parts = dup_typed(p.rebuilt_parts, p.nrebuilt_parts as usize);
        }
        if !p.patched_pcontrib.is_null() {
            let n = p.npatched_pcontrib as usize;
            p.patched_pcontrib = dup_typed(p.patched_pcontrib, n);
            for j in 0..n {
                let pc = &mut *p.patched_pcontrib.add(j);
                if !pc.bytes.is_null() {
                    pc.bytes = dup_typed(pc.bytes, pc.len as usize);
                }
            }
        }
        if !p.patched_nodes.is_null() {
            p.patched_nodes = dup_typed(p.patched_nodes, l1c);
            for j in 0..l1c {
                let pn = &mut *p.patched_nodes.add(j);
                if !pn.block.is_null() {
                    pn.block = dup_typed(pn.block, pn.block_len as usize);
                }
            }
        }
    }
}

/// FFI entrypoint for `sift_plan_drops_ex`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_plan_drops_ex(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const crate::f2a_cube_ffi::abi::SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const c_void,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftKeyPlanC,
    sub_granules: *mut u64,
    job: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    pr.drop = ptr::null_mut();
    pr.dead_slices = ptr::null_mut();
    pr.ndrop = 0;
    pr.ndead = 0;
    if pr.old.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: gets current context and creates temporary repair context.
    let cx = unsafe { sift_host_current_mcxt() };
    let mut repair_cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates `repair_cx`.
    crate::try_status!(unsafe {
        sift_f2a_allocset_create(
            cx,
            c"scope refresh key repair".as_ptr(),
            &mut repair_cx,
            err,
        )
    });
    // SAFETY: switches into `repair_cx`.
    unsafe { sift_f2a_mcxt_switch(repair_cx) };
    let mut exact_grans = 0u64;
    let mut after_part_grans = 0u64;
    // SAFETY: plans key repair in `repair_cx`.
    let st = unsafe {
        sift_rs_f2a_plan_key_repair(
            old,
            spec,
            pm,
            dirty,
            src,
            retired,
            nretired,
            p,
            sub_granules,
            &mut exact_grans,
            &mut after_part_grans,
            err,
        )
    };
    // SAFETY: restores `cx`.
    unsafe { sift_f2a_mcxt_switch(cx) };
    if !st.is_ok() {
        // SAFETY: deletes `repair_cx`.
        unsafe { sift_f2a_mcxt_delete(repair_cx) };
        return st;
    }
    // SAFETY: spools kept tables and copies repair outputs into `cx`.
    let st = unsafe { sift_rs_f2a_refresh_kept_spool(job, p, err) };
    if st.is_ok() {
        // SAFETY: copies repair outputs into `cx`.
        unsafe { repair_outputs_keep(pr) };
    }
    // SAFETY: deletes `repair_cx`.
    unsafe { sift_f2a_mcxt_delete(repair_cx) };
    crate::try_status!(st);
    // SAFETY: trims `old` subchunk cache.
    crate::try_status!(unsafe { sift_rs_f2a_scope_meta_trim(old, err) });
    // SAFETY: `pr.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*pr.old).l1_first, (*pr.old).l1_count) };
    let mut cap = 0u32;
    for i in 0..l1_count {
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node `l1_first + i`.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut nd, err)
        });
        // SAFETY: `i < l1_count`.
        let is_dirty = unsafe { *pr.dirty_node.add(i as usize) };
        let mask = if !pr.dirty_refs.is_null() {
            // SAFETY: `i < l1_count`.
            unsafe { *pr.dirty_refs.add(i as usize) }
        } else {
            0
        };
        if !is_dirty && mask == 0 {
            continue;
        }
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut _nr = 0u32;
        // SAFETY: reads node refs.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut _nr, err)
        });
        let need = pr.ndrop + u32::from(nd.nrefs);
        if need > cap {
            cap = (cap * 2).max(need);
            // SAFETY: grows `pr.drop` and `pr.dead_slices`.
            unsafe {
                pr.drop =
                    repalloc_or_alloc(pr.drop.cast::<c_void>(), (cap as usize) * 4).cast::<u32>();
                pr.dead_slices =
                    repalloc_or_alloc(pr.dead_slices.cast::<c_void>(), (cap as usize) * 4)
                        .cast::<u32>();
            }
        }
        for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
            if !is_dirty && (mask & (1u64 << q)) == 0 {
                continue;
            }
            // SAFETY: `pr.ndrop < cap` and `pr.ndead <= pr.ndrop`.
            unsafe {
                *pr.drop.add(pr.ndrop as usize) = r.global_granule_idx;
                pr.ndrop += 1;
                if r.slice_id < SIFT_SCOPE_INLINE_SCAN {
                    *pr.dead_slices.add(pr.ndead as usize) = r.slice_id;
                    pr.ndead += 1;
                }
            }
        }
    }
    if pr.ndrop > 1 {
        // SAFETY: sorts `pr.drop` ascending.
        unsafe { core::slice::from_raw_parts_mut(pr.drop, pr.ndrop as usize).sort_unstable() };
    }
    if !job.is_null() {
        // SAFETY: accumulates optional SIFT_TESTING counters.
        unsafe {
            sift_f2a_rjob_add_stats(job, exact_grans, after_part_grans, u64::from(pr.ndrop), 0)
        };
    }
    SiftStatus::Ok
}

/* ---- 2-slot LRU read cursor for fresh section during refresh ---- */

struct SecCursor {
    base: SiftScopeSectionC,
    buf: [Vec<u8>; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
    buf_off: [u64; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
    buf_len: [u32; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
    lru: [u32; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
    clock: u32,
    buf_cap: u32,
    wrapped: bool,
}

impl SecCursor {
    fn new() -> Self {
        Self {
            base: crate::f2a_cube_ffi::empty_section(),
            buf: [Vec::new(), Vec::new()],
            buf_off: [0; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
            buf_len: [0; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
            lru: [0; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
            clock: 0,
            buf_cap: 0,
            wrapped: false,
        }
    }

    unsafe fn wrap(
        &mut self,
        sec: *mut SiftScopeSectionC,
        topk_blk_fn: *const c_void,
        cb: *const c_void,
    ) {
        // SAFETY: `sec` is valid.
        let sr = unsafe { &mut *sec };
        if !sr.p.is_null() || sr.read.is_null() || sr.read == topk_blk_fn || sr.len == 0 {
            return;
        }
        self.base = *sr;
        self.buf_cap = (BLCKSZ as u64).min(sr.len) as u32;
        for b in &mut self.buf {
            b.resize(self.buf_cap as usize, 0);
        }
        sr.off = 0;
        sr.read = cb;
        sr.arg = ptr::from_mut(self).cast::<c_void>();
        self.wrapped = true;
    }
}

/// Callback invoked by `SiftScopeSection.read` for `SecCursor`.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sec_cursor_read(
    arg: *mut c_void,
    mut off: u64,
    mut len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` points to `SecCursor`.
    let c = unsafe { &mut *arg.cast::<SecCursor>() };
    let mut out = dst.cast::<u8>();
    while len > 0 {
        let mut hit: Option<usize> = None;
        let mut victim = 0usize;
        for i in 0..SIFT_SCOPE_SPILL_SLOTS_DEFAULT {
            if c.buf_len[i] > 0
                && off >= c.buf_off[i]
                && off < c.buf_off[i] + u64::from(c.buf_len[i])
            {
                hit = Some(i);
                break;
            }
            if c.buf_len[i] == 0 || (c.buf_len[victim] > 0 && c.lru[i] < c.lru[victim]) {
                victim = i;
            }
        }
        let slot = match hit {
            Some(i) => i,
            None => {
                let avail = c.base.len.saturating_sub(off);
                let take = u64::from(c.buf_cap).min(avail) as u32;
                // SAFETY: fills victim slot from underlying section.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        ptr::from_ref(&c.base).cast::<c_void>(),
                        off,
                        u64::from(take),
                        c.buf[victim].as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
                c.buf_off[victim] = off;
                c.buf_len[victim] = take;
                victim
            }
        };
        c.clock = c.clock.wrapping_add(1);
        c.lru[slot] = c.clock;
        let avail = (c.buf_off[slot] + u64::from(c.buf_len[slot])) - off;
        let take = len.min(avail);
        let start = (off - c.buf_off[slot]) as usize;
        // SAFETY: copies slice to `out`.
        unsafe {
            ptr::copy_nonoverlapping(c.buf[slot].as_ptr().add(start), out, take as usize);
            out = out.add(take as usize);
        }
        off += take;
        len -= take;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_refresh_join_key_stream`.
///
/// # Safety
/// All required pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_refresh_join_key_stream(
    st: *mut SiftEmitStreamState,
    job: *const c_void,
    fresh: *const SiftScopeMetaC,
    plan: *const SiftKeyPlanC,
    o_ord: u32,
    froot: *const SiftScopeL2RootC,
    wide: bool,
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    emitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    // SAFETY: snapshots `job` pointers.
    let snap = unsafe {
        sift_f2a_rjob_get(job, snap.as_mut_ptr());
        snap.assume_init()
    };
    // SAFETY: `plan`, `snap.old`, `snap.sub` are valid.
    let (pl, oldr, sub_nkeys) = unsafe { (&*plan, &*snap.old, (*snap.sub).nkeys) };
    let old_meta = if pl.from_overlay {
        oldr.delta_overlay.cast::<SiftScopeMetaC>()
    } else {
        snap.old
    };
    let old_ord = if pl.from_overlay { pl.old_ord } else { o_ord };
    let src = [
        SiftJoinSrcC {
            meta: old_meta,
            root: pl.old,
            root_ord: old_ord,
            gidx_shift: 0,
            part_gidx_map: ptr::null(),
            npart_gidx_map: 0,
            slice_base: 0,
            dirty_node: pl.dirty_node,
            dirty_refs: pl.dirty_refs,
            patched_nodes: pl.patched_nodes,
            drop: pl.drop,
            ndrop: pl.ndrop,
            pad0: 0,
            taken: pl.taken,
            ntaken: pl.ntaken,
            pad1: 0,
            kept_cube: pl.kept_cube,
            kept_months: pl.kept_months,
            kept_days: pl.kept_days,
            kept_excl: pl.kept_excl,
        },
        {
            // SAFETY: all-zero `SiftJoinSrcC` is valid with key fields populated.
            let mut fsrc: SiftJoinSrcC = unsafe { core::mem::zeroed() };
            fsrc.meta = fresh;
            fsrc.root = froot;
            fsrc.root_ord = u32::MAX;
            fsrc
        },
    ];
    let mut depth = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP as usize];
    for r in 0..oldr.ntopk_rings {
        // SAFETY: computes ring depth.
        depth[r as usize] = unsafe { sift_f2a_scope_ring_depth(snap.spec_ptr, sub_nkeys, r) };
    }
    // SAFETY: joins key across `old_meta` and `fresh`.
    unsafe {
        sift_rs_f2a_join_key_stream(
            st,
            snap.spec_ptr,
            pl.key,
            src.as_ptr(),
            2,
            depth.as_ptr(),
            oldr.ntopk_rings,
            wide,
            false,
            ref_fn,
            ref_arg,
            emitted_out,
            err,
        )
    }
}

struct SliceRank {
    rank: *const u32,
    base: u32,
    live_old: u32,
}

/// Callback invoked during refresh to renumber L0 slice IDs.
///
/// # Safety
/// `arg` must point to a `SliceRank`.
pub unsafe extern "C" fn sift_rs_f2a_ranked_ref(
    arg: *mut c_void,
    mut rf: SiftScopeGranRefC,
) -> SiftScopeGranRefC {
    // SAFETY: `arg` points to `SliceRank`.
    let r = unsafe { &*arg.cast::<SliceRank>() };
    if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
        rf.slice_id = if rf.slice_id < r.base {
            // SAFETY: `rf.slice_id < r.base`.
            unsafe { *r.rank.add(rf.slice_id as usize) }
        } else {
            r.live_old + (rf.slice_id - r.base)
        };
    }
    rf
}

fn em_finish_pool(em: &mut SiftEmitC, pool: *const SiftScopePoolC, have_pool: bool, keep_dm: bool) {
    if have_pool {
        // SAFETY: `pool` is initialized.
        em.entity_month = unsafe { sift_scpool_section(pool) };
        if !keep_dm {
            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
        }
    } else {
        em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
    }
}

pub(crate) mod delta_journal;
pub(crate) mod run;
pub(crate) mod stream;

pub use run::*;
