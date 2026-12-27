use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::state::{alloc_copy_host, opt_slice};
use core::cell::RefCell;
use core::ffi::c_void;
use core::slice;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::{
    DualExclCand, PartRunSlot, apportion_granule_pages, base_bins_match, count_distinct_i64,
    select_dual_excl_leaf, solve_par_build_budget, sum_part_runs_rows,
};
use sift_f2_scope_store::cur_bridge_alg::{
    BridgeHoldStack, PairBtreeCand, PairBtreeChoice, RingMemo, delta_journal_answers,
    diff_superseded_cow_spans, extents_overlap_range, find_duplicate_hop, part_dv_signature,
    propagate_bridge_named, select_pair_btree, snapshot_fields_equal, stored_share_ratio,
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
pub(crate) unsafe fn sift_rs_f2b_select_dual_excl(cands: *const CDualExclCand, n: u32) -> i16 {
    let cs: Vec<DualExclCand> = unsafe { opt_slice(cands, n as usize) }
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
pub(crate) unsafe fn sift_rs_f2b_distinct_i64_count(vals: *const i64, n: u32) -> u32 {
    count_distinct_i64(unsafe { opt_slice(vals, n as usize) })
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartRunSlot {
    pub part_gen: u64,
    pub slot_idx: u32,
    pub phys_first: u32,
    pub ng: u32,
    pub pad: u32,
}
pub(crate) unsafe fn sift_rs_f2b_sum_part_runs_rows(
    slots: *const CPartRunSlot,
    n: u32,
    shape_cb: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut u32,
        *mut u64,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    gran_cb: unsafe extern "C" fn(*mut c_void, u32, u32, *mut u64, *mut SiftErrBuf) -> SiftStatus,
    cb_arg: *mut c_void,
    rows_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let list: Vec<PartRunSlot> = opt_slice(slots, n as usize)
            .iter()
            .map(|s| PartRunSlot {
                slot_idx: s.slot_idx,
                part_gen: s.part_gen,
                phys_first: s.phys_first,
                ng: s.ng,
            })
            .collect();
        let first_err: RefCell<Option<sift_host::SiftError>> = RefCell::new(None);
        let total = sum_part_runs_rows(
            &list,
            |slot_idx| {
                if first_err.borrow().is_some() {
                    return (0, 0);
                }
                let (mut ng, mut rows) = (0u32, 0u64);
                let mut eb = SiftErrBuf::zeroed();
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
                let mut eb = SiftErrBuf::zeroed();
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
pub(crate) extern "C" fn sift_rs_f2b_apportion_pages(pages: u64, g: u32, ng: u32) -> u64 {
    apportion_granule_pages(pages, g, ng)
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f2b_solve_par_budget(
    max_np: u32,
    budget: usize,
    held: usize,
    slice_min: usize,
    sort_bytes: usize,
    obj_limit: u64,
    nkeys: u32,
    key_bytes_per_key: u64,
    spill_blk: u64,
    base_layout_bytes: usize,
    handoff_len_size: usize,
    builder_part: u64,
    out: &mut CParBudgetOut,
) {
    let sol = solve_par_build_budget(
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
    );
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
pub(crate) fn sift_rs_f2b_part_dv_sig(
    part_gen: u64,
    dv_blk: u32,
    stream_len: u32,
    dv_gen: u64,
    ndead: u64,
) -> u64 {
    part_dv_signature(part_gen, dv_blk, stream_len, dv_gen, ndead)
}
pub(crate) unsafe fn sift_rs_f2b_extents_overlap(
    extents_pairs: *const [u32; 2],
    n: u32,
    start: u32,
    nblocks: u32,
) -> bool {
    let pairs: Vec<(u32, u32)> = unsafe { opt_slice(extents_pairs, n as usize) }
        .iter()
        .map(|p| (p[0], p[1]))
        .collect();
    extents_overlap_range(&pairs, start, nblocks)
}
pub(crate) unsafe fn sift_rs_f2b_bridge_propagate_named(
    old_ptrs: *const *const u64,
    old_lens: *const u32,
    new_ptrs: *const *const u64,
    new_lens: *const u32,
    named: *mut bool,
    n: u32,
    max_hops: u32,
) {
    let nu = n as usize;
    if nu == 0 {
        return;
    }
    unsafe {
        let ops = slice::from_raw_parts(old_ptrs, nu);
        let ols = slice::from_raw_parts(old_lens, nu);
        let nps = slice::from_raw_parts(new_ptrs, nu);
        let nls = slice::from_raw_parts(new_lens, nu);
        let old_slices: Vec<&[u64]> = (0..nu)
            .map(|i| opt_slice(ops[i], ols[i] as usize))
            .collect();
        let new_slices: Vec<&[u64]> = (0..nu)
            .map(|i| opt_slice(nps[i], nls[i] as usize))
            .collect();
        let named_s = slice::from_raw_parts_mut(named, nu);
        propagate_bridge_named(&old_slices, &new_slices, named_s, max_hops as usize);
    }
}
type BtreeMemoKey = (u32, u32, i16, i16);
type BtreeMemoVal = (u32, u32, u32);
thread_local! {
    static BRIDGE_HOLDS: RefCell<BridgeHoldStack> = RefCell::new(BridgeHoldStack::new(64));
    static BTREE_MEMO: RefCell<RingMemo<BtreeMemoKey, BtreeMemoVal, 8>> =
        RefCell::new(RingMemo::new());
}
pub(crate) fn sift_rs_f2b_bhold_has_room() -> bool {
    BRIDGE_HOLDS.with(|h| h.borrow().has_room())
}
pub(crate) extern "C" fn sift_rs_f2b_bhold_push(slot: i32) {
    BRIDGE_HOLDS.with(|h| h.borrow_mut().push(slot));
}
pub(crate) extern "C" fn sift_rs_f2b_bhold_defer(slot: i32, subxid: u32) {
    BRIDGE_HOLDS.with(|h| h.borrow_mut().defer(slot, subxid));
}
pub(crate) extern "C" fn sift_rs_f2b_bhold_remove(slot: i32) {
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
pub(crate) fn sift_rs_f2b_stored_share(ready: bool, covered_raw: u64, base_total_rows: u64) -> f64 {
    stored_share_ratio(ready, covered_raw, base_total_rows)
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCowBlockRef {
    pub header_blk: u32,
    pub pad: u32,
    pub part_gen: u64,
}
pub(crate) unsafe fn sift_rs_f2b_diff_cow_superseded(
    old_spans: *const CCowBlockRef,
    nold: u32,
    new_blks: *const u32,
    nnew: u32,
    invalid_blk: u32,
    out_refs: &mut *mut CCowBlockRef,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (os, nb) = unsafe {
        (
            opt_slice(old_spans, nold as usize),
            opt_slice(new_blks, nnew as usize),
        )
    };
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
pub extern "C" fn sift_rs_f2b_btree_memo_get(
    index_oid: u32,
    rel_oid: u32,
    member: i16,
    key: i16,
) -> u32 {
    BTREE_MEMO.with(|m| {
        m.borrow()
            .find(|&(ix, r, mem, k)| ix == index_oid && r == rel_oid && mem == member && k == key)
            .map_or(0, |(_, _, btree)| btree)
    })
}
pub fn sift_rs_f2b_btree_memo_put(
    slot: u32,
    index_oid: u32,
    index_hash: u32,
    btree_hash: u32,
    rel_oid: u32,
    member: i16,
    key: i16,
    btree_oid: u32,
) {
    BTREE_MEMO.with(|m| {
        m.borrow_mut().replace(
            slot as usize,
            (index_oid, rel_oid, member, key),
            (index_hash, btree_hash, btree_oid),
        );
    });
}
#[unsafe(no_mangle)]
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
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_f2b_find_dup_hop(
    r0: u32,
    a0: i16,
    b0: i16,
    r1: u32,
    a1: i16,
    b1: i16,
    r2: u32,
    a2: i16,
    b2: i16,
) -> i32 {
    find_duplicate_hop([(r0, a0, b0), (r1, a1, b1), (r2, a2, b2)]).map_or(-1, |i| i as i32)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_snapshot_same(
    a_xmin: u32,
    a_xmax: u32,
    a_curcid: u32,
    a_suboverflowed: bool,
    a_xip: *const u32,
    a_xcnt: u32,
    a_subxip: *const u32,
    a_subxcnt: i32,
    b_xmin: u32,
    b_xmax: u32,
    b_curcid: u32,
    b_suboverflowed: bool,
    b_xip: *const u32,
    b_xcnt: u32,
    b_subxip: *const u32,
    b_subxcnt: i32,
) -> bool {
    if a_subxcnt != b_subxcnt || a_xcnt != b_xcnt {
        return false;
    }
    let sx = a_subxcnt.max(0) as usize;
    unsafe {
        snapshot_fields_equal(
            a_xmin,
            a_xmax,
            a_curcid,
            a_suboverflowed,
            opt_slice(a_xip, a_xcnt as usize),
            opt_slice(a_subxip, sx),
            b_xmin,
            b_xmax,
            b_curcid,
            b_suboverflowed,
            opt_slice(b_xip, b_xcnt as usize),
            opt_slice(b_subxip, sx),
        )
    }
}
pub(crate) fn sift_rs_f2b_delta_journal_answers(
    why_ok: bool,
    why_overflow: bool,
    nraw: u32,
    parked_cap: u32,
    cap: u32,
) -> bool {
    delta_journal_answers(why_ok, why_overflow, nraw, parked_cap, cap)
}
