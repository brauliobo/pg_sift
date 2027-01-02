use crate::abi::consts::{SEC_TID_HASH, SEC_TID_INDEX};
use crate::f2::manifest::mf::rt_parts::read_parts_vec;
use crate::f2::manifest::mf::rt_read::read_range_guarded;
use crate::f2::storage::abi::base::{CGranuleDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::l0::ops::shard_dir::walk::slab_rows;
use crate::f2::storage::l0::ops::slab::slab_entry_tids;
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::part::base::api::sift_r3_part_read_section;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::root::dml::heap_probe::HeapVisibilityProbe;
use crate::f2::storage::root::dml::prims::sift_f2s3_wr_apply_del_bulk_try;
use crate::f2::storage::root::dml::write::{
    sift_f2s3_vac_stat_bump_rs, sift_f2s3_write_apply_probe_hits_rs, sift_f2s3_write_should_probe_part_rs,
};
pub(super) use crate::host::IndexBulkDeleteResult;
use crate::storage::compact::vacuum_vm::CVmDirtySet;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{PendDelRecC, ProbeDeadHitC, plan_granule_scan_runs};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
#[derive(Debug, Clone, Copy)]
pub(super) struct VacCallback(crate::storage::root::HostCallback);
impl VacCallback {
    pub(super) fn none() -> Self {
        Self(crate::storage::root::HostCallback::default())
    }
    /// # Safety
    /// If `cb.function` is non-null, it must be a valid PostgreSQL `IndexBulkDeleteCallback` paired with `cb.argument`.
    pub(super) fn from_raw(cb: crate::storage::root::HostCallback) -> Self {
        Self(cb)
    }
    pub(super) fn without_function(self) -> Self {
        Self(crate::storage::root::HostCallback { function: ptr::null(), ..self.0 })
    }
    fn is_none(self) -> bool {
        self.0.function.is_null()
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) struct VacCounts<'a> {
    live: &'a Cell<f64>,
    removed: &'a Cell<f64>,
}
impl<'a> VacCounts<'a> {
    pub(super) fn new(live: &'a mut f64, removed: &'a mut f64) -> Self {
        Self { live: Cell::from_mut(live), removed: Cell::from_mut(removed) }
    }
    fn add_live(self, n: f64) {
        self.live.set(self.live.get() + n);
    }
    pub(super) fn remove(self, n: i32) {
        self.removed.set(self.removed.get() + f64::from(n));
        self.add_live(-f64::from(n));
    }
}
#[derive(Debug)]
pub(super) struct WrApplyCtx<'a> {
    rel: &'a HostRel,
    spec: &'a sift_pg_base::abi::CSiftPartSpec,
    stats: VacCounts<'a>,
    slots: Vec<CSiftPartitionEntry>,
}
impl WrApplyCtx<'_> {
    pub(super) fn flush(&self, hits: &mut Vec<ProbeDeadHitC>) -> Result<(), SiftError> {
        sift_f2s3_write_apply_probe_hits_rs(self.rel, self.spec, self.stats, &self.slots, hits)?;
        hits.clear();
        Ok(())
    }
}
struct WrDeadBuf<'a> {
    recs: Vec<PendDelRecC>,
    probe_tids: Vec<u64>,
    max: usize,
    rel: &'a HostRel,
    entry: &'a CSiftPartitionEntry,
    spec: &'a sift_pg_base::abi::CSiftPartSpec,
    stats: VacCounts<'a>,
    use_probe: bool,
    part_slot: u16,
    folded: bool,
}
impl WrDeadBuf<'_> {
    fn drain_pending(&mut self, probe: Option<&mut HeapVisibilityProbe<'_>>) -> Result<(), SiftError> {
        if let Some(pr) = probe {
            for tid in self.probe_tids.drain(..) {
                pr.add(tid, self.part_slot)?;
            }
        } else {
            self.probe_tids.clear();
        }
        if self.recs.len() >= self.max {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), SiftError> {
        if self.recs.is_empty() {
            return Ok(());
        }
        let n = self.recs.len() as c_int;
        let fold = !self.use_probe;
        if fold {
            unsafe {
                crate::storage::l0::del::bulk_orch::del_bulk_range_orch(
                    self.rel,
                    self.entry.part_id,
                    &self.entry.key_lo,
                    None,
                    sift_pg_base::guard::opt_slice(self.recs.as_ptr().cast(), self.recs.len()),
                    true,
                    Some(self.spec),
                )
            }?;
            self.stats.remove(n);
            self.folded = true;
        } else {
            sift_f2s3_wr_apply_del_bulk_try(self.rel, self.spec, self.stats, self.entry, &self.recs)?;
        }
        self.recs.clear();
        Ok(())
    }
}
unsafe extern "C" fn wr_record_dead_cb(arg: *mut c_void, rec: PendDelRecC) {
    unsafe {
        let d = &mut *arg.cast::<WrDeadBuf<'_>>();
        d.recs.push(rec);
    }
}
fn wr_check_tids_cb(
    cb: VacCallback,
    tids: &[u64],
    dead: &mut WrDeadBuf<'_>,
    probe_part: bool,
) -> Result<(), SiftError> {
    if tids.is_empty() {
        return Ok(());
    }
    if cb.is_none() {
        if probe_part {
            dead.probe_tids.extend_from_slice(tids);
        }
        return Ok(());
    }
    let mut is_dead = vec![0u8; tids.len()];
    unsafe {
        host_result!(f2e_vac_dead(
            cb.0.function.cast_mut(),
            cb.0.argument,
            tids.as_ptr(),
            is_dead.as_mut_ptr(),
            tids.len()
        ))
    }?;
    for (&tid, &d) in tids.iter().zip(is_dead.iter()) {
        if d != 0 {
            dead.recs.push(PendDelRecC { tid, xmax: 0, cmax: 0 });
        } else if probe_part {
            dead.probe_tids.push(tid);
        }
    }
    Ok(())
}
struct ProbeEnvGuard<'a> {
    part_cx: *mut sift_abi::HostMemCtx,
    p_cx: *mut sift_abi::HostMemCtx,
    vm_ptr: *mut c_void,
    sparse_tids: *mut u64,
    dead_max: usize,
    probe: Option<HeapVisibilityProbe<'a>>,
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
}
impl Drop for ProbeEnvGuard<'_> {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            if let Some(p) = self.probe.take() {
                p.end();
            }
            f2e_vac_release(
                self.part_cx.cast(),
                self.p_cx,
                self.vm_ptr.cast(),
                self.sparse_tids,
                self.dead_max * size_of::<PendDelRecC>(),
            );
        }
    }
}
pub(super) fn wr_probe_index_parts_rs(
    rel: &HostRel,
    heap: &HostRel,
    stats: VacCounts<'_>,
    cb: VacCallback,
    validate: bool,
    probe_all: bool,
) -> Result<(), SiftError> {
    unsafe {
        let use_probe = validate || cb.is_none();
        let mut spec = ptr::null_mut();
        let mut part_cx = ptr::null_mut();
        let mut p_cx = ptr::null_mut();
        let mut vm_ptr = ptr::null_mut();
        let mut dead_max = 0;
        let mut batch_granules = 0;
        let mut sparse_out = false;
        let mut tids_out = ptr::null_mut();
        let ntids = sift_pg_base::guard::host_out(0, |output, eb| {
            f2e_vac_prepare(
                rel.as_ptr(),
                heap.as_ptr(),
                cb.0.function.cast_mut(),
                cb.0.argument,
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
                output,
                eb,
            )
        })?;
        let spec = &*spec;
        let bg = batch_granules;
        let use_sparse = sparse_out;
        let sparse_tids = tids_out;
        let sparse_ntids = ntids;
        let mut env = ProbeEnvGuard { part_cx, p_cx, vm_ptr, sparse_tids, dead_max, probe: None, mcxt: None };
        if use_probe {
            env.probe =
                Some(HeapVisibilityProbe::new(heap, !probe_all, WrApplyCtx { rel, spec, stats, slots: Vec::new() })?);
        }
        // use_probe holds whenever there is no callback, so one of the two dirty sets exists.
        let dirty_vm_ext = if !cb.is_none() { vm_ptr.cast::<CVmDirtySet>().as_ref() } else { None };
        if dirty_vm_ext.is_none() && env.probe.as_ref().and_then(HeapVisibilityProbe::dirty_vm).is_none() {
            return Err(SiftError::invariant("missing vacuum dirty set"));
        }
        let mr = read_range_guarded(rel, None, None, false, false)?.0;
        let mut scanned = 0u64;
        let nents = mr.n.max(0) as usize;
        for i in 0..nents {
            let e = mr.entries.add(i);
            env.mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(p_cx));
            let mut rm = ptr::null_mut();
            host_result!(crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try())?;
            host_result!(f2e_vac_remap(rel.as_ptr(), e.cast(), mr.version, &mut rm))?;
            let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
            crate::f2::manifest::mf::rt_tail::part_tail_read_inner(rel, &*e.cast(), &mut tv)?;
            let l0_head = tv.l0_head;
            let pd_head = tv.pd_head;
            let mut part_slot = 0u16;
            if let Some(pr) = env.probe.as_mut() {
                if pr.apply.slots.len() >= usize::from(u16::MAX) {
                    env.mcxt.take();
                    pr.flush()?;
                    pr.apply.slots.clear();
                    env.mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(p_cx));
                }
                part_slot = pr.apply.slots.len() as u16;
                pr.apply.slots.push(*e);
            }
            let mut dead = WrDeadBuf {
                recs: Vec::new(),
                probe_tids: Vec::new(),
                max: dead_max,
                rel,
                entry: &*e,
                spec,
                stats,
                use_probe,
                part_slot,
                folded: false,
            };
            if l0_head != INVALID_BLOCK_NUMBER {
                let probe_l0 = use_probe && probe_all;
                let n = if cb.is_none() && !probe_l0 {
                    slab_rows(rel, (*e).part_id as u32, l0_head)?
                } else {
                    let tids = slab_entry_tids(rel, (*e).part_id, l0_head, spec)?;
                    wr_check_tids_cb(cb, &tids, &mut dead, probe_l0)?;
                    dead.drain_pending(env.probe.as_mut())?;
                    tids.len() as u64
                };
                if !cb.is_none() || probe_all {
                    sift_f2s3_vac_stat_bump_rs(6, n);
                }
                if validate {
                    scanned += n;
                    f2e_vac_progress(scanned);
                }
                stats.add_live(n as f64);
            }
            let parts = read_parts_vec(rel, &*e.cast(), None, None, None, None)?
                .ok_or_else(|| sift_host::SiftError::invariant("incomplete unbounded part list"))?;
            for part in &parts {
                let d = ptr::from_ref(part).cast::<CSiftPartDesc>();
                let _part_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx);
                let live = wr_offer_part_rs(
                    rel,
                    &*e,
                    &*d,
                    cb,
                    &mut dead,
                    env.probe.as_mut(),
                    dirty_vm_ext,
                    rm.cast::<crate::manifest::col_delta_idx::CSiftCdRemapMap>().as_ref(),
                    opt_slice(sparse_tids, sparse_ntids.max(0) as usize),
                    use_sparse,
                    probe_all,
                    bg,
                )?;
                if validate {
                    scanned += live;
                    f2e_vac_progress(scanned);
                }
                stats.add_live(live as f64);
                drop(_part_mcxt);
                pg_mcxt_reset(part_cx);
            }
            dead.flush()?;
            if !dead.folded && !use_probe && pd_head != INVALID_BLOCK_NUMBER {
                crate::storage::l0::del::bulk_orch::del_bulk_range_orch(
                    rel,
                    (*e).part_id,
                    &(*e).key_lo,
                    None,
                    &[],
                    true,
                    Some(spec),
                )?;
            }
            env.mcxt.take();
            pg_mcxt_reset(p_cx);
        }
        if let Some(pr) = env.probe.as_mut() {
            pr.flush()?;
        }
        if !mr.entries.is_null() {
            pg_free(mr.entries);
        }
        Ok(())
    }
}

fn wr_offer_part_rs(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    cb: VacCallback,
    dead: &mut WrDeadBuf<'_>,
    mut probe: Option<&mut HeapVisibilityProbe<'_>>,
    dirty_vm_ext: Option<&CVmDirtySet>,
    rm: Option<&crate::manifest::col_delta_idx::CSiftCdRemapMap>,
    sparse: &[u64],
    use_sparse: bool,
    probe_all: bool,
    batch_granules: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let probe_part = sift_f2s3_write_should_probe_part_rs(dead.use_probe, probe_all, d.level, d.flags);
        host_result!(crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try())?;
        let rm = rm.map_or(ptr::null_mut(), |map| ptr::from_ref(map).cast_mut().cast::<c_void>());
        let sparse_tids = sparse.as_ptr();
        let sparse_ntids = sparse.len() as i32;
        let vm_all_dirty = {
            let dirty_vm = dirty_vm_ext
                .or_else(|| probe.as_deref().and_then(HeapVisibilityProbe::dirty_vm))
                .ok_or_else(|| SiftError::invariant("missing vacuum dirty set"))?;
            if d.tid_max != 0
                && !crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_overlaps(
                    dirty_vm,
                    (d.tid_min >> 16) as u32,
                    (d.tid_max >> 16) as u32,
                )
                && !crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_part_in_dirty(
                    rm.cast::<crate::manifest::col_delta_idx::CSiftCdRemapMap>().as_ref(),
                    d.part_gen,
                    dirty_vm,
                )
            {
                sift_f2s3_vac_stat_bump_rs(0, 1);
                return Ok(d.nrows.saturating_sub(d.ndead));
            }
            dirty_vm.all_dirty
        };
        let mut part: *mut CSiftPart = ptr::null_mut();
        let mut dir: *mut CGranuleDesc = ptr::null_mut();
        let mut masks: *mut c_void = ptr::null_mut();
        let (mut c0, mut c1) = (0, 0);
        if use_sparse {
            if !rm.is_null() {
                let (mut part_out, mut dir_out) = (ptr::null_mut(), ptr::null_mut());
                let masks_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    f2e_vac_sparse(
                        rel.as_ptr(),
                        core::ptr::from_ref(e).cast_mut().cast(),
                        core::ptr::from_ref(d).cast_mut().cast(),
                        rm,
                        sparse_tids,
                        sparse_ntids,
                        wr_record_dead_cb,
                        core::ptr::from_mut(dead).cast(),
                        &mut part_out,
                        &mut dir_out,
                        output,
                        eb,
                    )
                })?;
                dead.drain_pending(probe.as_deref_mut())?;
                part = part_out;
                dir = dir_out.cast();
                masks = masks_out;
            }
            if d.tid_max != 0 {
                crate::f2::manifest::col_vac_sparse::sift_vac_sparse_range(
                    sparse,
                    sparse_ntids,
                    d.tid_min,
                    d.tid_max,
                    &mut c0,
                    &mut c1,
                );
                if c0 == c1 {
                    sift_f2s3_vac_stat_bump_rs(0, 1);
                    return Ok(d.nrows.saturating_sub(d.ndead));
                }
            }
        }
        if part.is_null() {
            let p_raw = sift_r3_part_open_desc(rel, &*core::ptr::from_ref(d).cast(), e.part_id as u32)?.into_raw();
            part = p_raw;
            dir = sift_r3_part_granule_dir(sift_pg_col::host::types::PartReader::borrow(rel, part)?)?.into_raw().cast();
        }
        if d.dv_blk != INVALID_BLOCK_NUMBER && masks.is_null() {
            let m_raw = crate::storage::l0::delvec::dv_exports::sift_r3_dv_read_masks(
                rel,
                &*core::ptr::from_ref(d).cast(),
                sift_pg_base::guard::opt_slice(dir, (*part).hdr().ngranules as usize),
            )?;
            masks = m_raw.into_raw().cast();
        }
        let mut used_out = false;
        let probes = sift_pg_base::guard::host_out(0, |output, eb| {
            f2e_vac_hash(
                rel.as_ptr(),
                part,
                core::ptr::from_ref(d).cast_mut().cast(),
                dir.cast(),
                masks,
                rm,
                sparse_tids,
                c0,
                c1,
                wr_record_dead_cb,
                core::ptr::from_mut(dead).cast(),
                dead.use_probe,
                use_sparse && d.tid_max != 0 && !sift_part_section(part, SEC_TID_HASH).is_null(),
                &mut used_out,
                output,
                eb,
            )
        })?;
        dead.drain_pending(probe.as_deref_mut())?;
        if used_out {
            sift_f2s3_vac_stat_bump_rs(1, 1);
            sift_f2s3_vac_stat_bump_rs(5, probes);
            return Ok(d.nrows.saturating_sub(d.ndead));
        }
        sift_f2s3_vac_stat_bump_rs(2, 1);
        let mut tix = ptr::null_mut();
        if !vm_all_dirty {
            let section =
                sift_r3_part_read_section(sift_pg_col::host::types::PartReader::borrow(rel, part)?, SEC_TID_INDEX)?;

            tix = section.map_or(core::ptr::null_mut::<core::ffi::c_void>(), |bytes| bytes.into_raw().cast());
        }
        let ng = (*part).hdr().ngranules as usize;
        let mut skip = vec![false; ng];
        let mut live = 0u64;
        let masks_sl = sift_pg_base::guard::opt_slice(masks.cast::<crate::f2::storage::l0::delvec::CDvMask>(), ng);
        let tix_sl =
            sift_pg_base::guard::opt_slice(tix.cast::<crate::f2::manifest::col_vac_sparse::CSiftTidIndexEntry>(), ng);
        let dir_sl = sift_pg_base::guard::opt_slice(dir, ng);
        let sparse_sl = &sift_pg_base::guard::opt_slice(sparse_tids, c1.max(0) as usize)[c0.max(0) as usize..];
        {
            let dirty_vm = dirty_vm_ext
                .or_else(|| probe.as_deref().and_then(HeapVisibilityProbe::dirty_vm))
                .ok_or_else(|| SiftError::invariant("missing vacuum dirty set"))?;
            for g in 0..ng {
                let tg = tix_sl.get(g);
                let clean = tg.is_some_and(|tg| {
                    !vm_all_dirty
                        && !crate::f2::storage::compact::vacuum_vm::sift_vm_dirty_overlaps_bloom(
                            dirty_vm,
                            (tg.tid_min >> 16) as u32,
                            (tg.tid_max >> 16) as u32,
                            tg.blk_bloom,
                        )
                        && !crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_granule_in_dirty(
                            rm.cast::<crate::manifest::col_delta_idx::CSiftCdRemapMap>().as_ref(),
                            d.part_gen,
                            g as u32,
                            dirty_vm,
                        )
                });
                let sparse_miss = use_sparse
                    && d.tid_max != 0
                    && !crate::f2::manifest::col_vac_sparse::sift_vac_sparse_granule_hits(
                        rm.cast::<crate::manifest::col_delta_idx::CSiftCdRemapMap>().as_ref(),
                        Some(dirty_vm),
                        d.part_gen,
                        tg,
                        g as u32,
                        sparse_sl,
                    );
                if clean || sparse_miss {
                    skip[g] = true;
                    let nd = masks_sl.get(g).map_or(0, |m| m.ndead.max(0) as u64);
                    live += u64::from(dir_sl[g].nrows).saturating_sub(nd);
                }
            }
        }
        let (runs, skipped) = plan_granule_scan_runs(&skip, batch_granules);
        sift_f2s3_vac_stat_bump_rs(3, u64::from(skipped));
        for run in runs {
            sift_f2s3_vac_stat_bump_rs(4, u64::from(run.count));
            let (gen_v, mut tids_kept) = ((*d).part_gen, Vec::new());
            let io_mode = if dead.use_probe { 0 } else { 2 }; // SIFT_IOS_FULL_SEQ : SIFT_IOS_MAINT_SEQ
            let open = sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?;
            let entries = sift_pg_base::guard::opt_slice(dir.cast_const().cast(), open.ngranules() as usize);
            let granules = run.g0..run.g0 + run.count;
            crate::f2::storage::granule::part::read_tids::visit_tids(
                rel,
                open,
                entries,
                granules,
                io_mode,
                |g, tids| {
                    let m = masks_sl.get(g as usize);
                    let nd = m.map_or(0, |m| m.ndead);
                    let fast = nd == 0 && rm.is_null();
                    let dead_bits = m
                        .filter(|_| !fast && nd > 0)
                        .map_or(&[][..], |m| sift_pg_base::guard::opt_slice(m.bits, tids.len().div_ceil(64)));
                    let mut mv = crate::manifest::col_delta_idx::remap::remaps_for(
                        rm.cast::<crate::manifest::col_delta_idx::CSiftCdRemapMap>().as_ref(),
                        gen_v,
                        Some(g),
                    );
                    tids_kept.reserve(tids.len());
                    for r in 0..tids.len() as u16 {
                        if !dead_bits.is_empty() && (dead_bits[(r / 64) as usize] & (1u64 << (r % 64))) != 0 {
                            continue;
                        }
                        let mut tid = if !fast {
                            crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_cursor_new_tid(&mut mv, r)
                        } else {
                            0
                        };
                        if tid == 0 {
                            tid = tids[usize::from(r)];
                        }
                        tids_kept.push(tid);
                    }
                    live += (tids.len() as u64).saturating_sub(nd.max(0) as u64);
                    Ok(())
                },
            )?;
            wr_check_tids_cb(cb, &tids_kept, dead, probe_part)?;
            dead.drain_pending(probe.as_deref_mut())?;
        }
        Ok(live)
    }
}
pub(super) use crate::storage::root::dml::bulkdel::wr_ambulkdelete_rs;
unsafe extern "C" {
    fn f2e_vac_hash(
        rel: *mut HostRel,
        part: *mut sift_pg_col::host::types::CSiftPart,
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
        rel: *mut HostRel,
        entry: *mut c_void,
        desc: *mut c_void,
        remap: *mut c_void,
        tids: *const u64,
        n: i32,
        record: unsafe extern "C" fn(*mut c_void, PendDelRecC),
        arg: *mut c_void,
        part: *mut *mut sift_pg_col::host::types::CSiftPart,
        dir: *mut *mut c_void,
        masks: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_vac_progress(scanned: u64);
    fn f2e_vac_release(
        part: *mut sift_abi::HostMemCtx,
        partition: *mut sift_abi::HostMemCtx,
        vm: *mut sift_abi::handles::SiftVmDirtySet,
        tids: *mut u64,
        bytes: usize,
    );
}
sift_pg_base::pg_status! {
    fn f2e_vac_remap(rel: *mut HostRel, entry: *mut c_void, version: u64, remap: *mut *mut c_void);
    fn f2e_vac_prepare(rel: *mut HostRel, heap: *mut HostRel, callback: *mut c_void, arg: *mut c_void, validate: bool, probe: bool, spec: *mut *mut sift_pg_base::abi::CSiftPartSpec, part_cx: *mut *mut sift_abi::HostMemCtx, p_cx: *mut *mut sift_abi::HostMemCtx, vm_ptr: *mut *mut c_void, dead_max: *mut usize, batch_granules: *mut u32, sparse: *mut bool, tids: *mut *mut u64, ntids: *mut i32);
    fn f2e_vac_dead(callback: *mut c_void, arg: *mut c_void, tids: *const u64, dead: *mut u8, n: usize);
}
