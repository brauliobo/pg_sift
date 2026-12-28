//! Unit tests covering safe Format 1 analytical preagg evaluation and columnar
//! chunk-spool drivers (`engine::preagg_eval`, `spool_driver`).

use sift_f1_col::engine::preagg_eval::{
    BT_GREATER, BT_LESS, COL_CMP_CONTAINS, COL_CMP_EQ, COL_CMP_PREFIX, CubeAggMeta, IntRangeBound,
    LeafPredVerdictArgs, SAGG_COUNT, SAGG_MIN, SAGG_SUM, SF1O_EQ, SF1O_GE, SF1O_LT, SF1P_ANY,
    SF1P_CMP, SF1P_NOTNULL, SF1P_NULL, SF1V_ALL, SF1V_NONE, SF1V_SOME, SIFT_F1_ZONE_READ,
    cube_bind_hist_slots, cube_seg_leaf_select, dict_count_implies, eval_cube_unit_verdict,
    eval_zone_tests_net, expand_presence_chunks, leaf_pred_passes_int, leaf_pred_passes_str_eq,
    leaf_pred_verdict, rollup_collect_dims, rollup_map_dims,
};
use sift_f1_col::rowfile_driver::{RowFileDriver, RowFileHost};
use sift_f1_col::spool_driver::{
    ChunkPlanState, ChunkSpoolIo, ChunkSpoolState, ColSpoolHost, LAYER_CASCADE, LAYER_ZSTD,
};
use sift_host::SiftError;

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
