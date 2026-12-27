//! Safe Rust window-spill row codec, sort-key planner, and peer-change tracker
//! (`src/agg/win/spill.c`, `#![forbid(unsafe_code)]`).

use crate::topn_scan::VEC_I32;
use sift_abi::pg::BYTEAOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_simd::agg::f8_cmp;

use crate::win::regroup::{
    CELL_VALUE, VEC_BOOL, VEC_DATUM, VEC_F64, VEC_I64, VEC_NUM64, VEC_NUM128, VEC_STRVIEW,
};

pub const PG_INT8_LT: u32 = 412;
pub(crate) const PG_INT8_GT: u32 = 413;
pub(crate) const PG_FLOAT8_LT: u32 = 672;
pub const PG_FLOAT8_GT: u32 = 674;
pub(crate) const PG_TEXT_LT: u32 = 664;
pub(crate) const PG_TEXT_GT: u32 = 666;
pub(crate) const PG_BYTEA_LT: u32 = 1957;
pub(crate) const PG_BYTEA_GT: u32 = 1959;

pub const INLINE_STR_MAX: usize = 12;

/// Spill sort-key classification matching `KeyKind` in `src/agg/win/spill.c`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpillKeyKind {
    Int8 = 0,
    Float8 = 1,
    Text = 2,
    Numeric = 3,
    Datum = 4,
    Bytea = 5,
}

/// Classifies a `SiftVecType` into a `SpillKeyKind`.
#[inline]
#[must_use]
pub const fn spill_key_kind(vec_type: u32) -> SpillKeyKind {
    match vec_type {
        VEC_I32 | VEC_I64 | VEC_BOOL => SpillKeyKind::Int8,
        VEC_F64 => SpillKeyKind::Float8,
        VEC_STRVIEW => SpillKeyKind::Text,
        VEC_NUM64 | VEC_NUM128 => SpillKeyKind::Numeric,
        VEC_DATUM => SpillKeyKind::Datum,
        _ => SpillKeyKind::Bytea,
    }
}

/// Maps `SpillKeyKind` to its PostgreSQL sort column type OID (`value_type`).
#[inline]
#[must_use]
pub const fn spill_value_type(kind: SpillKeyKind, datum_ktype: u32) -> u32 {
    match kind {
        SpillKeyKind::Int8 => INT8OID,
        SpillKeyKind::Float8 => FLOAT8OID,
        SpillKeyKind::Text => TEXTOID,
        SpillKeyKind::Numeric => NUMERICOID,
        SpillKeyKind::Datum => datum_ktype,
        SpillKeyKind::Bytea => BYTEAOID,
    }
}

/// Maps `(SpillKeyKind, desc)` to its PostgreSQL sort operator OID (`value_op`).
#[inline]
#[must_use]
pub const fn spill_value_op(kind: SpillKeyKind, desc: bool, klt: u32, kgt: u32) -> u32 {
    match kind {
        SpillKeyKind::Int8 => {
            if desc {
                PG_INT8_GT
            } else {
                PG_INT8_LT
            }
        }
        SpillKeyKind::Float8 => {
            if desc {
                PG_FLOAT8_GT
            } else {
                PG_FLOAT8_LT
            }
        }
        SpillKeyKind::Text => {
            if desc {
                PG_TEXT_GT
            } else {
                PG_TEXT_LT
            }
        }
        SpillKeyKind::Numeric | SpillKeyKind::Datum => {
            if desc {
                kgt
            } else {
                klt
            }
        }
        SpillKeyKind::Bytea => {
            if desc {
                PG_BYTEA_GT
            } else {
                PG_BYTEA_LT
            }
        }
    }
}

/// Returns the state-code of a real non-null, non-NaN value (`value_code`).
#[inline]
#[must_use]
pub(crate) const fn spill_value_code(desc: bool) -> i16 {
    if desc { 1 } else { 0 }
}

/// Compares two IEEE-754 `f64` values with PG equality semantics (`sift_f8_eq`: NaN == NaN).
#[inline]
#[must_use]
pub fn spill_f8_eq(a: f64, b: f64) -> bool {
    f8_cmp(a, b) == 0
}

/// Per-order-key metadata held in [`WinSpillCodec`].
#[derive(Copy, Clone, Debug)]
pub struct SpillOrdMeta {
    pub slot: usize,
    pub kind: SpillKeyKind,
    pub desc: bool,
    pub nulls_first: bool,
}

/// Safe stateful codec and peer-change tracker replacing `SiftWinSpill`'s
/// encoding, decoding, fixed-key comparison, and peer tracking (`src/agg/win/spill.c`).
#[derive(Debug)]
pub struct WinSpillCodec {
    pub ncols: usize,
    pub types: Vec<u32>,
    pub esz: Vec<usize>,
    pub typbyval: Vec<bool>,
    pub ord: Vec<SpillOrdMeta>,
    pub ord_is_float: Vec<bool>,
    pub ord_desc: Vec<bool>,
    pub raw_keys: bool,
    pub seq: i64,
    pub have_prev: bool,
    pub prev_code: Vec<i16>,
    pub prev_val: Vec<u64>,
    pub changes: Vec<i64>,
    pub scratch: Vec<u8>,
}

impl WinSpillCodec {
    /// Initializes codec metadata and peer-change accumulators.
    pub fn new(
        types: &[u32],
        esz: &[usize],
        typbyval: &[bool],
        ord_slots: &[usize],
        ord_desc: &[bool],
        ord_nulls_first: &[bool],
        can_raw_keys: bool,
    ) -> Self {
        let ncols = types.len();
        let n_ord = ord_slots.len();
        let mut ord = Vec::with_capacity(n_ord);
        let mut ord_is_float = Vec::with_capacity(n_ord);
        let mut raw_keys = can_raw_keys;
        for k in 0..n_ord {
            let slot = ord_slots[k];
            let kind = spill_key_kind(types[slot]);
            raw_keys &= matches!(kind, SpillKeyKind::Int8 | SpillKeyKind::Float8);
            ord_is_float.push(kind == SpillKeyKind::Float8);
            ord.push(SpillOrdMeta {
                slot,
                kind,
                desc: ord_desc[k],
                nulls_first: ord_nulls_first[k],
            });
        }
        Self {
            ncols,
            types: types.to_vec(),
            esz: esz.to_vec(),
            typbyval: typbyval.to_vec(),
            ord,
            ord_is_float,
            ord_desc: ord_desc.to_vec(),
            raw_keys,
            seq: 0,
            have_prev: false,
            prev_code: vec![0i16; n_ord],
            prev_val: vec![0u64; n_ord],
            changes: vec![0i64; n_ord],
            scratch: Vec::with_capacity(256),
        }
    }

    /// Encodes one row (`tag`, `states[..ncols]`, cell bytes + optional long string bytes)
    /// into `self.scratch`, invoking `ser_datum(col, datum_u64, &mut out)` for pass-by-ref datums.
    pub fn encode_payload<E, F>(
        &mut self,
        tag: u64,
        states: &[u8],
        raw_cells: &[&[u8]],
        long_strs: &[&[u8]],
        mut ser_datum: F,
    ) -> Result<&[u8], E>
    where
        F: FnMut(usize, u64, &mut Vec<u8>) -> Result<(), E>,
    {
        self.scratch.clear();
        self.scratch.extend_from_slice(&tag.to_ne_bytes());
        for c in 0..self.ncols {
            let st = states[c];
            self.scratch.push(st);
            if st != CELL_VALUE {
                continue;
            }
            if self.types[c] == VEC_DATUM && !self.typbyval[c] {
                let d = u64::from_ne_bytes(raw_cells[c].try_into().unwrap_or([0; 8]));
                ser_datum(c, d, &mut self.scratch)?;
            } else {
                self.scratch.extend_from_slice(raw_cells[c]);
                if !long_strs[c].is_empty() {
                    self.scratch.extend_from_slice(long_strs[c]);
                }
            }
        }
        Ok(&self.scratch)
    }

    /// Decodes one binary row payload into caller-owned column cell buffers, invoking
    /// `restore_datum(col, slice) -> (datum_u64, bytes_consumed)` for pass-by-ref datums
    /// and `alloc_long_str(col, bytes) -> ptr_u64` for long `SiftStrView` strings (`len > 12`).
    pub fn decode_payload<E, FR, FS>(
        &self,
        payload: &[u8],
        out_tag: &mut u64,
        out_states: &mut [u8],
        out_cells: &mut [&mut [u8]],
        mut restore_datum: FR,
        mut alloc_long_str: FS,
    ) -> Result<(), E>
    where
        FR: FnMut(usize, &[u8]) -> Result<(u64, usize), E>,
        FS: FnMut(usize, &[u8]) -> Result<u64, E>,
    {
        *out_tag = u64::from_ne_bytes(payload[0..8].try_into().unwrap_or([0; 8]));
        let mut pos = 8usize;
        for c in 0..self.ncols {
            let st = payload[pos];
            pos += 1;
            out_states[c] = st;
            let esz = self.esz[c];
            out_cells[c][..esz].fill(0);
            if st != CELL_VALUE {
                continue;
            }
            if self.types[c] == VEC_DATUM && !self.typbyval[c] {
                let (d, consumed) = restore_datum(c, &payload[pos..])?;
                out_cells[c][..8].copy_from_slice(&d.to_ne_bytes());
                pos += consumed;
            } else {
                out_cells[c][..esz].copy_from_slice(&payload[pos..pos + esz]);
                pos += esz;
                if self.types[c] == VEC_STRVIEW {
                    let slen = u32::from_ne_bytes(out_cells[c][0..4].try_into().unwrap_or([0; 4]))
                        as usize;
                    if slen > INLINE_STR_MAX {
                        let ptr_u64 = alloc_long_str(c, &payload[pos..pos + slen])?;
                        out_cells[c][8..16].copy_from_slice(&ptr_u64.to_ne_bytes());
                        pos += slen;
                    }
                }
            }
        }
        Ok(())
    }

    /// Updates peer-change counters for one output row (`count_changes` in `spill.c`).
    /// `need_peer[k]` indicates whether `out->peer[k]` is non-null.
    /// Returns updated `changes` slice and invokes `copy_prev` to clone pass-by-ref keys.
    pub fn step_peer_changes<E, FEq, FReset, FCopy>(
        &mut self,
        need_peer: &[bool],
        codes: &[i16],
        vals: &[u64],
        nulls: &[bool],
        out_peers: &mut [i64],
        mut key_eq_cb: FEq,
        mut reset_prev_cx: FReset,
        mut copy_prev_cb: FCopy,
    ) -> Result<(), E>
    where
        FEq: FnMut(usize, SpillKeyKind, u64, u64) -> Result<bool, E>,
        FReset: FnMut(),
        FCopy: FnMut(usize, SpillKeyKind, u64) -> Result<u64, E>,
    {
        let n = self.ord.len();
        for k in 0..n {
            if !need_peer[k] {
                continue;
            }
            let code = codes[k];
            let val = vals[k];
            let is_null = nulls[k];
            if self.have_prev {
                let changed = if code != self.prev_code[k] {
                    true
                } else if !is_null && code == spill_value_code(self.ord[k].desc) {
                    let same = match self.ord[k].kind {
                        SpillKeyKind::Int8 => (val as i64) == (self.prev_val[k] as i64),
                        SpillKeyKind::Float8 => {
                            spill_f8_eq(f64::from_bits(val), f64::from_bits(self.prev_val[k]))
                        }
                        kind => key_eq_cb(k, kind, val, self.prev_val[k])?,
                    };
                    !same
                } else {
                    false
                };
                if changed {
                    self.changes[k] += 1;
                }
            }
            out_peers[k] = self.changes[k];
        }
        reset_prev_cx();
        for k in 0..n {
            if !need_peer[k] {
                continue;
            }
            self.prev_code[k] = codes[k];
            let kind = self.ord[k].kind;
            self.prev_val[k] = if nulls[k] {
                0
            } else if matches!(kind, SpillKeyKind::Int8 | SpillKeyKind::Float8) {
                vals[k]
            } else {
                copy_prev_cb(k, kind, vals[k])?
            };
        }
        self.have_prev = true;
        Ok(())
    }
}
