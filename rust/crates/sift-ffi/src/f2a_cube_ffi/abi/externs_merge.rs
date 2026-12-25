#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use super::*;
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::r3_core_ffi::memtrack::{
    sift_mem_delete_release, sift_mem_end, sift_mem_init_sub, sift_mem_reset_release,
    sift_mem_shared_pressure, sift_mem_used,
};
use crate::r3_core_ffi::progress_ops::{
    sift_progress_build_count, sift_progress_build_mem, sift_progress_build_phase,
    sift_progress_build_rows, sift_progress_build_unit,
};

#[inline]
pub unsafe fn sift_f2a_scope_write_borrow(
    out: *mut SiftScopeWriteC,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    borrowed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 12;
    a.p[0] = out.cast();
    a.p[1] = sec.cast_mut().cast();
    a.u[0] = off;
    a.u[1] = len;
    let st = unsafe { f2a_op(15, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *borrowed_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_l0_dir_debug_log(
    em: *const SiftEmitC,
    visited: u32,
    memberships: u64,
    entry_hash: u64,
) {
    #[cfg(feature = "testing")]
    unsafe {
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 2;
        a.p[0] = em.cast_mut().cast();
        f2a_q(6, &mut a);
        let msg = format!(
            "scope directory pid={} visited={} memberships={} bytes={} written={} read={} spill={} merge={} hash={}\0",
            a.i[0],
            visited,
            memberships,
            a.u[0],
            a.u[1],
            u64::from(visited) * a.u[2],
            i32::from(a.b[0]),
            i32::from(a.b[1]),
            entry_hash
        );
        let mut la = SiftF2aPgArgs::default();
        la.n[0] = 0;
        la.p[0] = msg.as_ptr().cast_mut().cast();
        f2a_q(6, &mut la);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (em, visited, memberships, entry_hash);
}

#[inline]
pub unsafe fn sift_f2a_part_source_info(
    source: *const c_void,
    nparts_out: *mut u32,
    max_gen_out: *mut u64,
    has_owners_out: *mut bool,
) {
    unsafe {
        let s = &*source.cast::<SiftScopePartSourceC>();
        *nparts_out = s.nparts;
        *max_gen_out = s.max_gen;
        *has_owners_out = !s.write_owners.is_null();
    }
}

#[inline]
pub unsafe fn sift_f2a_part_source_write(
    source: *const c_void,
    out: *mut SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 13;
    a.p[0] = source.cast_mut();
    a.p[1] = out.cast();
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_map_meas_write(
    buf: *mut StringInfoDataC,
    map_meas: *const c_void,
    wrote_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.p[0] = buf.cast();
    a.p[1] = map_meas.cast_mut();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *wrote_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_base_bins_write(
    buf: *mut StringInfoDataC,
    base_bins: *const c_void,
    wrote_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 4;
    a.p[0] = buf.cast();
    a.p[1] = base_bins.cast_mut();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *wrote_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_list_meas_write(
    buf: *mut StringInfoDataC,
    list_meas: *const c_void,
    wrote_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 5;
    a.p[0] = buf.cast();
    a.p[1] = list_meas.cast_mut();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *wrote_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_opt_writers_emit_v2(
    opt: *mut SiftOptWritersC,
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 6;
    a.p[0] = opt.cast();
    a.p[1] = out.cast();
    a.p[2] = dir.cast();
    a.p[3] = nsec.cast();
    unsafe { f2a_op(16, &mut a, err) }
}

pub unsafe fn sift_f2a_spill_stream_to_write(
    out: *mut SiftScopeWriteC,
    spill: *mut SiftScopeSpillC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ma = SiftF2aPgArgs::default();
        ma.n[0] = 7;
        ma.p[0] = spill.cast();
        let st = f2a_op(14, &mut ma, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let nblks = ma.n[1];
        let blk = ma.n[2];
        let wlen = ma.n[3];
        let raw_len = ma.u[0];
        let wbuf = ma.p[1];
        let raw = palloc(blk.max(1) as usize, false);
        if raw.is_null() {
            return set_err(err, SiftStatus::ErrOom, "spill stream palloc failed");
        }
        let mut compressed: *mut c_char = ptr::null_mut();
        let mut capacity: usize = 0;
        let mut res = SiftStatus::Ok;
        if nblks > 0 {
            res = sift_f2a_spill_seek(spill, 0, err);
        }
        let mut b = 0u32;
        while res == SiftStatus::Ok && b < nblks {
            let mut cfi = SiftF2aPgArgs::default();
            cfi.n[0] = 8;
            res = f2a_op(14, &mut cfi, err);
            if res != SiftStatus::Ok {
                break;
            }
            let len = u64::from(blk).min(raw_len - u64::from(b) * u64::from(blk)) as u32;
            let mut ra = SiftF2aPgArgs::default();
            ra.n[0] = 5;
            ra.n[1] = b;
            ra.n[2] = len;
            ra.p[0] = spill.cast();
            ra.p[1] = raw.cast();
            ra.p[2] = (&raw mut compressed).cast();
            ra.p[3] = (&raw mut capacity).cast();
            res = f2a_op(14, &mut ra, err);
            if res == SiftStatus::Ok {
                res = sift_f2a_scope_write(out.cast(), raw.cast(), u64::from(len), err);
            }
            b += 1;
        }
        if res == SiftStatus::Ok && wlen > 0 {
            res = sift_f2a_scope_write(out.cast(), wbuf, u64::from(wlen), err);
        }
        if !compressed.is_null() {
            pfree(compressed.cast());
        }
        pfree(raw.cast());
        res
    }
}

#[inline]
pub unsafe fn sift_f2a_emit_stream_register_reset(
    mcxt: *mut HostMemCtx,
    st_raw: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            mcxt,
            crate::f2a_cube_ffi::emit_stream::sift_rs_f2a_emit_stream_reset_cb,
            st_raw,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2a_join_call_ref_fn(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    rf: SiftScopeGranRefC,
    out: *mut SiftScopeGranRefC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.p[0] = fn_ptr.cast_mut();
    a.p[1] = arg;
    a.p[2] = (&raw const rf).cast_mut().cast();
    a.p[3] = out.cast();
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_src_map_gidx(
    part_gidx_map: *const u32,
    npart_gidx_map: u32,
    gidx_shift: u32,
    gidx: u32,
) -> u32 {
    if part_gidx_map.is_null() {
        return gidx.wrapping_add(gidx_shift);
    }
    let map = part_gidx_map.cast::<SiftPartGidxMapC>();
    let lo = f2a_lower_bound(npart_gidx_map, gidx, |m| {
        let e = unsafe { *map.add(m as usize) };
        e.local_base + e.ngranules
    });
    let e = unsafe { *map.add(lo as usize) };
    e.global_base + (gidx - e.local_base)
}

#[inline]
pub unsafe fn sift_f2a_spec_join_full_info(
    spec: *const c_void,
    shape_out: *mut SiftScopeShapeC,
    flags_out: *mut u32,
    time_leaf_out: *mut i16,
    meta_epoch_out: *mut u64,
    legacy_f2_out: *mut bool,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *shape_out = sp.shape;
        *flags_out = sp.flags;
        *time_leaf_out = sp.time_leaf;
        *meta_epoch_out = sp.meta_epoch;
        *legacy_f2_out = sp.legacy_f2;
    }
}

#[inline]
pub unsafe fn sift_f2a_mcxt_delete_release(cx: *mut HostMemCtx) {
    unsafe { sift_mem_delete_release(cx.cast()) };
}

#[inline]
pub unsafe fn sift_f2a_mcxt_reset_release(cx: *mut HostMemCtx) {
    unsafe { sift_mem_reset_release(cx.cast()) };
}

#[inline]
pub unsafe fn sift_f2a_progress_build_count(done: u32, total: u32) {
    sift_progress_build_count(u64::from(done), u64::from(total));
}

#[inline]
pub unsafe fn sift_f2a_scope_merge_granules(job: *const SiftScopeMergeJobC) -> u32 {
    unsafe {
        let j = &*job;
        let sp = &*j.spec.cast::<SiftScopeBuildSpecC>();
        if !sp.source.is_null() {
            return (*sp.source).granules;
        }
        if j.nparts == 0 {
            return 0;
        }
        let last = &*j.parts.add((j.nparts - 1) as usize);
        last.base_granule_idx + last.ngranules
    }
}

pub unsafe fn sift_f2a_merge_spec_info(
    job: *const SiftScopeMergeJobC,
    total_out: *mut u32,
    part_budget_out: *mut usize,
    pool_limit_out: *mut u64,
    pool_budget_out: *mut *mut SiftScopePoolBudgetC,
    output_out: *mut *mut SiftScopeWriteC,
    source_out: *mut *const c_void,
    schema_hash_out: *mut u64,
    meta_epoch_out: *mut u64,
    stamps_out: *mut u64,
    absorbed_out: *mut *const SiftScopeAbsorbedC,
    nrows_out: *mut u64,
    legacy_f2_out: *mut bool,
    opt_v2_out: *mut bool,
) {
    unsafe {
        let sp = &*(*job).spec.cast::<SiftScopeBuildSpecC>();
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 3;
        a.n[1] = 1;
        a.n[2] = 8;
        a.u[0] = sp.mem_budget;
        a.u[1] = sp.pool_limit;
        f2a_q(8, &mut a);
        *total_out = sift_f2a_scope_merge_granules(job);
        *part_budget_out = a.u[2] as usize;
        *pool_limit_out = a.u[3];
        *pool_budget_out = sp.pool_budget;
        *output_out = sp.output;
        *source_out = sp.source.cast();
        *schema_hash_out = sp.schema_hash;
        *meta_epoch_out = sp.meta_epoch;
        ptr::copy_nonoverlapping(
            sp.stamps_u32.as_ptr().cast::<u8>(),
            stamps_out.cast::<u8>(),
            72,
        );
        *absorbed_out = sp.absorbed;
        *nrows_out = sp.nrows;
        *legacy_f2_out = sp.legacy_f2;
        *opt_v2_out = sp.opt_stream_v2;
    }
}

#[inline]
pub unsafe fn sift_f2a_merge_call_keys_fn(
    keys_fn: *const c_void,
    job: *const SiftScopeMergeJobC,
    slice_base: *const u32,
    wide: bool,
    st: *mut c_void,
    root_cx: *mut HostMemCtx,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 8;
    a.b[0] = wide;
    a.p[0] = keys_fn.cast_mut();
    a.p[1] = job.cast_mut().cast();
    a.p[2] = slice_base.cast_mut().cast();
    a.p[3] = st;
    a.p[4] = root_cx.cast();
    a.p[5] = arg;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_merge_call_months_fn(
    months_fn: *const c_void,
    out: *mut SiftScopeWriteC,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.p[0] = months_fn.cast_mut();
    a.p[1] = out.cast();
    a.p[2] = arg;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_slc_merge(
    srcs: *const *const SiftScopeMetaC,
    nsrc: u32,
    buf: *mut StringInfoDataC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 7;
    a.n[1] = nsrc;
    a.p[0] = srcs.cast_mut().cast();
    a.p[1] = buf.cast();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *has_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_par_plan_next_order_init(plan: *mut SiftScopeParMergePlanC) {
    unsafe {
        (*(&raw mut (*plan).next_order).cast::<core::sync::atomic::AtomicU32>())
            .store(0, core::sync::atomic::Ordering::Relaxed);
    }
}

#[inline]
pub unsafe fn sift_f2a_par_plan_next_order_add(plan: *mut SiftScopeParMergePlanC) -> u32 {
    unsafe {
        (*(&raw mut (*plan).next_order).cast::<core::sync::atomic::AtomicU32>())
            .fetch_add(1, core::sync::atomic::Ordering::SeqCst)
    }
}

#[inline]
pub unsafe fn sift_f2a_par_plan_spin_init(plan: *mut SiftScopeParMergePlanC) {
    unsafe { sift_cf2_rt_spin_op(0, (&raw mut (*plan).pool_lock).cast()) };
}

#[inline]
pub unsafe fn sift_f2a_par_plan_slot_acquire(plan: *mut SiftScopeParMergePlanC) -> i32 {
    unsafe {
        let pl = &mut *plan;
        if pl.pool_nslots == 0 {
            return -1;
        }
        sift_cf2_rt_spin_op(1, (&raw mut pl.pool_lock).cast());
        let slot = if pl.pool_free_n > 0 {
            pl.pool_free_n -= 1;
            pl.pool_free[pl.pool_free_n as usize] as i32
        } else if pl.pool_next < pl.pool_nslots {
            let s = pl.pool_next as i32;
            pl.pool_next += 1;
            s
        } else {
            -1
        };
        sift_cf2_rt_spin_op(2, (&raw mut pl.pool_lock).cast());
        slot
    }
}

#[inline]
pub unsafe fn sift_f2a_par_plan_slot_release(plan: *mut SiftScopeParMergePlanC, slot: i32) {
    unsafe {
        let pl = &mut *plan;
        if slot < 0 || (slot as u32) >= pl.pool_nslots {
            return;
        }
        sift_cf2_rt_spin_op(1, (&raw mut pl.pool_lock).cast());
        pl.pool_free[pl.pool_free_n as usize] = slot as u32;
        pl.pool_free_n += 1;
        sift_cf2_rt_spin_op(2, (&raw mut pl.pool_lock).cast());
    }
}

pub unsafe fn sift_f2a_par_worker_budgets(
    job: *const SiftScopeMergeJobC,
    part_budget_out: *mut usize,
    shard_lim_out: *mut u64,
    pb_out: *mut *mut SiftScopePoolBudgetC,
) {
    unsafe {
        let j = &*job;
        let sp = &*j.spec.cast::<SiftScopeBuildSpecC>();
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 3;
        a.n[1] = j.nsrc.max(1);
        a.n[2] = 16;
        a.u[0] = sp.mem_budget;
        a.u[1] = sp.pool_limit;
        f2a_q(8, &mut a);
        *part_budget_out = a.u[2] as usize;
        *shard_lim_out = 8192u64.max(a.u[3].min(SIFT_EMIT_STREAM_POOL_CAP));
        *pb_out = sp.pool_budget;
    }
}

#[inline]
pub unsafe fn sift_f2a_handoff_write_cb() -> *const c_void {
    unsafe { f2a_cb_ptr(4) }
}

#[inline]
pub unsafe fn sift_f2a_handoff_read_cb() -> *const c_void {
    unsafe { f2a_cb_ptr(5) }
}

#[inline]
pub unsafe fn sift_f2a_handoff_writer_init(
    hw: *mut c_void,
    slot_shm: *mut c_char,
    slot_cap: u64,
    fs: *mut c_void,
    name: *const c_char,
    wcx: *mut HostMemCtx,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2b_scope_ffi::spill_handoff::sift_handoff_writer_init(
            hw.cast(),
            slot_shm.cast(),
            slot_cap,
            fs,
            name,
            wcx.cast(),
        );
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2a_handoff_finish(
    hw: *mut c_void,
    len_out: *mut SiftHandoffLenC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 12;
    a.p[0] = hw;
    a.p[1] = len_out.cast();
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_handoff_writer_abort(hw: *mut c_void) {
    unsafe {
        let w = hw.cast::<crate::f2b_scope_ffi::spill_handoff::CSiftHandoffWriter>();
        sift_buffile_close_unwind((&raw mut (*w).file).cast());
    }
}

#[inline]
pub unsafe fn sift_f2a_handoff_reader_open(
    hr: *mut c_void,
    slot_shm: *mut c_char,
    slen: SiftHandoffLenC,
    fs: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 13;
    a.p[0] = hr;
    a.p[1] = slot_shm.cast();
    a.p[2] = fs;
    a.p[3] = name.cast_mut().cast();
    a.p[4] = (&raw const slen).cast_mut().cast();
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_handoff_read(
    hr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 14;
    a.p[0] = hr;
    a.p[1] = dst;
    a.u[0] = off;
    a.u[1] = len;
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_handoff_reader_close(hr: *mut c_void) {
    unsafe { crate::f2b_scope_ffi::scope_cow_api::sift_handoff_reader_close(hr.cast()) };
}

#[inline]
pub unsafe fn sift_f2a_handoff_delete_file(
    fs: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 15;
    a.p[0] = fs;
    a.p[1] = name.cast_mut().cast();
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_merge_job_range_done(
    job: *const SiftScopeMergeJobC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 10;
    a.p[0] = job.cast_mut().cast();
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_merge_job_await_ranges(
    job: *const SiftScopeMergeJobC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 11;
    a.p[0] = job.cast_mut().cast();
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_par_stitch_hook(
    idx: u32,
    info: *const SiftEmitStreamStitchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 16;
    a.n[1] = idx;
    a.p[0] = info.cast_mut().cast();
    unsafe { f2a_op(15, &mut a, err) }
}
