use crate::abi::agg::{CAggAcc, CSiftAggGroup};
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::{CSiftTwoLevelHT, PG_MAX_ALLOC_SIZE};
use crate::common::agg_class_of_oid;
use crate::consts::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use crate::group::dist_tiered::sift_ht_ext_ptr;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_agg_exec::par::threads_pack::fsum_of_double as safe_fsum_of_double;
/// C-ABI mirror of `SiftAggStrIn` (`src/agg/ext.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStrIn {
    pub p: *const u8,
    pub len: u32,
}
/// C-ABI mirror of `SiftAggAccIn` (`src/agg/ext.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggAccIn {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub str_ptr: *const u8,
    pub len: u32,
    pub fsum: bool,
    pub _pad: [u8; 3],
    pub aux: i64,
}
#[derive(Debug)]
pub struct RsAggBulk {
    pub open: bool,
    pub n: usize,
    pub cap: usize,
    pub at: usize,
    pub nkeys: usize,
    pub naggs: usize,
    pub key: Vec<i64>,
    pub nulls: Vec<u64>,
    pub acc: Vec<CAggAcc>,
}
#[inline]
pub fn fsum_of_double(sum: f64, count: i64) -> CAggAcc {
    let (n, v0, v1, aux) = safe_fsum_of_double(sum, count);
    CAggAcc { n, v0, v1, aux }
}
pub unsafe extern "C" fn sift_rs_group_acc_of_in(
    a_raw: *const c_void,
    in_raw: *const CSiftAggAccIn,
    out: *mut CAggAcc,
) {
    unsafe {
        let (a, inp) = (&*a_raw.cast::<CSiftAggCall>(), &*in_raw);
        let mut acc = CAggAcc {
            n: inp.n,
            v0: inp.v0,
            v1: inp.v1,
            aux: if inp.fsum { inp.aux } else { 0 },
        };
        let (kind, typid) = (a.kind, a.arg.typid);
        let exact_f = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        let is_fsum_op = !exact_f
            && agg_class_of_oid(typid) == SAGG_C_F64
            && matches!(
                kind,
                SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
            );
        if !inp.fsum && is_fsum_op {
            acc = fsum_of_double(f64::from_bits(inp.v0), inp.n);
        }
        *out = acc;
    }
}
pub(crate) unsafe fn group_rec_state(
    g: *mut CSiftAggGroup,
    key: *const i64,
    strings: *const CSiftAggStrIn,
    nulls: u64,
) -> Result<*mut u8, sift_host::SiftError> {
    use crate::spill::group::{group_slot_of, prepare_inline_key};
    unsafe {
        let set = (*g).set;
        if (*set).nk == 0 {
            return Ok((*set).plain.cast());
        }
        let tl = (*set).tlht.cast::<CSiftTwoLevelHT>();
        if tl.is_null() {
            let ht = &raw mut (*set).ht;
            let slot = group_slot_of(g, set, ht, key, strings.cast(), nulls)?;
            return Ok(sift_ht_ext_ptr(ht, slot));
        }
        prepare_inline_key(g, set, key, nulls);
        crate::hash::twolevel::upsert_batch(
            &mut *tl,
            (*g).hash.as_ptr(),
            (*g).ikey.as_ptr().cast(),
            1,
            (*g).slots.as_mut_ptr(),
        )?;
        let slot = (*g).slots[0];
        let ht = if (*tl).two_level {
            &(*tl).buckets[((*slot).hash64 >> 56) as usize]
        } else {
            &(*tl).single
        };
        Ok(sift_ht_ext_ptr(ht, slot))
    }
}
#[inline]
fn bulk_bytes_calc(nkeys: usize, naggs: usize, n: u64) -> u64 {
    n.saturating_mul(
        (nkeys * size_of::<i64>() + size_of::<u64>() + naggs * size_of::<CAggAcc>()) as u64,
    )
}
pub unsafe fn sift_agg_group_bulk_begin(g_raw: *mut c_void, records: u64) -> bool {
    unsafe {
        let (g, spec, set0_nk) = {
            let g = &mut *g_raw.cast::<CSiftAggGroup>();
            let (spec, set0_nk) = (&*g.spec, (*g.set).nk);
            (g, spec, set0_nk)
        };
        let (nkeys, naggs) = (spec.nkeys, spec.naggs);
        if !g.bulk.is_null()
            || spec.nsets != 0
            || set0_nk != nkeys
            || nkeys == 0
            || spec.topk != 0
            || !g.gkeys.is_null()
            || g.ndist != 0
            || g.nfilters != 0
            || !g.r#gen.is_null()
            || bulk_bytes_calc(nkeys as usize, naggs as usize, records)
                > g.budget.min(PG_MAX_ALLOC_SIZE as u64)
        {
            return false;
        }
        for k in 0..(nkeys as usize) {
            let cls = agg_class_of_oid((*spec.key.add(k)).typid);
            if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
                return false;
            }
        }
        let cap = (records as usize).max(1);
        let b = Box::new(RsAggBulk {
            open: true,
            n: 0,
            cap: records as usize,
            at: 0,
            nkeys: nkeys as usize,
            naggs: naggs as usize,
            key: vec![0i64; cap * (nkeys as usize)],
            nulls: vec![0u64; cap],
            acc: vec![CAggAcc::default(); cap * (naggs as usize)],
        });
        g.bulk = Box::into_raw(b).cast();
        true
    }
}
pub unsafe fn sift_agg_group_bulk_end(g_raw: *mut c_void) {
    unsafe {
        let b = (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>();
        if !b.is_null() {
            (*b).open = false;
        }
    }
}
pub unsafe extern "C" fn group_bulk_bytes(g_raw: *const c_void) -> u64 {
    unsafe {
        let b = (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>();
        if b.is_null() {
            0
        } else {
            let br = &*b;
            bulk_bytes_calc(br.nkeys, br.naggs, br.cap as u64)
        }
    }
}
pub unsafe extern "C" fn group_bulk_free(g_raw: *mut c_void) {
    unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let b = g.bulk.cast::<RsAggBulk>();
        if !b.is_null() {
            drop(Box::from_raw(b));
            g.bulk = ptr::null_mut();
        }
    }
}
pub unsafe extern "C" fn sift_rs_group_bulk_alloc_slot(
    g_raw: *mut c_void,
    key: *const i64,
    key_nulls: u64,
) -> *mut CAggAcc {
    unsafe {
        let b_ptr = (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>();
        if b_ptr.is_null() {
            return ptr::null_mut();
        }
        let b = &mut *b_ptr;
        if !b.open {
            return ptr::null_mut();
        }
        let idx = b.n;
        let kbase = idx * b.nkeys;
        let kslice = slice::from_raw_parts(key, b.nkeys);
        b.key[kbase..kbase + b.nkeys].copy_from_slice(kslice);
        b.nulls[idx] = key_nulls;
        let abase = idx * b.naggs;
        for slot in &mut b.acc[abase..abase + b.naggs] {
            *slot = CAggAcc::default();
        }
        b.n += 1;
        b.acc.as_mut_ptr().add(abase)
    }
}
pub unsafe extern "C" fn sift_rs_group_bulk_needs_flush(g_raw: *const c_void) -> bool {
    unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        if g.bulk.is_null() {
            return false;
        }
        let set0 = &*g.set;
        let cnt = if !set0.tlht.is_null() {
            (*set0.tlht.cast::<CSiftTwoLevelHT>()).count
        } else {
            u64::from(set0.ht.count)
        };
        let cmp_cnt = if set0.cmp.is_null() {
            0
        } else {
            (*set0.cmp).count
        };
        cnt != 0 || cmp_cnt != 0 || g.spilled
    }
}
pub unsafe extern "C" fn sift_rs_group_bulk_view(
    g_raw: *const c_void,
    key_out: *mut *const i64,
    nulls_out: *mut *const u64,
    acc_out: *mut *const CAggAcc,
) -> u64 {
    unsafe {
        let b_ptr = (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>();
        if b_ptr.is_null() {
            return 0;
        }
        let b = &*b_ptr;
        if !key_out.is_null() {
            *key_out = b.key.as_ptr();
        }
        if !nulls_out.is_null() {
            *nulls_out = b.nulls.as_ptr();
        }
        if !acc_out.is_null() {
            *acc_out = b.acc.as_ptr();
        }
        b.n as u64
    }
}
pub unsafe extern "C" fn sift_rs_group_bulk_pop(
    g_raw: *mut c_void,
    key_out: *mut *const i64,
    nulls_out: *mut u64,
    acc_out: *mut *const CAggAcc,
) -> bool {
    unsafe {
        let b_ptr = (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>();
        if b_ptr.is_null() {
            return false;
        }
        let b = &mut *b_ptr;
        if b.at == b.n {
            return false;
        }
        let idx = b.at;
        b.at += 1;
        *key_out = b.key.as_ptr().add(idx * b.nkeys);
        *nulls_out = b.nulls[idx];
        *acc_out = b.acc.as_ptr().add(idx * b.naggs);
        true
    }
}
