use super::run_writer::em_close_runs;
use super::spill::{EmSink, em_merge, em_write_run};
use super::*;

/// FFI entrypoint for `sift_em_get`.
///
/// # Safety
/// `a` and `slot_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_get(
    a: *mut SiftEntityMonthAccC,
    mut k: EmKeyC,
    part_ok: bool,
    slot_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*slot_out` and borrows `a`.
    let ar = unsafe {
        *slot_out = ptr::null_mut();
        &mut *a
    };
    if ar.sparse {
        return SiftStatus::Ok;
    }
    if ar.drop_part_id {
        k.part_id = 0;
    }
    if ar.last_valid
        && ar.last_idx < ar.n
        && ar.last_key.entity_id == k.entity_id
        && ar.last_key.month_id == k.month_id
        && ar.last_key.is_excl == k.is_excl
        && ar.last_key.part_id == k.part_id
    {
        // SAFETY: records cache hit and returns cached slot.
        unsafe {
            sift_f2a_em_test_note_slot_cache_hit();
            *slot_out = em_slot_at(ar, ar.last_idx);
        }
        return SiftStatus::Ok;
    }
    if ar.ht_cap == 0 {
        // SAFETY: initializes hash table.
        crate::try_status!(unsafe { sift_rs_f2a_em_rehash(a, 256, err) });
    }
    let h64 = em_hash64(&k);
    let mut at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
    loop {
        // SAFETY: `at < ar.ht_cap`.
        let entry = unsafe { *ar.ht.add(at as usize) };
        if entry == 0 {
            break;
        }
        let idx = entry - 1;
        // SAFETY: `idx < ar.n`.
        let slot = unsafe { em_slot_at(ar, idx) };
        // SAFETY: `slot` is valid.
        let hk = unsafe { (*slot.cast::<EmSlotHdrC>()).k };
        if hk.entity_id == k.entity_id
            && hk.month_id == k.month_id
            && hk.is_excl == k.is_excl
            && hk.part_id == k.part_id
        {
            ar.last_key = k;
            ar.last_idx = idx;
            ar.last_valid = true;
            // SAFETY: `slot_out` is valid.
            unsafe { *slot_out = slot };
            return SiftStatus::Ok;
        }
        at = (at + 1) & (ar.ht_cap - 1);
    }
    if ar.n == ar.max_entries {
        let mut collapsed = false;
        // SAFETY: tries collapsing partitions.
        crate::try_status!(unsafe { sift_rs_f2a_em_collapse_parts(a, &mut collapsed, err) });
        if collapsed {
            k.part_id = 0;
            // SAFETY: retries lookup with collapsed `part_id = 0`.
            return unsafe { sift_rs_f2a_em_get(a, k, part_ok, slot_out, err) };
        }
        // SAFETY: drops accumulator.
        unsafe { sift_em_drop(a) };
        return SiftStatus::Ok;
    }
    em_hll_add(&mut ar.hll, h64);
    if !ar.drop_part_id {
        let gk = EmKeyC {
            entity_id: k.entity_id,
            part_id: 0,
            month_id: k.month_id,
            is_excl: k.is_excl,
            pad: [0; 3],
        };
        em_hll_add(&mut ar.global_hll, em_hash64(&gk));
    }
    ar.hll_adds = ar.hll_adds.wrapping_add(1);
    if (ar.hll_adds & (EM_CHECK_STRIDE - 1)) == 0 {
        // SAFETY: merges HLL.
        unsafe { em_hll_union(ar) };
        if em_too_sparse(ar) {
            let mut collapsed = false;
            // SAFETY: tries collapsing partitions.
            crate::try_status!(unsafe { sift_rs_f2a_em_collapse_parts(a, &mut collapsed, err) });
            if collapsed {
                k.part_id = 0;
                // SAFETY: retries with collapsed key.
                return unsafe { sift_rs_f2a_em_get(a, k, part_ok, slot_out, err) };
            }
            // SAFETY: drops sparse accumulator.
            unsafe { sift_em_drop(a) };
            return SiftStatus::Ok;
        }
    }
    if part_ok && ar.n > 0 && em_mem_used(ar) + em_slot_width(ar) > ar.budget {
        let mut opened = false;
        // SAFETY: tries opening hash partitions.
        crate::try_status!(unsafe { sift_rs_f2a_em_part_open(a, &mut opened, err) });
        if opened {
            return SiftStatus::Ok;
        }
    }
    let mut cap = ar.cap;
    if ar.n == ar.cap || (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) {
        let width = em_slot_width(ar);
        let next_ht = if (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) {
            ar.ht_cap * 2
        } else {
            ar.ht_cap
        };
        let overhead = (next_ht as usize) * size_of::<u32>()
            + ar.dim_bytes
            + (ar.nparts as usize) * EM_PART_MEM;
        let slot_budget = if ar.ndim_all > 0 || ar.nparts > 0 {
            ar.budget / 2
        } else {
            ar.budget
        };
        if ar.n == ar.cap {
            let grown = if ar.cap == 0 {
                64u64
            } else {
                u64::from(ar.cap) * 2
            };
            cap = grown.min(u64::from(ar.max_entries)) as u32;
        }
        let ov_nodim = overhead - ar.dim_bytes;
        let max_by_b = (slot_budget.saturating_sub(ov_nodim)) / width;
        cap = (cap as usize).min(max_by_b).max((ar.cap as usize).max(1)) as u32;
        if ar.n > 0 && (cap == ar.n || (cap as usize) * width + overhead > ar.budget) {
            if part_ok {
                let mut opened = false;
                // SAFETY: tries opening hash partitions.
                crate::try_status!(unsafe { sift_rs_f2a_em_part_open(a, &mut opened, err) });
                if opened {
                    return SiftStatus::Ok;
                }
            }
            // SAFETY: spills slots.
            crate::try_status!(unsafe { sift_rs_f2a_em_spill(a, err) });
            if ar.sparse {
                return SiftStatus::Ok;
            }
            if ar.n > 0 || (ar.drop_part_id && k.part_id != 0) {
                // SAFETY: retries after collapse/spill.
                return unsafe { sift_rs_f2a_em_get(a, k, part_ok, slot_out, err) };
            }
            at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
            cap = ar.cap;
        }
    }
    if cap > ar.cap {
        let sz = (cap as usize) * ar.slot_size;
        ar.cap = cap;
        // SAFETY: switches into `ar.mcxt` and grows `slots` (and `slot_dims` if active).
        let old = unsafe { sift_f2a_mcxt_switch(ar.mcxt) };
        // SAFETY: huge allocation / reallocation in `ar.mcxt`.
        ar.slots = unsafe {
            if ar.slots.is_null() {
                palloc_huge(sz, false)
            } else {
                repalloc_huge(ar.slots.cast::<c_void>(), sz)
            }
        }
        .cast::<c_char>();
        if ar.ndim_all > 0 {
            let dsz = (ar.cap as usize) * (ar.ndim_all as usize) * size_of::<SiftScopeDimC>();
            // SAFETY: huge allocation / reallocation in `ar.mcxt`.
            ar.slot_dims = unsafe {
                if ar.slot_dims.is_null() {
                    palloc_huge(dsz, false)
                } else {
                    repalloc_huge(ar.slot_dims.cast::<c_void>(), dsz)
                }
            }
            .cast::<SiftScopeDimC>();
        }
        // SAFETY: restores context.
        unsafe { sift_f2a_mcxt_switch(old) };
    }
    // SAFETY: initializes new slot at `ar.n`.
    let slot = unsafe { em_slot_at(ar, ar.n) };
    // SAFETY: zeroes new slot.
    unsafe { ptr::write_bytes(slot, 0, ar.slot_size) };
    // SAFETY: sets key and dim_slot.
    unsafe {
        let h = &mut *slot.cast::<EmSlotHdrC>();
        h.k = k;
        set_slot_dim_slot(h, ar.n);
    }
    if !ar.slot_dims.is_null() {
        // SAFETY: initializes dim descriptors for new slot.
        unsafe {
            let ds = em_slot_dims(ar, ar.n);
            ptr::write_bytes(ds, 0, ar.ndim_all as usize);
            sift_scube_dim_init_arr(&ar.shape, ds);
        }
    }
    ar.n += 1;
    if u64::from(ar.n) * 2 > u64::from(ar.ht_cap) {
        // SAFETY: doubles hash table.
        crate::try_status!(unsafe { sift_rs_f2a_em_rehash(a, ar.ht_cap * 2, err) });
    } else {
        // SAFETY: inserts new slot index into hash table.
        unsafe { *ar.ht.add(at as usize) = ar.n };
    }
    ar.last_key = k;
    ar.last_idx = ar.n - 1;
    ar.last_valid = true;
    // SAFETY: `slot_out` is valid.
    unsafe { *slot_out = slot };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_add_cube_map`.
///
/// # Safety
/// `src` must be valid; `a` and `map` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_em_add_cube_map(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if a.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `a` and `src` are valid.
    let (ar, sr) = unsafe { (&mut *a, &*src) };
    if sr.row_count == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: filters shard and checks abort flag.
    match unsafe { em_accept_entity(a, entity_id, err) } {
        Ok(true) => {}
        Ok(false) => return SiftStatus::Ok,
        Err(st) => return st,
    }
    if ar.n > 0 && em_mem_used(ar) > ar.budget {
        // SAFETY: spills slots.
        crate::try_status!(unsafe { sift_rs_f2a_em_spill(a, err) });
    }
    let k = EmKeyC {
        entity_id,
        part_id: ar.cur_part_id,
        month_id,
        is_excl,
        pad: [0; 3],
    };
    let mut slot: *mut c_char = ptr::null_mut();
    // SAFETY: gets or creates slot.
    let st = unsafe { sift_rs_f2a_em_get(a, k, false, &mut slot, err) };
    if !st.is_ok() || slot.is_null() {
        return st;
    }
    // SAFETY: folds cube into slot.
    unsafe { em_slot_add_cube(ar, slot, sr, map, true, err) }
}

unsafe fn em_accept_entity(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    if ar.sparse {
        return Ok(false);
    }
    if ar.shard_n > 1 && ((entity_id as u64) % u64::from(ar.shard_n)) != u64::from(ar.shard_id) {
        return Ok(false);
    }
    ar.calls = ar.calls.wrapping_add(1);
    if (ar.calls & (EM_CHECK_STRIDE - 1)) == 0 {
        let mut ab = false;
        // SAFETY: checks abort flag and interrupts.
        let st = unsafe { sift_rs_f2a_em_aborted(a, &mut ab, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if ab {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn try_fold_rows_used(
    a: *mut SiftEntityMonthAccC,
    src: *const c_void,
    gidx: u32,
    entity_id: i64,
    is_excl: u8,
    used_rows_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut folded = false;
    // SAFETY: tries folding individual rows.
    let st = unsafe { fold_rows(a, src, gidx, entity_id, is_excl, &mut folded, err) };
    if !st.is_ok() {
        return Err(st);
    }
    if folded {
        // SAFETY: `used_rows_out` is valid.
        unsafe { *used_rows_out = true };
    }
    Ok(folded)
}

/// FFI entrypoint for `sift_em_add_cube`.
///
/// # Safety
/// `src` must be valid; `a` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_add_cube(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_em_add_cube_map`.
    unsafe { sift_rs_f2a_em_add_cube_map(a, entity_id, month_id, is_excl, src, ptr::null(), err) }
}

/// FFI entrypoint for `sift_em_add_row_map`.
///
/// # Safety
/// `r` must be valid; `a` and `map` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_em_add_row_map(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    is_excl: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if a.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `a` and `r` are valid.
    let (ar, rr) = unsafe { (&mut *a, &*r) };
    // SAFETY: filters shard and checks abort flag.
    match unsafe { em_accept_entity(a, entity_id, err) } {
        Ok(true) => {}
        Ok(false) => return SiftStatus::Ok,
        Err(st) => return st,
    }
    let ri = row as usize;
    let month_id = if !rr.time.is_null()
        && (rr.time_null.is_null() || {
            // SAFETY: `ri < rr.n`.
            unsafe { *rr.time_null.add(ri) == 0 }
        }) {
        // SAFETY: `ri < rr.n`.
        scope_month_of(unsafe { *rr.time.add(ri) })
    } else {
        SIFT_SCOPE_NO_MONTH
    };
    let k = EmKeyC {
        entity_id,
        part_id: ar.cur_part_id,
        month_id,
        is_excl,
        pad: [0; 3],
    };
    // SAFETY: folds row under key `k`.
    unsafe { sift_rs_f2a_em_add_row_key(a, &k, r, row, map, err) }
}

/// FFI entrypoint for `sift_em_add_row`.
///
/// # Safety
/// `r` must be valid; `a` may be null.
pub unsafe extern "C" fn sift_rs_f2a_em_add_row(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    r: *const SiftScopeRowsC,
    row: u32,
    is_excl: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_em_add_row_map`.
    unsafe { sift_rs_f2a_em_add_row_map(a, entity_id, r, row, ptr::null(), is_excl, err) }
}

unsafe fn fold_rows(
    a: *mut SiftEntityMonthAccC,
    src: *const c_void,
    gidx: u32,
    entity_id: i64,
    is_excl: u8,
    folded_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *folded_out = false;
    let mut has_rows = false;
    let mut has_cube = false;
    // SAFETY: checks `src->rows`.
    unsafe { sift_f2a_gran_source_caps(src, &mut has_rows, &mut has_cube) };
    if !has_rows {
        return SiftStatus::Ok;
    }
    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    let mut map: *const SiftScopeDictMapC = ptr::null();
    // SAFETY: reads granule rows.
    crate::try_status!(unsafe {
        sift_f2a_gran_source_rows_direct(src, gidx, rows.as_mut_ptr(), &mut map, err)
    });
    // SAFETY: `rows` was populated.
    let rb = unsafe { rows.assume_init_ref() }.as_rows();
    for r in 0..rb.n {
        // SAFETY: folds row `r`.
        crate::try_status!(unsafe {
            sift_rs_f2a_em_add_row_map(a, entity_id, rb, r, map, is_excl, err)
        });
    }
    *folded_out = true;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_fold_granule`.
///
/// # Safety
/// `src`, `h`, and `used_rows_out` must be valid; `a` and `gc` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_em_fold_granule(
    a: *mut SiftEntityMonthAccC,
    src: *const c_void,
    gidx: u32,
    h: *const SiftScopeGranHeadC,
    mut gc: *const SiftScopeGranCubeC,
    by_month: bool,
    is_excl: u8,
    used_rows_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*used_rows_out` and checks liveness.
    unsafe { *used_rows_out = false };
    // SAFETY: checks liveness.
    if !unsafe { sift_em_live(a) } {
        return SiftStatus::Ok;
    }
    // SAFETY: `h` is valid.
    let hr = unsafe { &*h };
    let entity_id = hr.member.min;
    if by_month && hr.time.nnull > 0 && hr.time.nnull < hr.nrows {
        // SAFETY: tries folding individual rows.
        match unsafe { try_fold_rows_used(a, src, gidx, entity_id, is_excl, used_rows_out, err) } {
            Ok(true) => return SiftStatus::Ok,
            Ok(false) => {}
            Err(st) => return st,
        }
    }
    let mut own = MaybeUninit::<SiftScopeGranCubeC>::zeroed();
    if gc.is_null() {
        // SAFETY: fetches granule cube from `src`.
        crate::try_status!(unsafe {
            sift_f2a_gran_source_cube_direct(src, gidx, own.as_mut_ptr(), err)
        });
        gc = own.as_ptr();
    }
    // SAFETY: `gc` is valid.
    let gcr = unsafe { &*gc };
    if by_month && !gcr.months.is_null() {
        // SAFETY: `gcr.months` is non-null.
        let mt = unsafe { &*gcr.months };
        if mt.n > 0 {
            for i in 0..mt.n {
                // SAFETY: `i < mt.n`.
                let me = unsafe { &*mt.e.add(i as usize) };
                // SAFETY: folds month cube.
                crate::try_status!(unsafe {
                    sift_rs_f2a_em_add_cube_map(
                        a,
                        entity_id,
                        me.month_id,
                        is_excl,
                        &me.cube,
                        gcr.map,
                        err,
                    )
                });
            }
            return SiftStatus::Ok;
        }
    }
    if by_month && hr.time.nnull == 0 && hr.nrows > 0 {
        // SAFETY: folds individual rows.
        match unsafe { try_fold_rows_used(a, src, gidx, entity_id, is_excl, used_rows_out, err) } {
            Ok(true) => return SiftStatus::Ok,
            Ok(false) => {}
            Err(st) => return st,
        }
    }
    if !gcr.all.is_null() {
        // SAFETY: `gcr.all` is non-null.
        if unsafe { (*gcr.all).row_count } > 0 {
            // SAFETY: folds all-time cube under `SIFT_SCOPE_NO_MONTH`.
            return unsafe {
                sift_rs_f2a_em_add_cube_map(
                    a,
                    entity_id,
                    SIFT_SCOPE_NO_MONTH,
                    is_excl,
                    gcr.all,
                    gcr.map,
                    err,
                )
            };
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_finish`.
///
/// # Safety
/// `a`, `out`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_finish(
    a: *mut SiftEntityMonthAccC,
    out: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, initializes `*ok_out`, borrows `a`.
    let ar = unsafe {
        sift_f2a_phase_visit_em(2);
        *ok_out = false;
        &mut *a
    };
    if ar.sparse {
        return SiftStatus::Ok;
    }
    let mut aborted = false;
    // SAFETY: checks abort flag and interrupts.
    let st = unsafe { sift_rs_f2a_em_aborted(a, &mut aborted, err) };
    if !st.is_ok() || aborted {
        return st;
    }
    // SAFETY: merges HLL.
    unsafe { em_hll_union(ar) };
    if em_too_sparse(ar) {
        let mut collapsed = false;
        // SAFETY: tries collapsing partitions.
        crate::try_status!(unsafe { sift_rs_f2a_em_collapse_parts(a, &mut collapsed, err) });
        if !collapsed {
            // SAFETY: drops sparse accumulator.
            unsafe { sift_em_drop(a) };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: drains any hash partitions.
    crate::try_status!(unsafe { sift_rs_f2a_em_drain_parts(a, err) });
    if ar.sparse {
        return SiftStatus::Ok;
    }
    if ar.n == 0 && ar.nruns == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    while ar.nruns + u32::from(ar.n != 0) > ar.fan_in {
        let total = ar.nruns + u32::from(ar.n != 0);
        let take = 2 + (total - 2) % (ar.fan_in - 1);
        let first = ar.nruns - take + u32::from(ar.n != 0);
        // SAFETY: compacts runs so final merge fits within `fan_in`.
        crate::try_status!(unsafe { em_write_run(a, first, err) });
        // SAFETY: releases slot dims and resets slot count.
        unsafe { em_release_dims(ar, false) };
        ar.n = 0;
    }

    let mut eo = MaybeUninit::<EmOutC>::zeroed();
    // SAFETY: initializes streaming output builder.
    crate::try_status!(unsafe { sift_rs_f2a_em_out_init(eo.as_mut_ptr(), out, err) });
    // SAFETY: `eo` was initialized.
    let eo = unsafe { eo.assume_init_mut() };
    let max_entries = ar.max_entries;
    let abort_flag = ar.abort_flag;
    let mut ok = true;
    // SAFETY: runs final k-way merge into `eo`.
    let mut status = unsafe {
        em_merge(
            a,
            0,
            &mut EmSink::Finish(eo, max_entries, abort_flag),
            &mut ok,
            err,
        )
    };
    // SAFETY: releases dims and closes remaining run files.
    unsafe {
        em_release_dims(ar, true);
        ar.n = 0;
        ar.last_valid = false;
        em_close_runs(ar, false);
    }
    if status.is_ok() && ok {
        // SAFETY: finishes section output.
        status = unsafe { sift_rs_f2a_em_out_finish(eo, err) };
    }
    let mut eb_f = SiftErrBuf::zeroed();
    // SAFETY: frees output builder resources.
    let st_f = unsafe { sift_rs_f2a_em_out_free(eo, if status.is_ok() { err } else { &mut eb_f }) };
    let _ = sift_host_current_mcxt;
    crate::try_status!(status);
    crate::try_status!(st_f);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}
