pub use crate::abi::sift_types::CSiftColVerSum;
use crate::guard::{opt_slice, opt_slice_mut};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_table_f1::gcache_engine::{F1BulkPlan, F1GroupCache, F1VerGroup, SIFT_TBL_FETCH_SCANS};
use sift_table_f1::mvcc::VerSum;
use std::collections::HashMap;
thread_local! {
    static F1_GCACHES: RefCell<HashMap<usize, F1GroupCache>> = RefCell::new(HashMap::new());
}
fn with_gcache<R>(st_key: usize, f: impl FnOnce(&mut F1GroupCache) -> R) -> R {
    F1_GCACHES.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(st_key).or_default();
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
pub fn sift_rs_f1_gcache_schema_by_gen(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.schema_by_gen(gen_id)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}
pub fn sift_rs_f1_gcache_schema_by_hash(
    st: *const sift_abi::HostTableState,
    hash: u64,
) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.schema_by_hash(hash)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}
pub fn sift_rs_f1_gcache_schema_put(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    hash: u64,
    schema: *mut c_void,
) {
    if st.is_null() || schema.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| {
        gc.insert_schema(gen_id, hash, schema as usize);
    });
}
pub unsafe fn sift_rs_f1_gcache_vg_get(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    nsb_out: &mut u32,
    sbs_out: *mut *const u32,
    sums_out: *mut *const CSiftColVerSum,
) -> bool {
    unsafe {
        if st.is_null() {
            return false;
        }
        with_gcache(st as usize, |gc| {
            let Some(vg) = gc.ver_group(gen_id) else {
                return false;
            };
            *nsb_out = vg.sbs.len() as u32;
            if !sbs_out.is_null() {
                *sbs_out = vg.sbs.as_ptr();
            }
            if !sums_out.is_null() {
                *sums_out = ptr::null();
            }
            true
        })
    }
}
pub unsafe fn sift_rs_f1_gcache_vg_copy(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    sbs_dst: *mut u32,
    sums_dst: *mut CSiftColVerSum,
    cap: u32,
) -> u32 {
    if st.is_null() {
        return 0;
    }
    with_gcache(st as usize, |gc| {
        let Some(vg) = gc.ver_group(gen_id) else {
            return 0;
        };
        let n = vg.sbs.len().min(cap as usize);
        let (sbs_out, sums_out) =
            unsafe { (opt_slice_mut(sbs_dst, n), opt_slice_mut(sums_dst, n)) };
        sbs_out.copy_from_slice(&vg.sbs[..n]);
        for (dst, src) in sums_out.iter_mut().zip(&vg.sums[..n]) {
            *dst = CSiftColVerSum {
                any: src.any,
                frozen_rows: src.frozen_rows,
                _pad: [0; 2],
                xmin_lo: src.xmin_lo,
                xmin_hi: src.xmin_hi,
                cmin_hi: src.cmin_hi,
            };
        }
        n as u32
    })
}
pub unsafe fn sift_rs_f1_gcache_vg_put(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    sbs: *const u32,
    sums: *const CSiftColVerSum,
    nsb: u32,
) {
    if st.is_null() {
        return;
    }
    let (sbs_s, sums_s) = unsafe { (opt_slice(sbs, nsb as usize), opt_slice(sums, nsb as usize)) };
    let vg = F1VerGroup {
        gen_id,
        sbs: sbs_s.to_vec(),
        sums: sums_s
            .iter()
            .map(|s| VerSum {
                any: s.any,
                frozen_rows: s.frozen_rows,
                xmin_lo: s.xmin_lo,
                xmin_hi: s.xmin_hi,
                cmin_hi: s.cmin_hi,
            })
            .collect(),
    };
    with_gcache(st as usize, |gc| gc.insert_ver_group(vg));
}
pub unsafe fn sift_rs_f1_gcache_vg_retain(
    st: *const sift_abi::HostTableState,
    live_gens: *const u64,
    n: c_int,
) {
    if st.is_null() {
        return;
    }
    let gens = unsafe { opt_slice(live_gens, n.max(0) as usize) };
    with_gcache(st as usize, |gc| gc.retain_ver_groups(gens));
}
pub fn sift_rs_f1_pwb_needs_page(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    page_idx: u32,
    nrows: u16,
    ncols: c_int,
) -> bool {
    if st.is_null() {
        return true;
    }
    with_gcache(st as usize, |gc| {
        gc.path_wbuf_needs_page(gen_id, page_idx as usize, nrows, ncols.max(0) as usize)
    })
}
pub unsafe fn sift_rs_f1_pwb_finish_page(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    page_idx: u32,
    nrows: u16,
    ovf: *const bool,
    jnull: *const bool,
    ncols: c_int,
) {
    if st.is_null() {
        return;
    }
    let n = ncols.max(0) as usize;
    let (ovf_s, jn_s) = unsafe { (opt_slice(ovf, n), opt_slice(jnull, n)) };
    with_gcache(st as usize, |gc| {
        gc.path_wbuf_finish_page(gen_id, page_idx as usize, nrows, ovf_s, jn_s);
    });
}
pub unsafe fn sift_rs_f1_pwb_merge(
    st: *const sift_abi::HostTableState,
    gen_id: u64,
    wovf: *mut bool,
    wjnull: *mut bool,
    ncols: c_int,
) {
    if st.is_null() {
        return;
    }
    let n = ncols.max(0) as usize;
    let (ovf_s, jn_s) = unsafe { (opt_slice_mut(wovf, n), opt_slice_mut(wjnull, n)) };
    with_gcache(st as usize, |gc| {
        gc.path_wbuf_merge_into(gen_id, ovf_s, jn_s);
    });
}
pub unsafe fn sift_rs_f1_pwb_retain(
    st: *const sift_abi::HostTableState,
    live_gens: *const u64,
    n: c_int,
) {
    if st.is_null() {
        return;
    }
    let gens = unsafe { opt_slice(live_gens, n.max(0) as usize) };
    with_gcache(st as usize, |gc| gc.retain_path_wbuf(gens));
}
pub unsafe fn sift_rs_f1_fcache_valid(
    st: *const sift_abi::HostTableState,
    dir_version: u32,
    tx_xmin: u32,
    live_ver_cb: Option<unsafe extern "C" fn(*mut sift_abi::HostRel) -> u32>,
    rel: *mut sift_abi::HostRel,
) -> bool {
    if st.is_null() {
        return false;
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_is_valid(dir_version, tx_xmin, || match live_ver_cb {
            Some(cb) => unsafe { cb(rel) },
            None => 0,
        })
    })
}
pub fn sift_rs_f1_fcache_find(st: *const sift_abi::HostTableState, sb: u32) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_find_sb(sb)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}
pub unsafe fn sift_rs_f1_fcache_drain_all(
    st: *const sift_abi::HostTableState,
    dst: *mut *mut c_void,
    cap: c_int,
) -> c_int {
    if st.is_null() {
        return 0;
    }
    with_gcache(st as usize, |gc| {
        let scans = gc.fetch_drain_all();
        let n = scans.len().min(cap.max(0) as usize);
        let out = unsafe { opt_slice_mut(dst, n) };
        for (d, s) in out.iter_mut().zip(&scans[..n]) {
            *d = *s as *mut c_void;
        }
        n as c_int
    })
}
pub unsafe fn sift_rs_f1_fcache_slots(st: *const sift_abi::HostTableState, dst: *mut *mut c_void) {
    if st.is_null() || dst.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| {
        let out = unsafe { opt_slice_mut(dst, SIFT_TBL_FETCH_SCANS) };
        for (d, slot) in out.iter_mut().zip(&gc.fetch_slots) {
            *d = slot.map_or(ptr::null_mut(), |s| s.scan_ptr as *mut c_void);
        }
    });
}
pub unsafe fn sift_rs_f1_fcache_pick(
    st: *const sift_abi::HostTableState,
    bytes: *const u64,
    budget: u64,
    begin: bool,
) -> c_int {
    if st.is_null() || bytes.is_null() {
        return 0;
    }
    let mut arr = [0u64; SIFT_TBL_FETCH_SCANS];
    arr.copy_from_slice(unsafe { opt_slice(bytes, SIFT_TBL_FETCH_SCANS) });
    with_gcache(st as usize, |gc| {
        match gc.fetch_pick_slot(&arr, budget, begin) {
            Ok(idx) => idx as c_int,
            Err(victim) => -(victim as c_int) - 1,
        }
    })
}
pub fn sift_rs_f1_fcache_take(st: *const sift_abi::HostTableState, idx: c_int) -> *mut c_void {
    if st.is_null() || idx < 0 {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_take_slot(idx as usize)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}
pub fn sift_rs_f1_fcache_install(
    st: *const sift_abi::HostTableState,
    idx: c_int,
    scan: *mut c_void,
    sb: u32,
    dir_version: u32,
    tx_xmin: u32,
) {
    if st.is_null() || idx < 0 || scan.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_install_slot(idx as usize, scan as usize, sb, dir_version, tx_xmin);
    });
}
pub fn sift_rs_f1_fcache_push_dropped(st: *const sift_abi::HostTableState, scan: *mut c_void) {
    if st.is_null() || scan.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| gc.push_dropped_scan(scan as usize));
}
pub unsafe fn sift_rs_f1_fcache_sweep_dropped(
    st: *const sift_abi::HostTableState,
    all: bool,
    can_free: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    free_cb: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    unsafe {
        if st.is_null() {
            return;
        }
        let to_free = with_gcache(st as usize, |gc| {
            gc.sweep_dropped_scans(|ptr| {
                if all {
                    true
                } else {
                    match can_free {
                        Some(cb) => cb(ptr as *mut c_void),
                        None => false,
                    }
                }
            })
        });
        if let Some(fcb) = free_cb {
            for ptr in to_free {
                fcb(ptr as *mut c_void);
            }
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1BulkPlan {
    pub vbase: u64,
    pub nrows: u64,
    pub cur_sb: u32,
    pub nsegs: u32,
}
pub(crate) fn sift_rs_f1_bulk_plan_init(plan: &mut CF1BulkPlan, next_vblock: u64) {
    let p = F1BulkPlan::new(next_vblock);
    *plan = CF1BulkPlan {
        vbase: p.vbase,
        nrows: p.nrows,
        cur_sb: p.cur_sb,
        nsegs: p.nsegs as u32,
    };
}
pub(crate) fn sift_rs_f1_bulk_plan_next(
    raw: &mut CF1BulkPlan,
    vb_out: &mut u32,
    off_out: &mut u16,
    sb_out: &mut u32,
) -> bool {
    let mut p = F1BulkPlan {
        vbase: raw.vbase,
        nrows: raw.nrows,
        cur_sb: raw.cur_sb,
        nsegs: raw.nsegs as usize,
    };
    let (vb, off, sb, switched) = p.next_row();
    raw.nrows = p.nrows;
    raw.cur_sb = p.cur_sb;
    *vb_out = vb;
    *off_out = off;
    *sb_out = sb;
    switched
}
pub(crate) fn sift_rs_f1_bulk_plan_final_vb(raw: &CF1BulkPlan) -> u64 {
    F1BulkPlan {
        vbase: raw.vbase,
        nrows: raw.nrows,
        cur_sb: raw.cur_sb,
        nsegs: raw.nsegs as usize,
    }
    .final_next_vblock()
}
