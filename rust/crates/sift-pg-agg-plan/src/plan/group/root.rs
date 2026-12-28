use crate::guard::{opt_slice, opt_slice_mut};
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use sift_agg_vexpr::agg_root::{
    BuiltinProcCache, BuiltinProcEntry, RollupMissTable, build_batch_sel_mask, mask_has_nan_overlap,
};
pub use sift_pg_agg_abi::core_periodic::CSiftAggBound;
use sift_vec::VEC_WORDS;
sift_pg_base::pg_backend_local! {
    static BUILTIN_PROC_CACHE: RefCell<BuiltinProcCache> = RefCell::new(BuiltinProcCache::new());
    static ROLLUP_MISS_TABLE: RefCell<RollupMissTable> = RefCell::new(RollupMissTable::new());
}
pub use sift_pg_base::guard::opt_cstr as cstr_opt;
pub fn builtin_cache_lookup(fid: u32, epoch: u64) -> Result<BuiltinProcEntry, usize> {
    BUILTIN_PROC_CACHE.with(|cell| cell.borrow().lookup(fid, epoch))
}
pub fn builtin_cache_store(slot_idx: usize, entry: BuiltinProcEntry) {
    BUILTIN_PROC_CACHE.with(|cell| {
        cell.borrow_mut().store(slot_idx, entry);
    });
}
pub unsafe fn sift_rs_mask_has_nan(nan: *const u64, mask: *const u64, n_raw: u16) -> bool {
    if nan.is_null() || mask.is_null() {
        return false;
    }
    let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
    let (ns, ms) = unsafe { (opt_slice(nan, nw), opt_slice(mask, nw)) };
    mask_has_nan_overlap(ns, ms, n_raw)
}
pub unsafe fn sift_rs_build_batch_sel_mask(
    src_mask: *const u64,
    n_raw: u16,
    dst_mask: *mut u64,
    all_active_out: *mut bool,
) -> u16 {
    unsafe {
        let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
        let (src_opt, dst_s) = (
            (!src_mask.is_null()).then(|| opt_slice(src_mask, nw)),
            opt_slice_mut(dst_mask, VEC_WORDS),
        );
        let mut buf = [0u64; VEC_WORDS];
        let (na, all_active) = build_batch_sel_mask(src_opt, n_raw, &mut buf);
        if dst_s.len() == VEC_WORDS {
            dst_s.copy_from_slice(&buf);
        }
        if let Some(a) = all_active_out.as_mut() {
            *a = all_active;
        }
        na
    }
}
pub unsafe fn sift_rs_stats_rollup_miss(
    rel: u32,
    slug: *const c_char,
    fixable: bool,
    scans: i64,
    units: i64,
) {
    let Some(s) = (unsafe { cstr_opt(slug) }) else {
        return;
    };
    ROLLUP_MISS_TABLE.with(|cell| {
        cell.borrow_mut()
            .record_rollup_miss(rel, s, fixable, scans, units);
    });
}
pub unsafe fn sift_rs_stats_rollup_needs_advice(rel: u32, slug: *const c_char) -> bool {
    let Some(s) = (unsafe { cstr_opt(slug) }) else {
        return false;
    };
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().needs_rollup_advice(rel, s))
}
pub unsafe fn sift_rs_stats_rollup_advice(
    rel: u32,
    slug: *const c_char,
    table: u32,
    advice: *const c_char,
) {
    unsafe {
        let (Some(s), Some(a)) = (cstr_opt(slug), cstr_opt(advice)) else {
            return;
        };
        ROLLUP_MISS_TABLE.with(|cell| {
            cell.borrow_mut().attach_rollup_advice(rel, s, table, a);
        });
    }
}
pub unsafe fn sift_rs_stats_index_advice(
    rel: u32,
    slug: *const c_char,
    units: i64,
    ddl: *const c_char,
) {
    unsafe {
        let (Some(s), Some(d)) = (cstr_opt(slug), cstr_opt(ddl)) else {
            return;
        };
        ROLLUP_MISS_TABLE.with(|cell| {
            cell.borrow_mut().record_index_advice(rel, s, units, d);
        });
    }
}
pub fn sift_rs_stats_misses_reset() {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().clear());
}
pub fn sift_rs_stats_misses_count() -> c_int {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().len() as i32)
}
pub unsafe fn sift_rs_stats_misses_sorted_order(order_out: *mut c_int, max_n: c_int) -> c_int {
    let cap = max_n.max(0) as usize;
    let dst = unsafe { opt_slice_mut(order_out, cap) };
    ROLLUP_MISS_TABLE.with(|cell| {
        let sorted = cell.borrow().sorted_indices();
        let n = sorted.len().min(dst.len());
        for i in 0..n {
            dst[i] = sorted[i] as i32;
        }
        n as i32
    })
}
fn copy_c_string(src: &str, dst: &mut [u8]) {
    if dst.is_empty() {
        return;
    }
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src.as_bytes()[..n]);
    dst[n] = 0;
}
#[inline]
unsafe fn write_opt<T>(ptr: *mut T, val: T) {
    if let Some(p) = unsafe { ptr.as_mut() } {
        *p = val;
    }
}
#[derive(Debug)]
pub struct SiftRsStatsMissGetArgs {
    pub idx: c_int,
    pub rel_out: *mut u32,
    pub table_out: *mut u32,
    pub fixable_out: *mut bool,
    pub index_only_out: *mut bool,
    pub scans_out: *mut i64,
    pub units_out: *mut i64,
    pub slug_buf: *mut c_char,
    pub slug_cap: usize,
    pub advice_buf: *mut c_char,
    pub advice_cap: usize,
}
pub unsafe fn sift_rs_stats_miss_get(
    SiftRsStatsMissGetArgs {
        idx,
        rel_out,
        table_out,
        fixable_out,
        index_only_out,
        scans_out,
        units_out,
        slug_buf,
        slug_cap,
        advice_buf,
        advice_cap,
    }: SiftRsStatsMissGetArgs,
) -> bool {
    if idx < 0 {
        return false;
    }
    ROLLUP_MISS_TABLE.with(|cell| {
        let tbl = cell.borrow();
        let Some(e) = tbl.get(idx as usize) else {
            return false;
        };
        unsafe {
            write_opt(rel_out, e.rel);
            write_opt(table_out, e.table);
            write_opt(fixable_out, e.fixable);
            write_opt(index_only_out, e.index_only);
            write_opt(scans_out, e.scans);
            write_opt(units_out, e.units);
            copy_c_string(&e.slug, opt_slice_mut(slug_buf.cast::<u8>(), slug_cap));
            copy_c_string(
                &e.advice,
                opt_slice_mut(advice_buf.cast::<u8>(), advice_cap),
            );
        }
        true
    })
}
