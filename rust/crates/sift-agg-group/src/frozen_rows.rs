//! Safe frozen-table row diversion and partitioned replay (`FrozenRowSpill`).
//!
//! Mirrors `src/agg/group/rows.{h,c}` with a compile-time safety upgrade eliminating
//! historical `arms_sink()` NULL derefs on zone-elided `FILTER` columns (`d0c3b6e4a4`):
//! [`FrozenRowSpill::divert_rows`] accepts `&mut [BatchCol<'a>]` and unconditionally
//! calls `col.ensure_ready(&mut loader)?` on every column before serializing any row.

use sift_abi::bytes::{i32_at, i64_at, u32_at, u64_at};
use std::sync::Arc;

use sift_host::SiftError;
use sift_ht::{MemSpillStore, SpillFile, SpillStore};
use sift_vec::{
    BatchCol, BatchSel, BitMask2048, ByteArena, ColData, ColVec, Interval16, Num256, OffsetStrView,
    OwnedColData, OwnedColVec, PgDatum, PgTypeMeta, STRVIEW_INLINE_MAX, Uuid16, VEC_LEN, VecTag,
};

/// Number of hash partitions for frozen-group row spill (`32`, matching `src/agg/group/rows.c`).
pub const FROZEN_SPILL_PARTS: usize = 32;

/// Statistics for [`FrozenRowSpill`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrozenRowStats {
    pub rows_diverted: u64,
    pub bytes_written: u64,
    pub columns_materialized: u64,
    pub partitions_replayed: u32,
}

/// Decoded batch replayed from one [`FrozenRowSpill`] partition.
#[derive(Clone, Debug)]
pub struct ReplayedRowBatch {
    pub cols: Vec<OwnedColVec>,
    pub sel: BatchSel,
}

/// Partitioned row-spill buffer used when a group table is frozen.
#[derive(Debug)]
pub struct FrozenRowSpill<S: SpillStore = MemSpillStore> {
    store: S,
    col_tags: Vec<VecTag>,
    col_scales: Vec<i16>,
    parts: Vec<Option<S::File>>,
    part_rows: [u64; FROZEN_SPILL_PARTS],
    row_buf: Vec<u8>,
    stats: FrozenRowStats,
}

impl FrozenRowSpill<MemSpillStore> {
    pub fn with_mem_store(col_tags: Vec<VecTag>, col_scales: Vec<i16>) -> Self {
        Self::new(MemSpillStore::new(), col_tags, col_scales)
    }
}

impl<S: SpillStore> FrozenRowSpill<S> {
    pub fn new(store: S, col_tags: Vec<VecTag>, col_scales: Vec<i16>) -> Self {
        let parts = (0..FROZEN_SPILL_PARTS).map(|_| None).collect();
        Self {
            store,
            col_tags,
            col_scales,
            parts,
            part_rows: [0; FROZEN_SPILL_PARTS],
            row_buf: Vec::with_capacity(256),
            stats: FrozenRowStats::default(),
        }
    }

    #[inline]
    pub const fn stats(&self) -> FrozenRowStats {
        self.stats
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stats.rows_diverted == 0
    }

    /// Diverts a batch of unseen rows `(rows[k], hashes[k])` into 32 hash partitions.
    ///
    /// **Compile-time safety guarantee**: Every `BatchCol::ElidedByZoneProof` column
    /// in `cols` is materialized via `ensure_ready(&mut loader)?` before any byte is
    /// serialized, making NULL/uninitialized-vector crashes on replay impossible.
    pub fn divert_rows<'a, F>(
        &mut self,
        cols: &mut [BatchCol<'a>],
        rows: &[u16],
        hashes: &[u64],
        mut loader: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
    {
        if rows.is_empty() {
            return Ok(());
        }
        if cols.len() != self.col_tags.len() {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "FrozenRowSpill expected {} columns, got {}",
                    self.col_tags.len(),
                    cols.len()
                ),
            });
        }

        // Materialize every zone-elided column BEFORE serializing any row.
        let mut ready_cols = Vec::with_capacity(cols.len());
        for col in cols.iter_mut() {
            let was_elided = col.is_elided();
            let v = col.ensure_ready(&mut loader)?;
            if was_elided {
                self.stats.columns_materialized += 1;
            }
            ready_cols.push(*v);
        }

        for (&row_u16, &hash) in rows.iter().zip(hashes.iter()) {
            let part = ((hash >> 59) as usize) & (FROZEN_SPILL_PARTS - 1);
            encode_row_record(&ready_cols, usize::from(row_u16), &mut self.row_buf);
            if self.parts[part].is_none() {
                self.parts[part] = Some(self.store.create_temp()?);
            }
            if let Some(f) = self.parts[part].as_mut() {
                f.write_all(&self.row_buf)?;
            }
            self.part_rows[part] += 1;
            self.stats.rows_diverted += 1;
            self.stats.bytes_written += self.row_buf.len() as u64;
        }
        Ok(())
    }

    /// Replays all non-empty partitions as `<= 2048`-row [`ReplayedRowBatch`] chunks.
    pub fn drain_replay_batches(&mut self) -> Result<Vec<ReplayedRowBatch>, SiftError> {
        let mut batches = Vec::new();
        for p in 0..FROZEN_SPILL_PARTS {
            let Some(mut f) = self.parts[p].take() else {
                continue;
            };
            let n_rows = self.part_rows[p];
            self.part_rows[p] = 0;
            if n_rows == 0 {
                continue;
            }
            f.seek(0)?;
            self.stats.partitions_replayed += 1;

            let mut raw_rows: Vec<Vec<u8>> = Vec::new();
            let mut len_buf = [0u8; 4];
            while f.read_maybe_eof(&mut len_buf)? == 4 {
                let rlen = u32::from_le_bytes(len_buf) as usize;
                let mut payload = vec![0u8; rlen];
                f.read_exact(&mut payload)?;
                raw_rows.push(payload);
                if raw_rows.len() == VEC_LEN {
                    batches.push(decode_batch_from_records(
                        &raw_rows,
                        &self.col_tags,
                        &self.col_scales,
                    )?);
                    raw_rows.clear();
                }
            }
            if !raw_rows.is_empty() {
                batches.push(decode_batch_from_records(
                    &raw_rows,
                    &self.col_tags,
                    &self.col_scales,
                )?);
            }
        }
        Ok(batches)
    }
}

fn encode_row_record(cols: &[ColVec<'_>], row: usize, dst: &mut Vec<u8>) {
    dst.clear();
    dst.extend_from_slice(&0u32.to_le_bytes()); // placeholder for record length
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];

    for col in cols {
        if col.nan_at(row) {
            dst.push(2); // NaN
            continue;
        }
        if !col.valid_at(row) {
            dst.push(0); // NULL
            continue;
        }
        dst.push(1); // valid value
        match col.data {
            ColData::Bool(v) => dst.push(u8::from(v[row] != 0)),
            ColData::I32(v) => dst.extend_from_slice(&v[row].to_le_bytes()),
            ColData::I64(v) | ColData::Num64 { vals: v, .. } => {
                dst.extend_from_slice(&v[row].to_le_bytes())
            }
            ColData::F64(v) => dst.extend_from_slice(&v[row].to_bits().to_le_bytes()),
            ColData::Num128 { vals, .. } => dst.extend_from_slice(&vals[row].to_le_bytes()),
            ColData::Num256 { vals, .. } => {
                for l in vals[row].0 {
                    dst.extend_from_slice(&l.to_le_bytes());
                }
            }
            ColData::Uuid(v) => dst.extend_from_slice(&v[row].to_bytes()),
            ColData::Interval(v) => {
                dst.extend_from_slice(&v[row].time.to_le_bytes());
                dst.extend_from_slice(&v[row].day.to_le_bytes());
                dst.extend_from_slice(&v[row].month.to_le_bytes());
            }
            ColData::Str(_) | ColData::Dict32 { .. } => {
                let b = col.str_at(row, &mut tmp).unwrap_or(&[]);
                dst.extend_from_slice(&(b.len() as u32).to_le_bytes());
                dst.extend_from_slice(b);
            }
            ColData::Datum { vals, .. } => {
                dst.extend_from_slice(&(vals[row].0 as u64).to_le_bytes())
            }
            ColData::Const(_) => {}
        }
    }

    let payload_len = (dst.len() - 4) as u32;
    dst[0..4].copy_from_slice(&payload_len.to_le_bytes());
}

fn decode_fixed_col<T: Copy, F>(
    records: &[Vec<u8>],
    offsets: &mut [usize],
    init: T,
    elem_bytes: usize,
    valid: &mut BitMask2048,
    nan: &mut BitMask2048,
    has_nan: &mut bool,
    all_valid: &mut bool,
    parse: F,
) -> Result<Box<[T]>, SiftError>
where
    F: Fn(&[u8]) -> T,
{
    let n = records.len();
    let mut v = vec![init; n];
    for r in 0..n {
        let st = read_state(&records[r], &mut offsets[r])?;
        if st == 1 {
            let b = take_bytes(&records[r], &mut offsets[r], elem_bytes)?;
            v[r] = parse(b);
            valid.set(r);
        } else {
            *all_valid = false;
            if st == 2 {
                nan.set(r);
                *has_nan = true;
            }
        }
    }
    Ok(v.into_boxed_slice())
}

fn decode_batch_from_records(
    records: &[Vec<u8>],
    tags: &[VecTag],
    scales: &[i16],
) -> Result<ReplayedRowBatch, SiftError> {
    let n = records.len();
    let n16 = n as u16;
    let ncols = tags.len();
    let mut offsets = vec![0usize; n];
    let mut cols = Vec::with_capacity(ncols);

    for (c, &tag) in tags.iter().enumerate().take(ncols) {
        let scale = scales.get(c).copied().unwrap_or(0);
        let mut valid = BitMask2048::ZERO;
        let mut nan = BitMask2048::ZERO;
        let mut has_nan = false;
        let mut all_valid = true;

        let data = match tag {
            VecTag::Bool => OwnedColData::Bool(decode_fixed_col(
                records,
                &mut offsets,
                0u8,
                1,
                &mut valid,
                &mut nan,
                &mut has_nan,
                &mut all_valid,
                |b| b[0],
            )?),
            VecTag::I32 => OwnedColData::I32(decode_fixed_col(
                records,
                &mut offsets,
                0i32,
                4,
                &mut valid,
                &mut nan,
                &mut has_nan,
                &mut all_valid,
                |b| i32_at(b, 0),
            )?),
            VecTag::I64 | VecTag::Num64 => {
                let vals = decode_fixed_col(
                    records,
                    &mut offsets,
                    0i64,
                    8,
                    &mut valid,
                    &mut nan,
                    &mut has_nan,
                    &mut all_valid,
                    |b| i64_at(b, 0),
                )?;
                if tag == VecTag::Num64 {
                    OwnedColData::Num64 {
                        vals,
                        scale,
                        nan: has_nan.then(|| Box::new(nan)),
                    }
                } else {
                    OwnedColData::I64(vals)
                }
            }
            VecTag::F64 => OwnedColData::F64(decode_fixed_col(
                records,
                &mut offsets,
                0.0f64,
                8,
                &mut valid,
                &mut nan,
                &mut has_nan,
                &mut all_valid,
                |b| f64::from_bits(u64_at(b, 0)),
            )?),
            VecTag::Num128 => {
                let vals = decode_fixed_col(
                    records,
                    &mut offsets,
                    0i128,
                    16,
                    &mut valid,
                    &mut nan,
                    &mut has_nan,
                    &mut all_valid,
                    |b| {
                        let mut arr = [0u8; 16];
                        arr.copy_from_slice(b);
                        i128::from_le_bytes(arr)
                    },
                )?;
                OwnedColData::Num128 {
                    vals,
                    scale,
                    nan: has_nan.then(|| Box::new(nan)),
                }
            }
            VecTag::Num256 => {
                let vals = decode_fixed_col(
                    records,
                    &mut offsets,
                    Num256::ZERO,
                    32,
                    &mut valid,
                    &mut nan,
                    &mut has_nan,
                    &mut all_valid,
                    |b| {
                        Num256(core::array::from_fn(|k| {
                            let c = &b[k * 8..(k + 1) * 8];
                            u64_at(c, 0)
                        }))
                    },
                )?;
                OwnedColData::Num256 {
                    vals,
                    scale,
                    nan: has_nan.then(|| Box::new(nan)),
                }
            }
            VecTag::Str | VecTag::Dict32 => {
                let mut arena = ByteArena::new();
                let mut views = Vec::with_capacity(n);
                for r in 0..n {
                    let st = read_state(&records[r], &mut offsets[r])?;
                    if st == 1 {
                        let lb = take_bytes(&records[r], &mut offsets[r], 4)?;
                        let len = u32_at(lb, 0) as usize;
                        let sb = take_bytes(&records[r], &mut offsets[r], len)?;
                        views.push(OffsetStrView::intern(sb, &mut arena)?);
                        valid.set(r);
                    } else {
                        views.push(OffsetStrView::EMPTY);
                        all_valid = false;
                    }
                }
                OwnedColData::Str {
                    views: views.into_boxed_slice(),
                    arena: Arc::new(arena),
                }
            }
            VecTag::Uuid => OwnedColData::Uuid(decode_fixed_col(
                records,
                &mut offsets,
                Uuid16::default(),
                16,
                &mut valid,
                &mut nan,
                &mut has_nan,
                &mut all_valid,
                |b| {
                    let mut arr = [0u8; 16];
                    arr.copy_from_slice(b);
                    Uuid16::from_bytes(arr)
                },
            )?),
            VecTag::Interval => OwnedColData::Interval(decode_fixed_col(
                records,
                &mut offsets,
                Interval16::default(),
                16,
                &mut valid,
                &mut nan,
                &mut has_nan,
                &mut all_valid,
                |b| Interval16 {
                    time: i64_at(b, 0),
                    day: i32_at(b, 8),
                    month: i32_at(b, 12),
                },
            )?),
            VecTag::Datum => {
                let vals = decode_fixed_col(
                    records,
                    &mut offsets,
                    PgDatum::default(),
                    8,
                    &mut valid,
                    &mut nan,
                    &mut has_nan,
                    &mut all_valid,
                    |b| PgDatum(u64_at(b, 0) as usize),
                )?;
                OwnedColData::Datum {
                    vals,
                    meta: PgTypeMeta::default(),
                }
            }
            VecTag::Const => OwnedColData::Const(sift_vec::OwnedConstVal::Null),
        };

        cols.push(OwnedColVec {
            data,
            valid: (!all_valid).then(|| Box::new(valid)),
            len: n16,
        });
    }

    Ok(ReplayedRowBatch {
        cols,
        sel: BatchSel::all(n16),
    })
}

#[inline]
fn read_state(buf: &[u8], pos: &mut usize) -> Result<u8, SiftError> {
    take_bytes(buf, pos, 1).map(|s| s[0])
}

#[inline]
fn take_bytes<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], SiftError> {
    let end = pos.checked_add(len).ok_or_else(|| SiftError::CorruptData {
        msg: "frozen row record offset overflow".to_owned(),
        detail: String::new(),
    })?;
    let slice = buf.get(*pos..end).ok_or_else(|| SiftError::CorruptData {
        msg: "truncated frozen row spill record".to_owned(),
        detail: format!("need {end} bytes, have {}", buf.len()),
    })?;
    *pos = end;
    Ok(slice)
}
