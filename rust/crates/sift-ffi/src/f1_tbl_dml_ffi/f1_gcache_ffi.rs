//! Live C-ABI FFI bridge for Format 1 unified group cache (`F1GroupCache`),
//! promotion fate state (`F1FateMemo`), and bulk rewrite planner (`F1BulkPlan`),
//! backed by `#![forbid(unsafe_code)]` `sift-table-f1::gcache_engine`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashMap;

use sift_table_f1::gcache_engine::{F1BulkPlan, F1GroupCache, F1VerGroup, SIFT_TBL_FETCH_SCANS};
use sift_table_f1::mvcc::VerSum;

use crate::guard::{opt_slice, opt_slice_mut};

/// C-ABI mirror of `SiftColVerSum` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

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

/// Drops the Rust `F1GroupCache` entry when a `SiftTblRel`'s `MemoryContext` is deleted.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_gcache_drop(st: *mut c_void) {
    if st.is_null() {
        return;
    }
    let key = st as usize;
    F1_GCACHES.with(|m| {
        m.borrow_mut().remove(&key);
    });
    crate::r3_f1_ct_ffi::tbl_mvcc::clear_chain_hops_for_st(key);
    #[cfg(feature = "host-pg")]
    crate::f1_tbl_dml_ffi::f1_aux_bulk::pls_cache_drop(st);
}

// ============================================================================
// 1. Schema cache (`schema_of` in `tbl_seg_load_pg_ext.c`)
// ============================================================================

/// Looks up a cached `SiftColSchema *` by segment generation.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_gcache_schema_by_gen(st: *const c_void, gen_id: u64) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.schema_by_gen(gen_id)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

/// Looks up a cached `SiftColSchema *` by schema hash.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_gcache_schema_by_hash(st: *const c_void, hash: u64) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.schema_by_hash(hash)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

/// Inserts a `(gen, hash) -> schema_ptr` mapping into the relation's cache.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_gcache_schema_put(
    st: *const c_void,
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

// ============================================================================
// 2. Unfrozen VerGroup cache (`ver_group` / `sift_tbl_vers_build` in `core_pg.c`)
// ============================================================================

/// Looks up a cached `VerGroup` by segment generation, returning its count and
/// read-only slices via `sbs_out` and `sums_out`.
///
/// # Safety
/// `nsb_out`, `sbs_out`, `sums_out` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_gcache_vg_get(
    st: *const c_void,
    gen_id: u64,
    nsb_out: *mut u32,
    sbs_out: *mut *const u32,
    sums_out: *mut *const CSiftColVerSum,
) -> bool {
    if st.is_null() {
        return false;
    }
    with_gcache(st as usize, |gc| {
        let Some(vg) = gc.ver_group(gen_id) else {
            return false;
        };
        if !nsb_out.is_null() {
            // SAFETY: caller provides writable `nsb_out`.
            unsafe { *nsb_out = vg.sbs.len() as u32 };
        }
        if !sbs_out.is_null() {
            // SAFETY: caller provides writable `sbs_out`; Vec lives in `F1_GCACHES` while unmodified.
            unsafe { *sbs_out = vg.sbs.as_ptr() };
        }
        if !sums_out.is_null() {
            // SAFETY: caller provides writable `sums_out`.
            unsafe { *sums_out = ptr::null() };
        }
        true
    })
}

/// Copies a cached `VerGroup`'s `(sb, sum)` arrays into caller-owned buffers.
///
/// # Safety
/// `sbs_dst` and `sums_dst` must have capacity `cap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_gcache_vg_copy(
    st: *const c_void,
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
        // SAFETY: caller guarantees buffers hold `cap` entries.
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

/// Stores a `VerGroup` for `gen_id`.
///
/// # Safety
/// When `nsb > 0`, `sbs` and `sums` must point to `nsb` readable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_gcache_vg_put(
    st: *const c_void,
    gen_id: u64,
    sbs: *const u32,
    sums: *const CSiftColVerSum,
    nsb: u32,
) {
    if st.is_null() {
        return;
    }
    // SAFETY: caller provides `nsb` readable entries.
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

/// Retains only cached `VerGroup` entries whose generation appears in `live_gens`.
///
/// # Safety
/// When `n > 0`, `live_gens` must point to `n` readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_gcache_vg_retain(
    st: *const c_void,
    live_gens: *const u64,
    n: c_int,
) {
    if st.is_null() {
        return;
    }
    // SAFETY: caller provides `n` readable `u64`s.
    let gens = unsafe { opt_slice(live_gens, n.max(0) as usize) };
    with_gcache(st as usize, |gc| gc.retain_ver_groups(gens));
}

// ============================================================================
// 3. PathWbuf cache (`sift_tbl_path_stats` in `aux_pg.c`)
// ============================================================================

/// Checks whether `gen_id`'s page `page_idx` with `nrows` rows needs scanning.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_pwb_needs_page(
    st: *const c_void,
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

/// Records scanned page overflow/jnull flags for `gen_id`.
///
/// # Safety
/// `ovf` and `jnull` must point to `ncols` readable booleans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pwb_finish_page(
    st: *const c_void,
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
    // SAFETY: caller provides `ncols` readable booleans.
    let (ovf_s, jn_s) = unsafe { (opt_slice(ovf, n), opt_slice(jnull, n)) };
    with_gcache(st as usize, |gc| {
        gc.path_wbuf_finish_page(gen_id, page_idx as usize, nrows, ovf_s, jn_s);
    });
}

/// Merges cached `PathWbuf` flags for `gen_id` into `wovf`/`wjnull`.
///
/// # Safety
/// `wovf` and `wjnull` must point to `ncols` writable booleans.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pwb_merge(
    st: *const c_void,
    gen_id: u64,
    wovf: *mut bool,
    wjnull: *mut bool,
    ncols: c_int,
) {
    if st.is_null() {
        return;
    }
    let n = ncols.max(0) as usize;
    // SAFETY: caller provides `ncols` writable booleans.
    let (ovf_s, jn_s) = unsafe { (opt_slice_mut(wovf, n), opt_slice_mut(wjnull, n)) };
    with_gcache(st as usize, |gc| {
        gc.path_wbuf_merge_into(gen_id, ovf_s, jn_s);
    });
}

/// Drops cached `PathWbuf` entries not in `live_gens`.
///
/// # Safety
/// When `n > 0`, `live_gens` must point to `n` readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_pwb_retain(st: *const c_void, live_gens: *const u64, n: c_int) {
    if st.is_null() {
        return;
    }
    // SAFETY: caller provides `n` readable `u64`s.
    let gens = unsafe { opt_slice(live_gens, n.max(0) as usize) };
    with_gcache(st as usize, |gc| gc.retain_path_wbuf(gens));
}

// ============================================================================
// 4. Fetch LRU cache (`fetch_scan` in `tbl_gscan_reader_pg_ext.c`)
// ============================================================================

/// Validates cached fetch scans against `(dir_version, tx_xmin)`.
///
/// # Safety
/// `live_ver_cb` must be a valid callback returning the live directory version.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_fcache_valid(
    st: *const c_void,
    dir_version: u32,
    tx_xmin: u32,
    live_ver_cb: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    rel: *mut c_void,
) -> bool {
    if st.is_null() {
        return false;
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_is_valid(dir_version, tx_xmin, || match live_ver_cb {
            // SAFETY: caller provides valid callback and `rel`.
            Some(cb) => unsafe { cb(rel) },
            None => 0,
        })
    })
}

/// Looks up a cached `SiftTblGroupScan *` for superblock `sb`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_fcache_find(st: *const c_void, sb: u32) -> *mut c_void {
    if st.is_null() {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_find_sb(sb)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

/// Drains all cached fetch scan pointers into `dst[0..cap]`, returning count written.
///
/// # Safety
/// `dst` must hold at least `cap` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_fcache_drain_all(
    st: *const c_void,
    dst: *mut *mut c_void,
    cap: c_int,
) -> c_int {
    if st.is_null() {
        return 0;
    }
    with_gcache(st as usize, |gc| {
        let scans = gc.fetch_drain_all();
        let n = scans.len().min(cap.max(0) as usize);
        // SAFETY: caller guarantees `dst` has capacity `cap`.
        let out = unsafe { opt_slice_mut(dst, n) };
        for (d, s) in out.iter_mut().zip(&scans[..n]) {
            *d = *s as *mut c_void;
        }
        n as c_int
    })
}

/// Reads all 256 slot pointers for byte-size measurement into `dst[0..256]`.
///
/// # Safety
/// `dst` must point to 256 writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_fcache_slots(st: *const c_void, dst: *mut *mut c_void) {
    if st.is_null() || dst.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| {
        // SAFETY: caller guarantees `dst` holds `SIFT_TBL_FETCH_SCANS` pointers.
        let out = unsafe { opt_slice_mut(dst, SIFT_TBL_FETCH_SCANS) };
        for (d, slot) in out.iter_mut().zip(&gc.fetch_slots) {
            *d = slot.map_or(ptr::null_mut(), |s| s.scan_ptr as *mut c_void);
        }
    });
}

/// Picks a slot to use (`>= 0`) or evict (`-idx - 1`) given `bytes[0..256]`.
///
/// # Safety
/// `bytes` must point to 256 readable `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_fcache_pick(
    st: *const c_void,
    bytes: *const u64,
    budget: u64,
    begin: bool,
) -> c_int {
    if st.is_null() || bytes.is_null() {
        return 0;
    }
    let mut arr = [0u64; SIFT_TBL_FETCH_SCANS];
    // SAFETY: caller provides 256 readable `u64`s.
    arr.copy_from_slice(unsafe { opt_slice(bytes, SIFT_TBL_FETCH_SCANS) });
    with_gcache(st as usize, |gc| {
        match gc.fetch_pick_slot(&arr, budget, begin) {
            Ok(idx) => idx as c_int,
            Err(victim) => -(victim as c_int) - 1,
        }
    })
}

/// Removes and returns the scan pointer stored at slot `idx`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_fcache_take(st: *const c_void, idx: c_int) -> *mut c_void {
    if st.is_null() || idx < 0 {
        return ptr::null_mut();
    }
    with_gcache(st as usize, |gc| {
        gc.fetch_take_slot(idx as usize)
            .map_or(ptr::null_mut(), |p| p as *mut c_void)
    })
}

/// Installs `scan` at slot `idx` for superblock `sb`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_fcache_install(
    st: *const c_void,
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

/// Records a dropped fetch scan still referenced by a lazy slot.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f1_fcache_push_dropped(st: *const c_void, scan: *mut c_void) {
    if st.is_null() || scan.is_null() {
        return;
    }
    with_gcache(st as usize, |gc| gc.push_dropped_scan(scan as usize));
}

/// Sweeps dropped scans for which `can_free(scan)` returns true, invoking `free_cb(scan)`.
///
/// # Safety
/// `can_free` and `free_cb` must be valid callbacks.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_fcache_sweep_dropped(
    st: *const c_void,
    all: bool,
    can_free: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    free_cb: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    if st.is_null() {
        return;
    }
    let to_free = with_gcache(st as usize, |gc| {
        gc.sweep_dropped_scans(|ptr| {
            if all {
                true
            } else {
                match can_free {
                    // SAFETY: caller provides valid `can_free` callback.
                    Some(cb) => unsafe { cb(ptr as *mut c_void) },
                    None => false,
                }
            }
        })
    });
    if let Some(fcb) = free_cb {
        for ptr in to_free {
            // SAFETY: caller provides valid `free_cb` callback.
            unsafe { fcb(ptr as *mut c_void) };
        }
    }
}

// ============================================================================
// 5. Promotion fate memo & Bulk planner (`aux_pg.c`)
// ============================================================================

/// C-ABI `F1FateMemo` state.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1FateMemo {
    pub xmin: u32,
    pub fate: c_int,
    pub valid: bool,
    pub pad: [u8; 3],
}

/// C-ABI `F1BulkPlan` state.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1BulkPlan {
    pub vbase: u64,
    pub nrows: u64,
    pub cur_sb: u32,
    pub nsegs: u32,
}

/// Initializes a `CF1BulkPlan` aligned to `SIFT_SB_PAGES`.
///
/// # Safety
/// `plan` must be valid.
pub(crate) unsafe fn sift_rs_f1_bulk_plan_init(plan: *mut CF1BulkPlan, next_vblock: u64) {
    if plan.is_null() {
        return;
    }
    let p = F1BulkPlan::new(next_vblock);
    // SAFETY: caller provides writable `plan`.
    unsafe {
        *plan = CF1BulkPlan {
            vbase: p.vbase,
            nrows: p.nrows,
            cur_sb: p.cur_sb,
            nsegs: p.nsegs as u32,
        };
    }
}

/// Steps `plan` for one row, returning whether the superblock changed.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_bulk_plan_next(
    plan: *mut CF1BulkPlan,
    vb_out: *mut u32,
    off_out: *mut u16,
    sb_out: *mut u32,
) -> bool {
    if plan.is_null() {
        return false;
    }
    // SAFETY: caller provides writable `plan`.
    let raw = unsafe { &mut *plan };
    let mut p = F1BulkPlan {
        vbase: raw.vbase,
        nrows: raw.nrows,
        cur_sb: raw.cur_sb,
        nsegs: raw.nsegs as usize,
    };
    let (vb, off, sb, switched) = p.next_row();
    raw.nrows = p.nrows;
    raw.cur_sb = p.cur_sb;
    if !vb_out.is_null() {
        // SAFETY: caller provides writable `vb_out`.
        unsafe { *vb_out = vb };
    }
    if !off_out.is_null() {
        // SAFETY: caller provides writable `off_out`.
        unsafe { *off_out = off };
    }
    if !sb_out.is_null() {
        // SAFETY: caller provides writable `sb_out`.
        unsafe { *sb_out = sb };
    }
    switched
}

/// Computes `final_next_vblock` for `sift_tbl_bulk_finish`.
///
/// # Safety
/// `plan` must be valid.
pub(crate) unsafe fn sift_rs_f1_bulk_plan_final_vb(plan: *const CF1BulkPlan) -> u64 {
    if plan.is_null() {
        return 0;
    }
    // SAFETY: caller provides readable `plan`.
    let raw = unsafe { &*plan };
    F1BulkPlan {
        vbase: raw.vbase,
        nrows: raw.nrows,
        cur_sb: raw.cur_sb,
        nsegs: raw.nsegs as usize,
    }
    .final_next_vblock()
}
