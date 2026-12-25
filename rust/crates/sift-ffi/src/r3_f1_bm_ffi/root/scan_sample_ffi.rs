//! Thin PG C-ABI shims for Format 1 sampling, rowfile, scan filters, rollup helpers,
//! and f1_engine helpers (`src/col/f1/{keycols/pg_sample.c,rowfile.c,scan/pg2.c,rollup.c}`,
//! `src/col/f1_engine/{pg_preagg_a.c,pg_preagg_b.c,pg_misc_a.c}`),
//! backed by `#![forbid(unsafe_code)]` `sift_f1_col::{sample_sets,scan_filters,engine_logic}`.

use core::ffi::{CStr, c_char, c_int};
use core::slice;

use sift_f1_col::engine_logic::{
    RollupMetaRef, cal_bin_cells, dict_count_cmp_op, filter_json_type_bits, init_batch_mask,
    pred_cmp_op_name, rollup_spec_covers, scatter_json_type_tag,
};
use sift_f1_col::sample_sets::{arr_set_insert, cube_set_insert, rows_pair_count_cells};
use sift_f1_col::scan_filters::{
    combine_contains_mask, init_memory_live_bits, intersect_sel_with_ords, rollup_count_db_reqs,
    rollup_drop_busy_for_db, rollup_new_gen, rollup_release_worker_slot, sel_next_bit,
    select_page_offmask,
};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::root::c_logic_ffi::RollupReqC;

use sift_abi::format::SIFT_SEG_IMMUTABLE;

/* ---- keycols/pg_sample.c ---- */

/// # Safety
/// `set[..slots]` and `seen` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_kc_cube_set_insert(
    set: *mut u64,
    slots: u32,
    seen: *mut u32,
    k: u64,
) -> bool {
    if set.is_null() || seen.is_null() || slots == 0 {
        return false;
    }
    // SAFETY: `set[..slots]` and `seen` are valid.
    let (s, sr) = unsafe { (slice::from_raw_parts_mut(set, slots as usize), &mut *seen) };
    cube_set_insert(s, sr, k)
}

/// # Safety
/// `kx[..rows]`, `ky[..rows]`, `tab[..slots]`, and `cells_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_kc_rows_pair_count(
    kx: *const u64,
    ky: *const u64,
    rows: u32,
    limit: u32,
    tab: *mut u64,
    slots: u32,
    cells_out: *mut u32,
) -> bool {
    if tab.is_null() || slots == 0 {
        return false;
    }
    // SAFETY: input slices and scratch table are valid per caller contract.
    let (sx, sy, st) = unsafe {
        (
            crate::guard::opt_slice(kx, rows as usize),
            crate::guard::opt_slice(ky, rows as usize),
            slice::from_raw_parts_mut(tab, slots as usize),
        )
    };
    let Some(cells) = rows_pair_count_cells(sx, sy, limit, st) else {
        return false;
    };
    if !cells_out.is_null() {
        // SAFETY: `cells_out` verified non-null.
        unsafe { *cells_out = cells };
    }
    true
}

/// # Safety
/// `slot[..nslots]` and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_kc_arr_set_add(
    slot: *mut u64,
    nslots: u64,
    n: *mut u64,
    h: u64,
) -> bool {
    if slot.is_null() || n.is_null() || nslots == 0 {
        return false;
    }
    // SAFETY: `slot[..nslots]` and `n` are valid.
    let (s, nr) = unsafe { (slice::from_raw_parts_mut(slot, nslots as usize), &mut *n) };
    arr_set_insert(s, nr, h)
}

/* ---- rowfile.c ---- */

/* ---- scan/pg2.c ---- */

/// # Safety
/// `bits`, `matched`, optional `nulls` and `ovf` each cover `nw` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_combine_contains(
    bits: *mut u64,
    matched: *const u64,
    nulls: *const u64,
    ovf: *const u64,
    nw: u32,
    negate: bool,
) {
    let n = nw as usize;
    if n == 0 || bits.is_null() || matched.is_null() {
        return;
    }
    // SAFETY: slices cover `n` words when non-null.
    let (bs, ms, ns, os) = unsafe {
        (
            slice::from_raw_parts_mut(bits, n),
            slice::from_raw_parts(matched, n),
            if nulls.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(nulls, n))
            },
            if ovf.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(ovf, n))
            },
        )
    };
    combine_contains_mask(bs, ms, ns, os, negate);
}

/// # Safety
/// `live[..nw]` writable; `dead[..dead_nw]` readable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_init_mem_live(
    live: *mut u64,
    nw: u32,
    nrows: u32,
    dead: *const u64,
    dead_nw: u32,
) {
    // SAFETY: slices cover `nw` and `dead_nw` words when non-null.
    let (ls, ds) = unsafe {
        (
            crate::guard::opt_slice_mut(live, nw as usize),
            crate::guard::opt_slice(dead, dead_nw as usize),
        )
    };
    init_memory_live_bits(ls, nrows, ds);
}

/// # Safety
/// `sel_bits[..nw]` writable; `ords[..nords]` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_intersect_ords(
    sel_bits: *mut u64,
    nw: u32,
    ords: *const u32,
    nords: u32,
) {
    // SAFETY: slices cover `nw` and `nords` elements when non-null.
    let (bs, os) = unsafe {
        (
            crate::guard::opt_slice_mut(sel_bits, nw as usize),
            crate::guard::opt_slice(ords, nords as usize),
        )
    };
    intersect_sel_with_ords(bs, os);
}

/// # Safety
/// `bits[..nw]` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_sel_next(bits: *const u64, nw: u32, from: u32) -> u32 {
    // SAFETY: `bits[..nw]` readable when non-null.
    sel_next_bit(unsafe { crate::guard::opt_slice(bits, nw as usize) }, from)
}

/// # Safety
/// `page_offs[..8]`, `um[..8]`, `sel_bits[..nw]`, and `out[..nw]` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scan_select_page(
    lo: u32,
    hi: u32,
    lossy: bool,
    page_offs: *const [u64; 8],
    um: *const [u64; 8],
    sel_bits: *const u64,
    out: *mut u64,
    nw: u32,
) {
    if page_offs.is_null() || um.is_null() || sel_bits.is_null() || out.is_null() {
        return;
    }
    let n = nw as usize;
    // SAFETY: caller guarantees valid arrays of length 8 and `n`.
    let (po, umr, sb, ob) = unsafe {
        (
            &*page_offs,
            &*um,
            slice::from_raw_parts(sel_bits, n),
            slice::from_raw_parts_mut(out, n),
        )
    };
    select_page_offmask(lo, hi, lossy, po, umr, sb, ob);
}

/* ---- rollup.c ---- */

/// # Safety
/// `before[..nb]` and `after[..na]` must be readable when positive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_new_gen(
    before: *const SiftSegEntry,
    nb: c_int,
    after: *const SiftSegEntry,
    na: c_int,
) -> u64 {
    // SAFETY: slices cover `nb` and `na` entries when non-null.
    let (bs, as_) = unsafe {
        (
            crate::guard::opt_slice(before, nb.max(0) as usize),
            crate::guard::opt_slice(after, na.max(0) as usize),
        )
    };
    let bg: Vec<u64> = bs.iter().map(|s| s.seg_gen).collect();
    let ag: Vec<(u64, bool)> = as_
        .iter()
        .map(|s| (s.seg_gen, s.kind == SIFT_SEG_IMMUTABLE))
        .collect();
    rollup_new_gen(&bg, &ag)
}

/// # Safety
/// `reqs[..nreq]` readable; `waiting_out` and `busy_out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_count_db(
    reqs: *const RollupReqC,
    nreq: c_int,
    db: u32,
    waiting_out: *mut c_int,
    busy_out: *mut c_int,
) {
    // SAFETY: `reqs[..nreq]` readable when non-null.
    let s = unsafe { crate::guard::opt_slice(reqs, nreq.max(0) as usize) };
    let pairs: Vec<(u32, bool)> = s.iter().map(|r| (r.db, r.busy)).collect();
    let (w, b) = rollup_count_db_reqs(&pairs, db);
    // SAFETY: output pointers valid per caller contract.
    unsafe {
        if !waiting_out.is_null() {
            *waiting_out = w;
        }
        if !busy_out.is_null() {
            *busy_out = b;
        }
    }
}

/// # Safety
/// `reqs[..*nreq_io]` writable; `nreq_io` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_drop_busy(
    reqs: *mut RollupReqC,
    nreq_io: *mut c_int,
    db: u32,
) -> i64 {
    if reqs.is_null() || nreq_io.is_null() {
        return 0;
    }
    // SAFETY: `nreq_io` valid and `reqs[..*nreq_io]` writable.
    let nref = unsafe { &mut *nreq_io };
    let mut n = (*nref).max(0) as usize;
    // SAFETY: `reqs` holds `n` writable entries.
    let slice = unsafe { slice::from_raw_parts_mut(reqs, n) };
    let skipped = rollup_drop_busy_for_db(slice, &mut n, db, |r| (r.db, r.busy, r.units));
    *nref = n as c_int;
    skipped
}

/// # Safety
/// `worker_db[..max_w]`, `last_launch[..max_w]`, and `nworkers_io` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_release_worker(
    worker_db: *mut u32,
    last_launch: *mut i64,
    nworkers_io: *mut c_int,
    max_w: c_int,
    db: u32,
) {
    if worker_db.is_null() || last_launch.is_null() || nworkers_io.is_null() || max_w <= 0 {
        return;
    }
    let mw = max_w as usize;
    // SAFETY: arrays hold `mw` entries and `nworkers_io` is valid.
    let (wdb, ll, nw_ref) = unsafe {
        (
            slice::from_raw_parts_mut(worker_db, mw),
            slice::from_raw_parts_mut(last_launch, mw),
            &mut *nworkers_io,
        )
    };
    let mut nw = (*nw_ref).max(0) as usize;
    rollup_release_worker_slot(wdb, ll, &mut nw, mw, db);
    *nw_ref = nw as c_int;
}

/* ---- f1_engine/{pg_preagg_a.c,pg_preagg_b.c,pg_misc_a.c} ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_eng_cal_bin_cells(status: c_int, stride_us: i64, origin: i64) -> c_int {
    cal_bin_cells(status, stride_us, origin)
}

/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_pred_cmp_op_name(name: *const c_char) -> c_int {
    if name.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `name` is NUL-terminated.
    pred_cmp_op_name(unsafe { CStr::from_ptr(name) }.to_bytes())
}

/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_dc_cmp_op(name: *const c_char, is_c_collate: bool) -> c_int {
    if name.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `name` is NUL-terminated.
    dict_count_cmp_op(unsafe { CStr::from_ptr(name) }.to_bytes(), is_c_collate)
}

/// # Safety
/// `bits[..nw]` writable; `tags[..nrow]` and `test_masks[..nmasks]` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_filter_json_types(
    bits: *mut u64,
    nw: u32,
    tags: *const u8,
    nrow: u32,
    test_masks: *const u32,
    nmasks: u32,
    types: u32,
) -> bool {
    // SAFETY: slices valid per caller contract.
    let (bs, ts, ms) = unsafe {
        (
            crate::guard::opt_slice_mut(bits, nw as usize),
            crate::guard::opt_slice(tags, nrow as usize),
            crate::guard::opt_slice(test_masks, nmasks as usize),
        )
    };
    filter_json_type_bits(bs, ts, ms, types)
}

/// # Safety
/// `bits[..nw]` readable; `jtag[..nrow]` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_scatter_json_tag(
    bits: *const u64,
    nw: u32,
    jtag: *mut u8,
    nrow: u32,
    tag_val: u8,
) {
    // SAFETY: slices valid per caller contract.
    let (bs, jt) = unsafe {
        (
            crate::guard::opt_slice(bits, nw as usize),
            crate::guard::opt_slice_mut(jtag, nrow as usize),
        )
    };
    scatter_json_type_tag(bs, jt, tag_val);
}

/// # Safety
/// `mask[..words]` writable; `prev_mask` null or readable for `words` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_init_batch_mask(
    mask: *mut u64,
    n: c_int,
    prev_mask: *const u64,
) {
    let nu = n.max(0) as usize;
    let words = nu.div_ceil(64);
    // SAFETY: `mask[..words]` writable; optional `prev_mask[..words]` readable.
    let (ms, ps) = unsafe {
        (
            crate::guard::opt_slice_mut(mask, words),
            if prev_mask.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(prev_mask, words))
            },
        )
    };
    init_batch_mask(ms, nu, ps);
}

/// Flat descriptor of one stored rollup for coverage matching (`pg_preagg_b.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRollupCoverDescC {
    pub list: c_int,
    pub ndims: c_int,
    pub dims: *const c_int,
    pub nmeas: c_int,
    pub meas: *const c_int,
}

/// # Safety
/// Descriptor arrays and leaf slices must be valid per caller contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_rollup_covers(
    rollups: *const SiftRollupCoverDescC,
    nrollups: c_int,
    need_all: bool,
    need_meas_leaf: *const c_int,
    need_meas_minmax: *const bool,
    nneed_meas: c_int,
    query_leaves: *const c_int,
    nquery_leaves: c_int,
) -> bool {
    // SAFETY: slices valid per caller contract.
    let (rs, nml, nmm, qls) = unsafe {
        (
            crate::guard::opt_slice(rollups, nrollups.max(0) as usize),
            crate::guard::opt_slice(need_meas_leaf, nneed_meas.max(0) as usize),
            crate::guard::opt_slice(need_meas_minmax, nneed_meas.max(0) as usize),
            crate::guard::opt_slice(query_leaves, nquery_leaves.max(0) as usize),
        )
    };
    let mut r_refs = Vec::with_capacity(rs.len());
    for r in rs {
        // SAFETY: `r.dims` and `r.meas` cover `r.ndims` and `r.nmeas` entries.
        let (ds, ms) = unsafe {
            (
                crate::guard::opt_slice(r.dims, r.ndims.max(0) as usize),
                crate::guard::opt_slice(r.meas, r.nmeas.max(0) as usize),
            )
        };
        r_refs.push(RollupMetaRef {
            list: r.list,
            dims: ds,
            meas: ms,
        });
    }
    let need_pairs: Vec<(i32, bool)> = nml.iter().copied().zip(nmm.iter().copied()).collect();
    rollup_spec_covers(&r_refs, need_all, &need_pairs, qls)
}
