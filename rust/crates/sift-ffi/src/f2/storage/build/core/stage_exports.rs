//! C-ABI exports for `stage.rs`.

use super::*;

pub extern "C" fn sift_r3_f2_stage_pool_cap(budget: usize) -> usize {
    stage_pool_cap_impl(budget)
}

pub extern "C" fn sift_r3_f2_stage_direct_spill(est_comp_bytes: f64, pool_cap: usize) -> bool {
    stage_direct_spill_impl(est_comp_bytes, pool_cap)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_begin(
    index: *mut c_void,
    f: *const CF2Rel,
    splits: *const CBuildRange,
    nparts: c_int,
    budget: usize,
    parallel: bool,
    direct_spill: bool,
    est_stage_bytes: usize,
    worker_id: c_int,
    nparticipants: c_int,
    dsa: *mut c_void,
    fileset: *mut c_void,
    slots: *mut CStageWorkerSlot,
    shared_pool_used: *mut u64,
    stats: *mut c_void,
    out: *mut *mut CF2Stage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let cur_cx = sift_r3_mcxt_current();
        let mut cx = ptr::null_mut();
        check_host(
            sift_r3_bs_allocset_create_try(cur_cx, c"sift f2 stage".as_ptr(), &mut cx, &mut eb),
            &eb,
        )?;
        sift_r3_mcxt_switch(cx);
        let res = (|| -> Result<*mut CF2Stage, SiftError> {
            let st_ptr = scope_alloc(core::mem::size_of::<CF2Stage>(), true)?.cast::<CF2Stage>();
            let st = &mut *st_ptr;
            let spec = &*f2rel_spec(f);

            st.f = f;
            sift_r3_st_rel_cut(f, st.cut.as_mut_ptr());
            if !sift_r3_st_epoch_cut_splits(st.cut.as_ptr(), spec) {
                stage_set_cut_epoch_kind(st, SIFT_EPOCH_NONE);
            }
            if stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE {
                st.epoch_rows = epoch_window_rows(spec, budget);
            }

            let nkeys = sift_r3_st_index_nkeys(index);
            let mut umatches = false;
            check_host(
                sift_r3_st_unique_order_matches_try(index, f, &mut umatches, &mut eb),
                &eb,
            )?;
            if umatches {
                st.key_spec.ncols = nkeys;
                st.key_spec.kinds = st.key_kinds.as_ptr();
                st.key_spec.nsort = nkeys;
                st.key_spec.sort_cols = st.key_order.as_ptr();
                st.key_spec.sort_without_tid = true;
                ptr::copy_nonoverlapping(
                    spec.sort_flags.as_ptr(),
                    st.key_spec.sort_flags.as_mut_ptr(),
                    nkeys as usize,
                );
                let key_cols = f.cast::<u8>().add(32).cast::<u16>();
                for k in 0..nkeys as usize {
                    st.key_order[k] = k as u16;
                    st.key_kinds[k] = *spec.kinds.add(*key_cols.add(k) as usize);
                }
            }

            st.splits = splits;
            st.nparts = nparts;
            st.budget = budget;
            st.direct_spill = direct_spill;
            st.work_cap = work_cap_mode(budget, direct_spill);
            st.pool_cap = if direct_spill {
                0
            } else {
                stage_pool_cap_impl(budget)
            };
            st.shared_pool_used = shared_pool_used;
            if !direct_spill && parallel && nparticipants > 1 {
                let np = nparticipants as usize;
                let maint_cap = (sift_r3_st_mem_maint_kb() * 1024 * 3 / 4).max(64 * 1024);
                let total_pool = (st.pool_cap.saturating_mul(np)).min(maint_cap);
                let per_worker = total_pool / np;
                if st.budget > per_worker {
                    st.work_cap = st.work_cap.max((st.budget / 2).min(st.budget - per_worker));
                }
                st.pool_cap = if !shared_pool_used.is_null() {
                    total_pool
                } else {
                    per_worker.max(64 * 1024)
                };
            }
            st.parallel = parallel;
            st.keys_cover_order =
                spec.nsort <= (SIFT_BOUND_COMPS as c_int) && spec_int_keys(spec) == spec.nsort;
            st.worker_id = worker_id;
            st.nparticipants = nparticipants;
            st.dsa = dsa;
            st.fileset = fileset;
            st.slots = slots;
            #[cfg(feature = "testing")]
            {
                st.stats = stats;
            }
            #[cfg(not(feature = "testing"))]
            let _ = stats;
            sift_r3_st_stats_set_cur(stats);
            st.cx = cx;
            if !parallel && !direct_spill {
                let mut pcx = ptr::null_mut();
                check_host(
                    sift_r3_bs_allocset_create_try(
                        cx,
                        c"sift f2 stage pool".as_ptr(),
                        &mut pcx,
                        &mut eb,
                    ),
                    &eb,
                )?;
                st.pool_cx = pcx;
            }
            {
                let participants = (nparticipants.max(1)) as usize;
                let bucket_bytes = (participants * (512 * 1024)).max(1 << 20);
                let max_b = SIFT_STAGE_DIRECT_BUCKETS
                    .min((nparts as usize) / participants)
                    .min(budget / (128 * 1024));
                st.nbuckets = max_b.min(est_stage_bytes / bucket_bytes).max(1) as c_int;
            }
            st.spill_buckets = scope_alloc((st.nbuckets.max(1) as usize) * 8, true)?.cast();
            if parallel {
                let mut dp = INVALID_DSA_POINTER;
                check_host(
                    sift_r3_st_dsa_alloc0_try(
                        dsa,
                        (nparts as usize) * core::mem::size_of::<CStageHead>(),
                        &mut dp,
                        &mut eb,
                    ),
                    &eb,
                )?;
                st.heads = sift_r3_bs_dsa_get_address(dsa, dp).cast();
                (*slots.add(worker_id as usize)).heads_dp = dp;
            } else {
                st.heads =
                    scope_alloc((nparts as usize) * core::mem::size_of::<CStageHead>(), true)?
                        .cast();
            }
            sb_init(&mut st.slice_buf)?;
            let mut p1 = ptr::null_mut();
            check_host(
                sift_r3_p1_summary_begin(f, budget, (worker_id as u64) + 1, &mut p1, &mut eb),
                &eb,
            )?;
            st.p1 = p1.cast();
            Ok(st_ptr)
        })();
        sift_r3_mcxt_switch(cur_cx);
        *out = res?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_work_full(
    st: *const CF2Stage,
    rb: *const CRowBuf,
) -> bool {
    // SAFETY: `st` and `rb` are valid.
    unsafe { stage_rowbuf_used(&*rb) >= ((*st).work_cap as u64) || sift_r3_st_rowbuf_at_cap(rb, 0) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_spill_bucket_name(
    buf: *mut c_char,
    len: usize,
    bucket_id: c_int,
    worker_id: c_int,
) {
    if len == 0 {
        return;
    }
    let name = format_bucket_name(bucket_id, worker_id);
    let n = name.iter().position(|&b| b == 0).unwrap_or(31).min(len - 1);
    // SAFETY: `buf` has at least `len` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr(), buf.cast::<u8>(), n);
        *buf.add(n) = 0;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_drop_bucket(
    st: *mut CF2Stage,
    bucket_id: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        stage_drop_bucket_impl(&mut *st, bucket_id)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_spilled(st: *const CF2Stage, part: c_int) -> bool {
    // SAFETY: `st` is valid.
    unsafe { stage_spilled_impl(&*st, part) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_claim_order(
    st: *const CF2Stage,
    order: *mut u32,
    rem: *mut u32,
) {
    // SAFETY: `st`, `order`, `rem` are valid.
    unsafe { stage_claim_order_impl(&*st, order, rem) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_plan_claims(
    st: *const CF2Stage,
    claims: *mut CStageClaims,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let s = &*st;
        let cl = &mut *claims;
        let mut eb = SiftErrBuf::zeroed();
        let mut dp = INVALID_DSA_POINTER;
        check_host(
            sift_r3_bs_dsa_alloc_try(s.dsa, (s.nparts as usize) * 4, &mut dp, &mut eb),
            &eb,
        )?;
        let order = sift_r3_bs_dsa_get_address(s.dsa, dp).cast::<u32>();
        let mut rem = [0u32; SIFT_STAGE_DIRECT_BUCKETS];
        stage_claim_order_impl(s, order, rem.as_mut_ptr());
        cl.next.store(0, Ordering::Relaxed);
        for (b, &r) in rem.iter().enumerate() {
            cl.bucket_rem[b].store(r, Ordering::Relaxed);
        }
        sift_r3_st_stats_first_claim(s, *order as u64);
        cl.order = dp;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_stats_add_spill(
    st: *mut CF2Stage,
    bytes: u64,
    files: u64,
    slices: u64,
) {
    // SAFETY: `st` is valid.
    unsafe { sift_r3_st_stats_add_spill(st, bytes, files, slices, true) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_free_slice(
    st: *mut CF2Stage,
    slice: *const CStageSlice,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe { stage_free_slice_impl(&mut *st, &*slice) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_flush_work`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_flush_work(
    p_0: *mut CF2Stage,
    p_1: *mut CRowBuf,
    p_2: *const CPendDelRec,
    p_3: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_stage_flush_work(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_f2_stage_flush_work(
    st_ptr: *mut CF2Stage,
    rb_ptr: *mut CRowBuf,
    ended: *const CPendDelRec,
    nended: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let st = &mut *st_ptr;
        let rb = &*rb_ptr;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(st.cx);
        let res = (|| -> Result<(), SiftError> {
            if rb.n == 0 {
                return Ok(());
            }
            let mut eb = SiftErrBuf::zeroed();
            if !st.p1.is_null() {
                check_host(
                    sift_r3_p1_summary_observe_rowbuf(st.p1.cast(), rb_ptr, &mut eb),
                    &eb,
                )?;
            }
            if rb.n > st.perm_cap {
                let bytes = ((rb.max as usize) + (st.epoch_rows as usize)) * 4;
                let p = if !st.perm.is_null() {
                    let q = sift_host_realloc(st.perm.cast(), ptr::null_mut(), bytes, &mut eb);
                    if q.is_null() {
                        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                    }
                    q.cast::<c_int>()
                } else {
                    scope_alloc(bytes, false)?.cast::<c_int>()
                };
                st.perm = p;
                st.perm_cap = rb.max;
            }
            let spec = f2rel_spec(st.f);
            check_host(
                sift_r3_st_rowbuf_sort_perm_try(rb_ptr, spec, st.perm, &mut eb),
                &eb,
            )?;
            let epoch_perm = if st.epoch_rows > 0 {
                st.perm.add(st.perm_cap as usize)
            } else {
                ptr::null_mut()
            };
            let mut dh = CStageDelHash {
                ended: ptr::null(),
                slots: ptr::null_mut(),
                mask: 0,
            };
            if nended > 0 {
                check_host(
                    sift_r3_stage_del_hash_build(ended, nended, &mut dh, &mut eb),
                    &eb,
                )?;
            }
            let flush_res = (|| -> Result<(), SiftError> {
                let mut cur_lo = 0;
                for p in 0..st.nparts {
                    if cur_lo >= rb.n {
                        break;
                    }
                    let hi = if p + 1 < st.nparts {
                        sift_stage_find_split_perm(
                            rb_ptr,
                            st.perm,
                            cur_lo,
                            rb.n,
                            (*st.splits.add((p + 1) as usize)).lo.as_ptr(),
                        )
                    } else {
                        rb.n
                    };
                    while cur_lo < hi {
                        let n = if !epoch_perm.is_null() {
                            (hi - cur_lo).min(st.epoch_rows)
                        } else {
                            hi - cur_lo
                        };
                        check_host(sift_host_check_interrupts(&mut eb), &eb)?;
                        store_run(st, rb, &dh, p, cur_lo, n, epoch_perm)?;
                        cur_lo += n;
                    }
                }
                Ok(())
            })();
            if !dh.slots.is_null() {
                scope_free(dh.slots.cast());
            }
            flush_res
        })();
        sift_r3_mcxt_switch(old);
        res
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_scan_done`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_scan_done(p_0: *mut CF2Stage) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_stage_scan_done(p_0, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_f2_stage_scan_done(
    st_ptr: *mut CF2Stage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        crate::r3_f2_gp_ffi::build_ffi::stage_abi::sift_r3_st_phase_visit(2);
        let st = &mut *st_ptr;
        if !st.perm.is_null() {
            scope_free(st.perm.cast());
            st.perm = ptr::null_mut();
            st.perm_cap = 0;
        }
        if !st.slice_buf.data.is_null() {
            scope_free(st.slice_buf.data.cast());
            st.slice_buf = CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            };
        }
        if !st.dels_tmp.is_null() {
            scope_free(st.dels_tmp.cast());
            st.dels_tmp = ptr::null_mut();
            st.dels_cap = 0;
        }
        if !st.parallel {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        if !st.p1.is_null() && st.worker_id != 0 {
            let mut p1_blob = ptr::null_mut();
            let mut p1_len = 0usize;
            check_host(
                sift_r3_p1_summary_serialize(st.p1.cast(), &mut p1_blob, &mut p1_len, &mut eb),
                &eb,
            )?;
            let mut dp = INVALID_DSA_POINTER;
            let alloc_st = sift_r3_bs_dsa_alloc_try(st.dsa, p1_len, &mut dp, &mut eb);
            if alloc_st != SiftStatus::Ok {
                scope_free(p1_blob);
                return Err(err_from_buf(alloc_st, &eb));
            }
            ptr::copy_nonoverlapping(
                p1_blob.cast::<u8>(),
                sift_r3_bs_dsa_get_address(st.dsa, dp).cast::<u8>(),
                p1_len,
            );
            scope_free(p1_blob);
            let slot = &mut *st.slots.add(st.worker_id as usize);
            slot.p1_dp = dp;
            slot.p1_len = p1_len;
            sift_r3_st_p1_free(st.p1);
            st.p1 = ptr::null_mut();
        }
        for b in 0..st.nbuckets as usize {
            let bf = *st.spill_buckets.add(b);
            if !bf.is_null() {
                check_host(sift_r3_st_buffile_export_close_try(bf, &mut eb), &eb)?;
                *st.spill_buckets.add(b) = ptr::null_mut();
                (*st.slots.add(st.worker_id as usize)).spilled = true;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_set_shared_codecs(
    st_ptr: *mut CF2Stage,
    sc: *mut c_void,
) {
    // SAFETY: `st_ptr` is a valid `SiftF2Stage`.
    unsafe {
        let st = &mut *st_ptr;
        if !st.p1.is_null() {
            sift_r3_st_p1_free(st.p1);
            st.p1 = ptr::null_mut();
        }
        st.shared_codecs = sc;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_dsa(st: *const CF2Stage) -> *mut c_void {
    // SAFETY: `st` is valid.
    unsafe { (*st).dsa }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_p1_summary(st: *const CF2Stage) -> *mut c_void {
    // SAFETY: `st` is valid.
    unsafe { (*st).p1 }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_close(st_ptr: *mut CF2Stage, unwind: bool) {
    // SAFETY: `st_ptr` is null or a valid `SiftF2Stage`.
    unsafe {
        if st_ptr.is_null() {
            return;
        }
        let st = &mut *st_ptr;
        sift_r3_st_stats_set_cur(ptr::null_mut());
        if !st.spill_buckets.is_null() {
            for b in 0..st.nbuckets as usize {
                sift_r3_st_buffile_close_slot(st.spill_buckets.add(b), unwind);
            }
        }
        for r in 0..2 {
            sift_r3_st_buffile_close_slot(&mut st.reduce.files[r], unwind);
        }
        if !st.p1.is_null() {
            sift_r3_st_p1_free(st.p1);
            st.p1 = ptr::null_mut();
        }
        if !st.shared_codecs.is_null() {
            sift_r3_st_shared_codecs_free(st.shared_codecs);
            st.shared_codecs = ptr::null_mut();
        }
        let freed = st.pool_used.max(sift_r3_p1_ctx_mem_allocated(st.cx));
        let cx = st.cx;
        sift_r3_rb_ctx_delete(cx);
        sift_r3_p1_mem_release_os(freed);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_stage_next`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_next(
    p_0: *const CF2Stage,
    p_1: *mut CStageSliceIter,
) -> *const CStageSlice {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), core::ptr::null(), |out, eb| {
            sift_r3_stage_next(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_stage_next(
    st: *const CF2Stage,
    it: *mut CStageSliceIter,
    out: *mut *const CStageSlice,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        *out = stage_next_impl(&*st, &mut *it)?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_collect_slices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_collect_slices(
    p_0: *const CF2Stage,
    p_1: c_int,
    p_2: *mut *mut CStageSlice,
    p_3: *mut u64,
    p_4: *mut u64,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_f2_stage_collect_slices(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_f2_stage_collect_slices(
    st: *const CF2Stage,
    part_idx: c_int,
    out: *mut *mut CStageSlice,
    total_rows_out: *mut u64,
    est_bytes_out: *mut u64,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        *n_out = stage_collect_slices_impl(&*st, part_idx, out, total_rows_out, est_bytes_out)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_spill_bucket_name(
    buf: *mut c_char,
    len: usize,
    bucket_id: c_int,
    worker_id: c_int,
) {
    unsafe { sift_r3_stage_spill_bucket_name(buf, len, bucket_id, worker_id) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_spilled(st: *const CF2Stage, part: c_int) -> bool {
    unsafe { sift_r3_stage_spilled(st, part) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_claim_order(
    st: *const CF2Stage,
    order: *mut u32,
    rem: *mut u32,
) {
    unsafe { sift_r3_f2_stage_claim_order(st, order, rem) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_set_shared_codecs(st: *mut CF2Stage, sc: *mut c_void) {
    unsafe { sift_r3_f2_stage_set_shared_codecs(st, sc) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_dsa(st: *const CF2Stage) -> *mut c_void {
    unsafe { sift_r3_f2_stage_dsa(st) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_p1_summary(st: *const CF2Stage) -> *mut c_void {
    unsafe { sift_r3_f2_stage_p1_summary(st) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_end(st: *mut CF2Stage) {
    unsafe { sift_r3_f2_stage_close(st, false) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_abort(st: *mut CF2Stage) {
    unsafe { sift_r3_f2_stage_close(st, true) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_cursor_cmp_tail(
    a: *const crate::r3_f2_gp_ffi::build_ffi::CStageSliceCursor,
    b: *const crate::r3_f2_gp_ffi::build_ffi::CStageSliceCursor,
    keys_cover_order: bool,
) -> c_int {
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::stage_cursor::stage_cursor_exports::sift_r3_f2_stage_cursor_cmp_tail(
            a,
            b,
            keys_cover_order,
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_own_fds(budget: usize, k: c_int) -> c_int {
    crate::r3_f2_gp_ffi::build_ffi::stage_merge::sift_r3_f2_stage_own_fds(budget, k)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_merge_fanin(
    st: *const CF2Stage,
    slices: *const CStageSlice,
    k: c_int,
    any_spilled: bool,
) -> c_int {
    unsafe {
        crate::r3_f2_gp_ffi::build_ffi::stage_merge::sift_r3_f2_stage_merge_fanin(
            st,
            slices,
            k,
            any_spilled,
        )
    }
}
