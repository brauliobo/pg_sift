//! Rust-owned bulk-delete, validation heap-probe orchestration, and CIC validation

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{GranuleScanRunC, PendDelRecC, ProbeDeadHitC};
use sift_host::SiftError;

use crate::f2::manifest::mf_rt_aux::read_parts_bounded_inner;
use crate::f2::manifest::mf_rt_read::read_range_guarded;
use crate::f2::storage::abi::base::{CGranuleDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::base::read::sift_r3_part_read_section;
use crate::f2::storage::part::base::sift_part_section;
use crate::f2::storage::root::dml::dml_prims::sift_f2s3_wr_apply_del_bulk_try;
use crate::f2::storage::root::dml::heap_probe::HeapVisibilityProbe;
use crate::f2::storage::root::dml::write::{
    sift_f2s3_vac_stat_bump_rs, sift_f2s3_write_apply_probe_hits_rs,
    sift_f2s3_write_plan_gran_runs_rs, sift_f2s3_write_should_probe_part_rs,
};

use crate::f2::storage::root::tail::prims::sift_f2s3_chk_mcxt_switch;
use crate::guard::{host_try, run_ffi};

use crate::abi::consts::{SEC_TID_HASH, SEC_TID_INDEX};

pub(super) use crate::host::CIndexBulkDeleteResult;

#[repr(C)]
struct WrApplyCtx {
    rel: *mut c_void,
    spec: *const c_void,
    stats: *mut c_void,
    slots: Vec<CSiftPartitionEntry>,
}

unsafe extern "C" fn wr_apply_probe_cb(arg: *mut c_void, hits: *const ProbeDeadHitC, nhits: c_int) {
    unsafe {
        let ctx = &*arg.cast::<WrApplyCtx>();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2s3_write_apply_probe_hits_rs(
            ctx.rel,
            ctx.spec,
            ctx.stats,
            ctx.slots.as_ptr(),
            ctx.slots.len() as c_int,
            hits,
            nhits,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            crate::f2::storage::abi::sift_pg_raise_status(ctx.rel, st, &eb);
        }
    }
}

struct WrDeadBuf {
    recs: Vec<PendDelRecC>,
    probe_tids: Vec<u64>,
    max: usize,
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    spec: *const c_void,
    stats: *mut CIndexBulkDeleteResult,
    use_probe: bool,
    part_slot: u16,
    folded: bool,
}

impl WrDeadBuf {
    unsafe fn drain_pending(
        &mut self,
        probe: Option<&mut HeapVisibilityProbe>,
    ) -> Result<(), SiftError> {
        if let Some(pr) = probe {
            for tid in self.probe_tids.drain(..) {
                unsafe { pr.add(tid, self.part_slot)? };
            }
        } else {
            self.probe_tids.clear();
        }
        if self.recs.len() >= self.max {
            unsafe { self.flush()? };
        }
        Ok(())
    }

    unsafe fn flush(&mut self) -> Result<(), SiftError> {
        if self.recs.is_empty() {
            return Ok(());
        }
        let n = self.recs.len() as c_int;
        let fold = !self.use_probe;
        if fold {
            let mut out_n = 0;
            host_try(|eb| unsafe {
                crate::f2::storage::l0::del_ops::sift_r3_del_bulk_try(
                    self.rel,
                    (*self.entry).part_id,
                    (*self.entry).key_lo.as_ptr(),
                    ptr::null(),
                    self.recs.as_ptr().cast(),
                    n,
                    true,
                    self.spec,
                    &mut out_n,
                    eb,
                )
            })?;
            unsafe {
                (*self.stats).tuples_removed += f64::from(n);
                (*self.stats).num_index_tuples -= f64::from(n);
            }
            self.folded = true;
        } else {
            host_try(|eb| unsafe {
                sift_f2s3_wr_apply_del_bulk_try(
                    self.rel,
                    self.spec,
                    self.stats.cast(),
                    self.entry,
                    self.recs.as_ptr(),
                    n,
                    eb,
                )
            })?;
        }
        self.recs.clear();
        Ok(())
    }
}

unsafe extern "C" fn wr_record_dead_cb(arg: *mut c_void, rec: PendDelRecC) {
    unsafe {
        let d = &mut *arg.cast::<WrDeadBuf>();
        d.recs.push(rec);
    }
}

unsafe fn wr_check_tids_cb(
    cb: *const c_void,
    cb_state: *mut c_void,
    tids: &[u64],
    dead: &mut WrDeadBuf,
    probe_part: bool,
) -> Result<(), SiftError> {
    if tids.is_empty() {
        return Ok(());
    }
    if cb.is_null() {
        if probe_part {
            dead.probe_tids.extend_from_slice(tids);
        }
        return Ok(());
    }
    let mut is_dead = vec![0u8; tids.len()];

    unsafe {
        host_try(|eb| {
            f2e_vac_dead(
                cb.cast_mut(),
                cb_state,
                tids.as_ptr(),
                is_dead.as_mut_ptr(),
                tids.len(),
                eb,
            )
        })
    }?;
    for (&tid, &d) in tids.iter().zip(is_dead.iter()) {
        if d != 0 {
            dead.recs.push(PendDelRecC {
                tid,
                xmax: 0,
                cmax: 0,
            });
        } else if probe_part {
            dead.probe_tids.push(tid);
        }
    }
    Ok(())
}

struct ProbeEnvGuard {
    part_cx: *mut c_void,
    p_cx: *mut c_void,
    vm_ptr: *mut c_void,
    sparse_tids: *mut u64,
    dead_max: usize,
    probe: Option<HeapVisibilityProbe>,
    old_cx: *mut c_void,
}

impl Drop for ProbeEnvGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.old_cx.is_null() {
                sift_f2s3_chk_mcxt_switch(self.old_cx);
            }
            if let Some(p) = self.probe.take() {
                p.end();
            }

            f2e_vac_release(
                self.part_cx,
                self.p_cx,
                self.vm_ptr,
                self.sparse_tids,
                self.dead_max * size_of::<PendDelRecC>(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn wr_probe_index_parts_rs(
    rel: *mut c_void,
    heap: *mut c_void,
    stats_raw: *mut c_void,
    cb: *const c_void,
    cb_state: *mut c_void,
    validate: bool,
    probe_all: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let stats = stats_raw.cast::<CIndexBulkDeleteResult>();
            let use_probe = validate || cb.is_null();
            let mut spec = ptr::null_mut();
            let mut part_cx = ptr::null_mut();
            let mut p_cx = ptr::null_mut();
            let mut vm_ptr = ptr::null_mut();
            let mut dead_max = 0;
            let mut batch_granules = 0;
            let mut sparse_out = false;
            let mut tids_out = ptr::null_mut();
            let mut ntids = 0;
            host_try(|eb| {
                f2e_vac_prepare(
                    rel,
                    heap,
                    cb.cast_mut(),
                    cb_state,
                    validate,
                    use_probe,
                    &mut spec,
                    &mut part_cx,
                    &mut p_cx,
                    &mut vm_ptr,
                    &mut dead_max,
                    &mut batch_granules,
                    &mut sparse_out,
                    &mut tids_out,
                    &mut ntids,
                    eb,
                )
            })?;

            let bg = batch_granules;
            let use_sparse = sparse_out;
            let sparse_tids = tids_out;
            let sparse_ntids = ntids;

            let mut env = ProbeEnvGuard {
                part_cx,
                p_cx,
                vm_ptr,
                sparse_tids,
                dead_max,
                probe: None,
                old_cx: ptr::null_mut(),
            };
            let mut apply_ctx = Box::new(WrApplyCtx {
                rel,
                spec,
                stats: stats_raw,
                slots: Vec::new(),
            });
            if use_probe {
                env.probe = Some(HeapVisibilityProbe::new(
                    heap,
                    !probe_all,
                    wr_apply_probe_cb,
                    (&raw mut *apply_ctx).cast(),
                )?);
            }
            let dirty_vm = if !cb.is_null() {
                vm_ptr
            } else {
                env.probe.as_ref().map_or(ptr::null(), |p| p.vm_ptr_const())
            };

            let mr = read_range_guarded(
                rel,
                ptr::null(),
                ptr::null(),
                false,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            let mut scanned = 0u64;
            let nents = mr.n.max(0) as usize;
            for i in 0..nents {
                let e = mr.entries.add(i).cast::<CSiftPartitionEntry>();
                let prev_cx = sift_f2s3_chk_mcxt_switch(p_cx);
                env.old_cx = prev_cx;

                let mut rm = ptr::null_mut();
                host_try(|eb| {
                    crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try(eb)
                })?;
                host_try(|eb| f2e_vac_remap(rel, e.cast(), mr.version, &mut rm, eb))?;

                let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
                crate::f2::manifest::mf_rt_tail::part_tail_read_inner(rel, &*e.cast(), &mut tv)?;
                let l0_head = tv.l0_head;
                let pd_head = tv.pd_head;

                let mut part_slot = 0u16;
                if use_probe {
                    if apply_ctx.slots.len() >= usize::from(u16::MAX) {
                        sift_f2s3_chk_mcxt_switch(prev_cx);
                        env.old_cx = ptr::null_mut();
                        if let Some(pr) = env.probe.as_mut() {
                            pr.flush()?;
                        }
                        apply_ctx.slots.clear();
                        env.old_cx = sift_f2s3_chk_mcxt_switch(p_cx);
                    }
                    part_slot = apply_ctx.slots.len() as u16;
                    apply_ctx.slots.push(*e);
                }

                let mut dead = WrDeadBuf {
                    recs: Vec::new(),
                    probe_tids: Vec::new(),
                    max: dead_max,
                    rel,
                    entry: e,
                    spec,
                    stats,
                    use_probe,
                    part_slot,
                    folded: false,
                };

                if l0_head != INVALID_BLOCK_NUMBER {
                    let probe_l0 = use_probe && probe_all;
                    let n = if cb.is_null() && !probe_l0 {
                        let mut nr = 0u64;
                        host_try(|eb| {
                            crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_rows(
                                rel,
                                (*e).part_id,
                                l0_head,
                                &mut nr,
                                eb,
                            )
                        })?;
                        nr
                    } else {
                        let mut is_href = false;
                        host_try(|eb| {
                            crate::f2::storage::l0::ops::href_fetch::sift_r3_l0_slab_is_href(
                                rel,
                                (*e).part_id,
                                l0_head,
                                &mut is_href,
                                eb,
                            )
                        })?;
                        let mut tids: Vec<u64> = Vec::new();
                        if is_href {
                            let mut hn = 0u32;
                            let mut refs = ptr::null_mut();
                            host_try(|eb| {
                                crate::f2::storage::l0::ops::href_fetch::sift_r3_l0_href_refs(
                                    rel,
                                    (*e).part_id,
                                    l0_head,
                                    &mut hn,
                                    &mut refs,
                                    eb,
                                )
                            })?;
                            tids.reserve(hn as usize);
                            for k in 0..(hn as usize) {
                                let ct = (*refs.add(k)).ctid;
                                let blk = (u32::from(ct.bi_hi) << 16) | u32::from(ct.bi_lo);
                                tids.push((u64::from(blk) << 16) | u64::from(ct.ip_posid));
                            }
                            if !refs.is_null() {
                                pg_free(refs.cast());
                            }
                        } else {
                            let mut rb = ptr::null_mut();
                            host_try(|eb| {
                                crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named(
                                    spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, eb,
                                )
                            })?;
                            struct RbDrop(*mut crate::f2::storage::l0::rowbuf::CRowBuf);
                            impl Drop for RbDrop {
                                fn drop(&mut self) {
                                    if !self.0.is_null() {
                                        unsafe {
                                            crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free(self.0)
                                        };
                                    }
                                }
                            }
                            let rbg = RbDrop(rb);
                            let mut ok_rd = false;
                            host_try(|eb| {
                                crate::f2::storage::l0::ops::slab::append::sift_r3_l0_slab_read_full(
                                    rel,
                                    (*e).part_id,
                                    l0_head,
                                    rbg.0.cast(),
                                    spec,
                                    ptr::null_mut(),
                                    0,
                                    ptr::null(),
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    &mut ok_rd,
                                    eb,
                                )
                            })?;
                            let nr = (*rbg.0).n.max(0) as usize;
                            tids.extend_from_slice(core::slice::from_raw_parts((*rbg.0).tid, nr));
                        }
                        wr_check_tids_cb(cb, cb_state, &tids, &mut dead, probe_l0)?;
                        dead.drain_pending(env.probe.as_mut())?;
                        tids.len() as u64
                    };
                    if !cb.is_null() || probe_all {
                        sift_f2s3_vac_stat_bump_rs(6, n);
                    }
                    if validate {
                        scanned += n;

                        f2e_vac_progress(scanned);
                    }
                    (*stats).num_index_tuples += n as f64;
                }

                let mut np: c_int = 0;
                let parts = read_parts_bounded_inner(
                    rel,
                    e.cast(),
                    &mut np,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                for p_idx in 0..(np.max(0) as usize) {
                    let d = parts.add(p_idx).cast::<CSiftPartDesc>();
                    sift_f2s3_chk_mcxt_switch(part_cx);
                    let live = wr_offer_part_rs(
                        rel,
                        e,
                        d,
                        cb,
                        cb_state,
                        &mut dead,
                        env.probe.as_mut(),
                        dirty_vm,
                        rm,
                        sparse_tids,
                        sparse_ntids,
                        use_sparse,
                        probe_all,
                        bg,
                    )?;
                    if validate {
                        scanned += live;

                        f2e_vac_progress(scanned);
                    }
                    (*stats).num_index_tuples += live as f64;
                    sift_f2s3_chk_mcxt_switch(p_cx);
                    pg_mcxt_reset(part_cx);
                }

                dead.flush()?;
                if !dead.folded && !use_probe && pd_head != INVALID_BLOCK_NUMBER {
                    let mut out_n = 0;
                    host_try(|eb| {
                        crate::f2::storage::l0::del_ops::sift_r3_del_bulk_try(
                            rel,
                            (*e).part_id,
                            (*e).key_lo.as_ptr(),
                            ptr::null(),
                            ptr::null(),
                            0,
                            true,
                            spec,
                            &mut out_n,
                            eb,
                        )
                    })?;
                }
                sift_f2s3_chk_mcxt_switch(prev_cx);
                env.old_cx = ptr::null_mut();
                pg_mcxt_reset(p_cx);
            }
            if let Some(pr) = env.probe.as_mut() {
                pr.flush()?;
            }
            if !mr.entries.is_null() {
                pg_free(mr.entries.cast());
            }
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn wr_offer_part_rs(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    cb: *const c_void,
    cb_state: *mut c_void,
    dead: &mut WrDeadBuf,
    mut probe: Option<&mut HeapVisibilityProbe>,
    dirty_vm: *const c_void,
    rm: *mut c_void,
    sparse_tids: *const u64,
    sparse_ntids: c_int,
    use_sparse: bool,
    probe_all: bool,
    batch_granules: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let probe_part =
            sift_f2s3_write_should_probe_part_rs(dead.use_probe, probe_all, (*d).level, (*d).flags);
        host_try(|eb| crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try(eb))?;
        let vm_all_dirty = dirty_vm.is_null()
            || (*dirty_vm.cast::<crate::f2::storage::compact::vacuum_vm::CVmDirtySet>()).all_dirty;
        if (*d).tid_max != 0
            && !crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_overlaps(
                dirty_vm.cast(),
                ((*d).tid_min >> 16) as u32,
                ((*d).tid_max >> 16) as u32,
            )
            && !crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_part_in_dirty(
                rm.cast(),
                (*d).part_gen,
                dirty_vm,
            )
        {
            sift_f2s3_vac_stat_bump_rs(0, 1);
            return Ok((*d).nrows.saturating_sub((*d).ndead));
        }
        let mut part: *mut CSiftPart = ptr::null_mut();
        let mut dir: *mut CGranuleDesc = ptr::null_mut();
        let mut masks: *mut c_void = ptr::null_mut();
        let (mut c0, mut c1) = (0, 0);
        if use_sparse {
            if !rm.is_null() {
                let mut part_out = ptr::null_mut();
                let mut dir_out = ptr::null_mut();
                let mut masks_out = ptr::null_mut();
                host_try(|eb| {
                    f2e_vac_sparse(
                        rel,
                        e.cast_mut().cast(),
                        d.cast_mut().cast(),
                        rm,
                        sparse_tids,
                        sparse_ntids,
                        wr_record_dead_cb,
                        (dead as *mut WrDeadBuf).cast(),
                        &mut part_out,
                        &mut dir_out,
                        &mut masks_out,
                        eb,
                    )
                })?;
                dead.drain_pending(probe.as_deref_mut())?;
                part = part_out.cast();
                dir = dir_out.cast();
                masks = masks_out;
            }
            if (*d).tid_max != 0 {
                crate::f2::manifest::col_vac_sparse::sift_vac_sparse_range(
                    sparse_tids,
                    sparse_ntids,
                    (*d).tid_min,
                    (*d).tid_max,
                    &mut c0,
                    &mut c1,
                );
                if c0 == c1 {
                    sift_f2s3_vac_stat_bump_rs(0, 1);
                    return Ok((*d).nrows.saturating_sub((*d).ndead));
                }
            }
        }
        if part.is_null() {
            let mut p_raw = ptr::null_mut();
            host_try(|eb| {
                sift_r3_part_open_desc(rel, d.cast(), (*e).part_id as u32, &mut p_raw, eb)
            })?;
            part = p_raw.cast();
            let mut dir_raw = ptr::null_mut();
            host_try(|eb| sift_r3_part_granule_dir(rel, part.cast(), &mut dir_raw, eb))?;
            dir = dir_raw.cast();
        }
        if (*d).dv_blk != INVALID_BLOCK_NUMBER && masks.is_null() {
            let mut m_raw = ptr::null_mut();
            host_try(|eb| {
                crate::f2::storage::l0::delvec::dv_exports::tail::sift_r3_dv_read_masks(
                    rel,
                    d.cast(),
                    dir,
                    (*part).hdr.ngranules,
                    &mut m_raw,
                    eb,
                )
            })?;
            masks = m_raw.cast();
        }
        let mut used_out = false;
        let mut probes = 0;
        host_try(|eb| {
            f2e_vac_hash(
                rel,
                part.cast(),
                d.cast_mut().cast(),
                dir.cast(),
                masks,
                rm,
                sparse_tids,
                c0,
                c1,
                wr_record_dead_cb,
                (dead as *mut WrDeadBuf).cast(),
                dead.use_probe,
                use_sparse
                    && (*d).tid_max != 0
                    && !sift_part_section(part.cast(), SEC_TID_HASH).is_null(),
                &mut used_out,
                &mut probes,
                eb,
            )
        })?;
        dead.drain_pending(probe.as_deref_mut())?;
        if used_out {
            sift_f2s3_vac_stat_bump_rs(1, 1);
            sift_f2s3_vac_stat_bump_rs(5, probes);
            return Ok((*d).nrows.saturating_sub((*d).ndead));
        }
        sift_f2s3_vac_stat_bump_rs(2, 1);

        let mut tix = ptr::null_mut();
        if !vm_all_dirty {
            let mut tlen = 0u64;
            host_try(|eb| {
                sift_r3_part_read_section(rel, part.cast(), SEC_TID_INDEX, &mut tlen, &mut tix, eb)
            })?;
        }
        let ng = (*part).hdr.ngranules as usize;
        let mut skip = vec![false; ng.max(1)];
        let mut live = 0u64;
        let masks_p = masks.cast::<crate::f2::storage::l0::delvec::CDvMask>();
        let tix_p = tix.cast::<crate::f2::manifest::col_vac_sparse::CSiftTidIndexEntry>();
        for g in 0..ng {
            let tg = if tix_p.is_null() {
                ptr::null()
            } else {
                tix_p.add(g)
            };
            let clean = !tg.is_null()
                && !vm_all_dirty
                && !crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_overlaps_bloom(
                    dirty_vm.cast(),
                    ((*tg).tid_min >> 16) as u32,
                    ((*tg).tid_max >> 16) as u32,
                    (*tg).blk_bloom,
                )
                && !crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_granule_in_dirty(
                    rm.cast(),
                    (*d).part_gen,
                    g as u32,
                    dirty_vm,
                );
            let sparse_miss = use_sparse
                && (*d).tid_max != 0
                && !crate::f2::manifest::col_vac_sparse::sift_vac_sparse_granule_hits(
                    rm.cast(),
                    dirty_vm,
                    d.cast(),
                    tg,
                    g as u32,
                    sparse_tids.add(c0 as usize),
                    c1 - c0,
                );
            if clean || sparse_miss {
                skip[g] = true;
                let nd = if masks_p.is_null() {
                    0
                } else {
                    (*masks_p.add(g)).ndead.max(0) as u64
                };
                live += u64::from((*dir.add(g)).nrows).saturating_sub(nd);
            }
        }

        let mut runs = vec![GranuleScanRunC { g0: 0, count: 0 }; ng.max(1)];
        let mut skipped = 0u32;
        let nruns = sift_f2s3_write_plan_gran_runs_rs(
            skip.as_ptr(),
            ng as u32,
            batch_granules,
            runs.as_mut_ptr(),
            &mut skipped,
        );
        sift_f2s3_vac_stat_bump_rs(3, u64::from(skipped));
        for run in &runs[..(nruns.max(0) as usize)] {
            sift_f2s3_vac_stat_bump_rs(4, u64::from(run.count));
            struct VisitCollect {
                masks: *const crate::f2::storage::l0::delvec::CDvMask,
                rm: *const crate::f2::manifest::col_delta_idx::CSiftCdRemapMap,
                gen_v: u64,
                tids: Vec<u64>,
                live: u64,
            }
            unsafe extern "C" fn visit_collect_cb(
                arg: *mut c_void,
                g: u32,
                tids: *const u64,
                nrows: u16,
            ) {
                unsafe {
                    let o = &mut *arg.cast::<VisitCollect>();
                    let m = if o.masks.is_null() {
                        ptr::null()
                    } else {
                        o.masks.add(g as usize)
                    };
                    let nd = if m.is_null() { 0 } else { (*m).ndead };
                    let fast = (m.is_null() || nd == 0) && o.rm.is_null();
                    let mut mv: crate::f2::manifest::col_delta_idx::CSiftCdRemapCursor =
                        core::mem::zeroed();
                    if !fast {
                        crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_cursor_init(
                            &mut mv, o.rm, o.gen_v, g,
                        );
                    }
                    o.tids.reserve(usize::from(nrows));
                    for r in 0..nrows {
                        if !fast && !m.is_null() && nd > 0 {
                            let bits = (*m).bits;
                            if !bits.is_null()
                                && (*bits.add((r / 64) as usize) & (1u64 << (r % 64))) != 0
                            {
                                continue;
                            }
                        }
                        let mut tid = if !fast {
                            crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_cursor_new_tid(
                                &mut mv, r,
                            )
                        } else {
                            0
                        };
                        if tid == 0 {
                            tid = *tids.add(usize::from(r));
                        }
                        o.tids.push(tid);
                    }
                    o.live += u64::from(nrows).saturating_sub(nd.max(0) as u64);
                }
            }
            let mut vc = VisitCollect {
                masks: masks_p,
                rm: rm.cast(),
                gen_v: (*d).part_gen,
                tids: Vec::new(),
                live: 0,
            };
            let io_mode = if dead.use_probe { 0 } else { 2 }; // SIFT_IOS_FULL_SEQ : SIFT_IOS_MAINT_SEQ
            crate::f2::storage::granule::part::read_tids::sift_r3_part_visit_tids(
                rel,
                part.cast(),
                dir,
                run.g0,
                run.count,
                io_mode,
                visit_collect_cb,
                (&raw mut vc).cast(),
            )?;
            wr_check_tids_cb(cb, cb_state, &vc.tids, dead, probe_part)?;
            dead.drain_pending(probe.as_deref_mut())?;
            live += vc.live;
        }
        Ok(live)
    }
}

pub(super) use super::bulkdel_host::wr_ambulkdelete_rs;

unsafe extern "C" {
    fn f2e_vac_hash(
        rel: *mut c_void,
        part: *mut c_void,
        desc: *mut c_void,
        dir: *mut c_void,
        masks: *mut c_void,
        remap: *mut c_void,
        tids: *const u64,
        first: i32,
        end: i32,
        record: unsafe extern "C" fn(*mut c_void, PendDelRecC),
        arg: *mut c_void,
        probe: bool,
        sparse: bool,
        used: *mut bool,
        probes: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_vac_sparse(
        rel: *mut c_void,
        entry: *mut c_void,
        desc: *mut c_void,
        remap: *mut c_void,
        tids: *const u64,
        n: i32,
        record: unsafe extern "C" fn(*mut c_void, PendDelRecC),
        arg: *mut c_void,
        part: *mut *mut c_void,
        dir: *mut *mut c_void,
        masks: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_vac_progress(scanned: u64);
    fn f2e_vac_remap(
        rel: *mut c_void,
        entry: *mut c_void,
        version: u64,
        remap: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_vac_prepare(
        rel: *mut c_void,
        heap: *mut c_void,
        callback: *mut c_void,
        arg: *mut c_void,
        validate: bool,
        probe: bool,
        spec: *mut *mut c_void,
        part_cx: *mut *mut c_void,
        p_cx: *mut *mut c_void,
        vm_ptr: *mut *mut c_void,
        dead_max: *mut usize,
        batch_granules: *mut u32,
        sparse: *mut bool,
        tids: *mut *mut u64,
        ntids: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_vac_release(
        part: *mut c_void,
        partition: *mut c_void,
        vm: *mut c_void,
        tids: *mut u64,
        bytes: usize,
    );
    fn f2e_vac_dead(
        callback: *mut c_void,
        arg: *mut c_void,
        tids: *const u64,
        dead: *mut u8,
        n: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
