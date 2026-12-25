//! Unit tests covering safe Format 1 analytical preagg evaluation and columnar
//! chunk-spool drivers (`engine::preagg_eval`, `spool_driver`).

use sift_f1_col::engine::preagg_eval::{
    BT_EQUAL, BT_GREATER, BT_LESS, COLOP_CONTAINS, COLOP_EQ, COLOP_PREFIX, CubeAggMeta,
    IntRangeBound, SAGG_COUNT, SAGG_MIN, SAGG_SUM, SF1O_EQ, SF1O_GE, SF1O_LT, SF1P_ANY, SF1P_CMP,
    SF1P_NOTNULL, SF1P_NULL, SF1V_ALL, SF1V_NONE, SF1V_SOME, SIFT_F1_ZONE_READ, SegFastTracker,
    cube_bind_hist_slots, cube_seg_leaf_select, dict_count_implies, eval_cube_unit_verdict,
    eval_zone_tests_net, expand_presence_chunks, leaf_pred_passes_int, leaf_pred_passes_str_eq,
    leaf_pred_verdict, rollup_collect_dims, rollup_map_dims,
};
use sift_f1_col::rowfile_driver::{RowFileDriver, RowFileHost};
use sift_f1_col::spool_driver::{
    ChunkPlanState, ChunkSpoolIo, ChunkSpoolState, ColSpoolHost, LAYER_CASCADE, LAYER_ZSTD,
};
use sift_host::SiftError;

#[test]
fn preagg_eval_predicates_zones_cube_and_rollups() {
    assert_eq!(
        leaf_pred_verdict(SF1P_NULL, 0, 0, &[], false, 10, 0, true, 1, 5, false),
        SF1V_NONE
    );
    assert_eq!(
        leaf_pred_verdict(SF1P_NOTNULL, 0, 0, &[], false, 10, 0, true, 1, 5, false),
        SF1V_ALL
    );
    assert_eq!(
        leaf_pred_verdict(SF1P_CMP, SF1O_GE, 5, &[], false, 10, 0, true, 5, 9, false),
        SF1V_ALL
    );
    assert_eq!(
        leaf_pred_verdict(SF1P_CMP, SF1O_LT, 5, &[], false, 10, 0, true, 5, 9, false),
        SF1V_NONE
    );
    assert_eq!(
        leaf_pred_verdict(SF1P_ANY, 0, 0, &[1, 7], false, 10, 0, true, 7, 7, false),
        SF1V_ALL
    );

    assert!(leaf_pred_passes_int(SF1P_NULL, 0, 0, &[], true, 0));
    assert!(!leaf_pred_passes_int(SF1P_CMP, SF1O_EQ, 5, &[], false, 6));
    assert!(leaf_pred_passes_int(SF1P_ANY, 0, 0, &[2, 4, 6], false, 4));
    assert!(leaf_pred_passes_str_eq(
        SF1P_ANY,
        0,
        &[b"red", b"blue"],
        b"blue"
    ));

    let znet = eval_zone_tests_net(&[(SF1P_CMP, 1), (SF1P_NULL, 2)], |i| {
        Some(if i == 0 { SF1V_ALL } else { SF1V_SOME })
    });
    assert_eq!(znet, 2);
    let zread = eval_zone_tests_net(&[(SF1P_CMP, 1)], |_| Some(SF1V_NONE));
    assert_eq!(zread, SIFT_F1_ZONE_READ);

    let (v, exc, alone, by_grp) =
        eval_cube_unit_verdict(&[(SF1P_CMP, 0), (SF1P_NULL, 3)], 0, |_| Some(SF1V_SOME));
    assert_eq!((v, exc, alone, by_grp), (SF1V_SOME, 3, true, true));

    let aggs = [
        CubeAggMeta {
            kind: SAGG_COUNT as i32,
            leaf: 0,
            is_float: false,
            linear: false,
            sketch: false,
        },
        CubeAggMeta {
            kind: SAGG_SUM as i32,
            leaf: 2,
            is_float: false,
            linear: false,
            sketch: false,
        },
        CubeAggMeta {
            kind: SAGG_MIN as i32,
            leaf: 2,
            is_float: false,
            linear: false,
            sketch: false,
        },
    ];
    let slots = cube_bind_hist_slots(&aggs, 0, 0, &[2], &[true], &[false], &[true]).unwrap();
    assert_eq!(slots, vec![-1, 0, 0]);
    assert_eq!(cube_seg_leaf_select(1, false, 1, false, -1, &[1]), 1);
    assert_eq!(cube_seg_leaf_select(1, false, 1, false, -1, &[2]), -1);

    assert_eq!(rollup_collect_dims(&[1], &[2, 1], 4), Some(vec![1, 2]));
    assert_eq!(
        rollup_map_dims(&[2, 1], &[false, true], &[1], &[true], &[2]),
        Some((vec![1], vec![0]))
    );

    let mut out = Vec::new();
    let word = 0b1010_0001u64.to_le_bytes();
    expand_presence_chunks(&[], 1, &word, 1, 2, |ch| out.extend_from_slice(ch));
    assert_eq!(out, vec![64, 69, 71]);

    let mut rb = IntRangeBound::default();
    rb.apply(BT_GREATER, 10);
    rb.apply(BT_LESS, 20);
    assert_eq!((rb.lo, rb.hi), (11, 19));
    rb.apply(BT_EQUAL, 15);
    assert_eq!((rb.lo, rb.hi), (15, 15));
    let mut ovf = IntRangeBound::default();
    ovf.apply(BT_LESS, i64::MIN);
    assert!(ovf.lo > ovf.hi);

    assert!(dict_count_implies(
        1,
        COLOP_PREFIX,
        b"foobar",
        1,
        COLOP_CONTAINS,
        b"oba"
    ));
    assert!(!dict_count_implies(
        1, COLOP_EQ, b"abc", 1, COLOP_EQ, b"abd"
    ));

    let mut tr = SegFastTracker::default();
    assert_eq!(tr.probe(0x1000), 0);
    tr.record(0x1000, true);
    assert_eq!(tr.probe(0x1000), 1);
    tr.record_range(0x2000, true, &[7, 9]);
    assert!(tr.range_unit_needs_read(0x2000, 7));
    assert!(!tr.range_unit_needs_read(0x2000, 8));
}

struct MockSpoolPlanHost {
    last_layer: usize,
}

impl ColSpoolHost for MockSpoolPlanHost {
    fn layer_available(&self, alg: i32) -> bool {
        alg == 2
    }
    fn policy_set(&mut self, layer: usize, _spec: &str) -> Result<(), SiftError> {
        self.last_layer = layer;
        Ok(())
    }
    fn measure_memory(&mut self, _probe_n: u32) -> Result<(usize, f64), SiftError> {
        Ok((4096, 64.0))
    }
    fn price_rows(&mut self, n: u32, _: u32, _: usize, _: usize) -> Result<u64, SiftError> {
        Ok(if self.last_layer == LAYER_ZSTD {
            u64::from(n) * 10
        } else {
            u64::from(n) * 30
        })
    }
}

struct MockSpoolIo {
    rows_in_batch: u32,
    chunks: Vec<u32>,
    read_idx: usize,
}

impl ChunkSpoolIo for MockSpoolIo {
    fn open_batch(&mut self, _rows: u32) -> Result<(), SiftError> {
        Ok(())
    }
    fn batch_nrows(&self) -> u32 {
        self.rows_in_batch
    }
    fn batch_add_rows(&mut self, _off: u32, take: u32) -> Result<(), SiftError> {
        self.rows_in_batch += take;
        Ok(())
    }
    fn flush_chunk(&mut self) -> Result<u32, SiftError> {
        let len = self.rows_in_batch * 8;
        self.chunks.push(len);
        self.rows_in_batch = 0;
        Ok(len)
    }
    fn release_batch(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn over_share(&self, _mem_cap: usize) -> bool {
        false
    }
    fn mark_dict_pos(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn serialize_dicts(&mut self) -> Result<u64, SiftError> {
        Ok(16)
    }
    fn reset_write_cxt(&mut self) {}
    fn read_setup(&mut self, _has_dicts: bool) -> Result<(), SiftError> {
        Ok(())
    }
    fn read_one_chunk(&mut self) -> Result<u32, SiftError> {
        let len = self.chunks[self.read_idx];
        self.read_idx += 1;
        Ok(len)
    }
}

#[test]
fn spool_driver_plan_and_chunk_lifecycle() {
    let mut ph = MockSpoolPlanHost {
        last_layer: LAYER_CASCADE,
    };
    let plan = ChunkPlanState::build(
        &mut ph,
        vec![true, false],
        2000,
        1,
        16 << 20,
        16384,
        0,
        false,
        0,
    )
    .unwrap()
    .unwrap();
    assert_eq!(plan.layer, LAYER_ZSTD);
    assert_eq!(plan.layer_name(), "zstd");
    assert!((plan.row_bytes - 10.0).abs() < 1e-6);

    let mut io = MockSpoolIo {
        rows_in_batch: 0,
        chunks: Vec::new(),
        read_idx: 0,
    };
    let mut sp = ChunkSpoolState::new(100, 1 << 20);
    sp.add_rows(&mut io, 250).unwrap();
    sp.seal(&mut io).unwrap();
    assert_eq!(io.chunks, vec![800, 800, 400]);
    let mut nchunks = 0;
    while sp.read_into(&mut io).unwrap() {
        nchunks += 1;
    }
    assert_eq!(nchunks, 3);
}

#[test]
fn rowfile_driver_mem_and_file_roundtrip() {
    struct MockRf {
        file: Vec<u8>,
        pos: usize,
    }
    impl RowFileHost for MockRf {
        type Buf = Vec<u8>;
        fn alg(&self) -> i32 {
            0
        }
        fn compress(&mut self, _: i32, _: &[u8], _: &mut Vec<u8>) -> Result<usize, SiftError> {
            Ok(0)
        }
        fn decompress(&mut self, _: i32, _: &[u8], _: &mut [u8]) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn file_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
            self.file.extend_from_slice(data);
            Ok(())
        }
        fn file_rewind(&mut self) -> Result<(), SiftError> {
            self.pos = 0;
            Ok(())
        }
        fn file_read_hdr(&mut self, hdr: &mut [u8; 8]) -> Result<bool, SiftError> {
            if self.pos >= self.file.len() {
                return Ok(false);
            }
            hdr.copy_from_slice(&self.file[self.pos..self.pos + 8]);
            self.pos += 8;
            Ok(true)
        }
        fn file_read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
            dst.copy_from_slice(&self.file[self.pos..self.pos + dst.len()]);
            self.pos += dst.len();
            Ok(())
        }
    }
    for use_mem in [true, false] {
        let mut h = MockRf {
            file: Vec::new(),
            pos: 0,
        };
        let mut rf = RowFileDriver::new(16, use_mem, !use_mem, true, Vec::new());
        for i in 0u32..5 {
            rf.put_row(&mut h, &[i as u8; 4], 100 + i, i).unwrap();
        }
        rf.seal(&mut h).unwrap();
        assert!(rf.bytes > 0);
        let mut got = Vec::new();
        while let Some((x, c, at)) = rf.next_row_prep(&mut h).unwrap() {
            let b = rf.blk[at];
            rf.advance(4);
            got.push((x, c, b));
        }
        assert_eq!(
            got,
            vec![
                (100, 0, 0),
                (101, 1, 1),
                (102, 2, 2),
                (103, 3, 3),
                (104, 4, 4)
            ]
        );
    }
}
