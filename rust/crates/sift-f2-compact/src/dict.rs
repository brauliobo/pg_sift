//! Sorted string dictionary merging (`dict.c`) and Format 2.4 correlation-row
//! signed delete/update delta capture (`corr_row.{h,c}` + `TRMC` wire codec).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use sift_f2_l0::{Cell, PartSpec, RowBuf};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_CORR_CAP, SIFT_TRANSFORM_CORR_MAGIC, SIFT_TRANSFORM_VERSION,
    SIFT_XFORM_CORR_F_CD, SIFT_XFORM_CORR_F_DV, SIFT_XFORM_CORR_PREAGG_ADD,
    SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_STATE_OVERFLOW, SiftTransformCorrHdr,
    SiftTransformCorrection, transform_corr_payload_stride,
};
use sift_granule::{ColKind, DictKind, PartDict, part_dict_max};
use sift_host::SiftError;

use crate::alloc::{ByteReader, corrupt, le};
use crate::dead::{CompactResult, DeadBits};

// ---------------------------------------------------------------------------
// Dictionary Merge (`dict.c`)
// ---------------------------------------------------------------------------

/// Code remap table for one `(part, column)` into the merged dictionary (`SiftCodeMap`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CodeMap {
    pub to: Vec<u32>,
}

impl CodeMap {
    #[inline]
    pub fn len(&self) -> usize {
        self.to.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.to.is_empty()
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        is_code_map_identity(&self.to)
    }
}

/// Returns `true` when `map[i] == i` for every `i` (`sift_compact_code_map_is_identity`).
#[inline]
pub fn is_code_map_identity(map: &[u32]) -> bool {
    map.iter().enumerate().all(|(i, &v)| v as usize == i)
}

/// Result of merging per-part string dictionaries across `nparts` inputs (`SiftDictMerge`).
#[derive(Clone, Debug)]
pub struct DictMerge {
    pub ncols: usize,
    pub nparts: usize,
    pub kinds: Vec<ColKind>,
    pub dicts: Vec<Option<PartDict>>,
    /// Indexed as `part_idx * ncols + col`.
    pub maps: Vec<CodeMap>,
}

#[derive(Eq, PartialEq)]
struct HeapItem<'a> {
    bytes: &'a [u8],
    part: usize,
    idx: usize,
}

impl Ord for HeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order for min-heap.
        other
            .bytes
            .cmp(self.bytes)
            .then_with(|| other.part.cmp(&self.part))
    }
}

impl PartialOrd for HeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn merge_one_column<'a>(in_dicts: &[&'a PartDict], col: usize) -> (PartDict, Vec<CodeMap>) {
    let nparts = in_dicts.len();
    let mut maps: Vec<CodeMap> = in_dicts
        .iter()
        .map(|d| CodeMap {
            to: vec![0u32; d.len() as usize],
        })
        .collect();
    let mut heap: BinaryHeap<HeapItem<'a>> = BinaryHeap::with_capacity(nparts);
    for (p, d) in in_dicts.iter().enumerate() {
        if let Some(b) = d.get_str(0) {
            heap.push(HeapItem {
                bytes: b,
                part: p,
                idx: 0,
            });
        }
    }

    let mut off = vec![0u32];
    let mut bytes = Vec::new();
    let mut out_code = 0u32;
    while let Some(top) = heap.pop() {
        let cur_slice = top.bytes;
        bytes.extend_from_slice(cur_slice);
        off.push(bytes.len() as u32);

        let mut push_next = |item: HeapItem<'a>, heap: &mut BinaryHeap<HeapItem<'a>>| {
            maps[item.part].to[item.idx] = out_code;
            let next_i = item.idx + 1;
            if let Some(nb) = in_dicts[item.part].get_str(next_i as u32) {
                heap.push(HeapItem {
                    bytes: nb,
                    part: item.part,
                    idx: next_i,
                });
            }
        };
        push_next(top, &mut heap);
        while heap.peek().is_some_and(|h| h.bytes == cur_slice) {
            if let Some(dup) = heap.pop() {
                push_next(dup, &mut heap);
            }
        }
        out_code += 1;
    }

    let merged = PartDict {
        col: col as u16,
        kind: DictKind::Str,
        off,
        bytes,
        fsst: None,
    };
    (merged, maps)
}

/// Plans a byte-ordered dictionary merge across `part_dicts[part][col]` while respecting
/// `max_bytes` total memory budget and skipping sort columns / `keep_strings` columns
/// (`sift_dict_merge_plan_from`).
pub fn plan_dict_merge(
    spec: &PartSpec,
    part_dicts: &[Vec<Option<PartDict>>],
    keep_strings: Option<&[bool]>,
    max_bytes: usize,
) -> DictMerge {
    let ncols = spec.ncols();
    let nparts = part_dicts.len();
    let mut kinds = spec.kinds.clone();
    let mut dicts: Vec<Option<PartDict>> = vec![None; ncols];
    let mut maps = vec![CodeMap::default(); nparts * ncols];

    let mut held = 0usize;
    for c in 0..ncols {
        let is_sort = spec.sort_cols.contains(&(c as u16));
        let keep = keep_strings.is_some_and(|ks| ks.get(c).copied().unwrap_or(false));
        if is_sort || keep || spec.kinds[c] != ColKind::Str || nparts == 0 {
            continue;
        }
        let mut col_refs: Vec<&PartDict> = Vec::with_capacity(nparts);
        let mut col_bytes = 0usize;
        let mut ok = true;
        for pd in part_dicts {
            match pd.get(c).and_then(Option::as_ref) {
                Some(d) => {
                    let sz = d.bytes.len() + 2 * 4 * (d.len() as usize);
                    col_bytes = col_bytes.saturating_add(sz);
                    if held.saturating_add(col_bytes) > max_bytes {
                        ok = false;
                        break;
                    }
                    col_refs.push(d);
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        held = held.saturating_add(col_bytes);
        let (merged, col_maps) = merge_one_column(&col_refs, c);
        dicts[c] = Some(merged);
        kinds[c] = ColKind::Int;
        for (p, cm) in col_maps.into_iter().enumerate() {
            maps[p * ncols + c] = cm;
        }
    }

    DictMerge {
        ncols,
        nparts,
        kinds,
        dicts,
        maps,
    }
}

/// Output of finishing one merged dictionary column (`finish_column`).
#[derive(Clone, Debug)]
pub enum FinishedDictCol {
    /// Remapped into a pruned sorted dictionary + per-row dense code array.
    Dict {
        dict: Box<PartDict>,
        codes: Vec<u32>,
    },
    /// Expanded back to inline strings because distinct count exceeded `part_dict_max`.
    Inline(Vec<Option<Vec<u8>>>),
}

/// Prunes unused dictionary entries for column `col` given merged integer codes in `codes`/`isnull`,
/// updating `res` counters (`sift_dict_merge_finish`).
pub fn finish_dict_column(
    merged: &PartDict,
    codes: &[i64],
    isnull: &[bool],
    res: &mut CompactResult,
) -> Result<FinishedDictCol, SiftError> {
    let nvals = codes.len();
    let mlen = merged.len() as usize;
    let mut used = vec![false; mlen];
    let mut nn = 0usize;
    for i in 0..nvals {
        if !isnull[i] {
            let c = usize::try_from(codes[i]).map_err(|_| SiftError::CorruptIndex {
                msg: "negative dictionary code during compaction".to_owned(),
                detail: String::new(),
            })?;
            if c >= mlen {
                return Err(SiftError::CorruptIndex {
                    msg: "dictionary code out of merged dictionary bounds".to_owned(),
                    detail: format!("code={c} len={mlen}"),
                });
            }
            used[c] = true;
            nn += 1;
        }
    }
    let mut rank = vec![0u32; mlen];
    let mut nd = 0u32;
    for (u, &is_used) in used.iter().enumerate() {
        if is_used {
            rank[u] = nd;
            nd += 1;
        }
    }
    if nd > 0 && (nd as usize) <= part_dict_max(nn as u64) {
        let mut off = Vec::with_capacity(nd as usize + 1);
        let mut bytes = Vec::new();
        off.push(0);
        for (u, &is_used) in used.iter().enumerate() {
            if is_used {
                bytes.extend_from_slice(merged.get_str(u as u32).unwrap_or(&[]));
                off.push(bytes.len() as u32);
            }
        }
        let mut dcode = vec![0u32; nvals];
        for i in 0..nvals {
            if !isnull[i] {
                dcode[i] = rank[codes[i] as usize];
            }
        }
        res.dict_cols_remapped += 1;
        res.dict_codes_remapped += nn as u64;
        Ok(FinishedDictCol::Dict {
            dict: Box::new(PartDict {
                col: merged.col,
                kind: DictKind::Str,
                off,
                bytes,
                fsst: None,
            }),
            codes: dcode,
        })
    } else {
        let mut strs = Vec::with_capacity(nvals);
        for i in 0..nvals {
            if isnull[i] {
                strs.push(None);
            } else {
                strs.push(Some(
                    merged.get_str(codes[i] as u32).unwrap_or(&[]).to_vec(),
                ));
            }
        }
        Ok(FinishedDictCol::Inline(strs))
    }
}

// ---------------------------------------------------------------------------
// Correlation-Row Delta Capture (`corr_row.{h,c}` + `TRMC` wire codec)
// ---------------------------------------------------------------------------

pub const SIFT_CORR_ROW_F_HAS_ELEMS: u16 = 0x0001;
pub const SIFT_CORR_VAL_NULL: u8 = 0x01;
pub const SIFT_CORR_VAL_GROUP: u8 = 0x02;
pub const SIFT_CORR_VAL_CHILD: u8 = 0x04;

/// 8-byte header of one serialized correlation row (`SiftCorrRowHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CorrRowHdr {
    pub nvals: u16,
    pub flags: u16,
    pub str_bytes: u32,
}

const _: () = assert!(core::mem::size_of::<CorrRowHdr>() == 8);

/// 16-byte typed scalar cell inside a correlation row (`SiftCorrVal`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CorrVal {
    pub leaf: u16,
    pub kind: u8,
    pub isnull: u8,
    pub str_len: u32,
    pub val: i64,
}

const _: () = assert!(core::mem::size_of::<CorrVal>() == 16);

impl CorrRowHdr {
    pub const WIRE_SIZE: usize = 8;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.nvals.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.str_bytes.to_le_bytes());
    }

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        let mut r = ByteReader::new(b, "SiftCorrRowHdr");
        Ok(Self {
            nvals: r.u16()?,
            flags: r.u16()?,
            str_bytes: r.u32()?,
        })
    }
}

impl CorrVal {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.leaf.to_le_bytes());
        out.push(self.kind);
        out.push(self.isnull);
        out.extend_from_slice(&self.str_len.to_le_bytes());
        out.extend_from_slice(&self.val.to_le_bytes());
    }

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        let mut r = ByteReader::new(b, "SiftCorrVal");
        Ok(Self {
            leaf: r.u16()?,
            kind: r.u8()?,
            isnull: r.u8()?,
            str_len: r.u32()?,
            val: r.i64()?,
        })
    }
}

/// Decoded correlation row payload (`SiftCorrRowHdr` + values + strings).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedCorrRow {
    pub hdr: CorrRowHdr,
    pub vals: Vec<CorrVal>,
    pub strings: Vec<u8>,
}

/// Encodes one row from `rb` at index `row` into correlation-row wire bytes.
pub fn encode_corr_row(rb: &RowBuf, row: usize) -> Vec<u8> {
    let items: Vec<(usize, Cell)> = (0..rb.ncols())
        .filter(|&c| !rb.is_child(c))
        .map(|c| (c, rb.cell(c, row)))
        .collect();
    encode_indexed_cells_as_corr_row(&rb.kinds, &items)
}

/// Decodes a correlation row payload written by [`encode_corr_row`].
pub fn decode_corr_row(bytes: &[u8]) -> Result<DecodedCorrRow, SiftError> {
    let hdr = CorrRowHdr::decode(bytes)?;
    let vals_bytes = usize::from(hdr.nvals) * CorrVal::WIRE_SIZE;
    let need = CorrRowHdr::WIRE_SIZE + vals_bytes + (hdr.str_bytes as usize);
    if bytes.len() < need {
        return Err(corrupt(format!(
            "correlation row payload truncated (need={need} have={})",
            bytes.len()
        )));
    }
    let mut vals = Vec::with_capacity(usize::from(hdr.nvals));
    let mut at = CorrRowHdr::WIRE_SIZE;
    for _ in 0..hdr.nvals {
        let v = CorrVal::decode(&bytes[at..])?;
        if v.kind == ColKind::Str as u8
            && (v.isnull & SIFT_CORR_VAL_NULL) == 0
            && (v.val < 0 || (v.val as u64) + u64::from(v.str_len) > u64::from(hdr.str_bytes))
        {
            return Err(corrupt("correlation row string slice out of bounds"));
        }
        vals.push(v);
        at += CorrVal::WIRE_SIZE;
    }
    let strings = bytes[at..at + (hdr.str_bytes as usize)].to_vec();
    Ok(DecodedCorrRow { hdr, vals, strings })
}

/// Pre-fold row snapshot used to diff column-delta updates (`SiftCorrSnap`).
#[derive(Clone, Debug)]
pub struct CorrSnap {
    pub rows: Vec<Vec<Cell>>,
}

/// Mutable buffer capturing Format 2.4 signed delete/update row-delta corrections (`SiftCorrRowBuf`).
#[derive(Clone, Debug, Default)]
pub struct CorrRowBuf {
    pub corrs: Vec<SiftTransformCorrection>,
    pub payload: Vec<u8>,
    pub overflow: bool,
    pub enabled: bool,
    pub cap: u64,
}

impl CorrRowBuf {
    pub fn new(enabled: bool) -> Self {
        Self {
            corrs: Vec::new(),
            payload: Vec::new(),
            overflow: false,
            enabled,
            cap: SIFT_TRANSFORM_CORR_CAP,
        }
    }

    pub fn push_correction(
        &mut self,
        source_gen: u64,
        src_granule: u32,
        kind: u16,
        flags: u16,
        row_bytes: &[u8],
    ) {
        if !self.enabled || self.overflow {
            return;
        }
        let stride = transform_corr_payload_stride(row_bytes.len() as u32) as usize;
        if (self.payload.len() + stride) as u64 > self.cap {
            self.overflow = true;
            return;
        }
        let off = self.payload.len() as u32;
        self.payload.extend_from_slice(row_bytes);
        self.payload.resize(off as usize + stride, 0);
        self.corrs.push(SiftTransformCorrection {
            consumer_identity: 0,
            source_gen,
            src_granule,
            dst_idx: 0,
            dst_granule: 0,
            kind,
            flags,
            payload_off: off,
            payload_len: row_bytes.len() as u32,
        });
    }

    /// Captures all dead rows in granule `granule` as `SIFT_XFORM_CORR_PREAGG_SUB` entries
    /// (`sift_corr_row_capture_dead`).
    pub fn capture_dead(&mut self, rb: &RowBuf, src_gen: u64, granule: u32, dead: &DeadBits) {
        if !self.enabled || self.overflow {
            return;
        }
        for r in 0..rb.len() {
            if dead.is_dead(granule as usize, r as u16) {
                let row_bytes = encode_corr_row(rb, r);
                self.push_correction(
                    src_gen,
                    granule,
                    SIFT_XFORM_CORR_PREAGG_SUB,
                    SIFT_XFORM_CORR_F_DV,
                    &row_bytes,
                );
            }
        }
    }

    /// Snapshots `rb` prior to folding column deltas (`sift_corr_row_snapshot_before_fold`).
    pub fn snapshot_before_fold(&self, rb: &RowBuf) -> Option<CorrSnap> {
        if !self.enabled || self.overflow {
            return None;
        }
        let rows = (0..rb.len()).map(|r| rb.row_cells(r)).collect();
        Some(CorrSnap { rows })
    }

    /// Diffs `after` against `snap` for non-dead rows, emitting `PREAGG_SUB` (old) + `PREAGG_ADD` (new)
    /// pairs (`sift_corr_row_diff_after_fold`).
    pub fn diff_after_fold(
        &mut self,
        snap: &CorrSnap,
        after: &RowBuf,
        src_gen: u64,
        granule: u32,
        dead: &DeadBits,
    ) {
        if !self.enabled || self.overflow {
            return;
        }
        let n = snap.rows.len().min(after.len());
        for r in 0..n {
            if dead.is_dead(granule as usize, r as u16) {
                continue;
            }
            let after_cells = after.row_cells(r);
            if snap.rows[r] == after_cells {
                continue;
            }
            let old_items: Vec<(usize, Cell)> = snap.rows[r].iter().cloned().enumerate().collect();
            let old_bytes = encode_indexed_cells_as_corr_row(&after.kinds, &old_items);
            let new_bytes = encode_corr_row(after, r);
            self.push_correction(
                src_gen,
                granule,
                SIFT_XFORM_CORR_PREAGG_SUB,
                SIFT_XFORM_CORR_F_CD,
                &old_bytes,
            );
            self.push_correction(
                src_gen,
                granule,
                SIFT_XFORM_CORR_PREAGG_ADD,
                SIFT_XFORM_CORR_F_CD,
                &new_bytes,
            );
        }
    }
}

fn encode_indexed_cells_as_corr_row(kinds: &[ColKind], items: &[(usize, Cell)]) -> Vec<u8> {
    let mut vals = Vec::with_capacity(items.len());
    let mut strings = Vec::new();
    for (c, cell) in items {
        let kind = kinds[*c] as u8;
        if cell.isnull {
            vals.push(CorrVal {
                leaf: *c as u16,
                kind,
                isnull: SIFT_CORR_VAL_NULL,
                str_len: 0,
                val: 0,
            });
        } else {
            let (str_len, val) = match kinds[*c] {
                ColKind::Int => (0, cell.i),
                ColKind::F8 => (0, cell.f.to_bits() as i64),
                ColKind::Str => {
                    let off = strings.len() as i64;
                    strings.extend_from_slice(&cell.s);
                    (cell.s.len() as u32, off)
                }
            };
            vals.push(CorrVal {
                leaf: *c as u16,
                kind,
                isnull: 0,
                str_len,
                val,
            });
        }
    }
    let hdr = CorrRowHdr {
        nvals: vals.len() as u16,
        flags: 0,
        str_bytes: strings.len() as u32,
    };
    let mut out =
        Vec::with_capacity(CorrRowHdr::WIRE_SIZE + vals.len() * CorrVal::WIRE_SIZE + strings.len());
    hdr.encode(&mut out);
    for v in &vals {
        v.encode(&mut out);
    }
    out.extend_from_slice(&strings);
    out
}

/// Decoded `SEC_TRANSFORM_CORRECTIONS` (`"TRMC"`) section.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransformCorrSection {
    pub hdr: SiftTransformCorrHdr,
    pub corrs: Vec<SiftTransformCorrection>,
    pub payload: Vec<u8>,
}

/// Encodes `SEC_TRANSFORM_CORRECTIONS` (`"TRMC"`) wire bytes.
pub fn encode_trmc(
    corrs: &[SiftTransformCorrection],
    payload: &[u8],
    overflow: bool,
) -> Result<Vec<u8>, SiftError> {
    let ncorrs = u32::try_from(corrs.len()).map_err(|_| SiftError::InvalidParam {
        msg: "too many TRMC corrections".to_owned(),
    })?;
    let payload_bytes = u32::try_from(payload.len()).map_err(|_| SiftError::InvalidParam {
        msg: "TRMC payload exceeds u32".to_owned(),
    })?;
    let total = SiftTransformCorrHdr::WIRE_SIZE
        + corrs.len() * SiftTransformCorrection::WIRE_SIZE
        + payload.len();
    let mut out = vec![0u8; total];
    le::put_u32_at(&mut out, 0, SIFT_TRANSFORM_CORR_MAGIC);
    le::put_u16_at(&mut out, 4, SIFT_TRANSFORM_VERSION);
    le::put_u16_at(
        &mut out,
        6,
        if overflow {
            SIFT_XFORM_STATE_OVERFLOW as u16
        } else {
            0
        },
    );
    le::put_u32_at(&mut out, 8, ncorrs);
    le::put_u32_at(&mut out, 12, payload_bytes);
    let mut at = SiftTransformCorrHdr::WIRE_SIZE;
    for c in corrs {
        le::put_u64_at(&mut out, at, c.consumer_identity);
        le::put_u64_at(&mut out, at + 8, c.source_gen);
        le::put_u32_at(&mut out, at + 16, c.src_granule);
        le::put_u32_at(&mut out, at + 20, c.dst_idx);
        le::put_u32_at(&mut out, at + 24, c.dst_granule);
        le::put_u16_at(&mut out, at + 28, c.kind);
        le::put_u16_at(&mut out, at + 30, c.flags);
        le::put_u32_at(&mut out, at + 32, c.payload_off);
        le::put_u32_at(&mut out, at + 36, c.payload_len);
        at += SiftTransformCorrection::WIRE_SIZE;
    }
    out[at..at + payload.len()].copy_from_slice(payload);
    Ok(out)
}

/// Decodes and validates a `SEC_TRANSFORM_CORRECTIONS` (`"TRMC"`) section (`parse_corr_bytes`).
pub fn decode_trmc(
    raw: &[u8],
    expected_ncorrs: Option<u32>,
) -> Result<TransformCorrSection, SiftError> {
    let mut r = ByteReader::new(raw, "TRMC");
    let (magic, version) =
        r.expect_magic_version(SIFT_TRANSFORM_CORR_MAGIC, SIFT_TRANSFORM_VERSION)?;
    let hdr = SiftTransformCorrHdr {
        magic,
        version,
        flags: r.u16()?,
        ncorrections: r.u32()?,
        payload_bytes: r.u32()?,
    };
    let body_need = u64::from(hdr.ncorrections) * (SiftTransformCorrection::WIRE_SIZE as u64)
        + u64::from(hdr.payload_bytes);
    if body_need != r.remaining() as u64 || expected_ncorrs.is_some_and(|e| e != hdr.ncorrections) {
        return Err(corrupt("TRMC section length mismatch"));
    }
    let pbytes = u64::from(hdr.payload_bytes);
    let corrs = r.read_vec(hdr.ncorrections, |cur| {
        let consumer_identity = cur.u64()?;
        let source_gen = cur.u64()?;
        let src_granule = cur.u32()?;
        let dst_idx = cur.u32()?;
        let dst_granule = cur.u32()?;
        let kind = cur.u16()?;
        let flags = cur.u16()?;
        let payload_off = cur.u32()?;
        let payload_len = cur.u32()?;
        if u64::from(payload_off) + u64::from(payload_len) > pbytes {
            return Err(corrupt("TRMC correction payload out of range"));
        }
        Ok(SiftTransformCorrection {
            consumer_identity,
            source_gen,
            src_granule,
            dst_idx,
            dst_granule,
            kind,
            flags,
            payload_off,
            payload_len,
        })
    })?;
    let payload = r.bytes(hdr.payload_bytes as usize)?.to_vec();
    Ok(TransformCorrSection {
        hdr,
        corrs,
        payload,
    })
}
