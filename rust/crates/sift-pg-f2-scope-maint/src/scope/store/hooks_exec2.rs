use super::state::alloc_copy_host;
pub use crate::f2::scope::store::absorb::CSiftScopeAbsorbedCell;
pub use crate::f2::scope::store::common::CScopePartitionV3;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::scope::store::chunk::tree_types::CScopeChunkExtent;
use core::ptr;
use sift_f2_scope_store::hooks_exec2::{
    AbsorbedCellRec, CowExtentRef, V3ManifestItem, V3PartDirItem, absorb_fresh_dead_rows,
    build_obj_from_meta_flat, classify_readiness_retired, cow_select_unretained_extents,
    diff_absorbed_cells, is_plain_measure_leaf, match_granule_member_batch,
    pair_pages_index_layout, pair_share_scan_stats, plan_v3_partition_scan, sort_dedup_member_keys,
    verify_absorbed_subset,
};
impl From<&CScopePartitionV3> for V3PartDirItem {
    fn from(c: &CScopePartitionV3) -> Self {
        Self {
            partition_id: c.partition_id,
            generation_runs_off: c.generation_runs_off,
            generation_runs_count: c.generation_runs_count,
        }
    }
}
pub use crate::f2::scope::store::common::CSiftScopeMemberKey;
#[derive(Copy, Clone, Debug, Default)]
pub struct V3ManifestItemC {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub total_rows: u64,
    pub nparts: u32,
    pub at_watermark: bool,
    pub pad: [u8; 3],
}
impl From<&V3ManifestItemC> for V3ManifestItem {
    fn from(c: &V3ManifestItemC) -> Self {
        Self {
            part_id: c.part_id,
            manifest_gen: c.manifest_gen,
            total_rows: c.total_rows,
            nparts: c.nparts,
            at_watermark: c.at_watermark,
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct V3ReadBatchC {
    pub runs_off: u64,
    pub runs_cnt: u32,
    pub pad: u32,
}
unsafe fn converted<C, T: for<'a> From<&'a C>>(items: *const C, n: u32) -> Vec<T> {
    let items = unsafe { opt_slice(items, n as usize) };
    items.iter().map(T::from).collect()
}
fn c_to_abs_cell(c: CSiftScopeAbsorbedCell) -> AbsorbedCellRec {
    AbsorbedCellRec {
        granule: c.granule,
        row: c.row,
        attnum: c.attnum,
        flags: c.flags,
        val: c.val as i64,
    }
}
pub(crate) unsafe fn sift_rs_f2b_absorb_fresh_rows(
    dg_rows: *const u16,
    dg_settled: &[bool],
    ndg: u32,
    absorbed_old: &[u16],

    inject_live: bool,
    out_rows: *mut u16,
) -> u32 {
    unsafe {
        let (dr, ds, ao) = (opt_slice(dg_rows, ndg as usize), dg_settled, absorbed_old);
        let fresh = absorb_fresh_dead_rows(dr, ds, ao, inject_live);
        if !fresh.is_empty() {
            opt_slice_mut(out_rows, fresh.len()).copy_from_slice(&fresh);
        }
        fresh.len() as u32
    }
}
pub(crate) fn sift_rs_f2b_verify_absorbed_subset(
    absorbed: &[u16],

    dg_rows: &[u16],

    bad_row_out: &mut u16,
) -> bool {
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

    moved_out: &mut *mut u64,
    nmoved_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (oc, nc) = (old_cells, new_cells);
    let ov: Vec<AbsorbedCellRec> = oc.iter().copied().map(c_to_abs_cell).collect();
    let nv: Vec<AbsorbedCellRec> = nc.iter().copied().map(c_to_abs_cell).collect();
    let mv = diff_absorbed_cells(&ov, &nv);
    let ptr_out = if mv.is_empty() {
        ptr::null_mut()
    } else {
        alloc_copy_host(&mv)?
    };
    *moved_out = ptr_out;
    *nmoved_out = mv.len() as u32;
    Ok(())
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
    sl.iter()
        .map(|e| CowExtentRef {
            chunk_gen: e.chunk_gen,
            len: e.len,
            header_blk: e.header_blk,
        })
        .collect()
}
pub(crate) struct SiftRsF2bCowUnretainedExtentsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) extents: &'a0 [CScopeChunkExtent],
    pub(crate) keep: &'a1 [CScopeChunkExtent],
    pub(crate) owned_only: bool,
    pub(crate) owner_gen: u64,
    pub(crate) part_gen: u64,
    pub(crate) first_gen: u64,
    pub(crate) idx_out: &'a2 mut *mut u32,
    pub(crate) nidx_out: &'a3 mut u32,
}
pub(crate) fn sift_rs_f2b_cow_unretained_extents(
    SiftRsF2bCowUnretainedExtentsArgs {
        extents,
        keep,
        owned_only,
        owner_gen,
        part_gen,
        first_gen,
        idx_out,
        nidx_out,
    }: SiftRsF2bCowUnretainedExtentsArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let (ex, kp) = (extents, keep);
    let ev = ext_slice_to_refs(ex);
    let kv = ext_slice_to_refs(kp);
    let drop = cow_select_unretained_extents(&ev, &kv, owned_only, owner_gen, part_gen, first_gen);
    let ptr_out = if drop.is_empty() {
        ptr::null_mut()
    } else {
        alloc_copy_host(&drop)?
    };
    *idx_out = ptr_out;
    *nidx_out = drop.len() as u32;
    Ok(())
}
pub(crate) struct SiftRsF2bV3ScanPlanArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) pdirs: *const CScopePartitionV3,
    pub(crate) npd: u32,
    pub(crate) mr: *const V3ManifestItemC,
    pub(crate) nmr: u32,
    pub(crate) force_pids: *const u64,
    pub(crate) nfp: u32,
    pub(crate) l2_only: bool,
    pub(crate) max_part_gen: u64,
    pub(crate) mr_dirty_out: *mut bool,
    pub(crate) batches_out: &'a0 mut *mut V3ReadBatchC,
    pub(crate) nbatches_out: &'a1 mut u32,
    pub(crate) total_runs_out: &'a2 mut u32,
    pub(crate) dirty_parts_out: &'a3 mut u32,
    pub(crate) skipped_parts_out: &'a4 mut u32,
    pub(crate) dirty_nman_out: &'a5 mut u32,
    pub(crate) skipped_rows_out: &'a6 mut u64,
    pub(crate) skipped_nparts_out: &'a7 mut u64,
}
pub(crate) unsafe fn sift_rs_f2b_v3_scan_plan(
    SiftRsF2bV3ScanPlanArgs {
        pdirs,
        npd,
        mr,
        nmr,
        force_pids,
        nfp,
        l2_only,
        max_part_gen,
        mr_dirty_out,
        batches_out,
        nbatches_out,
        total_runs_out,
        dirty_parts_out,
        skipped_parts_out,
        dirty_nman_out,
        skipped_rows_out,
        skipped_nparts_out,
    }: SiftRsF2bV3ScanPlanArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pds, mrs, fp_sl) = (
            converted::<_, V3PartDirItem>(pdirs, npd),
            converted::<_, V3ManifestItem>(mr, nmr),
            opt_slice(force_pids, nfp as usize),
        );
        let plan = plan_v3_partition_scan(&pds, &mrs, fp_sl, l2_only, max_part_gen);
        let batches: Vec<V3ReadBatchC> = plan
            .read_batches
            .iter()
            .map(|&(off, cnt)| V3ReadBatchC {
                runs_off: off,
                runs_cnt: cnt,
                pad: 0,
            })
            .collect();
        let bptr = if batches.is_empty() {
            ptr::null_mut()
        } else {
            alloc_copy_host(&batches)?
        };
        if nmr > 0 {
            opt_slice_mut(mr_dirty_out, nmr as usize).copy_from_slice(&plan.mr_dirty);
        }
        *batches_out = bptr;
        *nbatches_out = batches.len() as u32;
        *total_runs_out = plan.total_runs;
        *dirty_parts_out = plan.dirty_parts;
        *skipped_parts_out = plan.skipped_parts;
        *dirty_nman_out = plan.dirty_nman;
        *skipped_rows_out = plan.skipped_rows;
        *skipped_nparts_out = plan.skipped_nparts;
        Ok(())
    }
}
pub(crate) fn sift_rs_f2b_sort_dedup_mkeys(pairs: &mut [CSiftScopeMemberKey], n: u32) -> u32 {
    if n == 0 || pairs.is_empty() {
        return 0;
    }
    let sl = pairs;
    let mut vec: Vec<(i64, i64)> = sl.iter().map(|p| (p.member, p.key)).collect();
    let u = sort_dedup_member_keys(&mut vec);
    for (i, &(m, k)) in vec[..u].iter().enumerate() {
        sl[i] = CSiftScopeMemberKey { member: m, key: k };
    }
    u as u32
}
pub(crate) unsafe fn sift_rs_f2b_obj_from_meta_flat(
    live_members: &[i64],

    live_offsets: &[u64],
    live_ords: &[u32],

    live_keys: &[i64],

    changed_sorted: &[i64],

    old_pairs: &[CSiftScopeMemberKey],

    flat_out: *mut CSiftScopeMemberKey,
) -> u64 {
    unsafe {
        let (lm, lo, lord, lk, ch, op) = (
            live_members,
            live_offsets,
            live_ords,
            live_keys,
            changed_sorted,
            old_pairs,
        );
        let op_t: Vec<(i64, i64)> = op.iter().map(|p| (p.member, p.key)).collect();
        let flat = build_obj_from_meta_flat(lm, lo, lord, lk, ch, &op_t);
        if !flat.is_empty() {
            let dst = opt_slice_mut(flat_out, flat.len());
            for (i, &(m, k)) in flat.iter().enumerate() {
                dst[i] = CSiftScopeMemberKey { member: m, key: k };
            }
        }
        flat.len() as u64
    }
}
pub(crate) unsafe fn sift_rs_f2b_pair_pages_layout(
    nmembers: u32,
    fan: u32,
    top_out: &mut i32,
    cnt_out: *mut u32,
    base_out: *mut u64,
) {
    let (top, cnt, base) = pair_pages_index_layout(nmembers, fan);
    unsafe {
        *top_out = top;
        opt_slice_mut(cnt_out, 5).copy_from_slice(&cnt);
        opt_slice_mut(base_out, 5).copy_from_slice(&base);
    }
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
pub(crate) struct SiftRsF2bMatchMemberBatchArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) members_query: &'a0 [i64],
    pub(crate) r_member: &'a1 [i64],
    pub(crate) r_member_null: &'a2 [u8],
    pub(crate) r_excluded: *const u8,
    pub(crate) nrows: u32,
    pub(crate) gone_sorted: &'a3 [u16],
    pub(crate) sm_out: *mut i64,
    pub(crate) rw_out: *mut u16,
    pub(crate) ow_out: *mut u16,
}
pub(crate) unsafe fn sift_rs_f2b_match_member_batch(
    SiftRsF2bMatchMemberBatchArgs {
        members_query,
        r_member,
        r_member_null,
        r_excluded,
        nrows,
        gone_sorted,
        sm_out,
        rw_out,
        ow_out,
    }: SiftRsF2bMatchMemberBatchArgs<'_, '_, '_, '_>,
) -> u32 {
    unsafe {
        let nr = nrows as usize;
        let (mq, rm, rmn, rex, gn) = (
            members_query,
            r_member,
            r_member_null,
            if r_excluded.is_null() {
                None
            } else {
                Some(opt_slice(r_excluded, nr))
            },
            gone_sorted,
        );
        let (sm, rw, ow) = match_granule_member_batch(mq, rm, rmn, rex, gn);
        if !sm.is_empty() {
            opt_slice_mut(sm_out, sm.len()).copy_from_slice(&sm);
            opt_slice_mut(rw_out, rw.len()).copy_from_slice(&rw);
            opt_slice_mut(ow_out, ow.len()).copy_from_slice(&ow);
        }
        sm.len() as u32
    }
}
pub(crate) unsafe fn sift_rs_f2b_readiness_retired(
    live_gens: &[u64],

    meta_gens: &[u64],

    npartitions: i32,
    ret_out: *mut u64,
    nret_out: &mut u32,
) -> bool {
    unsafe {
        let (lg, mg) = (live_gens, meta_gens);
        let (ret, need) = classify_readiness_retired(lg, mg, npartitions);
        if !ret.is_empty() {
            opt_slice_mut(ret_out, ret.len()).copy_from_slice(&ret);
        }
        *nret_out = ret.len() as u32;
        need
    }
}
