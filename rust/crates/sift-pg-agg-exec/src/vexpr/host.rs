use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::{c_try, check_interrupts};
use crate::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT,
    CSiftStrView, CSiftTwoLevelHT, SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::common::{
    CSiftOwnedHandle, alloc_owned_wrapper, free_owned_handle, pg_coll_det, pg_run, pg_run_void,
};
use crate::distinct::dict_seen::{
    CSiftDictSrc, SiftRsDictSeen, sift_rs_dictseen_batch, sift_rs_dictseen_bytes,
    sift_rs_dictseen_count, sift_rs_dictseen_create, sift_rs_dictseen_drain, sift_rs_dictseen_drop,
    sift_rs_dictseen_exact, sift_rs_dictseen_next_emit, sift_rs_dictseen_part,
};
use crate::hash::rec;
use crate::hash::table::{self, sift_ht_clear, sift_rs_ht_set_simd};
use crate::hash::twolevel::{plan_evict, sift_rs_tlht_finish_evict_bucket};
use crate::hash::{dist, twolevel};
use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::SIFT_SIMD_SCALAR;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::handles::SiftGroupSpill;
use sift_abi::pg::BPCHAROID;
#[cfg(target_arch = "x86_64")]
use sift_abi::{SIFT_CPU_AVX2, SIFT_SIMD_AVX2};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_core::sys::runtime::cpu_api::{CSiftCpu, sift_cpu_register};
pub type CSiftDictSeen = CSiftOwnedHandle<SiftRsDictSeen>;
unsafe fn dictseen_flush_pending(
    d: &mut CSiftDictSeen,
    emit: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let (mut bytes, mut len, mut i) = (ptr::null(), 0u32, 0u32);
    while unsafe { sift_rs_dictseen_next_emit(d.rs, &mut bytes, &mut len) } {
        if (i & 4095) == 0 {
            check_interrupts()?;
        }
        i = i.wrapping_add(1);
        let mut a = SiftCoreBArgs {
            p0: emit.cast_mut(),
            p1: arg,
            p2: bytes.cast_mut().cast(),
            u0: u64::from(len),
            ..SiftCoreBArgs::default()
        };
        crate::pipe::callbacks::invoke_dictseen_emit(&mut a)?;
    }
    Ok(())
}
pub unsafe fn sift_dictseen_create(
    cx: *mut sift_abi::HostMemCtx,
    cap_bytes: u64,
) -> *mut CSiftDictSeen {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let rs = sift_rs_dictseen_create(cap_bytes);
        out = alloc_owned_wrapper::<CSiftDictSeen, SiftRsDictSeen>(
            cx.cast(),
            rs,
            sift_rs_dictseen_drop,
        )?;
        Ok(())
    });
    out
}
#[derive(Debug)]
pub struct SiftDictseenBatchArgs {
    pub d: *mut CSiftDictSeen,
    pub src: *const CSiftDictSrc,
    pub code: *const u32,
    pub take: *const u64,
    pub valid: *const u64,
    pub n_raw: u16,
    pub emit: *const c_void,
    pub arg: *mut c_void,
}
pub unsafe fn sift_dictseen_batch(
    SiftDictseenBatchArgs {
        d,
        src,
        code,
        take,
        valid,
        n_raw,
        emit,
        arg,
    }: SiftDictseenBatchArgs,
) -> bool {
    let mut ok = false;
    pg_run_void(|| unsafe {
        ok = sift_rs_dictseen_batch((*d).rs, src, code, take, valid, n_raw);
        if ok {
            dictseen_flush_pending(&mut *(d), emit, arg)?;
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
    pg_run_void(|| unsafe {
        sift_rs_dictseen_part((*d).rs, src);
        dictseen_flush_pending(&mut *(d), emit, arg)
    });
}
pub unsafe fn sift_dictseen_exact(
    d: *mut CSiftDictSeen,
    emit: *const c_void,
    arg: *mut c_void,
    count: &mut u64,
) -> bool {
    let mut exact = false;
    pg_run_void(|| unsafe {
        let mut cnt = 0u64;
        exact = sift_rs_dictseen_exact((*d).rs, &mut cnt);
        dictseen_flush_pending(&mut *(d), emit, arg)?;
        *count = cnt;
        Ok(())
    });
    exact
}
pub unsafe fn sift_dictseen_drain(d: *mut CSiftDictSeen, emit: *const c_void, arg: *mut c_void) {
    pg_run_void(|| unsafe {
        sift_rs_dictseen_drain((*d).rs);
        dictseen_flush_pending(&mut *(d), emit, arg)
    });
}
pub unsafe fn sift_dictseen_count(d: *const CSiftDictSeen) -> u64 {
    unsafe { sift_rs_dictseen_count((*d).rs) }
}
pub unsafe fn sift_dictseen_bytes(d: *const CSiftDictSeen) -> u64 {
    unsafe { sift_rs_dictseen_bytes((*d).rs) }
}
pub unsafe fn sift_dictseen_free(d: *mut CSiftDictSeen) {
    unsafe { free_owned_handle(d) };
}
pub fn sift_dist_new() -> *mut CSiftDistSet {
    pg_run(ptr::null_mut(), || unsafe {
        dist::new_set(crate::abi::vec::sift_host_current_mcxt())
    })
}
pub unsafe fn sift_dist_add(s: *mut CSiftDistSet, v: u64) -> bool {
    pg_run(false, || unsafe { dist::add(&mut *s, v) })
}
static HT_SIMD_INIT_DONE: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn ht_rebind_cb(cpu: *const CSiftCpu) {
    let c = unsafe { &*cpu };
    let use_simd = c.active > SIFT_SIMD_SCALAR as i32;
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = c.active >= SIFT_SIMD_AVX2 as i32 && (c.flags & SIFT_CPU_AVX2) != 0;
    #[cfg(not(target_arch = "x86_64"))]
    let use_avx2 = false;
    sift_rs_ht_set_simd(use_simd, use_avx2);
}
pub extern "C" fn sift_ht_simd_init() {
    if HT_SIMD_INIT_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe { sift_cpu_register(ht_rebind_cb) };
}
pub unsafe extern "C" fn sift_ht_init_ex(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    wide_key: bool,
    ext_stride: u32,
    ext_dist_off: u32,
) {
    pg_run_void(|| unsafe { table::init(ht, min_slots, wide_key, ext_stride, ext_dist_off) });
}
pub unsafe extern "C" fn sift_ht_init(ht: *mut CSiftSaltedHT, min_slots: u32) {
    unsafe { sift_ht_init_ex(ht, min_slots, false, 0, SIFT_HT_NO_EXT) };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_text_bytes_equal(collid: u32) -> bool {
    if collid == 0 {
        return false;
    }
    let mut ok = false;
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
            pg_run_void(|| {
                let mut a = SiftCoreBArgs {
                    u0: u64::from(collid),
                    u1: 1,
                    ..SiftCoreBArgs::default()
                };
                crate::pipe::callbacks::coll_info(&mut a)?;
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
    ht: &mut CSiftSaltedHT,
    min_slots: u32,
    collid: u32,
    ext_stride: u32,
    ext_dist_off: u32,
) {
    pg_run_void(|| unsafe {
        let det = collid != 0 && pg_coll_det(collid)?;
        if !det {
            let mut a = SiftCoreBArgs {
                u0: u64::from(collid),
                u1: 2,
                ..SiftCoreBArgs::default()
            };
            crate::pipe::callbacks::coll_info(&mut a)?;
            let name = cstr_or_empty(a.p0.cast::<c_char>());
            return Err(SiftError::unsupported(
                format!("strings of collation \"{name}\" are not grouped by their bytes"),
                "Group them in PostgreSQL, or with a deterministic collation.",
            )
            .with_detail(
                "The collation is not deterministic: strings of different bytes can be equal.",
            ));
        }
        table::init(ht, min_slots, true, ext_stride, ext_dist_off)?;
        (*ht).key_is_text = true;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_ht_shrink_to(ht: *mut CSiftSaltedHT, min_slots: u32) {
    pg_run_void(|| unsafe {
        if (*ht).count != 0 {
            return Err(SiftError::invariant(
                "sift: a table shrinks only when it is cleared",
            ));
        }
        table::shrink_to(&mut *ht, min_slots)
    });
}
pub unsafe extern "C" fn sift_ht_reserve(ht: *mut CSiftSaltedHT, n: u32) {
    pg_run_void(|| unsafe { table::reserve(&mut *ht, n) });
}
pub unsafe fn sift_ht_reserve_batch(ht: *mut CSiftSaltedHT, n: u32) {
    pg_run_void(|| unsafe {
        if (*ht).lock_at != 0 && (*ht).count > (*ht).lock_at {
            return Err(SiftError::invariant(
                "a locked group table holds more groups than its lock",
            ));
        }
        table::reserve_batch(&mut *ht, n)
    });
}
pub unsafe extern "C" fn sift_ht_presize(ht: *mut CSiftSaltedHT, n: u32) {
    unsafe { sift_ht_reserve(ht, n) };
}
pub unsafe extern "C" fn sift_ht_upsert(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_inline(ht, hash, key, found, &mut out)?;
        Ok(out)
    })
}
pub unsafe fn sift_ht_upsert_wide(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_wide(table::UpsertWideArgs {
            ht,
            hash,
            key: key.cast(),
            len,
            nulls,
            lazy: false,
            found,
            out: &mut out,
        })?;
        Ok(out)
    })
}
pub unsafe fn sift_ht_upsert_wide_lazy(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        table::upsert_wide(table::UpsertWideArgs {
            ht,
            hash,
            key: key.cast(),
            len,
            nulls,
            lazy: true,
            found,
            out: &mut out,
        })?;
        Ok(out)
    })
}
pub unsafe fn sift_ht_upsert_str(
    ht: *mut CSiftSaltedHT,
    v: *const CSiftStrView,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        if !(*ht).key_is_text {
            return Err(SiftError::invariant(
                "sift: sift_ht_upsert_str on a table not made by sift_ht_init_str",
            ));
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
    pg_run(0, || unsafe {
        let t = &mut *ht;
        let before = t.count;
        table::upsert_batch(t, hashes, keys, n, out)?;
        Ok(t.count - before)
    })
}
pub unsafe extern "C" fn sift_tlht_init(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    min_slots: u32,
) {
    pg_run_void(|| unsafe { twolevel::init(tl, shape, min_slots) });
}
pub unsafe fn sift_tlht_init_from_ht(
    tl: *mut CSiftTwoLevelHT,
    shape: *const CSiftRadixShape,
    src: *mut CSiftSaltedHT,
) {
    pg_run_void(|| unsafe { twolevel::init_from_ht(tl, shape, src) });
}
pub unsafe extern "C" fn sift_tlht_convert(tl: *mut CSiftTwoLevelHT) {
    pg_run_void(|| unsafe { twolevel::convert(&mut *tl) });
}
pub unsafe extern "C" fn sift_tlht_upsert(
    tl: *mut CSiftTwoLevelHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || unsafe {
        let mut out = ptr::null_mut();
        twolevel::upsert(&mut *tl, hash, key, found, &mut out)?;
        Ok(out)
    })
}
pub unsafe extern "C" fn sift_tlht_upsert_batch(
    tl: *mut CSiftTwoLevelHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    slots: *mut *mut CSiftAggSlot64,
) {
    pg_run_void(|| unsafe { twolevel::upsert_batch(&mut *tl, hashes, keys, n, slots) });
}
pub unsafe extern "C" fn sift_tlht_evict_coldest(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut SiftGroupSpill,
    target_bytes: u64,
) -> u32 {
    crate::common::pg_run(0, || unsafe {
        let mut buckets = [0u32; SIFT_TWOLEVEL_BUCKETS];
        let count = plan_evict(&mut *tl, target_bytes, &mut buckets)?;
        for &b in &buckets[..count] {
            spill_bucket(tl, sp.cast(), b, true)?;
        }
        Ok(count as u32)
    })
}
unsafe fn spill_bucket(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut sift_abi::handles::SiftAggSpec,
    b: u32,
    eviction: bool,
) -> Result<(), SiftError> {
    unsafe {
        let bucket = &raw mut (*tl).buckets[b as usize];
        if (*bucket).count > 0 {
            c_try(|| crate::host::sift_gspill_put_bucket_ht(sp.cast(), b, bucket))?;
        }
        sift_rs_tlht_finish_evict_bucket(&mut *tl, b, eviction);
    }
    Ok(())
}
pub unsafe extern "C" fn sift_tlht_flush_to_spill(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut SiftGroupSpill,
    only_spilled: bool,
) {
    pg_run_void(|| unsafe {
        let t = &mut *tl;
        if !t.two_level {
            if !only_spilled && t.single.count > 0 {
                c_try(|| crate::host::sift_gspill_put_ht(sp, &raw mut t.single))?;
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
            spill_bucket(t, sp.cast(), b as u32, false)?;
        }
        Ok(())
    });
}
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
