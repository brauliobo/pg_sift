//! Submodule `fsst` of `granule_filter_ffi`.

pub(crate) mod eval;
pub use self::eval::{
    sift_cf_cc_filter_a, sift_cfstr_bits_live_a, sift_granule_filter_compressed_live_a,
    sift_r3_cfilt_compile, sift_r3_dict_pred_prepare, sift_r3_fsst_pred_prepare,
    sift_r3_granule_filter_compressed_live, sift_r3_granule_filter_compressed_live_ex,
    sift_r3_granule_filter_ex,
};

use super::*;

fn fsst_needle_make(t: *const c_void, p: &CColPred, j: usize) -> Result<CFsstNeedle, SiftError> {
    // SAFETY: `p.vals` has entry `j`.
    let v = unsafe { &*p.vals.add(j) };
    let needle = v.v_bits as usize as *const c_char;
    let nlen = v.len;
    let enc = scope_alloc(2 * nlen as usize + 2, false)?.cast::<u8>();
    let mut raw = nlen;
    let elen = if p.op == (SIFT_COLOP_PREFIX as i32) {
        // SAFETY: `sift_fsst_encode_safe_prefix` never longjmps.
        unsafe { sift_fsst_encode_safe_prefix(t, needle, nlen, enc, &mut raw) }
    } else {
        // SAFETY: `sift_fsst_encode` never longjmps.
        unsafe { sift_fsst_encode(t, needle, nlen, enc) }
    };
    Ok(CFsstNeedle { enc, elen, raw })
}

#[inline]
fn fsst_hash(s: &[u8]) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for &b in s {
        h = (h ^ (b as u32)).wrapping_mul(16_777_619);
    }
    h
}

pub(crate) fn fsst_pred_prepare_impl(
    fsst: *const c_void,
    p: &CColPred,
) -> Result<*mut CFsstPredCache, SiftError> {
    let set = p.op == (SIFT_COLOP_IN as i32) || p.op == (SIFT_COLOP_NOTIN as i32);
    let n = if set { p.nvals } else { 1 };
    let (fc_ptr, needles) =
        super::scope_alloc_pair::<CFsstPredCache, CFsstNeedle>(n.max(1) as usize)?;
    // SAFETY: `fc_ptr` is newly allocated.
    let fc = unsafe { &mut *fc_ptr };
    fc.fsst = fsst;
    fc.n = n;
    fc.needles = needles;
    fc.min_elen = u32::MAX;
    for j in 0..n as usize {
        let nd = match fsst_needle_make(fsst, p, j) {
            Ok(nd) => nd,
            Err(e) => {
                for prev in 0..j {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { scope_free((*needles.add(prev)).enc.cast()) };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    scope_free(needles.cast());
                    scope_free(fc_ptr.cast());
                }
                return Err(e);
            }
        };
        // SAFETY: `j < n`.
        unsafe { *needles.add(j) = nd };
        if nd.elen < fc.min_elen {
            fc.min_elen = nd.elen;
        }
        if nd.elen > fc.max_elen {
            fc.max_elen = nd.elen;
        }
        if nd.elen < 64 {
            fc.len_mask |= 1u64 << nd.elen;
        } else {
            fc.has_long = true;
        }
    }
    if set && n > FSST_SET_MIN {
        let cap = ((n as u32) * 2).max(16).next_power_of_two();
        let ht = match scope_alloc_t::<CFsstHashSlot>(cap as usize, true) {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { fsst_pred_free(fc_ptr) };
                return Err(e);
            }
        };
        fc.ht = ht;
        fc.ht_mask = cap - 1;
        for j in 0..n as usize {
            // SAFETY: `j < n`.
            let nd = unsafe { *needles.add(j) };
            let slice = if nd.elen == 0 {
                &[]
            } else {
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                unsafe { slice::from_raw_parts(nd.enc, nd.elen as usize) }
            };
            let h = fsst_hash(slice);
            let mut at = h & fc.ht_mask;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            while unsafe { (*ht.add(at as usize)).idx } != 0 {
                at = (at + 1) & fc.ht_mask;
            }
            // SAFETY: `at < cap`.
            unsafe {
                *ht.add(at as usize) = CFsstHashSlot {
                    hash: h,
                    idx: (j as u32) + 1,
                };
            }
        }
    }
    Ok(fc_ptr)
}

unsafe fn fsst_pred_free(fc: *mut CFsstPredCache) {
    if fc.is_null() {
        return;
    }
    // SAFETY: `fc` was allocated by `fsst_pred_prepare_impl`.
    unsafe {
        for j in 0..(*fc).n as usize {
            scope_free((*(*fc).needles.add(j)).enc.cast());
        }
        scope_free((*fc).needles.cast());
        if !(*fc).ht.is_null() {
            scope_free((*fc).ht.cast());
        }
        scope_free(fc.cast());
    }
}

fn fsst_set_contains(fc: &CFsstPredCache, s: &[u8]) -> bool {
    let h = fsst_hash(s);
    let mut at = h & fc.ht_mask;
    loop {
        // SAFETY: `at <= fc.ht_mask`.
        let slot = unsafe { *fc.ht.add(at as usize) };
        if slot.idx == 0 {
            return false;
        }
        if slot.hash == h {
            // SAFETY: `slot.idx - 1 < fc.n`.
            let nd = unsafe { *fc.needles.add(slot.idx as usize - 1) };
            if nd.elen as usize == s.len() {
                let ns = if nd.elen == 0 {
                    &[]
                } else {
                    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                    unsafe { slice::from_raw_parts(nd.enc, nd.elen as usize) }
                };
                if ns == s {
                    return true;
                }
            }
        }
        at = (at + 1) & fc.ht_mask;
    }
}

#[inline]
fn dense_and(probe: *mut u64, live: *const u64, nn: u32) {
    if !live.is_null() {
        let nw = (nn as usize).div_ceil(64);
        for w in 0..nw {
            // SAFETY: `probe` and `live` have `nw` words.
            unsafe { *probe.add(w) &= *live.add(w) };
        }
    }
}

fn fsst_rows(
    f: &CFsstChunk,
    enc: *const u8,
    elen: u32,
    hi: i64,
    nn: u32,
    probe: *const u64,
    dense: *mut u64,
    tail: *const u8,
    tail_len: u32,
) -> bool {
    let mut any = false;
    let enc_s = if elen == 0 {
        &[]
    } else {
        // SAFETY: `enc` has `elen` bytes.
        unsafe { slice::from_raw_parts(enc, elen as usize) }
    };
    let tail_s = if tail_len == 0 {
        &[]
    } else {
        // SAFETY: `tail` has `tail_len` bytes.
        unsafe { slice::from_raw_parts(tail, tail_len as usize) }
    };
    let nw = (nn as usize).div_ceil(64);
    for w in 0..nw {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut bits = unsafe { *probe.add(w) };
        while bits != 0 {
            let k = ((w as u32) << 6) + bits.trailing_zeros();
            bits &= bits - 1;
            // SAFETY: `k < nn`.
            let cl = unsafe { *f.clen.add(k as usize) };
            if cl < elen as i64 || cl > hi {
                continue;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let s = unsafe { f.coded.add(*f.off.add(k as usize) as usize) };
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            if elen > 0 && unsafe { slice::from_raw_parts(s, elen as usize) } != enc_s {
                continue;
            }
            if tail_len > 0 {
                let mut out = [0u8; 8 * 2 * 8 + SIFT_FSST_SLACK as usize + 16];
                let rem = (cl as u32) - elen;
                let take = rem.min(2 * tail_len);
                // SAFETY: `s + elen` has `rem` coded bytes.
                let mut got =
                    unsafe { sift_fsst_decode(f.t, s.add(elen as usize), take, out.as_mut_ptr()) };
                if got == u32::MAX && take < rem {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    got = unsafe {
                        sift_fsst_decode(f.t, s.add(elen as usize), take + 1, out.as_mut_ptr())
                    };
                }
                if got == u32::MAX || got < tail_len || &out[..tail_len as usize] != tail_s {
                    continue;
                }
            }
            // SAFETY: `k < nn`.
            unsafe { *dense.add((k >> 6) as usize) |= 1u64 << (k & 63) };
            any = true;
        }
    }
    any
}

fn fsst_each_dense(
    cp: &CCfiltPred,
    f: &mut CFsstChunk,
    nn: u32,
    dense_live: *const u64,
    dense: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `cp.pred` is valid.
    let p = unsafe { &*cp.pred };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let fc = if !cp.fsst_part.is_null() && unsafe { (*cp.fsst_part).fsst } == f.t {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        Some(unsafe { &*cp.fsst_part })
    } else {
        None
    };
    let nvals = if p.op == (SIFT_COLOP_IN as i32) || p.op == (SIFT_COLOP_NOTIN as i32) {
        p.nvals
    } else {
        1
    };
    let mut any = false;
    let mut probe = [0u64; SIFT_CFILT_DENSE_WORDS];
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let lens_rs = unsafe { sift_cc_rs_handle(f.lens) };
    for j in 0..nvals as usize {
        let (nd, owned) = if let Some(cache) = fc {
            // SAFETY: `j < cache.n`.
            (unsafe { *cache.needles.add(j) }, false)
        } else {
            (fsst_needle_make(f.t, p, j)?, true)
        };
        let hi = if p.op == (SIFT_COLOP_PREFIX as i32) {
            i64::MAX
        } else {
            nd.elen as i64
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_rs_cc_filter_live(
                lens_rs,
                nd.elen as i64,
                hi,
                ptr::null(),
                probe.as_mut_ptr(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            if owned {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(nd.enc.cast()) };
            }
            return Err(err_from_buf(st, &eb));
        }
        dense_and(probe.as_mut_ptr(), dense_live, nn);
        if dense_result_live(probe.as_mut_ptr(), ptr::null(), nn, nn) != SIFT_CFILT_ALL_FALSE {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st2 = unsafe { sift_rs_fsst_chunk_offsets_for(f, nn, probe.as_ptr(), &mut eb) };
            if st2 != SiftStatus::Ok {
                if owned {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { scope_free(nd.enc.cast()) };
                }
                return Err(err_from_buf(st2, &eb));
            }
            // SAFETY: `p.vals[j]` is valid.
            let v = unsafe { &*p.vals.add(j) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tail = unsafe { (v.v_bits as usize as *const u8).add(nd.raw as usize) };
            let tail_len = v.len - nd.raw;
            any |= fsst_rows(
                f,
                nd.enc,
                nd.elen,
                hi,
                nn,
                probe.as_ptr(),
                dense,
                tail,
                tail_len,
            );
        }
        if owned {
            // SAFETY: `nd.enc` was allocated by `fsst_needle_make`.
            unsafe { scope_free(nd.enc.cast()) };
        }
    }
    Ok(any)
}

fn fsst_set_dense(
    cp: &CCfiltPred,
    f: &mut CFsstChunk,
    nn: u32,
    dense_live: *const u64,
    dense: *mut u64,
) -> Result<bool, SiftError> {
    let mut own: *mut CFsstPredCache = ptr::null_mut();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let fc: &CFsstPredCache = if !cp.fsst_part.is_null() && unsafe { (*cp.fsst_part).fsst } == f.t {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &*cp.fsst_part }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        own = fsst_pred_prepare_impl(f.t, unsafe { &*cp.pred })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &*own }
    };
    let mut probe = [0u64; SIFT_CFILT_DENSE_WORDS];
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let lens_rs = unsafe { sift_cc_rs_handle(f.lens) };
    let res: Result<bool, SiftError> = (|| {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_rs_cc_filter_live(
                    lens_rs,
                    fc.min_elen as i64,
                    fc.max_elen as i64,
                    ptr::null(),
                    probe.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        dense_and(probe.as_mut_ptr(), dense_live, nn);
        let mut any = false;
        if dense_result_live(probe.as_mut_ptr(), ptr::null(), nn, nn) != SIFT_CFILT_ALL_FALSE {
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_fsst_chunk_offsets_for(f, nn, probe.as_ptr(), eb) }
            })?;
            let nw = (nn as usize).div_ceil(64);
            for (w, &pw) in probe.iter().enumerate().take(nw) {
                let mut bits = pw;
                while bits != 0 {
                    let k = ((w as u32) << 6) + bits.trailing_zeros();
                    bits &= bits - 1;
                    // SAFETY: `k < nn`.
                    let el = unsafe { *f.clen.add(k as usize) } as u32;
                    let len_ok = if el < 64 {
                        ((fc.len_mask >> el) & 1) != 0
                    } else {
                        fc.has_long
                    };
                    if !len_ok {
                        continue;
                    }
                    let s = if el == 0 {
                        &[]
                    } else {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            slice::from_raw_parts(
                                f.coded.add(*f.off.add(k as usize) as usize),
                                el as usize,
                            )
                        }
                    };
                    if fsst_set_contains(fc, s) {
                        // SAFETY: `w < nw`.
                        unsafe { *dense.add(w) |= 1u64 << (k & 63) };
                        any = true;
                    }
                }
            }
        }
        Ok(any)
    })();
    if !own.is_null() {
        // SAFETY: `own` was allocated above.
        unsafe { fsst_pred_free(own) };
    }
    res
}

fn fsst_dense(
    cp: &CCfiltPred,
    c: &CChunk,
    dense_live: *const u64,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: `cp.pred` is valid.
    let p = unsafe { &*cp.pred };
    if !matches!(
        p.op as u32,
        SIFT_COLOP_EQ | SIFT_COLOP_NE | SIFT_COLOP_IN | SIFT_COLOP_NOTIN | SIFT_COLOP_PREFIX
    ) {
        return Ok(SIFT_CFILT_UNSUPPORTED);
    }
    let nn = c.nnonnull as u32;
    let invert = p.op == (SIFT_COLOP_NE as i32) || p.op == (SIFT_COLOP_NOTIN as i32);
    let set = (p.op == (SIFT_COLOP_IN as i32) || p.op == (SIFT_COLOP_NOTIN as i32))
        && p.nvals > FSST_SET_MIN;
    let mut f = fsst_chunk_zeroed();
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_rs_fsst_chunk_open` is pure Rust.
        unsafe { sift_rs_fsst_chunk_open(c, &mut f, &mut ok, eb) }
    })?;
    if !ok {
        return Err(corrupt_err(
            "sift: the symbol table of a string chunk is damaged",
        ));
    }
    // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
    unsafe { ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS) };
    let any = if set {
        fsst_set_dense(cp, &mut f, nn, dense_live, dense)
    } else {
        fsst_each_dense(cp, &mut f, nn, dense_live, dense)
    };
    // SAFETY: `f` was opened above.
    unsafe { sift_fsst_chunk_close(&mut f) };
    let any = any?;
    if !any {
        return Ok(if invert && nn > 0 {
            SIFT_CFILT_ALL_TRUE
        } else {
            SIFT_CFILT_ALL_FALSE
        });
    }
    if invert {
        dense_invert(dense, nn);
    }
    Ok(dense_result_live(dense, ptr::null(), nn, nn))
}

fn validity_words(c: &CChunk, valid: *mut u64) {
    let nrows = c.nrows as u32;
    let nw = (nrows as usize).div_ceil(64);
    // SAFETY: `valid` has `nw` words and `c.validity` has `ceil(nrows / 8)` bytes.
    unsafe {
        ptr::write_bytes(valid, 0, nw);
        ptr::copy_nonoverlapping(c.validity, valid.cast::<u8>(), (nrows as usize).div_ceil(8));
        if (nrows & 63) != 0 {
            *valid.add(nw - 1) &= (1u64 << (nrows & 63)) - 1;
        }
    }
}

fn dense_live_make(c: &CChunk, live: *const u64, dense_live: *mut u64) -> u32 {
    let nrows = c.nrows as u32;
    let nw = (nrows as usize).div_ceil(64);
    // SAFETY: `dense_live` has `SIFT_CFILT_DENSE_WORDS` words.
    unsafe { ptr::write_bytes(dense_live, 0, SIFT_CFILT_DENSE_WORDS) };
    if c.validity.is_null() {
        let mut n = 0u32;
        // SAFETY: `live` has `nw` words.
        unsafe { ptr::copy_nonoverlapping(live, dense_live, nw) };
        dense_clear_tail(dense_live, nrows);
        for w in 0..nw {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            n += unsafe { *dense_live.add(w) }.count_ones();
        }
        return n;
    }
    let mut valid = [0u64; SIFT_CFILT_WORDS];
    validity_words(c, valid.as_mut_ptr());
    let mut n = 0u32;
    let mut rank = 0u32;
    for (w, &vw) in valid.iter().enumerate().take(nw) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut bits = unsafe { *live.add(w) } & vw;
        while bits != 0 {
            let b = bits.trailing_zeros();
            let k = rank + (vw & ((1u64 << b) - 1)).count_ones();
            // SAFETY: `k < c.nnonnull <= SIFT_GRANULE_ROWS`.
            unsafe { *dense_live.add((k >> 6) as usize) |= 1u64 << (k & 63) };
            n += 1;
            bits &= bits - 1;
        }
        rank += vw.count_ones();
    }
    n
}
