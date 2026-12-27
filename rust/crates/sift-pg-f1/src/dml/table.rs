#[cfg(feature = "host-pg")]
use crate::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "host-pg")]
use core::cell::RefCell;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_table_f1::relcache::{
    F1AutoDefragTickInput, F1AutoDefragWatermark, F1RelCache, F1RelXactPlan, eval_auto_defrag_tick,
    match_wbuf_gens, plan_append_rec, plan_overflow_write,
};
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
    cache: F1RelCache<usize, usize>,
    drain: F1RelXactPlan<usize, usize>,
}
#[cfg(feature = "host-pg")]
thread_local! {
    static F1_REL_CACHE: RefCell<F1HostRelCache> = RefCell::new(F1HostRelCache::default());
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_lookup(
    relid: u32,
    relnumber: u32,
    has_amcache: bool,
    tick: u64,
    st_out: *mut *mut c_void,
) -> bool {
    unsafe {
        if st_out.is_null() {
            return false;
        }
        let found = F1_REL_CACHE.with(|c| {
            c.borrow_mut()
                .cache
                .lookup_or_retire(relid, relnumber, has_amcache, tick)
        });
        match found {
            Some(addr) => {
                *st_out = addr as *mut c_void;
                true
            }
            None => {
                *st_out = ptr::null_mut();
                false
            }
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_install(
    relid: u32,
    relnumber: u32,
    tick: u64,
    st: *mut c_void,
    cxt: *mut sift_abi::HostMemCtx,
) {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .install(relid, relnumber, tick, st as usize, cxt as usize);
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
#[inline]
unsafe fn write_opt_ptr(next: Option<usize>, out: *mut *mut c_void) -> bool {
    if out.is_null() {
        return false;
    }
    match next {
        Some(addr) => {
            unsafe { *out = addr as *mut c_void };
            true
        }
        None => false,
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_pop_delete(cxt_out: &mut *mut c_void) -> bool {
    let next = F1_REL_CACHE.with(|c| c.borrow_mut().drain.delete_cxts.pop());
    unsafe { write_opt_ptr(next, cxt_out) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_pop_keep(st_out: &mut *mut c_void) -> bool {
    let next = F1_REL_CACHE.with(|c| c.borrow_mut().drain.keep_states.pop());
    unsafe { write_opt_ptr(next, st_out) }
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_oldest(
    used_in_xact: Option<unsafe extern "C" fn(u64) -> bool>,
) -> u64 {
    let Some(pred) = used_in_xact else {
        return u64::MAX;
    };
    F1_REL_CACHE.with(|c| {
        c.borrow()
            .cache
            .oldest_evictable_tick(|t| unsafe { pred(t) })
    })
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_evict(
    used_in_xact: Option<unsafe extern "C" fn(u64) -> bool>,
    cxt_out: *mut *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe {
        if cxt_out.is_null() {
            return false;
        }
        let Some(pred) = used_in_xact else {
            return false;
        };
        let evicted = F1_REL_CACHE.with(|c| c.borrow_mut().cache.evict_oldest(|t| pred(t)));
        match evicted {
            Some(addr) => {
                *cxt_out = addr as *mut sift_abi::HostMemCtx;
                true
            }
            None => false,
        }
    }
}
pub unsafe fn sift_rs_f1_tbl_page_rec(
    page: *const u8,
    generation: u64,
    off: u32,
    rec_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if rec_out.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_f1_tbl_page_rec: rec_out must not be null".to_owned(),
                });
            }
            *rec_out = ptr::null();
            if page.is_null() {
                return Ok(());
            }
            let pg = slice::from_raw_parts(page, SIFT_RS_BLCKSZ);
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
    xmin_out: *mut u32,
    cmin_out: *mut u32,
) {
    unsafe {
        if xmin_out.is_null() || cmin_out.is_null() {
            return;
        }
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_match_wbuf_gens(
    old_gens: *const u64,
    nold: usize,
    new_gens: *const u64,
    nnew: usize,
    match_out: *mut i32,
) {
    let (old_s, new_s, out_s) = unsafe {
        (
            opt_slice(old_gens, nold),
            opt_slice(new_gens, nnew),
            opt_slice_mut(match_out, nnew),
        )
    };
    if out_s.len() < new_s.len() {
        return;
    }
    let matched = match_wbuf_gens(old_s, new_s);
    out_s[..matched.len()].copy_from_slice(&matched);
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_plan_overflow(
    tuple_len: u32,
    ovf_payload: u32,
    wbuf_vcap: u32,
    npg_out: &mut u32,
    wide_out: &mut bool,
) {
    let plan = plan_overflow_write(tuple_len, ovf_payload.max(1), wbuf_vcap);
    *npg_out = plan.npg;
    *wide_out = plan.wide;
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_plan_append_rec(
    tuple_len: u32,
    token: u32,
    flags_out: &mut u16,
    inline_len_out: &mut u16,
    need_out: &mut usize,
) {
    let plan = plan_append_rec(tuple_len, token);
    *flags_out = plan.flags;
    *inline_len_out = plan.inline_len;
    *need_out = plan.need;
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_auto_defrag_eval(
    wm_tombs: &mut u64,
    wm_free: &mut i64,
    wm_vblock: &mut u64,
    next_vblock: u64,
    entries: u64,
    tombs: u64,
    scans: u64,
    nblocks: u32,
    free_blocks: i64,
    free_pct: i32,
    tomb_pressure: bool,
    dead_over: bool,
    space_worth: bool,
) -> bool {
    let prev = F1AutoDefragWatermark {
        defrag_tombs: *wm_tombs,
        defrag_scans: 0,
        defrag_free: *wm_free,
        defrag_vblock: *wm_vblock,
    };
    let out = eval_auto_defrag_tick(
        prev,
        F1AutoDefragTickInput {
            next_vblock,
            entries,
            tombs,
            scans,
            nblocks,
            free_blocks,
            free_pct,
            tomb_pressure,
            dead_over,
            space_worth,
        },
    );
    *wm_tombs = out.watermark.defrag_tombs;
    *wm_free = out.watermark.defrag_free;
    *wm_vblock = out.watermark.defrag_vblock;
    out.request_maint
}
