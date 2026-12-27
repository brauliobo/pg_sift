#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_wire::caps::*;
use sift_f2_wire::epoch_wire::*;
use sift_f2_wire::synopses::*;

#[test]
fn trme_base_and_v2_roundtrip_alignment_and_corruption() {
    // TRME v2 with odd ncodes (3 u32s = 12 bytes) exercises 8-byte alignment padding before col_digests[]
    let ev = TransformEventWire {
        hdr: SiftTransformEvent {
            magic: SIFT_TRANSFORM_EVENT_MAGIC,
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COL_LINEAGE,
            seq: 7,
            manifest_before: 10,
            manifest_after: 11,
            part_id: 1,
            ..SiftTransformEvent::default()
        },
        srcs: vec![SiftTransformPart {
            generation: 100,
            rows: 5000,
            ndead: 10,
            dv_gen: 101,
            delta_digest: 0xAA,
            ngranules: 2,
            flags: SIFT_XFORM_PART_HAS_DV,
        }],
        outs: vec![SiftTransformPart {
            generation: 102,
            rows: 4990,
            ndead: 0,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: 2,
            flags: 0,
        }],
        runs: vec![SiftTransformRun {
            src_idx: 0,
            src_first: 0,
            dst_idx: 0,
            dst_first: 0,
            count: 2,
            flags: SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_COL_LINEAGE,
        }],
        states: vec![SiftTransformState {
            src_idx: 0,
            granule: 0,
            dv_gen: 101,
            delta_cut: 0,
            delta_hash_lo: 0x0003, // attnum_bloom
            delta_hash_hi: xform_state_pack_cols(0, 2),
            ndead: 10,
            flags: SIFT_XFORM_STATE_COL_LINEAGE,
        }],
        dicts: vec![SiftTransformDict {
            src_idx: 0,
            dst_idx: 0,
            leaf: 1,
            flags: SIFT_XFORM_DICT_REMAPPED,
            ncodes: 3,
            code_off: 0,
            reserved: 0,
        }],
        codes: vec![2, 0, 1],
        col_digests: vec![
            SiftTransformColDigest {
                attnum: 1,
                reserved: [0; 3],
                hash_lo: 0x1111,
                hash_hi: 0x2222,
            },
            SiftTransformColDigest {
                attnum: 2,
                reserved: [0; 3],
                hash_lo: 0x3333,
                hash_hi: 0x4444,
            },
        ],
    };

    let wire = ev.encode().unwrap();
    let dec = TransformEventWire::decode(&wire).unwrap();
    assert_eq!(dec.hdr.version, SIFT_TRANSFORM_VERSION_V2);
    assert_eq!(dec.codes, vec![2, 0, 1]);
    assert_eq!(dec.col_digests, ev.col_digests);
    assert_eq!(xform_state_unpack_cols(dec.states[0].delta_hash_hi), (0, 2));

    // v1 round-trip
    let ev_base = TransformEventWire {
        hdr: SiftTransformEvent {
            version: SIFT_TRANSFORM_VERSION,
            flags: SIFT_XFORM_F_EXACT_RUNS,
            seq: 1,
            ..SiftTransformEvent::default()
        },
        srcs: ev.srcs.clone(),
        outs: ev.outs.clone(),
        ..TransformEventWire::default()
    };
    let wire_base = ev_base.encode().unwrap();
    let dec_base = TransformEventWire::decode(&wire_base).unwrap();
    assert_eq!(dec_base.hdr.version, SIFT_TRANSFORM_VERSION);
    assert!(dec_base.col_digests.is_empty());

    // Corrupt CRC32C rejected
    let mut bad_crc = wire;
    bad_crc[40] ^= 0x01;
    assert!(TransformEventWire::decode(&bad_crc).is_err());

    // v1 with non-zero ncol_digests rejected
    let mut bad_base = wire_base;
    bad_base[76..80].copy_from_slice(&1u32.to_le_bytes());
    assert!(TransformEventWire::decode(&bad_base).is_err());

    // v2 out-of-range col_digests slice rejected
    let mut bad_slice_ev = ev;
    bad_slice_ev.states[0].delta_hash_hi = xform_state_pack_cols(1, 5);
    let bad_slice_wire = bad_slice_ev.encode().unwrap();
    assert!(TransformEventWire::decode(&bad_slice_wire).is_err());
}
