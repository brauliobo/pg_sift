use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftSaltedHT, CSiftStrView, CSiftTwoLevelHT,
    SIFT_HT_NO_EXT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::common::{pg_coll_det, pg_run, pg_run_void};
use crate::hash::dist::DistSet;
use crate::hash::rec;
use crate::hash::table::{self, sift_ht_clear, sift_rs_ht_set_simd};
use crate::hash::twolevel;
use crate::hash::twolevel::{plan_evict, sift_rs_tlht_finish_evict_bucket};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::SIFT_SIMD_SCALAR;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::handles::SiftGroupSpill;
use sift_abi::pg::BPCHAROID;
#[cfg(target_arch = "x86_64")]
use sift_abi::{SIFT_CPU_AVX2, SIFT_SIMD_AVX2};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::runtime::cpu_api::{CSiftCpu, sift_cpu_register};
crate::pg_safe_fns! {
    pub sift_dist_new() -> *mut DistSet => {
    pg_run(ptr::null_mut(), || DistSet::create({ McxtRef::from_raw(ptr::null_mut()) }))
};
}
pub fn sift_dist_add(s: &mut DistSet, v: u64) -> bool {
    pg_run(false, || s.add(v))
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
    pg_run_void(|| table::init(unsafe { &mut *ht }, min_slots, wide_key, ext_stride, ext_dist_off));
}
pub extern "C" fn sift_ht_init(ht: Option<&mut CSiftSaltedHT>, min_slots: u32) {
    if let Some(ht) = ht {
        pg_run_void(|| table::init(ht, min_slots, false, 0, SIFT_HT_NO_EXT));
    }
}
/// Whether texts are equal under a collation only when their bytes are.
pub fn equal_by_bytes(collid: u32) -> Result<bool, SiftError> {
    Ok(collid != 0 && pg_coll_det(collid)?)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_text_bytes_equal(collid: u32) -> bool {
    pg_run(false, || equal_by_bytes(collid))
}
/// Whether the bytes of a value give its equality or, for `total_order`, its order.
pub fn col_order_ok(typid: u32, collid: u32, total_order: bool) -> Result<bool, SiftError> {
    if crate::common::agg_class_of_oid(typid) != SAGG_C_TEXT {
        return Ok(collid == 0 && typid != BPCHAROID);
    }
    if collid == 0 || !total_order {
        return equal_by_bytes(collid);
    }
    Ok(crate::pipe::callbacks::coll_is_c(collid))
}
pub fn sift_agg_col_order_ok(typid: u32, collid: u32, total_order: bool) -> bool {
    pg_run(false, || col_order_ok(typid, collid, total_order))
}
pub fn sift_ht_init_str(ht: &mut CSiftSaltedHT, min_slots: u32, collid: u32, ext_stride: u32, ext_dist_off: u32) {
    pg_run_void(|| {
        let det = collid != 0 && pg_coll_det(collid)?;
        if !det {
            let name = crate::pipe::callbacks::coll_name(collid)?.unwrap_or_default();
            return Err(SiftError::unsupported(
                format!("strings of collation \"{name}\" are not grouped by their bytes"),
                "Group them in PostgreSQL, or with a deterministic collation.",
            )
            .with_detail("The collation is not deterministic: strings of different bytes can be equal."));
        }
        table::init(ht, min_slots, true, ext_stride, ext_dist_off)?;
        ht.set_key_is_text();
        Ok(())
    });
}
pub unsafe extern "C" fn sift_ht_shrink_to(ht: *mut CSiftSaltedHT, min_slots: u32) {
    pg_run_void(|| unsafe {
        if (*ht).count() != 0 {
            return Err(SiftError::invariant("sift: a table shrinks only when it is cleared"));
        }
        table::shrink_to(&mut *ht, min_slots)
    });
}
pub extern "C" fn sift_ht_reserve(ht: Option<&mut CSiftSaltedHT>, n: u32) {
    if let Some(ht) = ht {
        pg_run_void(|| table::reserve(ht, n));
    }
}
pub fn sift_ht_reserve_batch(ht: &mut CSiftSaltedHT, n: u32) {
    pg_run_void(|| {
        if ht.lock_at() != 0 && ht.count() > ht.lock_at() {
            return Err(SiftError::invariant("a locked group table holds more groups than its lock"));
        }
        table::reserve_batch(ht, n)
    });
}
pub unsafe extern "C" fn sift_ht_presize(ht: *mut CSiftSaltedHT, n: u32) {
    sift_ht_reserve(unsafe { ht.as_mut() }, n);
}
pub unsafe extern "C" fn sift_ht_upsert(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || unsafe {
        let (out, f) = table::upsert_inline(&mut *ht, hash, &*key)?;
        *found = f;
        Ok(out)
    })
}
macro_rules! ht_upsert_wide_ffi {
    ($ht:expr, $hash:expr, $key:expr, $len:expr, $nulls:expr, $found:expr, $lazy:expr) => {
        pg_run(ptr::null_mut(), || unsafe {
            let (out, f) = table::upsert_wide($ht, $hash, $key, $len, $nulls, $lazy)?;
            *$found = f;
            Ok(out)
        })
    };
}
pub unsafe fn sift_ht_upsert_wide(
    ht: &mut CSiftSaltedHT,
    hash: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    ht_upsert_wide_ffi!(ht, hash, key, len, nulls, found, false)
}
pub unsafe fn sift_ht_upsert_wide_lazy(
    ht: &mut CSiftSaltedHT,
    hash: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    found: *mut bool,
) -> *mut CSiftAggSlot64 {
    ht_upsert_wide_ffi!(ht, hash, key, len, nulls, found, true)
}
pub fn sift_ht_upsert_str(ht: &mut CSiftSaltedHT, v: &CSiftStrView, found: &mut bool) -> *mut CSiftAggSlot64 {
    pg_run(ptr::null_mut(), || {
        if !ht.key_is_text() {
            return Err(SiftError::invariant("sift: sift_ht_upsert_str on a table not made by sift_ht_init_str"));
        }
        let (out, f) = table::upsert_str(ht, v)?;
        *found = f;
        Ok(out)
    })
}
pub unsafe fn sift_ht_upsert_batch(
    ht: &mut CSiftSaltedHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    out: *mut *mut CSiftAggSlot64,
) -> u32 {
    pg_run(0, || unsafe {
        let before = ht.count();
        table::upsert_batch(ht, hashes, keys, n, out)?;
        Ok(ht.count() - before)
    })
}
pub extern "C" fn sift_tlht_init(tl: Option<&mut CSiftTwoLevelHT>, shape: Option<&CSiftRadixShape>, min_slots: u32) {
    if let (Some(tl), Some(shape)) = (tl, shape) {
        pg_run_void(|| twolevel::init(tl, shape, min_slots));
    }
}
pub unsafe fn sift_tlht_init_from_ht(tl: *mut CSiftTwoLevelHT, shape: *const CSiftRadixShape, src: &mut CSiftSaltedHT) {
    pg_run_void(|| unsafe { twolevel::init_from_ht(&mut *tl, &*shape, src) });
}
pub extern "C" fn sift_tlht_convert(tl: Option<&mut CSiftTwoLevelHT>) {
    if let Some(tl) = tl {
        pg_run_void(|| twolevel::convert(tl));
    }
}
pub extern "C" fn sift_tlht_upsert(
    tl: Option<&mut CSiftTwoLevelHT>,
    hash: u64,
    key: Option<&[u64; 2]>,
    found: Option<&mut bool>,
) -> *mut CSiftAggSlot64 {
    let (Some(tl), Some(key), Some(found)) = (tl, key, found) else { return ptr::null_mut() };
    pg_run(ptr::null_mut(), || {
        let mut out = ptr::null_mut();
        twolevel::upsert(tl, hash, key, found, &mut out)?;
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
        let sp_ref = PgRef::from_raw(sp).ok_or_else(|| SiftError::invariant("missing spill handle"))?;
        let mut buckets = [0u32; SIFT_TWOLEVEL_BUCKETS];
        let count = plan_evict(&mut *tl, target_bytes, &mut buckets)?;
        let t = &mut *tl;
        for &b in &buckets[..count] {
            spill_bucket(t, sp_ref, b, true)?;
        }
        Ok(count as u32)
    })
}
crate::pg_safe_fns! {
    spill_bucket(
    tl: &mut CSiftTwoLevelHT,
    sp: PgRef<'_, SiftGroupSpill>,
    b: u32,
    eviction: bool,
) -> Result<(), SiftError> => {
    {
        let bucket = &raw mut tl.buckets[b as usize];
        if (*bucket).count() > 0 {
            c_try(|| crate::host::sift_gspill_put_bucket_ht(&mut *sp.as_ptr(), b, &*bucket))?;
        }
        sift_rs_tlht_finish_evict_bucket(tl, b, eviction);
    }
    Ok(())
};
}
pub unsafe extern "C" fn sift_tlht_flush_to_spill(
    tl: *mut CSiftTwoLevelHT,
    sp: *mut SiftGroupSpill,
    only_spilled: bool,
) {
    pg_run_void(|| unsafe {
        let sp_ref = PgRef::from_raw(sp).ok_or_else(|| SiftError::invariant("missing spill handle"))?;
        let t = &mut *tl;
        if !t.two_level {
            if !only_spilled && t.single.count() > 0 {
                c_try(|| crate::host::sift_gspill_put_ht(sp_ref.as_ptr(), &raw mut t.single))?;
                sift_ht_clear(&mut t.single);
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
            spill_bucket(t, sp_ref, b as u32, false)?;
        }
        Ok(())
    });
}
pub unsafe fn sift_rec_flush_ht(
    ht: &CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: *const c_void,
    arg: *mut c_void,
) {
    pg_run_void(|| unsafe { rec::flush(ht, sh, buf, put, arg) });
}
pub unsafe fn sift_rec_distinct_count(m: *mut CSiftRecMerge, slot: *mut CSiftAggSlot64, count: u64) {
    pg_run_void(|| unsafe { rec::set_distinct_count(&*m, slot, count) });
}
pub unsafe fn sift_rec_merge_state(m: *mut CSiftRecMerge, rec: *const u8) -> *mut CSiftAggSlot64 {
    crate::common::pg_run(ptr::null_mut(), || unsafe { rec::merge_state(&mut *m, rec) })
}
pub unsafe fn sift_rec_merge(m: *mut CSiftRecMerge, rec: *const u8) {
    pg_run_void(|| unsafe { rec::merge(m, rec) });
}
