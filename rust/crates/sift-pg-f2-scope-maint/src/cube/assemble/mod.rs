use crate::cube::abi::Section;
use crate::cube::abi::SectionRead;
use crate::cube::native_v3_read::ContribCursor;
use crate::cube::object::{node_at, root_at};
use crate::cube::ring_io::blocks::topk_blocks;
use crate::f2::cube::abi::{
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DICT64, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NATIVE_V3,
    SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_PART_ALIGNED, SIFT_TOPK_COMPACT_GRANS, SiftCubeKeyPlanC, SiftEmitC,
    SiftJoinSrcC, SiftPartContribWriterC, SiftRefreshJobSnapC, SiftRefreshSpecInfoC, SiftScopeDirtyC,
    SiftScopeGranMaskC, SiftScopeGranRangeC, SiftScopeGranRefC, SiftScopeL0SliceEntryC, SiftScopeL2RootC,
    SiftScopeMetaC, SiftScopePoolC, SiftScopeSectionC, SiftSliceSwapC, sift_f2a_allocset_create, sift_f2a_mcxt_delete,
    sift_f2a_mcxt_reset, sift_f2a_phase_visit_refresh, sift_f2a_rjob_add_stats, sift_f2a_rjob_get,
    sift_f2a_rjob_set_base_order, sift_f2a_rjob_spec_info, sift_f2a_rjob_subbuild, sift_f2a_scope_ring_depth,
};
use crate::f2::cube::assemble_em::{
    sift_rs_f2a_refresh_part_local_em, sift_rs_f2a_refresh_partial_em, sift_rs_f2a_refresh_try_patch,
};
use crate::f2::cube::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_opt, sift_rs_f2a_emit_stream_begin, sift_rs_f2a_emit_stream_finish,
};
use crate::f2::cube::ent_month_read::{EmMerge, em_has_unowned, em_merge_sections};
use crate::f2::cube::join::{RefMapper, sift_rs_f2a_join_key_stream, sift_rs_f2a_join_rec_copy_stream};
use crate::f2::cube::kept::{sift_refresh_pool_inline, sift_rs_f2a_refresh_kept_load, sift_rs_f2a_refresh_kept_spool};
use core::cell::RefCell;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn seek_fresh_key(
    fresh: &SiftScopeMetaC,
    fresh_ik: &mut u32,
    key: i64,
    fbuf: &mut SiftScopeL2RootC,
) -> Result<bool, sift_host::SiftError> {
    let nkeys = fresh.hdr.nkeys;
    while *fresh_ik < nkeys {
        *fbuf = root_at(fresh, *fresh_ik)?;
        if fbuf.scope_key >= key {
            return Ok(fbuf.scope_key == key);
        }
        *fresh_ik += 1;
    }
    Ok(false)
}
pub(super) struct PeekStep {
    pub(super) prev_cx: sift_pg_base::pg::PgMcxtGuard,
    pub(super) res: Result<(), sift_host::SiftError>,
    pub(super) take_left: bool,
}

pub(super) unsafe fn peek_merge_step(
    meta: Option<&SiftScopeMetaC>,
    idx: u32,
    buf: &mut SiftScopeL2RootC,
    ip: u32,
    snap: &SiftRefreshJobSnapC,
    key_cx: &HostMemCtx,
) -> Result<(bool, PeekStep), sift_host::SiftError> {
    unsafe {
        let current = meta.filter(|m| idx < m.hdr.nkeys);
        let has = current.is_some();
        if let Some(meta) = current {
            *buf = root_at(meta, idx)?;
        }
        let prev_cx = sift_pg_base::pg::PgMcxtGuard::switch(key_cx.as_ptr());
        let res = sift_pg_base::pg::check_interrupts();
        let take_left = ip >= snap.nplans
            || (has && {
                buf.scope_key < sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize)[ip as usize].key
            });
        Ok((has, PeekStep { prev_cx, res, take_left }))
    }
}
pub(crate) unsafe fn join_key_plain(
    dst: *mut SiftEmitStreamState,
    job: &crate::cube::abi::RustRefreshJob,
    fresh: &SiftScopeMetaC,
    kp: &SiftCubeKeyPlanC,
    old_ord: u32,
    fbuf: Option<&SiftScopeL2RootC>,
    wide: bool,
    allow_part_local: bool,
    emitted: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_refresh_join_key_stream(
            dst,
            job,
            fresh,
            kp,
            old_ord,
            fbuf.map_or(ptr::null(), ptr::from_ref),
            wide,
            allow_part_local,
            None,
            emitted,
        )
    }
}
pub(crate) unsafe fn merge_mpost_checked(
    old: &SiftScopeMetaC,
    fresh: &SiftScopeMetaC,
    job: *const crate::cube::abi::RustRefreshJob,
    mp_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    let mut mpok = false;
    let st = unsafe {
        crate::f2::cube::mpost_read::sift_rs_f2a_mpost_refresh_merge(old, fresh, job, mp_pool, out_sec, &mut mpok)
    };
    if st.is_ok() && !mpok {
        return Err(crate::err_of(
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: malformed member postings section",
        ));
    }
    st
}
pub(super) unsafe fn copy_key_and_pcontrib(
    dst: *mut SiftEmitStreamState,
    (src_meta, src_ord, src_root): (Option<&SiftScopeMetaC>, u32, &SiftScopeL2RootC),
    remap: Option<&RefMapper<'_>>,
    pcw: Option<(*mut SiftPartContribWriterC, u32, &mut ContribCursor<'_>)>,
) -> Result<(), sift_host::SiftError> {
    let src_meta = src_meta
        .ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope merge: missing source for copied key"))?;
    unsafe {
        sift_rs_f2a_join_rec_copy_stream(dst, src_meta, src_ord, src_root, remap)?;
        if let Some((w, out_ord, pcur)) = pcw {
            return crate::f2::cube::part_contrib::sift_rs_f2a_pcw_copy_key_filtered(
                w,
                out_ord,
                src_meta,
                src_root,
                src_ord,
                &[],
                Some(pcur),
                true,
            );
        }
        Ok(())
    }
}
use crate::f2::cube::object::{
    sift_rs_f2a_scope_l0_cube_off, sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_meta_close,
    sift_rs_f2a_scope_meta_ensure_topk, sift_rs_f2a_scope_meta_open_range, sift_rs_f2a_scope_meta_trim,
    sift_rs_f2a_scope_node_refs, sift_rs_f2a_scope_root_ordinal, sift_scope_null_filter_leaf,
};
use crate::f2::cube::opt_stream::sift_rs_f2a_opt_writers_seed;
use crate::f2::cube::pairmap::spm_key_ordinal_res;
use crate::f2::cube::part_contrib::{
    sift_rs_f2a_pcw_add_bytes, sift_rs_f2a_pcw_close, sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish,
    sift_rs_f2a_pcw_init_budget, sift_scope_parts_base_order,
};
use crate::f2::cube::pool::{
    pool_take, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_init, sift_rs_f2a_scpool_init_entries,
    sift_scpool_close, sift_scpool_section,
};
use crate::f2::cube::repair_plan::sift_rs_f2a_plan_key_repair;
use crate::f2::cube::row_delta::sift_scope_slice_swaps;
use crate::f2::cube::{palloc, palloc_huge, pfree, repalloc_or_alloc};
use crate::host::sift_host_current_mcxt;
use sift_abi::pg::BLCKSZ;
const SIFT_SCOPE_SPILL_SLOTS_DEFAULT: usize = 2;
#[inline]
pub(crate) fn shape_needs_pcontrib(sh: &crate::f2::cube::abi::SiftScopeShapeC) -> bool {
    sh.ndims > 0 || sh.nrollups > 0 || sh.ndsets > 0
}
pub(crate) unsafe fn scope_slice_at(
    m: &SiftScopeMetaC,
    i: u32,
    out: &mut SiftScopeL0SliceEntryC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = m;
        if i >= mr.hdr.nl0_slices {
            return Err(crate::err_of(
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: slice index out of range",
            ));
        }
        if !mr.slices.is_null() {
            *out = sift_pg_base::guard::opt_slice(mr.slices, (mr.hdr.nl0_slices) as usize)[i as usize];
            return Ok(());
        }
        let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
        mr.l0.get().read(mr.slices_off + u64::from(i) * esz).map(|v| *out = v)
    }
}
unsafe fn bytes_dup(src: *const u8, len: usize) -> *mut u8 {
    unsafe {
        sift_f2a_phase_visit_refresh(0);
        let dst = palloc(len.max(1), false);
        if len > 0 {
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst, len);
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
        let l1c = (&*p.old).l1_count as usize;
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
            let patched_pcontrib_s = sift_pg_base::guard::opt_slice_mut(p.patched_pcontrib, n);
            for j in 0..n {
                let pc = &mut patched_pcontrib_s[j];
                if !pc.bytes.is_null() {
                    pc.bytes = dup_typed(pc.bytes, pc.len as usize);
                }
            }
        }
        if !p.patched_nodes.is_null() {
            p.patched_nodes = dup_typed(p.patched_nodes, l1c);
            let patched_nodes_s = sift_pg_base::guard::opt_slice_mut(p.patched_nodes, l1c);
            for j in 0..l1c {
                let pn = &mut patched_nodes_s[j];
                if !pn.block.is_null() {
                    pn.block = dup_typed(pn.block, pn.block_len as usize);
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_plan_drops_ex(
    old: &SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const crate::f2::cube::abi::SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    retired: *const SiftScopeGranRangeC,
    nretired: u32,
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    job: *mut crate::cube::abi::RustRefreshJob,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &mut *p;
        pr.drop = ptr::null_mut();
        pr.dead_slices = ptr::null_mut();
        pr.ndrop = 0;
        pr.ndead = 0;
        if pr.old.is_null() {
            return Ok(());
        }
        let cx = sift_host_current_mcxt();
        let mut repair_cx = ptr::null_mut();
        sift_f2a_allocset_create(sift_pg_base::pg::context(cx), c"scope refresh key repair".as_ptr(), &mut repair_cx)?;
        let _repair_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(repair_cx);
        let (mut exact_grans, mut after_part_grans) = (0u64, 0u64);
        let st = sift_rs_f2a_plan_key_repair(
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
        );
        drop(_repair_mcxt);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(repair_cx);
            return st;
        }
        let st = sift_rs_f2a_refresh_kept_spool(job, p);
        if st.is_ok() {
            repair_outputs_keep(pr);
        }
        sift_f2a_mcxt_delete(repair_cx);
        st?;
        sift_rs_f2a_scope_meta_trim(old)?;
        let (l1_first, l1_count) = ((&*pr.old).l1_first, (&*pr.old).l1_count);
        let mut cap = 0u32;
        for i in 0..l1_count {
            let nd = node_at(old, l1_first + i)?;
            let (is_dirty, mask) = pr.node_dirt(i, l1_count);
            if !is_dirty && mask == 0 {
                continue;
            }
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            let mut _nr = 0u32;
            sift_rs_f2a_scope_node_refs(old, &nd, refs.as_mut_ptr(), &mut _nr)?;
            let need = pr.ndrop + u32::from(nd.nrefs);
            if need > cap {
                cap = (cap * 2).max(need);
                pr.drop = repalloc_or_alloc(pr.drop.cast(), (cap as usize) * 4).cast::<u32>();
                pr.dead_slices = repalloc_or_alloc(pr.dead_slices.cast(), (cap as usize) * 4).cast::<u32>();
            }
            for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                if !is_dirty && (mask & (1u64 << q)) == 0 {
                    continue;
                }
                pr.drop.add(pr.ndrop as usize).write(r.global_granule_idx);
                pr.ndrop += 1;
                if r.slice_id < SIFT_SCOPE_INLINE_SCAN {
                    pr.dead_slices.add(pr.ndead as usize).write(r.slice_id);
                    pr.ndead += 1;
                }
            }
        }
        if pr.ndrop > 1 {
            sift_pg_base::guard::opt_slice_mut(pr.drop, pr.ndrop as usize).sort_unstable();
        }
        if !job.is_null() {
            sift_f2a_rjob_add_stats(&mut *job, exact_grans, after_part_grans, u64::from(pr.ndrop), 0);
        }
        Ok(())
    }
}
#[derive(Default)]
struct CursorSlot {
    buf: Vec<u8>,
    off: u64,
    len: u64,
    used: u32,
}
/// A read cursor with two least-recently-used blocks over a section of the fresh object.
struct SecCursor<'a> {
    base: Section<'a>,
    slots: [CursorSlot; SIFT_SCOPE_SPILL_SLOTS_DEFAULT],
    clock: u32,
}
impl<'a> SecCursor<'a> {
    /// Reads `field` through a cursor when it is behind a reader without blocks of its own.
    fn over(field: &'a SiftScopeSectionC) -> Option<RefCell<Self>> {
        let base = field.get();
        if !base.is_stream() || base.is_empty() || topk_blocks(base).is_some() {
            return None;
        }
        let slots = core::array::from_fn(|_| CursorSlot {
            buf: vec![0; (BLCKSZ as u64).min(base.len()) as usize],
            ..CursorSlot::default()
        });
        Some(RefCell::new(Self { base, slots, clock: 0 }))
    }
    fn slot_at(&mut self, off: u64) -> Result<&mut CursorSlot, SiftError> {
        let holds = |s: &CursorSlot| off >= s.off && off < s.off + s.len;
        let at = match self.slots.iter().position(holds) {
            Some(hit) => hit,
            None => {
                let mut victim = 0;
                for i in 0..self.slots.len() {
                    let (s, v) = (&self.slots[i], &self.slots[victim]);
                    if s.len == 0 || (v.len > 0 && s.used < v.used) {
                        victim = i;
                    }
                }
                let slot = &mut self.slots[victim];
                let take = (slot.buf.len() as u64).min(self.base.len().saturating_sub(off));
                self.base.read_into(off, &mut slot.buf[..take as usize])?;
                (slot.off, slot.len) = (off, take);
                victim
            }
        };
        self.clock = self.clock.wrapping_add(1);
        self.slots[at].used = self.clock;
        Ok(&mut self.slots[at])
    }
}
impl SectionRead for SecCursor<'_> {
    fn read_at(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let slot = self.slot_at(off)?;
            let bytes = &slot.buf[(off - slot.off) as usize..slot.len as usize];
            let take = bytes.len().min(dst.len());
            let (head, tail) = dst.split_at_mut(take);
            head.copy_from_slice(&bytes[..take]);
            dst = tail;
            off += take as u64;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_refresh_join_key_stream(
    st: *mut SiftEmitStreamState,
    job: &crate::cube::abi::RustRefreshJob,
    fresh: &SiftScopeMetaC,
    plan: *const SiftCubeKeyPlanC,
    o_ord: u32,
    froot: *const SiftScopeL2RootC,
    wide: bool,
    allow_part_local: bool,
    remap: Option<&RefMapper<'_>>,
    emitted_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let snap = {
            sift_f2a_rjob_get(job, &raw mut snap);
            snap
        };
        let (pl, oldr, sub_nkeys) = (&*plan, &*snap.old, (&*snap.sub).nkeys);
        let old_meta = if pl.from_overlay { oldr.delta_overlay } else { snap.old };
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
                let fsrc = SiftJoinSrcC { meta: fresh, root: froot, root_ord: u32::MAX, ..Default::default() };
                fsrc
            },
        ];
        let mut depth = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP];
        for r in 0..oldr.ntopk_rings {
            depth[r as usize] = sift_f2a_scope_ring_depth(&*snap.spec_ptr, sub_nkeys, r);
        }
        sift_rs_f2a_join_key_stream(
            st,
            &*snap.spec_ptr,
            pl.key,
            src.as_ptr(),
            2,
            depth.as_ptr(),
            oldr.ntopk_rings,
            wide,
            false,
            allow_part_local,
            remap,
            emitted_out,
        )
    }
}
fn em_finish_pool(em: &mut SiftEmitC, pool: &mut SiftScopePoolC, have_pool: bool, keep_dm: bool) {
    if have_pool {
        unsafe { em.entity_month.set(sift_scpool_section(pool)) };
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
