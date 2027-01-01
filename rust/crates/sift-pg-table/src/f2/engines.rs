use core::ffi::c_int;
pub use sift_abi::ffi::CSiftExtent as CExtent;
use sift_table_am::ddl_vac_engine::{
    CurColSpec, PartColId, analyze_block_granule_range, build_col_map_plan, coalesce_tid_block_runs, ddl_is_time_oid,
};
pub use sift_table_am::f2_engines_abi_types::{CColMapEntry, CCurColSpec, CPartColId};
pub fn sift_rs_f2_ddl_col_map_plan(
    ids: &[CPartColId],
    cur: &[CCurColSpec],
    entries_out: &mut [CColMapEntry],
) -> (Vec<i16>, bool) {
    let pids: Vec<PartColId> = ids.iter().map(PartColId::from).collect();
    let cspecs: Vec<CurColSpec> = cur.iter().map(CurColSpec::from).collect();
    let (entries, lop, has_missing) = build_col_map_plan(&pids, &cspecs);
    for (d, s) in entries_out.iter_mut().zip(&entries) {
        *d = CColMapEntry { phys_col: s.phys_col, phys_kind: s.phys_kind, old_scale: s.old_scale, mode: s.mode };
    }
    (lop, has_missing)
}
pub fn sift_rs_f2_ddl_is_time(typid: u32) -> bool {
    ddl_is_time_oid(typid)
}
pub fn sift_rs_f2_analyze_blk_range(total: u64, blk: u32, nblocks: u32, lo_out: &mut u64, hi_out: &mut u64) -> bool {
    let (lo, hi) = analyze_block_granule_range(total, blk, nblocks);
    *lo_out = lo;
    *hi_out = hi;
    lo < hi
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
