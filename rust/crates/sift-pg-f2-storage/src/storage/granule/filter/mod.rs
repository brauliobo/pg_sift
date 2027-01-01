pub mod eval;
pub mod fsst;
use super::dec::chunks::cc_blob_open_stack;
use super::frame::{Frames, sift_rs_frames_int_filter};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::granule::{
    CChunk, CFsstChunk, CGranuleView, GRANULE_FRAME_ROWS, SIFT_ENC_PART_DICT, SIFT_FSST_SLACK,
};
use crate::f2::storage::abi::granule_gp::{
    CAlpRd, CArena, CArenaErr, CCTest, CCfTest, CCfiltPred, CFsstHashSlot, CFsstNeedle, CFsstPredCache, CR3ColDef,
    CR3DictPredCache, CStrMemo, FILTER_NONE, FILTER_NONNULL, FILTER_NOT_RANGE, FILTER_NOT_SET, FILTER_RANGE,
    FILTER_SET, FLOAT_BYTE_STREAM_SPLIT, SIFT_CENC_ALP, SIFT_CENC_ALP_RD, SIFT_CENC_BOOL_BITS, SIFT_CENC_DICT_CODE,
    SIFT_CENC_FLOAT_RAW, SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_NUM64, SIFT_CENC_RLE,
    SIFT_CENC_STR_FSST, SIFT_CFILT_ALL_FALSE, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS, SIFT_CFILT_DENSE_WORDS,
    SIFT_CFILT_UNSUPPORTED, SIFT_CFILT_WORDS, SIFT_CFSTAT_BLOCKS_DECODED, SIFT_CFSTAT_BLOCKS_SKIPPED,
    SIFT_CFSTAT_BLOCKS_TOUCHED, SIFT_CFSTAT_DICT_RECHECK_EMITTED, SIFT_CFSTAT_EMPTY_MASK_EVALS,
    SIFT_CFSTAT_FULL_DECODED_ARRAYS, SIFT_CFSTAT_PACKED_PASSES, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ELEMS,
    SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP,
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IEQ,
    SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN, SIFT_COL_CMP_IPREFIX, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_JSON_TYPE,
    SIFT_COL_CMP_KEY_EXISTS, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTCONTAINS,
    SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SHAPE, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR, SIFT_ENC_KEY_ALL_ABSENT, SIFT_ENC_KEY_ALL_PRESENT, SIFT_ENC_KEY_ANY,
    SIFT_ENC_KEY_EQ_VALID, SIFT_KP_ARRAY16, SIFT_KP_BITMAP, SIFT_LIKE_MAYBE, SIFT_LIKE_YES, chunk_keyp, chunk_zeroed,
    fsst_chunk_zeroed, granule_dict_zeroed, sift_cc_rs_handle, sift_cfstr_memo_active, sift_f2_undecided,
    sift_fsst_decode, sift_fsst_encode, sift_fsst_encode_safe_prefix, sift_r3_arena_scoped, sift_r3_cfilt_shm_ensure,
    sift_r3_cfilt_stat_add, sift_r3_ctest_make_try, sift_r3_ctype_is_c, sift_r3_f2_icontains_utf8_try,
    sift_r3_f2_iin_dict_try, sift_r3_f2_str_pred_try, sift_r3_f2_str_verdict_try,
};
use crate::f2::storage::codec::cfilt::cc::sift_rs_cf_cc_filter_live;
use crate::f2::storage::codec::cfilt::kern::sift_cf_bool;
use crate::f2::storage::codec::cfilt::types::SiftCfResult;
use crate::f2::storage::codec::core::sift_rs_cc_filter_live;
use crate::f2::storage::codec::granule_float::{sift_rs_alp_rd_f8, sift_rs_alp_rd_open};
use crate::f2::storage::common::{col_f8_key, corrupt_err, raw_slice_mut, scope_alloc, scope_alloc_t, scope_free};
use crate::f2::storage::granule::dec::{
    chunk_close_impl, chunk_dict_impl, chunk_f8_impl, chunk_framed, chunk_open_impl, run_in_arena,
};
use crate::f2::storage::granule::fsst::{
    sift_fsst_chunk_close, sift_rs_fsst_chunk_offsets_for, sift_rs_fsst_chunk_open,
};
use crate::f2::storage::granule::str_simd::{
    SiftR3CfstrBitsLiveInArgs, cfstr_bits_live_in_impl, sift_r3_cfstr_bits_live_in,
};
use crate::host::sift_ctest_key;
use crate::shred::SiftLikeNeedle;
use crate::sketches::sift_bits_scatter_valid;
use core::ffi::{c_char, c_int};
use core::ptr;
use eval::*;
pub(crate) use fsst::*;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::cfilt::{CfKind, CfTest, set_i64_keys};
use sift_granule::granule_algo::{dict_lower_bound, dict_set_code_range, dict_set_equal_codes, invert_bits};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const FSST_SET_MIN: c_int = 4;
pub(crate) fn scope_alloc_pair<H, A>(a_len: usize) -> Result<(*mut H, *mut A), SiftError> {
    let h = scope_alloc_t::<H>(1, true)?;
    let a = match scope_alloc_t::<A>(a_len, true) {
        Ok(p) => p,
        Err(e) => {
            unsafe { scope_free(h) };
            return Err(e);
        }
    };
    Ok((h, a))
}
pub unsafe fn dict_pred_prepare_impl(
    p: &CColPred,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
) -> Result<*mut CR3DictPredCache, SiftError> {
    unsafe {
        let offsets = sift_pg_base::guard::opt_slice(off, n as usize + 1);
        let nwords64 = (n + 1).div_ceil(64);
        let (r_ptr, bits) = scope_alloc_pair::<CR3DictPredCache, u64>(nwords64 as usize + 1)?;
        let r = &mut *r_ptr;
        r.dict_n = n;
        r.nwords64 = nwords64;
        r.bits = bits;
        let bits = raw_slice_mut(bits, nwords64 as usize + 1);
        let data = opt_slice(bytes.cast::<u8>(), offsets.last().copied().unwrap_or(0) as usize);
        let entry = |i: u32| &data[offsets[i as usize] as usize..offsets[i as usize + 1] as usize];
        let v0 = if !p.vals.is_null() { Some(&*p.vals) } else { None };
        let res: Result<(), SiftError> = (|| {
            match p.op as u32 {
                SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                    let m = if p.op == (SIFT_COL_CMP_IN as i32) || p.op == (SIFT_COL_CMP_NOTIN as i32) {
                        p.nvals
                    } else {
                        1
                    };
                    if n > 0 && m > 0 {
                        let needles: Vec<_> = (0..m as usize).map(|i| fsst::predicate_bytes(p, i)).collect();
                        dict_set_equal_codes(bits, &needles, data, offsets, n);
                    }
                }
                SIFT_COL_CMP_LT | SIFT_COL_CMP_GE | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_PREFIX => {
                    if v0.is_some() {
                        let value = fsst::predicate_bytes(p, 0);
                        let op = p.op as u32;
                        let mut split = dict_lower_bound(data, offsets, n, value);
                        if matches!(op, SIFT_COL_CMP_LE | SIFT_COL_CMP_GT) && split < n && entry(split) == value {
                            split += 1;
                        }
                        if op == SIFT_COL_CMP_PREFIX {
                            let count = (split..n).take_while(|&i| entry(i).starts_with(value)).count();
                            dict_set_code_range(bits, split, split + count as u32);
                        } else if matches!(op, SIFT_COL_CMP_LT | SIFT_COL_CMP_LE) {
                            dict_set_code_range(bits, 0, split);
                        } else {
                            dict_set_code_range(bits, split, n);
                        }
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
                    let maybe =
                        if utf8_ic { scope_alloc_t::<u64>(nwords64 as usize + 1, true)? } else { ptr::null_mut() };
                    let nd = SiftLikeNeedle::borrow(
                        sift_pg_base::guard::opt_slice(
                            core::ptr::with_exposed_provenance::<u8>(v.v_bits as usize),
                            v.len as usize,
                        ),
                        p.op == (SIFT_COL_CMP_ICONTAINS as i32),
                    )
                    .unwrap_or_else(SiftLikeNeedle::zero);
                    let mb = utf8_ic.then(|| raw_slice_mut(maybe, nwords64 as usize));
                    nd.dict(offsets, data, &mut bits[..nwords64 as usize], mb);
                    if !maybe.is_null() {
                        let words = sift_pg_base::guard::opt_slice(maybe, nwords64 as usize);
                        if worker {
                            r.n_maybe = words.iter().map(|w| w.count_ones()).sum();
                            r.maybe_bits = maybe;
                        } else {
                            for (w, &word) in words.iter().enumerate() {
                                let mut mb = word;
                                while mb != 0 {
                                    let c = ((w as u32) << 6) + mb.trailing_zeros();
                                    let mut hit = false;
                                    let st = sift_pg_base::host_result!(sift_r3_f2_icontains_utf8_try(
                                        p.collid,
                                        &nd,
                                        entry(c),
                                        &mut hit
                                    ));
                                    if let Err(error) = st {
                                        scope_free(maybe);
                                        return Err(error);
                                    }
                                    if hit {
                                        dict_set_code_range(bits, c, c + 1);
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
                            bits.as_mut_ptr(),
                            r.maybe_bits
                        ))?;
                        for w in 0..nwords64 as usize {
                            r.n_maybe += (*r.maybe_bits.add(w)).count_ones();
                        }
                    } else {
                        for c in 0..n {
                            let lv = sift_r3_f2_str_verdict_try(p, entry(c));
                            if lv == SIFT_LIKE_YES {
                                dict_set_code_range(bits, c, c + 1);
                            } else if lv == SIFT_LIKE_MAYBE {
                                *r.maybe_bits.add((c >> 6) as usize) |= 1u64 << (c & 63);
                                r.n_maybe += 1;
                            }
                        }
                    }
                }
                _ => {
                    for c in 0..n {
                        if sift_r3_f2_str_pred_try(p, entry(c)) {
                            dict_set_code_range(bits, c, c + 1);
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
        if matches!(p.op as u32, SIFT_COL_CMP_NE | SIFT_COL_CMP_NOTIN | SIFT_COL_CMP_NOTCONTAINS) {
            invert_bits(bits, n);
        }
        r.min_match = n;
        let nw = (n as usize).div_ceil(64);
        for (w, mut word) in bits[..nw].iter().copied().enumerate() {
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
pub unsafe fn sift_r3_dict_pred_prepare(
    p: *const CColPred,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    out: *mut *mut CR3DictPredCache,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            *out = dict_pred_prepare_impl(&*p, n, off, bytes)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_cfilt_compile(
    cp: *mut CCfiltPred,
    def: *const CR3ColDef,
    p: *const CColPred,
    ok_out: *mut bool,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            *ok_out = cfilt_compile_impl(&mut *cp, &*def, &*p)?;
            Ok(())
        })
    }
}
pub unsafe fn cfilt_compile_impl(cp: &mut CCfiltPred, def: &CR3ColDef, p: &CColPred) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::opt_slice_mut((cp as *mut CCfiltPred).cast::<u8>(), core::mem::size_of::<CCfiltPred>())
            .fill(0);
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
            if (def.store as i32) != (SIFT_COLS_STR as i32)
                || sift_f2_undecided(ptr::from_ref(def).cast(), ptr::from_ref(p).cast())
            {
                return Ok(false);
            }
            cp.str_flag = true;
            return Ok(true);
        }
        if p.op == (SIFT_COL_CMP_JSON_TYPE as i32)
            || p.op >= (SIFT_COL_CMP_IPREFIX as i32)
            || sift_f2_undecided(ptr::from_ref(def).cast(), ptr::from_ref(p).cast())
        {
            return Ok(false);
        }
        let store = i32::from(def.store);
        if store == (SIFT_COLS_INT as i32) || store == (SIFT_COLS_F4 as i32) || store == (SIFT_COLS_F8 as i32) {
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
            let is_c = sift_pg_base::guard::host_out(false, |output, eb| sift_r3_ctype_is_c(p.collid, output, eb))?;
            cp.utf8_ic = !is_c;
        } else {
            cp.utf8_ic = false;
        }
        Ok(cp.str_flag)
    }
}
#[inline]
fn dense_clear_tail(dense: &mut [u64], nn: u32) {
    if (nn & 63) != 0 {
        dense[(nn >> 6) as usize] &= (1u64 << (nn & 63)) - 1;
    }
    dense[(nn as usize).div_ceil(64)..].fill(0);
}
fn dense_result_live(words: &mut [u64], live: Option<&[u64]>, nn: u32, live_nn: u32) -> c_int {
    let nw = (nn as usize).div_ceil(64);
    dense_clear_tail(words, nn);
    if let Some(mask) = live {
        for (word, bits) in words[..nw].iter_mut().zip(mask) {
            *word &= bits;
        }
    }
    let n: u32 = words[..nw].iter().map(|w| w.count_ones()).sum();
    let expect = if live.is_some() { live_nn } else { nn };
    if n == 0 {
        SIFT_CFILT_ALL_FALSE
    } else if n == expect {
        SIFT_CFILT_ALL_TRUE
    } else {
        SIFT_CFILT_BITS
    }
}
fn cascade_set(
    chunk: &sift_codec::CcChunk<'_>,
    values: &[i64],
    live: Option<&[u64]>,
    dense: &mut [u64],
) -> Result<(), SiftError> {
    let lo = values.partition_point(|&v| v < chunk.min());
    let values = &values[lo..];
    let set = &values[..values.partition_point(|&v| v <= chunk.max())];
    match set {
        [] => dense.fill(0),
        [value] => chunk.filter_live(*value, *value, live, dense)?,
        _ => {
            let test = CfTest { kind: CfKind::Set, lo: 0, hi: 0, set, member: &[], nmember: 0 };
            if !eval_cf_cc_live_stats(chunk, &test, live, dense)? {
                let mut keys = vec![0i64; chunk.nrows() as usize];
                unsafe { sift_r3_cfilt_stat_add(SIFT_CFSTAT_FULL_DECODED_ARRAYS, 1) };
                chunk.decode(&mut keys)?;
                dense.fill(0);
                set_i64_keys(&keys, set, live, dense);
            }
        }
    }
    Ok(())
}
unsafe fn cascade_test(
    chunk: &sift_codec::CcChunk<'_>,
    t: &CCTest,
    live: Option<&[u64]>,
    live_nn: u32,
    dense: &mut [u64],
) -> Result<c_int, SiftError> {
    let nn = chunk.nrows();
    let nw = (nn as usize).div_ceil(64);
    let words = &mut dense[..nw];
    match t.kind {
        FILTER_NONE => return Ok(SIFT_CFILT_ALL_FALSE),
        FILTER_NONNULL => return Ok(SIFT_CFILT_ALL_TRUE),
        FILTER_RANGE | FILTER_NOT_RANGE => chunk.filter_live(t.lo, t.hi, live, words)?,
        FILTER_SET | FILTER_NOT_SET => {
            let set = unsafe { opt_slice(t.set, t.nset as usize) };
            cascade_set(chunk, set, live, words)?;
        }
        _ => return Ok(SIFT_CFILT_UNSUPPORTED),
    }
    if matches!(t.kind, FILTER_NOT_RANGE | FILTER_NOT_SET) {
        for word in words {
            *word = !*word;
        }
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
}
fn frame_is_live(live: Option<&[u64]>, base: u32, nn: u32) -> bool {
    let Some(live) = live else { return true };
    let w0 = (base >> 6) as usize;
    let w1 = (w0 + (GRANULE_FRAME_ROWS as usize >> 6)).min((nn as usize).div_ceil(64));
    live[w0..w1].iter().any(|&word| word != 0)
}
unsafe fn float_dense(
    c: &CChunk,
    test: &CCTest,
    live: Option<&[u64]>,
    live_nn: u32,
    dense: &mut [u64],
) -> Result<c_int, SiftError> {
    unsafe {
        let nn = c.nnonnull as u32;
        let alp_rd = c.enc == SIFT_CENC_ALP_RD;
        let mut rd = CAlpRd::default();
        let bits = &mut dense[..(nn as usize).div_ceil(64)];
        bits.fill(0);
        if alp_rd {
            sift_rs_alp_rd_open(c.body.cast::<u8>(), c.body_len, nn, (&raw mut rd).cast())?;
        }
        for base in (0..nn).step_by(GRANULE_FRAME_ROWS as usize) {
            let n = (nn - base).min(GRANULE_FRAME_ROWS);
            if !frame_is_live(live, base, nn) {
                sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_SKIPPED, 1);
                continue;
            }
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_DECODED, 1);
            let mut f = [0.0f64; GRANULE_FRAME_ROWS as usize];
            if alp_rd {
                sift_rs_alp_rd_f8((&raw const rd).cast(), base as i32, (base + n) as i32, f.as_mut_ptr())?;
            } else {
                chunk_f8_impl(c, base as i32, (base + n) as i32, &mut f[..n as usize])?;
            }
            for (i, &fv) in f.iter().enumerate().take(n as usize) {
                let key = col_f8_key(fv);
                if sift_ctest_key(test, key) {
                    let idx = base as usize + i;
                    bits[idx >> 6] |= 1u64 << (idx & 63);
                }
            }
        }
        Ok(dense_result_live(dense, live, nn, live_nn))
    }
}
