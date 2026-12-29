use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::{
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DICT64,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L1_OFF64, SIFT_SMETA_NATIVE_V3, SIFT_SMETA_NULL_FILTERED,
    SIFT_SMETA_OFF64, SIFT_SMETA_PART_ALIGNED, SIFT_TOPK_COMPACT_GRANS, SiftCubeKeyPlanC,
    SiftEmitC, SiftF2aRjobSubbuildArgs, SiftJoinSrcC, SiftPartContribWriterC, SiftPcontribCursorC,
    SiftRefreshJobSnapC, SiftRefreshSpecInfoC, SiftScopeDirtyC, SiftScopeGranMaskC,
    SiftScopeGranRangeC, SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopePoolC, SiftScopeSectionC, SiftSliceSwapC,
    StringInfoDataC, sift_f2a_allocset_create, sift_f2a_bytes_read, sift_f2a_mcxt_delete,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_phase_visit_refresh,
    sift_f2a_ranked_ref_cb, sift_f2a_rjob_add_stats, sift_f2a_rjob_get,
    sift_f2a_rjob_set_base_order, sift_f2a_rjob_spec_info, sift_f2a_rjob_subbuild,
    sift_f2a_scope_node_at, sift_f2a_scope_ring_depth, sift_f2a_sec_cursor_cb,
    sift_f2a_topk_read_blocks_fn,
};
use crate::f2::cube::assemble_em::{
    SiftRsF2aRefreshPartLocalEmArgs, SiftRsF2aRefreshPartialEmArgs, SiftRsF2aRefreshTryPatchArgs,
    sift_rs_f2a_refresh_part_local_em, sift_rs_f2a_refresh_partial_em,
    sift_rs_f2a_refresh_try_patch,
};
use crate::f2::cube::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_opt, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish,
};
use crate::f2::cube::ent_month_read::{sift_rs_f2a_em_has_unowned, sift_rs_f2a_em_merge_sections};
use crate::f2::cube::join::{
    SiftRsF2aJoinKeyStreamArgs, sift_rs_f2a_join_key_stream, sift_rs_f2a_join_rec_copy_stream,
};
use crate::f2::cube::kept::{
    sift_refresh_pool_inline, sift_rs_f2a_refresh_kept_load, sift_rs_f2a_refresh_kept_spool,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn seek_fresh_key_st(
    fresh: *const SiftScopeMetaC,
    fresh_ik: &mut u32,
    key: i64,
    fbuf: &mut SiftScopeL2RootC,
    status: &mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    match unsafe { seek_fresh_key(fresh, fresh_ik, key, fbuf, err) } {
        Ok(v) => v,
        Err(st) => {
            *status = st;
            false
        }
    }
}
pub(crate) unsafe fn seek_fresh_key(
    fresh: *const SiftScopeMetaC,
    fresh_ik: &mut u32,
    key: i64,
    fbuf: &mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let nkeys = (*fresh).hdr.nkeys;
        while *fresh_ik < nkeys {
            crate::check_status(scope_root_at(fresh, *fresh_ik, fbuf, err))?;
            if fbuf.scope_key >= key {
                return Ok(fbuf.scope_key == key);
            }
            *fresh_ik += 1;
        }
        Ok(false)
    }
}
pub(super) struct PeekStep {
    pub(super) prev_cx: *mut HostMemCtx,
    pub(super) st: SiftStatus,
    pub(super) take_left: bool,
}
pub(super) struct PeekMergeStepArgs {
    pub(super) key_cx: *mut HostMemCtx,
    pub(super) err: *mut SiftErrBuf,
}
impl PeekMergeStepArgs {
    #[inline(always)]
    pub(super) fn new(key_cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> Self {
        Self { key_cx, err }
    }
}

pub(super) unsafe fn peek_merge_step(
    meta: *const SiftScopeMetaC,
    idx: u32,
    nkeys: u32,
    buf: &mut SiftScopeL2RootC,
    ip: u32,
    snap: &SiftRefreshJobSnapC,
    PeekMergeStepArgs { key_cx, err }: PeekMergeStepArgs,
) -> Result<(bool, PeekStep), SiftStatus> {
    unsafe {
        let has = idx < nkeys;
        if has {
            crate::check_status(scope_root_at(meta, idx, buf, err))?;
        }
        let prev_cx = sift_f2a_mcxt_switch(key_cx);
        let st = sift_host_check_interrupts(err);
        let take_left =
            ip >= snap.nplans || (has && { buf.scope_key < (*snap.plans.add(ip as usize)).key });
        Ok((
            has,
            PeekStep {
                prev_cx,
                st,
                take_left,
            },
        ))
    }
}
pub(crate) struct JoinKeyPlainArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) dst: *mut SiftEmitStreamState,
    pub(crate) job: &'a0 crate::cube::abi::RustRefreshJob,
    pub(crate) fresh: *const SiftScopeMetaC,
    pub(crate) kp: &'a1 SiftCubeKeyPlanC,
    pub(crate) old_ord: u32,
    pub(crate) fbuf: Option<&'a2 SiftScopeL2RootC>,
    pub(crate) wide: bool,
    pub(crate) allow_part_local: bool,
    pub(crate) emitted: &'a3 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn join_key_plain(
    JoinKeyPlainArgs {
        dst,
        job,
        fresh,
        kp,
        old_ord,
        fbuf,
        wide,
        allow_part_local,
        emitted,
        err,
    }: JoinKeyPlainArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_refresh_join_key_stream(SiftRsF2aRefreshJoinKeyStreamArgs {
            st: dst,
            job,
            fresh,
            plan: kp,
            o_ord: old_ord,
            froot: fbuf.map_or(ptr::null(), ptr::from_ref),
            wide,
            allow_part_local,
            ref_fn: ptr::null(),
            ref_arg: ptr::null_mut(),
            emitted_out: emitted,
            err,
        })
    }
}
pub(crate) unsafe fn merge_mpost_checked(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const crate::cube::abi::RustRefreshJob,
    mp_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: &mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mpok = false;
    let st = unsafe {
        crate::f2::cube::mpost_read::sift_rs_f2a_mpost_refresh_merge(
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
    unsafe {
        let (ref_fn, ref_arg) = ref_cb.unwrap_or((ptr::null(), ptr::null_mut()));
        crate::try_status!(sift_rs_f2a_join_rec_copy_stream(
            dst, src_meta, src_ord, src_root, ref_fn, ref_arg, err
        ));
        if let Some((w, out_ord, pcur)) = pcw {
            return crate::f2::cube::part_contrib::sift_rs_f2a_pcw_copy_key_filtered(
                crate::f2::cube::part_contrib::SiftRsF2aPcwCopyKeyFilteredArgs {
                    w,
                    dst_ord: out_ord,
                    src: src_meta,
                    src_root,
                    src_ord,
                    skip_parts: ptr::null(),
                    nskip: 0,
                    cur: pcur,
                    skip_single_part: true,
                    err,
                },
            );
        }
        SiftStatus::Ok
    }
}
use crate::f2::cube::merge::scope_root_at;
use crate::f2::cube::object::{
    sift_rs_f2a_scope_l0_cube_off, sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_close,
    sift_rs_f2a_scope_meta_ensure_topk, sift_rs_f2a_scope_meta_open_range,
    sift_rs_f2a_scope_meta_trim, sift_rs_f2a_scope_node_refs, sift_rs_f2a_scope_root_ordinal,
    sift_scope_null_filter_leaf,
};
use crate::f2::cube::opt_stream::sift_rs_f2a_opt_writers_seed;
use crate::f2::cube::pairmap::spm_key_ordinal_res;
use crate::f2::cube::part_contrib::{
    SiftRsF2aPcwCopyKeyFilteredArgs, sift_rs_f2a_pcontrib_cursor_init, sift_rs_f2a_pcw_add_bytes,
    sift_rs_f2a_pcw_close, sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish,
    sift_rs_f2a_pcw_init_budget, sift_scope_parts_base_order,
};
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_borrow,
    sift_rs_f2a_scpool_init, sift_rs_f2a_scpool_init_entries, sift_scpool_close,
    sift_scpool_section,
};
use crate::f2::cube::repair_plan::{SiftRsF2aPlanKeyRepairArgs, sift_rs_f2a_plan_key_repair};
use crate::f2::cube::row_delta::sift_scope_slice_swaps;
use crate::f2::cube::{palloc, palloc_huge, pfree, repalloc_or_alloc, set_err, set_err_hint};
use crate::host::sift_host_current_mcxt;
use sift_abi::pg::BLCKSZ;
const SIFT_SCOPE_SPILL_SLOTS_DEFAULT: usize = 2;
#[inline]
pub(crate) fn shape_needs_pcontrib(sh: &crate::f2::cube::abi::SiftScopeShapeC) -> bool {
    sh.ndims > 0 || sh.nrollups > 0 || sh.ndsets > 0
}
pub(crate) unsafe fn scope_slice_at(
    m: *const SiftScopeMetaC,
    i: u32,
    out: &mut SiftScopeL0SliceEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mr = &*m;
        if i >= mr.hdr.nl0_slices {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: slice index out of range",
            );
        }
        if !mr.slices.is_null() {
            *out = *mr.slices.add(i as usize);
            return SiftStatus::Ok;
        }
        let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
        crate::f2::cube::read_pod_into(
            ptr::from_ref(&mr.l0),
            mr.slices_off + u64::from(i) * esz,
            out,
            err,
        )
    }
}
unsafe fn bytes_dup(src: *const u8, len: usize) -> *mut u8 {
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
    unsafe { bytes_dup(src.cast(), n * size_of::<T>()).cast::<T>() }
}
fn repair_outputs_keep(p: &mut SiftCubeKeyPlanC) {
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
pub(crate) struct SiftRsF2aPlanDropsExArgs<'a0> {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) pm: *const crate::f2::cube::abi::SiftScopePairMapC,
    pub(crate) dirty: *const SiftScopeDirtyC,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) retired: *const SiftScopeGranRangeC,
    pub(crate) nretired: u32,
    pub(crate) p: *mut SiftCubeKeyPlanC,
    pub(crate) sub_granules: *mut u64,
    pub(crate) job: *mut crate::cube::abi::RustRefreshJob,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_plan_drops_ex(
    SiftRsF2aPlanDropsExArgs {
        old,
        spec,
        pm,
        dirty,
        src,
        retired,
        nretired,
        p,
        sub_granules,
        job,
        err,
    }: SiftRsF2aPlanDropsExArgs<'_>,
) -> SiftStatus {
    unsafe {
        let pr = &mut *p;
        pr.drop = ptr::null_mut();
        pr.dead_slices = ptr::null_mut();
        pr.ndrop = 0;
        pr.ndead = 0;
        if pr.old.is_null() {
            return SiftStatus::Ok;
        }
        let cx = sift_host_current_mcxt();
        let mut repair_cx = ptr::null_mut();
        crate::try_status!(sift_f2a_allocset_create(
            cx,
            c"scope refresh key repair".as_ptr(),
            &mut repair_cx,
            err,
        ));
        sift_f2a_mcxt_switch(repair_cx);
        let (mut exact_grans, mut after_part_grans) = (0u64, 0u64);
        let st = sift_rs_f2a_plan_key_repair(SiftRsF2aPlanKeyRepairArgs {
            old,
            spec,
            pm,
            dirty,
            src,
            retired,
            nretired,
            p,
            sub_granules,
            exact_grans_out: &mut exact_grans,
            after_part_grans_out: &mut after_part_grans,
            err,
        });
        sift_f2a_mcxt_switch(cx);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(repair_cx);
            return st;
        }
        let st = sift_rs_f2a_refresh_kept_spool(job, p, err);
        if st.is_ok() {
            repair_outputs_keep(pr);
        }
        sift_f2a_mcxt_delete(repair_cx);
        crate::try_status!(st);
        crate::try_status!(sift_rs_f2a_scope_meta_trim(old, err));
        let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
        let mut cap = 0u32;
        for i in 0..l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            crate::try_status!(sift_f2a_scope_node_at(old, l1_first + i, &mut nd, err));
            let is_dirty = *pr.dirty_node.add(i as usize);
            let mask = if !pr.dirty_refs.is_null() {
                *pr.dirty_refs.add(i as usize)
            } else {
                0
            };
            if !is_dirty && mask == 0 {
                continue;
            }
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut _nr = 0u32;
            crate::try_status!(sift_rs_f2a_scope_node_refs(
                old,
                &nd,
                refs.as_mut_ptr(),
                &mut _nr,
                err
            ));
            let need = pr.ndrop + u32::from(nd.nrefs);
            if need > cap {
                cap = (cap * 2).max(need);
                pr.drop = repalloc_or_alloc(pr.drop.cast(), (cap as usize) * 4).cast::<u32>();
                pr.dead_slices =
                    repalloc_or_alloc(pr.dead_slices.cast(), (cap as usize) * 4).cast::<u32>();
            }
            for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                if !is_dirty && (mask & (1u64 << q)) == 0 {
                    continue;
                }
                *pr.drop.add(pr.ndrop as usize) = r.global_granule_idx;
                pr.ndrop += 1;
                if r.slice_id < SIFT_SCOPE_INLINE_SCAN {
                    *pr.dead_slices.add(pr.ndead as usize) = r.slice_id;
                    pr.ndead += 1;
                }
            }
        }
        if pr.ndrop > 1 {
            core::slice::from_raw_parts_mut(pr.drop, pr.ndrop as usize).sort_unstable();
        }
        if !job.is_null() {
            sift_f2a_rjob_add_stats(
                &mut *job,
                exact_grans,
                after_part_grans,
                u64::from(pr.ndrop),
                0,
            );
        }
        SiftStatus::Ok
    }
}
/* ---- 2-slot LRU read cursor for fresh section during refresh ---- */
pub(crate) struct SecCursor {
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
            base: crate::f2::cube::empty_section(),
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
        sr.arg = ptr::from_mut(self).cast();
        self.wrapped = true;
    }
}
pub(crate) unsafe fn sift_rs_f2a_sec_cursor_read(
    arg: *mut SecCursor,
    mut off: u64,
    mut len: u64,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = &mut *arg;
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
                    crate::try_status!(sift_f2a_bytes_read(
                        ptr::from_ref(&c.base),
                        off,
                        u64::from(take),
                        c.buf[victim].as_mut_ptr().cast(),
                        err,
                    ));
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
            ptr::copy_nonoverlapping(c.buf[slot].as_ptr().add(start), out, take as usize);
            out = out.add(take as usize);
            off += take;
            len -= take;
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftRsF2aRefreshJoinKeyStreamArgs<'a0, 'a1> {
    pub(crate) st: *mut SiftEmitStreamState,
    pub(crate) job: &'a0 crate::cube::abi::RustRefreshJob,
    pub(crate) fresh: *const SiftScopeMetaC,
    pub(crate) plan: *const SiftCubeKeyPlanC,
    pub(crate) o_ord: u32,
    pub(crate) froot: *const SiftScopeL2RootC,
    pub(crate) wide: bool,
    pub(crate) allow_part_local: bool,
    pub(crate) ref_fn: *const c_void,
    pub(crate) ref_arg: *mut c_void,
    pub(crate) emitted_out: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_refresh_join_key_stream(
    SiftRsF2aRefreshJoinKeyStreamArgs {
        st,
        job,
        fresh,
        plan,
        o_ord,
        froot,
        wide,
        allow_part_local,
        ref_fn,
        ref_arg,
        emitted_out,
        err,
    }: SiftRsF2aRefreshJoinKeyStreamArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let snap = {
            sift_f2a_rjob_get(job, &raw mut snap);
            snap
        };
        let (pl, oldr, sub_nkeys) = (&*plan, &*snap.old, (*snap.sub).nkeys);
        let old_meta = if pl.from_overlay {
            oldr.delta_overlay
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
                let mut fsrc = SiftJoinSrcC::default();
                fsrc.meta = fresh;
                fsrc.root = froot;
                fsrc.root_ord = u32::MAX;
                fsrc
            },
        ];
        let mut depth = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP];
        for r in 0..oldr.ntopk_rings {
            depth[r as usize] = sift_f2a_scope_ring_depth(&*snap.spec_ptr, sub_nkeys, r);
        }
        sift_rs_f2a_join_key_stream(SiftRsF2aJoinKeyStreamArgs {
            st,
            spec: &*snap.spec_ptr,
            key: pl.key,
            src_ptr: src.as_ptr(),
            nsrc: 2,
            depth: depth.as_ptr(),
            nrings: oldr.ntopk_rings,
            wide,
            coalesce_nodes: false,
            allow_part_local,
            ref_fn,
            ref_arg,
            emitted_out,
            err,
        })
    }
}
pub(crate) struct SliceRank {
    rank: *const u32,
    base: u32,
    live_old: u32,
}
pub(crate) unsafe fn sift_rs_f2a_ranked_ref(
    arg: *mut SliceRank,
    mut rf: SiftScopeGranRefC,
) -> SiftScopeGranRefC {
    unsafe {
        let r = &*arg;
        if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
            rf.slice_id = if rf.slice_id < r.base {
                *r.rank.add(rf.slice_id as usize)
            } else {
                r.live_old + (rf.slice_id - r.base)
            };
        }
        rf
    }
}
fn em_finish_pool(em: &mut SiftEmitC, pool: *const SiftScopePoolC, have_pool: bool, keep_dm: bool) {
    if have_pool {
        em.entity_month = unsafe { sift_scpool_section(pool) };
        if !keep_dm {
            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
        }
    } else {
        em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
    }
}
pub(crate) mod delta_journal;
pub mod run;
pub(crate) mod stream;
pub use run::*;
