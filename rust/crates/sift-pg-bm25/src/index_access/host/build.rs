use crate::index_access::guarded_call;
pub(crate) use crate::index_access::host::scan::*;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, HostWriteTarget, SiftErrBuf, SiftStatus};
pub use sift_bm25::build_abi_types::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aRangesInfo, Bm25aScanStats, Bm25aSharedInfo,
};
use sift_host::SiftError;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_blob_max: c_int;
    #[cfg(feature = "testing")]
    static sift_test_dict_max: c_int;
    pub(crate) fn bm25a_build_table_scan_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        info: *mut sift_abi::PgIndexInfo,
        shared: *mut c_void,
        progress: bool,
        cb: unsafe extern "C" fn(*mut c_void, u32, u16, *mut u64, *mut bool, bool),
        cb_ctx: *mut c_void,
        reltuples_out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
/* ---- Build leaves (bm25a_leaf_build) ---- */
pub(crate) fn bm25a_build_heap_reltuples(heap: &HostRel) -> f64 {
    // SAFETY: `heap` is a live `Relation`.
    unsafe {
        f64::from(sift_pg_base::sys::pg_pg_class_tuples(sift_pg_base::sys::pg_relation_class(heap.as_ptr().cast())))
    }
}
pub(crate) fn bm25a_build_index_info_par_workers(info: &sift_abi::PgIndexInfo) -> c_int {
    // SAFETY: `info` is a live `IndexInfo`.
    unsafe { sift_pg_base::sys::pg_iinfo_parallel_workers(info.as_ptr().cast()) }
}
pub(crate) fn bm25a_build_index_info_concurrent(info: &sift_abi::PgIndexInfo) -> bool {
    // SAFETY: `info` is a live `IndexInfo`.
    unsafe { info.as_ptr().byte_add(sift_pg_base::sys::pg_layout().index_concurrent).cast::<bool>().read() }
}
pub(crate) fn bm25a_build_progress_mem(scan_bytes: usize, budget: usize, spills: u64) {
    crate::bm25::sift_progress_build_mem(scan_bytes as u64, budget as u64, spills);
}
pub(crate) unsafe fn bm25a_build_key_space(index: &HostRel) -> usize {
    // SAFETY: `index` is a live index `Relation` with valid `rd_index` and `rd_att`.
    unsafe {
        let rel = index.as_ptr().cast::<sift_pg_base::sys::RelationData>();
        let nkey = sift_pg_base::sys::pg_pg_index_nkeyatts(sift_pg_base::sys::pg_relation_index(rel));
        let desc = sift_pg_base::sys::pg_relation_desc(rel);
        for i in 0..(nkey.max(0) as usize) {
            let attr = sift_pg_base::sys::pg_tupdesc_full_attr(desc, i);
            let mut typmod = 0i32;
            let ty = sift_pg_sys::pg::getBaseTypeAndTypmod(sift_pg_base::sys::pg_att_type(attr), &raw mut typmod);
            if ty == 3802 {
                return 256 * 1024;
            }
        }
        12 * 8192
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_build_wt_finish_try(wt: &HostWriteTarget) -> Result<(), SiftError> {
    guarded_call(|| unsafe { crate::bm25::sift_wt_finish(wt.as_ptr()) })
}
pub(crate) fn bm25a_build_result_alloc_try(heap_tuples: f64, index_tuples: f64) -> Result<*mut c_void, SiftError> {
    // SAFETY: `IndexBuildResult` is `{ double heap_tuples; double index_tuples; }`.
    guarded_call(|| unsafe {
        let p = crate::pg::server::MemoryContextAllocZero(crate::pg::mcxt_current(), 16).cast::<[f64; 2]>();
        p.write([heap_tuples, index_tuples]);
        p.cast()
    })
}
pub(crate) fn bm25a_build_merge_limits(
    budget: usize,
    f21: bool,
    df_out: &mut u64,
    blob_out: &mut u64,
    dict_out: &mut u64,
    fanin_out: &mut c_int,
) {
    let default_cap = if f21 { 256u64 << 30 } else { u64::from(u32::MAX) };
    #[cfg(feature = "testing")]
    let (blob_cap, dict_cap) = unsafe {
        (
            if sift_test_blob_max > 0 { sift_test_blob_max as u64 } else { default_cap },
            if sift_test_dict_max > 0 { sift_test_dict_max as u64 } else { default_cap },
        )
    };
    #[cfg(not(feature = "testing"))]
    let (blob_cap, dict_cap) = (default_cap, default_cap);
    *df_out = crate::runs::entry::sift_seg_postings(budget);
    *blob_out = blob_cap;
    *dict_out = dict_cap;
    *fanin_out = crate::runs::sift_merge_fanin(budget);
}
pub(crate) use crate::bm25::sift_par_divisor as bm25a_build_par_divisor;
