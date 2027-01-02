#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::mem::{offset_of, size_of};
use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_compact::hybrid_emit::{ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw};
use sift_f2_wire::daymask::DaymaskBuilder;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CVariantExcSummary};
use sift_pg_f2_storage::storage::abi::structs::{CSiftHybridOutGran, CSiftPreaggSecHdr};
use sift_pg_f2_storage::storage::meta::daymask::{SiftDaymaskC, sift_daymask_open};
use sift_pg_f2_storage::storage::part::pull_prune::abi::{
    CSiftColPrune, CSiftDaymask, CSiftF2PullPrune, CSiftLazyGranule,
};

const _: () = {
    assert!(size_of::<CSiftHybridOutGran>() == 352);
    assert!(offset_of!(CSiftHybridOutGran, is_pass) == 0);
    assert!(offset_of!(CSiftHybridOutGran, has_lineage_src) == 1);
    assert!(offset_of!(CSiftHybridOutGran, has_col_lineage) == 2);
    assert!(offset_of!(CSiftHybridOutGran, remapped) == 3);
    assert!(offset_of!(CSiftHybridOutGran, key_cut) == 4);
    assert!(offset_of!(CSiftHybridOutGran, km_broken) == 5);
    assert!(offset_of!(CSiftHybridOutGran, src_part) == 6);
    assert!(offset_of!(CSiftHybridOutGran, src_g) == 8);
    assert!(offset_of!(CSiftHybridOutGran, spilled) == 12);
    assert!(offset_of!(CSiftHybridOutGran, col_diff_bloom) == 16);
    assert!(offset_of!(CSiftHybridOutGran, out_col_digests) == 24);
    assert!(offset_of!(CSiftHybridOutGran, epoch_id) == 32);
    assert!(offset_of!(CSiftHybridOutGran, gd) == 40);
    assert!(offset_of!(CSiftHybridOutGran, tix) == 104);
    assert!(offset_of!(CSiftHybridOutGran, tid_end) == 128);
    assert!(offset_of!(CSiftHybridOutGran, key_lo) == 132);
    assert!(offset_of!(CSiftHybridOutGran, key_hi) == 172);
    assert!(offset_of!(CSiftHybridOutGran, rec) == 216);
    assert!(offset_of!(CSiftHybridOutGran, zones) == 224);
    assert!(offset_of!(CSiftHybridOutGran, tids) == 232);
    assert!(offset_of!(CSiftHybridOutGran, vers) == 240);
    assert!(offset_of!(CSiftHybridOutGran, tstrides) == 248);
    assert!(offset_of!(CSiftHybridOutGran, ntstrides) == 256);
    assert!(offset_of!(CSiftHybridOutGran, rz) == 264);
    assert!(offset_of!(CSiftHybridOutGran, nrz) == 272);
    assert!(offset_of!(CSiftHybridOutGran, excs) == 280);
    assert!(offset_of!(CSiftHybridOutGran, nexcs) == 288);
    assert!(offset_of!(CSiftHybridOutGran, rew_pa_sec) == 296);
    assert!(offset_of!(CSiftHybridOutGran, rew_pa_len) == 304);
    assert!(offset_of!(CSiftHybridOutGran, rew_skip_sec) == 312);
    assert!(offset_of!(CSiftHybridOutGran, rew_skip_len) == 320);
    assert!(offset_of!(CSiftHybridOutGran, derived_sec) == 328);
    assert!(offset_of!(CSiftHybridOutGran, derived_len) == 336);
    assert!(offset_of!(CSiftHybridOutGran, spill_off) == 344);

    assert!(size_of::<CSiftDaymask>() == 32 && size_of::<CSiftDaymask>() == size_of::<SiftDaymaskC>());
    assert!(offset_of!(CSiftDaymask, grans) == 0 && offset_of!(CSiftDaymask, grans) == offset_of!(SiftDaymaskC, grans));
    assert!(
        offset_of!(CSiftDaymask, payload) == 8
            && offset_of!(CSiftDaymask, payload) == offset_of!(SiftDaymaskC, payload)
    );
    assert!(
        offset_of!(CSiftDaymask, ngranules) == 16
            && offset_of!(CSiftDaymask, ngranules) == offset_of!(SiftDaymaskC, ngranules)
    );
    assert!(
        offset_of!(CSiftDaymask, payload_len) == 20
            && offset_of!(CSiftDaymask, payload_len) == offset_of!(SiftDaymaskC, payload_len)
    );
    assert!(offset_of!(CSiftDaymask, col) == 24 && offset_of!(CSiftDaymask, col) == offset_of!(SiftDaymaskC, col));
    assert!(
        offset_of!(CSiftDaymask, is_usec) == 26
            && offset_of!(CSiftDaymask, is_usec) == offset_of!(SiftDaymaskC, is_usec)
    );

    assert!(size_of::<CSiftColPrune>() == 104);
    assert!(offset_of!(CSiftColPrune, preds) == 0 && offset_of!(CSiftColPrune, npreds) == 8);
    assert!(offset_of!(CSiftColPrune, any) == 12 && offset_of!(CSiftColPrune, nkids) == 16);
    assert!(offset_of!(CSiftColPrune, kids) == 24 && offset_of!(CSiftColPrune, range_head) == 32);
    assert!(offset_of!(CSiftColPrune, range_type) == 36 && offset_of!(CSiftColPrune, sip) == 40);
    assert!(offset_of!(CSiftColPrune, set) == 48 && offset_of!(CSiftColPrune, nset) == 56);
    assert!(offset_of!(CSiftColPrune, key_col) == 60 && offset_of!(CSiftColPrune, sip_stats) == 64);
    assert!(offset_of!(CSiftColPrune, has_safe_guard) == 72 && offset_of!(CSiftColPrune, safe_allow_inf) == 73);
    assert!(offset_of!(CSiftColPrune, safe_type) == 76 && offset_of!(CSiftColPrune, safe_col) == 80);
    assert!(offset_of!(CSiftColPrune, safe_lo) == 88 && offset_of!(CSiftColPrune, safe_hi) == 96);

    assert!(size_of::<CSiftLazyGranule>() == 104);
    assert!(offset_of!(CSiftLazyGranule, part) == 0 && offset_of!(CSiftLazyGranule, gd) == 8);
    assert!(offset_of!(CSiftLazyGranule, rec) == 72 && offset_of!(CSiftLazyGranule, loaded) == 80);
    assert!(offset_of!(CSiftLazyGranule, base) == 88 && offset_of!(CSiftLazyGranule, prefix_len) == 96);
    assert!(offset_of!(CSiftLazyGranule, nchunks) == 100);

    assert!(size_of::<CSiftF2PullPrune>() == 3616);
    assert!(offset_of!(CSiftF2PullPrune, index) == 0 && offset_of!(CSiftF2PullPrune, npred) == 8);
    assert!(offset_of!(CSiftF2PullPrune, pred) == 16 && offset_of!(CSiftF2PullPrune, nzone_tests) == 24);
    assert!(offset_of!(CSiftF2PullPrune, zone_tests) == 32 && offset_of!(CSiftF2PullPrune, nelem) == 40);
    assert!(offset_of!(CSiftF2PullPrune, elem) == 48 && offset_of!(CSiftF2PullPrune, possible) == 56);
    assert!(offset_of!(CSiftF2PullPrune, router) == 64 && offset_of!(CSiftF2PullPrune, cf) == 72);
    assert!(offset_of!(CSiftF2PullPrune, cf_ok) == 80 && offset_of!(CSiftF2PullPrune, psets) == 88);
    assert!(offset_of!(CSiftF2PullPrune, keys) == 96 && offset_of!(CSiftF2PullPrune, plan) == 1912);
    assert!(offset_of!(CSiftF2PullPrune, win) == 3280 && offset_of!(CSiftF2PullPrune, part) == 3320);
    assert!(offset_of!(CSiftF2PullPrune, zs) == 3328 && offset_of!(CSiftF2PullPrune, dir) == 3336);
    assert!(offset_of!(CSiftF2PullPrune, nspans) == 3344 && offset_of!(CSiftF2PullPrune, span) == 3348);
    assert!(offset_of!(CSiftF2PullPrune, next) == 3352 && offset_of!(CSiftF2PullPrune, spans) == 3360);
    assert!(offset_of!(CSiftF2PullPrune, end) == 3496 && offset_of!(CSiftF2PullPrune, zones) == 3504);
    assert!(offset_of!(CSiftF2PullPrune, zone_by_leaf) == 3512 && offset_of!(CSiftF2PullPrune, part_cf) == 3520);
    assert!(offset_of!(CSiftF2PullPrune, skip) == 3528 && offset_of!(CSiftF2PullPrune, sq) == 3536);
    assert!(offset_of!(CSiftF2PullPrune, elem_dict_none) == 3544 && offset_of!(CSiftF2PullPrune, exc) == 3552);
    assert!(offset_of!(CSiftF2PullPrune, nexc) == 3560 && offset_of!(CSiftF2PullPrune, patch) == 3568);
    assert!(offset_of!(CSiftF2PullPrune, npatch) == 3576 && offset_of!(CSiftF2PullPrune, daymask) == 3584);
    assert!(offset_of!(CSiftF2PullPrune, dm_use) == 3592 && offset_of!(CSiftF2PullPrune, dm_lo) == 3600);
    assert!(offset_of!(CSiftF2PullPrune, dm_hi) == 3608);
};

#[test]
fn hybrid_out_gran_safe_accessors_handle_null_negative_and_valid_slices() {
    let mut og: CSiftHybridOutGran = FromZeros::new_zeroed();
    assert!(og.rec_bytes().is_none());
    assert!(og.rec_prefix(4).is_none());
    assert!(og.tids().is_empty());
    assert!(og.zones(3).is_empty());
    assert!(og.zones_raw(3).is_empty());
    assert!(og.excs().is_empty());
    assert!(og.range_zones().is_empty());
    assert!(og.tstrides().is_empty());
    assert!(og.vers().is_empty());
    assert!(og.out_col_digests(2).is_none());
    assert!(og.rew_pa_bytes().is_none());
    assert!(og.rew_pa_hdr().is_none());
    assert!(og.rew_skip_bytes().is_none());
    assert!(og.derived_bytes().is_none());

    let mut rec = [1u8, 2, 3, 4, 5, 6];
    let mut tids = [10u64, 20];
    let mut zones: [ZoneRaw; 2] = [[1u8; 24], [2u8; 24]];
    let mut excs: [ExcRaw; 1] = [[3u8; 16]];
    let mut rzs: [RangeZoneRaw; 2] = [[4u8; 48], [5u8; 48]];
    let mut tstrides: [TStrideRaw; 1] = [[6u8; 16]];
    let mut vers: [RowVerRaw; 2] = [[7u8; 8], [8u8; 8]];
    let mut digests = [CTransformColDigest::default(); 2];
    let mut pa_hdr =
        CSiftPreaggSecHdr { magic: 0, version: 0, ncubes: 0, ngranules: 0, flags: 0x5a, cubes_off: 0, dist_off: 0 };
    let mut skip = [9u8, 8, 7];
    let derived = [4u8, 3, 2, 1];

    og.gd.nrows = 2;
    og.gd.data_len = rec.len() as u32;
    og.rec = rec.as_mut_ptr().cast();
    og.tids = tids.as_mut_ptr();
    og.zones = zones.as_mut_ptr().cast();
    og.excs = excs.as_mut_ptr().cast();
    og.nexcs = -5;
    og.rz = rzs.as_mut_ptr().cast();
    og.nrz = -1;
    og.tstrides = tstrides.as_mut_ptr().cast();
    og.ntstrides = 1;
    og.vers = vers.as_mut_ptr().cast();
    og.out_col_digests = digests.as_mut_ptr().cast();
    og.rew_pa_sec = core::ptr::from_mut(&mut pa_hdr).cast();
    og.rew_pa_len = (size_of::<CSiftPreaggSecHdr>() - 1) as u64;
    og.rew_skip_sec = skip.as_mut_ptr().cast();
    og.rew_skip_len = skip.len() as u64;
    og.derived_sec = derived.as_ptr().cast();
    og.derived_len = derived.len() as u64;

    assert_eq!(og.rec_bytes(), Some(rec.as_slice()));
    assert_eq!(og.rec_prefix(4), Some(&rec[..4]));
    assert!(og.rec_prefix(7).is_none());
    assert_eq!(og.tids(), &[10, 20]);
    assert_eq!(og.zones(2).len(), 2);
    assert!(og.excs().is_empty());
    assert!(og.range_zones().is_empty());
    assert_eq!(og.tstrides().len(), 1);
    assert_eq!(og.vers().len(), 2);
    assert_eq!(og.out_col_digests(2).unwrap().len(), 2);
    assert!(og.rew_pa_hdr().is_none());
    assert_eq!(og.rew_skip_bytes(), Some(skip.as_slice()));
    assert_eq!(og.derived_bytes(), Some(derived.as_slice()));

    og.is_pass = true;
    assert!(og.zones(2).is_empty());
    assert_eq!(og.zones_raw(2).len(), 2);

    og.nexcs = 1;
    og.nrz = 2;
    og.rew_pa_len = size_of::<CSiftPreaggSecHdr>() as u64;
    assert_eq!(og.excs().len(), 1);
    assert_eq!(og.range_zones().len(), 2);
    assert_eq!(og.rew_pa_hdr().unwrap().flags, 0x5a);
}

#[test]
fn pull_prune_daymask_col_prune_and_lazy_granule_accessors() {
    let mut builder = DaymaskBuilder::new(4, false);
    builder.add_granule(&[Some(100), Some(102)]);
    let blob = builder.finish().unwrap();
    let opened = sift_daymask_open(&blob, 1).unwrap();
    let dm = CSiftDaymask {
        grans: opened.grans.cast(),
        payload: opened.payload,
        ngranules: opened.ngranules,
        payload_len: opened.payload_len,
        col: opened.col,
        is_usec: opened.is_usec,
        _pad0: [0; 5],
    };
    assert_eq!(dm.col_idx(), 4);
    assert!(dm.overlaps(0, 100, 100));
    assert!(!dm.overlaps(0, 101, 101));
    assert!(dm.overlaps(0, 102, 105));

    let mut preds = [CColPred::default(); 2];
    preds[0].col = 2;
    preds[1].col = 5;
    let set_keys = [11i64, 22, 33];
    let mut child = CSiftColPrune::default();
    child.preds = preds.as_ptr();
    child.npreds = 2;
    let mut root = CSiftColPrune::default();
    root.kids = core::ptr::from_ref(&child);
    root.nkids = 1;
    root.set = set_keys.as_ptr();
    root.nset = set_keys.len() as u32;
    root.key_col = 1;
    root.has_safe_guard = true;
    root.safe_col = 6;
    assert_eq!(root.kids().len(), 1);
    assert!(root.has_set());
    assert!(!root.has_sip());
    assert!(!root.has_range_head());
    let mut leaves = [false; 8];
    root.mark_leaves(&mut leaves);
    assert_eq!(leaves, [false, true, true, false, false, true, true, false]);

    let mut neg_prune = CSiftColPrune::default();
    neg_prune.preds = preds.as_ptr();
    neg_prune.npreds = -3;
    neg_prune.kids = core::ptr::from_ref(&child);
    neg_prune.nkids = -1;
    assert!(neg_prune.preds().is_empty());
    assert!(neg_prune.kids().is_empty());

    let mut loaded = [false, true, false];
    let mut lg = CSiftLazyGranule::default();
    assert!(lg.loaded().is_empty());
    assert!(!lg.has_chunk(-1));
    assert!(!lg.has_chunk(0));
    lg.loaded = loaded.as_mut_ptr();
    lg.nchunks = loaded.len() as u32;
    assert!(lg.has_chunk(0));
    assert!(!lg.has_chunk(3));
    assert!(!lg.is_chunk_loaded(0));
    assert!(lg.is_chunk_loaded(1));
    assert!(!lg.is_chunk_loaded(9));

    let mut pr: CSiftF2PullPrune = FromZeros::new_zeroed();
    assert!(pr.index().is_none());
    assert!(pr.part().is_none());
    assert!(pr.preds().is_empty());
    assert!(pr.elems().is_empty());
    assert!(pr.zone_tests().is_empty());
    assert!(pr.exc().is_empty());
    assert!(pr.patch().is_empty());
    assert!(pr.spans().is_empty());
    assert!(pr.daymask().is_none());
    assert!(pr.granule_desc(0).is_none());
    assert!(pr.zone_for_granule(0, 0).is_none());

    let mut spans = [[0u32, 3], [5, 8], [10, 14]];
    let exc = [CVariantExcSummary { granule: 2, col: 4, class_flags: 0, n_entries: 1, _pad: 0 }];
    let patch = [CVariantExcSummary { granule: 2, col: 7, class_flags: 0, n_entries: 1, _pad: 0 }];
    pr.spans.items = spans.as_mut_ptr();
    pr.nspans = spans.len() as i32;
    pr.exc = exc.as_ptr();
    pr.nexc = 1;
    pr.patch = patch.as_ptr();
    pr.npatch = 1;
    pr.daymask = core::ptr::from_ref(&dm);

    assert_eq!(pr.spans(), &[[0, 3], [5, 8], [10, 14]]);
    pr.set_range(6, 12);
    assert_eq!(pr.span, 1);
    assert_eq!(pr.next, 6);
    assert_eq!(pr.end, 12);
    assert!(pr.has_exc(2, 4, false));
    assert!(!pr.has_exc(2, 4, true));
    assert!(pr.has_exc(2, 7, true));
    assert_eq!(pr.daymask().unwrap().col_idx(), 4);
}
