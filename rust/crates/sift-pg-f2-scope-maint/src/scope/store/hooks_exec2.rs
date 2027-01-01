pub use crate::f2::scope::store::absorb::CSiftScopeAbsorbedCell;
pub use crate::f2::scope::store::common::CSiftScopeMemberKey;
use crate::scope::store::chunk::tree_types::CScopeChunkExtent;
use sift_f2_scope_store::hooks_exec2::{
    AbsorbedCellRec, CowExtentRef, build_obj_from_meta_flat, cow_select_unretained_extents, diff_absorbed_cells,
    is_plain_measure_leaf, pair_share_scan_stats, verify_absorbed_subset,
};
fn c_to_abs_cell(c: CSiftScopeAbsorbedCell) -> AbsorbedCellRec {
    AbsorbedCellRec { granule: c.granule, row: c.row, attnum: c.attnum, flags: c.flags, val: c.val as i64 }
}
pub(crate) fn sift_rs_f2b_verify_absorbed_subset(absorbed: &[u16], dg_rows: &[u16], bad_row_out: &mut u16) -> bool {
    let (ab, dg) = (absorbed, dg_rows);
    match verify_absorbed_subset(ab, dg) {
        None => true,
        Some(bad) => {
            *bad_row_out = bad;
            false
        }
    }
}
pub(crate) fn sift_rs_f2b_diff_absorbed_cells(
    old_cells: &[CSiftScopeAbsorbedCell],

    new_cells: &[CSiftScopeAbsorbedCell],
) -> Vec<u64> {
    let (oc, nc) = (old_cells, new_cells);
    let ov: Vec<AbsorbedCellRec> = oc.iter().copied().map(c_to_abs_cell).collect();
    let nv: Vec<AbsorbedCellRec> = nc.iter().copied().map(c_to_abs_cell).collect();
    diff_absorbed_cells(&ov, &nv)
}
pub(crate) fn sift_rs_f2b_plain_meas_leaf(
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    excl_leaf: i32,
    rl: &[i32],
    dl: &[i32],
) -> bool {
    is_plain_measure_leaf(leaf, member_leaf, time_leaf, excl_leaf, rl, dl)
}
fn ext_slice_to_refs(sl: &[CScopeChunkExtent]) -> Vec<CowExtentRef> {
    sl.iter().map(|e| CowExtentRef { chunk_gen: e.chunk_gen, len: e.len, header_blk: e.header_blk }).collect()
}
pub(crate) fn sift_rs_f2b_cow_unretained_extents(
    extents: &[CScopeChunkExtent],
    keep: &[CScopeChunkExtent],
    owned_only: bool,
    owner_gen: u64,
    part_gen: u64,
    first_gen: u64,
) -> Vec<u32> {
    cow_select_unretained_extents(
        &ext_slice_to_refs(extents),
        &ext_slice_to_refs(keep),
        owned_only,
        owner_gen,
        part_gen,
        first_gen,
    )
}
pub(crate) fn sift_rs_f2b_sort_dedup_mkeys(pairs: &mut [CSiftScopeMemberKey], n: u32) -> u32 {
    if n == 0 || pairs.is_empty() {
        return 0;
    }
    let sl = pairs;
    let mut vec: Vec<(i64, i64)> = sl.iter().map(|p| (p.member, p.key)).collect();
    let u = sift_abi::sorted::sort_dedup(&mut vec);
    for (i, &(m, k)) in vec[..u].iter().enumerate() {
        sl[i] = CSiftScopeMemberKey { member: m, key: k };
    }
    u as u32
}
use crate::cube::abi::SiftScopeMemberKeyC;
pub(crate) fn sift_rs_f2b_obj_from_meta_flat(
    members: &[i64],
    offsets: &[u64],
    ords: &[u32],
    keys: &[i64],
    changed: &[i64],
    old: &[SiftScopeMemberKeyC],
) -> Vec<SiftScopeMemberKeyC> {
    let pairs: Vec<_> = old.iter().map(|p| (p.member, p.key)).collect();
    build_obj_from_meta_flat(members, offsets, ords, keys, changed, &pairs)
        .into_iter()
        .map(|(member, key)| SiftScopeMemberKeyC { member, key })
        .collect()
}
pub(crate) fn sift_rs_f2b_pair_share_stats(
    offsets: &[u64],

    ords: &[u32],

    nsingle_out: &mut u32,
    repeat_out: &mut bool,
) {
    let (off, ord) = (offsets, ords);
    let (ns, rep) = pair_share_scan_stats(off, ord);
    *nsingle_out = ns;
    *repeat_out = rep;
}
