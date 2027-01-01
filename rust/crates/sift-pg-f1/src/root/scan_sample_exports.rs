use crate::bm25::SiftSegEntry;
use crate::guard::opt_slice;
use crate::root::c_logic_exports::RollupReqC;
use core::ffi::{CStr, c_int};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_f1_col::engine_logic::{
    RollupMetaRef, dict_count_cmp_op, filter_json_type_bits, init_batch_mask, pred_cmp_op_name, rollup_spec_covers,
    scatter_json_type_tag,
};
use sift_f1_col::scan_filters::{
    rollup_count_db_reqs, rollup_drop_busy_for_db, rollup_new_gen, rollup_release_worker_slot,
};
/* ---- rowfile.c ---- */
/* ---- scan/pg2.c ---- */
/* ---- rollup.c ---- */
pub fn sift_rs_col_rollup_new_gen(before: &[SiftSegEntry], after: &[SiftSegEntry]) -> u64 {
    let bg: Vec<u64> = before.iter().map(|s| s.seg_gen).collect();
    let ag: Vec<(u64, bool)> = after.iter().map(|s| (s.seg_gen, s.kind == SIFT_SEG_IMMUTABLE)).collect();
    rollup_new_gen(&bg, &ag)
}
pub(crate) fn sift_rs_col_rollup_count_db(reqs: &[RollupReqC], db: u32, waiting_out: &mut c_int, busy_out: &mut c_int) {
    let s = reqs;
    let pairs: Vec<(u32, bool)> = s.iter().map(|r| (r.db, r.busy)).collect();
    let (w, b) = rollup_count_db_reqs(&pairs, db);
    *waiting_out = w;
    *busy_out = b;
}
pub(crate) fn sift_rs_col_rollup_drop_busy(reqs: &mut [RollupReqC], nreq_io: &mut c_int, db: u32) -> i64 {
    let mut n = (*nreq_io).max(0) as usize;
    let n_clamped = n.min(reqs.len());
    n = n_clamped;
    let skipped = rollup_drop_busy_for_db(&mut reqs[..n_clamped], &mut n, db, |r| (r.db, r.busy, r.units));
    *nreq_io = n as i32;
    skipped
}
pub fn sift_rs_col_rollup_release_worker(
    worker_db: &mut [u32],
    last_launch: &mut [i64],
    nworkers_io: &mut c_int,
    db: u32,
) {
    let mw = worker_db.len().min(last_launch.len());
    if mw == 0 {
        return;
    }
    let mut nw = (*nworkers_io).max(0) as usize;
    rollup_release_worker_slot(&mut worker_db[..mw], &mut last_launch[..mw], &mut nw, mw, db);
    *nworkers_io = nw as i32;
}
/* ---- f1_engine/{pg_preagg_a.c,pg_preagg_b.c,pg_misc_a.c} ---- */
pub fn sift_rs_eng_pred_cmp_op_name(name: Option<&CStr>) -> c_int {
    name.map_or(0, |s| pred_cmp_op_name(s.to_bytes()))
}
pub fn sift_rs_eng_dc_cmp_op(name: Option<&CStr>, is_c_collate: bool) -> c_int {
    name.map_or(0, |s| dict_count_cmp_op(s.to_bytes(), is_c_collate))
}
pub fn sift_rs_eng_filter_json_types(bits: &mut [u64], tags: &[u8], test_masks: &[u32], types: u32) -> bool {
    let (bs, ts, ms) = (bits, tags, test_masks);
    filter_json_type_bits(bs, ts, ms, types)
}
pub fn sift_rs_eng_scatter_json_tag(bits: &[u64], jtag: &mut [u8], tag_val: u8) {
    let (bs, jt) = (bits, jtag);
    scatter_json_type_tag(bs, jt, tag_val);
}
pub fn sift_rs_eng_init_batch_mask(mask: &mut [u64], n: c_int, prev_mask: Option<&[u64]>) {
    let nu = n.max(0) as usize;
    let words = nu.div_ceil(64).min(mask.len());
    init_batch_mask(&mut mask[..words], nu, prev_mask.map(|p| &p[..words.min(p.len())]));
}
#[derive(Copy, Clone, Debug)]
pub struct SiftRollupCoverDescC {
    pub list: c_int,
    pub ndims: c_int,
    pub dims: *const c_int,
    pub nmeas: c_int,
    pub meas: *const c_int,
}
pub unsafe fn sift_rs_eng_rollup_covers(
    rs: &[SiftRollupCoverDescC],
    need_all: bool,
    nml: &[c_int],
    nmm: &[bool],
    qls: &[c_int],
) -> bool {
    unsafe {
        let mut r_refs = Vec::with_capacity(rs.len());
        for r in rs {
            let (ds, ms) = (opt_slice(r.dims, r.ndims.max(0) as usize), opt_slice(r.meas, r.nmeas.max(0) as usize));
            r_refs.push(RollupMetaRef { list: r.list, dims: ds, meas: ms });
        }
        let need_pairs: Vec<(i32, bool)> = nml.iter().copied().zip(nmm.iter().copied()).collect();
        rollup_spec_covers(&r_refs, need_all, &need_pairs, qls)
    }
}
