//! Split submodule of `summary`.

use super::*;

pub(super) fn p1_summary_observe_rowbuf_impl(
    sum: &mut CP1WorkerSummary,
    rb: &CRowBuf,
) -> Result<(), SiftError> {
    if rb.n == 0 {
        return Ok(());
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch(sum.cx) };
    let res: Result<(), SiftError> = (|| {
        sum.total_rows += rb.n as u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let f = unsafe { &*sum.f };
        for c in 0..rb.ncols as usize {
            // SAFETY: `sum.cols` holds `rb.ncols` entries; `rb` column arrays hold `nv` entries.
            let (cs, nv, isnull_opt, tag_opt, is_key_leaf) = unsafe {
                let cs = &mut *sum.cols.add(c);
                let nv = rowbuf_values(rb, c);
                let nu_p = *rb.isnull.add(c);
                let tg_p = if rb.tag.is_null() {
                    ptr::null()
                } else {
                    *rb.tag.add(c)
                };
                let kl = !f.key_leaf.is_null() && *f.key_leaf.add(c);
                (
                    cs,
                    nv,
                    if nu_p.is_null() {
                        None
                    } else {
                        Some(raw_slice(nu_p, nv as usize))
                    },
                    if tg_p.is_null() {
                        None
                    } else {
                        Some(raw_slice(tg_p, nv as usize))
                    },
                    kl,
                )
            };
            if !cs.has_exc && tag_opt.is_some_and(tags_have_exc) {
                cs.has_exc = true;
            }
            if is_key_leaf {
                scan_key_presence(
                    isnull_opt,
                    tag_opt,
                    nv as usize,
                    &mut cs.any_key_present,
                    &mut cs.any_key_absent,
                );
            }
            if cs.kind == (SIFT_CELL_INT as u8) {
                // SAFETY: integer column `c` holds `nv` `i64` entries.
                let iv = unsafe { raw_slice(*rb.i.add(c), nv as usize) };
                let mut non_null = cs.non_null_count;
                let mut has_range = cs.has_int_range;
                let mut imin = cs.int_min;
                let mut imax = cs.int_max;
                let mut hll = cs.distinct_est_hll;
                observe_int_col(
                    iv,
                    isnull_opt,
                    nv as usize,
                    &mut non_null,
                    &mut has_range,
                    &mut imin,
                    &mut imax,
                    &mut hll,
                    |v| {
                        if !cs.int_overflow && cs.group1 == 0 {
                            p1_int_seen_add(cs, v);
                        }
                    },
                );
                cs.non_null_count = non_null;
                cs.has_int_range = has_range;
                cs.int_min = imin;
                cs.int_max = imax;
                cs.distinct_est_hll = hll;
            } else if cs.kind == (SIFT_CELL_F8 as u8) {
                // SAFETY: float8 column `c` holds `nv` entries; `f8_samp` holds `sample_cap` entries.
                let (fv, samp) = unsafe {
                    (
                        raw_slice(*rb.f.add(c), nv as usize),
                        raw_slice_mut(cs.f8_samp, cs.sample_cap as usize),
                    )
                };
                observe_f8_reservoir(
                    fv,
                    isnull_opt,
                    nv as usize,
                    samp,
                    &mut cs.nsamples,
                    cs.sample_cap,
                    &mut cs.seen,
                    &mut cs.non_null_count,
                    &mut sum.prng_state,
                );
            } else {
                // SAFETY: string column `c` holds `nv` pointers and lengths.
                let (sv, slen) = unsafe {
                    (
                        raw_slice(*rb.s.add(c), nv as usize),
                        raw_slice(*rb.slen.add(c), nv as usize),
                    )
                };
                let mut track_dict = !cs.dict_overflow && cs.hint == SIFT_CHINT_AUTO;
                let mut step = if track_dict { 1 } else { (nv / 64).max(1) };
                let mut samp_mask = if cs.non_null_count > 65536 && cs.nsamples >= cs.sample_cap {
                    1023u32
                } else {
                    15u32
                };
                let mut fast = [-1i32; P1_FAST_SLOTS];
                let use_fast = track_dict && nv >= 32;
                let mut last_id = -1i32;
                let mut last_len = 0u32;
                let mut last_off = 0u32;
                let mut ddata = cs.dict_bytes.data;
                let mut i = 0u32;
                while i < nv {
                    let iu = i as usize;
                    if !isnull_opt.is_some_and(|nu| nu[iu]) {
                        let s = sv[iu];
                        let len = slen[iu];
                        cs.non_null_count += step as u64;
                        cs.total_str_bytes += (len as u64) * (step as u64);
                        if track_dict {
                            // SAFETY: `s` holds `len` readable bytes when `len > 0`.
                            let s_sl = unsafe { raw_slice(s.cast::<u8>(), len as usize) };
                            let hit_mru = last_id >= 0
                                && last_len == len
                                && (len == 0
                                    // SAFETY: `ddata + last_off` holds `len` readable bytes.
                                    || unsafe {
                                        raw_slice(ddata.add(last_off as usize).cast::<u8>(), len as usize)
                                    } == s_sl);
                            if hit_mru {
                                // SAFETY: `last_id < cs.dict_n`.
                                unsafe { *cs.dict_freq.add(last_id as usize) += 1 };
                            } else {
                                let slot = if use_fast {
                                    p1_fast_str_slot(s, len)
                                } else {
                                    0
                                };
                                let fid = if use_fast { fast[slot] } else { -1 };
                                let hit_fast = fid >= 0
                                    // SAFETY: `fid < cs.dict_n`.
                                    && unsafe {
                                        let flen = *cs.dict_len.add(fid as usize);
                                        flen == len
                                            && (len == 0
                                                || raw_slice(
                                                    ddata
                                                        .add(*cs.dict_off.add(fid as usize) as usize)
                                                        .cast::<u8>(),
                                                    len as usize,
                                                ) == s_sl)
                                    };
                                if hit_fast {
                                    // SAFETY: `fid < cs.dict_n`.
                                    unsafe {
                                        *cs.dict_freq.add(fid as usize) += 1;
                                        last_id = fid;
                                        last_len = len;
                                        last_off = *cs.dict_off.add(fid as usize);
                                    }
                                } else {
                                    // SAFETY: `s` holds `len` readable bytes.
                                    let h = unsafe {
                                        sift_host_hash_bytes(s.cast::<u8>(), len as usize)
                                    };
                                    let mut is_new = false;
                                    let id =
                                        dict_set_insert_id(cs, s, len, h, 1, Some(&mut is_new))?;
                                    if is_new || cs.dict_overflow {
                                        hll_add(
                                            &mut cs.distinct_est_hll,
                                            fmix64(((h as u64) << 32) | (len as u64)),
                                        );
                                    }
                                    if cs.dict_overflow {
                                        track_dict = false;
                                        step = (nv / 64).max(1);
                                    } else {
                                        ddata = cs.dict_bytes.data;
                                        last_id = id;
                                        last_len = len;
                                        // SAFETY: `id < cs.dict_n`.
                                        last_off = unsafe { *cs.dict_off.add(id as usize) };
                                        if use_fast {
                                            fast[slot] = id;
                                        }
                                    }
                                }
                            }
                        } else {
                            // SAFETY: `s` holds `len` readable bytes.
                            let h = unsafe { sift_host_hash_bytes(s.cast::<u8>(), len as usize) };
                            hll_add(
                                &mut cs.distinct_est_hll,
                                fmix64(((h as u64) << 32) | (len as u64)),
                            );
                        }
                        if cs.sample_cap > 0 && (step > 1 || (i & samp_mask) == 0) {
                            let tg = tag_opt.map_or(0, |t| t[iu]);
                            observe_str_sample(&mut sum.prng_state, cs, s, len, tg)?;
                            if cs.non_null_count > 65536 && cs.nsamples >= cs.sample_cap {
                                samp_mask = 1023;
                            }
                        }
                    }
                    i += step;
                }
            }
        }
        if !sum.preagg_rb.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let prb = unsafe { &mut *sum.preagg_rb };
            if (prb.n as u32) < sum.preagg_cap && (prb.mem_bytes as usize) < sum.preagg_mem_cap {
                let step = (rb.n / 64).max(1);
                let mut r = 0;
                while r < rb.n
                    && (prb.n as u32) < sum.preagg_cap
                    && (prb.mem_bytes as usize) < sum.preagg_mem_cap
                {
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_r3_rowbuf_copy_row(prb, rb, r, FROZEN_TRANSACTION_ID, 0, 0, eb)
                        }
                    })?;
                    r += step;
                }
            }
        }
        Ok(())
    })();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    res
}

pub(super) fn p1_summary_serialize_impl(
    sum: &CP1WorkerSummary,
) -> Result<(*mut c_void, usize), SiftError> {
    let mut buf = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    sb_init(&mut buf)?;
    let res: Result<(), SiftError> = (|| {
        sb_append(&mut buf, &P1_SUM_MAGIC.to_ne_bytes())?;
        sb_append(&mut buf, &(sum.ncols as u32).to_ne_bytes())?;
        sb_append(&mut buf, &sum.total_rows.to_ne_bytes())?;
        for c in 0..sum.ncols as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cs = unsafe { &*sum.cols.add(c) };
            let flags = [
                cs.kind,
                u8::from(cs.dict_overflow),
                u8::from(cs.has_exc),
                u8::from(cs.any_key_present),
                u8::from(cs.any_key_absent),
                u8::from(cs.has_int_range),
                u8::from(cs.int_overflow),
                if cs.int_overflow { 0 } else { cs.int_ndist },
            ];
            sb_append(&mut buf, &flags)?;
            sb_append(&mut buf, &cs.int_min.to_ne_bytes())?;
            sb_append(&mut buf, &cs.int_max.to_ne_bytes())?;
            if !cs.int_overflow && cs.int_ndist > 0 {
                sb_append_raw(
                    &mut buf,
                    cs.int_seen.as_ptr().cast::<u8>(),
                    (cs.int_ndist as usize) * 8,
                )?;
            }
            sb_append(&mut buf, &cs.non_null_count.to_ne_bytes())?;
            sb_append(&mut buf, &cs.total_str_bytes.to_ne_bytes())?;
            sb_append_raw(&mut buf, cs.distinct_est_hll.as_ptr().cast::<u8>(), 64 * 8)?;
            let dn = if cs.dict_overflow { 0 } else { cs.dict_n };
            let dbytes = if cs.dict_overflow {
                0
            } else {
                cs.dict_bytes.len as u32
            };
            sb_append(&mut buf, &dn.to_ne_bytes())?;
            sb_append(&mut buf, &dbytes.to_ne_bytes())?;
            if !cs.dict_overflow && cs.dict_n > 0 {
                sb_append_raw(&mut buf, cs.dict_off.cast::<u8>(), (cs.dict_n as usize) * 4)?;
                sb_append_raw(&mut buf, cs.dict_len.cast::<u8>(), (cs.dict_n as usize) * 4)?;
                sb_append_raw(
                    &mut buf,
                    cs.dict_freq.cast::<u8>(),
                    (cs.dict_n as usize) * 8,
                )?;
                if cs.dict_bytes.len > 0 {
                    sb_append_raw(
                        &mut buf,
                        cs.dict_bytes.data.cast::<u8>(),
                        cs.dict_bytes.len as usize,
                    )?;
                }
            }
            sb_append(&mut buf, &cs.nsamples.to_ne_bytes())?;
            if cs.kind == (SIFT_CELL_STR as u8) && cs.nsamples > 0 {
                for i in 0..cs.nsamples as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sl = unsafe { *cs.str_samp_len.add(i) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let tg = unsafe { *cs.str_samp_tag.add(i) };
                    sb_append(&mut buf, &sl.to_ne_bytes())?;
                    sb_append(&mut buf, &[tg])?;
                    if sl > 0 {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let sp = unsafe { *cs.str_samp.add(i) };
                        sb_append_raw(&mut buf, sp.cast::<u8>(), sl as usize)?;
                    }
                }
            } else if cs.kind == (SIFT_CELL_F8 as u8) && cs.nsamples > 0 {
                sb_append_raw(
                    &mut buf,
                    cs.f8_samp.cast::<u8>(),
                    (cs.nsamples as usize) * 8,
                )?;
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(buf.data.cast()) };
        return Err(e);
    }
    Ok((buf.data.cast(), buf.len as usize))
}

pub(crate) fn rd_bytes(
    p: &mut *const u8,
    end: *const u8,
    dst: *mut u8,
    n: usize,
) -> Result<(), SiftError> {
    if (end as usize).saturating_sub(*p as usize) < n {
        return Err(invalid_err("sift: p1 summary truncated"));
    }
    if n > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(*p, dst, n);
            *p = (*p).add(n);
        }
    }
    Ok(())
}

pub(crate) fn rd_u32(p: &mut *const u8, end: *const u8) -> Result<u32, SiftError> {
    let mut b = [0u8; 4];
    rd_bytes(p, end, b.as_mut_ptr(), 4)?;
    Ok(u32::from_ne_bytes(b))
}

pub(crate) fn rd_u64(p: &mut *const u8, end: *const u8) -> Result<u64, SiftError> {
    let mut b = [0u8; 8];
    rd_bytes(p, end, b.as_mut_ptr(), 8)?;
    Ok(u64::from_ne_bytes(b))
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_hll_estimate(hll: *const u64) -> u64 {
    p1_hll_estimate_impl(hll)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_dict_set_free(cs: *mut CP1ColSummary) {
    if !cs.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        p1_dict_set_free_impl(unsafe { &mut *cs });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_p1_summary_free(sum: *mut CP1WorkerSummary) {
    if sum.is_null() {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let sum = unsafe { &mut *sum };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let mut freed = unsafe { sift_r3_p1_ctx_mem_allocated(sum.cx) };
    if !sum.preagg_rb.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        freed += unsafe { sift_r3_p1_ctx_mem_allocated((*sum.preagg_rb).cx) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rowbuf_free(sum.preagg_rb) };
        sum.preagg_rb = ptr::null_mut();
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_rb_ctx_delete(sum.cx);
        sift_r3_p1_mem_release_os(freed);
    }
}

// ---- Throwing entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_dict_set_insert(
    cs: *mut CP1ColSummary,
    s: *const c_char,
    len: u32,
    hash: u32,
    freq: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let _ = dict_set_insert_id(unsafe { &mut *cs }, s, len, hash, freq, None)?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_summary_begin(
    f: *const CF2Rel,
    budget: usize,
    seed: u64,
    out: *mut *mut CP1WorkerSummary,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sum = p1_summary_begin_impl(unsafe { &*f }, budget, seed)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = sum };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_summary_observe_rowbuf(
    sum: *mut CP1WorkerSummary,
    rb: *const CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if sum.is_null() || rb.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        p1_summary_observe_rowbuf_impl(unsafe { &mut *sum }, unsafe { &*rb })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_summary_serialize(
    sum: *const CP1WorkerSummary,
    out_ptr: *mut *mut c_void,
    out_len: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let (p, l) = p1_summary_serialize_impl(unsafe { &*sum })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out_ptr = p;
            *out_len = l;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_sb_put_u32(
    s: *mut CStringInfoData,
    v: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::ffi_guard!(err, { sb_append(unsafe { &mut *s }, &v.to_ne_bytes()) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_sb_put_u64(
    s: *mut CStringInfoData,
    v: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::ffi_guard!(err, { sb_append(unsafe { &mut *s }, &v.to_ne_bytes()) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_rd_u32(
    p: *mut *const c_char,
    end: *const c_char,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut cur = unsafe { (*p).cast::<u8>() };
        let v = rd_u32(&mut cur, end.cast::<u8>())?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *p = cur.cast::<c_char>();
            *out = v;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_rd_u64(
    p: *mut *const c_char,
    end: *const c_char,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut cur = unsafe { (*p).cast::<u8>() };
        let v = rd_u64(&mut cur, end.cast::<u8>())?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *p = cur.cast::<c_char>();
            *out = v;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_rd_bytes(
    p: *mut *const c_char,
    end: *const c_char,
    dst: *mut c_void,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut cur = unsafe { (*p).cast::<u8>() };
        rd_bytes(&mut cur, end.cast::<u8>(), dst.cast::<u8>(), n)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *p = cur.cast::<c_char>() };
        Ok(())
    })
}
