//! Live C-ABI exports for `src/agg/group/ffi.h`, replacing `src/agg/group/out.c` (336 LOC).
//!
//! Pure Rust overflow detection, 192-bit wide numeric decimal conversion, GROUPING() bitmask
//! computation, and raw packed/inline/wide key decoding.

use crate::abi::misc::sift_agg_exact_float;
use crate::group::ext::SIFT_MOM_OVERFLOW;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_STDDEV_POP;
use sift_abi::agg::SAGG_VAR_SAMP;

use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};

use crate::abi::agg::CAggAcc;
use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::common::{agg_class_of_oid, agg_is_ext};
use crate::consts::{
    FLOAT4OID, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_C_TEXT, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use crate::group::fast::sift_pack_get;

const SIFT_AGG_FSUM_TOP_SHIFT: u32 = 48;
const SIFT_AGG_FSUM_F8_SAFE_TOP: i32 = 79;
const SIFT_AGG_FSUM_F4_SAFE_TOP: i32 = 44;

#[inline]
const fn kind_base(kind: u32) -> u32 {
    if kind == SAGG_SUM_DISTINCT {
        SAGG_SUM
    } else if kind == SAGG_AVG_DISTINCT {
        SAGG_AVG
    } else {
        kind
    }
}

/// Checks whether a call can overflow while folding (`group_call_may_overflow`).
///
/// # Safety
/// `a_raw` must be a valid `SiftAggCall *`.
pub unsafe extern "C" fn group_call_may_overflow(a_raw: *const c_void) -> bool {
    // SAFETY: caller guarantees `a_raw` points to a valid `SiftAggCall`.
    let a = unsafe { &*a_raw.cast::<CSiftAggCall>() };
    let kind = a.kind;
    let typid = a.arg.typid;
    let base = kind_base(kind);
    let folds_ovf =
        (base == SAGG_SUM || base == SAGG_AVG || (SAGG_STDDEV_POP..=SAGG_VAR_SAMP).contains(&kind))
            && agg_class_of_oid(typid) == SAGG_C_F64;
    if !folds_ovf {
        return false;
    }
    // SAFETY: reads `sift_agg_exact_float`.
    agg_is_ext(kind, typid) || !sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed)
}

#[inline]
unsafe fn state_may_overflow(a: &CSiftAggCall, acc: &CAggAcc) -> bool {
    // SAFETY: `a` is valid.
    if !unsafe { group_call_may_overflow(ptr::from_ref(a).cast()) } {
        return false;
    }
    let kind = a.kind;
    let typid = a.arg.typid;
    if agg_is_ext(kind, typid) {
        let sx = f64::from_bits(acc.v0);
        let sxx = f64::from_bits(acc.v1 as u64);
        return (acc.aux & SIFT_MOM_OVERFLOW) != 0
            || !(sx.abs() < f64::from_bits(0x58f0_0000_0000_0000)
                && sxx < f64::from_bits(0x71f0_0000_0000_0000));
    }
    let top = ((((acc.n as u64) >> SIFT_AGG_FSUM_TOP_SHIFT) & 0xff) as i32) - 1;
    let is_f4_sum = typid == FLOAT4OID && kind_base(kind) == SAGG_SUM;
    top >= if is_f4_sum {
        SIFT_AGG_FSUM_F4_SAFE_TOP
    } else {
        SIFT_AGG_FSUM_F8_SAFE_TOP
    }
}

/// Checks whether any aggregate in `acc[0..naggs]` may overflow (`group_acc_may_overflow`).
///
/// # Safety
/// `g_raw` and `acc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_acc_may_overflow(
    g_raw: *const c_void,
    _mask: u32,
    acc: *const CAggAcc,
) -> bool {
    // SAFETY: caller guarantees `g_raw` and `g->spec` are valid.
    let spec = unsafe { &*(*g_raw.cast::<CSiftAggGroup>()).spec };
    let naggs = spec.naggs as usize;
    for j in 0..naggs {
        // SAFETY: indexes `spec.agg[j]` and `acc[j]`.
        if unsafe { state_may_overflow(&*spec.agg.add(j), &*acc.add(j)) } {
            return true;
        }
    }
    false
}

/// Formats a 192-bit wide accumulator sum into a decimal C string (`sift_rs_wide_acc_decimal`).
///
/// # Safety
/// `acc` and `out_buf` (at least 96 bytes) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wide_acc_decimal(
    acc: *const CAggAcc,
    scale: c_int,
    out_buf: *mut c_char,
) {
    // SAFETY: `acc` is valid.
    let a = unsafe { &*acc };
    let neg = a.aux < 0;
    let mut m = [a.v0, a.v1 as u64, a.aux as u64];
    if neg {
        m[0] = m[0].wrapping_neg();
        let c0 = u64::from(m[0] == 0);
        m[1] = (!m[1]).wrapping_add(c0);
        let c1 = u64::from(m[0] == 0 && m[1] == 0);
        m[2] = (!m[2]).wrapping_add(c1);
    }
    let mut rev = [0u8; 72];
    let mut n = 0usize;
    loop {
        let mut rem = 0u128;
        for limb in m.iter_mut().rev() {
            let cur = (rem << 64) | u128::from(*limb);
            *limb = (cur / 10) as u64;
            rem = cur % 10;
        }
        rev[n] = b'0' + (rem as u8);
        n += 1;
        if (m[0] | m[1] | m[2]) == 0 && (n as i32) > scale {
            break;
        }
    }
    let mut len = 0usize;
    if neg {
        // SAFETY: `out_buf` has at least 96 writable bytes.
        unsafe { *out_buf.add(len) = b'-' as c_char };
        len += 1;
    }
    for i in (0..n).rev() {
        // SAFETY: `out_buf` has at least 96 writable bytes.
        unsafe { *out_buf.add(len) = rev[i] as c_char };
        len += 1;
        if (i as c_int) == scale && scale > 0 {
            // SAFETY: `out_buf` has at least 96 writable bytes.
            unsafe { *out_buf.add(len) = b'.' as c_char };
            len += 1;
        }
    }
    // SAFETY: writes NUL terminator.
    unsafe { *out_buf.add(len) = 0 };
}

/// Computes `GROUPING(...)` bitmask integer value (`sift_rs_grouping_value`).
///
/// # Safety
/// `spec_raw` must be a valid `SiftAggSpec *`.
pub unsafe extern "C" fn sift_rs_grouping_value(
    spec_raw: *const c_void,
    func_idx: c_int,
    mask: u32,
) -> i32 {
    // SAFETY: caller guarantees `spec_raw` and `spec->func[func_idx]` are valid.
    let f = unsafe {
        &*(*spec_raw.cast::<CSiftAggSpec>())
            .func
            .cast::<crate::abi::agg::CSiftAggFunc>()
            .add(func_idx as usize)
    };
    let nargs = f.nargs as usize;
    let mut v = 0i32;
    for i in 0..nargs {
        let k = f.key[i] as u32;
        v = (v << 1) | i32::from(((mask >> k) & 1) == 0);
    }
    v
}

/// Decoded slot key column descriptor (`CGroupKeyCol`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGroupKeyCol {
    pub kidx: i32,
    pub is_null: bool,
    pub is_text: bool,
    pub _pad: [u8; 2],
    pub typid: u32,
    pub slen: u32,
    pub ival: i64,
    pub sptr: *const c_char,
}

/// Decodes raw key columns of a `SiftSaltedHT` slot into `cols_out` (`sift_rs_group_decode_keys`).
/// Returns the number of decoded entries written to `cols_out`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_group_decode_keys(
    g_raw: *const c_void,
    set_raw: *const c_void,
    ht: *const CSiftSaltedHT,
    s: *const CSiftAggSlot64,
    want: u32,
    cols_out: *mut CGroupKeyCol,
) -> usize {
    // SAFETY: caller guarantees `g_raw`, `set_raw`, `g->spec`, and `s` are valid.
    let (spec, set, slot) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (&*g.spec, &*set_raw.cast::<CAggSet>(), &*s)
    };
    let keys = spec.key;
    let packed = set.packed;
    let wide = set.wide;
    let nk = set.nk as usize;
    let mut out_n = 0usize;

    if packed {
        for (i, &k) in set.kidx[..nk].iter().enumerate() {
            if ((want >> (k as u32)) & 1) == 0 {
                continue;
            }
            let mut x = 0i64;
            // SAFETY: unpacks key `i`.
            let valid = unsafe {
                sift_pack_get(
                    &set.pack,
                    ptr::from_ref(&slot.key).cast(),
                    i as c_int,
                    &mut x,
                )
            };
            // SAFETY: reads `spec->key[k].typid`.
            let typid = unsafe { (*keys.add(k as usize)).typid };
            // SAFETY: writes `cols_out[out_n]`.
            unsafe {
                *cols_out.add(out_n) = CGroupKeyCol {
                    kidx: k,
                    is_null: !valid,
                    is_text: false,
                    _pad: [0; 2],
                    typid,
                    slen: 0,
                    ival: x,
                    sptr: ptr::null(),
                };
            }
            out_n += 1;
        }
        return out_n;
    }

    if !wide {
        let k = set.kidx[0];
        // SAFETY: reads `spec->key[k].typid`.
        let typid = unsafe { (*keys.add(k as usize)).typid };
        let is_null = slot.key[1] != 0;
        // SAFETY: writes `cols_out[0]`.
        unsafe {
            *cols_out = CGroupKeyCol {
                kidx: k,
                is_null,
                is_text: false,
                _pad: [0; 2],
                typid,
                slen: 0,
                ival: slot.key[0] as i64,
                sptr: ptr::null(),
            };
        }
        return 1;
    }

    let _ = ht;
    // SAFETY: `slot.key[0]` points to `{ len: u32, bytes: [u8] }`.
    let mut p = unsafe { (slot.key[0] as usize as *const u8).add(4) };
    let key_nulls = slot.key[1];
    for (i, &k) in set.kidx[..nk].iter().enumerate() {
        // SAFETY: reads `spec->key[k].typid`.
        let typid = unsafe { (*keys.add(k as usize)).typid };
        let is_null = ((key_nulls >> i) & 1) != 0;
        let wanted = ((want >> (k as u32)) & 1) != 0;
        if is_null {
            if wanted {
                // SAFETY: writes NULL key entry.
                unsafe {
                    *cols_out.add(out_n) = CGroupKeyCol {
                        kidx: k,
                        is_null: true,
                        is_text: false,
                        _pad: [0; 2],
                        typid,
                        slen: 0,
                        ival: 0,
                        sptr: ptr::null(),
                    };
                }
                out_n += 1;
            }
            continue;
        }
        if agg_class_of_oid(typid) == SAGG_C_TEXT {
            // SAFETY: reads 4-byte length prefix and advances `p`.
            let slen = u32::from_ne_bytes(unsafe { *(p.cast::<[u8; 4]>()) });
            // SAFETY: string payload starts at `p + 4`.
            let sptr = unsafe { p.add(4) };
            // SAFETY: advances past string payload.
            p = unsafe { p.add(4 + slen as usize) };
            if wanted {
                // SAFETY: writes text key entry.
                unsafe {
                    *cols_out.add(out_n) = CGroupKeyCol {
                        kidx: k,
                        is_null: false,
                        is_text: true,
                        _pad: [0; 2],
                        typid,
                        slen,
                        ival: 0,
                        sptr: sptr.cast(),
                    };
                }
                out_n += 1;
            }
        } else {
            // SAFETY: reads 8-byte integer value and advances `p`.
            let x = i64::from_ne_bytes(unsafe { *(p.cast::<[u8; 8]>()) });
            // SAFETY: advances past 8-byte integer.
            p = unsafe { p.add(8) };
            if wanted {
                // SAFETY: writes integer key entry.
                unsafe {
                    *cols_out.add(out_n) = CGroupKeyCol {
                        kidx: k,
                        is_null: false,
                        is_text: false,
                        _pad: [0; 2],
                        typid,
                        slen: 0,
                        ival: x,
                        sptr: ptr::null(),
                    };
                }
                out_n += 1;
            }
        }
    }
    out_n
}
