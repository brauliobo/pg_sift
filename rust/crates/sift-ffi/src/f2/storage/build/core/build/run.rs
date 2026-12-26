//! Split submodule of `build`.

use super::*;

pub(super) unsafe fn write_part_rb(
    b: CBuildPtr,
    rb: *mut CRowBuf,
    flags: u32,
) -> Result<(), SiftError> {
    // SAFETY: `b` and `rb` are valid.
    unsafe {
        let f = b.f();
        let spec = f2rel_spec(f);
        let cols = scope_alloc(
            ((*f).ncols as usize) * core::mem::size_of::<CColIn>(),
            false,
        )?
        .cast::<CColIn>();
        crate::guard::host_try(|eb| {
            sift_r3_bld_rowbuf_cluster_try(rb, spec, SIFT_TIER_COLD_L2, eb)
        })?;
        let mut rows: CRows = core::mem::zeroed();
        crate::guard::host_try(|eb| sift_r3_bs_rowbuf_rows_try(rb, cols, spec, &mut rows, eb))?;
        rows.part_flags = flags;
        rows.derived = b.derived_ptr().cast_mut();
        rows.bulk_tail = true;
        let nw = *b_nwritten(b) as usize;
        if nw >= SIFT_PARTLIST_CAP {
            return Err(corrupt_err(
                "a build commits its parts before the list of them is full",
            ));
        }
        let pid = (*(*b.splits()).add(*b_range(b) as usize)).id as u32;
        let pgen = next_gen(b)?;
        let mut desc: CPartDesc = core::mem::zeroed();
        crate::guard::host_try(|eb| {
            sift_r3_bld_part_write_rows_try(
                b.index(),
                pid,
                pgen,
                SIFT_MAX_PART_LEVEL,
                SIFT_TIER_COLD_L2,
                &rows,
                &mut desc,
                eb,
            )
        })?;
        *b_written(b).add(nw) = desc;
        *b.parts_written() += 1;
        let nbytes = *(&desc as *const CPartDesc)
            .cast::<u8>()
            .add(72)
            .cast::<u64>();
        *b_tiny(b) |= nbytes <= SIFT_PACKED_SLOT_MAX_BYTES;
        *b_nwritten(b) = (nw + 1) as c_int;
        if nw + 1 == SIFT_PARTLIST_CAP {
            commit_written(b, false)?;
        }
        Ok(())
    }
}

pub(super) unsafe fn write_run(b: CBuildPtr) -> Result<(), SiftError> {
    // SAFETY: `b` is valid.
    unsafe {
        if (**b_rb(b)).n == 0 {
            return Ok(());
        }
        let mut cut = [0u8; 40];
        sift_r3_st_rel_cut(b.f(), cut.as_mut_ptr());
        let epoch_kind = *cut.as_ptr().add(20).cast::<c_int>();
        let spec = f2rel_spec(b.f());

        sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
        crate::guard::host_try(|eb| sift_r3_bld_gate_write_try(eb))?;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(*b_runcx(b));
        let res = (|| -> Result<(), SiftError> {
            if !*b_presorted(b) {
                crate::guard::host_try(|eb| sift_r3_bld_rowbuf_sort_try(*b_rb(b), spec, eb))?;
            }
            let cuts_split =
                epoch_kind != SIFT_EPOCH_NONE && sift_r3_st_epoch_cut_splits(cut.as_ptr(), spec);
            let mut es: CEpochSink = core::mem::zeroed();
            let mut single_ep = 0i64;
            let mut did_split = false;
            if cuts_split {
                crate::guard::host_try(|eb| {
                    sift_r3_bld_epoch_split_try(
                        cut.as_ptr(),
                        spec,
                        *b_rb(b),
                        &mut es,
                        *b_runcx(b),
                        &mut single_ep,
                        &mut did_split,
                        eb,
                    )
                })?;
            }
            if did_split {
                for i in 0..es.nbuckets as usize {
                    let item = &*es.items.add(i);
                    if !item.rb.is_null() && (*item.rb).n > 0 {
                        let ep_flag = sift_r3_st_epoch_part_flag(cut.as_ptr(), item.epoch_id);
                        write_part_rb(b, item.rb, SIFT_PART_FLAG_BUILT | ep_flag)?;
                        sift_r3_bs_rowbuf_free(item.rb);
                    }
                }
            } else {
                let ep_flag = if cuts_split {
                    sift_r3_st_epoch_part_flag(cut.as_ptr(), single_ep)
                } else {
                    0
                };
                write_part_rb(b, *b_rb(b), SIFT_PART_FLAG_BUILT | ep_flag)?;
            }
            if *b_nended(b) > 0 {
                commit_written(b, true)?;
            }
            Ok(())
        })();
        let run_freed = sift_r3_p1_ctx_mem_allocated(*b_runcx(b));
        sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_reset(*b_runcx(b));
        if let Err(e) = res {
            sift_r3_p1_mem_release_os(run_freed);
            return Err(e);
        }
        reset_rowbuf(b)?;
        sift_r3_p1_mem_release_os(run_freed);
        Ok(())
    }
}

pub(super) unsafe fn add_ended(b: CBuildPtr, del: CPendDelRec) -> Result<(), SiftError> {
    // SAFETY: `b` is valid.
    unsafe {
        if *b_nended(b) == *b_capended(b) {
            let cap = (*b_capended(b) * 2).max(256);
            let bytes = (cap as usize) * core::mem::size_of::<CPendDelRec>();
            let mut eb = SiftErrBuf::zeroed();
            let p = if !(*b_ended(b)).is_null() {
                let q = sift_host_realloc((*b_ended(b)).cast(), ptr::null_mut(), bytes, &mut eb);
                if q.is_null() {
                    return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                }
                q.cast::<CPendDelRec>()
            } else {
                crate::f2::storage::common::mcxt_alloc(b.cx(), bytes, false)?.cast::<CPendDelRec>()
            };
            *b_ended(b) = p;
            *b_capended(b) = cap;
        }
        let idx = *b_nended(b) as usize;
        *(*b_ended(b)).add(idx) = del;
        *b_nended(b) += 1;
        (**b_rb(b)).mem_bytes += core::mem::size_of::<CPendDelRec>() as u64;
        Ok(())
    }
}

pub(super) unsafe fn flush_stage_work(b: CBuildPtr) -> Result<(), SiftError> {
    // SAFETY: `b` and `b.stage` are valid.
    unsafe {
        let rb = *b_rb(b);
        if rb.is_null() || (*rb).n == 0 {
            return Ok(());
        }
        let alloc_bytes = (*rb).mem_bytes as usize;
        crate::guard::host_try(|eb| {
            sift_r3_f2_stage_flush_work((*b.stage()).cast(), rb, *b_ended(b), *b_nended(b), eb)
        })?;
        *b_nended(b) = 0;
        build_rowbuf_reset_impl(rb);
        crate::guard::host_try(|eb| sift_r3_bs_shred_reset_keys_try(b.index(), eb))?;
        if alloc_bytes > (*rb).mem_bytes as usize {
            sift_r3_p1_mem_release_os(alloc_bytes - (*rb).mem_bytes as usize);
        }
        Ok(())
    }
}

pub(super) fn build_part_target_bytes(budget: usize) -> f64 {
    ((budget as f64) / 2.0).clamp(SIFT_BUILD_PART_FLOOR_BYTES, SIFT_BUILD_TARGET_PART_BYTES)
}

pub(super) fn build_sample_capacity(est_bytes: f64, budget: usize) -> c_int {
    let part_target = build_part_target_bytes(budget);
    let mem_cap = ((budget / (4 * SIFT_BOUND_BYTES)) as u64).max(64);
    let max_cap = SIFT_BUILD_MAX_PARTS * 2;
    let mut want = SIFT_BUILD_SAMPLE_ROWS;
    let est_parts = (est_bytes / part_target).ceil();
    if est_parts > (SIFT_BUILD_SAMPLE_ROWS / 2) as f64 {
        let scaled = if est_parts >= SIFT_BUILD_MAX_PARTS as f64 {
            max_cap
        } else {
            (est_parts as u64) * 2
        };
        want = want.max(scaled);
    }
    want.min(max_cap).min(mem_cap) as c_int
}

pub(super) fn build_target_parts(
    est_comp_bytes: f64,
    est_mem_bytes: f64,
    tuples: f64,
    budget: usize,
    nparticipants: c_int,
    mem_bpr: f64,
    capacity: c_int,
) -> c_int {
    let part_target = build_part_target_bytes(budget);
    let max_parts = (SIFT_BUILD_MAX_PARTS as usize)
        .min((capacity / 2) as usize)
        .min(MAX_ALLOC_SIZE / core::mem::size_of::<CBuildRange>()) as c_int;
    if max_parts < 2 {
        return 1;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let grows = unsafe { sift_r3_bs_granule_rows() } as f64;
    let mut target = (est_comp_bytes / part_target)
        .ceil()
        .max(2.0)
        .min(max_parts as f64) as c_int;
    if nparticipants > 1 && tuples >= (nparticipants as f64) * grows {
        let cap_t = (tuples / grows).min(max_parts as f64) as c_int;
        target = target.max((nparticipants * 2).min(cap_t));
    }
    if nparticipants > 1 && (budget as f64) < 2.0 * mem_bpr * grows && tuples >= 2.0 * grows {
        let a = (est_mem_bytes / ((budget as f64) * 0.9))
            .ceil()
            .min(max_parts as f64) as c_int;
        let b = (tuples / (grows / 2.0)).min(max_parts as f64) as c_int;
        target = target.max(a.min(b));
    }
    target.min(max_parts)
}

pub(crate) unsafe fn build_sample_plan(
    heap: *mut c_void,
    budget: usize,
    concurrent: bool,
) -> Result<CColSample, SiftError> {
    // SAFETY: `heap` is a valid Relation.
    unsafe {
        let mut pages = 0u32;
        let mut tuples = 0.0f64;
        let mut toast_pages = 0u32;
        crate::guard::host_try(|eb| {
            sift_r3_bld_sample_plan_try(heap, &mut pages, &mut tuples, &mut toast_pages, eb)
        })?;
        let cap = build_sample_capacity(
            ((pages as f64) + (toast_pages as f64)) * (BLCKSZ as f64),
            budget,
        );
        let page_budget = if concurrent {
            (((pages as u64) * 7 / 100) as u32).max(1)
        } else {
            pages
        };
        let nranges = page_budget.min(SIFT_BUILD_SAMPLE_RANGES) as c_int;
        Ok(CColSample {
            pages,
            page_budget,
            tuples,
            capacity: cap,
            nranges,
            _pad: 0,
            rows: ptr::null_mut(),
        })
    }
}

pub(super) unsafe fn build_ranges(
    b: CBuildPtr,
    info: *mut c_void,
    plan: &CColSample,
) -> Result<(), SiftError> {
    // SAFETY: `b` and `info` are valid.
    unsafe {
        let spec = &*f2rel_spec(b.f());
        if spec_int_keys(spec) == 0 || plan.pages == 0 || plan.tuples < 2.0 {
            return Ok(());
        }
        sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
        let mut eb = SiftErrBuf::zeroed();
        let mut sample_cx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            sift_r3_bs_allocset_create_try(
                b.cx(),
                c"sift f2 build sample".as_ptr(),
                &mut sample_cx,
                eb,
            )
        })?;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(sample_cx);

        let res = (|| -> Result<(), SiftError> {
            let split_keys = scope_alloc((plan.capacity as usize) * SIFT_BOUND_BYTES, false)?
                .cast::<[u8; SIFT_BOUND_BYTES]>();
            let mut srb = ptr::null_mut();
            crate::guard::host_try(|eb| sift_r3_bs_rowbuf_new_try(spec, &mut srb, eb))?;
            let mut sample = CBuildSample {
                bs: b.0,
                split_keys,
                rb: srb,
                rb_cap: ((*b.budget() as usize) / 8).min(32 << 20),
                n: 0,
                cur_range: 0,
                nranges: plan.nranges,
                last_range: 0,
                inversions: 0,
                boundary_inversion: false,
                last: [0u8; SIFT_BOUND_BYTES],
            };
            let visit_res =
                sift_r3_bld_sample_visit_try(b.heap(), info, plan, &mut sample, sample_cx, &mut eb);
            if visit_res != SiftStatus::Ok {
                sift_r3_bs_rowbuf_free(sample.rb);
                return Err(err_from_buf(visit_res, &eb));
            }
            sift_r3_bld_progress_build_count(sample.n, plan.capacity);

            let (mem_bpr, comp_bpr) = if (*sample.rb).n > 0 && sample.n >= 2 {
                let srb_ref = &*sample.rb;
                let used_mem = srb_ref.mem_bytes
                    - ((srb_ref.max - srb_ref.n) as u64) * (srb_ref.row_slot_bytes as u64);
                let mb = ((used_mem as f64) / (srb_ref.n as f64)).max(1.0);
                crate::guard::host_try(|eb| sift_r3_bld_rowbuf_sort_try(sample.rb, spec, eb))?;
                let mut mlen = 0usize;
                crate::guard::host_try(|eb| sift_r3_stage_measure_slice(sample.rb, &mut mlen, eb))?;
                let cb = ((mlen as f64) / (srb_ref.n as f64)).max(1.0);
                (mb, cb)
            } else {
                (0.0, 0.0)
            };
            let freed = (*sample.rb).mem_bytes as usize;
            sift_r3_bs_rowbuf_free(sample.rb);
            crate::guard::host_try(|eb| sift_r3_bs_shred_reset_keys_try(b.index(), eb))?;
            sift_r3_p1_mem_release_os(freed);

            if mem_bpr == 0.0 {
                return Ok(());
            }
            let est_mem_bytes = plan.tuples * mem_bpr;
            let est_comp_bytes = plan.tuples * comp_bpr;
            *b_est_comp_bytes(b) = est_comp_bytes;
            let maint_cap = (sift_r3_st_mem_maint_kb() as f64) * 1024.0 * 0.75;
            let total_work_budget =
                maint_cap.min((*b.budget() as f64) * (*b.nparticipants() as f64));
            if est_mem_bytes <= total_work_budget {
                return Ok(());
            }
            if !sample.boundary_inversion && sample.inversions * 200 <= sample.n {
                sift_r3_bld_stats_monotonic();
                return Ok(());
            }
            let pool_cap = stage_pool_cap_impl(*b.budget() as usize);
            let total_pool_cap = maint_cap.min((pool_cap as f64) * (*b.nparticipants() as f64));
            let est_spill = (est_comp_bytes * 1.25 + plan.tuples * 3.0 - total_pool_cap).max(0.0);
            let tfl = sift_r3_st_temp_file_limit();
            if tfl >= 0 && est_spill > (tfl as f64) * 1024.0 {
                return Ok(());
            }
            let target = build_target_parts(
                est_comp_bytes * 0.70,
                est_mem_bytes,
                plan.tuples,
                *b.budget() as usize,
                *b.nparticipants(),
                mem_bpr,
                plan.capacity,
            );
            if target < 2 {
                return Ok(());
            }
            let keys_slice = core::slice::from_raw_parts_mut(sample.split_keys, sample.n as usize);
            keys_slice.sort_unstable();
            let mut bounds: Vec<[u8; SIFT_BOUND_BYTES]> = Vec::with_capacity(target as usize);
            for i in 1..target {
                let idx = ((i as i64) * (sample.n as i64) / (target as i64)) as usize;
                let key = &keys_slice[idx];
                let prev = if let Some(last_b) = bounds.last() {
                    last_b
                } else {
                    &keys_slice[0]
                };
                if key > prev {
                    bounds.push(*key);
                    *b.ranges() += 1;
                }
            }
            if *b.ranges() > 1 {
                let mut id = 0u64;
                crate::guard::host_try(|eb| {
                    sift_r3_bld_manifest_split_empty_try(
                        b.index(),
                        bounds.as_ptr(),
                        (*b.ranges()) - 1,
                        &mut id,
                        eb,
                    )
                })?;
                let old_sz = core::mem::size_of::<CBuildRange>();
                let new_sz = (*b.ranges() as usize) * old_sz;
                let mut eb = SiftErrBuf::zeroed();
                let new_splits = sift_host_realloc(
                    (*b.splits()).cast_mut().cast(),
                    ptr::null_mut(),
                    new_sz,
                    &mut eb,
                );
                if new_splits.is_null() {
                    return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                }
                if new_sz > old_sz {
                    ptr::write_bytes(new_splits.cast::<u8>().add(old_sz), 0, new_sz - old_sz);
                }
                let sp = new_splits.cast::<CBuildRange>();
                *b.splits() = sp;
                for i in 1..(*b.ranges() as usize) {
                    (*sp.add(i)).id = id;
                    id += 1;
                    (*sp.add(i)).lo = bounds[i - 1];
                }
            }
            Ok(())
        })();

        sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_delete(sample_cx);
        res
    }
}

pub(super) unsafe fn serial_end(b_raw: *mut u8, outer: u32, unwind: bool) {
    // SAFETY: `b_raw` is null or a valid `SiftF2Build`.
    unsafe {
        if !b_raw.is_null() {
            let b = CBuildPtr(b_raw);
            if unwind {
                sift_r3_bld_derived_view_end(b.derived_ptr().cast_mut());
            }
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_r3_f2_build_abort_ranged(b_raw.cast(), &mut eb);
            let _ = sift_r3_f2_build_drop(b_raw.cast(), unwind, &mut eb);
        }
        sift_r3_bld_set_col_building(outer);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_build_cb(
    bs: *mut c_void,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    tuple_is_alive: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let b = CBuildPtr(bs.cast());
        if !(*b_unique(b)).is_null() && tuple_is_alive {
            crate::guard::host_try(|eb| {
                sift_r3_bld_unique_add_try(*b_unique(b), values, isnull, eb)
            })?;
        }
        let mut del = CPendDelRec {
            tid: 0,
            xmax: 0,
            cmax: 0,
        };
        let mut xmin = FROZEN_TRANSACTION_ID;
        let mut cmin = 0u32;
        if !tuple_is_alive {
            let mut held = false;
            crate::guard::host_try(|eb| {
                sift_r3_bld_read_ended_try(
                    b.heap(),
                    tid,
                    &mut xmin,
                    &mut cmin,
                    &mut del,
                    &mut held,
                    eb,
                )
            })?;
            if !held {
                return Ok(());
            }
        }
        let mut key = [0u8; SIFT_BOUND_BYTES];
        let tid64 = shred_f2_row(b, tid, values, isnull, &mut key)?;
        if del.xmax != 0 {
            add_ended(b, del)?;
        }
        push_shredded_row(b, *b_rb(b), tid64, xmin, cmin, &key)?;
        sift_r3_rb_ctx_reset(*b_rowcxt(b));
        *b_rows(b) += 1;
        sift_r3_bld_f2_progress_row(b_tick(b));
        if !(*b.stage()).is_null() {
            if sift_r3_f2_stage_work_full((*b.stage()).cast(), *b_rb(b)) {
                flush_stage_work(b)?;
            }
        } else if run_full(b) {
            write_run(b)?;
            sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SCAN);
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn shred_f2_row(
    b: CBuildPtr,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    key: &mut [u8; SIFT_BOUND_BYTES],
) -> Result<u64, SiftError> {
    let mut tid64 = 0u64;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_bld_f2_row_try(
                b.index(),
                b.f(),
                *b_rowcxt(b),
                tid,
                values,
                isnull,
                *b_cells(b),
                *b_elem(b),
                key.as_mut_ptr(),
                &mut tid64,
                eb,
            )
        }
    })?;
    Ok(tid64)
}

unsafe fn push_shredded_row(
    b: CBuildPtr,
    rb: *mut CRowBuf,
    tid64: u64,
    xmin: u32,
    cmin: u32,
    key: &[u8; SIFT_BOUND_BYTES],
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_st_rowbuf_add_try(
                rb,
                tid64,
                xmin,
                cmin,
                0,
                key.as_ptr(),
                *b_cells(b),
                (*b_elem(b)).cast(),
                eb,
            )
        }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_build_sample_row(
    sample_ptr: *mut CBuildSample,
    tid: *const c_void,
    values: *const c_void,
    isnull: *const bool,
    range: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let sample = &mut *sample_ptr;
        sample.cur_range = range;
        let b = CBuildPtr(sample.bs);
        let mut spec = *f2rel_spec(b.f());
        let mut key = [0u8; SIFT_BOUND_BYTES];
        let range_cap =
            (sample.rb_cap as u64) * ((sample.cur_range + 1) as u64) / (sample.nranges as u64);
        if (*sample.rb).mem_bytes < range_cap && !sift_r3_st_rowbuf_at_cap(sample.rb, 0) {
            let tid64 = shred_f2_row(b, tid, values, isnull, &mut key)?;
            push_shredded_row(b, sample.rb, tid64, FROZEN_TRANSACTION_ID, 0, &key)?;
        } else {
            crate::guard::host_try(|eb| {
                sift_r3_bld_f2_key_of_try(
                    b.index(),
                    b.f(),
                    *b_cells(b),
                    tid,
                    values,
                    isnull,
                    key.as_mut_ptr(),
                    eb,
                )
            })?;
        }
        if sample.n > 0 && key < sample.last {
            sample.inversions += 1;
            sample.boundary_inversion |= sample.last_range != sample.cur_range;
        }
        sample.last = key;
        sample.last_range = sample.cur_range;
        spec.nsort = 1;
        sift_r3_bld_row_key_prefix(
            &spec,
            *b_cells(b),
            (*sample.split_keys.add(sample.n as usize)).as_mut_ptr(),
        );
        sample.n += 1;
        sift_r3_rb_ctx_reset(*b_rowcxt(b));
        Ok(())
    })
}
