//! Safe columnar chunk-spool planning, layer selection, chunk writing/flushing,
//! and dictionary/chunk reading driver drained from `src/col/f1/colspool.c` into
//! `#![forbid(unsafe_code)]` Rust.

use sift_host::SiftError;

use crate::f1_c_logic::{spool_dict_cap, spool_layer_gain_ok, spool_plan_chunk_rows};

pub(crate) const CHUNK_ROWS_MIN: u32 = 512;
pub(crate) const PROBE_ROWS: u32 = 4096;
pub(crate) const PICK_ROWS: u32 = 2048;
pub(crate) const PRICE_ROWS: u32 = 4096;
pub(crate) const DICT_MEM_FACTOR: usize = 3;
pub(crate) const LAYER_GAIN_PCT: u64 = 20;

pub const LAYER_CASCADE: usize = 0;
pub(crate) const LAYER_LZ4: usize = 1;
pub const LAYER_ZSTD: usize = 2;
pub(crate) const LAYER_NONE: usize = 3;

/// Spool compression layer metadata (`layers[]` in `colspool.c`).
#[derive(Copy, Clone, Debug)]
pub(crate) struct SpoolLayerDef {
    pub name: &'static str,
    pub spec: &'static str,
    pub alg: i32,
}

pub(crate) const SPOOL_LAYERS: [SpoolLayerDef; 4] = [
    SpoolLayerDef {
        name: "cascade",
        spec: "auto",
        alg: 0,
    },
    SpoolLayerDef {
        name: "lz4",
        spec: "lz4",
        alg: 1,
    },
    SpoolLayerDef {
        name: "zstd",
        spec: "zstd:1",
        alg: 2,
    },
    SpoolLayerDef {
        name: "none",
        spec: "none",
        alg: 0,
    },
];

/// Host callbacks for `ChunkPlanDriver` and `ChunkSpoolDriver`.
pub trait ColSpoolHost {
    fn layer_available(&self, alg: i32) -> bool;
    fn policy_set(&mut self, layer: usize, spec: &str) -> Result<(), SiftError>;
    fn measure_memory(&mut self, probe_n: u32) -> Result<(usize, f64), SiftError>;
    fn price_rows(
        &mut self,
        n: u32,
        chunk_rows: u32,
        mem_cap: usize,
        dict_cap: usize,
    ) -> Result<u64, SiftError>;
}

/// Safe chunk spool plan (`SiftChunkPlan`).
#[derive(Clone, Debug)]
pub struct ChunkPlanState {
    pub ncols: usize,
    pub str_cols: Vec<bool>,
    pub nstr: usize,
    pub chunk_rows: u32,
    pub mem_cap: usize,
    pub dict_cap: usize,
    pub layer: usize,
    pub row_bytes: f64,
}

impl ChunkPlanState {
    /// Builds a chunk spool plan (`sift_chunkplan_make`), returning `None` if row memory
    /// prevents fitting at least `CHUNK_ROWS_MIN` rows in `share / max(nspools, 1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn build<H: ColSpoolHost>(
        host: &mut H,
        str_cols: Vec<bool>,
        n: u32,
        nspools: i32,
        share: usize,
        chunk_rows_max: u32,
        test_layer: i32,
        test_unbounded: bool,
        test_chunk_rows: i32,
    ) -> Result<Option<Self>, SiftError> {
        let ncols = str_cols.len();
        let nstr = str_cols.iter().filter(|&&b| b).count();
        let spool_share = share / (nspools.max(1) as usize);
        let dict_cap = spool_dict_cap(nstr as i32, spool_share);
        let dict_mem = nstr * dict_cap * DICT_MEM_FACTOR;
        host.policy_set(LAYER_CASCADE, SPOOL_LAYERS[LAYER_CASCADE].spec)?;
        let (fixed, per_row) = host.measure_memory(n.min(PROBE_ROWS))?;
        let (mut chunk, mut fits) = spool_plan_chunk_rows(
            spool_share,
            fixed,
            dict_mem,
            per_row,
            CHUNK_ROWS_MIN,
            chunk_rows_max,
        );
        if test_unbounded {
            chunk = chunk_rows_max;
            fits = true;
        }
        if test_chunk_rows > 0 {
            chunk = test_chunk_rows as u32;
            fits = true;
        }
        if !fits {
            return Ok(None);
        }
        let chunk_rows = chunk;
        let mut p = Self {
            ncols,
            str_cols,
            nstr,
            chunk_rows,
            mem_cap: spool_share,
            dict_cap,
            layer: LAYER_CASCADE,
            row_bytes: 0.0,
        };
        p.pick_layer(host, n.min(PICK_ROWS), test_layer)?;
        let priced = n.min(PRICE_ROWS);
        let priced_bytes = host.price_rows(priced, p.chunk_rows, p.mem_cap, p.dict_cap)?;
        p.row_bytes = (priced_bytes as f64) / (priced as f64);
        Ok(Some(p))
    }

    fn pick_layer<H: ColSpoolHost>(
        &mut self,
        host: &mut H,
        sample_n: u32,
        test_layer: i32,
    ) -> Result<(), SiftError> {
        if test_layer > 0 {
            let l = if test_layer == 4 {
                LAYER_NONE
            } else {
                (test_layer - 1) as usize
            };
            self.layer = l;
            host.policy_set(l, SPOOL_LAYERS[l].spec)?;
            return Ok(());
        }
        let heavy = if host.layer_available(SPOOL_LAYERS[LAYER_ZSTD].alg) {
            LAYER_ZSTD
        } else if host.layer_available(SPOOL_LAYERS[LAYER_LZ4].alg) {
            LAYER_LZ4
        } else {
            LAYER_CASCADE
        };
        self.layer = LAYER_CASCADE;
        host.policy_set(LAYER_CASCADE, SPOOL_LAYERS[LAYER_CASCADE].spec)?;
        if heavy == LAYER_CASCADE {
            return Ok(());
        }
        let plain = host.price_rows(sample_n, self.chunk_rows, self.mem_cap, self.dict_cap)?;
        self.layer = heavy;
        host.policy_set(heavy, SPOOL_LAYERS[heavy].spec)?;
        let heavy_bytes =
            host.price_rows(sample_n, self.chunk_rows, self.mem_cap, self.dict_cap)?;
        if !spool_layer_gain_ok(plain, heavy_bytes, LAYER_GAIN_PCT) {
            self.layer = LAYER_CASCADE;
            host.policy_set(LAYER_CASCADE, SPOOL_LAYERS[LAYER_CASCADE].spec)?;
        }
        Ok(())
    }

    pub fn layer_name(&self) -> &'static str {
        SPOOL_LAYERS[self.layer].name
    }
}

/// Host callbacks for `ChunkSpoolState` chunk writing/sealing/reading.
pub trait ChunkSpoolIo {
    fn open_batch(&mut self, rows: u32) -> Result<(), SiftError>;
    fn batch_nrows(&self) -> u32;
    fn batch_add_rows(&mut self, offset: u32, take: u32) -> Result<(), SiftError>;
    fn flush_chunk(&mut self) -> Result<u32, SiftError>;
    fn release_batch(&mut self) -> Result<(), SiftError>;
    fn over_share(&self, mem_cap: usize) -> bool;
    fn mark_dict_pos(&mut self) -> Result<(), SiftError>;
    fn serialize_dicts(&mut self) -> Result<u64, SiftError>;
    fn reset_write_cxt(&mut self);
    fn read_setup(&mut self, has_dicts: bool) -> Result<(), SiftError>;
    fn read_one_chunk(&mut self) -> Result<u32, SiftError>;
}

/// Safe stateful chunk-spool writer/reader (`SiftChunkSpool`).
#[derive(Debug, Default)]
pub struct ChunkSpoolState {
    pub chunk_rows: u32,
    pub mem_cap: usize,
    pub fbytes: u64,
    pub chunks_end: u64,
    pub rread: u64,
    pub has_batch: bool,
    pub reading: bool,
}

impl ChunkSpoolState {
    pub fn new(chunk_rows: u32, mem_cap: usize) -> Self {
        Self {
            chunk_rows,
            mem_cap,
            ..Self::default()
        }
    }

    pub fn add_rows<H: ChunkSpoolIo>(&mut self, host: &mut H, mut n: u32) -> Result<(), SiftError> {
        if !self.has_batch {
            host.open_batch(self.chunk_rows)?;
            self.has_batch = true;
        }
        let mut off = 0u32;
        while n > 0 {
            let cur = host.batch_nrows();
            let take = n.min(self.chunk_rows.saturating_sub(cur));
            host.batch_add_rows(off, take)?;
            off += take;
            n -= take;
            if host.batch_nrows() >= self.chunk_rows {
                let len = host.flush_chunk()?;
                if len > 0 {
                    self.fbytes += 4 + u64::from(len);
                }
            } else if host.over_share(self.mem_cap) {
                let len = host.flush_chunk()?;
                if len > 0 {
                    self.fbytes += 4 + u64::from(len);
                }
                host.release_batch()?;
            }
        }
        Ok(())
    }

    pub fn seal<H: ChunkSpoolIo>(&mut self, host: &mut H) -> Result<(), SiftError> {
        if self.has_batch && host.batch_nrows() > 0 {
            let len = host.flush_chunk()?;
            if len > 0 {
                self.fbytes += 4 + u64::from(len);
            }
        }
        self.chunks_end = self.fbytes;
        host.mark_dict_pos()?;
        let dbytes = host.serialize_dicts()?;
        self.fbytes += dbytes;
        host.reset_write_cxt();
        self.has_batch = false;
        Ok(())
    }

    pub fn read_into<H: ChunkSpoolIo>(&mut self, host: &mut H) -> Result<bool, SiftError> {
        if self.chunks_end == 0 {
            return Ok(false);
        }
        if !self.reading {
            host.read_setup(self.fbytes > self.chunks_end)?;
            self.reading = true;
        }
        if self.rread >= self.chunks_end {
            return Ok(false);
        }
        let len = host.read_one_chunk()?;
        self.rread += 4 + u64::from(len);
        Ok(true)
    }
}
