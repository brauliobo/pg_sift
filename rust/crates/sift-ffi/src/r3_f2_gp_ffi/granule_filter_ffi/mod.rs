//! Live C-ABI cutover replacing `src/col/granule/filter.c` and `src/col/granule/filter_a.c`.

pub mod eval;
pub mod fsst;
#[allow(unused_imports)]
pub use eval::*;
#[allow(unused_imports)]
pub use fsst::*;

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_granule::granule_algo::{dict_lower_bound, dict_set_code_range, dict_set_equal_codes};
use sift_host::SiftError;

use crate::f2_part_l0_ffi::cfilt_kern::sift_cf_bool;
use crate::f2_part_l0_ffi::cfilt_types::SiftCfResult;
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::granule_abi::{
    CChunk, CFsstChunk, CGranuleView, SIFT_COL_PAD, SIFT_ENC_PART_DICT, SIFT_FRAME_ROWS,
    SIFT_FSST_SLACK,
};
use crate::f2d_storage_ffi::granule_frame_ffi::sift_rs_frames_int_filter;
use crate::f2d_storage_ffi::granule_fsst_ffi::{
    sift_fsst_chunk_close, sift_rs_fsst_chunk_offsets_for, sift_rs_fsst_chunk_open,
};
use crate::flip2_f1::ctest::sift_ctest_key;
use crate::flip3_f2_storage::cfilt_cc_ffi::{sift_cf_set_i64_keys, sift_rs_cf_cc_filter_live};
use crate::flip3_f2_storage::codec_ffi::{
    sift_rs_cc_decode, sift_rs_cc_filter_live, sift_rs_cc_filter_member_live, sift_rs_cc_max,
    sift_rs_cc_min,
};
use crate::flip3_f2_storage::granule_float_ffi::{sift_rs_alp_rd_f8, sift_rs_alp_rd_open};
use crate::r3_f2_gp_ffi::granule_abi::{
    CAlpRd, CArena, CArenaErr, CCTest, CCfTest, CCfiltPred, CFsstHashSlot, CFsstNeedle,
    CFsstPredCache, CR3ColDef, CR3DictPredCache, CStrMemo, SIFT_CENC_ALP, SIFT_CENC_ALP_RD,
    SIFT_CENC_BOOL_BITS, SIFT_CENC_DICT_CODE, SIFT_CENC_FLOAT_BSS, SIFT_CENC_FLOAT_RAW,
    SIFT_CENC_INT_CONST, SIFT_CENC_INT_DELTA, SIFT_CENC_INT_FOR, SIFT_CENC_NUM64, SIFT_CENC_RLE,
    SIFT_CENC_STR_FSST, SIFT_CFILT_ALL_FALSE, SIFT_CFILT_ALL_TRUE, SIFT_CFILT_BITS,
    SIFT_CFILT_DENSE_WORDS, SIFT_CFILT_UNSUPPORTED, SIFT_CFILT_WORDS, SIFT_CFSTAT_BLOCKS_DECODED,
    SIFT_CFSTAT_BLOCKS_SKIPPED, SIFT_CFSTAT_BLOCKS_TOUCHED, SIFT_CFSTAT_DICT_RECHECK_EMITTED,
    SIFT_CFSTAT_EMPTY_MASK_EVALS, SIFT_CFSTAT_FULL_DECODED_ARRAYS, SIFT_CFSTAT_PACKED_PASSES,
    SIFT_CFT_MEMBER, SIFT_CFT_SET, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_COLOP_ARR_CONTAINS, SIFT_COLOP_ARR_OVERLAP, SIFT_COLOP_CONTAINS,
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ICONTAINS, SIFT_COLOP_IEQ,
    SIFT_COLOP_IIN, SIFT_COLOP_IN, SIFT_COLOP_IPREFIX, SIFT_COLOP_ISNULL, SIFT_COLOP_JSON_TYPE,
    SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTCONTAINS,
    SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX, SIFT_COLOP_SHAPE, SIFT_COLS_F4,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_CT_NONE, SIFT_CT_NONNULL, SIFT_CT_NRANGE,
    SIFT_CT_NSET, SIFT_CT_RANGE, SIFT_CT_SET, SIFT_ENC_KEY_ALL_ABSENT, SIFT_ENC_KEY_ALL_PRESENT,
    SIFT_ENC_KEY_ANY, SIFT_ENC_KEY_EQ_VALID, SIFT_KP_ARRAY16, SIFT_KP_BITMAP, SIFT_LIKE_MAYBE,
    SIFT_LIKE_YES, chunk_keyp, chunk_zeroed, fsst_chunk_zeroed, granule_dict_zeroed,
    like_needle_zeroed, sift_cc_close, sift_cc_rs_handle, sift_cfstr_memo_active,
    sift_f2_undecided, sift_fsst_decode, sift_fsst_encode, sift_fsst_encode_safe_prefix,
    sift_r3_arena_scoped, sift_r3_cfilt_shm_ensure, sift_r3_cfilt_stat_add, sift_r3_ctest_make_try,
    sift_r3_ctype_is_c, sift_r3_f2_icontains_utf8_try, sift_r3_f2_iin_dict_try,
    sift_r3_f2_str_pred_try, sift_r3_f2_str_verdict_try, view_hdr_chunks,
};
use crate::r3_f2_gp_ffi::granule_dec_ffi::{
    cc_blob_open_impl, chunk_close_impl, chunk_dict_impl, chunk_f8_impl, chunk_framed,
    chunk_open_impl, run_in_arena,
};
use crate::r3_f2_gp_ffi::granule_str_simd_ffi::{
    cfs_invert_impl, cfstr_bits_live_in_impl, sift_r3_cfstr_bits_live_in,
};
use crate::r3_f2_gp_ffi::{
    col_f8_key, corrupt_err, err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_t,
    scope_free,
};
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
unsafe fn set_codes(r: &mut CR3DictPredCache, from: u32, to: u32) {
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

pub(super) fn scope_alloc_pair<H, A>(a_len: usize) -> Result<(*mut H, *mut A), SiftError> {
    let h = scope_alloc_t::<H>(1, true)?;
    let a = match scope_alloc_t::<A>(a_len, true) {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: `h` was allocated by `scope_alloc_t`.
            unsafe { scope_free(h.cast()) };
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
    let nwords64 = (n + 1).div_ceil(64);
    let (r_ptr, bits) = scope_alloc_pair::<CR3DictPredCache, u64>(nwords64 as usize + 1)?;
    // SAFETY: `r_ptr` is newly allocated.
    let r = unsafe { &mut *r_ptr };
    r.dict_n = n;
    r.nwords64 = nwords64;
    r.bits = bits;

    // SAFETY: `p.vals` is valid for predicates with values.
    let v0 = if !p.vals.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        Some(unsafe { &*p.vals })
    } else {
        None
    };

    let res: Result<(), SiftError> = (|| {
        match p.op as u32 {
            SIFT_COLOP_EQ | SIFT_COLOP_NE | SIFT_COLOP_IN | SIFT_COLOP_NOTIN => {
                let m = if p.op == (SIFT_COLOP_IN as i32) || p.op == (SIFT_COLOP_NOTIN as i32) {
                    p.nvals
                } else {
                    1
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { set_equal_codes(r, p, m, n, off, bytes) };
            }
            SIFT_COLOP_LT => {
                if let Some(v) = v0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let c = unsafe {
                        dict_lower(bytes, off, n, v.v_bits as usize as *const c_char, v.len)
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { set_codes(r, 0, c) };
                }
            }
            SIFT_COLOP_GE => {
                if let Some(v) = v0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let c = unsafe {
                        dict_lower(bytes, off, n, v.v_bits as usize as *const c_char, v.len)
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { set_codes(r, c, n) };
                }
            }
            SIFT_COLOP_LE | SIFT_COLOP_GT => {
                if let Some(v) = v0 {
                    let vs = v.v_bits as usize as *const c_char;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let mut c = unsafe { dict_lower(bytes, off, n, vs, v.len) };
                    if c < n {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let (o0, o1) = unsafe { (*off.add(c as usize), *off.add(c as usize + 1)) };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if unsafe { str_cmp_bytes(bytes.add(o0 as usize), o1 - o0, vs, v.len) }
                            == Ordering::Equal
                        {
                            c += 1;
                        }
                    }
                    if p.op == (SIFT_COLOP_LE as i32) {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { set_codes(r, 0, c) };
                    } else {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { set_codes(r, c, n) };
                    }
                }
            }
            SIFT_COLOP_PREFIX => {
                if let Some(v) = v0 {
                    let vs = v.v_bits as usize as *const c_char;
                    let pfx = if v.len == 0 || vs.is_null() {
                        &[]
                    } else {
                        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                        unsafe { slice::from_raw_parts(vs.cast::<u8>(), v.len as usize) }
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let from = unsafe { dict_lower(bytes, off, n, vs, v.len) };
                    let mut to = from;
                    while to < n {
                        let (o0, o1) =
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { (*off.add(to as usize), *off.add(to as usize + 1)) };
                        let slen = (o1 - o0) as usize;
                        if slen < pfx.len() {
                            break;
                        }
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let head = unsafe {
                            slice::from_raw_parts(bytes.add(o0 as usize).cast::<u8>(), pfx.len())
                        };
                        if head != pfx {
                            break;
                        }
                        to += 1;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { set_codes(r, from, to) };
                }
            }
            SIFT_COLOP_CONTAINS | SIFT_COLOP_NOTCONTAINS | SIFT_COLOP_ICONTAINS => {
                let Some(v) = v0 else {
                    return Ok(());
                };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let worker = unsafe { sift_r3_arena_scoped() };
                let utf8_ic = if p.op == (SIFT_COLOP_ICONTAINS as i32) && p.collid != 0 {
                    if worker {
                        true
                    } else {
                        let mut is_c = false;
                        crate::guard::host_try(|eb| {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_r3_ctype_is_c(p.collid, &mut is_c, eb) }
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
                // SAFETY: `sift_like_needle_borrow` and `sift_like_dict` are pure Rust FFI functions.
                unsafe {
                    sift_like_needle_borrow(
                        &mut nd,
                        v.v_bits as usize as *const u8,
                        v.len,
                        p.op == (SIFT_COLOP_ICONTAINS as i32),
                    );
                    sift_like_dict(&nd, n, off, bytes.cast::<u8>(), r.bits, maybe);
                }
                if !maybe.is_null() {
                    if worker {
                        for w in 0..nwords64 as usize {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            r.n_maybe += unsafe { *maybe.add(w) }.count_ones();
                        }
                        r.maybe_bits = maybe;
                    } else {
                        for w in 0..nwords64 as usize {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            let mut mb = unsafe { *maybe.add(w) };
                            while mb != 0 {
                                let c = ((w as u32) << 6) + mb.trailing_zeros();
                                let (o0, o1) =
                                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                    unsafe { (*off.add(c as usize), *off.add(c as usize + 1)) };
                                let mut hit = false;
                                let mut eb = SiftErrBuf::zeroed();
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let st = unsafe {
                                    sift_r3_f2_icontains_utf8_try(
                                        p.collid,
                                        &nd,
                                        bytes.add(o0 as usize),
                                        o1 - o0,
                                        &mut hit,
                                        &mut eb,
                                    )
                                };
                                if st != SiftStatus::Ok {
                                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                    unsafe { scope_free(maybe.cast()) };
                                    return Err(err_from_buf(st, &eb));
                                }
                                if hit {
                                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                    unsafe { set_codes(r, c, c + 1) };
                                }
                                mb &= mb - 1;
                            }
                        }
                        // SAFETY: `maybe` was allocated above.
                        unsafe { scope_free(maybe.cast()) };
                    }
                }
            }
            SIFT_COLOP_IPREFIX
            | SIFT_COLOP_IEQ
            | SIFT_COLOP_IIN
            | SIFT_COLOP_ARR_OVERLAP
            | SIFT_COLOP_ARR_CONTAINS => {
                r.maybe_bits = scope_alloc_t::<u64>(nwords64 as usize + 1, true)?;
                if p.op == (SIFT_COLOP_IIN as i32) {
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_r3_f2_iin_dict_try(
                                p,
                                n,
                                off,
                                bytes.cast::<u8>(),
                                r.bits,
                                r.maybe_bits,
                                eb,
                            )
                        }
                    })?;
                    for w in 0..nwords64 as usize {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        r.n_maybe += unsafe { *r.maybe_bits.add(w) }.count_ones();
                    }
                } else {
                    for c in 0..n {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let (o0, o1) = unsafe { (*off.add(c as usize), *off.add(c as usize + 1)) };
                        let mut lv: c_int = 0;
                        crate::guard::host_try(|eb| {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe {
                                sift_r3_f2_str_verdict_try(
                                    p,
                                    bytes.add(o0 as usize),
                                    o1 - o0,
                                    &mut lv,
                                    eb,
                                )
                            }
                        })?;
                        if lv == SIFT_LIKE_YES {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { set_codes(r, c, c + 1) };
                        } else if lv == SIFT_LIKE_MAYBE {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *r.maybe_bits.add((c >> 6) as usize) |= 1u64 << (c & 63) };
                            r.n_maybe += 1;
                        }
                    }
                }
            }
            _ => {
                for c in 0..n {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let (o0, o1) = unsafe { (*off.add(c as usize), *off.add(c as usize + 1)) };
                    let mut hit = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_r3_f2_str_pred_try(
                                p,
                                bytes.add(o0 as usize),
                                o1 - o0,
                                &mut hit,
                                eb,
                            )
                        }
                    })?;
                    if hit {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { set_codes(r, c, c + 1) };
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(e) = res {
        // SAFETY: free allocated buffers on error.
        unsafe {
            if !r.maybe_bits.is_null() {
                scope_free(r.maybe_bits.cast());
            }
            scope_free(r.bits.cast());
            scope_free(r_ptr.cast());
        }
        return Err(e);
    }

    if matches!(
        p.op as u32,
        SIFT_COLOP_NE | SIFT_COLOP_NOTIN | SIFT_COLOP_NOTCONTAINS
    ) {
        cfs_invert_impl(r.bits, n);
    }
    r.min_match = n;
    let nw = (n as usize).div_ceil(64);
    for w in 0..nw {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut word = unsafe { *r.bits.add(w) };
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

fn cfilt_compile_impl(
    cp: &mut CCfiltPred,
    def: &CR3ColDef,
    p: &CColPred,
) -> Result<bool, SiftError> {
    // SAFETY: zero-initialize `cp` before filling fields.
    unsafe { ptr::write_bytes(cp as *mut CCfiltPred, 0, 1) };
    cp.def = def as *const CR3ColDef;
    cp.pred = p as *const CColPred;
    if def.parent >= 0 || def.lane > 0 {
        return Ok(false);
    }
    if p.op == (SIFT_COLOP_KEY_EXISTS as i32) {
        if p.col < 0 {
            return Ok(false);
        }
        cp.key_exists = true;
        return Ok(true);
    }
    if def.lanes > 1 {
        return Ok(false);
    }
    if p.op == (SIFT_COLOP_ISNULL as i32) || p.op == (SIFT_COLOP_NOTNULL as i32) {
        cp.nulltest = true;
        return Ok(true);
    }
    if p.op == (SIFT_COLOP_IIN as i32) || p.op == (SIFT_COLOP_IEQ as i32) {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if (def.store as c_int) != (SIFT_COLS_STR as i32) || unsafe { sift_f2_undecided(def, p) } {
            return Ok(false);
        }
        cp.str_flag = true;
        return Ok(true);
    }
    if p.op == (SIFT_COLOP_JSON_TYPE as i32)
        || p.op >= (SIFT_COLOP_IPREFIX as i32)
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        || unsafe { sift_f2_undecided(def, p) }
    {
        return Ok(false);
    }
    let store = def.store as c_int;
    if store == (SIFT_COLS_INT as i32)
        || store == (SIFT_COLS_F4 as i32)
        || store == (SIFT_COLS_F8 as i32)
    {
        if p.op < (SIFT_COLOP_EQ as i32) || p.op > (SIFT_COLOP_NOTIN as i32) {
            return Ok(false);
        }
        if store != (SIFT_COLS_INT as i32) {
            for j in 0..p.nvals as usize {
                // SAFETY: `p.vals` has `p.nvals` entries.
                let f = f64::from_bits(unsafe { (*p.vals.add(j)).v_bits });
                if f.is_nan() {
                    return Ok(false);
                }
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_ctest_make_try` wraps `sift_ctest_make`.
            unsafe { sift_r3_ctest_make_try(def, p, &mut cp.ct, eb) }
        })?;
        cp.numeric = true;
        return Ok(true);
    }
    cp.str_flag = store == (SIFT_COLS_STR as i32) && p.op != (SIFT_COLOP_SHAPE as i32);
    if cp.str_flag && p.op == (SIFT_COLOP_ICONTAINS as i32) && p.collid != 0 {
        let mut is_c = false;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_ctype_is_c(p.collid, &mut is_c, eb) }
        })?;
        cp.utf8_ic = !is_c;
    } else {
        cp.utf8_ic = false;
    }
    Ok(cp.str_flag)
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
    // SAFETY: `cc_rs` is a valid Rust `SiftCc` handle.
    let cc_min = unsafe { sift_rs_cc_min(cc_rs) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cc_max = unsafe { sift_rs_cc_max(cc_rs) };
    let mut lo = 0u32;
    let mut hi = t.nset;
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *t.set.add(m as usize) } < cc_min {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    let mut lo2 = lo;
    hi = t.nset;
    while lo2 < hi {
        let m = lo2 + (hi - lo2) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *t.set.add(m as usize) } <= cc_max {
            lo2 = m + 1;
        } else {
            hi = m;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let set = unsafe { t.set.add(lo as usize) };
    let nset = lo2 - lo;
    if nset == 0 {
        // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
        unsafe { ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS) };
        return Ok(());
    }
    if nset == 1 {
        // SAFETY: `set` has 1 element; `cc_rs`, `live`, `dense` match `cc_filter_live_direct`.
        let sv = unsafe { *set };
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        return unsafe {
            crate::flip3_f2_storage::codec_ffi::cc_filter_live_direct(cc_rs, sv, sv, live, dense)
        };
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
    // SAFETY: updates thread-local cfilt kernel stats without longjmp.
    unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_cf_cc_note(tag, handled) };
    if handled {
        let nw = (nn as usize).div_ceil(64);
        // SAFETY: zero tail words.
        unsafe { ptr::write_bytes(dense.add(nw), 0, SIFT_CFILT_DENSE_WORDS - nw) };
        return Ok(());
    }
    let keys = scope_alloc_t::<i64>(nn as usize + SIFT_COL_PAD / 8, false)?;
    // SAFETY: stats hook never longjmps.
    unsafe { sift_r3_cfilt_stat_add(SIFT_CFSTAT_FULL_DECODED_ARRAYS, 1) };
    let dec_res = crate::guard::host_try(|eb| {
        // SAFETY: `cc_rs` is valid and `keys` is sized for `nn + SIFT_COL_PAD / 8`.
        unsafe { sift_rs_cc_decode(cc_rs, keys, eb) }
    });
    if let Err(e) = dec_res {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(keys.cast()) };
        return Err(e);
    }
    // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words; `sift_cf_set_i64_keys` is pure Rust.
    unsafe {
        ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS);
        sift_cf_set_i64_keys(keys, nn, set, nset, live, dense);
        scope_free(keys.cast());
    }
    Ok(())
}

fn cascade_filter_chunk(
    chunk: &sift_codec::CcChunk<'_>,
    lo: i64,
    hi: i64,
    live: *const u64,
    dense: *mut u64,
) -> Result<(), SiftError> {
    let n = chunk.nrows();
    if n == 0 {
        return Ok(());
    }
    let total_w = ((n as usize).div_ceil(512)) * 8;
    let used_w = (n as usize).div_ceil(64);
    // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS >= total_w` writable words.
    let out = unsafe { slice::from_raw_parts_mut(dense, total_w) };
    let live_s = (!live.is_null()).then(|| {
        // SAFETY: `live` covers `used_w` readable words.
        unsafe { slice::from_raw_parts(live, used_w) }
    });
    chunk.filter_live(lo, hi, live_s, &mut out[..used_w])?;
    if used_w < total_w {
        out[used_w..].fill(0);
    }
    Ok(())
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
        SIFT_CT_NONE => Ok(SIFT_CFILT_ALL_FALSE),
        SIFT_CT_NONNULL => Ok(SIFT_CFILT_ALL_TRUE),
        SIFT_CT_RANGE => {
            cascade_filter_chunk(chunk, t.lo, t.hi, live, dense)?;
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        SIFT_CT_NRANGE => {
            cascade_filter_chunk(chunk, t.lo, t.hi, live, dense)?;
            dense_invert(dense, nn);
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        SIFT_CT_SET | SIFT_CT_NSET => {
            let nset = t.nset as usize;
            if nset == 0 {
                // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
                unsafe { ptr::write_bytes(dense, 0, SIFT_CFILT_DENSE_WORDS) };
            } else {
                // SAFETY: `t.set` has at least 1 entry (`nset == 1` checked by caller).
                let sv = unsafe { *t.set };
                cascade_filter_chunk(chunk, sv, sv, live, dense)?;
            }
            if t.kind == SIFT_CT_NSET {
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
    match t.kind {
        SIFT_CT_NONE => Ok(SIFT_CFILT_ALL_FALSE),
        SIFT_CT_NONNULL => Ok(SIFT_CFILT_ALL_TRUE),
        SIFT_CT_RANGE => {
            // SAFETY: `cc_rs`, `live`, `dense` match `cc_filter_live_direct`.
            unsafe {
                crate::flip3_f2_storage::codec_ffi::cc_filter_live_direct(
                    cc_rs, t.lo, t.hi, live, dense,
                )
            }?;
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        SIFT_CT_NRANGE => {
            // SAFETY: `cc_rs`, `live`, `dense` match `cc_filter_live_direct`.
            unsafe {
                crate::flip3_f2_storage::codec_ffi::cc_filter_live_direct(
                    cc_rs, t.lo, t.hi, live, dense,
                )
            }?;
            dense_invert(dense, nn);
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        SIFT_CT_SET => {
            cascade_set(cc_rs, t, nn, live, dense)?;
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        SIFT_CT_NSET => {
            cascade_set(cc_rs, t, nn, live, dense)?;
            dense_invert(dense, nn);
            Ok(dense_result_live(dense, live, nn, live_nn))
        }
        _ => Ok(SIFT_CFILT_UNSUPPORTED),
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
    let w1 = (w0 + (SIFT_FRAME_ROWS as usize >> 6)).min(((nn as usize) + 63) >> 6);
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
    let nn = c.nnonnull as u32;
    let alp_rd = c.enc == SIFT_CENC_ALP_RD;
    let mut rd = CAlpRd::default();
    // SAFETY: `dense` has `SIFT_CFILT_DENSE_WORDS` words.
    unsafe { ptr::write_bytes(dense, 0, (nn as usize).div_ceil(64)) };
    if alp_rd {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_rs_alp_rd_open(
                    c.body.cast::<u8>(),
                    c.body_len,
                    nn,
                    (&mut rd as *mut CAlpRd).cast(),
                    eb,
                )
            }
        })?;
    }
    let mut base = 0u32;
    while base < nn {
        let n = (nn - base).min(SIFT_FRAME_ROWS);
        if !frame_is_live(live, base, nn) {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_SKIPPED, 1) };
            base += SIFT_FRAME_ROWS;
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_TOUCHED, 1);
            sift_r3_cfilt_stat_add(SIFT_CFSTAT_BLOCKS_DECODED, 1);
        }
        let mut f = [0.0f64; SIFT_FRAME_ROWS as usize];
        if alp_rd {
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_rs_alp_rd_f8(
                        (&rd as *const CAlpRd).cast(),
                        base as c_int,
                        (base + n) as c_int,
                        f.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
        } else {
            chunk_f8_impl(c, base as c_int, (base + n) as c_int, f.as_mut_ptr())?;
        }
        for (i, &fv) in f.iter().enumerate().take(n as usize) {
            let key = col_f8_key(fv);
            // SAFETY: `sift_ctest_key` is a pure Rust FFI function.
            if unsafe { sift_ctest_key((test as *const CCTest).cast(), key) } {
                let idx = base as usize + i;
                // SAFETY: `idx < nn`.
                unsafe { *dense.add(idx >> 6) |= 1u64 << (idx & 63) };
            }
        }
        base += SIFT_FRAME_ROWS;
    }
    Ok(dense_result_live(dense, live, nn, live_nn))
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
