//! Direct Rust implementations replacing `src/host_pg/agg_exec_shells.c` and
//! `sift_vexpr_eval` (`src/host_pg/agg_exec_shells_ext.c`).

use core::ffi::{c_char, c_int, c_void};

use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::BPCHAROID;
use sift_abi::{SIFT_CPU_AVX2, SIFT_SIMD_AVX2, SIFT_SIMD_SCALAR};
use sift_host::SiftError;

use crate::abi::pg_leaves::c_try;
use crate::abi::pg_leaves::check_interrupts;
use crate::abi::vec::CSiftStrView;
use crate::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT,
    CSiftTwoLevelHT, SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::common::pg_run;
use crate::distinct::dict_seen::{
    CSiftDictSrc, SiftRsDictSeen, sift_rs_dictseen_batch, sift_rs_dictseen_bytes,
    sift_rs_dictseen_count, sift_rs_dictseen_create, sift_rs_dictseen_drain, sift_rs_dictseen_drop,
    sift_rs_dictseen_exact, sift_rs_dictseen_next_emit, sift_rs_dictseen_part,
};
use crate::hash::rec;
use crate::hash::table::{self, sift_ht_clear, sift_rs_ht_set_simd};
use crate::hash::twolevel::{plan_evict, sift_rs_tlht_finish_evict_bucket};
use crate::hash::{dist, twolevel};
use sift_pg_base::guard::cstr_or_empty;

use sift_pg_core::sys::runtime::cpu_api::CSiftCpu;
use sift_pg_core::sys::runtime::cpu_api::sift_cpu_register;

use crate::abi::core_args::{CB_COLL_INFO, CB_INVOKE_DICTSEEN_EMIT, SiftCoreBArgs, cb_core};
use crate::common::{
    CSiftOwnedHandle, alloc_owned_wrapper, free_owned_handle, pg_coll_det, pg_run_void,
};

// ============================================================================
// 1. DictSeen (`agg/dictseen.h`)
// ============================================================================

pub type CSiftDictSeen = CSiftOwnedHandle<SiftRsDictSeen>;

unsafe fn dictseen_flush_pending(
    d: *mut CSiftDictSeen,
    emit: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut bytes = ptr::null();
    let mut len = 0u32;
    let mut i = 0u32;
    // SAFETY: `d` is valid; `emit` runs inside `SIFT_HOST_TRY`.
    while unsafe { sift_rs_dictseen_next_emit((*d).rs, &mut bytes, &mut len) } {
        if (i & 4095) == 0 {
            check_interrupts()?;
        }
        i = i.wrapping_add(1);
        let mut a = SiftCoreBArgs {
            p0: emit.cast_mut(),
            p1: arg,
            p2: bytes.cast_mut().cast::<c_void>(),
            u0: u64::from(len),
            ..SiftCoreBArgs::default()
        };
        cb_core(CB_INVOKE_DICTSEEN_EMIT, &mut a)?;
    }
    Ok(())
}

pub unsafe fn sift_dictseen_create(cx: *mut c_void, cap_bytes: u64) -> *mut CSiftDictSeen {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let rs = sift_rs_dictseen_create(cap_bytes);
        out = alloc_owned_wrapper::<CSiftDictSeen, SiftRsDictSeen>(cx, rs, sift_rs_dictseen_drop)?;
        Ok(())
    });
    out
}

pub unsafe fn sift_dictseen_batch(
    d: *mut CSiftDictSeen,
    src: *const CSiftDictSrc,
    code: *const u32,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
    emit: *const c_void,
    arg: *mut c_void,
) -> bool {
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        ok = sift_rs_dictseen_batch((*d).rs, src, code, take, valid, n_raw);
        if ok {
            dictseen_flush_pending(d, emit, arg)?;
        }
        Ok(())
    });
    ok
}

pub unsafe fn sift_dictseen_part(
    d: *mut CSiftDictSeen,
    src: *const CSiftDictSrc,
    emit: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        sift_rs_dictseen_part((*d).rs, src);
        dictseen_flush_pending(d, emit, arg)
    });
}

pub unsafe fn sift_dictseen_exact(
    d: *mut CSiftDictSeen,
    emit: *const c_void,
    arg: *mut c_void,
    count: *mut u64,
) -> bool {
    let mut exact = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut cnt = 0u64;
        exact = sift_rs_dictseen_exact((*d).rs, &mut cnt);
        dictseen_flush_pending(d, emit, arg)?;
        *count = cnt;
        Ok(())
    });
    exact
}

pub unsafe fn sift_dictseen_drain(d: *mut CSiftDictSeen, emit: *const c_void, arg: *mut c_void) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        sift_rs_dictseen_drain((*d).rs);
        dictseen_flush_pending(d, emit, arg)
    });
}

pub unsafe fn sift_dictseen_count(d: *const CSiftDictSeen) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_dictseen_count((*d).rs) }
}

pub unsafe fn sift_dictseen_bytes(d: *const CSiftDictSeen) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_dictseen_bytes((*d).rs) }
}

pub unsafe fn sift_dictseen_free(d: *mut CSiftDictSeen) {
    // SAFETY: shared teardown.
    unsafe { free_owned_handle(d) };
}

// ============================================================================
// 2. SiftDistSet (`agg/ht/dist.h`)
// ============================================================================

pub fn sift_dist_new() -> *mut CSiftDistSet {
    // SAFETY: The backend has an active memory context.
    pg_run(ptr::null_mut(), || unsafe {
        dist::new_set(crate::abi::vec::sift_host_current_mcxt())
    })
}

pub unsafe fn sift_dist_add(s: *mut CSiftDistSet, v: u64) -> bool {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(false, || unsafe { dist::add(&mut *s, v) })
}

// ============================================================================
// 3. SiftSaltedHT (`agg/ht/ht.h`) & collation predicates
// ============================================================================

static HT_SIMD_INIT_DONE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn ht_rebind_cb(cpu: *const CSiftCpu) {
    // SAFETY: `cpu` is a valid `CSiftCpu` pointer.
    let c = unsafe { &*cpu };
    let use_simd = c.active > SIFT_SIMD_SCALAR as c_int;
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = c.active >= SIFT_SIMD_AVX2 as c_int && (c.flags & SIFT_CPU_AVX2) != 0;
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;
    sift_rs_ht_set_simd(use_simd, use_avx2);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ht_simd_init() {
    if HT_SIMD_INIT_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: registers static callback.
    unsafe { sift_cpu_register(ht_rebind_cb) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_init_ex(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    wide_key: bool,
    ext_stride: u32,
    ext_dist_off: u32,
) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { table::init(ht, min_slots, wide_key, ext_stride, ext_dist_off) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_init(ht: *mut CSiftSaltedHT, min_slots: u32) {
    // SAFETY: delegates to `sift_ht_init_ex`.
    unsafe { sift_ht_init_ex(ht, min_slots, false, 0, SIFT_HT_NO_EXT) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_text_bytes_equal(collid: u32) -> bool {
    if collid == 0 {
        return false;
    }
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        ok = pg_coll_det(collid)?;
        Ok(())
    });
    ok
}

pub extern "C" fn sift_agg_col_order_ok(typid: u32, collid: u32, total_order: bool) -> bool {
    if crate::common::agg_class_of_oid(typid) == SAGG_C_TEXT {
        if total_order {
            if collid == 0 {
                return false;
            }
            let mut ok = false;
            // SAFETY: runs under `pg_rs_call`.
            pg_run_void(|| {
                let mut a = SiftCoreBArgs {
                    u0: u64::from(collid),
                    u1: 1,
                    ..SiftCoreBArgs::default()
                };
                cb_core(CB_COLL_INFO, &mut a)?;
                ok = a.b0;
                Ok(())
            });
            ok
        } else {
            sift_text_bytes_equal(collid)
        }
    } else {
        collid == 0 && typid != BPCHAROID
    }
}

pub unsafe fn sift_ht_init_str(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    collid: u32,
    ext_stride: u32,
    ext_dist_off: u32,
) {
    // SAFETY: validates collation in Rust and raises identical PG Unsupported error if needed.
    pg_run_void(|| unsafe {
        let det = collid != 0 && pg_coll_det(collid)?;
        if !det {
            let mut a = SiftCoreBArgs {
                u0: u64::from(collid),
                u1: 2,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_COLL_INFO, &mut a)?;
            let name = cstr_or_empty(a.p0.cast::<c_char>());
            return Err(SiftError::Unsupported {
                msg: format!("strings of collation \"{name}\" are not grouped by their bytes"),
                detail:
                    "The collation is not deterministic: strings of different bytes can be equal."
                        .into(),
                hint: "Group them in PostgreSQL, or with a deterministic collation.".into(),
            });
        }
        table::init(ht, min_slots, true, ext_stride, ext_dist_off)?;
        (*ht).key_is_text = true;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_shrink_to(ht: *mut CSiftSaltedHT, min_slots: u32) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if (*ht).count != 0 {
            return Err(SiftError::Invariant {
                msg: "sift: a table shrinks only when it is cleared".into(),
            });
        }
        table::shrink_to(&mut *ht, min_slots)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_reserve(ht: *mut CSiftSaltedHT, n: u32) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { table::reserve(&mut *ht, n) });
}

pub unsafe fn sift_ht_reserve_batch(ht: *mut CSiftSaltedHT, n: u32) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if (*ht).lock_at != 0 && (*ht).count > (*ht).lock_at {
            return Err(SiftError::Invariant {
                msg: "a locked group table holds more groups than its lock".into(),
            });
        }
        table::reserve_batch(&mut *ht, n)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_presize(ht: *mut CSiftSaltedHT, n: u32) {
    // SAFETY: delegates to `sift_ht_reserve`.
    unsafe { sift_ht_reserve(ht, n) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_upsert(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_inline(ht, hash, key, found, &mut out)?;
        Ok(out)
    })
}

pub unsafe fn sift_ht_upsert_wide(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_wide(ht, hash, key.cast(), len, nulls, false, found, &mut out)?;
        Ok(out)
    })
}

pub unsafe fn sift_ht_upsert_wide_lazy(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_wide(ht, hash, key.cast(), len, nulls, true, found, &mut out)?;
        Ok(out)
    })
}

pub unsafe fn sift_ht_upsert_str(
    ht: *mut CSiftSaltedHT,
    v: *const CSiftStrView,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if !(*ht).key_is_text {
            return Err(SiftError::Invariant {
                msg: "sift: sift_ht_upsert_str on a table not made by sift_ht_init_str".into(),
            });
        }
        table::upsert_str(&mut *ht, &*v, found, &mut out)
    });
    out
}

pub unsafe fn sift_ht_upsert_batch(
    ht: *mut CSiftSaltedHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    out: *mut *mut CSiftAggSlot64,
) -> u32 {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(0, || unsafe {
        let t = &mut *ht;
        let before = t.count;
        table::upsert_batch(t, hashes, keys, n, out)?;
        Ok(t.count - before)
    })
}

// ============================================================================
// 4. SiftTwoLevelHT (`agg/ht/twolevel.h`)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_init(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    min_slots: u32,
) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { twolevel::init(tl, shape, min_slots) });
}

pub unsafe fn sift_tlht_init_from_ht(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    src: *mut CSiftSaltedHT,
) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { twolevel::init_from_ht(tl, shape, src) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_convert(tl: *mut CSiftTwoLevelHT) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { twolevel::convert(&mut *tl) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_upsert(
    tl: *mut CSiftTwoLevelHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        twolevel::upsert(&mut *tl, hash, key, found, &mut out)?;
        Ok(out)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_upsert_batch(
    tl: *mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
) {
    // SAFETY: The caller supplies live table storage and valid arguments for this operation.
    pg_run_void(|| unsafe { twolevel::upsert_batch(&mut *tl, hashes, keys, n, slots) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_evict_coldest(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut c_void,
    target_bytes: u64,
) -> u32 {
    crate::common::pg_run(0, || unsafe {
        let mut buckets = [0u32; SIFT_TWOLEVEL_BUCKETS];
        let count = plan_evict(&mut *tl, target_bytes, &mut buckets)?;
        for &b in &buckets[..count] {
            spill_bucket(tl, sp, b, true)?;
        }
        Ok(count as u32)
    })
}

unsafe fn spill_bucket(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut c_void,
    b: u32,
    eviction: bool,
) -> Result<(), SiftError> {
    unsafe {
        let bucket = &raw mut (*tl).buckets[b as usize];
        if (*bucket).count > 0 {
            c_try(|| crate::host::sift_gspill_put_bucket_ht(sp, b, bucket.cast()))?;
        }
        sift_rs_tlht_finish_evict_bucket(tl, b, eviction);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_flush_to_spill(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut c_void,
    only_spilled: bool,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let t = &mut *tl;
        if !t.two_level {
            if !only_spilled && t.single.count > 0 {
                c_try(|| crate::host::sift_gspill_put_ht(sp, (&raw mut t.single).cast()))?;
                sift_ht_clear(&raw mut t.single);
                t.count = 0;
            }
            return Ok(());
        }
        for b in 0..SIFT_TWOLEVEL_BUCKETS {
            if !t.bucket_init[b] {
                continue;
            }
            let spilled = ((t.spilled_mask[b >> 6] >> (b & 63)) & 1) != 0;
            if only_spilled && !spilled {
                continue;
            }
            spill_bucket(t, sp, b as u32, false)?;
        }
        Ok(())
    });
}

// ============================================================================
// 5. SiftRecMerge / SiftRecFlush (`agg/ht/rec.h`)
// ============================================================================

pub unsafe fn sift_rec_flush_ht(
    ht: *const CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: *const c_void,
    arg: *mut c_void,
) {
    pg_run_void(|| unsafe { rec::flush(ht, sh, buf, put, arg) });
}

pub unsafe fn sift_rec_distinct_count(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe { rec::set_distinct_count(&*m, slot, count) });
}

pub unsafe fn sift_rec_merge_state(m: *mut CSiftRecMerge, rec: *const u8) -> *mut CSiftAggSlot64 {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        rec::merge_state(&mut *m, rec)
    })
}

pub unsafe fn sift_rec_merge(m: *mut CSiftRecMerge, rec: *const u8) {
    pg_run_void(|| unsafe { rec::merge(m, rec) });
}
