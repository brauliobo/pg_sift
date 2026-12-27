//! Live C-ABI cutover replacing `src/col/granule/filter.c` and `src/col/granule/filter_a.c`.

pub mod eval;
pub mod fsst;
use eval::*;
pub(crate) use fsst::*;
use sift_pg_base::host_result;

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::granule_algo::{dict_lower_bound, dict_set_code_range, dict_set_equal_codes};
use sift_host::SiftError;

use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, CGranuleView, COLUMN_PADDING_BYTES, GRANULE_FRAME_ROWS, SIFT_ENC_PART_DICT,
    SIFT_FSST_SLACK,
};
use crate::f2::storage::abi::granule_gp::{
    CAlpRd, CArena, CArenaErr, CCTest, CCfTest, CCfiltPred, CFsstHashSlot, CFsstNeedle,
    CFsstPredCache, CR3ColDef, CR3DictPredCache, CStrMemo, FILTER_NONE, FILTER_NONNULL,
    FILTER_NOT_RANGE, FILTER_NOT_SET, FILTER_RANGE, FILTER_SET, FLOAT_BYTE_STREAM_SPLIT,
    SIFT_CENC_ALP, SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS, SIFT_CENC_DICT_CODE, SIFT_CENC_FLOAT_RAW,
    SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_NUM64, SIFT_CENC_RLE,
    SIFT_CENC_STR_FSST, SIFT_CFILT_ALL_FALSE, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS,
    SIFT_CFILT_DENSE_WORDS, SIFT_CFILT_UNSUPPORTED, SIFT_CFILT_WORDS, SIFT_CFSTAT_BLOCKS_DECODED,
    SIFT_CFSTAT_BLOCKS_SKIPPED, SIFT_CFSTAT_BLOCKS_TOUCHED, SIFT_CFSTAT_DICT_RECHECK_EMITTED,
    SIFT_CFSTAT_EMPTY_MASK_EVALS, SIFT_CFSTAT_FULL_DECODED_ARRAYS, SIFT_CFSTAT_PACKED_PASSES,
    SIFT_CFT_MEMBER, SIFT_CFT_SET, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP,
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT,
    SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IEQ, SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN,
    SIFT_COL_CMP_IPREFIX, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_JSON_TYPE, SIFT_COL_CMP_KEY_EXISTS,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTCONTAINS,
    SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SHAPE,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_ENC_KEY_ALL_ABSENT,
    SIFT_ENC_KEY_ALL_PRESENT, SIFT_ENC_KEY_ANY, SIFT_ENC_KEY_EQ_VALID, SIFT_KP_ARRAY16,
    SIFT_KP_BITMAP, SIFT_LIKE_MAYBE, SIFT_LIKE_YES, chunk_keyp, chunk_zeroed, fsst_chunk_zeroed,
    granule_dict_zeroed, like_needle_zeroed, sift_cc_close, sift_cc_rs_handle,
    sift_cfstr_memo_active, sift_f2_undecided, sift_fsst_decode, sift_fsst_encode,
    sift_fsst_encode_safe_prefix, sift_r3_arena_scoped, sift_r3_cfilt_shm_ensure,
    sift_r3_cfilt_stat_add, sift_r3_ctest_make_try, sift_r3_ctype_is_c,
    sift_r3_f2_icontains_utf8_try, sift_r3_f2_iin_dict_try, sift_r3_f2_str_pred_try,
    sift_r3_f2_str_verdict_try, view_hdr_chunks,
};
use crate::f2::storage::codec::cfilt::cc::{sift_cf_set_i64_keys, sift_rs_cf_cc_filter_live};
use crate::f2::storage::codec::cfilt::kern::sift_cf_bool;
use crate::f2::storage::codec::cfilt::types::SiftCfResult;
use crate::f2::storage::codec::core::{
    sift_rs_cc_decode, sift_rs_cc_filter_live, sift_rs_cc_filter_member_live, sift_rs_cc_max,
    sift_rs_cc_min,
};
use crate::f2::storage::codec::granule_float::{sift_rs_alp_rd_f8, sift_rs_alp_rd_open};
use crate::f2::storage::common::{
    col_f8_key, corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_t,
    scope_free,
};
use crate::f2::storage::granule::dec::{
    cc_blob_open_impl, chunk_close_impl, chunk_dict_impl, chunk_f8_impl, chunk_framed,
    chunk_open_impl, run_in_arena,
};
use crate::f2::storage::granule::frame::sift_rs_frames_int_filter;
use crate::f2::storage::granule::fsst::{
    sift_fsst_chunk_close, sift_rs_fsst_chunk_offsets_for, sift_rs_fsst_chunk_open,
};
use crate::f2::storage::granule::str_simd::{
    cfs_invert_impl, cfstr_bits_live_in_impl, sift_r3_cfstr_bits_live_in,
};
use crate::host::sift_ctest_key;
use crate::shred::{sift_like_dict, sift_like_needle_borrow};
use crate::sketches::sift_bits_scatter_valid;

const FSST_SET_MIN: c_int = 4;

#[inline]
unsafe fn str_cmp_bytes(a: *const c_char, alen: u32, b: *const c_char, blen: u32) -> Ordering {
    // SAFETY: caller ensures `a` and `b` hold `alen` and `blen` readable bytes.
    let (sa, sb) = unsafe {
        (
            raw_slice(a.cast::<u8>(), alen as usize),
            raw_slice(b.cast::<u8>(), blen as usize),
        )
    };
    sa.cmp(sb)
}

unsafe fn dict_lower(
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    s: *const c_char,
    len: u32,
) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: `off` holds `n + 1` offsets into `bytes`; `s` holds `len` bytes.
    unsafe {
        let off_s = raw_slice(off, n as usize + 1);
        let total = off_s[n as usize] as usize;
        let b_s = raw_slice(bytes.cast::<u8>(), total);
        let needle = raw_slice(s.cast::<u8>(), len as usize);
        dict_lower_bound(b_s, off_s, n, needle)
    }
}

#[inline]
fn set_codes(r: &mut CR3DictPredCache, from: u32, to: u32) {
    // SAFETY: `r.bits` holds `r.nwords64 + 1` writable words.
    let bits = unsafe { raw_slice_mut(r.bits, r.nwords64 as usize + 1) };
    dict_set_code_range(bits, from, to);
}

unsafe fn set_equal_codes(
    r: &mut CR3DictPredCache,
    p: &CColPred,
    m: c_int,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
) {
    let mc = m.max(0) as usize;
    if mc == 0 || n == 0 {
        return;
    }
    // SAFETY: `p.vals` holds `mc` entries; `off` holds `n + 1` offsets into `bytes`; `r.bits` holds `r.nwords64 + 1` words.
    unsafe {
        let vals = raw_slice(p.vals, mc);
        let off_s = raw_slice(off, n as usize + 1);
        let total = off_s[n as usize] as usize;
        let b_s = raw_slice(bytes.cast::<u8>(), total);
        let bits = raw_slice_mut(r.bits, r.nwords64 as usize + 1);
        let needles: Vec<&[u8]> = vals
            .iter()
            .map(|v| raw_slice(v.v_bits as usize as *const u8, v.len as usize))
            .collect();
        dict_set_equal_codes(bits, &needles, b_s, off_s, n);
    }
}

pub(crate) fn scope_alloc_pair<H, A>(a_len: usize) -> Result<(*mut H, *mut A), SiftError> {
    let h = scope_alloc_t::<H>(1, true)?;
    let a = match scope_alloc_t::<A>(a_len, true) {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: `h` was allocated by `scope_alloc_t`.
            unsafe { scope_free(h) };
            return Err(e);
        }
    };
    Ok((h, a))
}

pub(crate) fn dict_pred_prepare_impl(
    p: &CColPred,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
) -> Result<*mut CR3DictPredCache, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let nwords64 = (n + 1).div_ceil(64);
        let (r_ptr, bits) = scope_alloc_pair::<CR3DictPredCache, u64>(nwords64 as usize + 1)?;
        let r = &mut *r_ptr;
        r.dict_n = n;
        r.nwords64 = nwords64;
        r.bits = bits;

        let v0 = if !p.vals.is_null() {
            Some(&*p.vals)
        } else {
            None
        };

        let res: Result<(), SiftError> = (|| {
            match p.op as u32 {
                SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                    let m = if p.op == (SIFT_COL_CMP_IN as i32)
                        || p.op == (SIFT_COL_CMP_NOTIN as i32)
                    {
                        p.nvals
                    } else {
                        1
                    };
                    set_equal_codes(r, p, m, n, off, bytes);
                }
                SIFT_COL_CMP_LT => {
                    if let Some(v) = v0 {
                        let c =
                            dict_lower(bytes, off, n, v.v_bits as usize as *const c_char, v.len);
                        set_codes(r, 0, c);
                    }
                }
                SIFT_COL_CMP_GE => {
                    if let Some(v) = v0 {
                        let c =
                            dict_lower(bytes, off, n, v.v_bits as usize as *const c_char, v.len);
                        set_codes(r, c, n);
                    }
                }
                SIFT_COL_CMP_LE | SIFT_COL_CMP_GT => {
                    if let Some(v) = v0 {
                        let vs = v.v_bits as usize as *const c_char;
                        let mut c = dict_lower(bytes, off, n, vs, v.len);
                        if c < n {
                            let (o0, o1) = (*off.add(c as usize), *off.add(c as usize + 1));
                            if str_cmp_bytes(bytes.add(o0 as usize), o1 - o0, vs, v.len)
                                == Ordering::Equal
                            {
                                c += 1;
                            }
                        }
                        if p.op == (SIFT_COL_CMP_LE as i32) {
                            set_codes(r, 0, c);
                        } else {
                            set_codes(r, c, n);
                        }
                    }
                }
                SIFT_COL_CMP_PREFIX => {
                    if let Some(v) = v0 {
                        let vs = v.v_bits as usize as *const c_char;
                        let pfx = if v.len == 0 || vs.is_null() {
                            &[]
                        } else {
                            slice::from_raw_parts(vs.cast::<u8>(), v.len as usize)
                        };
                        let from = dict_lower(bytes, off, n, vs, v.len);
                        let mut to = from;
                        while to < n {
                            let (o0, o1) = (*off.add(to as usize), *off.add(to as usize + 1));
                            let slen = (o1 - o0) as usize;
                            if slen < pfx.len() {
                                break;
                            }
                            let head = slice::from_raw_parts(
                                bytes.add(o0 as usize).cast::<u8>(),
                                pfx.len(),
                            );
                            if head != pfx {
                                break;
                            }
                            to += 1;
                        }
                        set_codes(r, from, to);
                    }
                }
                SIFT_COL_CMP_CONTAINS | SIFT_COL_CMP_NOTCONTAINS | SIFT_COL_CMP_ICONTAINS => {
                    let Some(v) = v0 else {
                        return Ok(());
                    };
                    let worker = sift_r3_arena_scoped();
                    let utf8_ic = if p.op == (SIFT_COL_CMP_ICONTAINS as i32) && p.collid != 0 {
                        if worker {
                            true
                        } else {
                            let is_c = sift_pg_base::guard::host_out(false, |output, eb| {
                                sift_r3_ctype_is_c(p.collid, output, eb)
                            })?;
                            !is_c
                        }
                    } else {
                        false
                    };
                    let maybe = if utf8_ic {
                        scope_alloc_t::<u64>(nwords64 as usize + 1, true)?
                    } else {
                        ptr::null_mut()
                    };
                    let mut nd = like_needle_zeroed();

                    sift_like_needle_borrow(
                        &mut nd,
                        v.v_bits as usize as *const u8,
                        v.len,
                        p.op == (SIFT_COL_CMP_ICONTAINS as i32),
                    );
                    sift_like_dict(&nd, n, off, bytes.cast::<u8>(), r.bits, maybe);

                    if !maybe.is_null() {
                        if worker {
                            for w in 0..nwords64 as usize {
                                r.n_maybe += (*maybe.add(w)).count_ones();
                            }
                            r.maybe_bits = maybe;
                        } else {
                            for w in 0..nwords64 as usize {
                                let mut mb = *maybe.add(w);
                                while mb != 0 {
                                    let c = ((w as u32) << 6) + mb.trailing_zeros();
                                    let (o0, o1) = (*off.add(c as usize), *off.add(c as usize + 1));
                                    let mut hit = false;
                                    let mut eb = SiftErrBuf::zeroed();
                                    let st = sift_r3_f2_icontains_utf8_try(
                                        p.collid,
                                        &nd,
                                        bytes.add(o0 as usize),
                                        o1 - o0,
                                        &mut hit,
                                        &mut eb,
                                    );
                                    if st != SiftStatus::Ok {
                                        scope_free(maybe);
                                        return Err(err_from_buf(st, &eb));
                                    }
                                    if hit {
                                        set_codes(r, c, c + 1);
                                    }
                                    mb &= mb - 1;
                                }
                            }
                            scope_free(maybe);
                        }
                    }
                }
                SIFT_COL_CMP_IPREFIX
                | SIFT_COL_CMP_IEQ
                | SIFT_COL_CMP_IIN
                | SIFT_COL_CMP_ARR_OVERLAP
                | SIFT_COL_CMP_ARR_CONTAINS => {
                    r.maybe_bits = scope_alloc_t::<u64>(nwords64 as usize + 1, true)?;
                    if p.op == (SIFT_COL_CMP_IIN as i32) {
                        host_result!(sift_r3_f2_iin_dict_try(
                            p,
                            n,
                            off,
                            bytes.cast::<u8>(),
                            r.bits,
                            r.maybe_bits
                        ))?;
                        for w in 0..nwords64 as usize {
                            r.n_maybe += (*r.maybe_bits.add(w)).count_ones();
                        }
                    } else {
                        for c in 0..n {
                            let (o0, o1) = (*off.add(c as usize), *off.add(c as usize + 1));
                            let mut lv: c_int = 0;

                            sift_r3_f2_str_verdict_try(p, bytes.add(o0 as usize), o1 - o0, &mut lv);
                            if lv == SIFT_LIKE_YES {
                                set_codes(r, c, c + 1);
                            } else if lv == SIFT_LIKE_MAYBE {
                                *r.maybe_bits.add((c >> 6) as usize) |= 1u64 << (c & 63);
                                r.n_maybe += 1;
                            }
                        }
                    }
                }
                _ => {
                    for c in 0..n {
                        let (o0, o1) = (*off.add(c as usize), *off.add(c as usize + 1));
                        let mut hit = false;

                        sift_r3_f2_str_pred_try(p, bytes.add(o0 as usize), o1 - o0, &mut hit);
                        if hit {
                            set_codes(r, c, c + 1);
                        }
                    }
                }
            }
            Ok(())
        })();

        if let Err(e) = res {
            if !r.maybe_bits.is_null() {
                scope_free(r.maybe_bits);
            }
            scope_free(r.bits);
            scope_free(r_ptr);

            return Err(e);
        }

        if matches!(
            p.op as u32,
            SIFT_COL_CMP_NE | SIFT_COL_CMP_NOTIN | SIFT_COL_CMP_NOTCONTAINS
        ) {
            cfs_invert_impl(r.bits, n);
        }
        r.min_match = n;
        let nw = (n as usize).div_ceil(64);
        for w in 0..nw {
            let mut word = *r.bits.add(w);
            if w + 1 == nw && (n & 63) != 0 {
                word &= (1u64 << (n & 63)) - 1;
            }
            if word == 0 {
                continue;
            }
            if r.n_matches == 0 {
                r.min_match = ((w as u32) << 6) + word.trailing_zeros();
            }
            r.max_match = ((w as u32) << 6) + (63 - word.leading_zeros());
            r.n_matches += word.count_ones();
        }
        r.is_contiguous = r.n_matches > 0 && r.n_matches == r.max_match - r.min_match + 1;
        r.is_all = r.n_matches == n;
        Ok(r_ptr)
    }
}

fn cfilt_compile_impl(
    cp: &mut CCfiltPred,
    def: &CR3ColDef,
    p: &CColPred,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        ptr::write_bytes(cp as *mut CCfiltPred, 0, 1);
        cp.def = def as *const CR3ColDef;
        cp.pred = p as *const CColPred;
        if def.parent >= 0 || def.lane > 0 {
            return Ok(false);
        }
        if p.op == (SIFT_COL_CMP_KEY_EXISTS as i32) {
            if p.col < 0 {
                return Ok(false);
            }
            cp.key_exists = true;
            return Ok(true);
        }
        if def.lanes > 1 {
            return Ok(false);
        }
        if p.op == (SIFT_COL_CMP_ISNULL as i32) || p.op == (SIFT_COL_CMP_NOTNULL as i32) {
            cp.nulltest = true;
            return Ok(true);
        }
        if p.op == (SIFT_COL_CMP_IIN as i32) || p.op == (SIFT_COL_CMP_IEQ as i32) {
            if (def.store as c_int) != (SIFT_COLS_STR as i32) || sift_f2_undecided(def, p) {
                return Ok(false);
            }
            cp.str_flag = true;
            return Ok(true);
        }
        if p.op == (SIFT_COL_CMP_JSON_TYPE as i32)
            || p.op >= (SIFT_COL_CMP_IPREFIX as i32)
            || sift_f2_undecided(def, p)
        {
            return Ok(false);
        }
        let store = def.store as c_int;
        if store == (SIFT_COLS_INT as i32)
            || store == (SIFT_COLS_F4 as i32)
            || store == (SIFT_COLS_F8 as i32)
        {
            if p.op < (SIFT_COL_CMP_EQ as i32) || p.op > (SIFT_COL_CMP_NOTIN as i32) {
                return Ok(false);
            }
            if store != (SIFT_COLS_INT as i32) {
                for j in 0..p.nvals as usize {
                    let f = f64::from_bits((*p.vals.add(j)).v_bits);
                    if f.is_nan() {
                        return Ok(false);
                    }
                }
            }
            host_result!(sift_r3_ctest_make_try(def, p, &mut cp.ct))?;
            cp.numeric = true;
            return Ok(true);
        }
        cp.str_flag = store == (SIFT_COLS_STR as i32) && p.op != (SIFT_COL_CMP_SHAPE as i32);
        if cp.str_flag && p.op == (SIFT_COL_CMP_ICONTAINS as i32) && p.collid != 0 {
            let is_c = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_ctype_is_c(p.collid, output, eb)
            })?;
            cp.utf8_ic = !is_c;
        } else {
            cp.utf8_ic = false;
        }
        Ok(cp.str_flag)
    }
}

#[inline]
fn dense_clear_tail(dense: *mut u64, nn: u32) {
    if (nn & 63) != 0 {
        // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
        unsafe { *dense.add((nn >> 6) as usize) &= (1u64 << (nn & 63)) - 1 };
    }
    let start = (nn as usize).div_ceil(64);
    for w in start..SIFT_CFILT_DENSE_WORDS {
        // SAFETY: `w < SIFT_CFILT_DENSE_WORDS`.
        unsafe { *dense.add(w) = 0 };
    }
}

#[inline]
fn dense_invert(dense: *mut u64, nn: u32) {
    let nw = (nn as usize).div_ceil(64);
    for w in 0..nw {
        // SAFETY: `w < nw <= SIFT_CFILT_DENSE_WORDS`.
        unsafe { *dense.add(w) = !*dense.add(w) };
    }
    dense_clear_tail(dense, nn);
}

#[inline]
fn dense_result_live(dense: *mut u64, live: *const u64, nn: u32, live_nn: u32) -> c_int {
    let mut n = 0u32;
    dense_clear_tail(dense, nn);
    let nw = (nn as usize).div_ceil(64);
    for w in 0..nw {
        // SAFETY: `w < nw`.
        unsafe {
            if !live.is_null() {
                *dense.add(w) &= *live.add(w);
            }
            n += (*dense.add(w)).count_ones();
        }
    }
    let expect = if !live.is_null() { live_nn } else { nn };
    if n == 0 {
        SIFT_CFILT_ALL_FALSE
    } else if n == expect {
        SIFT_CFILT_ALL_TRUE
    } else {
        SIFT_CFILT_BITS
    }
}

fn cascade_set(
    cc_rs: *const c_void,
    t: &CCTest,
    nn: u32,
    live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let cc_min = sift_rs_cc_min(cc_rs);
        let cc_max = sift_rs_cc_max(cc_rs);
        let mut lo = 0u32;
        let mut hi = t.nset;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if *t.set.add(m as usize) < cc_min {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        let mut lo2 = lo;
        hi = t.nset;
        while lo2 < hi {
            let m = lo2 + (hi - lo2) / 2;
            if *t.set.add(m as usize) <= cc_max {
                lo2 = m + 1;
            } else {
                hi = m;
            }
        }
        let set = t.set.add(lo as usize);
        let nset = lo2 - lo;
        if nset == 0 {
            ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS);
            return Ok(());
        }
        if nset == 1 {
            let sv = *set;
            return crate::f2::storage::codec::core::cc_filter_live_direct(
                cc_rs, sv, sv, live, dense,
            );
        }
        let cft = CCfTest {
            kind: SIFT_CFT_SET,
            _pad0: 0,
            lo: 0,
            hi: 0,
            set,
            nset,
            _pad1: 0,
            member: ptr::null(),
            nmember: 0,
            _pad2: 0,
        };
        let mut tag = 0u8;
        let mut handled = false;
        eval_cf_cc_live_stats(cc_rs, &cft, live, dense, &mut tag, &mut handled)?;
        crate::f2::storage::abi::granule_gp::sift_r3_cf_cc_note(tag, handled);
        if handled {
            let nw = (nn as usize).div_ceil(64);
            ptr::write_bytes(dense.add(nw), 0, SIFT_CFILT_DENSE_WORDS - nw);
            return Ok(());
        }
        let keys = scope_alloc_t::<i64>(nn as usize + COLUMN_PADDING_BYTES / 8, false)?;
        sift_r3_cfilt_stat_add(SIFT_CFSTAT_FULL_DECODED_ARRAYS, 1);
        let dec_res = { sift_rs_cc_decode(cc_rs, keys) };
        if let Err(e) = dec_res {
            scope_free(keys);
            return Err(e);
        }

        ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS);
        sift_cf_set_i64_keys(keys, nn, set, nset, live, dense);
        scope_free(keys);

        Ok(())
    }
}

fn cascade_filter_chunk(
    chunk: &sift_codec::CcChunk<'_>,
    lo: i64,
    hi: i64,
    live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let n = chunk.nrows();
        if n == 0 {
            return Ok(());
        }
        let total_w = ((n as usize).div_ceil(512)) * 8;
        let used_w = (n as usize).div_ceil(64);
        let out = slice::from_raw_parts_mut(dense, total_w);
        let live_s = (!live.is_null()).then(|| slice::from_raw_parts(live, used_w));
        chunk.filter_live(lo, hi, live_s, &mut out[..used_w])?;
        if used_w < total_w {
            out[used_w..].fill(0);
        }
        Ok(())
    }
}

fn cascade_test_stack(
    chunk: &sift_codec::CcChunk<'_>,
    t: &CCTest,
    nn: u32,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    match t.kind {
        FILTER_NONE => Ok(SIFT_CFILT_ALL_FALSE),
        FILTER_NONNULL => Ok(SIFT_CFILT_ALL_TRUE),
        FILTER_RANGE => {
            cascade_filter_chunk(chunk, t.lo, t.hi, live, dense)?;
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        FILTER_NOT_RANGE => {
            cascade_filter_chunk(chunk, t.lo, t.hi, live, dense)?;
            dense_invert(dense, nn);
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        FILTER_SET | FILTER_NOT_SET => {
            let nset = t.nset as usize;
            if nset == 0 {
                // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
                unsafe { ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS) };
            } else {
                // SAFETY: `t.set` has at least 1 entry (`nset == 1` checked by caller).
                let sv = unsafe { *t.set };
                cascade_filter_chunk(chunk, sv, sv, live, dense)?;
            }
            if t.kind == FILTER_NOT_SET {
                dense_invert(dense, nn);
            }
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        _ => Ok(SIFT_CFILT_UNSUPPORTED),
    }
}

fn cascade_test(
    cc_rs: *const c_void,
    t: &CCTest,
    nn: u32,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match t.kind {
            FILTER_NONE => Ok(SIFT_CFILT_ALL_FALSE),
            FILTER_NONNULL => Ok(SIFT_CFILT_ALL_TRUE),
            FILTER_RANGE => {
                crate::f2::storage::codec::core::cc_filter_live_direct(
                    cc_rs, t.lo, t.hi, live, dense,
                )?;
                Ok(dense_result_live(dense, live, nn, live_nn))
            }
            FILTER_NOT_RANGE => {
                crate::f2::storage::codec::core::cc_filter_live_direct(
                    cc_rs, t.lo, t.hi, live, dense,
                )?;
                dense_invert(dense, nn);
                Ok(dense_result_live(dense, live, nn, live_nn))
            }
            FILTER_SET => {
                cascade_set(cc_rs, t, nn, live, dense)?;
                Ok(dense_result_live(dense, live, nn, live_nn))
            }
            FILTER_NOT_SET => {
                cascade_set(cc_rs, t, nn, live, dense)?;
                dense_invert(dense, nn);
                Ok(dense_result_live(dense, live, nn, live_nn))
            }
            _ => Ok(SIFT_CFILT_UNSUPPORTED),
        }
    }
}

#[inline]
fn cascade_has_nan(cc_rs: *const c_void) -> bool {
    // SAFETY: `cc_rs` is a valid Rust `SiftCc` handle.
    let mn = unsafe { sift_rs_cc_min(cc_rs) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let mx = unsafe { sift_rs_cc_max(cc_rs) };
    mn < col_f8_key(f64::NEG_INFINITY) || mx > col_f8_key(f64::INFINITY)
}

#[inline]
fn frame_is_live(live: *const u64, base: u32, nn: u32) -> bool {
    if live.is_null() {
        return true;
    }
    let w0 = (base >> 6) as usize;
    let w1 = (w0 + (GRANULE_FRAME_ROWS as usize >> 6)).min(((nn as usize) + 63) >> 6);
    let mut acc = 0u64;
    for w in w0..w1 {
        // SAFETY: `w < ceil(nn / 64)`.
        acc |= unsafe { *live.add(w) };
    }
    acc != 0
}

fn float_dense(
    c: &CChunk,
    test: &CCTest,
    live: *const u64,
    live_nn: u32,
    dense: *mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let nn = c.nnonnull as u32;
        let alp_rd = c.enc == SIFT_CENC_ALP_RD;
        let mut rd = CAlpRd::default();
        ptr::write_bytes(dense, 0, (nn as usize).div_ceil(64));
        if alp_rd {
            sift_rs_alp_rd_open(c.body.cast::<u8>(), c.body_len, nn, (&raw mut rd).cast())?;
        }
        let mut base = 0u32;
        while base < nn {
            let n = (nn - base).min(GRANULE_FRAME_ROWS);
            if !frame_is_live(live, base, nn) {
                sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
                base += GRANULE_FRAME_ROWS;
                continue;
            }

            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_DECODED, 1);

            let mut f = [0.0f64; GRANULE_FRAME_ROWS as usize];
            if alp_rd {
                sift_rs_alp_rd_f8(
                    (&raw const rd).cast(),
                    base as c_int,
                    (base + n) as c_int,
                    f.as_mut_ptr(),
                )?;
            } else {
                chunk_f8_impl(c, base as c_int, (base + n) as c_int, f.as_mut_ptr())?;
            }
            for (i, &fv) in f.iter().enumerate().take(n as usize) {
                let key = col_f8_key(fv);
                if sift_ctest_key(core::ptr::from_ref(test).cast(), key) {
                    let idx = base as usize + i;
                    *dense.add(idx >> 6) |= 1u64 << (idx & 63);
                }
            }
            base += GRANULE_FRAME_ROWS;
        }
        Ok(dense_result_live(dense, live, nn, live_nn))
    }
}

unsafe extern "C" fn framed_cc_cb(
    cc: *mut c_void,
    cnt: u32,
    live: *const u64,
    live_nn: u32,
    fdense: *mut u64,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: `cc` is a `SiftCc *` from `sift_rs_frames_int_filter`; `arg` is `&CCTest`.
    let rs = unsafe { sift_cc_rs_handle(cc) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t = unsafe { &*arg.cast::<CCTest>() };
    cascade_test(rs, t, cnt, live, live_nn, fdense).unwrap_or(SIFT_CFILT_UNSUPPORTED)
}
