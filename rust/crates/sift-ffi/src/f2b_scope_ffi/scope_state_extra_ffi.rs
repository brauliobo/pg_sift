//! Thin FFI shims bridging `src/col/f2/scope/sibling_preagg.c` and
//! `src/col/scope/journal.c` to `#![forbid(unsafe_code)]` `sift-f2-scope-store`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::scope_journal::{
    PendingJournalState, is_managed_journal_comment, journal_worker_range_start,
    merge_two_path_changed, order_and_group_journals_by_heap, order_dedup_start_journals,
    plan_journal_fill, scope_floor_lineage_changed,
};
use sift_f2_scope_store::sibling_preagg_match::{
    PreaggCubeDescInput, ScopeMapMeasCheck, ScopeMatchTarget, cmp_sibling_cand,
    match_sibling_preagg_cube,
};

use super::host_palloc;
use super::over_core::CSiftMeasMask;
use super::scope_state_ffi::opt_slice;
use crate::ffi_guard;

/* ---- 1. sibling_preagg.c FFI ---- */

/// Flat FFI input for matching one sibling preagg cube against a scope target.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiblingMatchInFfi {
    pub cd_flags: u8,
    pub cd_ndims: u8,
    pub cd_nmeas: u8,
    pub cd_bin_meas: u8,
    pub pad0: u32,
    pub cd_dim_leaf: *const u16,
    pub cd_dim_kind: *const u8,
    pub cd_meas_leaf: *const u16,
    pub cd_meas_kind: *const u8,
    pub cd_bin_cut: [f64; 2],
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub time_is_date: bool,
    pub has_maps: bool,
    pub map_first_slot: u16,
    pub map_key_leaf: i32,
    pub map_val_leaf: i32,
    pub scope_ndims: u16,
    pub scope_nmeas: u16,
    pub dim_leaves: *const i16,
    pub dim_kinds: *const u8,
    pub dim_is_date: *const bool,
    pub meas_leaves: *const i16,
    pub float_meas: CSiftMeasMask,
    pub map_slot_mask: CSiftMeasMask,
    pub nmap_checks: u32,
    pub pad1: u32,
    pub map_has_bins: *const bool,
    pub map_bin_cuts: *const [f64; 2],
}

/// Output mapping written by `sift_rs_f2b_sibling_match_cube`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiblingMatchOutFfi {
    pub matched: bool,
    pub pad0: [u8; 3],
    pub member_dim: i32,
    pub time_dim: i32,
    pub key_dim: i32,
    pub map_meas_idx: i32,
    pub dim_map: [i32; 8],
    pub meas_map: [i32; 128],
    pub meas_from_dim: [i32; 128],
}

/// Runs covering sibling preagg cube matching in safe Rust.
///
/// # Safety
/// `inp`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_sibling_match_cube(
    inp: *const SiblingMatchInFfi,
    out: *mut SiblingMatchOutFfi,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: borrows all slices described by `inp`.
        let res = unsafe {
            let r = &*inp;
            let cd = PreaggCubeDescInput {
                flags: r.cd_flags,
                dim_leaf: opt_slice(r.cd_dim_leaf, usize::from(r.cd_ndims)),
                dim_kind: opt_slice(r.cd_dim_kind, usize::from(r.cd_ndims)),
                meas_leaf: opt_slice(r.cd_meas_leaf, usize::from(r.cd_nmeas)),
                meas_kind: opt_slice(r.cd_meas_kind, usize::from(r.cd_nmeas)),
                bin_meas: r.cd_bin_meas,
                bin_cut: r.cd_bin_cut,
            };
            let hb = opt_slice(r.map_has_bins, r.nmap_checks as usize);
            let bc = opt_slice(r.map_bin_cuts, r.nmap_checks as usize);
            let map_checks: Vec<ScopeMapMeasCheck> = (0..r.nmap_checks as usize)
                .map(|i| ScopeMapMeasCheck {
                    has_bins: hb[i],
                    bin_cut: bc[i],
                })
                .collect();
            let target = ScopeMatchTarget {
                member_leaf: r.member_leaf,
                time_leaf: r.time_leaf,
                time_is_date: r.time_is_date,
                dim_leaves: opt_slice(r.dim_leaves, usize::from(r.scope_ndims)),
                dim_kinds: opt_slice(r.dim_kinds, usize::from(r.scope_ndims)),
                dim_is_date: opt_slice(r.dim_is_date, usize::from(r.scope_ndims)),
                meas_leaves: opt_slice(r.meas_leaves, usize::from(r.scope_nmeas)),
                float_meas: SiftMeasMask { w: r.float_meas.w },
                has_maps: r.has_maps,
                map_key_leaf: r.map_key_leaf,
                map_val_leaf: r.map_val_leaf,
                map_first_slot: r.map_first_slot,
                map_slot_mask: SiftMeasMask {
                    w: r.map_slot_mask.w,
                },
                map_checks: &map_checks,
            };
            match_sibling_preagg_cube(&cd, &target)
        };
        // SAFETY: `out` is valid and writable.
        unsafe {
            let o = &mut *out;
            if let Some(m) = res {
                o.matched = true;
                o.member_dim = m.member_dim;
                o.time_dim = m.time_dim;
                o.key_dim = m.key_dim;
                o.map_meas_idx = m.map_meas_idx;
                o.dim_map[..m.dim_map.len()].copy_from_slice(&m.dim_map);
                o.meas_map[..m.meas_map.len()].copy_from_slice(&m.meas_map);
                o.meas_from_dim[..m.meas_from_dim.len()].copy_from_slice(&m.meas_from_dim);
            } else {
                o.matched = false;
            }
        }
        Ok(())
    })
}

/// Candidate comparator for `qsort` in `sibling_preagg.c`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2b_sibling_cmp_cand(
    a_gran: u8,
    a_bytes: u64,
    a_nblocks: u32,
    a_ndims: u32,
    b_gran: u8,
    b_bytes: u64,
    b_nblocks: u32,
    b_ndims: u32,
) -> i32 {
    match cmp_sibling_cand(
        a_gran, a_bytes, a_nblocks, a_ndims, b_gran, b_bytes, b_nblocks, b_ndims,
    ) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

/* ---- 2. col/scope/journal.c FFI ---- */

/// Merges two-path journal changed keys (`k[0]`, `k[2]`, and grouped members) in safe Rust,
/// allocating PG `keys`/`kept`/`added` arrays when within `cap`.
///
/// # Safety
/// Input slices must be valid for their counts; output pointers and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_journal_merge_two_path(
    k0_keys: *const i64,
    k0_kept: *const bool,
    k0_added: *const bool,
    k0_n: u32,
    k2_keys: *const i64,
    k2_kept: *const bool,
    k2_added: *const bool,
    k2_n: u32,
    grouped: *const i64,
    ngrouped: u32,
    cap: u32,
    via_added: bool,
    overflow_out: *mut bool,
    keys_out: *mut *mut i64,
    kept_out: *mut *mut bool,
    added_out: *mut *mut bool,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: borrows caller slices for the merge.
        let merged = unsafe {
            merge_two_path_changed(
                opt_slice(k0_keys, k0_n as usize),
                opt_slice(k0_kept, k0_n as usize),
                opt_slice(k0_added, k0_n as usize),
                opt_slice(k2_keys, k2_n as usize),
                opt_slice(k2_kept, k2_n as usize),
                opt_slice(k2_added, k2_n as usize),
                opt_slice(grouped, ngrouped as usize),
                cap,
                via_added,
            )
        };
        let Some(res) = merged else {
            // SAFETY: `overflow_out` is valid.
            unsafe { *overflow_out = true };
            return Ok(());
        };
        let n = res.keys.len();
        let alloc_n = n.max(1);
        let keys_p = host_palloc(alloc_n * size_of::<i64>(), false)?.cast::<i64>();
        let kept_p = host_palloc(alloc_n * size_of::<bool>(), true)?.cast::<bool>();
        let added_p = host_palloc(alloc_n * size_of::<bool>(), true)?.cast::<bool>();
        // SAFETY: copies merged slices into newly allocated PG arrays and writes outputs.
        unsafe {
            if n > 0 {
                ptr::copy_nonoverlapping(res.keys.as_ptr(), keys_p, n);
                ptr::copy_nonoverlapping(res.kept.as_ptr(), kept_p, n);
                ptr::copy_nonoverlapping(res.added.as_ptr(), added_p, n);
            }
            *overflow_out = false;
            *keys_out = keys_p;
            *kept_out = kept_p;
            *added_out = added_p;
            *n_out = n as u32;
        }
        Ok(())
    })
}

/// Computes deadlock-free OID-sorted deduplicated start-journal index order.
///
/// # Safety
/// `rel_oids`, `jidx_oids`, and `out_idx` must span `n` entries; `out_n` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_journal_order_start(
    rel_oids: *const u32,
    jidx_oids: *const u32,
    n: u32,
    out_idx: *mut u32,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: borrows input OID slices.
        let entries: Vec<(u32, u32, i32)> = unsafe {
            let rels = opt_slice(rel_oids, n as usize);
            let jidxs = opt_slice(jidx_oids, n as usize);
            (0..n as usize)
                .map(|i| (rels[i], jidxs[i], i as i32))
                .collect()
        };
        let ordered = order_dedup_start_journals(&entries);
        // SAFETY: `out_idx` has room for `ordered.len() <= n` indices; `out_n` is valid.
        unsafe {
            for (i, &idx) in ordered.iter().enumerate() {
                *out_idx.add(i) = idx as u32;
            }
            *out_n = ordered.len() as u32;
        }
        Ok(())
    })
}

/// Checks whether stored scope-floor journal lineages differ from active lineages.
///
/// # Safety
/// `stored` (for `nstored`) and `live` (for `nlive`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_journal_floor_changed(
    stored: *const u64,
    nstored: u32,
    live: *const u64,
    nlive: u32,
) -> bool {
    // SAFETY: borrows lineage slices.
    let (s, l) = unsafe {
        (
            opt_slice(stored, nstored as usize),
            opt_slice(live, nlive as usize),
        )
    };
    scope_floor_lineage_changed(s, l)
}

/* ---- 3. col/scope/make.c & col/scope/journal_fill.c FFI ---- */

thread_local! {
    static PENDING_JOURNALS: RefCell<PendingJournalState> =
        const { RefCell::new(PendingJournalState::new()) };
}

/// Checks if a pg_description comment marks a sift-managed scope journal (`make.c`).
///
/// # Safety
/// `comment` is null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_managed_journal_comment(comment: *const c_char) -> bool {
    let s = if comment.is_null() {
        None
    } else {
        // SAFETY: `comment` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(comment) }.to_str().ok()
    };
    is_managed_journal_comment(s)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_pending_journal_add(index_oid: u32, subxid: u32) {
    PENDING_JOURNALS.with(|p| p.borrow_mut().add(index_oid, subxid));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_pending_journal_forget(index_oid: u32) {
    PENDING_JOURNALS.with(|p| p.borrow_mut().forget(index_oid));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_pending_journal_has(index_oid: u32) -> bool {
    PENDING_JOURNALS.with(|p| p.borrow().contains(index_oid))
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_pending_journal_subxact(
    is_abort: bool,
    subxid: u32,
    parent_subxid: u32,
) {
    PENDING_JOURNALS.with(|p| p.borrow_mut().on_subxact(is_abort, subxid, parent_subxid));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_pending_journal_clear() {
    PENDING_JOURNALS.with(|p| p.borrow_mut().clear());
}

/// Returns active pending journal OIDs allocated in `CurrentMemoryContext` (`make.c`).
///
/// # Safety
/// `oids_out`, `n_out`, and `err` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_pending_journal_list(
    oids_out: *mut *mut u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let oids = PENDING_JOURNALS.with(|p| p.borrow().active_oids());
        if oids.is_empty() {
            // SAFETY: outputs are writable.
            unsafe {
                *oids_out = ptr::null_mut();
                *n_out = 0;
            }
            return Ok(());
        }
        let buf = host_palloc(oids.len() * size_of::<u32>(), false)?.cast::<u32>();
        // SAFETY: `buf` holds `oids.len()` u32s; outputs are writable.
        unsafe {
            ptr::copy_nonoverlapping(oids.as_ptr(), buf, oids.len());
            *oids_out = buf;
            *n_out = oids.len() as u32;
        }
        Ok(())
    })
}

/// Sorts `(joids[i], heaps[i])` by ascending `heap` and emits group boundaries (`make.c`).
///
/// # Safety
/// `joids`/`heaps`/`sorted_joids_out` cover `n`; `group_heaps_out` covers `n`; `group_starts_out` covers `n + 1`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_group_journals_by_heap(
    joids: *const u32,
    heaps: *const u32,
    n: u32,
    sorted_joids_out: *mut u32,
    group_heaps_out: *mut u32,
    group_starts_out: *mut u32,
) -> u32 {
    let nu = n as usize;
    // SAFETY: input slices cover `nu`.
    let (js, hs) = unsafe { (opt_slice(joids, nu), opt_slice(heaps, nu)) };
    let pairs: Vec<(u32, u32)> = js.iter().copied().zip(hs.iter().copied()).collect();
    let (sj, gh, gs) = order_and_group_journals_by_heap(&pairs);
    // SAFETY: outputs cover declared lengths.
    unsafe {
        if !sj.is_empty() {
            ptr::copy_nonoverlapping(sj.as_ptr(), sorted_joids_out, sj.len());
        }
        if !gh.is_empty() {
            ptr::copy_nonoverlapping(gh.as_ptr(), group_heaps_out, gh.len());
        }
        for (i, &st) in gs.iter().enumerate() {
            *group_starts_out.add(i) = st as u32;
        }
    }
    gh.len() as u32
}

/// Plans unique sorted heap attributes, 2-lane slot indices, worker count, and work_kb
/// for `fill_journals` (`src/col/scope/journal_fill.c`).
///
/// # Safety
/// `indkeys` covers `n * 2`; `attrs_out` covers `n * 2`; `lanes_out` covers `n * 2`; scalar outs writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_plan_journal_fill(
    indkeys: *const [i16; 2],
    n: u32,
    blocks: u32,
    can_parallel: bool,
    max_pw: i32,
    max_pmw: i32,
    maint_kb: i32,
    attrs_out: *mut i16,
    nattrs_out: *mut i32,
    lanes_out: *mut [i16; 2],
    workers_out: *mut i32,
    work_kb_out: *mut i32,
) {
    let nu = n as usize;
    // SAFETY: `indkeys` covers `nu` pairs.
    let iks = unsafe { opt_slice(indkeys, nu) };
    let plan = plan_journal_fill(iks, blocks, can_parallel, max_pw, max_pmw, maint_kb);
    // SAFETY: outputs cover declared sizes.
    unsafe {
        if !plan.attrs.is_empty() {
            ptr::copy_nonoverlapping(plan.attrs.as_ptr(), attrs_out, plan.attrs.len());
        }
        *nattrs_out = plan.attrs.len() as i32;
        if !plan.lanes.is_empty() {
            ptr::copy_nonoverlapping(plan.lanes.as_ptr(), lanes_out, plan.lanes.len());
        }
        *workers_out = plan.workers;
        *work_kb_out = plan.work_kb;
    }
}

/// Computes starting block for parallel journal fill worker (`range_start` in `journal_fill.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_f2b_journal_range_start(blocks: u32, workers: i32, worker: i32) -> u32 {
    journal_worker_range_start(blocks, workers, worker)
}
