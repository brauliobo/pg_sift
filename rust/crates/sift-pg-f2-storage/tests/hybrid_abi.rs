#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::mem::size_of;
use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_compact::hybrid_emit::{ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw};
use sift_f2_wire::daymask::{DaymaskBuilder, SiftDaymaskGran};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::base::{CColPred, CVariantExcSummary};
use sift_pg_f2_storage::storage::abi::structs::{CSiftHybridOutGran, CSiftPreaggSecHdr};
use sift_pg_f2_storage::storage::meta::daymask::sift_daymask_open;
use sift_pg_f2_storage::storage::part::pull_prune::abi::{
    CSiftColPrune, CSiftDaymask, CSiftF2PullPrune, CSiftLazyGranule,
};

#[test]
fn hybrid_out_gran_safe_accessors_handle_null_negative_and_valid_slices() {
    let mut og: CSiftHybridOutGran = FromZeros::new_zeroed();
    assert_eq!(og.nrows(), 0);
    assert_eq!(og.data_len(), 0);
    assert!(!og.has_rec());
    assert!(og.rec_bytes().is_none());
    assert!(og.rec_prefix(4).is_none());
    assert!(og.tids().is_empty());
    assert!(og.zones(3).is_empty());
    assert!(og.zones_raw(3).is_empty());
    assert!(og.excs().is_empty());
    assert!(og.exc_summaries().is_empty());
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
    let mut pa_hdr = CSiftPreaggSecHdr {
        magic: 0,
        version: 0,
        ncubes: 0,
        ngranules: 0,
        flags: 0x5a,
        cubes_off: 0,
        dist_off: 0,
    };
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

    assert!(og.has_rec());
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
    assert_eq!(og.exc_summaries().len(), 1);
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
    assert_eq!(dm.col_usize(), 4);
    assert_eq!(dm.ngranules(), 1);
    assert_eq!(dm.grans().len(), 1);
    assert!(dm.granule(0).is_some());
    assert!(dm.granule(1).is_none());
    assert_eq!(dm.payload().len(), opened.payload_len as usize);
    assert!(dm.overlaps(0, 100, 100));
    assert!(!dm.overlaps(0, 101, 101));
    assert!(dm.overlaps(0, 102, 105));

    let empty_dm = CSiftDaymask {
        grans: core::ptr::null(),
        payload: core::ptr::null(),
        ngranules: 4,
        payload_len: 8,
        col: 0,
        is_usec: false,
        _pad0: [0; 5],
    };
    assert!(empty_dm.grans().is_empty());
    assert!(empty_dm.payload().is_empty());
    let _: &[SiftDaymaskGran] = empty_dm.grans();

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
    assert_eq!(root.set_keys(), &set_keys);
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
    let mut rec = [0xabu8; 12];
    let mut lg = CSiftLazyGranule::default();
    assert!(lg.part().is_none());
    assert!(lg.loaded().is_empty());
    assert!(lg.rec_bytes().is_none());
    assert!(!lg.has_chunk(-1));
    assert!(!lg.has_chunk(0));
    lg.loaded = loaded.as_mut_ptr();
    lg.nchunks = loaded.len() as u32;
    lg.rec = rec.as_mut_ptr().cast();
    lg.gd.data_len = rec.len() as u32;
    assert!(lg.has_chunk(0));
    assert!(!lg.has_chunk(3));
    assert!(!lg.is_chunk_loaded(0));
    assert!(lg.is_chunk_loaded(1));
    assert!(!lg.is_chunk_loaded(9));
    lg.loaded_mut()[2] = true;
    assert!(lg.is_chunk_loaded(2));
    assert_eq!(lg.rec_bytes(), Some(rec.as_slice()));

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
    assert!(pr.granule_dir().is_empty());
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
