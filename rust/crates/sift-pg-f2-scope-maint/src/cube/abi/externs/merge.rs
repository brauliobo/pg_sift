use crate::cube::abi::*;
use crate::cube::out::OutRef;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::host::{sift_mem_delete_release, sift_mem_reset_release, sift_progress_build_count};
use core::ptr;
use sift_pg_base::pg::PgBytes;
#[inline]
pub unsafe fn sift_f2a_part_source_info(
    source: *const SiftScopePartSourceC,
    nparts_out: &mut u32,
    max_gen_out: &mut u64,
    has_owners_out: &mut bool,
) {
    unsafe {
        let s = &*source;
        *nparts_out = s.nparts;
        *max_gen_out = s.max_gen;
        *has_owners_out = s.has_owners;
    }
}
#[inline]
pub unsafe fn sift_f2a_part_source_write(
    source: *const c_void,
    out: &mut dyn ScopeOut,
) -> Result<(), sift_host::SiftError> {
    unsafe { (*source.cast::<SiftScopePartSourceC>()).writer()?.write_parts(out) }
}
unsafe fn write_meas_if(wrote: bool, f: impl FnOnce()) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if wrote {
            sift_pg_base::pg::pg_try_call(f)?;
        }
        Ok(wrote)
    }
}
#[inline]
pub unsafe fn sift_f2a_map_meas_write(
    buf: &mut PgBytes<'_>,
    map_meas: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let maps = map_meas.cast::<sift_pg_f2_storage::storage::cube::meas::CMapMeasures>();

        *wrote_out = write_meas_if((&*maps).n > 0, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_map_meas_write(buf.as_mut_ptr().cast(), maps)
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_base_bins_write(
    buf: &mut PgBytes<'_>,
    base_bins: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let bins = base_bins.cast::<sift_pg_f2_storage::storage::cube::meas::CBaseBins>();
    unsafe {
        let m = (&*bins).bin_meas.w;
        *wrote_out = write_meas_if((m[0] | m[1]) != 0, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_base_bins_write(buf.as_mut_ptr().cast(), bins)
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_list_meas_write(
    buf: &mut PgBytes<'_>,
    list_meas: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let lists = list_meas.cast::<sift_pg_f2_storage::storage::cube::meas::CListMeasures>();

        *wrote_out = write_meas_if((&*lists).n > 0, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_list_meas_write(
                &mut *buf.as_mut_ptr().cast(),
                &*lists,
            )
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_src_map_gidx(part_gidx_map: *const u32, npart_gidx_map: u32, gidx_shift: u32, gidx: u32) -> u32 {
    unsafe {
        if part_gidx_map.is_null() {
            return gidx.wrapping_add(gidx_shift);
        }
        let entries = part_gidx_map.cast::<SiftPartGidxMapC>();
        let map = sift_pg_base::guard::opt_slice(entries, npart_gidx_map as usize);
        let lo = f2a_lower_bound(npart_gidx_map, gidx, |m| {
            let e = map[m as usize];
            e.local_base + e.ngranules
        });
        let e = map[lo as usize];
        e.global_base + (gidx - e.local_base)
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_join_full_info(
    spec: &SiftScopeBuildSpecC,
    shape_out: *mut SiftScopeShapeC,
    flags_out: &mut u32,
    time_leaf_out: &mut i16,
    meta_epoch_out: &mut u64,
    legacy_f2_out: &mut bool,
) {
    unsafe {
        let sp = spec;
        *shape_out = sp.shape;
        *flags_out = sp.flags;
        *time_leaf_out = sp.time_leaf;
        *meta_epoch_out = sp.meta_epoch;
        *legacy_f2_out = sp.legacy_f2;
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_delete_release(cx: *mut HostMemCtx) {
    unsafe {
        sift_mem_delete_release(cx);
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_reset_release(cx: *mut HostMemCtx) {
    unsafe {
        sift_mem_reset_release(cx);
    }
}
#[inline]
pub fn sift_f2a_progress_build_count(done: u32, total: u32) {
    sift_progress_build_count(u64::from(done), u64::from(total));
}
#[inline]
pub unsafe fn sift_f2a_scope_merge_granules(job: *const SiftScopeMergeJobC) -> u32 {
    unsafe {
        let j = &*job;
        let sp = &*j.spec;
        if !sp.source.is_null() {
            return (&*sp.source).granules;
        }
        if j.nparts == 0 {
            return 0;
        }
        let last = &sift_pg_base::guard::opt_slice(j.parts, j.nparts as usize)[(j.nparts - 1) as usize];
        last.base_granule_idx + last.ngranules
    }
}
pub unsafe fn sift_f2a_merge_spec_info(
    job: *const SiftScopeMergeJobC,
    total_out: &mut u32,
    part_budget_out: &mut usize,
    pool_limit_out: &mut u64,
    pool_budget_out: &mut *mut SiftScopePoolBudgetC,
    output_out: &mut OutRef,
    source_out: &mut *const c_void,
    schema_hash_out: &mut u64,
    meta_epoch_out: &mut u64,
    stamps_out: *mut u64,
    absorbed_out: &mut *const SiftScopeAbsorbedC,
    nrows_out: &mut u64,
    legacy_f2_out: &mut bool,
    opt_v2_out: &mut bool,
) {
    unsafe {
        let sp = &*(&*job).spec.cast::<SiftScopeBuildSpecC>();
        let mut a_value2: u64 = Default::default();
        let mut a_value3: u64 = Default::default();
        cube_reads::sift_pg_cube_read_mem_par_budget(
            sp.mem_budget,
            sp.pool_limit,
            &raw mut a_value2,
            &raw mut a_value3,
            1,
            8,
        );
        *total_out = sift_f2a_scope_merge_granules(job);
        *part_budget_out = a_value2 as usize;
        *pool_limit_out = a_value3;
        *pool_budget_out = sp.pool_budget;
        *output_out = sp.output;
        *source_out = sp.source.cast();
        *schema_hash_out = sp.schema_hash;
        *meta_epoch_out = sp.meta_epoch;
        sift_pg_base::guard::copy_opt(sp.stamps_u32.as_ptr().cast::<u8>(), stamps_out.cast::<u8>(), 72);
        *absorbed_out = sp.absorbed;
        *nrows_out = sp.nrows;
        *legacy_f2_out = sp.legacy_f2;
        *opt_v2_out = sp.opt_stream_v2;
    }
}
#[inline]
pub unsafe fn sift_f2a_par_plan_next_order_init(plan: *mut SiftScopeParMergePlanC) {
    unsafe {
        core::sync::atomic::AtomicU32::from_ptr(
            plan.byte_add(core::mem::offset_of!(SiftScopeParMergePlanC, next_order)).cast(),
        )
        .store(0, core::sync::atomic::Ordering::Relaxed);
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_par_plan_next_order_add(plan: *mut SiftScopeParMergePlanC) -> u32 => core::sync::atomic::AtomicU32::from_ptr(plan.byte_add(core::mem::offset_of!(SiftScopeParMergePlanC, next_order)).cast()) .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
}
#[inline]
pub unsafe fn sift_f2a_par_plan_spin_init(plan: *mut SiftScopeParMergePlanC) {
    unsafe {
        sift_cf2_rt_spin_init(plan.byte_add(core::mem::offset_of!(SiftScopeParMergePlanC, pool_lock)).cast());
    }
}
#[inline]
pub unsafe fn sift_f2a_par_plan_slot_acquire(plan: *mut SiftScopeParMergePlanC) -> i32 {
    unsafe {
        let pl = &mut *plan;
        if pl.pool_nslots == 0 {
            return -1;
        }
        sift_cf2_rt_spin_acquire((&raw mut pl.pool_lock).cast());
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
        sift_cf2_rt_spin_release((&raw mut pl.pool_lock).cast());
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
        sift_cf2_rt_spin_acquire((&raw mut pl.pool_lock).cast());
        pl.pool_free[pl.pool_free_n as usize] = slot as u32;
        pl.pool_free_n += 1;
        sift_cf2_rt_spin_release((&raw mut pl.pool_lock).cast());
    }
}
pub unsafe fn sift_f2a_par_worker_budgets(
    job: *const SiftScopeMergeJobC,
    part_budget_out: &mut usize,
    shard_lim_out: &mut u64,
    pb_out: &mut *mut SiftScopePoolBudgetC,
) {
    unsafe {
        let j = &*job;
        let sp = &*j.spec.cast::<SiftScopeBuildSpecC>();
        let mut a_value2: u64 = Default::default();
        let mut a_value3: u64 = Default::default();
        cube_reads::sift_pg_cube_read_mem_par_budget(
            sp.mem_budget,
            sp.pool_limit,
            &raw mut a_value2,
            &raw mut a_value3,
            j.nsrc.max(1),
            16,
        );
        *part_budget_out = a_value2 as usize;
        *shard_lim_out = 8192u64.max(a_value3.min(SIFT_EMIT_STREAM_POOL_CAP));
        *pb_out = sp.pool_budget;
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_writer_init(
    hw: *mut c_void,
    slot_shm: *mut c_char,
    slot_cap: u64,
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    wcx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    {
        unsafe {
            crate::f2::scope::store::spill_handoff::sift_handoff_writer_init(
                hw.cast(),
                slot_shm.cast(),
                slot_cap,
                fs,
                name,
                wcx,
            );
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_finish(
    hw: *mut c_void,
    len_out: *mut SiftHandoffLenC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let len = sift_pg_base::pg::pg_try_call(|| crate::scope::store::cow::api::sift_handoff_finish(hw.cast()))?;
        *len_out.cast::<crate::scope::store::spill_handoff::CSiftHandoffLen>() = len;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_writer_abort(hw: *mut crate::f2::scope::store::spill_handoff::CSiftHandoffWriter) {
    unsafe {
        let w = &mut *hw;
        close_temp_file(ptr::from_mut(&mut w.file).cast());
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_reader_open(
    hr: *mut crate::scope::store::spill_handoff::CSiftHandoffReader,
    slot_shm: *mut c_char,
    slen: SiftHandoffLenC,
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let hlen = crate::scope::store::spill_handoff::CSiftHandoffLen {
        shm_len: slen.shm_len,
        raw_len: slen.raw_len,
        disk_len: slen.disk_len,
    };
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::scope::store::cow::api::sift_handoff_reader_open(hr, slot_shm.cast(), hlen, fs, name)
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_reader_close(hr: *mut crate::scope::store::spill_handoff::CSiftHandoffReader) {
    unsafe {
        crate::f2::scope::store::cow::api::sift_handoff_reader_close(hr);
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_handoff_delete_file(fs: *mut sift_abi::PgSharedFileSet, name: *const c_char) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_buf_file_delete_file_set(fs.cast(), name.cast(), err) });
}
#[inline]
pub unsafe fn sift_f2a_merge_job_range_done(job: *const SiftScopeMergeJobC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn() = crate::cast_fn_ptr((&*job).range_done);
        sift_pg_base::pg::pg_try_call(|| f())
    }
}
#[inline]
pub unsafe fn sift_f2a_merge_job_await_ranges(job: *const SiftScopeMergeJobC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let job_ref = &*job;
        let f: unsafe extern "C" fn(*const SiftScopeMergeJobC, *mut u8) = crate::cast_fn_ptr(job_ref.await_ranges);
        sift_pg_base::pg::pg_try_call(|| f(job, job_ref.range_arg.cast()))
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_par_stitch_hook(idx: u32, info: *const SiftEmitStreamStitchC) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { cube::sift_pg_cube_scope_par_merge_stitch_hook(info.cast(), idx, err) });
}
