//! L0 row batch wire codec (`src/col/f2/l0/batch_codec.{h,c}`):
//!
//! - Small runs (`< SIFT_L0_COMPACT_ROWS = 16`): compact row-major encoding
//!   (`SIFT_L0_BATCH_ROW_COMPACT`, 16-byte header, first raw `u64` TID then zigzag-varint
//!   delta TIDs, 2-bit per-column cell states, zigzag-varint ints, LE f64, varint+bytes
//!   strings, element groups, 8-byte aligned).
//! - Larger runs (`>= 16` rows): 96-byte `L0BatchHeader` carrying `[key_lo, key_hi]`
//!   followed by a wire-exact `GRN2` granule record via `sift-granule`.

use sift_granule::{ColKind, GRANULE_ROWS, GranuleView};
use sift_host::{Host, SiftError};

use crate::l0_wire::{L0BatchHeader, SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_COMPACT_HDR_SIZE};
use crate::rowbuf::{Cell, PartSpec, RowBuf};
use crate::wire::{INVALID_SUBXID, KeyBound, get_varint, read_u64, unzigzag};

const CELL_NULL: u8 = 1;
const CELL_TAGGED: u8 = 2;
const CELL_VALUE_TAGGED: u8 = 3;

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

/// Decodes one L0 batch record into `rb`, optionally filtering to one `want_tid` and/or
/// `want_cols` (`sift_l0_decode_batch_cols`).
pub(crate) fn decode_batch_cols<H: Host>(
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

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift l0 batch: {msg}"))
}
