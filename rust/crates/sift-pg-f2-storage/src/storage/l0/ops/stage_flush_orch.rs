//! Pure-Rust stage flush orchestration replacing the 500-line C flush loop in
//! `src/host_pg/f2_l0_pg_stage.c` (`write_part`, `flush_values`,
//! `flush_part`, `flush_parts`, `write_stage`, `sift_r3_sf_bulk_check_try`,
//! `sift_r3_sf_flush_rows_try`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::l0_stage_algo::stage_subxid_runs;
use sift_f2_l0::pend_del::{SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED};

use crate::f2::storage::abi::base::{CColIn, CPartDesc, CPendDelRec};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftPartitionEntry, CSiftRowBuf};
use crate::f2::storage::build::compact_hooks::{
    sift_f2d_compact_release_outputs_quiet, sift_f2d_compact_release_outputs_try,
};
use crate::f2::storage::build::core::build::sift_r3_bld_manifest_new_gen_try;
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
use crate::f2::storage::common::{raw_slice, raw_slice_mut, scope_free};
use crate::f2::storage::granule::part::write_abi::xid_is_normal;
use crate::f2::storage::l0::del_ops::sift_r3_del_manifest_find_entry_try;
use crate::f2::storage::l0::ops::hot::{sift_l0_hot_active, sift_r3_l0_lock_range};
use crate::f2::storage::l0::ops::href::{sift_r3_l0_href_append, sift_r3_l0_href_append_deleting};
use crate::f2::storage::l0::ops::slab::{sift_r3_l0_slab_append, sift_r3_l0_slab_append_deleting};
use crate::f2::storage::l0::ops::stage::{sift_r3_stg_bulk_budget, st_bulk_rows_mut};
use crate::f2::storage::l0::ops::stage_del::sift_r3_stage_del_index_reset;
use crate::f2::storage::l0::ops::stage_exports::{sift_r3_stage_row_added, sift_stage_reset_parts};
use crate::f2::storage::l0::ops::stage_flush::{
    disarm_wide, sift_r3_sf_del_flush_aux, sift_r3_sf_layout_uncommitted,
};
use crate::f2::storage::l0::ops::stage_part::{
    sift_r3_stage_cancel_staged, sift_r3_stage_forget_prefix, sift_r3_stage_part_get,
    sift_r3_stage_renew_part,
};
use crate::f2::storage::l0::ops::{
    CL0Bounds, CStageDel, CStagePart, SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM,
    SIFT_STAGE_HEAP_REFS, SIFT_STAGE_VALUES, rb_n, sift_r3_l0_mem_release_os,
    sift_r3_l0_part_lock_release, sift_r3_l0_rowbuf_free, spec_ncols, st_cap_parts_mut, st_dels,
    st_dels_disordered_mut, st_ndels_mut, st_nparts_mut, st_parts_slot, st_row_source, st_spec,
};
use crate::f2::storage::l0::rowbuf::{
    sift_r3_rb_ctx_create, sift_r3_rb_ctx_delete, sift_r3_rowbuf_cluster_ex,
    sift_r3_rowbuf_copy_row, sift_r3_rowbuf_new_named, sift_rowbuf_rows,
};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef, sift_r3_uniq_rel_locator};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;

use crate::f2::storage::abi::consts::SIFT_L0_TO_L1_DIRECT_ROWS;

use crate::f2::consts::SIFT_L0_MICRO_MIN;
const SIFT_L0_FUSE_ROWS: c_int = 16;
const SIFT_L0_HEAPREF_BATCH_MAX: c_int = 4096;
use crate::f2::storage::abi::consts::{SIFT_TIER_HOT_L0, SIFT_TIER_WARM_L1};

#[derive(Copy, Clone, Default)]
pub(super) struct DelRun {
    from: usize,
    to: usize,
    nupdates: usize,
    done: bool,
}

#[derive(Copy, Clone)]
struct FlushedPart {
    part_id: u64,
    key_lo: [u8; SIFT_BOUND_BYTES],
}

use crate::f2::storage::l0::ops::pg_stage::{
    sift_r3_sf_href_stage_values_try, sift_r3_sf_maint_here_available,
    sift_r3_sf_manifest_commit_add_try, sift_r3_sf_note_direct_l1, sift_r3_sf_note_flushes_try,
    sift_r3_sf_phase_visit, sift_r3_sf_post_part_flushed_try, sift_r3_sf_spill_wide_try,
    sift_r3_sf_split_lock_try, sift_r3_sf_test_route_moved,
};
pub(super) use crate::f2::storage::l0::ops::pg_stage::{
    sift_r3_sf_note_stage_flush, sift_r3_sf_on_stage_written_try, sift_r3_sf_release_rb_wide,
};

#[inline]
unsafe fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recursive: bool) -> usize {
    unsafe { crate::pg::externs::sift_r3_host_mcxt_allocated(cx, recursive) }
}

use crate::f2::storage::l0::ops::slab::hooks::sift_fsm_note_orphans;

pub(super) struct ScratchTopCx {
    caller: *mut c_void,
    sc: *mut c_void,
}
impl ScratchTopCx {
    pub(super) unsafe fn enter(
        parent: *mut c_void,
        name: *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let caller = unsafe { sift_r3_mcxt_current() };
        let sc = unsafe { sift_r3_rb_ctx_create(parent, name, err) };
        if sc.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        unsafe { sift_r3_mcxt_switch(sc) };
        Ok(Self { caller, sc })
    }
}
impl Drop for ScratchTopCx {
    fn drop(&mut self) {
        unsafe {
            sift_r3_mcxt_switch(self.caller);
            let alloc = sift_r3_host_mcxt_allocated(self.sc, true);
            sift_r3_l0_mem_release_os(alloc);
            sift_r3_rb_ctx_delete(self.sc);
        }
    }
}

struct SplitLockGuard {
    rel: *mut HostRel,
    held: bool,
}
impl Drop for SplitLockGuard {
    fn drop(&mut self) {
        if self.held {
            let mut eb = SiftErrBuf::zeroed();
            let _ = unsafe { sift_r3_sf_split_lock_try(self.rel, false, &mut eb) };
            self.held = false;
        }
    }
}

#[inline]
pub(super) fn note_orphans(rel: *mut HostRel) {
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    unsafe { sift_fsm_note_orphans(&loc) };
}

fn build_run_recs(dels: *const CStageDel, run: &DelRun, top_xid: u32) -> Vec<CPendDelRec> {
    let cap = (run.to - run.from) + run.nupdates;
    let mut out = Vec::with_capacity(cap);
    let ds = unsafe { raw_slice(dels, run.to) };
    for d in &ds[run.from..run.to] {
        out.push(CPendDelRec {
            tid: d.tid | if d.is_update { SIFT_PD_TID_UPDATED } else { 0 },
            xmax: if xid_is_normal(d.xmax) {
                top_xid
            } else {
                d.xmax
            },
            cmax: d.cmax,
        });
        if d.is_update {
            out.push(CPendDelRec {
                tid: d.succ_tid | SIFT_PD_TID_SUCC,
                xmax: 0,
                cmax: 0,
            });
        }
    }
    out
}

unsafe fn sort_dels(dels: *mut CStageDel, n: c_int) {
    let _ = unsafe {
        sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
            super::stage_flush::sift_rs_stage_sort_dels(dels, n)
        })
    };
}

unsafe fn find_del_run(dels: *const CStageDel, n: c_int, p: &CStagePart) -> DelRun {
    let (mut from, mut to, mut nupd) = (0, 0, 0);
    let _ = unsafe {
        sift_pg_base::guard::run_ffi(ptr::null_mut(), || {
            super::stage_flush::sift_rs_stage_find_del_run(
                dels,
                n,
                -1,
                p.key_lo.as_ptr(),
                p.key_hi.as_ptr(),
                &mut from,
                &mut to,
                &mut nupd,
            )
        })
    };
    DelRun {
        from: from as usize,
        to: to as usize,
        nupdates: nupd as usize,
        done: false,
    }
}

unsafe fn drop_done_dels(st: *mut c_void) {
    unsafe { sift_r3_sf_phase_visit(3) };
    let n = unsafe { *st_ndels_mut(st) }.max(0) as usize;
    let ds = unsafe { raw_slice_mut(st_dels(st), n) };
    let mut kept = 0usize;
    for i in 0..ds.len() {
        if ds[i]._pad0 == 0 {
            ds[kept] = ds[i];
            kept += 1;
        }
    }
    unsafe { *st_ndels_mut(st) = kept as c_int };
}

unsafe fn is_fused(rel: *mut HostRel, p: &CStagePart, run: Option<&DelRun>) -> bool {
    let Some(r) = run else {
        return false;
    };
    rb_n(p.rb) < SIFT_L0_FUSE_ROWS
        && (r.to - r.from) < SIFT_BULK_DEL_MIN
        && !unsafe { sift_l0_hot_active(rel, p.part_id) }
}

unsafe fn fused_run_recs(
    rel: *mut HostRel,
    st: *mut c_void,
    p: &CStagePart,
    r: &DelRun,
    err: *mut SiftErrBuf,
) -> Result<Option<Vec<CPendDelRec>>, SiftStatus> {
    if !unsafe { is_fused(rel, p, Some(r)) } {
        return Ok(None);
    }
    let mut top = 0u32;
    let rc = unsafe { sift_r3_sf_del_flush_aux(1, st, 0, &mut top, err) };
    if rc != SiftStatus::Ok {
        return Err(rc);
    }
    Ok(Some(build_run_recs(st_dels(st), r, top)))
}

struct FusedArgs<'a> {
    part_id: u64,
    klo: *const u8,
    khi: *const u8,
    b: &'a CL0Bounds,
    recs: *const c_void,
    nrecs: c_int,
}

unsafe fn try_fused_append<F>(
    rel: *mut HostRel,
    st: *mut c_void,
    p: &CStagePart,
    run: Option<&mut DelRun>,
    done: &mut c_int,
    err: *mut SiftErrBuf,
    call: F,
) -> Result<(), SiftStatus>
where
    F: FnOnce(&FusedArgs<'_>, &mut c_int) -> SiftStatus,
{
    let Some(r) = run else {
        return Ok(());
    };
    let Some(recs) = (unsafe { fused_run_recs(rel, st, p, r, err)? }) else {
        return Ok(());
    };
    let b = p.l0_bounds;
    let fa = FusedArgs {
        part_id: p.part_id,
        klo: p.key_lo.as_ptr(),
        khi: p.key_hi.as_ptr(),
        b: &b,
        recs: recs.as_ptr().cast(),
        nrecs: recs.len() as c_int,
    };
    let rc = call(&fa, done);
    if rc != SiftStatus::Ok {
        return Err(rc);
    }
    r.done = *done == SIFT_L0_APPENDED;
    Ok(())
}

unsafe fn write_part_rust(
    rel: *mut HostRel,
    st: *mut c_void,
    p: &CStagePart,
    compressed_out: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let n = rb_n(p.rb);
    let level: u16 = if n >= SIFT_L0_TO_L1_DIRECT_ROWS { 1 } else { 0 };
    let tier = if level > 0 {
        SIFT_TIER_WARM_L1
    } else {
        SIFT_TIER_HOT_L0
    };
    let spec = st_spec(st);
    let ncols = spec_ncols(spec).max(1) as usize;
    let mut cols: Vec<CColIn> = vec![unsafe { zeroed() }; ncols];
    unsafe { crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort(p.rb.cast(), spec.cast()) };
    let mut dummy_cross = false;
    let mut dummy_moved = false;
    let rc = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_rowbuf_cluster_ex(
                p.rb.cast(),
                spec.cast(),
                tier,
                ptr::null_mut(),
                ptr::null(),
                true,
                &mut dummy_cross,
                &mut dummy_moved,
            )
        })
    };
    if rc != SiftStatus::Ok {
        return Err(rc);
    }
    let mut rows = unsafe { sift_rowbuf_rows(p.rb.cast(), cols.as_mut_ptr(), spec.cast()) };
    let bulk_rows = unsafe { *st_bulk_rows_mut(st) };
    let gran_rows = unsafe { sift_f2d_granule_rows() } as c_int;
    rows.bulk_tail = bulk_rows > 0 && n >= gran_rows;
    if level > 0 {
        unsafe { sift_r3_sf_note_direct_l1() };
    }
    let mut pgen = 0u64;
    let rc = unsafe { sift_r3_bld_manifest_new_gen_try(rel, 1, &mut pgen, err) };
    if rc != SiftStatus::Ok {
        return Err(rc);
    }
    let mut d: CPartDesc = unsafe { zeroed() };
    let rc = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::granule::part::sift_r3_part_write_rows(
                rel,
                p.part_id as u32,
                pgen,
                level,
                tier,
                ptr::addr_of!(rows).cast(),
                ptr::null_mut(),
                &mut d,
            )
        })
    };
    if rc != SiftStatus::Ok {
        return Err(rc);
    }

    let mut committed = false;
    let mut now: CSiftPartitionEntry = unsafe { zeroed() };
    let mut locked = false;
    let rc = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_l0_lock_range(
                rel,
                p.part_id,
                p.key_lo.as_ptr(),
                p.key_hi.as_ptr(),
                (&mut now as *mut CSiftPartitionEntry).cast(),
                &mut locked,
            )
        })
    };
    if rc != SiftStatus::Ok {
        unsafe {
            sift_f2d_compact_release_outputs_quiet(
                rel,
                p.part_id,
                (&mut d as *mut CPartDesc).cast(),
                1,
            )
        };
        return Err(rc);
    }
    if !locked {
        let rc = unsafe {
            sift_f2d_compact_release_outputs_try(
                rel,
                p.part_id,
                (&mut d as *mut CPartDesc).cast(),
                1,
                err,
            )
        };
        if rc != SiftStatus::Ok {
            unsafe {
                sift_f2d_compact_release_outputs_quiet(
                    rel,
                    p.part_id,
                    (&mut d as *mut CPartDesc).cast(),
                    1,
                )
            };
            return Err(rc);
        }
        *compressed_out = level > 0;
        return Ok(SIFT_L0_MOVED);
    }
    let key_sig = unsafe { sift_f2_spec_key_sig(spec) };
    let mut is_table = false;
    let rc = unsafe {
        sift_r3_sf_manifest_commit_add_try(
            rel,
            p.part_id,
            p.key_lo.as_ptr(),
            &d,
            key_sig,
            &mut committed,
            &mut is_table,
            err,
        )
    };
    unsafe { sift_r3_l0_part_lock_release(rel, p.part_id, 0) };
    if rc != SiftStatus::Ok {
        if !committed {
            unsafe {
                sift_f2d_compact_release_outputs_quiet(
                    rel,
                    p.part_id,
                    (&mut d as *mut CPartDesc).cast(),
                    1,
                )
            };
        } else {
            unsafe { disarm_wide(p.rb, 0, n) };
        }
        return Err(rc);
    }
    if committed {
        unsafe {
            crate::host::sift_col_plan_synopsis_refresh(rel, is_table, true);
        }
    }
    *compressed_out = level > 0;
    Ok(SIFT_L0_APPENDED)
}

unsafe fn flush_values_rust(
    rel: *mut HostRel,
    st: *mut c_void,
    p: &CStagePart,
    mut run: Option<&mut DelRun>,
    wrote_comp: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let mut committed = false;
    let mut compressed = false;
    let res = (|| -> Result<c_int, SiftStatus> {
        let rc = unsafe { sift_r3_sf_spill_wide_try(rel, p.rb, err) };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
        let mut done = SIFT_L0_NO_ROOM;
        if unsafe { sift_r3_sf_test_route_moved() } {
            done = SIFT_L0_MOVED;
        } else {
            let bulk_rows = unsafe { *st_bulk_rows_mut(st) };
            let n = rb_n(p.rb);
            if bulk_rows == 0
                && n < SIFT_L0_MICRO_MIN as i32
                && !unsafe { sift_r3_sf_layout_uncommitted(rel) }
            {
                let b: CL0Bounds = p.l0_bounds;
                let spec = st_spec(st);
                unsafe {
                    crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort(p.rb.cast(), spec.cast())
                };
                unsafe {
                    try_fused_append(rel, st, p, run.as_deref_mut(), &mut done, err, |fa, d| {
                        sift_pg_base::guard::run_ffi(err, || {
                            sift_r3_l0_slab_append_deleting(
                                rel,
                                fa.part_id,
                                fa.klo,
                                fa.khi,
                                p.rb,
                                fa.b,
                                fa.recs,
                                fa.nrecs,
                                &mut committed,
                                d,
                            )
                        })
                    })?;
                }
                if done == SIFT_L0_NO_ROOM {
                    let rc = unsafe {
                        sift_pg_base::guard::run_ffi(err, || {
                            sift_r3_l0_slab_append(
                                rel,
                                p.part_id,
                                p.key_lo.as_ptr(),
                                p.key_hi.as_ptr(),
                                p.rb,
                                spec,
                                &b,
                                &mut committed,
                                &mut done,
                            )
                        })
                    };
                    if rc != SiftStatus::Ok {
                        return Err(rc);
                    }
                }
            }
            if done == SIFT_L0_NO_ROOM {
                done = unsafe { write_part_rust(rel, st, p, &mut compressed, err)? };
            }
        }
        if done == SIFT_L0_APPENDED {
            unsafe { disarm_wide(p.rb, 0, rb_n(p.rb)) };
        }
        Ok(done)
    })();
    match res {
        Ok(done) => {
            *wrote_comp |= compressed;
            Ok(done)
        }
        Err(rc) => {
            if committed {
                unsafe { disarm_wide(p.rb, 0, rb_n(p.rb)) };
            }
            unsafe { sift_r3_sf_release_rb_wide(rel, p.rb) };
            note_orphans(rel);
            Err(rc)
        }
    }
}

pub(super) unsafe fn flush_part_rust(
    rel: *mut HostRel,
    st: *mut c_void,
    p: *mut CStagePart,
    mut run: Option<&mut DelRun>,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let pr = unsafe { &*p };
    let n = rb_n(pr.rb);
    if n == 0 {
        return Ok(SIFT_L0_APPENDED);
    }
    let mut done = SIFT_L0_NO_ROOM;
    let mut comp = false;
    let row_source = st_row_source(st);
    let spec = st_spec(st);
    if row_source != SIFT_STAGE_VALUES && n <= SIFT_L0_HEAPREF_BATCH_MAX {
        let rb = unsafe { &*pr.rb.cast::<CSiftRowBuf>() };
        let mut refs: Vec<CL0HeapRef> = Vec::with_capacity(n as usize);
        for (r, &tid) in unsafe { sift_pg_base::guard::opt_slice(rb.tid, n as usize) }
            .iter()
            .enumerate()
        {
            let blk = (tid >> 16) as u32;
            let off = (tid & 0xFFFF) as u16;
            refs.push(CL0HeapRef {
                ctid: CItemPointerData {
                    bi_hi: (blk >> 16) as u16,
                    bi_lo: blk as u16,
                    ip_posid: off,
                },
                xmin: unsafe { *rb.xmin.add(r) },
                _pad: 0,
            });
        }
        let b: CL0Bounds = pr.l0_bounds;
        unsafe {
            try_fused_append(rel, st, pr, run.as_deref_mut(), &mut done, err, |fa, d| {
                sift_pg_base::guard::run_ffi(err, || {
                    sift_r3_l0_href_append_deleting(
                        rel,
                        fa.part_id,
                        fa.klo,
                        fa.khi,
                        refs.as_ptr(),
                        n as u32,
                        fa.b,
                        fa.recs,
                        fa.nrecs,
                        d,
                    )
                })
            })?;
        }
        if done == SIFT_L0_NO_ROOM {
            let flush_cold = unsafe { *st_bulk_rows_mut(st) } == 0;
            let rc = unsafe {
                sift_pg_base::guard::run_ffi(err, || {
                    sift_r3_l0_href_append(
                        rel,
                        pr.part_id,
                        pr.key_lo.as_ptr(),
                        pr.key_hi.as_ptr(),
                        refs.as_ptr(),
                        n as u32,
                        spec,
                        &b,
                        flush_cold,
                        &mut done,
                    )
                })
            };
            if rc != SiftStatus::Ok {
                return Err(rc);
            }
        }
    }
    if done == SIFT_L0_NO_ROOM {
        if row_source == SIFT_STAGE_HEAP_REFS {
            let budget = unsafe { sift_r3_stg_bulk_budget() };
            done = SIFT_L0_APPENDED;
            let mut first = 0;
            let mut next = 0;
            while first < n {
                let d2 = {
                    let cur = unsafe { sift_r3_mcxt_current() };
                    let _sc = unsafe {
                        ScratchTopCx::enter(cur, c"sift stage heap values".as_ptr(), err)?
                    };
                    let mut chunk = *pr;
                    let mut crb = ptr::null_mut();
                    let rc = unsafe {
                        sift_r3_rowbuf_new_named(
                            spec.cast(),
                            c"sift rowbuf".as_ptr(),
                            &mut crb,
                            err,
                        )
                    };
                    if rc != SiftStatus::Ok {
                        return Err(rc);
                    }
                    chunk.rb = crb.cast();
                    let rc = unsafe {
                        sift_r3_sf_href_stage_values_try(
                            rel, chunk.rb, pr.rb, &mut next, budget, err,
                        )
                    };
                    if rc != SiftStatus::Ok {
                        return Err(rc);
                    }
                    let d2 = if rb_n(chunk.rb) > 0 {
                        let pass_run = if first == 0 && next == n {
                            run.as_deref_mut()
                        } else {
                            None
                        };
                        unsafe { flush_values_rust(rel, st, &chunk, pass_run, &mut comp, err)? }
                    } else {
                        SIFT_L0_APPENDED
                    };
                    if d2 == SIFT_L0_MOVED {
                        unsafe { sift_r3_sf_release_rb_wide(rel, chunk.rb) };
                    }
                    d2
                };
                if d2 == SIFT_L0_MOVED {
                    let rc = unsafe {
                        sift_pg_base::guard::run_ffi(err, || {
                            sift_r3_stage_forget_prefix(st, p, first)
                        })
                    };
                    if rc != SiftStatus::Ok {
                        return Err(rc);
                    }
                    done = d2;
                    break;
                }
                first = next;
            }
        } else {
            done = unsafe { flush_values_rust(rel, st, pr, run, &mut comp, err)? };
        }
    }
    if done == SIFT_L0_APPENDED {
        let rb = unsafe { &*pr.rb.cast::<CSiftRowBuf>() };
        let sub_slice = unsafe { raw_slice(rb.subxid, n.max(0) as usize) };
        let runs = stage_subxid_runs(sub_slice);
        let subs: Vec<u32> = runs.iter().map(|&(s, _)| s).collect();
        let cnts: Vec<c_int> = runs.iter().map(|&(_, c)| c as c_int).collect();
        let rc = unsafe {
            sift_r3_sf_post_part_flushed_try(
                rel,
                comp,
                subs.as_ptr(),
                cnts.as_ptr(),
                runs.len() as c_int,
                err,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
    }
    Ok(done)
}

unsafe fn flush_parts_rust(
    rel: *mut HostRel,
    st: *mut c_void,
    at_end: bool,
    fl: &mut Vec<FlushedPart>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let maint = unsafe { sift_r3_sf_maint_here_available() };
    unsafe { sift_r3_sf_phase_visit(0) };
    let nparts = unsafe { *st_nparts_mut(st) };
    for i in 0..nparts as usize {
        let rc = unsafe { sift_f2_pg_check_interrupts_try(err) };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
        let p = unsafe { (*st_parts_slot(st)).add(i) };
        if rb_n(unsafe { (*p).rb }) == 0 {
            continue;
        }
        let mut run = if at_end {
            unsafe { sift_r3_sf_phase_visit(1) };
            unsafe { find_del_run(st_dels(st), *st_ndels_mut(st), &*p) }
        } else {
            DelRun::default()
        };
        let done = unsafe {
            flush_part_rust(
                rel,
                st,
                p,
                if run.from < run.to {
                    Some(&mut run)
                } else {
                    None
                },
                err,
            )?
        };
        if done == SIFT_L0_MOVED {
            return Ok(false);
        }
        if run.done {
            let ds = st_dels(st);
            for j in run.from..run.to {
                unsafe { (*ds.add(j))._pad0 = 1 };
            }
            let rc = unsafe {
                sift_r3_sf_del_flush_aux(3, st, (run.to - run.from) as u64, ptr::null_mut(), err)
            };
            if rc != SiftStatus::Ok {
                return Err(rc);
            }
        }
        if maint {
            fl.push(FlushedPart {
                part_id: unsafe { (*p).part_id },
                key_lo: unsafe { (*p).key_lo },
            });
        }
        let rc = unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_stage_renew_part(st, p)) };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
    }
    Ok(true)
}

unsafe fn reroute_stage_parts(
    rel: *mut HostRel,
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let old = unsafe { *st_parts_slot(st) };
    let nold = unsafe { *st_nparts_mut(st) };
    unsafe {
        sift_r3_sf_phase_visit(4);
        *st_parts_slot(st) = ptr::null_mut();
        *st_nparts_mut(st) = 0;
        *st_cap_parts_mut(st) = 0;
        sift_stage_reset_parts(st);
    }
    let rc = unsafe { sift_r3_sf_del_flush_aux(2, st, 0, ptr::null_mut(), err) };
    if rc != SiftStatus::Ok {
        return Err(rc);
    }
    let copy_res = (|| -> Result<(), SiftStatus> {
        for i in 0..nold.max(0) as usize {
            let from_raw = unsafe { (*old.add(i)).rb };
            let from = unsafe { &*from_raw.cast::<CSiftRowBuf>() };
            let fn_rows = from.n;
            for r in 0..fn_rows {
                let mut p = ptr::null_mut();
                let key_ptr = unsafe { (*from.keys.add(r as usize)).as_ptr() };
                let rc = unsafe {
                    sift_pg_base::guard::run_ffi(err, || {
                        sift_r3_stage_part_get(rel, st, key_ptr, &mut p)
                    })
                };
                if rc != SiftStatus::Ok {
                    return Err(rc);
                }
                let rc = unsafe {
                    sift_pg_base::guard::run_ffi(err, || {
                        sift_r3_rowbuf_copy_row(
                            (*p).rb.cast(),
                            from_raw.cast(),
                            r,
                            *from.xmin.add(r as usize),
                            *from.cmin.add(r as usize),
                            *from.subxid.add(r as usize),
                        )
                    })
                };
                if rc != SiftStatus::Ok {
                    return Err(rc);
                }
                unsafe { disarm_wide(from_raw, r, r + 1) };
                let rc = unsafe {
                    sift_pg_base::guard::run_ffi(err, || {
                        sift_r3_stage_row_added(st, p, *from.tid.add(r as usize))
                    })
                };
                if rc != SiftStatus::Ok {
                    return Err(rc);
                }
            }
            unsafe {
                sift_r3_l0_rowbuf_free(from_raw);
                (*old.add(i)).rb = ptr::null_mut();
            }
        }
        Ok(())
    })();
    if let Err(rc) = copy_res {
        for i in 0..nold.max(0) as usize {
            unsafe { sift_r3_sf_release_rb_wide(rel, (*old.add(i)).rb) };
        }
        let ncur = unsafe { *st_nparts_mut(st) };
        let cur_parts = unsafe { *st_parts_slot(st) };
        for i in 0..ncur.max(0) as usize {
            unsafe { sift_r3_sf_release_rb_wide(rel, (*cur_parts.add(i)).rb) };
        }
        note_orphans(rel);
        if !old.is_null() {
            unsafe { scope_free(old.cast()) };
        }
        return Err(rc);
    }
    if !old.is_null() {
        unsafe { scope_free(old.cast()) };
    }
    Ok(())
}

pub(super) unsafe fn write_stage_rust(
    rel: *mut HostRel,
    st: *mut c_void,
    at_end: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { sift_r3_sf_phase_visit(2) };
    let nparts = unsafe { *st_nparts_mut(st) };
    if nparts == 0 {
        return Ok(());
    }
    if at_end {
        let mut top = 0u32;
        let rc = unsafe { sift_r3_sf_del_flush_aux(1, st, 0, &mut top, err) };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
        let rc = unsafe { sift_pg_base::guard::run_ffi(err, || sift_r3_stage_cancel_staged(st)) };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
        let np = unsafe { *st_nparts_mut(st) };
        let parts = unsafe { *st_parts_slot(st) };
        for i in 0..np.max(0) as usize {
            let rb = unsafe { &*(*parts.add(i)).rb.cast::<CSiftRowBuf>() };
            for r in 0..rb.n.max(0) as usize {
                let xp = unsafe { rb.xmin.add(r) };
                if xid_is_normal(unsafe { *xp }) {
                    unsafe { *xp = top };
                }
            }
        }
        unsafe {
            sort_dels(st_dels(st), *st_ndels_mut(st));
            *st_dels_disordered_mut(st) = true;
        }
    }
    let mut fl: Vec<FlushedPart> = Vec::new();
    let run_res = (|| -> Result<(), SiftStatus> {
        if !unsafe { flush_parts_rust(rel, st, at_end, &mut fl, err)? } {
            if at_end {
                unsafe { drop_done_dels(st) };
            }
            let rc = unsafe { sift_r3_sf_split_lock_try(rel, true, err) };
            if rc != SiftStatus::Ok {
                return Err(rc);
            }
            let _lock = SplitLockGuard { rel, held: true };
            unsafe { reroute_stage_parts(rel, st, err)? };
            let written = unsafe { flush_parts_rust(rel, st, at_end, &mut fl, err)? };
            if !written {
                let name = crate::f2::manifest::mf_state::rel_name_str(rel);
                let failure = crate::f2::storage::common::corrupt_err(format!(
                    "sift index \"{name}\": partition ownership changed while splits and merges were locked out"
                ));
                return Err(unsafe { sift_pg_base::guard::write_error(err, &failure) });
            }
        }
        Ok(())
    })();
    if let Err(rc) = run_res {
        let np = unsafe { *st_nparts_mut(st) };
        let parts = unsafe { *st_parts_slot(st) };
        for i in 0..np.max(0) as usize {
            unsafe { sift_r3_sf_release_rb_wide(rel, (*parts.add(i)).rb) };
        }
        note_orphans(rel);
        return Err(rc);
    }
    unsafe { sift_stage_reset_parts(st) };
    if !fl.is_empty() {
        let mut entries: Vec<CSiftPartitionEntry> = Vec::with_capacity(fl.len());
        for f in &fl {
            let mut e: CSiftPartitionEntry = unsafe { zeroed() };
            let mut found = false;
            let rc = unsafe {
                sift_r3_del_manifest_find_entry_try(
                    rel,
                    f.part_id,
                    f.key_lo.as_ptr(),
                    (&mut e as *mut CSiftPartitionEntry).cast(),
                    &mut found,
                    err,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(rc);
            }
            if found {
                entries.push(e);
            }
        }
        let rc = unsafe {
            sift_r3_sf_note_flushes_try(rel, entries.as_ptr(), entries.len() as c_int, err)
        };
        if rc != SiftStatus::Ok {
            return Err(rc);
        }
    }
    if at_end {
        unsafe {
            drop_done_dels(st);
            let _ = sift_pg_base::guard::run_ffi(err, || sift_r3_stage_del_index_reset(st));
        }
    }
    Ok(())
}
