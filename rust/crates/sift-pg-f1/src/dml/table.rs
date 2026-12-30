#[cfg(feature = "host-pg")]
use core::cell::RefCell;
use core::mem::{offset_of, size_of};
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, HostTableState};
use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_table_f1::relcache::{F1RelCache, F1RelXactPlan};
use sift_table_f1::relcache::{find_page_rec_offset, vers_offmask_rank};
/// C-ABI `SiftTblVerPage` matching `src/table/f1/ffi.h` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblVerPage {
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub first: u32,
    pub _pad: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
}
const _: () = assert!(size_of::<CSiftTblVerPage>() == 88);
const _: () = assert!(offset_of!(CSiftTblVerPage, xmin) == 0);
const _: () = assert!(offset_of!(CSiftTblVerPage, cmin) == 8);
const _: () = assert!(offset_of!(CSiftTblVerPage, first) == 16);
const _: () = assert!(offset_of!(CSiftTblVerPage, offmask) == 24);
#[cfg(feature = "host-pg")]
#[derive(Default)]
struct F1HostRelCache {
    cache: F1RelCache<*mut HostTableState, *mut HostMemCtx>,
    drain: F1RelXactPlan<*mut HostTableState, *mut HostMemCtx>,
}
#[cfg(feature = "host-pg")]
sift_pg_base::pg_backend_local! {
    static F1_REL_CACHE: RefCell<F1HostRelCache> = RefCell::new(F1HostRelCache::default());
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_lookup(
    relid: u32,
    relnumber: u32,
    has_amcache: bool,
    tick: u64,
) -> Option<*mut HostTableState> {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .lookup_or_retire(relid, relnumber, has_amcache, tick)
    })
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_install(
    relid: u32,
    relnumber: u32,
    tick: u64,
    st: *mut HostTableState,
    cxt: *mut HostMemCtx,
) {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .install(relid, relnumber, tick, st, cxt);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_mark_invalid(relid: u32) {
    F1_REL_CACHE.with(|c| {
        let _ = c.borrow_mut().cache.mark_invalid(relid);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_xact_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let plan = h.cache.on_xact_end();
        h.drain.delete_cxts.extend(plan.delete_cxts);
        h.drain.keep_states.extend(plan.keep_states);
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_exit_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let cxts = h.cache.drain_all_on_exit();
        h.drain.delete_cxts.extend(cxts);
        h.drain.keep_states.clear();
    });
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_pop_delete() -> Option<*mut HostMemCtx> {
    F1_REL_CACHE.with(|c| c.borrow_mut().drain.delete_cxts.pop())
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_pop_keep() -> Option<*mut HostTableState> {
    F1_REL_CACHE.with(|c| c.borrow_mut().drain.keep_states.pop())
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_oldest() -> u64 {
    F1_REL_CACHE.with(|c| {
        c.borrow()
            .cache
            .oldest_evictable_tick(|t| crate::host::sift_cache_used_in_xact(t))
    })
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_evict() -> Option<*mut HostMemCtx> {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .evict_oldest(|t| crate::host::sift_cache_used_in_xact(t))
    })
}
pub unsafe fn sift_rs_f1_tbl_page_rec(
    page: *const u8,
    generation: u64,
    off: u32,
    rec_out: *mut *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if rec_out.is_null() {
                return Err(SiftError::invalid(
                    "sift_rs_f1_tbl_page_rec: rec_out must not be null",
                ));
            }
            *rec_out = ptr::null();
            if page.is_null() {
                return Ok(());
            }
            let pg = crate::guard::opt_slice(page, SIFT_RS_BLCKSZ);
            if let Some(byte_off) = find_page_rec_offset(pg, generation, off)? {
                *rec_out = page.add(byte_off);
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_f1_vers_rowver(
    vp: *const CSiftTblVerPage,
    off: u32,
    xmin_out: &mut u32,
    cmin_out: &mut u32,
) {
    unsafe {
        *xmin_out = 0;
        *cmin_out = 0;
        if vp.is_null() {
            return;
        }
        let v = &*vp;
        if v.xmin.is_null() || v.cmin.is_null() {
            return;
        }
        if let Some(idx) = vers_offmask_rank(&v.offmask, v.first, off) {
            *xmin_out = *v.xmin.add(idx);
            *cmin_out = *v.cmin.add(idx);
        }
    }
}
