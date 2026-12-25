//! L0 row batch wire codec (`src/col/f2/l0/batch_codec.{h,c}`):
//!
//! - Small runs (`< SIFT_L0_COMPACT_ROWS = 16`): compact row-major encoding
//!   (`SIFT_L0_BATCH_ROW_COMPACT`, 16-byte header, first raw `u64` TID then zigzag-varint
//!   delta TIDs, 2-bit per-column cell states, zigzag-varint ints, LE f64, varint+bytes
//!   strings, element groups, 8-byte aligned).
//! - Larger runs (`>= 16` rows): 96-byte `L0BatchHeader` carrying `[key_lo, key_hi]`
//!   followed by a wire-exact `GRN2` granule record via `sift-granule`.

use sift_granule::{ColKind, CompressTier, GRANULE_ROWS, GranuleView};
use sift_host::{Host, SiftError};

use crate::l0_wire::{
    L0BatchHeader, SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_BATCH_ROW_COMPACT, SIFT_L0_COMPACT_HDR_SIZE,
    SIFT_L0_COMPACT_ROWS,
};
use crate::rowbuf::{Cell, PartSpec, RowBuf};
use crate::wire::{INVALID_SUBXID, KeyBound, get_varint, put_varint, read_u64, unzigzag, zigzag};

const CELL_VALUE: u8 = 0;
const CELL_NULL: u8 = 1;
const CELL_TAGGED: u8 = 2;
const CELL_VALUE_TAGGED: u8 = 3;

#[inline]
const fn cell_state(c: &Cell) -> u8 {
    if c.isnull {
        if c.tag != 0 { CELL_TAGGED } else { CELL_NULL }
    } else if c.tag != 0 {
        CELL_VALUE_TAGGED
    } else {
        CELL_VALUE
    }
}

fn put_cell(out: &mut Vec<u8>, kind: ColKind, c: &Cell) {
    if c.tag != 0 {
        out.push(c.tag);
        match &c.xp {
            Some(xp) => {
                put_varint(out, (xp.len() as u64) + 1);
                out.extend_from_slice(xp);
            }
            None => put_varint(out, 0),
        }
    }
    if c.isnull {
        return;
    }
    match kind {
        ColKind::Int => put_varint(out, zigzag(c.i)),
        ColKind::F8 => out.extend_from_slice(&c.f.to_le_bytes()),
        ColKind::Str => {
            put_varint(out, c.s.len() as u64);
            out.extend_from_slice(&c.s);
        }
    }
}

fn take_bytes<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], SiftError> {
    let end = pos
        .checked_add(n)
        .ok_or_else(|| corrupt("batch slice overflow"))?;
    let slice = buf
        .get(*pos..end)
        .ok_or_else(|| corrupt("compact slab batch truncated"))?;
    *pos = end;
    Ok(slice)
}

fn get_cell(buf: &[u8], pos: &mut usize, kind: ColKind, state: u8) -> Result<Cell, SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(corrupt("compact slab batch invalid cell state"));
    }
    let isnull = state == CELL_NULL || state == CELL_TAGGED;
    let mut cell = Cell {
        isnull,
        ..Cell::default()
    };
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        cell.tag = take_bytes(buf, pos, 1)?[0];
        let xlen = get_varint(buf, pos)? as usize;
        if xlen > 0 {
            cell.xp = Some(take_bytes(buf, pos, xlen - 1)?.to_vec());
        }
    }
    if isnull {
        return Ok(cell);
    }
    match kind {
        ColKind::Int => cell.i = unzigzag(get_varint(buf, pos)?),
        ColKind::F8 => {
            let b = take_bytes(buf, pos, 8)?;
            cell.f = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        }
        ColKind::Str => {
            let slen = get_varint(buf, pos)? as usize;
            cell.s = take_bytes(buf, pos, slen)?.to_vec();
        }
    }
    Ok(cell)
}

fn skip_cell(buf: &[u8], pos: &mut usize, kind: ColKind, state: u8) -> Result<(), SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(corrupt("compact slab batch invalid cell state"));
    }
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        let _ = take_bytes(buf, pos, 1)?;
        let xlen = get_varint(buf, pos)? as usize;
        if xlen > 0 {
            let _ = take_bytes(buf, pos, xlen - 1)?;
        }
    }
    if state == CELL_NULL || state == CELL_TAGGED {
        return Ok(());
    }
    match kind {
        ColKind::Int => {
            let _ = get_varint(buf, pos)?;
        }
        ColKind::F8 => {
            let _ = take_bytes(buf, pos, 8)?;
        }
        ColKind::Str => {
            let slen = get_varint(buf, pos)? as usize;
            let _ = take_bytes(buf, pos, slen)?;
        }
    }
    Ok(())
}

fn encode_compact_run(rb: &RowBuf, from: usize, to: usize) -> Vec<u8> {
    let mut out = vec![0u8; SIFT_L0_COMPACT_HDR_SIZE];
    let ntop = (0..rb.ncols()).filter(|&c| !rb.is_child(c)).count();
    let mask_len = (2 * ntop).div_ceil(8);

    for r in from..to {
        if r == from {
            out.extend_from_slice(&rb.tid[r].to_le_bytes());
        } else {
            let delta = rb.tid[r].wrapping_sub(rb.tid[r - 1]) as i64;
            put_varint(&mut out, zigzag(delta));
        }
        let mut mask = vec![0u8; mask_len];
        let mut k = 0usize;
        for c in 0..rb.ncols() {
            if !rb.is_child(c) {
                let st = cell_state(&rb.cell(c, r));
                mask[(2 * k) / 8] |= st << ((2 * k) % 8);
                k += 1;
            }
        }
        out.extend_from_slice(&mask);
        for c in 0..rb.ncols() {
            if !rb.is_child(c) {
                put_cell(&mut out, rb.kinds[c], &rb.cell(c, r));
            }
        }
        for g in &rb.groups {
            let lo = g.starts[r] as usize;
            let hi = g.starts[r + 1] as usize;
            for &c in &g.child_cols {
                for j in lo..hi {
                    let cell = rb.cell(c, j);
                    out.push(cell_state(&cell));
                    put_cell(&mut out, rb.kinds[c], &cell);
                }
            }
        }
    }
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    let hdr = L0BatchHeader {
        nrows: (to - from) as u16,
        flags: SIFT_L0_BATCH_ROW_COMPACT,
        bytes: out.len() as u32,
        xmin: rb.xmin[from],
        cmin: rb.cmin[from],
        key_lo: KeyBound::ZERO,
        key_hi: KeyBound::ZERO,
    };
    hdr.encode_compact(&mut out[..SIFT_L0_COMPACT_HDR_SIZE]);
    out
}

/// Encodes `rb` into one or more wire-exact L0 batch records split by `(xmin, cmin)` runs
/// (`sift_l0_encode_batches`).
pub fn encode_batches<H: Host>(
    rb: &RowBuf,
    spec: &PartSpec,
    host: &H,
) -> Result<Vec<Vec<u8>>, SiftError> {
    let mut batches = Vec::new();
    let n = rb.len();
    let mut from = 0usize;
    while from < n {
        let mut to = from + 1;
        while to < n && rb.xmin[to] == rb.xmin[from] && rb.cmin[to] == rb.cmin[from] {
            to += 1;
        }
        if to - from < SIFT_L0_COMPACT_ROWS {
            batches.push(encode_compact_run(rb, from, to));
            from = to;
            continue;
        }
        to = to.min(from + GRANULE_ROWS);
        let (gran_bytes, _desc) =
            rb.encode_granule_slice(spec, from, to, CompressTier::HotSlab, host)?;
        let mut key_lo = rb.keys[from];
        let mut key_hi = rb.keys[from];
        for r in (from + 1)..to {
            if rb.keys[r] < key_lo {
                key_lo = rb.keys[r];
            }
            if rb.keys[r] > key_hi {
                key_hi = rb.keys[r];
            }
        }
        let mut rec = vec![0u8; SIFT_L0_BATCH_HDR_SIZE + gran_bytes.len()];
        rec[SIFT_L0_BATCH_HDR_SIZE..].copy_from_slice(&gran_bytes);
        while !rec.len().is_multiple_of(8) {
            rec.push(0);
        }
        let hdr = L0BatchHeader {
            nrows: (to - from) as u16,
            flags: 0,
            bytes: rec.len() as u32,
            xmin: rb.xmin[from],
            cmin: rb.cmin[from],
            key_lo,
            key_hi,
        };
        hdr.encode_full(&mut rec[..SIFT_L0_BATCH_HDR_SIZE]);
        batches.push(rec);
        from = to;
    }
    Ok(batches)
}

/// Decodes one L0 batch record into `rb`, optionally filtering to one `want_tid` and/or
/// `want_cols` (`sift_l0_decode_batch_cols`).
pub fn decode_batch_cols<H: Host>(
    batch: &[u8],
    rb: &mut RowBuf,
    spec: &PartSpec,
    want_tid: Option<u64>,
    want_cols: Option<&[bool]>,
    host: &H,
) -> Result<(), SiftError> {
    let hdr = L0BatchHeader::decode(batch)?;
    if usize::from(hdr.nrows) > GRANULE_ROWS {
        return Err(corrupt("L0 batch nrows exceeds GRANULE_ROWS"));
    }
    if hdr.is_compact() {
        return decode_compact(batch, &hdr, rb, spec, want_tid, want_cols);
    }
    let gran_slice = &batch[SIFT_L0_BATCH_HDR_SIZE..hdr.bytes as usize];
    let view = GranuleView::open(gran_slice, None, None)?;
    if view.nrows() != usize::from(hdr.nrows) {
        return Err(corrupt("L0 granule batch row count mismatch"));
    }
    if let Some(tid) = want_tid {
        let tids = view.decode_tids(host)?;
        if let Some(r) = tids.iter().position(|&t| t == tid) {
            rb.append_from_granule(&view, spec, hdr.xmin, hdr.cmin, r, r + 1, want_cols, host)?;
        }
        return Ok(());
    }
    rb.append_from_granule(
        &view,
        spec,
        hdr.xmin,
        hdr.cmin,
        0,
        view.nrows(),
        want_cols,
        host,
    )
}

/// Decodes all columns of a batch into `rb` (`sift_l0_decode_batch`).
pub fn decode_batch<H: Host>(
    batch: &[u8],
    rb: &mut RowBuf,
    spec: &PartSpec,
    want_tid: Option<u64>,
    host: &H,
) -> Result<(), SiftError> {
    decode_batch_cols(batch, rb, spec, want_tid, None, host)
}

fn decode_compact(
    batch: &[u8],
    hdr: &L0BatchHeader,
    rb: &mut RowBuf,
    spec: &PartSpec,
    want_tid: Option<u64>,
    want_cols: Option<&[bool]>,
) -> Result<(), SiftError> {
    let end = hdr.bytes as usize;
    let slice = &batch[..end];
    let mut pos = SIFT_L0_COMPACT_HDR_SIZE;
    let mut tid = 0u64;
    let ntop = (0..rb.ncols()).filter(|&c| !rb.is_child(c)).count();
    let mask_len = (2 * ntop).div_ceil(8);

    if let Some(wt) = want_tid
        && hdr.nrows == 1
        && end - pos >= 8
        && read_u64(slice, pos)? != wt
    {
        return Ok(());
    }

    for r in 0..usize::from(hdr.nrows) {
        if r == 0 {
            tid = read_u64(slice, pos)?;
            pos += 8;
        } else {
            let delta = unzigzag(get_varint(slice, &mut pos)?);
            tid = tid.wrapping_add(delta as u64);
        }
        let mask = take_bytes(slice, &mut pos, mask_len)?.to_vec();
        let mut cells = vec![Cell::null(); rb.ncols()];
        let mut k = 0usize;
        for (c, cell_slot) in cells.iter_mut().enumerate().take(rb.ncols()) {
            if !rb.is_child(c) {
                let st = (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3;
                let is_group_parent = rb.groups.iter().any(|g| g.parent_col == c);
                let need =
                    want_cols.is_none_or(|w| w.get(c).copied().unwrap_or(true)) || is_group_parent;
                if need {
                    *cell_slot = get_cell(slice, &mut pos, rb.kinds[c], st)?;
                } else {
                    skip_cell(slice, &mut pos, rb.kinds[c], st)?;
                    *cell_slot = Cell::null();
                }
                k += 1;
            }
        }
        let mut elem_vecs: Vec<Vec<Cell>> = vec![Vec::new(); rb.ncols()];
        for g in &rb.groups {
            let need_grp = want_cols.is_none_or(|w| w.get(g.parent_col).copied().unwrap_or(true));
            let cnt = if cells[g.parent_col].isnull {
                0usize
            } else {
                usize::try_from(cells[g.parent_col].i.max(0)).unwrap_or(0)
            };
            for &c in &g.child_cols {
                if cnt > end.saturating_sub(pos) {
                    return Err(corrupt("compact slab batch element count exceeds bytes"));
                }
                if !need_grp {
                    for _ in 0..cnt {
                        let st = take_bytes(slice, &mut pos, 1)?[0];
                        skip_cell(slice, &mut pos, rb.kinds[c], st)?;
                    }
                    continue;
                }
                let mut v = Vec::with_capacity(cnt);
                for _ in 0..cnt {
                    let st = take_bytes(slice, &mut pos, 1)?[0];
                    v.push(get_cell(slice, &mut pos, rb.kinds[c], st)?);
                }
                elem_vecs[c] = v;
            }
            if !need_grp {
                cells[g.parent_col] = Cell::null();
            }
        }
        if want_tid.is_none_or(|wt| wt == tid) {
            let key = if want_cols.is_none() {
                spec.row_key(&cells, tid)
            } else {
                KeyBound::ZERO
            };
            if rb.groups.is_empty() {
                rb.add_row(tid, hdr.xmin, hdr.cmin, INVALID_SUBXID, key, &cells, None)?;
            } else {
                let slices: Vec<&[Cell]> = elem_vecs.iter().map(Vec::as_slice).collect();
                rb.add_row(
                    tid,
                    hdr.xmin,
                    hdr.cmin,
                    INVALID_SUBXID,
                    key,
                    &cells,
                    Some(&slices),
                )?;
            }
            if want_tid == Some(tid) {
                break;
            }
        }
    }
    Ok(())
}

/// Extracts all row TIDs from an L0 batch record (`sift_l0_batch_tids`).
pub fn batch_tids<H: Host>(batch: &[u8], spec: &PartSpec, host: &H) -> Result<Vec<u64>, SiftError> {
    let hdr = L0BatchHeader::decode(batch)?;
    if !hdr.is_compact() {
        let view = GranuleView::open(
            &batch[SIFT_L0_BATCH_HDR_SIZE..hdr.bytes as usize],
            None,
            None,
        )?;
        return view.decode_tids(host);
    }
    let mut rb = RowBuf::new(spec);
    let no_cols = vec![false; spec.ncols()];
    decode_compact(batch, &hdr, &mut rb, spec, None, Some(&no_cols))?;
    Ok(rb.tid)
}

/// Computes `(tid_min, tid_max)` of a batch record (`sift_l0_batch_tid_bounds`).
pub fn batch_tid_bounds<H: Host>(
    batch: &[u8],
    spec: &PartSpec,
    host: &H,
) -> Result<Option<(u64, u64)>, SiftError> {
    let tids = batch_tids(batch, spec, host)?;
    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for &t in &tids {
        lo = lo.min(t);
        hi = hi.max(t);
    }
    Ok((!tids.is_empty()).then_some((lo, hi)))
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift l0 batch: {msg}"))
}
