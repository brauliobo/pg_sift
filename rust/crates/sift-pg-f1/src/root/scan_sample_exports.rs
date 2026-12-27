use crate::bm25::SiftSegEntry;
use crate::root::c_logic_exports::RollupReqC;
use core::ffi::{CStr, c_char, c_int};
use core::slice;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_f1_col::engine_logic::{
    RollupMetaRef, cal_bin_cells, dict_count_cmp_op, filter_json_type_bits, init_batch_mask,
    pred_cmp_op_name, rollup_spec_covers, scatter_json_type_tag,
};
use sift_f1_col::sample_sets::{arr_set_insert, cube_set_insert, rows_pair_count_cells};
use sift_f1_col::scan_filters::{
    rollup_count_db_reqs, rollup_drop_busy_for_db, rollup_new_gen, rollup_release_worker_slot,
};
/* ---- keycols/pg_sample.c ---- */
pub unsafe fn sift_rs_kc_cube_set_insert(
    set: *mut u64,
    slots: u32,
    seen: &mut u32,
    k: u64,
) -> bool {
    if set.is_null() || slots == 0 {
        return false;
    }
    let (s, sr) = unsafe { (slice::from_raw_parts_mut(set, slots as usize), &mut *seen) };
    cube_set_insert(s, sr, k)
}
pub(crate) unsafe fn sift_rs_kc_rows_pair_count(
    kx: *const u64,
    ky: *const u64,
    rows: u32,
    limit: u32,
    tab: *mut u64,
    slots: u32,
    cells_out: &mut u32,
) -> bool {
    if tab.is_null() || slots == 0 {
        return false;
    }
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
    *cells_out = cells;
    true
}
pub unsafe fn sift_rs_kc_arr_set_add(slot: *mut u64, nslots: u64, n: *mut u64, h: u64) -> bool {
    if slot.is_null() || n.is_null() || nslots == 0 {
        return false;
    }
    let (s, nr) = unsafe { (slice::from_raw_parts_mut(slot, nslots as usize), &mut *n) };
    arr_set_insert(s, nr, h)
}
/* ---- rowfile.c ---- */
/* ---- scan/pg2.c ---- */
/* ---- rollup.c ---- */
pub unsafe fn sift_rs_col_rollup_new_gen(
    before: *const SiftSegEntry,
    nb: c_int,
    after: *const SiftSegEntry,
    na: c_int,
) -> u64 {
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
pub(crate) unsafe extern "C" fn sift_rs_col_rollup_count_db(
    reqs: *const RollupReqC,
    nreq: c_int,
    db: u32,
    waiting_out: *mut c_int,
    busy_out: *mut c_int,
) {
    unsafe {
        let s = crate::guard::opt_slice(reqs, nreq.max(0) as usize);
        let pairs: Vec<(u32, bool)> = s.iter().map(|r| (r.db, r.busy)).collect();
        let (w, b) = rollup_count_db_reqs(&pairs, db);
        sift_pg_base::guard::write_opt(waiting_out, w);
        sift_pg_base::guard::write_opt(busy_out, b);
    }
}
pub(crate) unsafe extern "C" fn sift_rs_col_rollup_drop_busy(
    reqs: *mut RollupReqC,
    nreq_io: *mut c_int,
    db: u32,
) -> i64 {
    unsafe {
        if reqs.is_null() || nreq_io.is_null() {
            return 0;
        }
        let nref = &mut *nreq_io;
        let mut n = (*nref).max(0) as usize;
        let slice = slice::from_raw_parts_mut(reqs, n);
        let skipped = rollup_drop_busy_for_db(slice, &mut n, db, |r| (r.db, r.busy, r.units));
        *nref = n as c_int;
        skipped
    }
}
pub unsafe fn sift_rs_col_rollup_release_worker(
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
pub fn sift_rs_eng_cal_bin_cells(status: c_int, stride_us: i64, origin: i64) -> c_int {
    cal_bin_cells(status, stride_us, origin)
}
pub unsafe fn sift_rs_eng_pred_cmp_op_name(name: *const c_char) -> c_int {
    if name.is_null() {
        return 0;
    }
    pred_cmp_op_name(unsafe { CStr::from_ptr(name) }.to_bytes())
}
pub unsafe fn sift_rs_eng_dc_cmp_op(name: *const c_char, is_c_collate: bool) -> c_int {
    if name.is_null() {
        return 0;
    }
    dict_count_cmp_op(unsafe { CStr::from_ptr(name) }.to_bytes(), is_c_collate)
}
pub unsafe extern "C" fn sift_rs_eng_filter_json_types(
    bits: *mut u64,
    nw: u32,
    tags: *const u8,
    nrow: u32,
    test_masks: *const u32,
    nmasks: u32,
    types: u32,
) -> bool {
    let (bs, ts, ms) = unsafe {
        (
            crate::guard::opt_slice_mut(bits, nw as usize),
            crate::guard::opt_slice(tags, nrow as usize),
            crate::guard::opt_slice(test_masks, nmasks as usize),
        )
    };
    filter_json_type_bits(bs, ts, ms, types)
}
pub unsafe fn sift_rs_eng_scatter_json_tag(
    bits: *const u64,
    nw: u32,
    jtag: *mut u8,
    nrow: u32,
    tag_val: u8,
) {
    let (bs, jt) = unsafe {
        (
            crate::guard::opt_slice(bits, nw as usize),
            crate::guard::opt_slice_mut(jtag, nrow as usize),
        )
    };
    scatter_json_type_tag(bs, jt, tag_val);
}
pub unsafe fn sift_rs_eng_init_batch_mask(mask: *mut u64, n: c_int, prev_mask: *const u64) {
    let nu = n.max(0) as usize;
    let words = nu.div_ceil(64);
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
#[derive(Copy, Clone, Debug)]
pub struct SiftRollupCoverDescC {
    pub list: c_int,
    pub ndims: c_int,
    pub dims: *const c_int,
    pub nmeas: c_int,
    pub meas: *const c_int,
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_rollup_covers(
    rollups: *const SiftRollupCoverDescC,
    nrollups: c_int,
    need_all: bool,
    need_meas_leaf: *const c_int,
    need_meas_minmax: *const bool,
    nneed_meas: c_int,
    query_leaves: *const c_int,
    nquery_leaves: c_int,
) -> bool {
    unsafe {
        let (rs, nml, nmm, qls) = (
            crate::guard::opt_slice(rollups, nrollups.max(0) as usize),
            crate::guard::opt_slice(need_meas_leaf, nneed_meas.max(0) as usize),
            crate::guard::opt_slice(need_meas_minmax, nneed_meas.max(0) as usize),
            crate::guard::opt_slice(query_leaves, nquery_leaves.max(0) as usize),
        );
        let mut r_refs = Vec::with_capacity(rs.len());
        for r in rs {
            let (ds, ms) = (
                crate::guard::opt_slice(r.dims, r.ndims.max(0) as usize),
                crate::guard::opt_slice(r.meas, r.nmeas.max(0) as usize),
            );
            r_refs.push(RollupMetaRef {
                list: r.list,
                dims: ds,
                meas: ms,
            });
        }
        let need_pairs: Vec<(i32, bool)> = nml.iter().copied().zip(nmm.iter().copied()).collect();
        rollup_spec_covers(&r_refs, need_all, &need_pairs, qls)
    }
}
