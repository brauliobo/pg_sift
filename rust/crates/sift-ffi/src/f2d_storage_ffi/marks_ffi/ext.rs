use super::*;

#[inline]
fn same_key_val(kind: i32, a: &CKeyVal, b: &CKeyVal) -> bool {
    if kind == (SIFT_CELL_STR as i32) {
        if a.len != b.len {
            return false;
        }
        if a.len == 0 {
            return true;
        }
        // SAFETY: `a.p` and `b.p` hold `a.len` bytes.
        let sa = unsafe { slice::from_raw_parts(a.p, a.len as usize) };
        // SAFETY: `b.p` holds `b.len` bytes.
        let sb = unsafe { slice::from_raw_parts(b.p, b.len as usize) };
        sa == sb
    } else if kind == (SIFT_CELL_INT as i32) {
        a.i == b.i
    } else {
        a.f.to_bits() == b.f.to_bits()
    }
}

/// # Safety
/// `b`, `col`, `cref`, and `dict` (nullable) are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_granule(
    b: *mut c_void,
    c: c_int,
    col: *const c_void,
    nrows: c_int,
    nnull: u32,
    cref: *const c_void,
    dict: *const CDictEnc,
) {
    // SAFETY: updates granule stats and fetches NDV sketch.
    let ndv = unsafe { sift_f2d_col_stats_ndv(b, c) };
    // SAFETY: records chunk metadata in builder.
    unsafe { sift_f2d_col_stats_granule(b, c, nrows, nnull, cref) };
    if !dict.is_null() {
        return;
    }
    // SAFETY: `col` points to a valid `SiftColIn`.
    let kind = unsafe { (*col.cast::<CColIn>()).kind };
    let mut last = CKeyVal {
        isnull: true,
        ..CKeyVal::default()
    };
    for r in 0..nrows {
        // SAFETY: `r < nrows`.
        let v = unsafe { sift_f2_marks_cell_val(col, r) };
        if v.isnull || (!last.isnull && same_key_val(kind, &last, &v)) {
            continue;
        }
        last = v;
        if kind == (SIFT_CELL_STR as i32) {
            // SAFETY: hashes string bytes into NDV sketch.
            unsafe { sift_f2d_ndv_add_bytes(ndv, v.p, v.len) };
        } else {
            let bits = if kind == (SIFT_CELL_INT as i32) {
                v.i
            } else {
                v.f.to_bits() as i64
            };
            // SAFETY: hashes 64-bit value into NDV sketch.
            unsafe { sift_f2d_ndv_add_i64(ndv, bits) };
        }
    }
}

#[inline]
fn hash_bytes_inline(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    crate::f2_storage::mstats::mix64(h ^ (bytes.len() as u64))
}

#[inline]
unsafe fn col_is_null(col: &CColIn, r: usize) -> bool {
    // SAFETY: `col.isnull` is null or covers `r`.
    !col.isnull.is_null() && unsafe { *col.isnull.add(r) }
}

#[inline]
unsafe fn fold_col_runs<K: Eq + Copy>(
    col_ref: &CColIn,
    nr: usize,
    keep_h: bool,
    hbuf: &mut [u64],
    mut key_at: impl FnMut(usize) -> K,
    mut hash_key: impl FnMut(K) -> u64,
    mut emit: impl FnMut(K, u64, u64),
) {
    let mut run_k: Option<K> = None;
    let mut run_h = 0u64;
    let mut run_len = 0u64;
    for r in 0..nr {
        // SAFETY: `r < nr`.
        if unsafe { col_is_null(col_ref, r) } {
            continue;
        }
        let k = key_at(r);
        if run_k == Some(k) {
            if keep_h && let Some(slot) = hbuf.get_mut(r) {
                *slot = run_h;
            }
            run_len += 1;
            continue;
        }
        if let Some(prev_k) = run_k {
            emit(prev_k, run_h, run_len);
        }
        let h = hash_key(k);
        if keep_h && let Some(slot) = hbuf.get_mut(r) {
            *slot = h;
        }
        run_k = Some(k);
        run_h = h;
        run_len = 1;
    }
    if let Some(prev_k) = run_k {
        emit(prev_k, run_h, run_len);
    }
}

/// # Safety
/// `mb` and `cols` are nullable/valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_mstats_granule(
    mb: *mut c_void,
    cols: *const u8,
    nc: c_int,
    nrows: c_int,
) {
    if mb.is_null() || cols.is_null() || nc <= 0 || nrows <= 0 {
        return;
    }
    let ncu = nc as usize;
    let nr = nrows as usize;
    let cols_p = cols.cast::<CColIn>();
    // SAFETY: `mb` is a valid `SiftMStatsBuilder` allocated by `sift_mstats_begin`.
    let builder = unsafe { &mut *mb.cast::<crate::f2_storage::mstats_build::SiftMStatsBuilder>() };

    // Collect joint pairs first so we know which columns benefit from caching per-row hashes.
    let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(SIFT_MSTATS_JOINT_MAX);
    let mut in_pair = vec![false; ncu];
    for c in 0..ncu.saturating_sub(1) {
        if pairs.len() >= SIFT_MSTATS_JOINT_MAX {
            break;
        }
        // SAFETY: `c < nc`.
        let col_c = unsafe { &*cols_p.add(c) };
        if col_c.group1 != 0
            || (col_c.kind != (SIFT_CELL_INT as i32) && col_c.kind != (SIFT_CELL_STR as i32))
        {
            continue;
        }
        for d in (c + 1)..ncu {
            // SAFETY: `d < nc`.
            let col_d = unsafe { &*cols_p.add(d) };
            if col_d.group1 == 0
                && (col_d.kind == (SIFT_CELL_INT as i32) || col_d.kind == (SIFT_CELL_STR as i32))
            {
                pairs.push((c, d));
                in_pair[c] = true;
                in_pair[d] = true;
                break;
            }
        }
    }

    // Per-column cached row hashes (0 sentinel unused; nullness checked directly via `col_is_null`).
    let mut cached_hashes: Vec<Vec<u64>> = vec![Vec::new(); ncu];

    for c in 0..ncu {
        // SAFETY: `c < nc`.
        let col_ref = unsafe { &*cols_p.add(c) };
        let kind = col_ref.kind;
        if col_ref.group1 > 0 || (kind != (SIFT_CELL_INT as i32) && kind != (SIFT_CELL_STR as i32))
        {
            continue;
        }
        let keep_h = in_pair[c];
        let mut hbuf = if keep_h { vec![0u64; nr] } else { Vec::new() };

        if kind == (SIFT_CELL_INT as i32) {
            // SAFETY: `col_ref.i` holds `nr` ints.
            let ivals = unsafe { slice::from_raw_parts(col_ref.i, nr) };
            // SAFETY: `col_ref` covers `nr` rows.
            unsafe {
                fold_col_runs(
                    col_ref,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| ivals[r],
                    |v| crate::f2_storage::mstats::mix64(v as u64),
                    |v, h, len| builder.add_int_hashed(c, v, h, len),
                );
            }
        } else if !col_ref.dcode.is_null() && !col_ref.pdict.is_null() {
            // Dictionary-encoded string column: hash each distinct code lazily at most once!
            // SAFETY: `dcode` covers `nr` entries; `pdict` is valid.
            let (dcodes, pd) =
                unsafe { (slice::from_raw_parts(col_ref.dcode, nr), &*col_ref.pdict) };
            let dn = pd.n as usize;
            let mut dhash = vec![0u64; dn];
            let mut dseen = vec![false; dn];
            // SAFETY: `col_ref` covers `nr` rows.
            unsafe {
                fold_col_runs(
                    col_ref,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| dcodes[r],
                    |code| {
                        let cu = code as usize;
                        if cu < dn && dseen[cu] {
                            return dhash[cu];
                        }
                        // SAFETY: `cu < pd.n`.
                        let (p, len) = (*pd.p.add(cu), *pd.len.add(cu) as usize);
                        let bytes = if len == 0 || p.is_null() {
                            &[][..]
                        } else {
                            // SAFETY: `p` holds `len` bytes.
                            slice::from_raw_parts(p.cast::<u8>(), len)
                        };
                        let hv = hash_bytes_inline(bytes);
                        if cu < dn {
                            dhash[cu] = hv;
                            dseen[cu] = true;
                        }
                        hv
                    },
                    |_code, h, len| builder.add_str_hashed(c, h, len),
                );
            }
        } else {
            let mut has_run = false;
            let mut run_p: *const u8 = ptr::null();
            let mut run_slen = 0usize;
            let mut run_h = 0u64;
            let mut run_len = 0u64;
            for r in 0..nr {
                // SAFETY: `r < nr`.
                if unsafe { col_is_null(col_ref, r) } {
                    continue;
                }
                // SAFETY: `col_ref.s` and `col_ref.slen` cover `nr` entries.
                let (p, slen) = unsafe {
                    (
                        (*col_ref.s.add(r)).cast::<u8>(),
                        *col_ref.slen.add(r) as usize,
                    )
                };
                let cur_s = if slen == 0 || p.is_null() {
                    &[][..]
                } else {
                    // SAFETY: `p` holds `slen` bytes.
                    unsafe { slice::from_raw_parts(p, slen) }
                };
                if has_run && slen == run_slen {
                    let prev_s = if run_slen == 0 || run_p.is_null() {
                        &[][..]
                    } else {
                        // SAFETY: `run_p` holds `run_slen` bytes.
                        unsafe { slice::from_raw_parts(run_p, run_slen) }
                    };
                    if cur_s == prev_s {
                        if keep_h && let Some(slot) = hbuf.get_mut(r) {
                            *slot = run_h;
                        }
                        run_len += 1;
                        continue;
                    }
                }
                if run_len > 0 {
                    builder.add_str_hashed(c, run_h, run_len);
                }
                let h = hash_bytes_inline(cur_s);
                if keep_h && let Some(slot) = hbuf.get_mut(r) {
                    *slot = h;
                }
                has_run = true;
                run_p = p;
                run_slen = slen;
                run_h = h;
                run_len = 1;
            }
            if run_len > 0 {
                builder.add_str_hashed(c, run_h, run_len);
            }
        }
        if keep_h {
            cached_hashes[c] = hbuf;
        }
    }

    for (a, b) in pairs {
        let Some((slot, swapped)) = builder.ensure_joint_slot(a, b) else {
            continue;
        };
        // SAFETY: `a < nc` and `b < nc`.
        let (ca_r, cb_r) = unsafe { (&*cols_p.add(a), &*cols_p.add(b)) };
        let ha_arr = &cached_hashes[a];
        let hb_arr = &cached_hashes[b];
        for r in 0..nr {
            // SAFETY: `r < nr`.
            if unsafe { col_is_null(ca_r, r) || col_is_null(cb_r, r) } {
                continue;
            }
            let (ha, hb) = if swapped {
                (hb_arr[r], ha_arr[r])
            } else {
                (ha_arr[r], hb_arr[r])
            };
            builder.add_joint_slot_hash(slot, ha, hb);
        }
    }
}

/// # Safety
/// `b`, `dict`, and `seen` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_codes(
    b: *mut c_void,
    c: c_int,
    dict: *const CDictEnc,
    seen: *const u64,
) {
    // SAFETY: fetches NDV sketch and reads `dict`.
    let ndv = unsafe { sift_f2d_col_stats_ndv(b, c) };
    // SAFETY: `dict` is readable.
    let dr = unsafe { &*dict };
    for i in 0..(dr.n as usize) {
        // SAFETY: `seen` covers `dict.n` bits.
        if (unsafe { *seen.add(i >> 6) } & (1u64 << (i & 63))) != 0 {
            // SAFETY: `i < dr.n`.
            unsafe { sift_f2d_ndv_add_bytes(ndv, (*dr.p.add(i)).cast::<u8>(), *dr.len.add(i)) };
        }
    }
}

/// # Safety
/// `b`, `dicts` (nullable), and `len` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_finish(
    b: *mut c_void,
    nc: c_int,
    dicts: *const *const CDictEnc,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    if !dicts.is_null() {
        for c in 0..(nc.max(0) as usize) {
            // SAFETY: `c < nc`.
            let d = unsafe { *dicts.add(c) };
            if d.is_null() {
                continue;
            }
            // SAFETY: `d` is readable.
            let dr = unsafe { &*d };
            // SAFETY: fetches NDV sketch.
            let ndv = unsafe { sift_f2d_col_stats_ndv(b, c as c_int) };
            for i in 0..(dr.n as usize) {
                // SAFETY: `i < dr.n`.
                unsafe { sift_f2d_ndv_add_bytes(ndv, (*dr.p.add(i)).cast::<u8>(), *dr.len.add(i)) };
            }
            // SAFETY: records exact dictionary cardinality.
            unsafe { sift_f2d_col_stats_set_ndv_exact(b, c as c_int, dr.n) };
        }
    }
    // SAFETY: serializes col stats section.
    unsafe { sift_f2d_col_stats_finish(b, ng, len) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_col_stats`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_part_col_stats`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_col_stats(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_part_col_stats(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_part_col_stats(
    rel: *mut c_void,
    part: *const c_void,
    cs: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = false };
        // SAFETY: checks whether `SEC_COL_STATS` exists.
        if unsafe { sift_f2d_part_section(part, SEC_COL_STATS) }.is_null() {
            return Ok(());
        }
        let mut blob: *mut c_void = ptr::null_mut();
        let mut len = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: reads `SEC_COL_STATS` under SIFT_HOST_TRY.
            unsafe { sift_f2d_part_read_sec_try(rel, part, SEC_COL_STATS, &mut len, &mut blob, eb) }
        })?;
        // SAFETY: `SiftPart.hdr` is `CPartHeaderData` at offset 0.
        let hdr = unsafe { &*part.cast::<CPartHeaderData>() };
        // SAFETY: opens col stats section.
        let emsg = unsafe { sift_f2d_col_stats_open(blob, len, hdr.ncols, hdr.ngranules, cs) };
        if !emsg.is_null() {
            // SAFETY: `emsg` is NUL-terminated.
            let s = unsafe { core::ffi::CStr::from_ptr(emsg) }
                .to_str()
                .unwrap_or("corrupt col stats");
            return Err(corrupt_err(format!("{s}.")));
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_marks_join`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_marks_join`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_marks_join(
    p_0: *mut c_void,
    p_1: *const *mut c_void,
    p_2: c_int,
    p_3: *mut CSecInput,
    p_4: *mut c_int,
    p_5: *mut u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_f2_marks_join(p_0, p_1, p_2, p_3, p_4, p_5, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_f2_marks_join(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ext_flags: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        let read_all_blobs = |tag: u16| -> Result<
            (Vec<*const c_void>, Vec<u64>, usize),
            sift_host::SiftError,
        > {
            let mut blobs: Vec<*const c_void> = vec![ptr::null(); nu];
            let mut lens: Vec<u64> = vec![0; nu];
            let mut have = 0usize;
            for i in 0..nu {
                let mut b: *mut c_void = ptr::null_mut();
                let mut l = 0u64;
                if let Err(e) = crate::guard::host_try(|eb| {
                    // SAFETY: reads section `tag` under SIFT_HOST_TRY.
                    unsafe { sift_f2d_part_read_sec_try(rel, *src.add(i), tag, &mut l, &mut b, eb) }
                }) {
                    for pb in &blobs[..i] {
                        if !pb.is_null() {
                            // SAFETY: frees partial blobs on error.
                            unsafe { pg_free(pb.cast_mut()) };
                        }
                    }
                    return Err(e);
                }
                blobs[i] = b;
                lens[i] = l;
                if !b.is_null() {
                    have += 1;
                }
            }
            Ok((blobs, lens, have))
        };
        let (mblobs, mlens, mhave) = read_all_blobs(SEC_MERGEABLE_STATS)?;
        if mhave == nu && nu > 0 {
            let mut mlen = 0u64;
            // SAFETY: merges mergeable stats blobs.
            let mjoined = unsafe {
                sift_f2d_marks_join_merge(
                    0,
                    mblobs.as_ptr(),
                    mlens.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    n,
                    &mut mlen,
                )
            };
            if !mjoined.is_null() {
                // SAFETY: appends merged section.
                unsafe {
                    sift_f2d_part_add_section(
                        secs,
                        nsec,
                        SEC_MERGEABLE_STATS,
                        0,
                        mjoined,
                        mlen,
                        false,
                    );
                }
            }
        }
        let specs = [
            (1, SEC_KEY_MARKS, SIFT_PART_EXT_KEY_MARKS),
            (2, SEC_COL_STATS, SIFT_PART_EXT_COL_STATS),
            (3, SEC_TIME_DAYMASK, 0u8),
        ];
        for (kind, tag, flag) in specs {
            let (blobs, lens, have) = match read_all_blobs(tag) {
                Ok(v) => v,
                Err(e) => {
                    for mb in &mblobs {
                        if !mb.is_null() {
                            // SAFETY: frees mblobs on error.
                            unsafe { pg_free(mb.cast_mut()) };
                        }
                    }
                    return Err(e);
                }
            };
            if have == nu && nu > 0 {
                let mut len = 0u64;
                let (mbp, mlp) = if mhave == nu {
                    (mblobs.as_ptr(), mlens.as_ptr())
                } else {
                    (ptr::null(), ptr::null())
                };
                // SAFETY: concatenates/merges section blobs.
                let joined = unsafe {
                    sift_f2d_marks_join_merge(
                        kind,
                        blobs.as_ptr(),
                        lens.as_ptr(),
                        mbp,
                        mlp,
                        n,
                        &mut len,
                    )
                };
                if !joined.is_null() {
                    // SAFETY: adds joined section and sets ext flag.
                    unsafe {
                        sift_f2d_part_add_section(secs, nsec, tag, 0, joined, len, false);
                        *ext_flags |= flag;
                    }
                }
            }
            for pb in blobs {
                if !pb.is_null() {
                    // SAFETY: frees temporary section blob.
                    unsafe { pg_free(pb.cast_mut()) };
                }
            }
        }
        for mb in mblobs {
            if !mb.is_null() {
                // SAFETY: frees temporary mblob.
                unsafe { pg_free(mb.cast_mut()) };
            }
        }
        let _ = pg_alloc;
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_seed_filter`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_seed_filter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_seed_filter(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: *const CColPred,
    p_4: c_int,
    p_5: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_f2_seed_filter(p_0, p_1, p_2, p_3, p_4, p_5, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_f2_seed_filter(
    rel: *mut c_void,
    part: *const c_void,
    d: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    af: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: seeds adaptive filter from col stats under SIFT_HOST_TRY.
        let st =
            unsafe { sift_f2d_seed_filter_apply_try(rel, part, d, preds, npreds, af, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}
