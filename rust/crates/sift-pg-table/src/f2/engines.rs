use core::cell::RefCell;
use core::ffi::{c_int, c_void};
pub use sift_abi::ffi::CSiftExtent as CExtent;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_am::ddl_vac_engine::{
    CurColSpec, F2SnapKey, PartColId, SIFT_DV_MASK_WORDS, analyze_block_granule_range, build_col_map_plan,
    coalesce_tid_block_runs, ddl_is_time_oid, filter_vblock_granule_rows, scan_next_selected, snap_key_matches,
};
pub use sift_table_am::f2_engines_abi_types::{CColMapEntry, CCurColSpec, CPartColId};
use std::collections::HashMap;
sift_pg_base::pg_backend_local! {
    static F2_SNAP_KEYS: RefCell<HashMap<usize, F2SnapKey>> = RefCell::new(HashMap::new());
}
pub unsafe fn sift_rs_f2_ddl_col_map_plan(
    ids: &[CPartColId],
    nids: c_int,
    cur: &[CCurColSpec],

    entries_out: &mut [CColMapEntry],
    leaf_of_phys_out: *mut i16,
    has_missing_out: *mut bool,
) {
    unsafe {
        let (ids_s, cur_s, ent_out, lop_out) =
            (ids, cur, entries_out, opt_slice_mut(leaf_of_phys_out, nids.max(0) as usize));
        let pids: Vec<PartColId> = ids_s.iter().map(PartColId::from).collect();
        let cspecs: Vec<CurColSpec> = cur_s.iter().map(CurColSpec::from).collect();
        let (entries, lop, has_missing) = build_col_map_plan(&pids, &cspecs);
        for (d, s) in ent_out.iter_mut().zip(&entries) {
            *d = CColMapEntry { phys_col: s.phys_col, phys_kind: s.phys_kind, old_scale: s.old_scale, mode: s.mode };
        }
        lop_out.copy_from_slice(&lop);
        sift_pg_base::guard::write_opt(has_missing_out, has_missing);
    }
}
pub fn sift_rs_f2_ddl_is_time(typid: u32) -> bool {
    ddl_is_time_oid(typid)
}
#[derive(Copy, Clone, Debug)]
pub struct F2SnapKeyInput {
    pub has_vis: bool,
    pub snap_type: c_int,
    pub snap_any: c_int,
    pub snap_mvcc: c_int,
    pub xmin: u32,
    pub xmax: u32,
    pub curcid: u32,
    pub xcnt: u32,
    pub subxcnt: i32,
    pub nsub: c_int,
    pub suboverflowed: bool,
    pub own_xid: bool,
    pub serializable: bool,
    pub subid: u32,
    pub xip: *const u32,
    pub subxip: *const u32,
}
pub unsafe fn sift_rs_f2_snap_key_check(fetch_ptr: *const c_void, inp: F2SnapKeyInput) -> bool {
    let F2SnapKeyInput {
        has_vis,
        snap_type,
        snap_any,
        snap_mvcc,
        xmin,
        xmax,
        curcid,
        xcnt,
        subxcnt,
        nsub,
        suboverflowed,
        own_xid,
        serializable,
        subid,
        xip,
        subxip,
    } = inp;
    let mvcc = snap_type == snap_mvcc;
    let mut xids = Vec::new();
    if mvcc {
        let (xs, sxs) = unsafe { (opt_slice(xip, xcnt as usize), opt_slice(subxip, nsub.max(0) as usize)) };
        xids.reserve(xs.len() + sxs.len());
        xids.extend_from_slice(xs);
        xids.extend_from_slice(sxs);
    }
    let cur = F2SnapKey {
        snap_type,
        xmin: if mvcc { xmin } else { 0 },
        xmax: if mvcc { xmax } else { 0 },
        curcid: if mvcc { curcid } else { 0 },
        xcnt: if mvcc { xcnt } else { 0 },
        subxcnt: if mvcc { subxcnt } else { 0 },
        suboverflowed: mvcc && suboverflowed,
        own_xid: mvcc && own_xid,
        serializable: mvcc && serializable,
        subid: if mvcc { subid } else { 0 },
        xids,
    };
    F2_SNAP_KEYS.with(|m| {
        let mut map = m.borrow_mut();
        let key = fetch_ptr as usize;
        if has_vis && snap_key_matches(map.get(&key), &cur, snap_any, snap_mvcc) {
            return true;
        }
        map.insert(key, cur);
        false
    })
}
pub fn sift_rs_f2_snap_key_drop(fetch_ptr: *const c_void) {
    if !fetch_ptr.is_null() {
        F2_SNAP_KEYS.with(|m| {
            m.borrow_mut().remove(&(fetch_ptr as usize));
        });
    }
}
pub unsafe fn sift_rs_f2_scan_next_sel(sel: *const u64, nrows: c_int, cur_r: c_int, step: c_int) -> c_int {
    if sel.is_null() {
        return -1;
    }
    let mut arr = [0u64; SIFT_DV_MASK_WORDS];
    arr.copy_from_slice(unsafe { opt_slice(sel, SIFT_DV_MASK_WORDS) });
    scan_next_selected(&arr, nrows, cur_r, step)
}
pub fn sift_rs_f2_analyze_blk_range(total: u64, blk: u32, nblocks: u32, lo_out: &mut u64, hi_out: &mut u64) -> bool {
    let (lo, hi) = analyze_block_granule_range(total, blk, nblocks);
    *lo_out = lo;
    *hi_out = hi;
    lo < hi
}
pub unsafe fn sift_rs_f2_page_filter_rows(
    tids: *const u64,
    nrows: u16,
    tids_sorted: bool,
    vb: u32,
    want_offs: (*const u16, c_int),
    rows_out: *mut u16,
    offs_out: *mut u16,
) -> c_int {
    let (offs, no) = want_offs;
    let (ts, want, r_out, o_out) = unsafe {
        (
            opt_slice(tids, usize::from(nrows)),
            if offs.is_null() { None } else { Some(opt_slice(offs, no.max(0) as usize)) },
            opt_slice_mut(rows_out, usize::from(nrows)),
            opt_slice_mut(offs_out, usize::from(nrows)),
        )
    };
    let hits = filter_vblock_granule_rows(ts, tids_sorted, vb, want);
    for (i, &(r, o)) in hits.iter().enumerate() {
        r_out[i] = r;
        o_out[i] = o;
    }
    hits.len() as i32
}
pub fn sift_rs_f2_dml_coalesce_tids(tids: &[u64], n: c_int, lo_out: &mut [u64], hi_out: &mut [u64]) -> c_int {
    let _nu = n.max(0) as usize;
    let (ts, lo, hi) = (tids, lo_out, hi_out);
    let runs = coalesce_tid_block_runs(ts);
    for (i, &(l, h)) in runs.iter().enumerate() {
        lo[i] = l;
        hi[i] = h;
    }
    runs.len() as i32
}
