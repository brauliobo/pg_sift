//! Direct Rust implementations replacing `src/host_pg/agg_exec_shells.c` and
//! `sift_vexpr_eval` (`src/host_pg/agg_exec_shells_ext.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::BPCHAROID;
use sift_abi::{SIFT_CPU_AVX2, SIFT_SIMD_AVX2, SIFT_SIMD_SCALAR};
use sift_host::SiftError;

use crate::agg::exec::abi::vec::CSiftStrView;
use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT,
    CSiftTwoLevelHT, SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::agg::exec::distinct::dict_seen::{
    CSiftDictSrc, SiftRsDictSeen, sift_rs_dictseen_batch, sift_rs_dictseen_bytes,
    sift_rs_dictseen_count, sift_rs_dictseen_create, sift_rs_dictseen_drain, sift_rs_dictseen_drop,
    sift_rs_dictseen_exact, sift_rs_dictseen_next_emit, sift_rs_dictseen_part,
};
use crate::agg::exec::hash::dist::{
    sift_rs_dist_add, sift_rs_dist_add_bytes, sift_rs_dist_add_hashed, sift_rs_dist_merge,
    sift_rs_dist_new,
};
use crate::agg::exec::hash::rec::{
    CSiftRecFlushState, CSiftRecMergeAction, sift_rs_rec_distinct_count, sift_rs_rec_flush_next,
    sift_rs_rec_merge_distinct_finish, sift_rs_rec_merge_state_prep, sift_rs_rec_merge_step,
};
use crate::agg::exec::hash::table::{
    sift_ht_clear, sift_rs_ht_init_ex, sift_rs_ht_reserve, sift_rs_ht_reserve_batch,
    sift_rs_ht_set_simd, sift_rs_ht_shrink_to, sift_rs_ht_upsert, sift_rs_ht_upsert_batch,
    sift_rs_ht_upsert_str, sift_rs_ht_upsert_wide,
};
use crate::agg::exec::hash::twolevel::{
    sift_rs_tlht_convert, sift_rs_tlht_finish_evict_bucket, sift_rs_tlht_init,
    sift_rs_tlht_init_from_ht, sift_rs_tlht_plan_evict, sift_rs_tlht_upsert,
    sift_rs_tlht_upsert_batch,
};
use crate::c_host::sift_host_check_interrupts;
use crate::core_runtime::cpu_api::{CSiftCpu, sift_cpu_register};
use crate::guard::host_try;
use crate::r3_f2_pc_ffi::{opt_cstr_str, pg_rs_call};

use crate::agg::exec::{
    abi::core_args::{
        CB_COLL_INFO, CB_GSPILL_PUT, CB_INVOKE_DICTSEEN_EMIT, CB_REC_CB, SiftCoreBArgs, cb_core,
    },
    common::{CSiftOwnedHandle, alloc_owned_wrapper, free_owned_handle, pg_coll_det, pg_run_void},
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
            host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_create(
    cx: *mut c_void,
    cap_bytes: u64,
) -> *mut CSiftDictSeen {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let rs = sift_rs_dictseen_create(cap_bytes);
        out = alloc_owned_wrapper::<CSiftDictSeen, SiftRsDictSeen>(cx, rs, sift_rs_dictseen_drop)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_batch(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_part(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_exact(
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_drain(
    d: *mut CSiftDictSeen,
    emit: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        sift_rs_dictseen_drain((*d).rs);
        dictseen_flush_pending(d, emit, arg)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_count(d: *const CSiftDictSeen) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_dictseen_count((*d).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_bytes(d: *const CSiftDictSeen) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_dictseen_bytes((*d).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dictseen_free(d: *mut CSiftDictSeen) {
    // SAFETY: shared teardown.
    unsafe { free_owned_handle(d) };
}

// ============================================================================
// 2. SiftDistSet (`agg/ht/dist.h`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn sift_dist_new() -> *mut CSiftDistSet {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dist_new(&mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dist_add(s: *mut CSiftDistSet, v: u64) -> bool {
    let mut added = false;
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dist_add(s, v, &mut added, eb)) };
    added
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dist_add_hashed(
    s: *mut CSiftDistSet,
    hash: u64,
    bytes: *const c_void,
    len: u32,
) -> bool {
    let mut added = false;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dist_add_hashed(s, hash, bytes, len, &mut added, eb)
        });
    }
    added
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dist_add_bytes(
    s: *mut CSiftDistSet,
    bytes: *const c_void,
    len: u32,
) -> bool {
    let mut added = false;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_dist_add_bytes(s, bytes, len, &mut added, eb)
        });
    }
    added
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dist_merge(dst: *mut CSiftDistSet, src: *const CSiftDistSet) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dist_merge(dst, src, eb)) };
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
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ht_init_ex(ht, min_slots, wide_key, ext_stride, ext_dist_off, eb)
        });
    }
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_col_order_ok(typid: u32, collid: u32, total_order: bool) -> bool {
    if crate::agg::exec::common::agg_class_of_oid(typid) == SAGG_C_TEXT {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_init_str(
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
            let name = opt_cstr_str(a.p0.cast::<c_char>());
            return Err(SiftError::Unsupported {
                msg: format!("strings of collation \"{name}\" are not grouped by their bytes"),
                detail:
                    "The collation is not deterministic: strings of different bytes can be equal."
                        .into(),
                hint: "Group them in PostgreSQL, or with a deterministic collation.".into(),
            });
        }
        host_try(|e| sift_rs_ht_init_ex(ht, min_slots, true, ext_stride, ext_dist_off, e))?;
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
        host_try(|e| sift_rs_ht_shrink_to(ht, min_slots, e))
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_reserve(ht: *mut CSiftSaltedHT, n: u32) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ht_reserve(ht, n, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_reserve_batch(ht: *mut CSiftSaltedHT, n: u32) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if (*ht).lock_at != 0 && (*ht).count > (*ht).lock_at {
            return Err(SiftError::Invariant {
                msg: "a locked group table holds more groups than its lock".into(),
            });
        }
        host_try(|e| sift_rs_ht_reserve_batch(ht, n, e))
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
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ht_upsert(ht, hash, key, found, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_upsert_wide(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ht_upsert_wide(ht, hash, key, len, nulls, false, found, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_upsert_wide_lazy(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ht_upsert_wide(ht, hash, key, len, nulls, true, found, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_upsert_str(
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
        host_try(|e| sift_rs_ht_upsert_str(ht, v, found, &mut out, e))
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_upsert_batch(
    ht: *mut CSiftSaltedHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    out: *mut *mut CSiftAggSlot64,
) -> u32 {
    let mut created = 0u32;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_ht_upsert_batch(ht, hashes, keys, n, out, &mut created, eb)
        });
    }
    created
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
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tlht_init(tl, shape, min_slots, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_init_from_ht(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    src: *mut CSiftSaltedHT,
) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tlht_init_from_ht(tl, shape, src, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_convert(tl: *mut CSiftTwoLevelHT) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_tlht_convert(tl, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_upsert(
    tl: *mut CSiftTwoLevelHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tlht_upsert(tl, hash, key, found, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_upsert_batch(
    tl: *mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tlht_upsert_batch(tl, hashes, keys, n, slots, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tlht_evict_coldest(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut c_void,
    target_bytes: u64,
) -> u32 {
    let mut nb = 0u32;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut buckets = [0u32; SIFT_TWOLEVEL_BUCKETS];
        host_try(|e| sift_rs_tlht_plan_evict(tl, target_bytes, buckets.as_mut_ptr(), &mut nb, e))?;
        for &b in buckets.iter().take(nb as usize) {
            let mut a = SiftCoreBArgs {
                p0: sp,
                p1: (&raw mut (*tl).buckets[b as usize]).cast::<c_void>(),
                u0: u64::from(b),
                b0: true,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_GSPILL_PUT, &mut a)?;
            sift_rs_tlht_finish_evict_bucket(tl, b, true);
        }
        Ok(())
    });
    nb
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
                let mut a = SiftCoreBArgs {
                    p0: sp,
                    p1: (&raw mut t.single).cast::<c_void>(),
                    b0: false,
                    ..SiftCoreBArgs::default()
                };
                cb_core(CB_GSPILL_PUT, &mut a)?;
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
            if t.buckets[b].count > 0 {
                let mut a = SiftCoreBArgs {
                    p0: sp,
                    p1: (&raw mut t.buckets[b]).cast::<c_void>(),
                    u0: b as u64,
                    b0: true,
                    ..SiftCoreBArgs::default()
                };
                cb_core(CB_GSPILL_PUT, &mut a)?;
            }
            sift_rs_tlht_finish_evict_bucket(tl, b as u32, false);
        }
        Ok(())
    });
}

// ============================================================================
// 5. SiftRecMerge / SiftRecFlush (`agg/ht/rec.h`)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rec_flush_ht(
    ht: *const CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if !(*sh).flush.is_null() {
            let mut a = SiftCoreBArgs {
                p0: sh.cast_mut().cast::<c_void>(),
                p1: ht.cast_mut().cast::<c_void>(),
                p2: buf.cast::<c_void>(),
                p3: put.cast_mut(),
                p4: arg,
                u0: 1,
                ..SiftCoreBArgs::default()
            };
            return cb_core(CB_REC_CB, &mut a);
        }
        let mut st = CSiftRecFlushState {
            slot_idx: 0,
            in_dist: false,
            dist_pos: 0,
        };
        let mut hash = 0u64;
        let mut len = 0u32;
        let mut has_rec = false;
        let mut recs = 0u32;
        loop {
            host_try(|e| {
                sift_rs_rec_flush_next(ht, sh, buf, &mut st, &mut hash, &mut len, &mut has_rec, e)
            })?;
            if !has_rec {
                break;
            }
            recs = recs.wrapping_add(1);
            if (recs & 1023) == 0 {
                host_try(|e| sift_host_check_interrupts(e))?;
            }
            let mut a = SiftCoreBArgs {
                p0: put.cast_mut(),
                p1: arg,
                p2: (*buf).p.cast::<c_void>(),
                u0: 2,
                u1: hash,
                u2: u64::from(len),
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_REC_CB, &mut a)?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rec_distinct_count(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_rec_distinct_count(m, slot, count, eb)
        });
    }
}

unsafe fn rec_shape_invoke(
    kind: u64,
    m: *mut CSiftRecMerge,
    act: *mut CSiftRecMergeAction,
    rec: *const u8,
) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: m.cast::<c_void>(),
        p1: act.cast::<c_void>(),
        p2: rec.cast_mut().cast::<c_void>(),
        u0: kind,
        ..SiftCoreBArgs::default()
    };
    cb_core(CB_REC_CB, &mut a)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rec_merge_state(
    m: *mut CSiftRecMerge,
    rec: *const u8,
) -> *mut CSiftAggSlot64 {
    let mut slot = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut act = MaybeUninit::<CSiftRecMergeAction>::zeroed();
        host_try(|e| sift_rs_rec_merge_state_prep(m, rec, act.as_mut_ptr(), e))?;
        let mut act = act.assume_init();
        let sh = &*(*m).shape;
        if act.action == 2 && !sh.init.is_null() {
            rec_shape_invoke(3, m, &mut act, rec)?;
        }
        if (act.action == 2 || act.action == 3) && act.has_merge && !sh.merge.is_null() {
            rec_shape_invoke(4, m, &mut act, rec)?;
        }
        slot = act.slot;
        Ok(())
    });
    slot
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rec_merge(m: *mut CSiftRecMerge, rec: *const u8) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut act = MaybeUninit::<CSiftRecMergeAction>::zeroed();
        host_try(|e| sift_rs_rec_merge_step(m, rec, act.as_mut_ptr(), e))?;
        let mut act = act.assume_init();
        let sh = &*(*m).shape;
        if act.action == 1 {
            rec_shape_invoke(5, m, &mut act, rec)?;
        } else if act.action == 2 || act.action == 3 {
            if act.action == 2 && !sh.init.is_null() {
                rec_shape_invoke(3, m, &mut act, rec)?;
            }
            if act.has_merge && !sh.merge.is_null() {
                rec_shape_invoke(4, m, &mut act, rec)?;
            }
        } else if act.action == 4 {
            if !sh.init.is_null() {
                rec_shape_invoke(3, m, &mut act, rec)?;
            }
            host_try(|e| sift_rs_rec_merge_distinct_finish(m, act.slot, rec, e))?;
        }
        Ok(())
    });
}
