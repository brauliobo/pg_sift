use super::*;

/* ---- 5. compact/outputs.c ---- */

/// # Safety
/// `mem` is null or valid `SiftMemTracker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_output_row_cap(mem: *const c_void) -> c_int {
    // SAFETY: computes bounded output row cap.
    unsafe { sift_f2d_compact_output_row_cap(mem) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_open_input`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_open_input`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_open_input(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: u32,
    p_3: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_compact_open_input(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_open_input(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    cx: *mut *mut c_void,
    part_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens input part in dedicated context under SIFT_HOST_TRY.
        let st =
            unsafe { sift_f2d_compact_open_input_raw_try(rel, d, part_id, cx, part_out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_adopt_part_dicts`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_adopt_part_dicts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_adopt_part_dicts(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: u32,
    p_3: *mut c_void,
    p_4: *mut *mut c_void,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_rs_compact_adopt_part_dicts(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_adopt_part_dicts(
    rel: *mut c_void,
    d: *const c_void,
    part_id: u32,
    parent: *mut c_void,
    cx: *mut *mut c_void,
    out_ds: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adopts part codec dicts under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_adopt_dicts_try(rel, d, part_id, parent, cx, out_ds, eb)
        })
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_release_part`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_release_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_release_part(
    p_0: *const c_void,
    p_1: *mut *mut CExtent,
    p_2: *mut c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_compact_release_part(p_0, p_1, p_2, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_compact_release_part(
    part: *const c_void,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends part extents under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_release_part_try(part, rel_ext, nrel, eb)
        })
    }
}

/// # Safety
/// `parts` holds `nparts` 312-byte `SiftPartDesc`s; `gens` holds `ngens` u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_preagg_slack(
    parts: *const u8,
    nparts: c_int,
    gens: *const u64,
    ngens: c_int,
) -> u64 {
    let gslice = if ngens <= 0 || gens.is_null() {
        &[]
    } else {
        // SAFETY: `gens` holds `ngens` entries.
        unsafe { slice::from_raw_parts(gens, ngens as usize) }
    };
    let mut mine = 0u64;
    let mut all = 0u64;
    let parts_p = parts.cast::<CSiftPartDesc>();
    for i in 0..(nparts.max(0) as usize) {
        // SAFETY: `i < nparts`.
        let p = unsafe { &*parts_p.add(i) };
        let live = p.nrows.saturating_sub(p.ndead);
        all += live;
        for &g in gslice {
            if p.part_gen == g {
                mine += live;
            }
        }
    }
    SIFT_PAG_BUDGET_SLACK
        .saturating_mul(mine)
        .checked_div(all)
        .unwrap_or(SIFT_PAG_BUDGET_SLACK)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_release_outputs_dv`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_release_outputs_dv`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_release_outputs_dv(p_0: *mut c_void, p_1: *const c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_compact_release_outputs_dv(p_0, p_1, eb))
    };
}

pub unsafe extern "C" fn sift_rs_compact_release_outputs_dv(
    rel: *mut c_void,
    out: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: releases DV under SIFT_HOST_TRY.
    unsafe { crate::guard::run_host_try(err, |eb| sift_f2d_dv_release_try(rel, out, eb)) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_release_outputs`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_release_outputs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_release_outputs(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *mut u8,
    p_3: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_compact_release_outputs(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_compact_release_outputs(
    rel: *mut c_void,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: releases output parts under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_release_outputs_try(rel, part_id, out, nout, eb)
        })
    }
}

/// # Safety
/// `rel` and `out` are valid (or `out` is null / `nout <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_release_outputs_quiet(
    rel: *mut c_void,
    part_id: u64,
    out: *mut u8,
    nout: c_int,
) {
    if out.is_null() || nout <= 0 {
        return;
    }
    // SAFETY: releases output parts quietly under PG_TRY_QUIET.
    unsafe { sift_f2d_compact_release_outputs_quiet(rel, part_id, out, nout) };
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_compact_join_outputs`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_join_outputs(
    rel: *mut c_void,
    part_id: u64,
    out: *mut u8,
    slots: *const c_int,
    n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    res: *mut u8,
) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            sift_rs_compact_join_outputs(
                rel,
                part_id,
                out,
                slots,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                res,
                eb,
            )
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_compact_join_outputs(
    rel: *mut c_void,
    part_id: u64,
    out: *mut u8,
    slots: *const c_int,
    n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    res: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: joins output parts under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_join_outputs_try(
                rel,
                part_id,
                out,
                slots,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                res,
                eb,
            )
        })
    }
}

/// # Safety
/// `out`, `nout`, and `es` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_drop_dead_outputs(
    out: *mut u8,
    nout: *mut c_int,
    from: c_int,
    es: *mut c_void,
) {
    // SAFETY: `nout` and `es` are valid.
    let n = unsafe { *nout };
    // SAFETY: `es` points to a valid `SiftEpochSink`.
    let esr = unsafe { &*es.cast::<CSiftEpochSink>() };
    let nbuckets = esr.nbuckets;
    let mut live = from;
    let mut map = if nbuckets > 1 {
        vec![0i32; (n - from).max(0) as usize]
    } else {
        Vec::new()
    };
    let out_p = out.cast::<CSiftPartDesc>();
    for i in from..n {
        // SAFETY: `i < n`.
        let nr = unsafe { (*out_p.add(i as usize)).nrows };
        if nr == 0 {
            continue;
        }
        if !map.is_empty() {
            map[(i - from) as usize] = live;
        }
        if live != i {
            // SAFETY: non-overlapping copy of `SiftPartDesc` (`live < i`).
            unsafe {
                ptr::copy_nonoverlapping(out_p.add(i as usize), out_p.add(live as usize), 1);
            }
        }
        live += 1;
    }
    if !map.is_empty() {
        let items = esr.items;
        for k in 0..(nbuckets as usize) {
            // SAFETY: `k < nbuckets`.
            let ok = unsafe { &mut *items.add(k) };
            let jc = ok.join_count.max(0) as usize;
            for s in ok.join_slots.iter_mut().take(jc) {
                if *s >= from {
                    *s = map[(*s - from) as usize];
                }
            }
        }
    }
    // SAFETY: `nout` is writable.
    unsafe { *nout = live };
}

/* ---- 6. compact/neighbours.c ---- */

unsafe fn can_join_entries(a: *const u8, b: *const u8) -> bool {
    // SAFETY: checks idle status via `sift_f2d_partentry_idle`.
    if !unsafe { sift_f2d_partentry_idle(a.cast()) }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        || !unsafe { sift_f2d_partentry_idle(b.cast()) }
    {
        return false;
    }
    // SAFETY: `a` and `b` point to valid `SiftPartitionEntry` values.
    let (ar, br) = unsafe {
        (
            &*a.cast::<CSiftPartitionEntry>(),
            &*b.cast::<CSiftPartitionEntry>(),
        )
    };
    if ar.total_bytes.saturating_add(br.total_bytes) >= SIFT_PARTITION_MERGE_BYTES {
        return false;
    }
    ar.key_hi == br.key_lo
}

/// # Safety
/// `mr` points to a valid `SiftManifestRead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_neighbours_due(mr: *const c_void) -> bool {
    // SAFETY: `mr` points to a valid `SiftManifestRead`.
    let mrr = unsafe { &*mr.cast::<CSiftManifestRead>() };
    let ents = mrr.entries;
    let n = mrr.n;
    for i in 0..(n - 1).max(0) as usize {
        // SAFETY: `i + 1 < n`.
        let a = unsafe { ents.add(i) }.cast::<u8>();
        // SAFETY: `i + 1 < n`.
        let b = unsafe { ents.add(i + 1) }.cast::<u8>();
        // SAFETY: checks joinability.
        if unsafe { can_join_entries(a, b) } {
            return true;
        }
    }
    false
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_merge_due`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_merge_due`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_due(p_0: *mut c_void, p_1: *const u8) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_compact_merge_due(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_merge_due(
    rel: *mut c_void,
    e: *const u8,
    due_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `due_out` is writable.
        unsafe { *due_out = false };
        // SAFETY: `e` points to a valid `SiftPartitionEntry`.
        let er = unsafe { &*e.cast::<CSiftPartitionEntry>() };
        // SAFETY: checks idle status and `total_bytes`.
        if !unsafe { sift_f2d_partentry_idle(e.cast()) }
            || er.total_bytes >= SIFT_PARTITION_MERGE_BYTES
        {
            return Ok(());
        }
        let mut neighbour = [0u8; PART_ENTRY_SIZE];
        // SAFETY: `e->key_hi` @48.
        let ehi = unsafe { e.add(48) };
        // SAFETY: C-ABI pointers and verified offsets.
        if unsafe { *ehi } != 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: looks up right neighbour under SIFT_HOST_TRY.
                unsafe { sift_f2d_mf_find_key_try(rel, ehi, neighbour.as_mut_ptr(), eb) }
            })?;
            // SAFETY: C-ABI pointers and verified offsets.
            if unsafe { can_join_entries(e, neighbour.as_ptr()) } {
                // SAFETY: `due_out` is writable.
                unsafe { *due_out = true };
                return Ok(());
            }
        }
        // SAFETY: `e->key_lo` @8.
        let elo = unsafe { e.add(8) };
        // SAFETY: C-ABI pointers and verified offsets.
        if unsafe { *elo } == 0 {
            return Ok(());
        }
        let mut left = [0u8; SIFT_BOUND_BYTES];
        // SAFETY: copies `e->key_lo`.
        unsafe { ptr::copy_nonoverlapping(elo, left.as_mut_ptr(), SIFT_BOUND_BYTES) };
        for b in left.iter_mut().rev() {
            let prev = *b;
            *b = prev.wrapping_sub(1);
            if prev != 0 {
                break;
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: looks up left neighbour under SIFT_HOST_TRY.
            unsafe { sift_f2d_mf_find_key_try(rel, left.as_ptr(), neighbour.as_mut_ptr(), eb) }
        })?;
        // SAFETY: checks left neighbour joinability.
        unsafe { *due_out = can_join_entries(neighbour.as_ptr(), e) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_merge_neighbours`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_merge_neighbours`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_merge_neighbours(p_0: *mut c_void) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_compact_merge_neighbours(p_0, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_compact_merge_neighbours(
    rel: *mut c_void,
    merged_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs neighbour merge under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_merge_neighbours_try(rel, merged_out, eb)
        })
    }
}

/* ---- 7. compact/join.c ---- */

/// # Safety
/// `a` and `b` point to `SiftPartDesc` (`flags` @10, `key_lo` @80, `key_hi` @120).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_part_follows(a: *const u8, b: *const u8) -> bool {
    // SAFETY: `a` and `b` point to valid `SiftPartDesc` values.
    let (ar, br) = unsafe { (&*a.cast::<CSiftPartDesc>(), &*b.cast::<CSiftPartDesc>()) };
    if (ar.flags & br.flags & (SIFT_PART_FLAG_UNKEYED as u16)) != 0 {
        return true;
    }
    ar.key_hi < br.key_lo
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_compact_parts_joinable`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_parts_joinable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_parts_joinable(
    p_0: *mut c_void,
    p_1: *const *mut c_void,
    p_2: *const *const c_void,
    p_3: c_int,
    p_4: bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_compact_parts_joinable(p_0, p_1, p_2, p_3, p_4, false, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_compact_parts_joinable(
    rel: *mut c_void,
    src: *const *mut c_void,
    at: *const *const c_void,
    n: c_int,
    freeze: bool,
    allow_micro: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut total_rows = 0u64;
        let mut total_granules = 0u64;
        for i in 0..(n.max(0) as usize) {
            // SAFETY: `src[i]` is valid `SiftPart`; `at[i]` is valid `SiftPartDesc`.
            let sp = unsafe { *src.add(i) };
            // SAFETY: checks for `SEC_DERIVED_LIST`.
            if !unsafe { sift_f2d_part_section(sp, SEC_DERIVED_LIST) }.is_null() {
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = false };
                return Ok(());
            }
            // SAFETY: `at[i]` points to a valid `SiftPartDesc`.
            total_rows += unsafe { (*(*at.add(i)).cast::<CSiftPartDesc>()).nrows };
            // SAFETY: `SiftPart.hdr` is `CPartHeaderData` at offset 0.
            total_granules += u64::from(unsafe { (*sp.cast::<CPartHeaderData>()).ngranules });
        }
        if !allow_micro && n > 1 && total_granules > 0 {
            // SAFETY: reads granule row target.
            let gran = unsafe { sift_f2d_granule_rows() };
            let packed = total_rows.div_ceil(gran);
            if total_granules > packed + 1
                && total_rows < total_granules * (gran / SIFT_JOIN_MICRO_GRAN_DIV)
            {
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = false };
                return Ok(());
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: delegates to `sift_parts_joinable` under SIFT_HOST_TRY.
            unsafe { sift_f2d_parts_joinable_try(rel, src, n, freeze, ok_out, eb) }
        })?;
        let _ = (
            sift_host_check_interrupts,
            sift_f2_spec_key_sig,
            sift_rs_f2_part_key_sig,
            pg_free,
            SIFT_PART_FLAG_UNFROZEN,
            SIFT_PART_FLAG_TIME_HOT,
            SIFT_PART_FLAG_TIME_COLD,
            SEC_PREAGG,
            SEC_KLL,
            core::mem::size_of::<CGranuleDesc>(),
        );
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_compact_join_parts_at_level`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_join_parts_at_level(
    rel: *mut c_void,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
) -> bool {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |j, eb| {
            sift_rs_compact_join_parts(
                rel,
                part_id,
                at,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                keep_level,
                false,
                rel_ext,
                nrel,
                res,
                out,
                j,
                eb,
            )
        })
    }
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_compact_join_parts`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_join_parts(
    rel: *mut c_void,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
) -> bool {
    let am = n > 0 && unsafe { ((*(*at).cast::<CSiftPartDesc>()).flags & (1u16 << 9)) != 0 };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, false, |j, eb| {
            sift_rs_compact_join_parts(
                rel,
                part_id,
                at,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                false,
                am,
                rel_ext,
                nrel,
                res,
                out,
                j,
                eb,
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_compact_join_parts(
    rel: *mut c_void,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const c_void,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    allow_micro: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
    joined_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs join_parts in scratch context under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f2d_compact_join_scratch_try(
                rel,
                part_id,
                at,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                keep_level,
                allow_micro,
                rel_ext,
                nrel,
                res,
                out,
                joined_out,
                eb,
            )
        })
    }
}
