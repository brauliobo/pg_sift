use crate::dml::core_orch::F1TblRel;
use crate::dml::gscan_exec::GscanState;
use crate::table::col::api::SiftColSchema;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_table_f1::gcache_engine::{F1GroupCache, SIFT_TBL_FETCH_SCANS};
use std::collections::HashMap;
type PgGroupCache = F1GroupCache<NonNull<SiftColSchema>, NonNull<GscanState>>;
sift_pg_base::pg_backend_local! {
    static F1_GCACHES: RefCell<HashMap<usize, PgGroupCache>> = RefCell::new(HashMap::new());
}
pub(crate) fn with_gcache<R>(st: &F1TblRel, f: impl FnOnce(&mut PgGroupCache) -> R) -> R {
    let key = ptr::from_ref(st).addr();
    F1_GCACHES.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(key).or_default();
        f(entry)
    })
}
pub extern "C" fn sift_rs_f1_gcache_drop(st: *mut c_void) {
    if st.is_null() {
        return;
    }
    let key = st.addr();
    F1_GCACHES.with(|m| {
        m.borrow_mut().remove(&key);
    });
    crate::dml::mvcc::clear_chain_hops_for_st(key);
    crate::dml::aux_bulk::pls_cache_drop(key);
}
pub(crate) fn sift_rs_f1_gcache_schema_by_gen(st: &F1TblRel, gen_id: u64) -> Option<NonNull<SiftColSchema>> {
    with_gcache(st, |gc| gc.schema_by_gen(gen_id))
}
pub(crate) fn sift_rs_f1_gcache_schema_by_hash(st: &F1TblRel, hash: u64) -> Option<NonNull<SiftColSchema>> {
    with_gcache(st, |gc| gc.schema_by_hash(hash))
}
pub(crate) fn sift_rs_f1_gcache_schema_put(st: &F1TblRel, gen_id: u64, hash: u64, schema: NonNull<SiftColSchema>) {
    with_gcache(st, |gc| {
        gc.insert_schema(gen_id, hash, schema);
    });
}
pub(crate) fn sift_rs_f1_pwb_needs_page(st: &F1TblRel, gen_id: u64, page_idx: u32, nrows: u16, ncols: c_int) -> bool {
    with_gcache(st, |gc| gc.path_wbuf_needs_page(gen_id, page_idx as usize, nrows, ncols.max(0) as usize))
}
pub(crate) fn sift_rs_f1_pwb_finish_page(
    st: &F1TblRel,
    gen_id: u64,
    page_idx: u32,
    nrows: u16,
    ovf: &[bool],
    jnull: &[bool],
    ncols: c_int,
) {
    let _n = ncols.max(0) as usize;
    with_gcache(st, |gc| {
        gc.path_wbuf_finish_page(gen_id, page_idx as usize, nrows, ovf, jnull);
    });
}
pub(crate) fn sift_rs_f1_pwb_merge(st: &F1TblRel, gen_id: u64, wovf: &mut [bool], wjnull: &mut [bool], ncols: c_int) {
    let _n = ncols.max(0) as usize;
    with_gcache(st, |gc| {
        gc.path_wbuf_merge_into(gen_id, wovf, wjnull);
    });
}
pub(crate) fn sift_rs_f1_pwb_retain(st: &F1TblRel, live_gens: &[u64]) {
    with_gcache(st, |gc| gc.retain_path_wbuf(live_gens));
}
pub(crate) fn sift_rs_f1_fcache_valid(
    st: &F1TblRel,
    dir_version: u32,
    tx_xmin: u32,
    live_ver: impl FnOnce() -> u32,
) -> bool {
    with_gcache(st, |gc| gc.fetch_is_valid(dir_version, tx_xmin, live_ver))
}
pub(crate) fn sift_rs_f1_fcache_find(st: &F1TblRel, sb: u32) -> Option<NonNull<GscanState>> {
    with_gcache(st, |gc| gc.fetch_find_sb(sb))
}
pub(crate) fn sift_rs_f1_fcache_drain_all(st: &F1TblRel) -> Vec<NonNull<GscanState>> {
    with_gcache(st, |gc| gc.fetch_drain_all())
}
pub(crate) fn sift_rs_f1_fcache_slots(st: &F1TblRel) -> [Option<NonNull<GscanState>>; SIFT_TBL_FETCH_SCANS] {
    let mut out = [None; SIFT_TBL_FETCH_SCANS];
    with_gcache(st, |gc| {
        for (d, slot) in out.iter_mut().zip(&gc.fetch_slots) {
            *d = slot.map(|s| s.scan_ptr);
        }
    });
    out
}
pub(crate) fn sift_rs_f1_fcache_pick(
    st: &F1TblRel,
    bytes: &[u64; SIFT_TBL_FETCH_SCANS],
    budget: u64,
    begin: bool,
) -> c_int {
    with_gcache(st, |gc| match gc.fetch_pick_slot(bytes, budget, begin) {
        Ok(idx) => idx as i32,
        Err(victim) => -(victim as i32) - 1,
    })
}
pub(crate) fn sift_rs_f1_fcache_take(st: &F1TblRel, idx: c_int) -> Option<NonNull<GscanState>> {
    if idx < 0 {
        return None;
    }
    with_gcache(st, |gc| gc.fetch_take_slot(idx as usize))
}
pub(crate) fn sift_rs_f1_fcache_install(
    st: &F1TblRel,
    idx: c_int,
    scan: NonNull<GscanState>,
    sb: u32,
    dir_version: u32,
    tx_xmin: u32,
) {
    if idx < 0 {
        return;
    }
    with_gcache(st, |gc| {
        gc.fetch_install_slot(idx as usize, scan, sb, dir_version, tx_xmin);
    });
}
pub(crate) fn sift_rs_f1_fcache_push_dropped(st: &F1TblRel, scan: NonNull<GscanState>) {
    with_gcache(st, |gc| gc.push_dropped_scan(scan));
}
pub(crate) fn sift_rs_f1_fcache_sweep_dropped(
    st: &F1TblRel,
    all: bool,
    mut can_free: impl FnMut(NonNull<GscanState>) -> bool,
    mut free_cb: impl FnMut(NonNull<GscanState>),
) {
    let to_free = with_gcache(st, |gc| gc.sweep_dropped_scans(|ptr| all || can_free(ptr)));
    for ptr in to_free {
        free_cb(ptr);
    }
}
