use crate::abi::agg::{CAggAcc, CAggSet, CSiftAggGroup};
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::CSiftAggSlot64;
use crate::common::{agg_class_of_oid, agg_is_ext};
use crate::consts::{
    FLOAT4OID, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_C_TEXT, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use crate::group::ext::SIFT_MOM_OVERFLOW;
use crate::group::fast::sift_pack_get;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_STDDEV_POP, SAGG_VAR_SAMP};
const SIFT_AGG_FSUM_HI_SHIFT: u32 = 48;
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
pub unsafe fn group_call_may_overflow(a_raw: *const c_void) -> bool {
    let a = unsafe { &*a_raw.cast::<CSiftAggCall>() };
    let (kind, typid) = (a.kind, a.arg.typid);
    let base = kind_base(kind);
    let folds_ovf =
        (base == SAGG_SUM || base == SAGG_AVG || (SAGG_STDDEV_POP..=SAGG_VAR_SAMP).contains(&kind))
            && agg_class_of_oid(typid) == SAGG_C_F64;
    if !folds_ovf {
        return false;
    }
    agg_is_ext(kind, typid) || !sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed)
}
#[inline]
fn state_may_overflow(a: &CSiftAggCall, acc: &CAggAcc) -> bool {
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
    let top = ((((acc.n as u64) >> SIFT_AGG_FSUM_HI_SHIFT) & 0xff) as i32) - 1;
    let is_f4_sum = typid == FLOAT4OID && kind_base(kind) == SAGG_SUM;
    top >= if is_f4_sum {
        SIFT_AGG_FSUM_F4_SAFE_TOP
    } else {
        SIFT_AGG_FSUM_F8_SAFE_TOP
    }
}
pub unsafe extern "C" fn group_acc_may_overflow(
    g_raw: *const sift_abi::handles::SiftAggGroup,
    _mask: u32,
    acc: *const CAggAcc,
) -> bool {
    unsafe {
        let spec = &*(*g_raw.cast::<CSiftAggGroup>()).spec;
        let naggs = spec.naggs as usize;
        for j in 0..naggs {
            if state_may_overflow(&*spec.agg.add(j), &*acc.add(j)) {
                return true;
            }
        }
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wide_acc_decimal(
    acc: *const CAggAcc,
    scale: c_int,
    out_buf: *mut c_char,
) {
    unsafe {
        let a = &*acc;
        let neg = a.aux < 0;
        let (mut m0, mut m1, mut m2) = (a.v0, a.v1 as u64, a.aux as u64);
        if neg {
            m0 = m0.wrapping_neg();
            let c0 = u64::from(m0 == 0);
            m1 = (!m1).wrapping_add(c0);
            let c1 = u64::from(m0 == 0 && m1 == 0);
            m2 = (!m2).wrapping_add(c1);
        }
        let mut rev = [0u8; 72];
        let mut n = 0usize;
        loop {
            let mut rem = 0u128;
            for limb in [&mut m2, &mut m1, &mut m0] {
                let cur = (rem << 64) | u128::from(*limb);
                *limb = (cur / 10) as u64;
                rem = cur % 10;
            }
            let Some(slot) = rev.get_mut(n) else {
                break;
            };
            *slot = b'0' + (rem as u8);
            n += 1;
            if (m0 | m1 | m2) == 0 && (n as i32) > scale {
                break;
            }
        }
        let mut len = 0usize;
        if neg {
            *out_buf.add(len) = b'-' as c_char;
            len += 1;
        }
        for i in (0..n).rev() {
            if let Some(&ch) = rev.get(i) {
                *out_buf.add(len) = ch as c_char;
                len += 1;
            }
            if (i as i32) == scale && scale > 0 {
                *out_buf.add(len) = b'.' as c_char;
                len += 1;
            }
        }
        *out_buf.add(len) = 0;
    }
}
pub unsafe fn sift_rs_grouping_value(
    spec_raw: *const CSiftAggSpec,
    func_idx: c_int,
    mask: u32,
) -> i32 {
    let f = unsafe {
        &*(*spec_raw)
            .func
            .cast::<crate::abi::agg::CSiftAggFunc>()
            .add(func_idx as usize)
    };
    let (nargs, mut v) = (f.nargs as usize, 0i32);
    for i in 0..nargs {
        let k = f.key[i] as u32;
        v = (v << 1) | i32::from(((mask >> k) & 1) == 0);
    }
    v
}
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
sift_pg_base::from_zeros!(CGroupKeyCol);
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, NUMERICOID};

#[inline(always)]
pub(crate) fn int_datum_fast(typid: u32, x: i64) -> u64 {
    match typid {
        INT2OID => x as u16 as u64,
        INT4OID | DATEOID => x as u32 as u64,
        BOOLOID => u64::from(x != 0),
        _ => x as u64,
    }
}

#[inline(always)]
unsafe fn write_int_or_numeric_key(
    k: i32,
    typid: u32,
    x: i64,
    values: *mut u64,
    isnull: *mut bool,
    pg_cols_out: *mut CGroupKeyCol,
    pg_n: &mut usize,
) {
    unsafe {
        let ku = k as usize;
        *isnull.add(ku) = false;
        if typid == NUMERICOID {
            *pg_cols_out.add(*pg_n) = CGroupKeyCol {
                kidx: k,
                is_null: false,
                is_text: false,
                _pad: [0; 2],
                typid,
                slen: 0,
                ival: x,
                sptr: ptr::null(),
            };
            *pg_n += 1;
        } else {
            *values.add(ku) = int_datum_fast(typid, x);
        }
    }
}

/// Decodes fixed-width group keys directly into `values`/`isnull` and records
/// only non-null text/numeric keys into `pg_cols_out` for a single PG `c_try` pass.
pub unsafe fn sift_rs_group_decode_keys_direct(
    g_raw: *const CSiftAggGroup,
    set_raw: *const CAggSet,
    s: &CSiftAggSlot64,
    want: u32,
    values: *mut u64,
    isnull: *mut bool,
    pg_cols_out: *mut CGroupKeyCol,
) -> usize {
    unsafe {
        let g = &*g_raw;
        let spec = &*g.spec;
        let set = &*set_raw;
        let (keys, packed, wide, nk) = (spec.key, set.packed, set.wide, set.nk as usize);
        let mut pg_n = 0usize;
        if packed {
            for (i, &k) in set.kidx[..nk].iter().enumerate() {
                if ((want >> (k as u32)) & 1) == 0 {
                    continue;
                }
                let ku = k as usize;
                let mut x = 0i64;
                let valid =
                    sift_pack_get(&set.pack, ptr::from_ref(&s.key).cast(), i as i32, &mut x);
                if !valid {
                    *isnull.add(ku) = true;
                    *values.add(ku) = 0;
                } else {
                    let typid = (*keys.add(ku)).typid;
                    write_int_or_numeric_key(k, typid, x, values, isnull, pg_cols_out, &mut pg_n);
                }
            }
            return pg_n;
        }
        if !wide {
            let k = set.kidx[0];
            let ku = k as usize;
            let is_null = s.key[1] != 0;
            if is_null {
                *isnull.add(ku) = true;
                *values.add(ku) = 0;
            } else {
                let typid = (*keys.add(ku)).typid;
                write_int_or_numeric_key(
                    k,
                    typid,
                    s.key[0] as i64,
                    values,
                    isnull,
                    pg_cols_out,
                    &mut pg_n,
                );
            }
            return pg_n;
        }
        if want == 0 {
            return 0;
        }
        let mut p = crate::abi::pg_leaves::u64_p::<u8>(s.key[0])
            .cast_const()
            .add(4);
        let key_nulls = s.key[1];
        let kidx_ptr = set.kidx.as_ptr();
        let mut rem_want = want;
        for i in 0..nk {
            let k = *kidx_ptr.add(i);
            let ku = k as usize;
            let kbit = 1u32 << (k as u32);
            let wanted = (rem_want & kbit) != 0;
            let is_null = ((key_nulls >> i) & 1) != 0;
            if is_null {
                if wanted {
                    *isnull.add(ku) = true;
                    *values.add(ku) = 0;
                    rem_want &= !kbit;
                    if rem_want == 0 {
                        break;
                    }
                }
                continue;
            }
            let typid = (*keys.add(ku)).typid;
            if agg_class_of_oid(typid) == SAGG_C_TEXT {
                let slen = p.cast::<u32>().read_unaligned();
                let sptr = p.add(4);
                p = p.add(4 + slen as usize);
                if wanted {
                    *isnull.add(ku) = false;
                    *pg_cols_out.add(pg_n) = CGroupKeyCol {
                        kidx: k,
                        is_null: false,
                        is_text: true,
                        _pad: [0; 2],
                        typid,
                        slen,
                        ival: 0,
                        sptr: sptr.cast(),
                    };
                    pg_n += 1;
                    rem_want &= !kbit;
                    if rem_want == 0 {
                        break;
                    }
                }
            } else {
                let x = p.cast::<i64>().read_unaligned();
                p = p.add(8);
                if wanted {
                    write_int_or_numeric_key(k, typid, x, values, isnull, pg_cols_out, &mut pg_n);
                    rem_want &= !kbit;
                    if rem_want == 0 {
                        break;
                    }
                }
            }
        }
        pg_n
    }
}
