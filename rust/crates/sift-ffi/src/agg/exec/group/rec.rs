//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/rec.c` (352 LOC).
//!
//! Pure Rust bulk record buffer (`RsAggBulk`), `SiftAggAccIn -> CAggAcc` conversion,
//! and record-state slot upsert via `flip5_agg_exec::ht` and `ht_twolevel`.

use crate::agg::exec::abi::misc::sift_agg_exact_float;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::par::threads_pack::fsum_of_double as safe_fsum_of_double;
use sift_ht::hash::{hash_bytes, hash1};

use crate::agg::exec::abi::vec::{CSiftSaltedHT, PG_MAX_ALLOC_SIZE};
use crate::agg::exec::hash::table::{
    sift_rs_ht_reserve, sift_rs_ht_upsert_batch, sift_rs_ht_upsert_wide,
};
use crate::agg::exec::hash::twolevel::sift_rs_tlht_upsert_batch;

use crate::agg::exec::abi::agg::{CSiftAggCall, CSiftAggGroup};
use crate::agg::exec::group::fast::{CSiftInlineKey16, sift_pack_key};
use crate::agg::exec::{
    abi::agg::{CAggAcc, CSiftHugeBytes},
    common::{agg_class_of_oid, alloc_pg_bytes, realloc_pg_bytes, set_err},
    consts::{
        SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_SUM,
        SAGG_SUM_DISTINCT,
    },
};

use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;

/// C-ABI mirror of `SiftAggStrIn` (`src/agg/gpu/scan.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStrIn {
    pub p: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftAggAccIn` (`src/agg/gpu/scan.h`, size 48).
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

/// Pure Rust bulk record buffer (`AggBulk`), stored directly in `g->bulk`.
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
fn fsum_of_double(sum: f64, count: i64) -> CAggAcc {
    let (n, v0, v1, aux) = safe_fsum_of_double(sum, count);
    CAggAcc { n, v0, v1, aux }
}

/// Converts a `SiftAggAccIn` into `AggAcc` (`sift_rs_group_acc_of_in`).
///
/// # Safety
/// `a_raw`, `in_raw`, and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_acc_of_in(
    a_raw: *const c_void,
    in_raw: *const CSiftAggAccIn,
    out: *mut CAggAcc,
) {
    // SAFETY: `a_raw` and `in_raw` are valid.
    let (a, inp) = unsafe { (&*a_raw.cast::<CSiftAggCall>(), &*in_raw) };
    let mut acc = CAggAcc {
        n: inp.n,
        v0: inp.v0,
        v1: inp.v1,
        aux: if inp.fsum { inp.aux } else { 0 },
    };
    let kind = a.kind;
    let typid = a.arg.typid;
    // SAFETY: reads `sift_agg_exact_float`.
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
    // SAFETY: `out` is writable.
    unsafe { *out = acc };
}

pub(crate) unsafe fn hbytes_put_rec(
    hb: &mut CSiftHugeBytes,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let need = hb.len + len;
    if need > hb.cap {
        let mut new_cap = hb.cap.max(256);
        while new_cap < need {
            new_cap = new_cap.saturating_mul(2);
        }
        let p = if hb.buf.is_null() {
            // SAFETY: allocates in `hb.cx`.
            unsafe { alloc_pg_bytes(hb.cx, new_cap, 8, false, err) }
        } else {
            // SAFETY: reallocates `hb.buf`.
            unsafe { realloc_pg_bytes(hb.buf.cast(), new_cap, err) }
        };
        if p.is_null() {
            set_err(err, SiftStatus::ErrOom, "out of memory growing key buffer");
            return SiftStatus::ErrOom;
        }
        hb.buf = p.cast();
        hb.cap = new_cap;
    }
    if len > 0 {
        // SAFETY: `hb.buf + hb.len` has `len` writable bytes.
        unsafe { ptr::copy_nonoverlapping(data, hb.buf.add(hb.len), len) };
    }
    hb.len = need;
    SiftStatus::Ok
}

/// Upserts a record's key into set 0's table (`ht` or `tlht`) and returns its state pointer
/// (`sift_rs_group_rec_state`). Caller must have called `group_table_only` if `set->nk > 0`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_group_rec_state(
    g_raw: *mut c_void,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    state_out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g_raw` and `g->set[0]` are valid.
    let (g, set) = unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let set = &mut *g.set;
        (g, set)
    };
    let nk = set.nk as usize;
    if nk == 0 {
        // SAFETY: `state_out` is writable.
        unsafe { *state_out = set.plain.cast::<u8>() };
        return SiftStatus::Ok;
    }
    let tlht = set.tlht;
    let packed = set.packed;
    let wide = set.wide;
    let ghash = g.hash.as_mut_ptr();
    let gikey = g.ikey.as_mut_ptr();
    let gslots = g.slots.as_mut_ptr();

    if !tlht.is_null() {
        if packed {
            let mut x = [0i64; 12];
            for (i, xi) in x.iter_mut().enumerate().take(nk) {
                // SAFETY: reads `key[set.kidx[i]]`.
                *xi = unsafe { *key.add(set.kidx[i] as usize) };
            }
            // SAFETY: packs key into `g->ikey[0]`.
            unsafe {
                *ghash = sift_pack_key(&set.pack, x.as_ptr(), key_nulls, gikey);
            }
        } else {
            let is_null = (key_nulls & 1) != 0;
            let x = if is_null {
                0
            } else {
                // SAFETY: reads `key[set.kidx[0]]`.
                unsafe { *key.add(set.kidx[0] as usize) }
            };
            // SAFETY: writes `g->ikey[0]` and `g->hash[0]`.
            unsafe {
                *gikey = CSiftInlineKey16 {
                    u64s: [x as u64, u64::from(is_null)],
                };
                *ghash = hash1(x as u64);
            }
        }
        // SAFETY: upserts single key into `tlht`.
        let st = unsafe { sift_rs_tlht_upsert_batch(tlht, ghash, gikey.cast(), 1, gslots, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads ext pointer from `tlht`.
        let slot = unsafe { *gslots };
        // SAFETY: `tlht` is valid.
        let t = unsafe { &*tlht };
        let ext = if !t.two_level {
            // SAFETY: `t.single` owns `slot`.
            unsafe { sift_ht_ext_ptr(&t.single, slot) }
        } else {
            // SAFETY: `slot->hash64` selects bucket.
            let b = (unsafe { (*slot).hash64 } >> 56) as usize;
            // SAFETY: `t.buckets[b]` owns `slot`.
            unsafe { sift_ht_ext_ptr(&t.buckets[b], slot) }
        };
        // SAFETY: `state_out` is writable.
        unsafe { *state_out = ext };
        return SiftStatus::Ok;
    }

    let ht: *mut CSiftSaltedHT = &mut set.ht;
    // SAFETY: reserves 1 slot.
    let st = unsafe { sift_rs_ht_reserve(ht, 1, err) };
    if !st.is_ok() {
        return st;
    }
    let slot = if packed {
        let mut x = [0i64; 12];
        for (i, xi) in x.iter_mut().enumerate().take(nk) {
            // SAFETY: reads `key[set.kidx[i]]`.
            *xi = unsafe { *key.add(set.kidx[i] as usize) };
        }
        let mut created = 0u32;
        // SAFETY: packs key and upserts single inline key.
        let st = unsafe {
            *ghash = sift_pack_key(&set.pack, x.as_ptr(), key_nulls, gikey);
            sift_rs_ht_upsert_batch(ht, ghash, gikey.cast(), 1, gslots, &mut created, err)
        };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads `g->slots[0]`.
        unsafe { *gslots }
    } else if wide {
        let kbuf = &mut g.kbuf;
        kbuf.len = 0;
        for i in 0..nk {
            if ((key_nulls >> i) & 1) != 0 {
                continue;
            }
            let ki = set.kidx[i] as usize;
            let s_opt = if !str_in.is_null() {
                // SAFETY: `str_in` covers `ki`.
                let si = unsafe { &*str_in.add(ki) };
                if !si.p.is_null() { Some(si) } else { None }
            } else {
                None
            };
            if let Some(si) = s_opt {
                // SAFETY: appends length-prefixed string.
                let st = unsafe { hbytes_put_rec(kbuf, si.len.to_ne_bytes().as_ptr(), 4, err) };
                if !st.is_ok() {
                    return st;
                }
                // SAFETY: appends string bytes.
                let st = unsafe { hbytes_put_rec(kbuf, si.p, si.len as usize, err) };
                if !st.is_ok() {
                    return st;
                }
            } else {
                // SAFETY: appends 8-byte integer key.
                let v = unsafe { *key.add(ki) };
                // SAFETY: writes 8 bytes into `kbuf`.
                let st = unsafe { hbytes_put_rec(kbuf, v.to_ne_bytes().as_ptr(), 8, err) };
                if !st.is_ok() {
                    return st;
                }
            }
        }
        // SAFETY: hashes wide key bytes.
        let gh =
            hash1(hash_bytes(unsafe { slice::from_raw_parts(kbuf.buf, kbuf.len) }) ^ key_nulls);
        let mut found = false;
        let mut out_slot = ptr::null_mut();
        // SAFETY: upserts wide key.
        let st = unsafe {
            sift_rs_ht_upsert_wide(
                ht,
                gh,
                kbuf.buf.cast(),
                kbuf.len as u32,
                key_nulls,
                false,
                &mut found,
                &mut out_slot,
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
        out_slot
    } else {
        let is_null = (key_nulls & 1) != 0;
        let x = if is_null {
            0
        } else {
            // SAFETY: reads `key[set.kidx[0]]`.
            unsafe { *key.add(set.kidx[0] as usize) }
        };
        let mut created = 0u32;
        // SAFETY: upserts single inline key.
        let st = unsafe {
            *gikey = CSiftInlineKey16 {
                u64s: [x as u64, u64::from(is_null)],
            };
            *ghash = hash1(x as u64);
            sift_rs_ht_upsert_batch(ht, ghash, gikey.cast(), 1, gslots, &mut created, err)
        };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: reads `g->slots[0]`.
        unsafe { *gslots }
    };
    // SAFETY: returns state block pointer.
    unsafe { *state_out = sift_ht_ext_ptr(ht, slot) };
    SiftStatus::Ok
}

#[inline]
fn bulk_bytes_calc(nkeys: usize, naggs: usize, n: u64) -> u64 {
    n.saturating_mul(
        (nkeys * size_of::<i64>() + size_of::<u64>() + naggs * size_of::<CAggAcc>()) as u64,
    )
}

/// Begins bulk record mode when eligible (`sift_agg_group_bulk_begin`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_bulk_begin(g_raw: *mut c_void, records: u64) -> bool {
    // SAFETY: caller guarantees `g_raw`, `g->spec`, and `g->set[0]` are valid.
    let (g, spec, set0_nk) = unsafe {
        let g = &mut *g_raw.cast::<CSiftAggGroup>();
        let spec = &*g.spec;
        let set0_nk = (*g.set).nk;
        (g, spec, set0_nk)
    };
    let nkeys = spec.nkeys;
    let naggs = spec.naggs;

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
        // SAFETY: `spec.key` covers `nkeys` entries.
        let cls = agg_class_of_oid(unsafe { (*spec.key.add(k)).typid });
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

/// Closes bulk record ingestion (`sift_agg_group_bulk_end`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_bulk_end(g_raw: *mut c_void) {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if !b.is_null() {
        // SAFETY: `b` is valid.
        unsafe { (*b).open = false };
    }
}

/// Returns bytes accounted to `g->bulk` (`group_bulk_bytes`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_bulk_bytes(g_raw: *const c_void) -> u64 {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b.is_null() {
        0
    } else {
        // SAFETY: `b` is valid.
        let br = unsafe { &*b };
        bulk_bytes_calc(br.nkeys, br.naggs, br.cap as u64)
    }
}

/// Frees `g->bulk` (`group_bulk_free`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_bulk_free(g_raw: *mut c_void) {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let b = g.bulk.cast::<RsAggBulk>();
    if !b.is_null() {
        // SAFETY: `b` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(b) });
        g.bulk = ptr::null_mut();
    }
}

/// Reserves one record slot in `g->bulk` if open, copying `key` and `nulls` and returning
/// writable `CAggAcc *` for C to merge (`sift_rs_group_bulk_alloc_slot`).
///
/// # Safety
/// `g_raw` and `key` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_bulk_alloc_slot(
    g_raw: *mut c_void,
    key: *const i64,
    key_nulls: u64,
) -> *mut CAggAcc {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &mut *b_ptr };
    if !b.open {
        return ptr::null_mut();
    }
    let idx = b.n;
    let kbase = idx * b.nkeys;
    // SAFETY: `key` covers `b.nkeys`.
    let kslice = unsafe { slice::from_raw_parts(key, b.nkeys) };
    b.key[kbase..kbase + b.nkeys].copy_from_slice(kslice);
    b.nulls[idx] = key_nulls;
    let abase = idx * b.naggs;
    for slot in &mut b.acc[abase..abase + b.naggs] {
        *slot = CAggAcc::default();
    }
    b.n += 1;
    // SAFETY: `abase < b.acc.len()`.
    unsafe { b.acc.as_mut_ptr().add(abase) }
}

/// Checks whether `group_bulk_settle` needs to flush `g->bulk` into set 0 (`sift_rs_group_bulk_needs_flush`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn sift_rs_group_bulk_needs_flush(g_raw: *const c_void) -> bool {
    // SAFETY: caller guarantees `g_raw` and `g->set[0]` are valid.
    let g = unsafe { &*g_raw.cast::<CSiftAggGroup>() };
    if g.bulk.is_null() {
        return false;
    }
    // SAFETY: `g.set` points to set 0.
    let set0 = unsafe { &*g.set };
    let cnt = if !set0.tlht.is_null() {
        // SAFETY: `set0.tlht` is non-null and valid.
        unsafe { (*set0.tlht).count }
    } else {
        u64::from(set0.ht.count)
    };
    let cmp_cnt = if set0.cmp.is_null() {
        0
    } else {
        // SAFETY: `set0.cmp` is non-null and valid.
        unsafe { (*set0.cmp).count }
    };
    cnt != 0 || cmp_cnt != 0 || g.spilled
}

/// Returns count and slice pointers of `g->bulk` for iteration/flush (`sift_rs_group_bulk_view`).
///
/// # Safety
/// `g_raw` and non-null outputs must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_bulk_view(
    g_raw: *const c_void,
    key_out: *mut *const i64,
    nulls_out: *mut *const u64,
    acc_out: *mut *const CAggAcc,
) -> u64 {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return 0;
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &*b_ptr };
    // SAFETY: outputs are writable when non-null.
    unsafe {
        if !key_out.is_null() {
            *key_out = b.key.as_ptr();
        }
        if !nulls_out.is_null() {
            *nulls_out = b.nulls.as_ptr();
        }
        if !acc_out.is_null() {
            *acc_out = b.acc.as_ptr();
        }
    }
    b.n as u64
}

/// Advances the `g->bulk` emit cursor by one record (`sift_rs_group_bulk_pop`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_group_bulk_pop(
    g_raw: *mut c_void,
    key_out: *mut *const i64,
    nulls_out: *mut u64,
    acc_out: *mut *const CAggAcc,
) -> bool {
    // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
    let b_ptr = unsafe { (*g_raw.cast::<CSiftAggGroup>()).bulk.cast::<RsAggBulk>() };
    if b_ptr.is_null() {
        return false;
    }
    // SAFETY: `b_ptr` is valid.
    let b = unsafe { &mut *b_ptr };
    if b.at == b.n {
        return false;
    }
    let idx = b.at;
    b.at += 1;
    // SAFETY: `idx < b.n`, outputs are writable.
    unsafe {
        *key_out = b.key.as_ptr().add(idx * b.nkeys);
        *nulls_out = b.nulls[idx];
        *acc_out = b.acc.as_ptr().add(idx * b.naggs);
    }
    true
}
