//! Live C-ABI exports for `src/agg/group/ext.h`, replacing `src/agg/group/ext.c` (349 LOC).
//!
//! Covers `sift_agg_ext_kind`, `group_sum_f64_batch`, `group_ext_fold_row`, `group_ext_plain`,
//! `group_ext_merge_text`, `group_ext_merge`, and `sift_rs_group_ext_datum` (moments, bool_or/and,
//! count_rows, string_agg, min/max text). Uses libm `fma` only when PG contracts.

use crate::agg::exec::spill::group_abi::SIFT_TSLOT_INLINE;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::SAGG_BOOL_AND;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::agg::SAGG_STDDEV_POP;
use sift_abi::agg::SAGG_STRING_AGG;
use sift_abi::agg::SAGG_VAR_POP;
use sift_abi::agg::SAGG_VAR_SAMP;
use sift_abi::pg::VARHDRSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::{CSiftGranuleDict, PG_MAX_ALLOC_SIZE};
use crate::agg::exec::abi::vec::{CSiftStrView, CSiftVec, SVEC_DICT32};

use crate::agg::exec::abi::agg::{CSiftAggCall, CSiftAggGroup};
use crate::agg::exec::group::gid_fold::{fsum_has_nan, gid_fsum_deposit};
use crate::agg::exec::{
    abi::agg::CAggAcc,
    common::{set_err, vec_int_at, vec_is_valid},
    consts::{BOOLOID, FLOAT4OID, FLOAT8OID, SAGG_BOOL_OR, SAGG_MIN, SAGG_STDDEV_SAMP},
};

pub(crate) const SIFT_MOM_OVERFLOW: i64 = 1;
const SIFT_TSLOT_INLINE_MAX: usize = 8;
const SIFT_AGG_FSUM_POS_ZERO: u64 = 8;
const SIFT_AGG_FSUM_FLAG_SHIFT: u32 = 56;

use crate::agg::exec::leaf::sift_agg1_tarena_resize_safe;
use crate::agg::exec::vexpr::host_ext::osa_accum_fused_val;

unsafe extern "C" {
    fn fma(x: f64, y: f64, z: f64) -> f64;
}

/// Maps PG aggregate name + arg type OID to extended `SiftAggKind` (`sift_agg_ext_kind`).
///
/// # Safety
/// `name` must be a valid NUL-terminated C string; `kind_out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_ext_kind(
    name: *const c_char,
    argtype: u32,
    kind_out: *mut u32,
) -> bool {
    // SAFETY: `name` is a valid C string.
    let s = unsafe { CStr::from_ptr(name) }.to_bytes();
    let matched = if argtype == FLOAT8OID || argtype == FLOAT4OID {
        match s {
            b"stddev" | b"stddev_samp" => Some(SAGG_STDDEV_SAMP),
            b"stddev_pop" => Some(SAGG_STDDEV_POP),
            b"variance" | b"var_samp" => Some(SAGG_VAR_SAMP),
            b"var_pop" => Some(SAGG_VAR_POP),
            _ => None,
        }
    } else if argtype == BOOLOID {
        match s {
            b"bool_or" => Some(SAGG_BOOL_OR),
            b"bool_and" | b"every" => Some(SAGG_BOOL_AND),
            _ => None,
        }
    } else {
        None
    };
    if let Some(k) = matched {
        // SAFETY: `kind_out` is writable.
        unsafe { *kind_out = k };
        true
    } else {
        false
    }
}

use crate::agg::exec::group::gid_fold::fsum_fast_bin_ok;

/// Fast single-bin batch float8 sum into `acc` (`group_sum_f64_batch`).
///
/// # Safety
/// `acc`, `v`, and `mask` must cover `n` rows.
pub unsafe extern "C" fn group_sum_f64_batch(
    acc: *mut CAggAcc,
    v: *const f64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: `acc` is valid.
    let a = unsafe { &mut *acc };
    if fsum_has_nan(a) {
        return false;
    }
    let mut bin = -1i32;
    let mut saw_pzero = 0u8;
    let n_u = usize::from(n);
    let words = n_u.div_ceil(64);
    for w in 0..words {
        // SAFETY: `mask` covers `words`.
        let mut bits = unsafe { *mask.add(w) };
        if w + 1 == words && (n_u & 63) != 0 {
            bits &= (1u64 << (n_u & 63)) - 1;
        }
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            // SAFETY: `v` covers `r`.
            let b = unsafe { *v.add(r) }.to_bits();
            if (b << 1) == 0 {
                if b == 0 {
                    saw_pzero = 1;
                }
                continue;
            }
            if !fsum_fast_bin_ok(b, &mut bin) {
                return false;
            }
        }
    }
    if saw_pzero != 0 {
        a.n |= (SIFT_AGG_FSUM_POS_ZERO << SIFT_AGG_FSUM_FLAG_SHIFT) as i64;
    }
    if bin >= 0 {
        // SAFETY: invokes `sum_f64_fast` from `sift_aggk` with valid arrays.
        let sum = unsafe { (crate::agg::exec::common::aggk().sum_f64_fast)(v, mask, n, 0.0) };
        if !sum.is_finite() {
            return false;
        }
        // SAFETY: deposits bin sum without bumping row count (caller counts rows).
        unsafe { gid_fsum_deposit(a, sum, bin, 0, 0) };
    }
    true
}

#[inline]
unsafe fn mom_add(acc: &mut CAggAcc, x: f64, fused: bool) {
    let n0 = acc.n as f64;
    let n = n0 + 1.0;
    let cur_sx = f64::from_bits(acc.v0);
    let mut cur_sxx = f64::from_bits(acc.v1 as u64);
    let sx = cur_sx + x;
    if acc.n > 0 {
        let tmp = if fused {
            // SAFETY: pure libm `fma`.
            unsafe { fma(x, n, -sx) }
        } else {
            (x * n) - sx
        };
        cur_sxx += tmp * tmp / (n * n0);
        if sx.is_infinite() || cur_sxx.is_infinite() {
            if !cur_sx.is_infinite() && !x.is_infinite() {
                acc.aux |= SIFT_MOM_OVERFLOW;
            }
            cur_sxx = f64::NAN;
        }
    } else if x.is_nan() || x.is_infinite() {
        cur_sxx = f64::NAN;
    }
    acc.v0 = sx.to_bits();
    acc.v1 = cur_sxx.to_bits() as i64;
    acc.n += 1;
}

#[inline]
fn mom_merge(d: &mut CAggAcc, s: &CAggAcc) {
    if s.n == 0 {
        return;
    }
    if d.n == 0 {
        *d = *s;
        return;
    }
    let n1 = d.n as f64;
    let n2 = s.n as f64;
    let d_sx = f64::from_bits(d.v0);
    let s_sx = f64::from_bits(s.v0);
    let d_sxx = f64::from_bits(d.v1 as u64);
    let s_sxx = f64::from_bits(s.v1 as u64);
    let sx = d_sx + s_sx;
    let tmp = d_sx / n1 - s_sx / n2;
    let scale = (n1 / (n1 + n2)) * n2;
    let sxx = d_sxx + s_sxx + tmp * scale * tmp;
    if (sx.is_infinite() && !d_sx.is_infinite() && !s_sx.is_infinite())
        || (sxx.is_infinite() && !d_sxx.is_infinite() && !s_sxx.is_infinite())
    {
        d.aux |= SIFT_MOM_OVERFLOW;
    }
    d.aux |= s.aux;
    d.n += s.n;
    d.v0 = sx.to_bits();
    d.v1 = sxx.to_bits() as i64;
}

#[inline]
fn count_row(acc: &mut CAggAcc, key: i64) {
    if acc.n > 0 && acc.v1 == key {
        return;
    }
    if acc.n == 0 {
        acc.v0 = key as u64;
    }
    acc.n += 1;
    acc.v1 = key;
}

#[inline]
fn merge_rows(d: &mut CAggAcc, s: &CAggAcc) {
    if s.n == 0 {
        return;
    }
    if d.n == 0 {
        *d = *s;
        return;
    }
    let after = (d.v1 as u64) == s.v0;
    let before = !after && (s.v1 as u64) == d.v0;
    d.n += s.n - i64::from(after || before);
    if before {
        d.v0 = s.v0;
    } else {
        d.v1 = s.v1;
    }
}

#[inline]
unsafe fn varlena_bytes(p: *const u8) -> (*const u8, usize) {
    // SAFETY: `p` points to a packed PG `text` varlena.
    let b0 = unsafe { *p };
    if (b0 & 1) != 0 {
        let sz = usize::from(b0 >> 1);
        // SAFETY: skips 1-byte header.
        (unsafe { p.add(1) }, sz.saturating_sub(1))
    } else {
        // SAFETY: reads 4-byte header.
        let h = u32::from_ne_bytes(unsafe { *(p.cast::<[u8; 4]>()) });
        let sz = (h >> 2) as usize;
        // SAFETY: skips 4-byte header.
        (unsafe { p.add(4) }, sz.saturating_sub(4))
    }
}

#[inline]
unsafe fn tslot_bytes(s: &CAggAcc) -> (*const u8, usize) {
    let len = s.v1 as usize;
    let ptr_b = if (s.aux & SIFT_TSLOT_INLINE as i64) != 0 {
        ptr::from_ref(&s.v0).cast::<u8>()
    } else {
        s.v0 as usize as *const u8
    };
    (ptr_b, len)
}

unsafe fn tslot_set(
    ar: *mut c_void,
    s: &mut CAggAcc,
    p: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let room = ((s.aux as u64) >> 8) as usize;
    if len <= SIFT_TSLOT_INLINE_MAX {
        if room > 0 {
            let mut out = ptr::null_mut();
            // SAFETY: frees previous arena chunk via `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_agg1_tarena_resize_safe(
                    ar,
                    s.v0 as usize as *mut c_void,
                    room,
                    0,
                    &mut out,
                    err,
                )
            };
            if !st.is_ok() {
                return st;
            }
        }
        s.v0 = 0;
        s.aux = SIFT_TSLOT_INLINE as i64;
        if len > 0 {
            // SAFETY: copies `len <= 8` bytes inline into `s.v0`.
            unsafe { ptr::copy_nonoverlapping(p, ptr::from_mut(&mut s.v0).cast::<u8>(), len) };
        }
        s.v1 = len as i64;
        return SiftStatus::Ok;
    }
    let dst = if room >= len {
        s.v0 as usize as *mut u8
    } else {
        let mut out = ptr::null_mut();
        let old = if room != 0 {
            s.v0 as usize as *mut c_void
        } else {
            ptr::null_mut()
        };
        // SAFETY: grows chunk via `SIFT_HOST_TRY`.
        let st = unsafe { sift_agg1_tarena_resize_safe(ar, old, room, len, &mut out, err) };
        if !st.is_ok() {
            return st;
        }
        out.cast::<u8>()
    };
    s.v0 = dst as usize as u64;
    s.aux = (room.max(len) as i64) << 8;
    // SAFETY: `dst` has at least `len` writable bytes.
    unsafe { ptr::copy_nonoverlapping(p, dst, len) };
    s.v1 = len as i64;
    SiftStatus::Ok
}

unsafe fn tslot_offer(
    ar: *mut c_void,
    s: &mut CAggAcc,
    is_min: bool,
    p: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if s.n > 0 {
        // SAFETY: reads current winner bytes.
        let (wp, wlen) = unsafe { tslot_bytes(s) };
        // SAFETY: both slices are valid for their lengths.
        let a = unsafe { slice::from_raw_parts(p, len) };
        // SAFETY: `wp` covers `wlen`.
        let b = unsafe { slice::from_raw_parts(wp, wlen) };
        let c = a.cmp(b);
        let skip = if is_min {
            c != core::cmp::Ordering::Less
        } else {
            c != core::cmp::Ordering::Greater
        };
        if skip {
            s.n += 1;
            return SiftStatus::Ok;
        }
    }
    // SAFETY: stores new winner into `s`.
    let st = unsafe { tslot_set(ar, s, p, len, err) };
    if st.is_ok() {
        s.n += 1;
    }
    st
}

unsafe fn string_append(
    ar: *mut c_void,
    s: &mut CAggAcc,
    sep_ptr: *const u8,
    p: *const u8,
    len: usize,
    add_n: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (sep_b, seplen) = if s.n == 0 || sep_ptr.is_null() {
        (ptr::null(), 0usize)
    } else {
        // SAFETY: `sep_ptr` is a valid PG `text *`.
        unsafe { varlena_bytes(sep_ptr) }
    };
    let oldlen = s.v1 as usize;
    let need = oldlen + seplen + len;
    let room = ((s.aux as u64) >> 8) as usize;
    if need > PG_MAX_ALLOC_SIZE - (VARHDRSZ as usize) {
        set_err(err, SiftStatus::ErrLimit, "string_agg result is over 1 GB");
        return SiftStatus::ErrLimit;
    }
    if need > room.max(SIFT_TSLOT_INLINE_MAX) {
        let grow = need.max((PG_MAX_ALLOC_SIZE - (VARHDRSZ as usize)).min(room.saturating_mul(2)));
        let old = if room != 0 {
            s.v0 as usize as *mut c_void
        } else {
            ptr::null_mut()
        };
        let mut out = ptr::null_mut();
        // SAFETY: resizes chunk via `SIFT_HOST_TRY`.
        let st = unsafe { sift_agg1_tarena_resize_safe(ar, old, room, grow, &mut out, err) };
        if !st.is_ok() {
            return st;
        }
        let dst = out.cast::<u8>();
        if room == 0 && oldlen > 0 {
            // SAFETY: copies inline bytes out of `s.v0`.
            unsafe { ptr::copy_nonoverlapping(ptr::from_ref(&s.v0).cast::<u8>(), dst, oldlen) };
        }
        s.v0 = dst as usize as u64;
        s.aux = (grow as i64) << 8;
    } else if room == 0 {
        s.aux = SIFT_TSLOT_INLINE as i64;
    }
    let dst = if (s.aux & SIFT_TSLOT_INLINE as i64) != 0 {
        ptr::from_mut(&mut s.v0).cast::<u8>()
    } else {
        s.v0 as usize as *mut u8
    };
    if seplen > 0 {
        // SAFETY: `dst + oldlen` has `seplen` writable bytes.
        unsafe { ptr::copy_nonoverlapping(sep_b, dst.add(oldlen), seplen) };
    }
    if len > 0 {
        // SAFETY: `dst + oldlen + seplen` has `len` writable bytes.
        unsafe { ptr::copy_nonoverlapping(p, dst.add(oldlen + seplen), len) };
    }
    s.v1 = need as i64;
    s.n += add_n;
    SiftStatus::Ok
}

/// Folds one row into an extended aggregate accumulator (`sift_rs_group_ext_fold_row`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_group_ext_fold_row(
    g_raw: *mut c_void,
    a_raw: *const c_void,
    acc_raw: *mut CAggAcc,
    v_raw: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `g_raw`, `a_raw`, `acc_raw`, and `v_raw` are valid.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    // SAFETY: `a_raw` is valid.
    let a = unsafe { &*a_raw.cast::<CSiftAggCall>() };
    // SAFETY: `acc_raw` is valid.
    let acc = unsafe { &mut *acc_raw };
    // SAFETY: `v_raw` is valid.
    let v = unsafe { &*v_raw };
    let kind = a.kind;
    let ru = usize::from(r);
    match kind {
        SAGG_STDDEV_POP | SAGG_STDDEV_SAMP | SAGG_VAR_POP | SAGG_VAR_SAMP => {
            // SAFETY: `v.data` holds `f64`s; `osa_accum_fused` is cached bool.
            let x = unsafe { *v.data.cast::<f64>().add(ru) };
            let fused = osa_accum_fused_val();
            // SAFETY: updates moment accumulator.
            unsafe { mom_add(acc, x, fused) };
            SiftStatus::Ok
        }
        SAGG_BOOL_OR | SAGG_BOOL_AND => {
            // SAFETY: reads integer boolean at `ru`.
            let x = u64::from(unsafe { vec_int_at(v, ru) } != 0);
            let is_or = kind == SAGG_BOOL_OR;
            acc.v0 = if acc.n == 0 {
                x
            } else if is_or {
                acc.v0 | x
            } else {
                acc.v0 & x
            };
            acc.n += 1;
            SiftStatus::Ok
        }
        SAGG_COUNT_ROWS => {
            // SAFETY: reads integer row key at `ru`.
            count_row(acc, unsafe { vec_int_at(v, ru) });
            SiftStatus::Ok
        }
        _ => {
            let (p, len) = if v.r#type == SVEC_DICT32 {
                // SAFETY: `v.dict` and `v.data` are valid.
                unsafe {
                    let d = &*v.dict.cast::<CSiftGranuleDict>();
                    let code = *v.data.cast::<u32>().add(ru) as usize;
                    let off0 = *d.off.add(code) as usize;
                    let off1 = *d.off.add(code + 1) as usize;
                    (d.bytes.cast::<u8>().add(off0), off1 - off0)
                }
            } else {
                // SAFETY: `v.data` holds `CSiftStrView`.
                let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(ru) };
                // SAFETY: `sv.as_bytes()` is valid.
                let b = unsafe { sv.as_bytes() };
                (b.as_ptr(), b.len())
            };
            let ar = ptr::from_mut(&mut g.tx).cast::<c_void>();
            if kind == SAGG_STRING_AGG {
                let sep = a.sep.cast::<u8>();
                // SAFETY: appends string with separator.
                unsafe { string_append(ar, acc, sep, p, len, 1, err) }
            } else {
                // SAFETY: offers candidate string to MIN/MAX slot.
                unsafe { tslot_offer(ar, acc, kind == SAGG_MIN, p, len, err) }
            }
        }
    }
}

/// Folds active non-NULL rows of a batch into a plain extended accumulator (`sift_rs_group_ext_plain`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_group_ext_plain(
    g_raw: *mut c_void,
    a_raw: *const c_void,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    take: *const u64,
    n_raw: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v` is valid.
    let v_ref = unsafe { &*v };
    for r in 0..usize::from(n_raw) {
        // SAFETY: `take` covers word `r >> 6`.
        if ((unsafe { *take.add(r >> 6) } >> (r & 63)) & 1) != 0
            // SAFETY: `v_ref` covers `r`.
            && unsafe { vec_is_valid(v_ref, r) }
        {
            // SAFETY: folds row `r`.
            let st = unsafe { sift_rs_group_ext_fold_row(g_raw, a_raw, acc, v, r as u16, err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// Merges a deserialized text state into `d` (`sift_rs_group_ext_merge_text`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_group_ext_merge_text(
    g_raw: *mut c_void,
    a_raw: *const c_void,
    d_raw: *mut CAggAcc,
    s_raw: *const CAggAcc,
    bytes: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s_raw` and `d_raw` are valid.
    let s = unsafe { &*s_raw };
    if s.n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `d_raw` is valid.
    // SAFETY: `d_raw`, `g_raw`, and `a_raw` are valid.
    let d = unsafe { &mut *d_raw };
    // SAFETY: `g_raw` is valid.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    // SAFETY: `a_raw` is valid.
    let a = unsafe { &*a_raw.cast::<CSiftAggCall>() };
    let kind = a.kind;
    let ar = ptr::from_mut(&mut g.tx).cast::<c_void>();
    if kind == SAGG_STRING_AGG {
        let sep = a.sep.cast::<u8>();
        // SAFETY: appends text slice.
        unsafe { string_append(ar, d, sep, bytes, s.v1 as usize, s.n, err) }
    } else {
        // SAFETY: offers text candidate and adds remaining count.
        let st = unsafe { tslot_offer(ar, d, kind == SAGG_MIN, bytes, s.v1 as usize, err) };
        if st.is_ok() {
            d.n += s.n - 1;
        }
        st
    }
}

/// Merges two extended aggregate states (`sift_rs_group_ext_merge`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_group_ext_merge(
    g_raw: *mut c_void,
    a_raw: *const c_void,
    d_raw: *mut CAggAcc,
    s_raw: *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a_raw` is valid.
    let kind = unsafe { (*a_raw.cast::<CSiftAggCall>()).kind };
    // SAFETY: `d_raw` and `s_raw` are valid.
    let d = unsafe { &mut *d_raw };
    // SAFETY: `s_raw` is valid.
    let s = unsafe { &*s_raw };
    match kind {
        SAGG_STDDEV_POP | SAGG_STDDEV_SAMP | SAGG_VAR_POP | SAGG_VAR_SAMP => {
            mom_merge(d, s);
            SiftStatus::Ok
        }
        SAGG_BOOL_OR | SAGG_BOOL_AND => {
            if s.n != 0 {
                let is_or = kind == SAGG_BOOL_OR;
                d.v0 = if d.n == 0 {
                    s.v0
                } else if is_or {
                    d.v0 | s.v0
                } else {
                    d.v0 & s.v0
                };
                d.n += s.n;
            }
            SiftStatus::Ok
        }
        SAGG_COUNT_ROWS => {
            merge_rows(d, s);
            SiftStatus::Ok
        }
        _ => {
            if s.n == 0 {
                return SiftStatus::Ok;
            }
            // SAFETY: reads bytes from `s`.
            let (p, len) = unsafe { tslot_bytes(s) };
            let _ = len;
            // SAFETY: merges text state into `d`.
            unsafe { sift_rs_group_ext_merge_text(g_raw, a_raw, d_raw, s_raw, p, err) }
        }
    }
}

/// Decodes extended aggregate final state for the thin C Datum wrapper (`sift_rs_group_ext_final`).
/// Returns tag: `0` = NULL, `1` = int64 (`i_out`), `2` = float8 (`f_out`), `3` = bool (`i_out != 0`),
/// `4` = text (`p_out`, `len_out`), `-1` = overflow error.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_ext_final(
    a_raw: *const c_void,
    acc_raw: *const CAggAcc,
    i_out: *mut i64,
    f_out: *mut f64,
    p_out: *mut *const c_char,
    len_out: *mut u32,
) -> c_int {
    // SAFETY: `a_raw` is valid.
    let kind = unsafe { (*a_raw.cast::<CSiftAggCall>()).kind };
    // SAFETY: `acc_raw` is valid.
    let acc = unsafe { &*acc_raw };
    if kind == SAGG_COUNT_ROWS {
        // SAFETY: `i_out` is writable.
        unsafe { *i_out = acc.n };
        return 1;
    }
    if acc.n == 0 {
        return 0;
    }
    match kind {
        SAGG_STDDEV_POP | SAGG_STDDEV_SAMP | SAGG_VAR_POP | SAGG_VAR_SAMP => {
            if (acc.aux & SIFT_MOM_OVERFLOW) != 0 {
                return -1;
            }
            let samp = kind == SAGG_VAR_SAMP || kind == SAGG_STDDEV_SAMP;
            if samp && acc.n == 1 {
                return 0;
            }
            let sxx = f64::from_bits(acc.v1 as u64);
            let denom = if samp {
                (acc.n as f64) - 1.0
            } else {
                acc.n as f64
            };
            let v = sxx / denom;
            let res = if kind == SAGG_STDDEV_POP || kind == SAGG_STDDEV_SAMP {
                v.sqrt()
            } else {
                v
            };
            // SAFETY: `f_out` is writable.
            unsafe { *f_out = res };
            2
        }
        SAGG_BOOL_OR | SAGG_BOOL_AND => {
            // SAFETY: `i_out` is writable.
            unsafe { *i_out = i64::from(acc.v0 != 0) };
            3
        }
        _ => {
            // SAFETY: reads text bytes from `acc`.
            let (p, len) = unsafe { tslot_bytes(acc) };
            // SAFETY: outputs are writable.
            unsafe {
                *p_out = p.cast();
                *len_out = len as u32;
            }
            4
        }
    }
}
