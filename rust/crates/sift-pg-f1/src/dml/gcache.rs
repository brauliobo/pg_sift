use crate::dml::core_orch::F1TblRel;
use crate::dml::gscan_exec::{GscanState, ScanOwner};
use crate::host::sift_cache_delete_context;
use crate::table::col::api::SiftColSchema;
use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_host::SiftError;
use sift_table_f1::gcache_engine::{F1GroupCache, SIFT_TBL_FETCH_SCANS};
use std::collections::HashMap;
use std::rc::Rc;
/// A `SiftColSchema` allocated in `F1TblRel::cxt`, valid for the lifetime of its `F1TblRel`.
#[derive(Copy, Clone, Debug)]
struct CachedSchema(NonNull<SiftColSchema>);
/// A cached fetch scan, absent while a point fetch has it: see [`with_cached_scan`].
pub(crate) type CachedGscan = Rc<Cell<Option<ScanOwner>>>;
type PgGroupCache = F1GroupCache<CachedSchema, CachedGscan>;
sift_pg_base::pg_backend_local! {
    static F1_GCACHES: RefCell<HashMap<usize, PgGroupCache>> = RefCell::new(HashMap::new());
}
fn with_gcache<R>(st: &F1TblRel, f: impl FnOnce(&mut PgGroupCache) -> R) -> R {
    let key = ptr::from_ref(st).addr();
    F1_GCACHES.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(key).or_default();
        f(entry)
    })
}
pub(crate) fn gcache_ver_group(
    st: &F1TblRel,
    gen_id: u64,
) -> Option<std::rc::Rc<sift_table_f1::gcache_engine::F1VerGroup>> {
    with_gcache(st, |gc| gc.ver_group(gen_id).cloned())
}
pub(crate) fn gcache_insert_ver_group(
    st: &F1TblRel,
    group: sift_table_f1::gcache_engine::F1VerGroup,
) -> std::rc::Rc<sift_table_f1::gcache_engine::F1VerGroup> {
    with_gcache(st, |gc| gc.insert_ver_group(group))
}
pub(crate) fn gcache_retain_ver_groups(st: &F1TblRel, live: &[u64]) {
    with_gcache(st, |gc| gc.retain_ver_groups(live));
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
pub(crate) fn gcache_schema_by_gen<'a>(st: &'a F1TblRel, gen_id: u64) -> Option<&'a SiftColSchema> {
    let cached = with_gcache(st, |gc| gc.schema_by_gen(gen_id))?;
    // SAFETY: cached schemas are allocated in `st.cxt` and live as long as `st`.
    Some(unsafe { cached.0.as_ref() })
}
pub(crate) fn gcache_schema_by_hash<'a>(st: &'a F1TblRel, hash: u64) -> Option<&'a SiftColSchema> {
    let cached = with_gcache(st, |gc| gc.schema_by_hash(hash))?;
    // SAFETY: cached schemas are allocated in `st.cxt` and live as long as `st`.
    Some(unsafe { cached.0.as_ref() })
}
/// # Safety
/// The schema and its columns must be allocated in the table cache context.
pub(crate) unsafe fn gcache_schema_put(st: &F1TblRel, gen_id: u64, hash: u64, schema: &SiftColSchema) {
    with_gcache(st, |gc| {
        gc.insert_schema(gen_id, hash, CachedSchema(NonNull::from_ref(schema)));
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
/// Runs `f` on the scan of `entry`, which leaves the cache meanwhile, so that nothing of the cache is borrowed across a
/// read: the transaction abort that runs on top of a fetch that never returns (the process exits) leaves the scan alone.
pub(crate) fn with_cached_scan<R>(entry: &CachedGscan, f: impl FnOnce(&mut ScanOwner) -> R) -> Result<R, SiftError> {
    struct PutBack<'a>(&'a Cell<Option<ScanOwner>>, Option<ScanOwner>);
    impl Drop for PutBack<'_> {
        fn drop(&mut self) {
            self.0.set(self.1.take());
        }
    }
    let mut held = PutBack(entry, entry.take());
    held.1.as_mut().map(f).ok_or_else(|| SiftError::invariant("recursive point fetch"))
}
/// `f` of the scan of a cache entry, or `None` while a point fetch has it.
fn peek_scan<R>(entry: &CachedGscan, f: impl FnOnce(&GscanState<'_>) -> R) -> Option<R> {
    let scan = entry.take();
    let out = scan.as_ref().map(|owner| f(owner.get()));
    entry.set(scan);
    out
}
fn drop_cached_gscan(st: &F1TblRel, g: CachedGscan) -> Result<(), SiftError> {
    let owner = Rc::into_inner(g).and_then(Cell::into_inner);
    let owner = owner.ok_or_else(|| SiftError::invariant("fetch scan still in use"))?;
    if let Some(retired) = owner.end()? {
        with_gcache(st, |gc| gc.push_dropped_scan(Rc::new(Cell::new(Some(retired)))));
    }
    Ok(())
}
pub(crate) fn fcache_sweep_dropped(st: &F1TblRel, all: bool) {
    let to_free = with_gcache(st, |gc| gc.sweep_dropped_scans(|g| all || peek_scan(g, |s| s.refs == 0) == Some(true)));
    for cxt in to_free.iter().filter_map(|g| peek_scan(g, |s| s.context().as_ptr())) {
        // SAFETY: retired scans are unpinned or the transaction has released all slots.
        unsafe { sift_cache_delete_context(cxt) };
    }
}
pub(crate) fn fcache_drain_if_invalid(
    st: &F1TblRel,
    dir_version: u32,
    tx_xmin: u32,
    live_ver: impl FnOnce() -> u32,
) -> Result<(), SiftError> {
    let live = with_gcache(st, |gc| gc.fetch_wants_live_version(dir_version, tx_xmin)).then(live_ver);
    let valid = with_gcache(st, |gc| gc.fetch_is_valid(dir_version, tx_xmin, live));
    if !valid {
        let drained = with_gcache(st, F1GroupCache::fetch_drain_all);
        for g in drained {
            drop_cached_gscan(st, g)?;
        }
    }
    Ok(())
}
pub(crate) fn fcache_find(st: &F1TblRel, sb: u32) -> Option<CachedGscan> {
    with_gcache(st, |gc| gc.fetch_find_sb(sb))
}
pub(crate) fn fcache_fit(
    st: &F1TblRel,
    budget: u64,
    begin: bool,
    mut slot_bytes: impl FnMut(&GscanState<'_>) -> u64,
) -> Result<usize, SiftError> {
    loop {
        let bytes = with_gcache(st, |gc| {
            let mut out = [u64::MAX; SIFT_TBL_FETCH_SCANS];
            for (slot, dst) in gc.fetch_slots.iter().zip(&mut out) {
                if let Some(s) = slot {
                    *dst = peek_scan(&s.scan_ptr, &mut slot_bytes).unwrap_or(0);
                }
            }
            out
        });
        let pick = with_gcache(st, |gc| gc.fetch_pick_slot(&bytes, budget, begin));
        match pick {
            Ok(idx) => return Ok(idx),
            Err(victim) => {
                if let Some(g) = with_gcache(st, |gc| gc.fetch_take_slot(victim)) {
                    drop_cached_gscan(st, g)?;
                }
            }
        }
    }
}
pub(crate) fn fcache_evict_slot(st: &F1TblRel, idx: usize) -> Result<(), SiftError> {
    if let Some(prev) = with_gcache(st, |gc| gc.fetch_take_slot(idx)) {
        drop_cached_gscan(st, prev)?;
    }
    Ok(())
}
pub(crate) fn fcache_install(
    st: &F1TblRel,
    idx: usize,
    mut scan: ScanOwner,
    sb: u32,
    dir_version: u32,
    tx_xmin: u32,
) -> CachedGscan {
    scan.get_mut().cached = true;
    let entry = Rc::new(Cell::new(Some(scan)));
    with_gcache(st, |gc| gc.fetch_install_slot(idx, Rc::clone(&entry), sb, dir_version, tx_xmin));
    entry
}
