use crate::cube::abi::*;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::{palloc, pfree, set_err};
use crate::host::{sift_mem_delete_release, sift_mem_reset_release, sift_progress_build_count};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_scope_write_borrow(
    out: *mut SiftScopeWriteC,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    borrowed_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_borrow(
                out.cast(),
                sec.cast_mut().cast(),
                off,
                len,
                &raw mut a_flag0,
                err,
            )
        };
        if st == SiftStatus::Ok {
            {
                *borrowed_out = a_flag0
            };
        }
        st
    })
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
        let mut a_index0: i64 = Default::default();
        let mut a_value0: u64 = Default::default();
        let mut a_value1: u64 = Default::default();
        let mut a_value2: u64 = Default::default();
        let mut a_flag0: bool = Default::default();
        let mut a_flag1: bool = Default::default();
        cube_reads::sift_pg_cube_read_emit_usage(
            em.cast_mut().cast(),
            &raw mut a_index0,
            &raw mut a_value0,
            &raw mut a_value1,
            &raw mut a_value2,
            &raw mut a_flag0,
            &raw mut a_flag1,
        );
        let msg = format!(
            "scope directory pid={} visited={} memberships={} bytes={} written={} read={} spill={} merge={} hash={}\0",
            a_index0,
            visited,
            memberships,
            a_value0,
            a_value1,
            u64::from(visited) * a_value2,
            i32::from(a_flag0),
            i32::from(a_flag1),
            entry_hash
        );
        cube_reads::sift_pg_cube_read_debug(msg.as_ptr().cast_mut().cast());
    }
    #[cfg(not(feature = "testing"))]
    let _ = (em, visited, memberships, entry_hash);
}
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
        *has_owners_out = !s.write_owners.is_null();
    }
}
#[inline]
pub unsafe fn sift_f2a_part_source_write(
    source: *const c_void,
    out: *mut SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_write(source.cast_mut().cast(), out.cast(), err)
    })
}
unsafe fn write_meas_if(
    wrote: bool,
    wrote_out: *mut bool,
    f: impl FnOnce(),
) -> Result<(), sift_host::SiftError> {
    if wrote {
        unsafe { sift_pg_base::pg::pg_try_call(f) }?;
    }
    unsafe { *wrote_out = wrote };
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_map_meas_write(
    buf: *mut StringInfoDataC,
    map_meas: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let maps = map_meas.cast::<sift_pg_f2_storage::storage::cube::meas::CMapMeasures>();
    unsafe {
        write_meas_if((*maps).n > 0, wrote_out, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_map_meas_write(
                buf.cast(),
                maps,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_base_bins_write(
    buf: *mut StringInfoDataC,
    base_bins: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let bins = base_bins.cast::<sift_pg_f2_storage::storage::cube::meas::CBaseBins>();
    unsafe {
        let m = (*bins).bin_meas.w;
        write_meas_if((m[0] | m[1]) != 0, wrote_out, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_base_bins_write(
                buf.cast(),
                bins,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_list_meas_write(
    buf: *mut StringInfoDataC,
    list_meas: *const c_void,
    wrote_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let lists = list_meas.cast::<sift_pg_f2_storage::storage::cube::meas::CListMeasures>();
    unsafe {
        write_meas_if((*lists).n > 0, wrote_out, || {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_list_meas_write(
                buf.cast(),
                lists,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_opt_writers_emit_v2(
    opt: *mut SiftOptWritersC,
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_opt_writers_emit_v2(opt.cast(), out.cast(), dir.cast(), nsec.cast(), err)
    })
}
pub unsafe fn sift_f2a_spill_stream_to_write(
    out: *mut SiftScopeWriteC,
    spill: *mut SiftScopeSpillC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut ma_ptr1: *mut u8 = core::ptr::null_mut();
        let mut ma_value0: u64 = Default::default();
        let mut ma_number1: u32 = Default::default();
        let mut ma_number2: u32 = Default::default();
        let mut ma_number3: u32 = Default::default();
        crate::try_status!(cube::sift_pg_cube_nblks(
            spill.cast(),
            (&raw mut ma_ptr1).cast(),
            &raw mut ma_value0,
            &raw mut ma_number1,
            &raw mut ma_number2,
            &raw mut ma_number3,
            err
        ));
        let nblks = ma_number1;
        let blk = ma_number2;
        let wlen = ma_number3;
        let raw_len = ma_value0;
        let wbuf = ma_ptr1;
        let raw = palloc(blk.max(1) as usize, false);
        if raw.is_null() {
            return set_err(err, SiftStatus::ErrOom, "spill stream palloc failed");
        }
        let mut compressed: *mut c_char = ptr::null_mut();
        let mut capacity: usize = 0;
        let mut res = SiftStatus::Ok;
        if nblks > 0 {
            res = crate::status_of(err, sift_f2a_spill_seek(spill, 0));
        }
        let mut b = 0u32;
        while res == SiftStatus::Ok && b < nblks {
            res = crate::c::sift_host_check_interrupts(err);
            if res != SiftStatus::Ok {
                break;
            }
            let len = u64::from(blk).min(raw_len - u64::from(b) * u64::from(blk)) as u32;
            res = cube::sift_pg_cube_scope_spill_read_block(
                spill.cast(),
                raw.cast(),
                (&raw mut compressed).cast(),
                (&raw mut capacity).cast(),
                b,
                len,
                err,
            );
            if res == SiftStatus::Ok {
                res = crate::status_of(err, sift_f2a_scope_write(out, raw.cast(), u64::from(len)));
            }
            b += 1;
        }
        if res == SiftStatus::Ok && wlen > 0 {
            res = crate::status_of(err, sift_f2a_scope_write(out, wbuf.cast(), u64::from(wlen)));
        }
        if !compressed.is_null() {
            pfree(compressed);
        }
        pfree(raw);
        res
    })
}
#[inline]
pub unsafe fn sift_f2a_emit_stream_register_reset(
    mcxt: *mut HostMemCtx,
    st_raw: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::host::sift_host_mcxt_register_cb(
            mcxt,
            crate::f2::cube::emit_stream::sift_rs_f2a_emit_stream_reset_cb,
            st_raw,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_join_call_ref_fn(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    rf: SiftScopeGranRefC,
    out: *mut SiftScopeGranRefC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_ptr3: *mut u8 = out.cast();
        unsafe {
            cube::sift_pg_cube_sift_scope_gran_ref(
                fn_ptr.cast_mut(),
                arg,
                (&raw const rf).cast_mut().cast(),
                (&raw mut a_ptr3).cast(),
                err,
            )
        }
    })
}
#[inline]
pub unsafe fn sift_f2a_src_map_gidx(
    part_gidx_map: *const u32,
    npart_gidx_map: u32,
    gidx_shift: u32,
    gidx: u32,
) -> u32 {
    unsafe {
        if part_gidx_map.is_null() {
            return gidx.wrapping_add(gidx_shift);
        }
        let map = part_gidx_map.cast::<SiftPartGidxMapC>();
        let lo = f2a_lower_bound(npart_gidx_map, gidx, |m| {
            let e = *map.add(m as usize);
            e.local_base + e.ngranules
        });
        let e = *map.add(lo as usize);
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
    unsafe { sift_mem_delete_release(cx) };
}
#[inline]
pub unsafe fn sift_f2a_mcxt_reset_release(cx: *mut HostMemCtx) {
    unsafe { sift_mem_reset_release(cx) };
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
    total_out: &mut u32,
    part_budget_out: &mut usize,
    pool_limit_out: &mut u64,
    pool_budget_out: &mut *mut SiftScopePoolBudgetC,
    output_out: &mut *mut SiftScopeWriteC,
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
        let sp = &*(*job).spec.cast::<SiftScopeBuildSpecC>();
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
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_sift_scope_merge_keys_fn(
            keys_fn.cast_mut(),
            job.cast_mut().cast(),
            slice_base.cast_mut().cast(),
            st.cast(),
            root_cx.cast(),
            arg,
            wide,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_merge_call_months_fn(
    months_fn: *const c_void,
    out: *mut SiftScopeWriteC,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_sift_scope_merge_months_fn(months_fn.cast_mut(), out.cast(), arg, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_slc_merge(
    srcs: *const *const SiftScopeMetaC,
    nsrc: u32,
    buf: *mut StringInfoDataC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *has_out = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::root::scope_api::sift_slc_merge(
                srcs.cast(),
                nsrc,
                buf.cast(),
            )
        })
    }?;
    Ok(())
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
    unsafe { sift_cf2_rt_spin_init((&raw mut (*plan).pool_lock).cast()) };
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
pub fn sift_f2a_handoff_write_cb() -> *const c_void {
    f2a_cb_ptr(4)
}
#[inline]
pub fn sift_f2a_handoff_read_cb() -> *const c_void {
    f2a_cb_ptr(5)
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
    sift_pg_base::guard::call_host(|_err| {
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
        SiftStatus::Ok
    })
}
#[inline]
pub unsafe fn sift_f2a_handoff_finish(
    hw: *mut c_void,
    len_out: *mut SiftHandoffLenC,
) -> Result<(), sift_host::SiftError> {
    let len = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::scope::store::cow::api::sift_handoff_finish(hw.cast())
        })
    }?;
    unsafe {
        *len_out.cast::<crate::scope::store::spill_handoff::CSiftHandoffLen>() = len;
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2a_handoff_writer_abort(
    hw: *mut crate::f2::scope::store::spill_handoff::CSiftHandoffWriter,
) {
    unsafe {
        let w = hw;
        sift_buffile_close_unwind((&raw mut (*w).file).cast());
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
            crate::scope::store::cow::api::sift_handoff_reader_open(
                hr,
                slot_shm.cast(),
                hlen,
                fs,
                name,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_read(
    hr: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::scope::store::cow::api::sift_handoff_read(hr, off, len, dst)
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_handoff_reader_close(
    hr: *mut crate::scope::store::spill_handoff::CSiftHandoffReader,
) {
    unsafe { crate::f2::scope::store::cow::api::sift_handoff_reader_close(hr) };
}
#[inline]
pub unsafe fn sift_f2a_handoff_delete_file(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_buf_file_delete_file_set(fs.cast(), name.cast_mut().cast(), err)
    })
}
#[inline]
pub unsafe fn sift_f2a_merge_job_range_done(
    job: *const SiftScopeMergeJobC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_range_done(job.cast_mut().cast(), err)
    })
}
#[inline]
pub unsafe fn sift_f2a_merge_job_await_ranges(
    job: *const SiftScopeMergeJobC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_await_ranges(job.cast_mut().cast(), err)
    })
}
#[inline]
pub unsafe fn sift_f2a_par_stitch_hook(
    idx: u32,
    info: *const SiftEmitStreamStitchC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        cube::sift_pg_cube_scope_par_merge_stitch_hook(info.cast_mut().cast(), idx, err)
    })
}
