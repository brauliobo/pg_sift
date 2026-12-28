use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::state::{alloc_copy_host, opt_slice};
use core::cell::RefCell;
use core::ffi::c_void;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::{
    DualExclCand, PartRunSlot, SolveParBuildBudgetArgs, base_bins_match, count_distinct_i64,
    select_dual_excl_leaf, solve_par_build_budget, sum_part_runs_rows,
};
use sift_f2_scope_store::cur_bridge_alg::{
    BridgeHoldStack, PairBtreeCand, PairBtreeChoice, RingMemo, SnapshotFieldsEqualArgs,
    diff_superseded_cow_spans, extents_overlap_range, find_duplicate_hop, propagate_bridge_named,
    select_pair_btree, snapshot_fields_equal,
};
#[inline]
const fn to_mm(c: CSiftMeasMask) -> MeasMask {
    MeasMask::new(c.w[0], c.w[1])
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CDualExclCand {
    pub leaf: i16,
    pub is_ts: bool,
    pub pad: [u8; 5],
    pub nrows: u64,
    pub nnull: u64,
}
pub(crate) fn sift_rs_f2b_select_dual_excl(cands: &[CDualExclCand]) -> i16 {
    let cs: Vec<DualExclCand> = cands
        .iter()
        .map(|c| DualExclCand {
            leaf: c.leaf,
            is_ts: c.is_ts,
            nrows: c.nrows,
            nnull: c.nnull,
        })
        .collect();
    select_dual_excl_leaf(&cs)
}
pub(crate) fn sift_rs_f2b_distinct_i64_count(vals: &[i64]) -> u32 {
    count_distinct_i64(vals)
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartRunSlot {
    pub part_gen: u64,
    pub slot_idx: u32,
    pub phys_first: u32,
    pub ng: u32,
    pub pad: u32,
}
fn run_slot(s: &CPartRunSlot) -> PartRunSlot {
    PartRunSlot {
        slot_idx: s.slot_idx,
        part_gen: s.part_gen,
        phys_first: s.phys_first,
        ng: s.ng,
    }
}
pub(crate) unsafe fn sift_rs_f2b_sum_part_runs_rows(
    slots: &[CPartRunSlot],
    shape_cb: unsafe fn(*mut c_void, u32, *mut u32, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    gran_cb: unsafe fn(*mut c_void, u32, u32, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    cb_arg: *mut c_void,
    rows_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let list: Vec<PartRunSlot> = slots.iter().map(run_slot).collect();
        let first_err: RefCell<Option<sift_host::SiftError>> = RefCell::new(None);
        let total = sum_part_runs_rows(
            &list,
            |slot_idx| {
                if first_err.borrow().is_some() {
                    return (0, 0);
                }
                let (mut ng, mut rows) = (0u32, 0u64);
                let mut eb = SiftErrBuf::default();
                let st = shape_cb(cb_arg, slot_idx, &mut ng, &mut rows, &mut eb);
                if let Err(e) = crate::scope::store::status_to_err(st, &eb) {
                    *first_err.borrow_mut() = Some(e);
                    return (0, 0);
                }
                (ng, rows)
            },
            |slot_idx, g| {
                if first_err.borrow().is_some() {
                    return 0;
                }
                let mut rows = 0u64;
                let mut eb = SiftErrBuf::default();
                let st = gran_cb(cb_arg, slot_idx, g, &mut rows, &mut eb);
                if let Err(e) = crate::scope::store::status_to_err(st, &eb) {
                    *first_err.borrow_mut() = Some(e);
                    return 0;
                }
                rows
            },
        );
        if let Some(e) = first_err.into_inner() {
            return Err(e);
        }
        *rows_out = total;
        Ok(())
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CParBudgetOut {
    pub found: bool,
    pub pad: [u8; 3],
    pub nworkers: i32,
    pub handoff_bytes: u64,
    pub merge_handoff_bytes: u64,
    pub share: usize,
    pub merge_share: usize,
}
pub(crate) struct SiftRsF2bSolveParBudgetArgs<'a0> {
    pub(crate) max_np: u32,
    pub(crate) budget: usize,
    pub(crate) held: usize,
    pub(crate) slice_min: usize,
    pub(crate) sort_bytes: usize,
    pub(crate) obj_limit: u64,
    pub(crate) nkeys: u32,
    pub(crate) key_bytes_per_key: u64,
    pub(crate) spill_blk: u64,
    pub(crate) base_layout_bytes: usize,
    pub(crate) handoff_len_size: usize,
    pub(crate) builder_part: u64,
    pub(crate) out: &'a0 mut CParBudgetOut,
}
pub(crate) fn sift_rs_f2b_solve_par_budget(
    SiftRsF2bSolveParBudgetArgs {
        max_np,
        budget,
        held,
        slice_min,
        sort_bytes,
        obj_limit,
        nkeys,
        key_bytes_per_key,
        spill_blk,
        base_layout_bytes,
        handoff_len_size,
        builder_part,
        out,
    }: SiftRsF2bSolveParBudgetArgs<'_>,
) {
    let sol = solve_par_build_budget(SolveParBuildBudgetArgs {
        max_np,
        budget,
        held,
        slice_min,
        sort_bytes,
        obj_limit,
        nkeys,
        key_bytes_per_key,
        spill_blk,
        base_layout_bytes,
        handoff_len_size,
        builder_part,
    });
    *out = match sol {
        Some(s) => CParBudgetOut {
            found: true,
            pad: [0; 3],
            nworkers: s.nworkers,
            handoff_bytes: s.handoff_bytes,
            merge_handoff_bytes: s.merge_handoff_bytes,
            share: s.share,
            merge_share: s.merge_share,
        },
        None => CParBudgetOut::default(),
    };
}
pub(crate) unsafe fn sift_rs_f2b_base_bins_match(
    has_meta_bins: bool,
    meta_mask: CSiftMeasMask,
    meta_cuts: *const [f64; 2],
    base_mask: CSiftMeasMask,
    base_cuts: *const [f64; 2],
    nmeas: u32,
) -> bool {
    unsafe {
        base_bins_match(
            has_meta_bins,
            to_mm(meta_mask),
            opt_slice(meta_cuts, nmeas as usize),
            to_mm(base_mask),
            opt_slice(base_cuts, nmeas as usize),
            nmeas as usize,
        )
    }
}
pub(crate) fn sift_rs_f2b_extents_overlap(
    extents_pairs: &[[u32; 2]],
    start: u32,
    nblocks: u32,
) -> bool {
    let pairs: Vec<(u32, u32)> = extents_pairs.iter().map(|p| (p[0], p[1])).collect();
    extents_overlap_range(&pairs, start, nblocks)
}
pub(crate) unsafe fn sift_rs_f2b_bridge_propagate_named(
    old_ptrs: &[*const u64],
    old_lens: &[u32],
    new_ptrs: &[*const u64],
    new_lens: &[u32],
    named: &mut [bool],
    n: u32,
    max_hops: u32,
) {
    let nu = n as usize;
    if nu == 0 {
        return;
    }
    unsafe {
        let ops = old_ptrs;
        let ols = old_lens;
        let nps = new_ptrs;
        let nls = new_lens;
        let old_slices: Vec<&[u64]> = (0..nu)
            .map(|i| opt_slice(ops[i], ols[i] as usize))
            .collect();
        let new_slices: Vec<&[u64]> = (0..nu)
            .map(|i| opt_slice(nps[i], nls[i] as usize))
            .collect();
        let named_s = named;
        propagate_bridge_named(&old_slices, &new_slices, named_s, max_hops as usize);
    }
}
type BtreeMemoKey = (u32, u32, i16, i16);
type BtreeMemoVal = (u32, u32, u32);
sift_pg_base::pg_backend_local! {
    static BRIDGE_HOLDS: RefCell<BridgeHoldStack> = RefCell::new(BridgeHoldStack::new(64));
    static BTREE_MEMO: RefCell<RingMemo<BtreeMemoKey, BtreeMemoVal, 8>> =
        RefCell::new(RingMemo::new());
}
pub(crate) fn sift_rs_f2b_bhold_has_room() -> bool {
    BRIDGE_HOLDS.with(|h| h.borrow().has_room())
}
pub(crate) fn sift_rs_f2b_bhold_push(slot: i32) {
    BRIDGE_HOLDS.with(|h| h.borrow_mut().push(slot));
}
pub(crate) fn sift_rs_f2b_bhold_defer(slot: i32, subxid: u32) {
    BRIDGE_HOLDS.with(|h| h.borrow_mut().defer(slot, subxid));
}
pub(crate) fn sift_rs_f2b_bhold_remove(slot: i32) {
    BRIDGE_HOLDS.with(|h| h.borrow_mut().remove(slot));
}
pub(crate) unsafe fn sift_rs_f2b_bhold_drain(out: *mut i32, cap: u32) -> u32 {
    let drained = BRIDGE_HOLDS.with(|h| h.borrow_mut().drain_all());
    let take = drained.len().min(cap as usize);
    if take > 0 {
        unsafe { slice::from_raw_parts_mut(out, take).copy_from_slice(&drained[..take]) };
    }
    take as u32
}
pub(crate) unsafe fn sift_rs_f2b_bhold_subxact(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
    released_out: *mut i32,
    cap: u32,
) -> u32 {
    let rel = BRIDGE_HOLDS.with(|h| h.borrow_mut().on_subxact(is_abort, my_subid, parent_subid));
    let take = rel.len().min(cap as usize);
    if take > 0 {
        unsafe { slice::from_raw_parts_mut(released_out, take).copy_from_slice(&rel[..take]) };
    }
    take as u32
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCowBlockRef {
    pub header_blk: u32,
    pub pad: u32,
    pub part_gen: u64,
}
pub(crate) fn sift_rs_f2b_diff_cow_superseded(
    old_spans: &[CCowBlockRef],

    new_blks: &[u32],

    invalid_blk: u32,
    out_refs: &mut *mut CCowBlockRef,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (os, nb) = (old_spans, new_blks);
    let pairs: Vec<(u32, u64)> = os.iter().map(|r| (r.header_blk, r.part_gen)).collect();
    let diff: Vec<CCowBlockRef> = diff_superseded_cow_spans(&pairs, nb, invalid_blk)
        .into_iter()
        .map(|(header_blk, part_gen)| CCowBlockRef {
            header_blk,
            pad: 0,
            part_gen,
        })
        .collect();
    let ptr = alloc_copy_host(&diff)?;
    *out_refs = ptr;
    *n_out = diff.len() as u32;
    Ok(())
}
pub fn sift_rs_f2b_btree_memo_get(index_oid: u32, rel_oid: u32, member: i16, key: i16) -> u32 {
    BTREE_MEMO.with(|m| {
        m.borrow()
            .find(|&(ix, r, mem, k)| ix == index_oid && r == rel_oid && mem == member && k == key)
            .map_or(0, |(_, _, btree)| btree)
    })
}
#[derive(Debug)]
pub struct SiftRsF2bBtreeMemoPutArgs {
    pub slot: u32,
    pub index_oid: u32,
    pub index_hash: u32,
    pub btree_hash: u32,
    pub rel_oid: u32,
    pub member: i16,
    pub key: i16,
    pub btree_oid: u32,
}
pub fn sift_rs_f2b_btree_memo_put(
    SiftRsF2bBtreeMemoPutArgs {
        slot,
        index_oid,
        index_hash,
        btree_hash,
        rel_oid,
        member,
        key,
        btree_oid,
    }: SiftRsF2bBtreeMemoPutArgs,
) {
    BTREE_MEMO.with(|m| {
        m.borrow_mut().replace(
            slot as usize,
            (index_oid, rel_oid, member, key),
            (index_hash, btree_hash, btree_oid),
        );
    });
}
pub extern "C" fn sift_rs_f2b_btree_memo_inval(hashvalue: u32) {
    BTREE_MEMO.with(|m| {
        m.borrow_mut()
            .invalidate(|_, &(ih, bh, _)| hashvalue == 0 || ih == hashvalue || bh == hashvalue);
    });
}
pub use sift_pg_col::host::types::CPairBtreeCand;
pub unsafe fn sift_rs_f2b_select_pair_btree(
    cands: *const CPairBtreeCand,
    n: u32,
    want_named: bool,
    oid_out: *mut u32,
) -> i32 {
    unsafe {
        let list: Vec<PairBtreeCand> = (opt_slice(cands, n as usize))
            .iter()
            .map(|c| PairBtreeCand {
                oid: c.oid,
                ok: c.ok,
                named: c.named,
                has_pred: c.has_pred,
                is_unique: c.is_unique,
            })
            .collect();
        match select_pair_btree(&list, want_named) {
            PairBtreeChoice::Selected(oid) => {
                *oid_out = oid;
                0
            }
            PairBtreeChoice::NamedNotValid => 1,
            PairBtreeChoice::NamedNotFound => 2,
            PairBtreeChoice::TwoPartialUnique => 3,
            PairBtreeChoice::TwoPartialNonUnique => 4,
            PairBtreeChoice::NoneFound => 5,
        }
    }
}
#[derive(Debug)]
pub struct SiftRsF2bFindDupHopArgs {
    pub r0: u32,
    pub a0: i16,
    pub b0: i16,
    pub r1: u32,
    pub a1: i16,
    pub b1: i16,
    pub r2: u32,
    pub a2: i16,
    pub b2: i16,
}
pub fn sift_rs_f2b_find_dup_hop(
    SiftRsF2bFindDupHopArgs {
        r0,
        a0,
        b0,
        r1,
        a1,
        b1,
        r2,
        a2,
        b2,
    }: SiftRsF2bFindDupHopArgs,
) -> i32 {
    find_duplicate_hop([(r0, a0, b0), (r1, a1, b1), (r2, a2, b2)]).map_or(-1, |i| i as i32)
}
pub(crate) struct SiftRsF2bSnapshotSameArgs {
    pub(crate) a_xmin: u32,
    pub(crate) a_xmax: u32,
    pub(crate) a_curcid: u32,
    pub(crate) a_suboverflowed: bool,
    pub(crate) a_xip: *const u32,
    pub(crate) a_xcnt: u32,
    pub(crate) a_subxip: *const u32,
    pub(crate) a_subxcnt: i32,
    pub(crate) b_xmin: u32,
    pub(crate) b_xmax: u32,
    pub(crate) b_curcid: u32,
    pub(crate) b_suboverflowed: bool,
    pub(crate) b_xip: *const u32,
    pub(crate) b_xcnt: u32,
    pub(crate) b_subxip: *const u32,
    pub(crate) b_subxcnt: i32,
}
pub(crate) unsafe fn sift_rs_f2b_snapshot_same(
    SiftRsF2bSnapshotSameArgs {
        a_xmin,
        a_xmax,
        a_curcid,
        a_suboverflowed,
        a_xip,
        a_xcnt,
        a_subxip,
        a_subxcnt,
        b_xmin,
        b_xmax,
        b_curcid,
        b_suboverflowed,
        b_xip,
        b_xcnt,
        b_subxip,
        b_subxcnt,
    }: SiftRsF2bSnapshotSameArgs,
) -> bool {
    if a_subxcnt != b_subxcnt || a_xcnt != b_xcnt {
        return false;
    }
    let sx = a_subxcnt.max(0) as usize;
    unsafe {
        snapshot_fields_equal(SnapshotFieldsEqualArgs {
            a_xmin,
            a_xmax,
            a_curcid,
            a_suboverflowed,
            a_xip: opt_slice(a_xip, a_xcnt as usize),
            a_subxip: opt_slice(a_subxip, sx),
            b_xmin,
            b_xmax,
            b_curcid,
            b_suboverflowed,
            b_xip: opt_slice(b_xip, b_xcnt as usize),
            b_subxip: opt_slice(b_subxip, sx),
        })
    }
}
