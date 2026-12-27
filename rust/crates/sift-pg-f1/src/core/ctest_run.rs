//! C-ABI FFI exports for Format 1 chunk test execution (`sift_ctest_run`, `sift_ccodes_below`).

use core::ffi::{c_char, c_int};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::CcChunk;
use sift_host::SiftError;

use crate::c_host::CAbiHost;
use crate::core::chunk::{decode_chunk_i64_inner, decode_strs_inner, istr_split_slice};
use crate::core::ctest::{
    COL_TEST_IS_NULL, COL_TEST_LUT, COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_NULL,
    COL_TEST_NOT_RANGE, COL_TEST_NOT_SET, COL_TEST_RANGE, COL_TEST_SET, COL_TEST_STRS,
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT,
    SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE,
    SIFT_COL_CMP_NOTCONTAINS, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_SUFFIX, SiftCStrSetC, SiftCTestC,
    SiftColPredC, col_nwords, cstrset_has, key_matches,
};
use crate::core::{
    SIFT_COLENC_CC, SIFT_COLENC_CONST, SIFT_COLENC_ISTR, SiftCChunkC, bit_test, str_prefix,
    swar_popcount64, words_of,
};
use crate::table::col::dict_order::{sift_cstr_matches, sift_cstrs_contains};

const STRS_PREFIX_MAXIN: c_int = 16;
const SET_RANGES_MAX: u32 = 8;
const SPARSE_RATIO: u64 = 16;

fn bits_fill(bits: &mut [u64], n: u32) {
    let cw = words_of(n);
    for (w, slot) in bits[..cw].iter_mut().enumerate() {
        *slot = if w == (n / 64) as usize {
            (1u64 << (n % 64)) - 1
        } else {
            u64::MAX
        };
    }
}

#[inline]
fn codec_maxval(c: &SiftCChunkC) -> u64 {
    if c.enc == SIFT_COLENC_CONST {
        0
    } else if c.bits >= 64 {
        u64::MAX
    } else {
        (1u64 << c.bits) - 1
    }
}

fn chunk_range_inner(c: &SiftCChunkC, lo: i64, hi: i64, tmp: &mut [u64]) -> Result<(), SiftError> {
    tmp.fill(0);
    if c.enc == SIFT_COLENC_CC {
        // SAFETY: `c.payload` holds `c.paylen` readable bytes.
        let pl = unsafe { slice::from_raw_parts(c.payload, c.paylen as usize) };
        let cc = CcChunk::open_rows(pl, false, c.n, &CAbiHost)?;
        return cc.filter(lo, hi, tmp);
    }
    if lo > hi || hi < c.base {
        return Ok(());
    }
    let ulo = if lo <= c.base {
        0u64
    } else {
        (lo as u64).wrapping_sub(c.base as u64)
    };
    let uhi = ((hi as u64).wrapping_sub(c.base as u64)).min(codec_maxval(c));
    if ulo > uhi {
        return Ok(());
    }
    if c.enc == SIFT_COLENC_CONST {
        bits_fill(tmp, c.n);
        return Ok(());
    }
    let mut keys = vec![0i64; c.n as usize];
    decode_chunk_i64_inner(c, &mut keys)?;
    for (i, &k) in keys.iter().enumerate() {
        if k >= lo && k <= hi {
            tmp[i >> 6] |= 1u64 << (i & 63);
        }
    }
    Ok(())
}

fn chunk_lut_inner(t: &SiftCTestC, c: &SiftCChunkC, tmp: &mut [u64]) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        tmp.fill(0);
        if c.enc == SIFT_COLENC_CONST {
            if c.base >= 0
                && (c.base as u64) < u64::from(t.lutbits)
                && bit_test(t.lut, c.base as u32)
            {
                bits_fill(tmp, c.n);
            }
            return Ok(());
        }
        let mut keys = vec![0i64; c.n as usize];
        decode_chunk_i64_inner(c, &mut keys)?;
        let limit = u64::from(t.lutbits);
        for (i, &k) in keys.iter().enumerate() {
            if bit_test(c.nulls, i as u32) {
                continue;
            }
            if k < 0 || (k as u64) >= limit {
                return Err(SiftError::CorruptData {
                    msg: format!(
                        "invalid column chunk: a code is past the table it indexes ({limit} entries)"
                    ),
                    detail: String::new(),
                });
            }
            if bit_test(t.lut, k as u32) {
                tmp[i >> 6] |= 1u64 << (i & 63);
            }
        }
        Ok(())
    }
}

fn strs_match_inner(op: c_int, p: &SiftColPredC, set: *const SiftCStrSetC, s: &[u8]) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match op as u32 {
            SIFT_COL_CMP_EQ => {
                let c0 = &*p.vals;
                let cs = slice::from_raw_parts(c0.as_str_ptr(), c0.len as usize);
                s == cs
            }
            SIFT_COL_CMP_IN => cstrset_has(set, s),
            _ => sift_cstr_matches(op, s.as_ptr().cast::<c_char>(), s.len() as u32, p.vals),
        }
    }
}

fn istr_candidates(
    c: &SiftCChunkC,
    op: c_int,
    p: &SiftColPredC,
) -> Result<Option<Vec<u64>>, SiftError> {
    if ((op as u32) == SIFT_COL_CMP_IN && p.nvals > STRS_PREFIX_MAXIN)
        || (op as u32) == SIFT_COL_CMP_CONTAINS
        || (op as u32) == SIFT_COL_CMP_ICONTAINS
        || (op as u32) == SIFT_COL_CMP_SUFFIX
        || c.payload.is_null()
    {
        return Ok(None);
    }
    // SAFETY: `c.payload` holds `c.paylen` readable bytes.
    let pl = unsafe { slice::from_raw_parts(c.payload, c.paylen as usize) };
    let Some((pre, _)) = istr_split_slice(pl) else {
        return Ok(None);
    };
    let cc = CcChunk::open_rows(pre, false, c.n, &CAbiHost)?;
    let nw = col_nwords(c.n);
    let mut cand = vec![0u64; nw];
    let k0 = if p.nvals > 0 && !p.vals.is_null() {
        // SAFETY: `p.vals[0]` is valid.
        let c0 = unsafe { &*p.vals };
        // SAFETY: `c0.v` holds `c0.len` bytes.
        str_prefix(unsafe { slice::from_raw_parts(c0.as_str_ptr(), c0.len as usize) })
    } else {
        0
    };
    match op as u32 {
        SIFT_COL_CMP_EQ => cc.filter(k0, k0, &mut cand)?,
        SIFT_COL_CMP_IN => {
            let mut one = vec![0u64; nw];
            for ci in unsafe { sift_pg_base::guard::opt_slice(p.vals, p.nvals.max(0) as usize) } {
                // SAFETY: `ci.v` holds `ci.len` bytes.
                let ki =
                    str_prefix(unsafe { slice::from_raw_parts(ci.as_str_ptr(), ci.len as usize) });
                one.fill(0);
                cc.filter(ki, ki, &mut one)?;
                for w in 0..nw {
                    cand[w] |= one[w];
                }
            }
        }
        SIFT_COL_CMP_LT | SIFT_COL_CMP_LE => cc.filter(i64::MIN, k0, &mut cand)?,
        SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => cc.filter(k0, i64::MAX, &mut cand)?,
        _ => {
            // SAFETY: `p.vals[0]` is valid.
            let c0 = unsafe { &*p.vals };
            let mut pad = [0xFFu8; 8];
            let copy = (c0.len as usize).min(8);
            if copy > 0 {
                // SAFETY: `c0.v` holds `copy` bytes.
                let s = unsafe { slice::from_raw_parts(c0.as_str_ptr(), copy) };
                pad[..copy].copy_from_slice(s);
            }
            let hi = if c0.len >= 8 { k0 } else { str_prefix(&pad) };
            cc.filter(k0, hi, &mut cand)?;
        }
    }
    Ok(Some(cand))
}

fn chunk_strs_inner(t: &SiftCTestC, c: &SiftCChunkC, tmp: &mut [u64]) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        tmp.fill(0);
        let p = &*t.pred;
        let op = (match p.op as u32 {
            SIFT_COL_CMP_NE => SIFT_COL_CMP_EQ,
            SIFT_COL_CMP_NOTIN => SIFT_COL_CMP_IN,
            SIFT_COL_CMP_NOTCONTAINS => SIFT_COL_CMP_CONTAINS,
            other => other,
        }) as c_int;
        let cand = if c.enc == SIFT_COLENC_ISTR {
            istr_candidates(c, op, p)?
        } else {
            None
        };
        let cw = words_of(c.n);
        if let Some(ref cv) = cand
            && !cv[..cw].iter().any(|&w| w != 0)
        {
            return Ok(());
        }
        let (off, bytes) = decode_strs_inner(c)?;
        if (op as u32) == SIFT_COL_CMP_CONTAINS || (op as u32) == SIFT_COL_CMP_ICONTAINS {
            sift_cstrs_contains(
                tmp.as_mut_ptr(),
                bytes.as_ptr().cast::<c_char>(),
                off.as_ptr(),
                c.n,
                op,
                p.vals,
                p.nvals,
            );
        } else {
            for w in 0..cw {
                let mut m = match cand {
                    Some(ref cv) => cv[w],
                    None => u64::MAX,
                };
                if w == (c.n / 64) as usize {
                    m &= (1u64 << (c.n % 64)) - 1;
                }
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    let i = w * 64 + tz;
                    if !bit_test(c.nulls, i as u32) {
                        let s0 = off[i] as usize;
                        let s1 = off[i + 1] as usize;
                        if strs_match_inner(op, p, t.strset, &bytes[s0..s1]) {
                            tmp[w] |= 1u64 << tz;
                        }
                    }
                    m &= m - 1;
                }
            }
        }
        Ok(())
    }
}

/// Rust backend for `sift_ccodes_below` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `codes` must hold `n` readable `u32`s when `n > 0`; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ccodes_below(
    codes: *const u32,
    n: u32,
    limit: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        if codes.is_null() || n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `codes` holds `n` readable u32s.
        let s = unsafe { slice::from_raw_parts(codes, n as usize) };
        if s.iter().any(|&v| v >= limit) {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "invalid column chunk: a code is past the table it indexes ({limit} entries)"
                ),
                detail: String::new(),
            });
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// Rust backend for `sift_cchunk_strs_length` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` must be valid; `bits` must hold `SIFT_COL_NWORDS(c.n)` writable words; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_strs_length(
    c: *const SiftCChunkC,
    lo: u32,
    hi: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if c.is_null() || bits.is_null() {
                return Ok(());
            }
            let cr = &*c;
            let nw = col_nwords(cr.n);
            let out = slice::from_raw_parts_mut(bits, nw);
            out.fill(0);
            if lo <= hi {
                let mut lens = vec![0i64; cr.n as usize];
                decode_chunk_i64_inner(cr, &mut lens)?;
                for (i, &l) in lens.iter().enumerate() {
                    let lu = l as u32;
                    if lu >= lo && lu <= hi && !bit_test(cr.nulls, i as u32) {
                        out[i >> 6] |= 1u64 << (i & 63);
                    }
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// Rust backend for `sift_ctest_run` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `t`, `c`, `bits` must be valid (`bits` has `SIFT_COL_NWORDS(c.n)` words); `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ctest_run(
    t: *const SiftCTestC,
    c: *const SiftCChunkC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if t.is_null() || c.is_null() || bits.is_null() {
                return Ok(());
            }
            let (tr, cr) = (&*t, &*c);
            let nw = col_nwords(cr.n);
            let cw = words_of(cr.n);
            let bslice = slice::from_raw_parts_mut(bits, nw);
            let nulls = if cr.nulls.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(cr.nulls, cw))
            };
            let mut negate = tr.kind == COL_TEST_NOT_RANGE
                || tr.kind == COL_TEST_NOT_SET
                || (tr.kind == COL_TEST_STRS && !tr.pred.is_null() && {
                    let op = (*tr.pred).op;
                    (op as u32) == SIFT_COL_CMP_NE
                        || (op as u32) == SIFT_COL_CMP_NOTIN
                        || (op as u32) == SIFT_COL_CMP_NOTCONTAINS
                });

            match tr.kind {
                COL_TEST_NONE => {
                    bslice.fill(0);
                    return Ok(());
                }
                COL_TEST_IS_NULL => {
                    if let Some(ns) = nulls {
                        for w in 0..cw {
                            bslice[w] &= ns[w];
                        }
                        bslice[cw..].fill(0);
                    } else {
                        bslice.fill(0);
                    }
                    return Ok(());
                }
                COL_TEST_NON_NULL | COL_TEST_NOT_NULL => {
                    if let Some(ns) = nulls {
                        for w in 0..cw {
                            bslice[w] &= !ns[w];
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }

            if tr.kind != COL_TEST_STRS {
                let mut m = 0u64;
                for &word in &bslice[..cw] {
                    m += u64::from(swar_popcount64(word));
                }
                if m * SPARSE_RATIO <= u64::from(cr.n) {
                    if m > 0 {
                        let mut idx = Vec::with_capacity(m as usize);
                        for (w, &word) in bslice[..cw].iter().enumerate() {
                            let mut x = word;
                            while x != 0 {
                                idx.push((w * 64 + (x.trailing_zeros() as usize)) as u32);
                                x &= x - 1;
                            }
                        }
                        let mut keys = vec![0i64; idx.len()];
                        let mut eb = SiftErrBuf::zeroed();
                        let st = crate::core::chunk_dec::sift_rs_cchunk_decode_sel(
                            c,
                            idx.as_ptr(),
                            idx.len() as u32,
                            keys.as_mut_ptr(),
                            &mut eb,
                        );
                        if !st.is_ok() {
                            return Err(SiftError::from_err_buf(st, &eb));
                        }
                        for (&pos, &key) in idx.iter().zip(keys.iter()) {
                            if !key_matches(tr, key) {
                                bslice[(pos >> 6) as usize] &= !(1u64 << (pos & 63));
                            }
                        }
                    }
                    if let Some(ns) = nulls {
                        for w in 0..cw {
                            bslice[w] &= !ns[w];
                        }
                    }
                    return Ok(());
                }
            }

            let mut tmp = vec![0u64; nw];
            if tr.kind == COL_TEST_RANGE || tr.kind == COL_TEST_NOT_RANGE {
                chunk_range_inner(cr, tr.lo, tr.hi, &mut tmp)?;
            } else if tr.kind == COL_TEST_LUT {
                chunk_lut_inner(tr, cr, &mut tmp)?;
            } else if tr.kind == COL_TEST_STRS {
                chunk_strs_inner(tr, cr, &mut tmp)?;
            } else if tr.kind == COL_TEST_SET && !tr.chain && tr.nset <= SET_RANGES_MAX {
                let set = slice::from_raw_parts(tr.set, tr.nset as usize);
                let mut one = vec![0u64; nw];
                let mut i = 0usize;
                while i < set.len() {
                    let mut j = i;
                    while j + 1 < set.len() && set[j] != i64::MAX && set[j + 1] == set[j] + 1 {
                        j += 1;
                    }
                    chunk_range_inner(cr, set[i], set[j], &mut one)?;
                    for w in 0..nw {
                        tmp[w] |= one[w];
                    }
                    i = j + 1;
                }
            } else {
                let mut keys = vec![0i64; cr.n as usize];
                decode_chunk_i64_inner(cr, &mut keys)?;
                if tr.kind == COL_TEST_SET && tr.chain {
                    for (i, &k) in keys.iter().enumerate() {
                        let x = (k as u64) ^ tr.chain_flip;
                        let b = x & 0u64.wrapping_sub(x);
                        if b >= tr.chain_bmin
                            && b <= tr.chain_bmax
                            && x == ((tr.chain_c & 0u64.wrapping_sub(b)) << 1) + b
                        {
                            tmp[i >> 6] |= 1u64 << (i & 63);
                        }
                    }
                } else {
                    negate = false;
                    for (i, &k) in keys.iter().enumerate() {
                        if key_matches(tr, k) {
                            tmp[i >> 6] |= 1u64 << (i & 63);
                        }
                    }
                }
            }

            if negate {
                for w in 0..nw {
                    bslice[w] &= !tmp[w];
                }
            } else {
                for w in 0..nw {
                    bslice[w] &= tmp[w];
                }
            }
            if let Some(ns) = nulls {
                for w in 0..cw {
                    bslice[w] &= !ns[w];
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
