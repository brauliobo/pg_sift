//! Unit tests for `sift_col_am::{names_text, cluster, range, zoneoff, filter, tidbridge_ops, shape, dictcache}`.

use std::collections::HashSet;

use sift_col_am::cluster::{ClusterVerdict, SiftClusterZone, compute_leaf_clustering};
use sift_col_am::dictcache::{DictCacheState, DictKey, RelLoc};
use sift_col_am::filter::{
    FILTER_OFFMASK_WORDS, copy_page_offmask, exact_before_words, filter_extract_block, filter_sb_has_tid,
    set_tbm_offsets,
};
use sift_col_am::names_text::{NamesMode, find_option_ref, is_list_mode, rewrite_names};
use sift_col_am::range::{
    SIFT_BOUND_BYTES, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SiftBound, SiftComp, SiftKeyRange, SiftRange, range_apart,
    range_span,
};
use sift_col_am::shape::{
    COLW_N_EQ, COLW_N_OVERLAP, COLW_N_SUB, COLW_NONNULL, COLW_R_ADJACENT, COLW_R_CONTAINS, COLW_R_EMPTY,
    COLW_R_UPPER_EXC, INT4OID, RangeBounds, SPAN_FIT, SPAN_NEVER, SPAN_NONE, bitmap_andnot_into, bitmap_or_into,
    build_inet_plan, build_range_plan, build_unary_plan, filter_parity_bits, inet_v4_host_bits, net_node,
};
use sift_col_am::tidbridge::TIDB_OFFMASK_WORDS;
use sift_col_am::tidbridge::TIDP_ARRAY;
use sift_col_am::tidbridge::TIDP_BITMAP;
use sift_col_am::tidbridge::TidBridgePageView;
use sift_col_am::tidbridge::TidBridgeSbMut;
use sift_col_am::tidbridge::TidBridgeSbView;
use sift_col_am::tidbridge::TidProbeState;
use sift_col_am::tidbridge::extract_block_mask;
use sift_col_am::tidbridge::granule_may_match;
use sift_col_am::tidbridge::index_superblocks;
use sift_col_am::tidbridge::locate_tid;
use sift_col_am::tidbridge::probe_vec_slices;
use sift_col_am::zoneoff::{cover_window, floor_secs, zone_local_offset_in, zone_piece};

#[derive(Clone, Copy)]
struct FakeSb {
    sb: u32,
    first_page_idx: u32,
    page_mask: [u64; 4],
    lossy_mask: [u64; 4],
    bloom: u64,
    active: u32,
}

impl TidBridgeSbView for FakeSb {
    fn sb_id(&self) -> u32 {
        self.sb
    }
    fn first_page_idx(&self) -> u32 {
        self.first_page_idx
    }
    fn page_mask(&self) -> &[u64] {
        &self.page_mask
    }
    fn lossy_mask(&self) -> &[u64] {
        &self.lossy_mask
    }
    fn sb_blk_bloom(&self) -> u64 {
        self.bloom
    }
}

impl TidBridgeSbMut for FakeSb {
    fn set_first_page_idx(&mut self, idx: u32) {
        self.first_page_idx = idx;
    }
    fn add_active_pages(&mut self, n: u32) {
        self.active += n;
    }
    fn or_blk_bloom(&mut self, bit: u64) {
        self.bloom |= bit;
    }
}

#[derive(Clone, Copy)]
struct FakePage {
    kind: u8,
    n: u8,
    payload_off: u32,
    side_off: u32,
}

impl TidBridgePageView for FakePage {
    fn kind(&self) -> u8 {
        self.kind
    }
    fn n(&self) -> u8 {
        self.n
    }
    fn payload_off(&self) -> u32 {
        self.payload_off
    }
    fn side_off(&self) -> u32 {
        self.side_off
    }
}

#[test]
fn names_text_and_clustering() {
    let r = find_option_ref("key_order", None).unwrap();
    assert_eq!(r.mode, NamesMode::Heads);
    assert!(is_list_mode(r.mode));
    assert!(find_option_ref("pairs", Some("sift_scope")).is_some());
    assert!(find_option_ref("pairs", None).is_none());

    let rw =
        rewrite_names(b"auto: old_col desc, other asc", NamesMode::Heads, true, b"old_col", b"auto", |b| b.to_vec())
            .unwrap();
    assert_eq!(rw, b"auto: \"auto\" desc, other asc");

    let rw_comp =
        rewrite_names(b"col_a=zstd, col_b:3", NamesMode::Compression, false, b"col_a", b"col_x", |b| b.to_vec())
            .unwrap();
    assert_eq!(rw_comp, b"col_x=zstd, col_b:3");

    let mut zones = [
        SiftClusterZone { order: 2, lo: 10.0, hi: 20.0 },
        SiftClusterZone { order: 1, lo: 0.0, hi: 9.0 },
        SiftClusterZone { order: 3, lo: 21.0, hi: 30.0 },
    ];
    let c = compute_leaf_clustering(&mut zones, 3, 0, 0.1);
    assert_eq!(c.verdict, ClusterVerdict::Clustered);
    assert!(c.has_corr && (c.corr - 1.0).abs() < 1e-9);
    assert_eq!(zones[0].order, 1);
}

#[test]
fn range_bounds_and_weighted_apart() {
    let mut b1 = SiftBound::empty();
    assert!(b1.push_key_i64(-5, 0));
    assert!(b1.push_key_null(SIFT_KEY_NULLS_FIRST));
    assert!(b1.push_tid(42));
    assert!(!b1.push_tid(43));
    assert!(b1.set_tid(99));
    assert_eq!(b1.tid(), Some(99));
    assert_eq!(b1.comp(0), (SiftComp::Value, -5));
    assert_eq!(b1.comp(1), (SiftComp::Null, 0));
    assert_eq!(b1.comp(2), (SiftComp::None, 0));

    let mut raw = [0u8; SIFT_BOUND_BYTES];
    b1.pack(&mut raw);
    let mut b2 = SiftBound::empty();
    assert!(b2.unpack(&raw));
    assert_eq!(b1.cmp_bytes(&b2), 0);
    assert_eq!(b1.common_depth(&b2), 2);

    let mut desc_a = SiftBound::empty();
    let mut desc_b = SiftBound::empty();
    desc_a.push_key_i64(10, SIFT_KEY_DESC);
    desc_b.push_key_i64(20, SIFT_KEY_DESC);
    assert!(desc_b.cmp_bytes(&desc_a) < 0);

    let mk = |v: i64| {
        let mut b = SiftBound::empty();
        b.push_key_i64(v, 0);
        b
    };
    let r1 = SiftRange { lo: mk(1), hi: mk(5) };
    let r2 = SiftRange { lo: mk(4), hi: mk(8) };
    let r3 = SiftRange { lo: mk(6), hi: mk(10) };
    assert!(r1.overlaps(&r2));
    assert!(!r1.overlaps(&r3));
    assert!(r1.contains(&mk(3)));
    assert!(!r1.contains(&mk(5)));
    assert!(SiftKeyRange { keys: r1, shared: true }.equal(&SiftKeyRange { keys: r1, shared: true }));

    let parts = [mk(0), mk(3), mk(7)];
    assert_eq!(range_span(3, &r2, false, |i| parts[i as usize]), (1, 3));
    let chosen = range_apart(&[r1, r2, r3], &[5, 8, 6]);
    assert_eq!(chosen, vec![0, 2]);
}

#[test]
fn zoneoff_filter_and_tidbridge() {
    assert_eq!(floor_secs(-1), -1);
    assert_eq!(floor_secs(1_000_000), 1);
    let (s, e) = cover_window(0, 100);
    assert!(s < 0 && e > 100);

    // Simulate spring-forward DST jump (+1h at t=1000).
    let from = [0i64, 1000];
    let off = [0i64, 3600];
    assert_eq!(zone_piece(&from, 500), 0);
    assert_eq!(zone_piece(&from, 1500), 1);
    assert_eq!(zone_local_offset_in(&from, &off, 500), 0);
    assert_eq!(zone_local_offset_in(&from, &off, 5000), 3600);

    let mut row = [0u64; FILTER_OFFMASK_WORDS];
    set_tbm_offsets(&mut row, &[1, 65]);
    assert_eq!(row[0], 1);
    assert_eq!(row[1], 1);
    let mut row2 = [0u64; FILTER_OFFMASK_WORDS];
    assert_eq!(copy_page_offmask(&mut row2, &row), 2);
    let pages = [0b101u64, 0, 0, 0];
    let lossy = [0b100u64, 0, 0, 0];
    assert_eq!(exact_before_words(&pages, &lossy, 2), 1);
    assert!(filter_sb_has_tid(&pages, &lossy, 0, &[row], 0, 65));
    assert!(filter_sb_has_tid(&pages, &lossy, 0, &[row], 2, 12));
    assert!(!filter_sb_has_tid(&pages, &lossy, 0, &[row], 1, 1));
    let mut blk_out = [[0u64; FILTER_OFFMASK_WORDS]; 16];
    filter_extract_block(&pages, &lossy, 0, &[row], 0, 16, &mut blk_out);
    assert_eq!(blk_out[0], row);
    assert_eq!(blk_out[2], [u64::MAX; FILTER_OFFMASK_WORDS]);

    // TidBridge indexing, probing, granule matching, and batch probe.
    let mut sbs = [FakeSb {
        sb: 0,
        first_page_idx: 0,
        page_mask: [0b11, 0, 0, 0],
        lossy_mask: [0, 0, 0, 0],
        bloom: 0,
        active: 0,
    }];
    let arr_pool = [2u16, 5];
    let mut bm = [0u64; TIDB_OFFMASK_WORDS];
    bm[0] = 1 << 9; // offset 10
    let bm_pool = [bm];
    let tid_pages = [
        FakePage { kind: TIDP_ARRAY, n: 2, payload_off: 0, side_off: 0 },
        FakePage { kind: TIDP_BITMAP, n: 0, payload_off: 0, side_off: 2 },
    ];
    let (min_t, max_t, bloom) = index_superblocks(&mut sbs, &tid_pages, &arr_pool, &bm_pool, 8, u64::MAX, 0);
    assert_eq!(min_t, 2);
    assert_eq!(max_t, (1u64 << 16) | 10);
    assert!(granule_may_match(&sbs, 8, min_t, max_t, bloom, min_t, max_t, bloom));
    assert_eq!(locate_tid(&sbs, &tid_pages, &arr_pool, &bm_pool, 8, (1u64 << 16) | 10), (TidProbeState::Exact, 1, 0));
    let mut bm_out = [[0u64; TIDB_OFFMASK_WORDS]; 16];
    let (act, los) = extract_block_mask(&sbs[0], &tid_pages, &arr_pool, &bm_pool, 16, 0, &mut bm_out);
    assert_eq!((act, los), (0b11, 0));

    let tids = [2u64, 3, (1u64 << 16) | 10];
    let scores_in = [1.5f32, 2.5, 3.5];
    let mut live_out = [0u64; 1];
    let mut score_out = [0.0f32; 3];
    let kept = probe_vec_slices(
        &sbs,
        &tid_pages,
        &arr_pool,
        &bm_pool,
        Some(&scores_in),
        8,
        &tids,
        None,
        &mut live_out,
        Some(&mut score_out),
    );
    assert_eq!(kept, 2);
    assert_eq!(live_out[0], 0b101);
    assert_eq!(score_out[0], 1.5);
    assert_eq!(score_out[2], 3.5);
}

#[test]
fn shape_plans_and_dictcache_state() {
    let closed_open = RangeBounds { lo_inc: true, lo: 10, hi: 20, ..RangeBounds::default() };
    assert_eq!(RangeBounds { empty: true, ..closed_open }.span(), Some((SPAN_NONE, SPAN_NEVER)));
    assert_eq!(closed_open.span(), Some((20, 39)));
    assert_eq!(RangeBounds { lo_inc: false, hi_inc: true, ..closed_open }.span(), Some((21, 40)));
    assert_eq!(RangeBounds { hi_inf: true, hi: SPAN_FIT, ..closed_open }.span(), Some((20, i64::MAX)));
    assert_eq!(RangeBounds { hi: SPAN_FIT, ..closed_open }.span(), None);
    assert_eq!(RangeBounds { lo: -SPAN_FIT, ..closed_open }.span(), None);
    let (node, lo, hi) = net_node(true, 0x0A00_0000, 8);
    assert!(lo <= node && node <= hi);
    assert_eq!(inet_v4_host_bits(0x0A00_0005, 24), 5);

    let p_empty = build_unary_plan(0, INT4OID, COLW_R_EMPTY);
    assert!(p_empty.unary && !p_empty.negate && p_empty.alts[0].len() == 1);
    let p_uexc = build_unary_plan(0, INT4OID, COLW_R_UPPER_EXC);
    assert_eq!(p_uexc.verdict, COLW_NONNULL);
    let p_adj = build_range_plan(0, COLW_R_ADJACENT, true, false, 10, 20);
    assert_eq!(p_adj.nalt, 2);
    let p_cont = build_range_plan(0, COLW_R_CONTAINS, true, true, 0, 0);
    assert_eq!(p_cont.verdict, COLW_NONNULL);
    let p_net = build_inet_plan(0, COLW_N_OVERLAP, true, 24, 0x0A00_0100);
    assert_eq!(p_net.nalt, 2);
    let p_neq = build_inet_plan(0, COLW_N_EQ, true, 24, 0x0A00_0105);
    assert_eq!(p_neq.alts[0].len(), 2);
    let p_nsub = build_inet_plan(0, COLW_N_SUB, true, 24, 0x0A00_0100);
    assert_eq!(p_nsub.nalt, 2);

    let mut bits = [0b111u64];
    filter_parity_bits(&[2, 3, i64::MIN], true, &mut bits);
    assert_eq!(bits[0], 0b110);
    let mut sparse = [1u64 << 63 | 0b100, 0b1010];
    filter_parity_bits(&[4, 5, 6, i64::MIN], false, &mut sparse);
    assert_eq!(sparse, [0b100, 0b0010]);
    bitmap_or_into(&mut bits, &[0b001]);
    assert_eq!(bits[0], 0b111);
    bitmap_andnot_into(&mut bits, &[0b010]);
    assert_eq!(bits[0], 0b101);

    let mut dc = DictCacheState::new();
    let k1 = DictKey { spc_oid: 1, db_oid: 2, rel_number: 3, gen_id: 10, ..DictKey::default() };
    let k2 = DictKey { spc_oid: 1, db_oid: 2, rel_number: 3, gen_id: 20, ..DictKey::default() };
    let id1 = dc.insert_pinned(k1, 0x1000, 0x2000, 512, 10);
    let id2 = dc.insert_pinned(k2, 0x3000, 0x4000, 256, 20);
    assert_eq!(dc.oldest_tick(), u64::MAX);
    assert_eq!(dc.unpin(id1, || 11), 0);
    assert_eq!(dc.unpin(id2, || 22), 0);
    assert_eq!(dc.oldest_tick(), 11);
    assert_eq!(dc.pin_lookup(&k1, || 33), Some((id1, 0x2000)));
    assert_eq!(dc.oldest_tick(), 22);
    let keep: HashSet<u64> = [10].into_iter().collect();
    assert_eq!(dc.drop_rel_unpinned(RelLoc::from_key(&k1), Some(&keep)), vec![0x3000]);
    assert_eq!(dc.detach_by_id(id1, true), (0x1000, false));
    assert_eq!(dc.unpin(id1, || 44), 0x1000);
}

#[test]
fn dictionary_cache_counts_growth_and_gives_everything_back() {
    let mut dc = DictCacheState::new();
    let key = DictKey { spc_oid: 1, db_oid: 2, rel_number: 3, gen_id: 10, ..DictKey::default() };
    let id = dc.insert_pinned(key, 0x1000, 0x2000, 512, 10);
    dc.asks.entry(key).or_default().asks = 1;
    assert_eq!(dc.grow(id, 88), Some((0x1000, 600)));
    assert_eq!(dc.cache_bytes, 600);
    assert_eq!(dc.grow(id + 1, 88), None);
    assert_eq!(dc.unpin(id, || 11), 0);
    assert_eq!(dc.evict_all(), vec![0x1000]);
    assert_eq!((dc.cache_bytes, dc.entries.capacity(), dc.by_rel.capacity(), dc.asks.capacity()), (0, 0, 0, 0));
}

#[test]
fn dictionary_cache_looks_once_at_each_directory_version() {
    let mut dc = DictCacheState::new();
    let loc = |rel_number| RelLoc { spc_oid: 1, db_oid: 2, rel_number };
    assert!(dc.is_newer(loc(3), 7, 2, || 0));
    assert!(!dc.is_newer(loc(3), 7, 2, || 1));
    assert!(dc.is_newer(loc(3), 8, 2, || 1));
    assert!(dc.is_newer(loc(4), 1, 2, || 2));
    assert!(dc.is_newer(loc(3), 8, 2, || 1));
}

#[test]
fn percentile_spill_preserves_sample_bits() {
    use sift_abi::bytes::Record;
    use sift_col_am::gen_sort::PctF8Rec;
    for bits in [0, (-0.0f64).to_bits(), f64::INFINITY.to_bits(), 0x7ff8_0000_0000_0042] {
        let sample = PctF8Rec { sid: 17, pad: 0, val: f64::from_bits(bits) };
        let mut bytes = Vec::new();
        sample.append_to(&mut bytes);
        assert_eq!(bytes.len(), size_of::<PctF8Rec>());
        assert_eq!(&bytes[0..4], &sample.sid.to_ne_bytes());
        assert_eq!(&bytes[4..8], &sample.pad.to_ne_bytes());
        assert_eq!(&bytes[8..], &bits.to_ne_bytes());
        let read = PctF8Rec::get(&bytes);
        assert_eq!((read.sid, read.pad, read.val.to_bits()), (17, 0, bits));
    }
}
