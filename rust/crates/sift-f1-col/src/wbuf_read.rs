#![forbid(unsafe_code)]

//! Write-buffer reader, streaming promote (`WbufStream`), direct lookup (`wbuf_lookup`),
//! and structural verification (`wbuf_verify`).

use std::collections::{BTreeMap, HashSet};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{ColOp, ColPred, ColRow, ColSchema, ColStore, ColTest, SIFT_COL_FORMAT_WBUFKEY};
use sift_f1_store::enc::ColWbufKeyPageHead;
use sift_f1_store::store::read_dir;
use sift_f1_store::wire::{
    SIFT_WBUFPAGE_SPANS, SiftKey, SiftLanePageHead, SiftPageType, SiftSegEntry, check_f1_page,
    corrupt_data, corrupt_index, page_payload, sift_block_sb, sift_key_block,
};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::wbuf::{
    ColRecHead, SIFT_COLR_CONT, SIFT_COLR_DELETED, SIFT_COLR_REF, WbufKeys, decode_wbuf_row,
    encode_wbuf_row, load_wbuf_header, wbuf_head_size, wbuf_page_misses,
};
use crate::wbuf_arena::{ArenaPayload, WbufArena};

/// Decoded write-buffer record with liveness and insertion XID metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct WbufDecodedRec {
    pub row: ColRow,
    pub xmin: u32,
    pub deleted: bool,
}

/// Reads all records from a write buffer, pruning `WBUFKEY` pages outside `keys` and
/// resolving `REFBUF` records through `arena` + `resolve_ref`.
#[allow(clippy::too_many_arguments)]
pub fn wbuf_read_records<H: Host, F>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
    schema: &ColSchema,
    keys: Option<&WbufKeys>,
    index_oid: u32,
    mut arena: Option<&mut WbufArena>,
    mut resolve_ref: F,
) -> Result<(Vec<WbufDecodedRec>, u64), SiftError>
where
    F: FnMut(SiftKey, u32) -> Option<ColRow>,
{
    let hs = wbuf_head_size(entry.format);
    let (_, wh) = load_wbuf_header(host, rel, entry.header_blk, entry.generation)?;
    let mut out = Vec::new();
    let mut pages_skipped = 0u64;

    for lane in &wh.lanes {
        let mut blk = lane.head;
        let mut prev_spans = false;
        let mut active: Option<(SiftKey, u16, Vec<u8>)> = None;

        while blk != BlockNo::INVALID.as_u32() {
            let bno = BlockNo::new(blk);
            let mut raw = [0u8; SIFT_RS_BLCKSZ];
            host.read_page(rel, blk, &mut raw)?;
            let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
            let payload = page_payload(&raw)?;
            if payload.len() < hs {
                return Err(corrupt_index("wbuf data page shorter than page header"));
            }
            let (next_blk, pflags, miss) = if entry.format >= SIFT_COL_FORMAT_WBUFKEY {
                let kh = ColWbufKeyPageHead::decode(payload)?;
                let m = keys.is_some_and(|k| wbuf_page_misses(&kh, k));
                (kh.base.next, kh.base.flags, m)
            } else {
                let lh = SiftLanePageHead::decode(payload)?;
                (lh.next, lh.flags, false)
            };

            if miss && !prev_spans {
                pages_skipped += 1;
                prev_spans = (pflags & SIFT_WBUFPAGE_SPANS) != 0;
                blk = next_blk;
                continue;
            }

            let mut pos = hs;
            while pos < payload.len() {
                let rh = ColRecHead::decode(&payload[pos..])?;
                let rec_end = pos + ColRecHead::aligned_size(rh.len as usize);
                if rec_end > payload.len() {
                    return Err(corrupt_index("wbuf record extends past page payload"));
                }
                let piece = &payload
                    [pos + ColRecHead::WIRE_SIZE..pos + ColRecHead::WIRE_SIZE + rh.len as usize];
                if (rh.flags & SIFT_COLR_CONT) != 0 {
                    if let Some((_, _, ref mut buf)) = active {
                        buf.extend_from_slice(piece);
                    }
                } else {
                    flush_active(
                        &mut active,
                        schema,
                        index_oid,
                        entry.generation,
                        arena.as_deref_mut(),
                        &mut resolve_ref,
                        &mut out,
                    )?;
                    if !miss {
                        active = Some((rh.tid, rh.flags, piece.to_vec()));
                    }
                }
                pos = rec_end;
            }
            prev_spans = (pflags & SIFT_WBUFPAGE_SPANS) != 0;
            blk = next_blk;
        }
        flush_active(
            &mut active,
            schema,
            index_oid,
            entry.generation,
            arena.as_deref_mut(),
            &mut resolve_ref,
            &mut out,
        )?;
    }
    Ok((out, pages_skipped))
}

#[allow(clippy::too_many_arguments)]
fn flush_active<F>(
    active: &mut Option<(SiftKey, u16, Vec<u8>)>,
    schema: &ColSchema,
    index_oid: u32,
    generation: u64,
    arena: Option<&mut WbufArena>,
    resolve_ref: &mut F,
    out: &mut Vec<WbufDecodedRec>,
) -> Result<(), SiftError>
where
    F: FnMut(SiftKey, u32) -> Option<ColRow>,
{
    let Some((tid, flags, buf)) = active.take() else {
        return Ok(());
    };
    let deleted = (flags & SIFT_COLR_DELETED) != 0;
    if (flags & SIFT_COLR_REF) != 0 {
        if buf.len() < 4 {
            return Err(corrupt_data("REFBUF wbuf record shorter than 4-byte xmin"));
        }
        let xmin = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let resolved = if let Some(a) = arena {
            if let Some(hit) = a.get_ref(index_oid, generation, tid) {
                match hit {
                    ArenaPayload::Gone => None,
                    ArenaPayload::Live { bytes, .. } => {
                        let (_, row) = decode_wbuf_row(schema, tid, flags & !SIFT_COLR_REF, bytes)?;
                        Some(row)
                    }
                }
            } else if let Some(row) = resolve_ref(tid, xmin) {
                let (enc, _, _) = encode_wbuf_row(schema, &row, xmin, false)?;
                let _ = a.put_ref(index_oid, generation, tid, xmin, Some(&enc));
                Some(row)
            } else {
                let _ = a.put_ref(index_oid, generation, tid, xmin, None);
                None
            }
        } else {
            resolve_ref(tid, xmin)
        };
        if let Some(row) = resolved {
            out.push(WbufDecodedRec { row, xmin, deleted });
        }
        return Ok(());
    }
    let (xmin, row) = decode_wbuf_row(schema, tid, flags, &buf)?;
    out.push(WbufDecodedRec { row, xmin, deleted });
    Ok(())
}

/// Streaming superblock-ordered reader for promoting a write buffer (`SiftCWbufStream`).
#[derive(Clone, Debug)]
pub struct WbufStream {
    batches: Vec<(u32, Vec<ColRow>)>,
    cursor: usize,
    total_rows: u64,
    pub max_xmin: u32,
}

impl WbufStream {
    /// Opens a stream over live, TID-deduplicated rows of `entry`, grouped by ascending superblock.
    pub fn open<H: Host, F>(
        host: &H,
        rel: RelHandle,
        entry: &SiftSegEntry,
        schema: &ColSchema,
        index_oid: u32,
        arena: Option<&mut WbufArena>,
        resolve_ref: F,
    ) -> Result<Self, SiftError>
    where
        F: FnMut(SiftKey, u32) -> Option<ColRow>,
    {
        let (recs, _) = wbuf_read_records(
            host,
            rel,
            entry,
            schema,
            None,
            index_oid,
            arena,
            resolve_ref,
        )?;
        let mut seen = HashSet::new();
        let mut by_sb: BTreeMap<u32, Vec<ColRow>> = BTreeMap::new();
        let mut total_rows = 0u64;
        let mut max_xmin = 0u32;

        for rec in recs {
            if rec.deleted || !seen.insert(rec.row.tid) {
                continue;
            }
            max_xmin = max_xmin.max(rec.xmin);
            let sb = sift_block_sb(sift_key_block(rec.row.tid));
            by_sb.entry(sb).or_default().push(rec.row);
            total_rows += 1;
        }
        let mut batches = Vec::with_capacity(by_sb.len());
        for (sb, mut rows) in by_sb {
            rows.sort_by_key(|r| r.tid);
            batches.push((sb, rows));
        }
        Ok(Self {
            batches,
            cursor: 0,
            total_rows,
            max_xmin,
        })
    }

    pub fn nbatches(&self) -> usize {
        self.batches.len()
    }

    pub fn total_rows(&self) -> u64 {
        self.total_rows
    }

    pub fn rewind(&mut self) {
        self.cursor = 0;
    }

    pub fn next_batch(&mut self) -> Option<&(u32, Vec<ColRow>)> {
        let item = self.batches.get(self.cursor)?;
        self.cursor += 1;
        Some(item)
    }

    pub fn into_all_rows(self) -> Vec<ColRow> {
        let mut out = Vec::with_capacity(self.total_rows as usize);
        for (_, rows) in self.batches {
            out.extend(rows);
        }
        out
    }
}

/// Evaluates a compiled [`ColTest`] against a single in-memory [`sift_col_api::ColValue`].
#[inline]
pub(crate) fn match_col_value(v: &sift_col_api::ColValue, test: &ColTest, op: ColOp) -> bool {
    if v.overflow {
        return true;
    }
    if v.is_null() {
        return op == ColOp::IsNull;
    }
    if let Some(k) = v.key_i64() {
        test.eval_i64(k)
    } else if let Some(s) = v.as_bytes() {
        test.eval_str(s)
    } else {
        false
    }
}

/// Direct EQ / IN lookup over a write buffer without materializing batches (`sift_cwbuf_lookup`).
pub fn wbuf_lookup<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
    schema: &ColSchema,
    pred: &ColPred,
) -> Result<Vec<SiftKey>, SiftError> {
    if pred.col >= schema.ncols() {
        return Err(SiftError::InvalidParam {
            msg: format!("wbuf_lookup col {} out of schema range", pred.col),
        });
    }
    let def = &schema.cols[pred.col];
    let wkeys = if matches!(pred.op, ColOp::Eq | ColOp::In) && def.store == ColStore::Int {
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for v in &pred.vals {
            if let Some(x) = v.as_i64() {
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
        (lo <= hi).then_some(WbufKeys {
            leaf: pred.col,
            lo,
            hi,
        })
    } else {
        None
    };

    let (recs, _) =
        wbuf_read_records(host, rel, entry, schema, wkeys.as_ref(), 0, None, |_, _| {
            None
        })?;
    let test = ColTest::compile(def, None, pred);
    let mut tids = Vec::new();
    for rec in recs {
        if !rec.deleted && match_col_value(&rec.row.vals[pred.col], &test, pred.op) {
            tids.push(rec.row.tid);
        }
    }
    tids.sort_unstable();
    tids.dedup();
    Ok(tids)
}

/// Structurally verifies every page and record of a write buffer (`sift_cwbuf_verify`).
pub fn wbuf_verify<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
    schema: &ColSchema,
) -> Result<u64, SiftError> {
    let (recs, _) = wbuf_read_records(host, rel, entry, schema, None, 0, None, |_, _| None)?;
    Ok(recs.iter().filter(|r| !r.deleted).count() as u64)
}

/// Computes the union of overflow / jnull masks across all write buffers in Block 1 directory.
pub fn wbuf_dir_masks<H: Host>(host: &H, rel: RelHandle) -> Result<(u32, u32), SiftError> {
    let snap = read_dir(host, rel, None)?;
    let mut ovf = 0u32;
    let mut jnull = 0u32;
    for seg in &snap.segs {
        if seg.is_wbuf() {
            ovf |= seg.reserved;
            jnull |= seg.sum_dl as u32;
        }
    }
    Ok((ovf, jnull))
}
