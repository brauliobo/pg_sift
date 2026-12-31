use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostTableState;
use sift_table_f1::gcache_engine::{F1GroupCache, SIFT_TBL_FETCH_SCANS};
use std::collections::HashMap;
sift_pg_base::pg_backend_local! {
    static F1_GCACHES: RefCell<HashMap<usize, F1GroupCache>> = RefCell::new(HashMap::new());
}
pub(crate) fn with_gcache<R>(st: *const HostTableState, f: impl FnOnce(&mut F1GroupCache) -> R) -> R {
    F1_GCACHES.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(st.addr()).or_default();
        f(entry)
    })
}
pub extern "C" fn sift_rs_f1_gcache_drop(st: *mut c_void) {
    if st.is_null() {
        return;
    }
    let key = st as usize;
    F1_GCACHES.with(|m| {
        m.borrow_mut().remove(&key);
    });
    crate::dml::mvcc::clear_chain_hops_for_st(key);
    #[cfg(feature = "host-pg")]
    crate::dml::aux_bulk::pls_cache_drop(st);
}
pub fn sift_rs_f1_gcache_schema_by_gen(st: *const HostTableState, gen_id: u64) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    (with_gcache(st, |gc| gc.schema_by_gen(gen_id).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn sift_rs_f1_gcache_schema_by_hash(st: *const HostTableState, hash: u64) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    (with_gcache(st, |gc| gc.schema_by_hash(hash).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn sift_rs_f1_gcache_schema_put(
    st: *const HostTableState,
    gen_id: u64,
    hash: u64,
    schema: *mut sift_abi::handles::SiftColSchema,
) {
    if st.is_null() || schema.is_null() {
        return;
    }
    with_gcache(st, |gc| {
        gc.insert_schema(gen_id, hash, schema as usize);
    });
}
pub fn sift_rs_f1_pwb_needs_page(
    st: *const HostTableState,
    gen_id: u64,
    page_idx: u32,
    nrows: u16,
    ncols: c_int,
) -> bool {
    if st.is_null() {
        return true;
    }
    with_gcache(st, |gc| gc.path_wbuf_needs_page(gen_id, page_idx as usize, nrows, ncols.max(0) as usize))
}
pub fn sift_rs_f1_pwb_finish_page(
    st: *const HostTableState,
    gen_id: u64,
    page_idx: u32,
    nrows: u16,
    ovf: &[bool],
    jnull: &[bool],
    ncols: c_int,
) {
    if st.is_null() {
        return;
    }
    let _n = ncols.max(0) as usize;
    with_gcache(st, |gc| {
        gc.path_wbuf_finish_page(gen_id, page_idx as usize, nrows, ovf, jnull);
    });
}
pub fn sift_rs_f1_pwb_merge(
    st: *const HostTableState,
    gen_id: u64,
    wovf: &mut [bool],
    wjnull: &mut [bool],
    ncols: c_int,
) {
    if st.is_null() {
        return;
    }
    let _n = ncols.max(0) as usize;
    with_gcache(st, |gc| {
        gc.path_wbuf_merge_into(gen_id, wovf, wjnull);
    });
}
pub fn sift_rs_f1_pwb_retain(st: *const HostTableState, live_gens: &[u64]) {
    if st.is_null() {
        return;
    }
    with_gcache(st, |gc| gc.retain_path_wbuf(live_gens));
}
pub fn sift_rs_f1_fcache_valid(
    st: *const HostTableState,
    dir_version: u32,
    tx_xmin: u32,
    live_ver: impl FnOnce() -> u32,
) -> bool {
    if st.is_null() {
        return false;
    }
    with_gcache(st, |gc| gc.fetch_is_valid(dir_version, tx_xmin, live_ver))
}
pub fn sift_rs_f1_fcache_find(st: *const HostTableState, sb: u32) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    (with_gcache(st, |gc| gc.fetch_find_sb(sb).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn sift_rs_f1_fcache_drain_all(st: *const HostTableState) -> Vec<*mut c_void> {
    if st.is_null() {
        return Vec::new();
    }
    with_gcache(st, |gc| gc.fetch_drain_all().into_iter().map(|s| (s as *mut u8).cast()).collect())
}
pub fn sift_rs_f1_fcache_slots(st: *const HostTableState) -> [*mut c_void; SIFT_TBL_FETCH_SCANS] {
    let mut out = [ptr::null_mut(); SIFT_TBL_FETCH_SCANS];
    if st.is_null() {
        return out;
    }
    with_gcache(st, |gc| {
        for (d, slot) in out.iter_mut().zip(&gc.fetch_slots) {
            *d = slot.map_or(ptr::null_mut(), |s| (s.scan_ptr as *mut u8).cast());
        }
    });
    out
}
pub fn sift_rs_f1_fcache_pick(
    st: *const HostTableState,
    bytes: &[u64; SIFT_TBL_FETCH_SCANS],
    budget: u64,
    begin: bool,
) -> c_int {
    if st.is_null() {
        return 0;
    }
    with_gcache(st, |gc| match gc.fetch_pick_slot(bytes, budget, begin) {
        Ok(idx) => idx as i32,
        Err(victim) => -(victim as i32) - 1,
    })
}
pub fn sift_rs_f1_fcache_take(st: *const HostTableState, idx: c_int) -> *mut c_void {
    if st.is_null() || idx < 0 {
        return ptr::null_mut();
    }
    (with_gcache(st, |gc| gc.fetch_take_slot(idx as usize).map_or(ptr::null_mut(), |p| p as *mut u8))).cast()
}
pub fn sift_rs_f1_fcache_install(
    st: *const HostTableState,
    idx: c_int,
    scan: *mut sift_abi::HostIndexScan,
    sb: u32,
    dir_version: u32,
    tx_xmin: u32,
) {
    if st.is_null() || idx < 0 || scan.is_null() {
        return;
    }
    with_gcache(st, |gc| {
        gc.fetch_install_slot(idx as usize, scan as usize, sb, dir_version, tx_xmin);
    });
}
pub fn sift_rs_f1_fcache_push_dropped(st: *const HostTableState, scan: *mut sift_abi::HostIndexScan) {
    if st.is_null() || scan.is_null() {
        return;
    }
    with_gcache(st, |gc| gc.push_dropped_scan(scan as usize));
}
pub fn sift_rs_f1_fcache_sweep_dropped(
    st: *const HostTableState,
    all: bool,
    mut can_free: impl FnMut(*mut c_void) -> bool,
    mut free_cb: impl FnMut(*mut c_void),
) {
    if st.is_null() {
        return;
    }
    let to_free = with_gcache(st, |gc| gc.sweep_dropped_scans(|ptr| all || can_free((ptr as *mut u8).cast())));
    for ptr in to_free {
        free_cb((ptr as *mut u8).cast());
    }
}
