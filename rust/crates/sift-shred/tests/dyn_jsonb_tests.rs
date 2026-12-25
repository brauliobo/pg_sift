#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_host::{Host, SiftError};
use sift_shred::{
    DYN_WIRE_HDR_SIZE, DynBuilder, DynConfig, DynPart, DynTypeTag, DynValue, JsonbContainer,
    JsonbOwned, SIFT_DYN_BLOB_THRESHOLD, SIFT_DYN_MAGIC, SIFT_DYN_WIRE_LZ4, SIFT_DYN_WIRE_ZSTD,
};

#[test]
fn dyn_jsonb_2000_keys_mixed_types_blobs_roundtrip_and_pruning() {
    const NROWS: u32 = 512;
    const GRAN_ROWS: u32 = 64;
    const NKEYS_TARGET: u32 = 2000;

    let cfg = DynConfig {
        max_subcols: 128,
        min_rows_promote: 2,
        granule_rows: GRAN_ROWS,
        blob_threshold: SIFT_DYN_BLOB_THRESHOLD,
        jsonb_att: 3,
        granule_ends: Vec::new(),
    };
    let mut b = DynBuilder::new(cfg);
    let mut blob = vec![b'Z'; 10_240];

    for r in 0..NROWS {
        b.begin_row();

        if r.is_multiple_of(23) {
            let s = format!("err_str_{r}");
            b.put_str(b"score", s.as_bytes());
        } else if r.is_multiple_of(37) {
            b.put_bool(b"score", (r & 1) != 0);
        } else {
            b.put_i64(b"score", i64::from(r) * 10);
        }

        if r.is_multiple_of(32) {
            blob[0] = b'A' + (r % 26) as u8;
            b.put_str(b"payload", &blob);
        } else {
            let s = format!("small_{r}");
            b.put_str(b"payload", s.as_bytes());
        }

        for j in 0..6u32 {
            let kid = (r * 5 + j) % NKEYS_TARGET;
            let key = format!("dyn_{kid:04}");
            match j % 3 {
                0 => b.put_i64(key.as_bytes(), i64::from(r) * 100 + i64::from(j)),
                1 => {
                    let v = format!("val_{kid}_{}", r % 19);
                    b.put_str(key.as_bytes(), v.as_bytes());
                }
                _ => b.put_f64(key.as_bytes(), f64::from(r) * 0.25 + f64::from(j)),
            }
        }
        b.end_row();
    }

    let part = b.finish();
    let wire = part.serialize();
    assert!(wire.len() > DYN_WIRE_HDR_SIZE);
    assert_eq!(
        u32::from_le_bytes([wire[0], wire[1], wire[2], wire[3]]),
        SIFT_DYN_MAGIC
    );

    let wire_part = DynPart::deserialize(&wire).unwrap();
    let st = wire_part.stats();
    assert_eq!(st.nrows, NROWS);
    assert_eq!(st.ngranules, NROWS / GRAN_ROWS);
    assert!(st.n_distinct_keys >= NKEYS_TARGET);
    assert_eq!(st.n_subcols, 128);
    assert!(st.mixed_type_subcols >= 1);
    assert_eq!(st.blob_values, NROWS / 32);
    assert_eq!(wire_part.attno(), 3);
    assert!(st.subcol_bytes + st.residual_bytes < st.raw_input_bytes * 2);

    let score_sc = wire_part.find_subcol(b"score").unwrap();
    let payload_sc = wire_part.find_subcol(b"payload").unwrap();
    assert_ne!(
        wire_part.subcol_type_mask(score_sc) & DynTypeTag::Int64.bit(),
        0
    );
    assert_ne!(
        wire_part.subcol_type_mask(score_sc) & DynTypeTag::String.bit(),
        0
    );
    assert_ne!(
        wire_part.subcol_type_mask(payload_sc) & DynTypeTag::Blob.bit(),
        0
    );

    let mut zone_pruned = 0;
    let mut skip_pruned = 0;
    for g in 0..st.ngranules {
        let zs = wire_part.subcol_zone(score_sc, g).unwrap();
        let zp = wire_part.subcol_zone(payload_sc, g).unwrap();
        if !zs.may_match_i64_range(4500, 5000) {
            zone_pruned += 1;
        }
        if !zp.skip_may_match_str(b"never_present_token") {
            skip_pruned += 1;
        }
    }
    assert!(zone_pruned >= 6, "zone_pruned={zone_pruned}");
    assert!(skip_pruned >= 6, "skip_pruned={skip_pruned}");

    for r in (0..NROWS).step_by(16) {
        let score = wire_part.get_value(r, b"score").unwrap();
        if r.is_multiple_of(23) {
            assert_eq!(score.tag(), DynTypeTag::String);
        } else if r.is_multiple_of(37) {
            assert_eq!(score.tag(), DynTypeTag::Bool);
        } else {
            assert_eq!(score, DynValue::Int64(i64::from(r) * 10));
        }

        let pay = wire_part.get_value(r, b"payload").unwrap();
        if r.is_multiple_of(32) {
            match pay {
                DynValue::Blob(bytes) => {
                    assert_eq!(bytes.len(), 10_240);
                    assert_eq!(bytes[0], b'A' + (r % 26) as u8);
                }
                other => panic!("expected Blob, got {other:?}"),
            }
        } else {
            assert_eq!(pay.tag(), DynTypeTag::String);
        }

        let kid = (r * 5 + 5) % NKEYS_TARGET;
        let rk = format!("dyn_{kid:04}");
        let rval = wire_part.get_value(r, rk.as_bytes()).unwrap();
        assert_eq!(rval.tag(), DynTypeTag::Float64);
    }

    let zones_wire = part.serialize_zones();
    assert!(zones_wire.len() < wire.len());
    let zones_part = DynPart::deserialize(&zones_wire).unwrap();
    assert!(zones_part.is_zones_only());
    assert_eq!(zones_part.find_subcol(b"score"), Some(score_sc));
    for g in 0..st.ngranules {
        assert_eq!(
            zones_part.subcol_zone(score_sc, g),
            wire_part.subcol_zone(score_sc, g)
        );
    }

    let mut corrupt = wire;
    corrupt[DYN_WIRE_HDR_SIZE + 1] ^= 0xFF;
    assert_eq!(
        DynPart::deserialize(&corrupt).unwrap_err().status(),
        SiftStatus::ErrCorruptData
    );
}

#[test]
fn dyn_jsonb_ingest_reconstruct_and_compressed_host_roundtrip() {
    let docs: Vec<Vec<u8>> = (0..12)
        .map(|i| {
            JsonbOwned::Object(vec![
                (
                    "env".into(),
                    JsonbOwned::String(if i % 2 == 0 { "prod" } else { "dev" }.into()),
                ),
                ("latency".into(), JsonbOwned::Int64(i * 5)),
                ("ok".into(), JsonbOwned::Bool(i % 3 != 0)),
                (
                    "meta".into(),
                    JsonbOwned::Object(vec![("v".into(), JsonbOwned::Int64(i))]),
                ),
                (format!("rare_{i}"), JsonbOwned::String(format!("only_{i}"))),
            ])
            .to_container_bytes()
            .unwrap()
        })
        .collect();

    let cfg = DynConfig {
        max_subcols: 8,
        min_rows_promote: 2,
        granule_rows: 4,
        blob_threshold: 4096,
        jsonb_att: 1,
        granule_ends: vec![3, 7, 12],
    };
    let mut b = DynBuilder::new(cfg);
    for raw in &docs {
        let c = JsonbContainer::parse(raw).unwrap();
        b.add_jsonb(Some(&c)).unwrap();
    }
    let part = b.finish();
    assert_eq!(part.stats().ngranules, 3);

    #[derive(Debug)]
    struct MockCompressHost {
        use_zstd: bool,
    }
    impl Host for MockCompressHost {
        fn interrupt_pending(&self) -> bool {
            false
        }
        fn check_interrupts_slow(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn mem_pressure(
            &self,
            _: Option<sift_host::TrackerHandle>,
            _: bool,
        ) -> sift_alloc::MemPressure {
            sift_alloc::MemPressure::Ok
        }
        fn mem_budget_bytes(&self, _: sift_alloc::BudgetClass, _: i32, _: i32) -> usize {
            0
        }
        fn pin_heap(&self) {}
        fn read_page(
            &self,
            _: sift_host::RelHandle,
            _: u32,
            _: &mut [u8; 8192],
        ) -> Result<(), SiftError> {
            Err(SiftError::unsupported("mock", "mock"))
        }
        fn hash_bytes_ext(&self, _: &[u8], _: u64) -> u64 {
            0
        }
        fn hash_u32_ext(&self, _: u32, _: u64) -> u64 {
            0
        }
        fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
            if self.use_zstd {
                return Err(SiftError::unsupported("lz4 disabled", "use zstd"));
            }
            rle_compress(src, dst)
        }
        fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            rle_decompress(src, dst)
        }
        fn zstd_compress(
            &self,
            src: &[u8],
            _level: i32,
            dst: &mut [u8],
        ) -> Result<usize, SiftError> {
            if !self.use_zstd {
                return Err(SiftError::unsupported("zstd disabled", "use lz4"));
            }
            rle_compress(src, dst)
        }
        fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            rle_decompress(src, dst)
        }
        fn log(&self, _: u8, _: &str) {}
    }

    fn rle_compress(src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        let mut out = 0usize;
        let mut i = 0usize;
        while i < src.len() {
            if src[i] == 0 {
                let mut run = 1usize;
                while i + run < src.len() && src[i + run] == 0 && run < 255 {
                    run += 1;
                }
                if out + 2 > dst.len() {
                    return Err(SiftError::InvalidParam {
                        msg: "dst full".into(),
                    });
                }
                dst[out] = 0;
                dst[out + 1] = run as u8;
                out += 2;
                i += run;
            } else {
                if out + 1 > dst.len() {
                    return Err(SiftError::InvalidParam {
                        msg: "dst full".into(),
                    });
                }
                dst[out] = src[i];
                out += 1;
                i += 1;
            }
        }
        Ok(out)
    }

    fn rle_decompress(src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        let mut i = 0usize;
        let mut o = 0usize;
        while i < src.len() {
            if src[i] == 0 {
                let run = src[i + 1] as usize;
                dst[o..o + run].fill(0);
                o += run;
                i += 2;
            } else {
                dst[o] = src[i];
                o += 1;
                i += 1;
            }
        }
        assert_eq!(o, dst.len());
        Ok(())
    }

    for use_zstd in [true, false] {
        let host = MockCompressHost { use_zstd };
        let wire = part.serialize_with_host(&host);
        let flags = u16::from_le_bytes([wire[6], wire[7]]);
        let want_flag = if use_zstd {
            SIFT_DYN_WIRE_ZSTD
        } else {
            SIFT_DYN_WIRE_LZ4
        };
        assert_ne!(flags & want_flag, 0);
        assert_eq!(
            DynPart::deserialize(&wire).unwrap_err().status(),
            SiftStatus::ErrUnsupported
        );
        let loaded = DynPart::deserialize_with_host(&wire, &host).unwrap();
        for (row, orig) in docs.iter().enumerate() {
            let got = loaded.reconstruct_jsonb(row as u32).unwrap().unwrap();
            let orig_c = JsonbContainer::parse(orig).unwrap();
            let got_c = JsonbContainer::parse(&got).unwrap();
            assert_eq!(orig_c.len(), got_c.len());
            for entry in orig_c.object_iter().unwrap() {
                let (k, v) = entry.unwrap();
                assert_eq!(got_c.get_key(k).unwrap(), Some(v));
            }
        }
    }
}
