use crate::scope::store::state::opt_slice;
use core::cell::RefCell;
use sift_f2_scope_store::build_scope_alg::{
    DualExclCand, PartRunSlot, count_distinct_i64, select_dual_excl_leaf, sum_part_runs_rows,
};
use sift_f2_scope_store::cur_bridge_alg::{
    BridgeHoldStack, PairBtreeCand, PairBtreeChoice, RingMemo, diff_superseded_cow_spans, extents_overlap_range,
    find_duplicate_hop, select_pair_btree,
};
pub use sift_f2_scope_store::store_build_cur_abi_types::{
    CCowBlockRef, CDualExclCand, CPartRunSlot, SiftRsF2bBtreeMemoPutArgs, SiftRsF2bFindDupHopArgs,
};
use sift_pg_base::backend_cell::StateCell;
pub(crate) fn sift_rs_f2b_select_dual_excl(cands: &[CDualExclCand]) -> i16 {
    let cs: Vec<DualExclCand> =
        cands.iter().map(|c| DualExclCand { leaf: c.leaf, is_ts: c.is_ts, nrows: c.nrows, nnull: c.nnull }).collect();
    select_dual_excl_leaf(&cs)
}
pub(crate) fn sift_rs_f2b_distinct_i64_count(vals: &[i64]) -> u32 {
    count_distinct_i64(vals)
}
fn run_slot(s: &CPartRunSlot) -> PartRunSlot {
    PartRunSlot { slot_idx: s.slot_idx, part_gen: s.part_gen, phys_first: s.phys_first, ng: s.ng }
}
pub(crate) fn sift_rs_f2b_sum_part_runs_rows(
    slots: &[CPartRunSlot],
    shape: impl FnMut(u32) -> (u32, u64),
    granule_rows: impl FnMut(u32, u32) -> u64,
) -> u64 {
    let slots: Vec<_> = slots.iter().map(run_slot).collect();
    sum_part_runs_rows(&slots, shape, granule_rows)
}
pub(crate) fn sift_rs_f2b_extents_overlap(extents_pairs: &[[u32; 2]], start: u32, nblocks: u32) -> bool {
    let pairs: Vec<(u32, u32)> = extents_pairs.iter().map(|p| (p[0], p[1])).collect();
    extents_overlap_range(&pairs, start, nblocks)
}
type BtreeMemoKey = (u32, u32, i16, i16);
type BtreeMemoVal = (u32, u32, u32);
sift_pg_base::pg_backend_local! {
    static BRIDGE_HOLDS: StateCell<BridgeHoldStack> = StateCell::new(BridgeHoldStack::new(64));
    static BTREE_MEMO: RefCell<RingMemo<BtreeMemoKey, BtreeMemoVal, 8>> =
        RefCell::new(RingMemo::new());
}
pub(crate) fn sift_rs_f2b_bhold_has_room() -> bool {
    BRIDGE_HOLDS.with_data(|h| h.has_room())
}
pub(crate) fn sift_rs_f2b_bhold_push(slot: i32) {
    BRIDGE_HOLDS.with_data(|h| h.push(slot));
}
pub(crate) fn sift_rs_f2b_bhold_defer(slot: i32, subxid: u32) {
    BRIDGE_HOLDS.with_data(|h| h.defer(slot, subxid));
}
pub(crate) fn sift_rs_f2b_bhold_remove(slot: i32) {
    BRIDGE_HOLDS.with_data(|h| h.remove(slot));
}
pub(crate) fn drain_holds() -> Vec<i32> {
    BRIDGE_HOLDS.with_data(|h| h.drain_all())
}
pub(crate) fn subxact_holds(is_abort: bool, my_subid: u32, parent_subid: u32) -> Vec<i32> {
    BRIDGE_HOLDS.with_data(|h| h.on_subxact(is_abort, my_subid, parent_subid))
}
pub(crate) fn sift_rs_f2b_diff_cow_superseded(
    old_spans: &[CCowBlockRef],

    new_blks: &[u32],

    invalid_blk: u32,
) -> Vec<(u32, u64)> {
    let pairs: Vec<_> = old_spans.iter().map(|r| (r.header_blk, r.part_gen)).collect();
    diff_superseded_cow_spans(&pairs, new_blks, invalid_blk)
}
pub fn sift_rs_f2b_btree_memo_get(index_oid: u32, rel_oid: u32, member: i16, key: i16) -> u32 {
    BTREE_MEMO.with(|m| {
        m.borrow()
            .find(|&(ix, r, mem, k)| ix == index_oid && r == rel_oid && mem == member && k == key)
            .map_or(0, |(_, _, btree)| btree)
    })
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
        m.borrow_mut().replace(slot as usize, (index_oid, rel_oid, member, key), (index_hash, btree_hash, btree_oid));
    });
}
pub extern "C" fn sift_rs_f2b_btree_memo_inval(hashvalue: u32) {
    BTREE_MEMO.with(|m| {
        m.borrow_mut().invalidate(|_, &(ih, bh, _)| hashvalue == 0 || ih == hashvalue || bh == hashvalue);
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
pub fn sift_rs_f2b_find_dup_hop(
    SiftRsF2bFindDupHopArgs { r0, a0, b0, r1, a1, b1, r2, a2, b2 }: SiftRsF2bFindDupHopArgs,
) -> i32 {
    find_duplicate_hop([(r0, a0, b0), (r1, a1, b1), (r2, a2, b2)]).map_or(-1, |i| i as i32)
}
