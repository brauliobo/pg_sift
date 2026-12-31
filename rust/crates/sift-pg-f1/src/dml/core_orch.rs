//! The states of the open tables of Format 1 in this backend.
use crate::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PREPARE};
use crate::dml::c_prims::{dir_off, mcxt_delete, mcxt_reg_cb, ptr_at, rel_off, wr_at};
use crate::dml::common::REL_TGT_BLK;
use crate::dml::gcache::sift_rs_f1_gcache_drop;
use crate::dml::gscan_exec::fetch_trim_rs;
use crate::dml::table::{
    sift_rs_f1_relcache_evict, sift_rs_f1_relcache_exit_begin, sift_rs_f1_relcache_install, sift_rs_f1_relcache_lookup,
    sift_rs_f1_relcache_oldest, sift_rs_f1_relcache_pop_delete, sift_rs_f1_relcache_pop_keep,
    sift_rs_f1_relcache_xact_begin,
};
use crate::host::{
    sift_cache_delete_context, sift_cache_register, sift_cache_tick, sift_shm_register_before_exit, sift_xact_callback,
};
use crate::store::host::rel_name_string;
use crate::table::am::opts::f1_opts_load_rs;
use crate::table::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, pg_alloc_in, raise_pg_err, tbl_pg_val};
use crate::table::f2::leaf_fast::table_cache;
use crate::table::f2::pg as host;
use crate::tomb::runtime::sift_tomb_xact_end;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, HostTableState};
use sift_host::SiftError;
const REL_TOMB_SPILL: usize = 72;
const STATE_BYTES: usize = 544;
unsafe extern "C" {
    static sift_f1_tbl_cache_kind: c_void;
}
static TBL_CACHE_REG: AtomicBool = AtomicBool::new(false);
fn drain_f1_delete_queue() {
    while let Some(p) = sift_rs_f1_relcache_pop_delete() {
        drop(mcxt_delete(p));
    }
}
pub(crate) unsafe extern "C" fn sift_f1_tbl_cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if ev != XACT_EVENT_COMMIT && ev != XACT_EVENT_ABORT && ev != XACT_EVENT_PREPARE {
        return;
    }
    sift_rs_f1_relcache_xact_begin();
    drain_f1_delete_queue();
    while let Some(st) = sift_rs_f1_relcache_pop_keep() {
        // SAFETY: the cache gives out live states only.
        drop(unsafe { end_transaction(st) });
    }
}
pub(crate) extern "C" fn sift_f1_tbl_cache_exit_cb(_code: c_int, _arg: usize) {
    sift_rs_f1_relcache_exit_begin();
    drain_f1_delete_queue();
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_f1_relcache_oldest()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_f1_tbl_cache_evict_cb(_ctx: *mut c_void) -> bool {
    let Some(cxt) = sift_rs_f1_relcache_evict() else {
        return false;
    };
    unsafe { sift_cache_delete_context(cxt) };
    true
}
/// # Safety
/// `st` is a live state.
unsafe fn end_transaction(st: *mut HostTableState) -> Result<(), SiftError> {
    fetch_trim_rs(st)?;
    // SAFETY: the state has its tombstone log at this offset.
    unsafe { sift_tomb_xact_end(ptr_at(st.cast(), rel_off::TOMB).cast()) };
    Ok(())
}
fn register_callbacks() {
    if TBL_CACHE_REG.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the callbacks and the kind live as long as the library.
    unsafe {
        sift_xact_callback(Some(sift_f1_tbl_cache_xact_cb), ptr::null_mut());
        sift_shm_register_before_exit(sift_f1_tbl_cache_exit_cb, 0);
        sift_cache_register((&raw const sift_f1_tbl_cache_kind).cast());
    }
}
fn new_state(relid: u32, relnumber: u32) -> Result<(*mut HostTableState, *mut HostMemCtx), SiftError> {
    let cxt = host::cache_context()?;
    let st = pg_alloc_in(cxt.cast(), STATE_BYTES, true)?;
    mcxt_reg_cb(cxt.cast(), sift_rs_f1_gcache_drop, st.cast())?;
    let dir = pg_alloc_in(cxt.cast(), dir_off::SEGS, true)?;
    // SAFETY: the state is new, zeroed and large enough for all its fields.
    unsafe {
        wr_at::<u32>(st, rel_off::RELID, relid);
        wr_at::<u32>(st, rel_off::RELNUMBER, relnumber);
        wr_at(st, rel_off::CXT, cxt);
        wr_at::<u32>(st, REL_TGT_BLK, INVALID_BLOCK_NUMBER);
        wr_at(st, rel_off::DIR, dir);
        host::tomb_init(ptr_at(st, rel_off::TOMB).cast(), cxt, ptr_at(st, rel_off::DIR).cast())?;
        wr_at::<bool>(st, REL_TOMB_SPILL, true);
        wr_at(st, rel_off::OPTS, f1_opts_load_rs(relid, cxt.cast())?);
    }
    Ok((st.cast(), cxt))
}
pub(super) fn tbl_rel_impl(rel: *mut HostRel) -> Result<*mut c_void, SiftError> {
    let table = table_cache(rel)?;
    if table.is_f1 == 0 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!(
                "sift_table \"{}\" is a table of Format {}.0, which this function does not read",
                rel_name_string(rel),
                table.id
            ),
            Some("The function reads the segments of a sift_table of Format 1."),
            Some("sift.parts, sift.space and sift.check describe a table of any format."),
        ));
    }
    register_callbacks();
    let tick = sift_cache_tick();
    let (relid, relnumber) = (table.id as u32, table.number as u32);
    if let Some(st) = sift_rs_f1_relcache_lookup(relid, relnumber, table.cached != 0, tick) {
        return Ok(st.cast());
    }
    let (st, cxt) = new_state(relid, relnumber)?;
    sift_rs_f1_relcache_install(relid, relnumber, tick, st, cxt);
    Ok(st.cast())
}
pub unsafe fn sift_tbl_rel(rel: *mut HostRel) -> *mut c_void {
    unsafe { tbl_pg_val(rel, || tbl_rel_impl(rel)) }
}
