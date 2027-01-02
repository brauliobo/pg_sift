#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::mem::size_of;
use sift_f2_compact::compact_digest_wire_types::CTransformColDigest;
use sift_f2_compact::hybrid_emit::{ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::{CSiftHybridOutGran, CSiftPreaggSecHdr};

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
