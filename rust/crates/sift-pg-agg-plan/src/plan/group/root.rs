use crate::guard::opt_slice_mut;
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use sift_agg_vexpr::agg_root::{BuiltinProcCache, BuiltinProcEntry, RollupMissTable};
pub use sift_agg_vexpr::agg_root::{build_batch_sel_mask, mask_has_nan_overlap as sift_rs_mask_has_nan};
pub use sift_pg_agg_abi::core_periodic::CSiftAggBound;
pub use sift_vec::VEC_WORDS;
sift_pg_base::pg_backend_local! {
    static BUILTIN_PROC_CACHE: RefCell<BuiltinProcCache> = RefCell::new(BuiltinProcCache::new());
    static ROLLUP_MISS_TABLE: RefCell<RollupMissTable> = RefCell::new(RollupMissTable::new());
}
pub use sift_pg_base::guard::opt_cstr as cstr_opt;
pub fn builtin_cache_store(slot_idx: usize, entry: BuiltinProcEntry) {
    BUILTIN_PROC_CACHE.with(|cell| {
        cell.borrow_mut().store(slot_idx, entry);
    });
}
pub fn sift_rs_stats_rollup_miss(rel: u32, slug: &str, fixable: bool, scans: i64, units: i64) {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().record_rollup_miss(rel, slug, fixable, scans, units));
}
pub fn sift_rs_stats_rollup_needs_advice(rel: u32, slug: &str) -> bool {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().needs_rollup_advice(rel, slug))
}
pub fn sift_rs_stats_rollup_advice(rel: u32, slug: &str, table: u32, advice: &str) {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().attach_rollup_advice(rel, slug, table, advice));
}
pub fn sift_rs_stats_index_advice(rel: u32, slug: &str, units: i64, ddl: &str) {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().record_index_advice(rel, slug, units, ddl));
}
pub fn sift_rs_stats_misses_reset() {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().clear());
}
pub fn sift_rs_stats_misses_sorted_order(dst: &mut [c_int]) -> c_int {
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
            sift_pg_base::guard::write_opt(rel_out, e.rel);
            sift_pg_base::guard::write_opt(table_out, e.table);
            sift_pg_base::guard::write_opt(fixable_out, e.fixable);
            sift_pg_base::guard::write_opt(index_only_out, e.index_only);
            sift_pg_base::guard::write_opt(scans_out, e.scans);
            sift_pg_base::guard::write_opt(units_out, e.units);
            copy_c_string(&e.slug, opt_slice_mut(slug_buf.cast::<u8>(), slug_cap));
            copy_c_string(&e.advice, opt_slice_mut(advice_buf.cast::<u8>(), advice_cap));
        }
        true
    })
}
pub fn builtin_cache_lookup(fid: u32, epoch: u64) -> Result<BuiltinProcEntry, usize> {
    BUILTIN_PROC_CACHE.with(|cell| cell.borrow().lookup(fid, epoch))
}
pub fn sift_rs_stats_misses_count() -> c_int {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().len() as i32)
}
