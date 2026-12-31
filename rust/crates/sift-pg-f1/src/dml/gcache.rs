use crate::dml::core_orch::F1TblRel;
use crate::dml::gscan_exec::{GscanState, gscan_end_rs};
use crate::host::sift_cache_delete_context;
use crate::table::col::api::SiftColSchema;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_host::SiftError;
use sift_table_f1::gcache_engine::{F1GroupCache, SIFT_TBL_FETCH_SCANS};
use std::collections::HashMap;
/// A `SiftColSchema` allocated in `F1TblRel::cxt`, valid for the lifetime of its `F1TblRel`.
#[derive(Copy, Clone, Debug)]
struct CachedSchema(NonNull<SiftColSchema>);
/// A `GscanState` owned by the per-relation fetch cache (`F1GroupCache`).
#[derive(Copy, Clone, Debug)]
struct CachedGscan(NonNull<GscanState>);
impl CachedGscan {
    #[inline]
    unsafe fn as_ref(&self) -> &GscanState {
        // SAFETY: entry stays live in the fetch cache until dropped with `refs == 0`.
        unsafe { self.0.as_ref() }
    }
    #[inline]
    unsafe fn into_mut<'a>(mut self) -> &'a mut GscanState {
        // SAFETY: caller ties `'a` to `&'a F1TblRel` while this entry lives in its fetch cache.
        unsafe { self.0.as_mut() }
    }
}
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
fn drop_cached_gscan(st: &F1TblRel, g: CachedGscan) -> Result<(), SiftError> {
    // SAFETY: `g` was just removed from `st`'s fetch cache.
    if unsafe { g.as_ref().refs } > 0 {
        with_gcache(st, |gc| gc.push_dropped_scan(g));
    }
    // SAFETY: `g` is no longer in any fetch cache slot; `gscan_end_rs` deletes `cxt` only if `refs == 0`.
    unsafe { gscan_end_rs(g.0.as_ptr()) }
}
pub(crate) fn fcache_sweep_dropped(st: &F1TblRel, all: bool) {
    // SAFETY: dropped cache entries stay live until `refs == 0`, then deleting `cxt` frees them once.
    let to_free = with_gcache(st, |gc| gc.sweep_dropped_scans(|g| all || unsafe { g.as_ref().refs == 0 }));
    for g in to_free {
        unsafe { sift_cache_delete_context(g.as_ref().cxt) };
    }
}
pub(crate) fn fcache_drain_if_invalid(
    st: &F1TblRel,
    dir_version: u32,
    tx_xmin: u32,
    live_ver: impl FnOnce() -> u32,
) -> Result<(), SiftError> {
    let valid = with_gcache(st, |gc| gc.fetch_is_valid(dir_version, tx_xmin, live_ver));
    if !valid {
        let drained = with_gcache(st, F1GroupCache::fetch_drain_all);
        for g in drained {
            drop_cached_gscan(st, g)?;
        }
    }
    Ok(())
}
pub(crate) fn fcache_find<'a>(st: &'a F1TblRel, sb: u32) -> Option<&'a mut GscanState> {
    let entry = with_gcache(st, |gc| gc.fetch_find_sb(sb))?;
    // SAFETY: cached `GscanState` lives in `st`'s fetch cache for the borrow.
    Some(unsafe { entry.into_mut() })
}
pub(crate) fn fcache_fit(
    st: &F1TblRel,
    budget: u64,
    begin: bool,
    mut slot_bytes: impl FnMut(&GscanState) -> u64,
) -> Result<usize, SiftError> {
    loop {
        let bytes = with_gcache(st, |gc| {
            let mut out = [u64::MAX; SIFT_TBL_FETCH_SCANS];
            for (slot, dst) in gc.fetch_slots.iter().zip(&mut out) {
                if let Some(s) = slot {
                    // SAFETY: occupied fetch slots hold live `GscanState` entries.
                    *dst = slot_bytes(unsafe { s.scan_ptr.as_ref() });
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
/// Installs a newly opened `GscanState` (allocated in `st.cxt`) into fetch cache slot `idx`.
///
/// # Safety
/// `scan` must be a live `GscanState` owned by its own memory context and transferred to `st`'s fetch cache.
pub(crate) unsafe fn fcache_install<'a>(
    st: &'a F1TblRel,
    idx: usize,
    scan: *mut GscanState,
    sb: u32,
    dir_version: u32,
    tx_xmin: u32,
) -> Result<&'a mut GscanState, SiftError> {
    let entry = NonNull::new(scan).map(CachedGscan).ok_or_else(|| SiftError::invariant("null fetch GscanState"))?;
    with_gcache(st, |gc| {
        gc.fetch_install_slot(idx, entry, sb, dir_version, tx_xmin);
    });
    // SAFETY: `entry` was just installed into `st`'s fetch cache.
    Ok(unsafe { entry.into_mut() })
}
