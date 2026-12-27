#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Behavioral and edge-case tests for the LSM compaction planner, N-epoch
//! `time_slice` mapping, ClickHouse-style tiered selector, Fenwick-tree stray
//! host matching, `DictMerge`, and `CorrRowBuf` / `TRMC` wire codec.

use sift_f2_compact::{
    CompactChain, CompactCut, CompactMode, CompactPolicy, EpochKind, HybClassItem,
    SIFT_COMPACT_L0_FANOUT, bounds_hold, compact_candidates, epoch_of, hyb_class_close,
    is_code_map_identity, parse_epoch_spec, part_flag,
};
use sift_f2_l0::{Cell, PartSpec, RowBuf};
use sift_f2_manifest::{
    SIFT_CDLA_DIRTY_TIME0, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_TIME_HOT,
    SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_tier::TierClass;
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;
use sift_granule::{ColKind, DictKind, PartDict};

fn make_key(v: u64) -> [u8; 40] {
    let mut b = [0u8; 40];
    b[0] = 1;
    b[1..9].copy_from_slice(&v.to_be_bytes());
    b
}

fn make_part(gen_id: u64, level: u8, nbytes: u64, lo: u64, hi: u64) -> SiftPartDesc {
    SiftPartDesc {
        part_gen: gen_id,
        header_blk: (gen_id as u32) + 10,
        level,
        nrows: 1000,
        ndead: 0,
        nbytes,
        key_lo: make_key(lo),
        key_hi: make_key(hi),
        ngranules: 1,
        ..SiftPartDesc::default()
    }
}

#[test]
fn hybrid_class_closure_handles_overlap_mix_and_small_neighbours() {
    let mut items = vec![
        // Part 0: g0 [10..20] clean, g1 [30..40] clean, g2 [50..60] small neighbour of g3
        HybClassItem {
            part_idx: 0,
            granule: 0,
            lo: make_key(10),
            hi: make_key(20),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 1,
            lo: make_key(30),
            hi: make_key(40),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 2,
            small: true,
            lo: make_key(50),
            hi: make_key(60),
            ..HybClassItem::default()
        },
        HybClassItem {
            part_idx: 0,
            granule: 3,
            rewrite: true,
            lo: make_key(70),
            hi: make_key(80),
            ..HybClassItem::default()
        },
        // Part 1: overlaps Part 0 g1 [35..45] -> triggers cross-part mix rewrite!
        HybClassItem {
            part_idx: 1,
            granule: 0,
            lo: make_key(35),
            hi: make_key(45),
            ..HybClassItem::default()
        },
    ];
    hyb_class_close(&mut items, 9);
    assert!(!items[0].rewrite, "disjoint g0 must stay pass-through");
    assert!(items[1].rewrite, "g1 overlapped by part 1 must rewrite");
    assert!(items[4].rewrite, "part 1 overlapping g1 must rewrite");
    assert!(
        items[2].rewrite,
        "small neighbour g2 of rewritten g3 must rewrite"
    );
    assert!(items[3].rewrite, "explicitly dirty g3 must rewrite");
}
