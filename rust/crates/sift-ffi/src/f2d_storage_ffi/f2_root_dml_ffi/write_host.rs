//! Rust-owned bulk-delete, validation heap-probe orchestration, and CIC validation
//! (replaces `wr_probe_index_parts`, `wr_offer_part`, and `op 26` in `f2_root_pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{GranuleScanRunC, PendDelRecC, ProbeDeadHitC};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_bounded_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_read::read_range_guarded;
use crate::f2d_storage_ffi::abi::{CGranuleDesc, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_journal_ffi::prims::sift_f2s3_jrnl_raise_trim_try;
use crate::f2d_storage_ffi::f2_root_dml_ffi::dml_prims::sift_f2s3_wr_apply_del_bulk_try;
use crate::f2d_storage_ffi::f2_root_dml_ffi::heap_probe::HeapProbe;
use crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_swap_witness_try;
use crate::f2d_storage_ffi::f2_root_dml_ffi::write::{
    sift_f2s3_vac_stat_bump_rs, sift_f2s3_write_apply_probe_hits_rs,
    sift_f2s3_write_plan_gran_runs_rs, sift_f2s3_write_set_cic_scope_rs,
    sift_f2s3_write_should_probe_part_rs,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::set_probed_inner;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_switch;
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2_gp_ffi::f2_part_ffi::sift_part_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::sift_r3_part_granule_dir;
use crate::r3_f2_pc_ffi::pg_mcxt_reset;

const SEC_TID_INDEX: u16 = SiftSectionTag::SecTidIndex as u16;
const SEC_TID_HASH: u16 = SiftSectionTag::SecTidHash as u16;

#[repr(C)]
pub(super) struct CIndexBulkDeleteResult {
    pub num_pages: u32,
    pub estimated_count: bool,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub pages_newly_deleted: u32,
    pub pages_deleted: u32,
    pub pages_free: u32,
}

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
            crate::r3_f2_pc_ffi::sift_pg_raise_status(ctx.rel, st, &eb);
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
    unsafe fn drain_pending(&mut self, probe: Option<&mut HeapProbe>) -> Result<(), SiftError> {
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
            let mut out_n = 0 as c_int;
            host_try(|eb| unsafe {
                crate::r3_f2_gp_ffi::del_ops_ffi::sift_r3_del_bulk_try(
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
    let mut c = F2rCall::new();
    c.i[0] = 2;
    c.p[0] = cb.cast_mut();
    c.p[1] = cb_state;
    c.p[2] = tids.as_ptr().cast_mut().cast();
    c.p[3] = is_dead.as_mut_ptr().cast();
    c.i[1] = tids.len() as i64;
    host_try(|eb| unsafe { c.e(25, eb) })?;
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
    probe: Option<HeapProbe>,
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
            let mut c = F2rCall::new();
            c.i[0] = 4;
            c.p[0] = self.part_cx;
            c.p[1] = self.p_cx;
            c.p[2] = self.vm_ptr;
            c.p[3] = self.sparse_tids.cast();
            c.u[0] = (self.dead_max * size_of::<PendDelRecC>()) as u64;
            c.e_void(25);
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
            let mut sc = F2rCall::new();
            sc.set_ptrs(&[rel, heap, cb.cast_mut(), cb_state]);
            sc.b[0] = validate;
            sc.b[1] = use_probe;
            host_try(|eb| sc.e(25, eb))?;
            let [_, _, _, _, spec, part_cx, p_cx, vm_ptr] = sc.p;
            let dead_max = sc.u[0] as usize;
            let bg = sc.u[1] as u32;
            let use_sparse = sc.b[2];
            let sparse_tids: *mut u64 = (sc.u[2] as usize) as *mut u64;
            let sparse_ntids = sc.i[1] as c_int;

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
                env.probe = Some(HeapProbe::new(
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

                let mut pc = F2rCall::new();
                pc.i[0] = 1;
                pc.p[0] = rel;
                pc.p[1] = e.cast();
                pc.u[0] = mr.version;
                host_try(|eb| {
                    crate::f2d_storage_ffi::pg_prims::sift_f2_pg_vac_delay_point_try(eb)
                })?;
                host_try(|eb| pc.e(25, eb))?;
                let rm = pc.p[2];
                let mut tv = crate::f2_fsm_manifest_ffi::CSiftPartTailView::none(false);
                crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner(
                    rel,
                    &*e.cast(),
                    &mut tv,
                )?;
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
                            crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_rows(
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
                            crate::r3_f2_gp_ffi::l0_ffi::href_fetch::sift_r3_l0_slab_is_href(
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
                                crate::r3_f2_gp_ffi::l0_ffi::href_fetch::sift_r3_l0_href_refs(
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
                                crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_rowbuf_new_named(
                                    spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, eb,
                                )
                            })?;
                            struct RbDrop(*mut crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf);
                            impl Drop for RbDrop {
                                fn drop(&mut self) {
                                    if !self.0.is_null() {
                                        unsafe {
                                            crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_free(self.0)
                                        };
                                    }
                                }
                            }
                            let rbg = RbDrop(rb);
                            let mut ok_rd = false;
                            host_try(|eb| {
                                crate::r3_f2_gp_ffi::l0_ffi::slab::append::sift_r3_l0_slab_read_full(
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
                        let mut prg = F2rCall::new();
                        prg.i[0] = 6;
                        prg.u[0] = scanned;
                        prg.e_void(25);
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
                        let mut prg = F2rCall::new();
                        prg.i[0] = 6;
                        prg.u[0] = scanned;
                        prg.e_void(25);
                    }
                    (*stats).num_index_tuples += live as f64;
                    sift_f2s3_chk_mcxt_switch(p_cx);
                    pg_mcxt_reset(part_cx);
                }

                dead.flush()?;
                if !dead.folded && !use_probe && pd_head != INVALID_BLOCK_NUMBER {
                    let mut out_n = 0 as c_int;
                    host_try(|eb| {
                        crate::r3_f2_gp_ffi::del_ops_ffi::sift_r3_del_bulk_try(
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
    mut probe: Option<&mut HeapProbe>,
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
        host_try(|eb| crate::f2d_storage_ffi::pg_prims::sift_f2_pg_vac_delay_point_try(eb))?;
        let vm_all_dirty = dirty_vm.is_null()
            || (*dirty_vm.cast::<crate::r3_f2_pc_ffi::vacuum_vm::CVmDirtySet>()).all_dirty;
        if (*d).tid_max != 0
            && !crate::r3_f2_pc_ffi::vacuum_vm::sift_vm_dirty_overlaps(
                dirty_vm.cast(),
                ((*d).tid_min >> 16) as u32,
                ((*d).tid_max >> 16) as u32,
            )
            && !crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_part_in_dirty(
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
        let (mut c0, mut c1) = (0 as c_int, 0 as c_int);
        if use_sparse {
            if !rm.is_null() {
                let mut fc = F2rCall::new();
                fc.i[0] = 3;
                fc.p[0] = rel;
                fc.p[1] = e.cast_mut().cast();
                fc.p[2] = d.cast_mut().cast();
                fc.p[4] = rm;
                fc.p[5] = sparse_tids.cast_mut().cast();
                fc.p[6] = (dead as *mut WrDeadBuf).cast();
                fc.p[7] = wr_record_dead_cb as *mut c_void;
                fc.i[1] = i64::from(sparse_ntids);
                host_try(|eb| fc.e(25, eb))?;
                dead.drain_pending(probe.as_deref_mut())?;
                part = fc.p[1].cast();
                dir = fc.p[2].cast();
                masks = fc.p[3];
            }
            if (*d).tid_max != 0 {
                crate::r3_f2_fm_ffi::col_vac_sparse::sift_vac_sparse_range(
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
                crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::tail::sift_r3_dv_read_masks(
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
        let mut pc = F2rCall::new();
        pc.i[0] = 7;
        pc.p[0] = rel;
        pc.p[1] = part.cast();
        pc.p[2] = d.cast_mut().cast();
        pc.p[3] = dir.cast();
        pc.p[4] = masks;
        pc.p[5] = rm;
        pc.p[6] = sparse_tids.cast_mut().cast();
        pc.p[7] = (dead as *mut WrDeadBuf).cast();
        pc.i[1] = i64::from(c0);
        pc.i[2] = i64::from(c1);
        pc.u[0] = wr_record_dead_cb as usize as u64;
        pc.b[0] = dead.use_probe;
        pc.b[1] = use_sparse
            && (*d).tid_max != 0
            && !sift_part_section(part.cast(), SEC_TID_HASH).is_null();
        host_try(|eb| pc.e(25, eb))?;
        dead.drain_pending(probe.as_deref_mut())?;
        if pc.b[2] {
            sift_f2s3_vac_stat_bump_rs(1, 1);
            sift_f2s3_vac_stat_bump_rs(5, pc.u[1]);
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
        let masks_p = masks.cast::<crate::r3_f2_gp_ffi::delvec_ffi::CDvMask>();
        let tix_p = tix.cast::<crate::r3_f2_fm_ffi::col_vac_sparse::CSiftTidIndexEntry>();
        for g in 0..ng {
            let tg = if tix_p.is_null() {
                ptr::null()
            } else {
                tix_p.add(g)
            };
            let clean = !tg.is_null()
                && !vm_all_dirty
                && !crate::r3_f2_pc_ffi::vacuum_vm::sift_vm_dirty_overlaps_bloom(
                    dirty_vm.cast(),
                    ((*tg).tid_min >> 16) as u32,
                    ((*tg).tid_max >> 16) as u32,
                    (*tg).blk_bloom,
                )
                && !crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_granule_in_dirty(
                    rm.cast(),
                    (*d).part_gen,
                    g as u32,
                    dirty_vm,
                );
            let sparse_miss = use_sparse
                && (*d).tid_max != 0
                && !crate::r3_f2_fm_ffi::col_vac_sparse::sift_vac_sparse_granule_hits(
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
                masks: *const crate::r3_f2_gp_ffi::delvec_ffi::CDvMask,
                rm: *const crate::r3_f2_fm_ffi::col_delta_idx::CSiftCdRemapMap,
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
                    let mut mv: crate::r3_f2_fm_ffi::col_delta_idx::CSiftCdRemapCursor =
                        core::mem::zeroed();
                    if !fast {
                        crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_cursor_init(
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
                            crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_cursor_new_tid(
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
            host_try(|eb| {
                crate::r3_f2_gp_ffi::granule_part_ffi::read_tids::sift_r3_part_visit_tids(
                    rel,
                    part.cast(),
                    dir,
                    run.g0,
                    run.count,
                    io_mode,
                    visit_collect_cb,
                    (&raw mut vc).cast(),
                    eb,
                )
            })?;
            wr_check_tids_cb(cb, cb_state, &vc.tids, dead, probe_part)?;
            dead.drain_pending(probe.as_deref_mut())?;
            live += vc.live;
        }
        Ok(live)
    }
}

pub(super) use super::bulkdel_host::wr_ambulkdelete_rs;
