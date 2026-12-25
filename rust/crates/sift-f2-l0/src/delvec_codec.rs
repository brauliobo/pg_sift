//! Wire encoding, decoding, v2 coverage checks, base CRC32C, and delta-tail
//! append/fold for `DV20` ver 1/2 deletion vectors (`src/col/f2/del/delvec_{v2,delta,write}.c`).

use std::collections::BTreeMap;

use sift_f2_wire::page::crc32c;
use sift_granule::GRANULE_ROWS;
use sift_host::SiftError;

use crate::delvec::{
    DelVec, DvCoverage, DvGran, DvGranuleEntry, DvHeader, DvKind, DvMark, DvXmaxEntry,
    SIFT_DV_ARRAY_MAX, SIFT_DV_BITMAP_BYTES, SIFT_DV_COV_SIZE, SIFT_DV_DELTA_HDR_SIZE,
    SIFT_DV_DELTA_HDR32_SIZE, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32, SIFT_DV_DELTA_MAX_MARKS,
    SIFT_DV_DELTA_SETTLED, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_FLAG_HAS_COV, SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_FLAG_RLE_XMAX, SIFT_DV_FLAG_SINGLE_XMAX,
    SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC, SIFT_DV_VERSION_BASE, SIFT_DV_VERSION_V2, SIFT_DV_XMAX_SIZE,
    SIFT_DVG_KIND_MASK, SIFT_DVG_RLE_MAX_UNIQ, SIFT_DVG_RLE_XMAX, SIFT_DVG_SINGLE_XMAX, corrupt,
};
use crate::wire::{
    INVALID_FULL_XID, INVALID_XID, XidOracle, align4, fxid_is_valid, maxalign, put_u16, put_u32,
    put_u64, read_u16, read_u32, read_u64, xid_is_valid,
};

const PAY_LEAD: usize = 8;

/// Validates v2 coverage header & bitmap CRC32C (`sift_dv_cov_check_stream`).
/// Returns `(entries_off, optional_coverage_bitmap_words)`.
pub fn check_v2_coverage(
    bytes: &[u8],
    base_len: usize,
) -> Result<(usize, Option<Vec<u64>>), SiftError> {
    let hdr = DvHeader::decode(bytes)?;
    if !hdr.is_v2() {
        return Ok((SIFT_DV_HDR_SIZE, None));
    }
    if base_len < SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        return Err(corrupt("v2 deletion vector too short for coverage header"));
    }
    let cov = DvCoverage::decode(&bytes[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])?;
    let expect_nwords = hdr.ngranules.div_ceil(64);
    let bitmap_bytes = (expect_nwords as usize) * 8;
    let expect_off = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE + bitmap_bytes;
    if cov.coverage_flags != 0
        || cov.nwords != expect_nwords
        || cov.entries_off as usize != expect_off
    {
        return Err(corrupt(
            "v2 deletion vector coverage header does not match granule count",
        ));
    }
    if expect_off > base_len {
        return Err(corrupt(
            "v2 deletion vector coverage bitmap lies outside base stream",
        ));
    }
    let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
    let bm_slice = &bytes[bm_start..expect_off];
    let crc = if cov.nwords > 0 { crc32c(bm_slice) } else { 0 };
    if crc != cov.bitmap_crc {
        return Err(corrupt("v2 deletion vector coverage bitmap CRC mismatch"));
    }
    let mut words = Vec::with_capacity(cov.nwords as usize);
    for w in 0..cov.nwords as usize {
        words.push(read_u64(bm_slice, w * 8)?);
    }
    Ok((expect_off, Some(words)))
}

/// O(1) negative granule probe on a raw `DV20` v2 stream (`sift_dv_read_coverage`).
/// Returns `Ok(Some(false))` if v2 coverage guarantees granule `gid` has zero dead rows.
pub fn v2_coverage_granule_dirty(bytes: &[u8], gid: u32) -> Result<Option<bool>, SiftError> {
    let hdr = DvHeader::decode(bytes)?;
    if !hdr.is_v2() {
        return Ok(None);
    }
    let base_len = if (hdr.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0 {
        hdr.pad as usize
    } else {
        bytes.len()
    };
    let (_, Some(words)) = check_v2_coverage(bytes, base_len)? else {
        return Ok(None);
    };
    if gid >= hdr.ngranules {
        return Ok(Some(false));
    }
    let word = (gid / 64) as usize;
    let bit = gid % 64;
    Ok(Some((words[word] & (1u64 << bit)) != 0))
}

/// Computes `sift_dvd_base_crc`: CRC32C of `bytes[12..base_len]` with delta-mutable
/// header fields and v2 coverage bitmap zeroed.
pub fn dv_base_crc(bytes: &[u8], base_len: usize) -> Result<u32, SiftError> {
    if base_len < SIFT_DV_HDR_SIZE || base_len > bytes.len() {
        return Err(corrupt("invalid base_len for dv_base_crc"));
    }
    let mut tmp = bytes[..base_len].to_vec();
    tmp[32..48].fill(0);
    tmp[48..56].fill(0);
    tmp[60..64].fill(0);
    tmp[68..72].fill(0);
    let hdr = DvHeader::decode(&tmp)?;
    if hdr.is_v2() && base_len >= SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        let cov = DvCoverage::decode(&tmp[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])?;
        tmp[SIFT_DV_HDR_SIZE + 4..SIFT_DV_HDR_SIZE + 8].fill(0);
        let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
        let bm_end = bm_start.saturating_add((cov.nwords as usize) * 8);
        if bm_end <= base_len {
            tmp[bm_start..bm_end].fill(0);
        }
    }
    Ok(crc32c(&tmp[12..base_len]))
}

/// Validates header, delta tail offset, v2 coverage, and stream CRC (`sift_dvd_check_stream`).
pub fn check_stream(
    bytes: &[u8],
    part_gen: u64,
    dv_gen: u64,
) -> Result<(DvHeader, usize, usize), SiftError> {
    let hdr = DvHeader::decode(bytes)?;
    if hdr.magic != SIFT_DV_MAGIC || !hdr.version_ok() || hdr.stream_len as usize != bytes.len() {
        return Err(corrupt("deletion vector has wrong magic, version, or size"));
    }
    let tail = (hdr.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
    let base_len = if tail {
        let p = hdr.pad as usize;
        if p < SIFT_DV_HDR_SIZE || p > bytes.len() || (p & 3) != 0 {
            return Err(corrupt("deletion vector delta tail starts outside stream"));
        }
        p
    } else {
        bytes.len()
    };
    let (entries_off, _) = check_v2_coverage(bytes, base_len)?;
    let expected_crc = if tail {
        dv_base_crc(bytes, base_len)?
    } else {
        crc32c(&bytes[12..])
    };
    if hdr.crc32c != expected_crc {
        return Err(corrupt("deletion vector checksum mismatch"));
    }
    if hdr.part_gen != part_gen || hdr.dv_gen != dv_gen {
        return Err(corrupt(
            "deletion vector belongs to another part or generation",
        ));
    }
    let entries_end = entries_off
        .checked_add((hdr.ndirty_granules as usize) * SIFT_DV_ENTRY_SIZE)
        .ok_or_else(|| corrupt("deletion vector entry directory overflow"))?;
    if entries_end > base_len {
        return Err(corrupt("deletion vector entries exceed base stream"));
    }
    Ok((hdr, base_len, entries_off))
}

/// Appends new deletion marks in place as delta-tail chunks (`DC`/`D4`) onto an existing
/// serialized `DV20` v1 or v2 stream, updating header counters, `DELTA_TAIL` flag, base CRC,
/// and v2 coverage bitmap + `bitmap_crc`.
pub fn append_delta_tail<O: XidOracle + ?Sized>(
    stream: &mut Vec<u8>,
    marks: &[DvMark],
    granule_rows: &[u16],
    oracle: &O,
) -> Result<(), SiftError> {
    if marks.is_empty() {
        return Ok(());
    }
    let mut hdr = DvHeader::decode(stream)?;
    if hdr.magic != SIFT_DV_MAGIC || !hdr.version_ok() {
        return Err(corrupt("cannot append delta tail to invalid DV20 stream"));
    }
    let was_tailed = (hdr.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
    let base_len = if was_tailed {
        hdr.pad as usize
    } else {
        stream.len()
    };
    if (base_len & 3) != 0 {
        return Err(corrupt("DV20 base_len must be 4-byte aligned"));
    }

    let mut grouped: BTreeMap<(u32, u32, u32), Vec<u16>> = BTreeMap::new();
    for &m in marks {
        let nr = *granule_rows
            .get(m.granule as usize)
            .ok_or_else(|| corrupt("delta mark granule out of range"))?;
        if m.row >= nr {
            return Err(corrupt("delta mark row out of range"));
        }
        grouped
            .entry((m.granule, m.xmax, m.cmax))
            .or_default()
            .push(m.row);
    }

    let mut touched_granules = Vec::new();
    let mut added_rows = 0u64;
    for ((gid, xmax, cmax), mut rows) in grouped {
        rows.sort_unstable();
        rows.dedup();
        touched_granules.push(gid);
        let settled = !xid_is_valid(xmax);
        if settled && cmax != 0 {
            return Err(corrupt("settled delta chunk cannot carry non-zero cmax"));
        }
        let chunk_flags = if settled { SIFT_DV_DELTA_SETTLED } else { 0 };
        if !settled {
            let fx = oracle.full_xid(xmax);
            if !fxid_is_valid(hdr.xid_min) || fx < hdr.xid_min {
                hdr.xid_min = fx;
            }
            if !fxid_is_valid(hdr.xid_max) || fx > hdr.xid_max {
                hdr.xid_max = fx;
            }
            if !oracle.is_committed(xmax) {
                hdr.flags &= !SIFT_DV_FLAG_ALL_SETTLED;
            }
            hdr.flags |= SIFT_DV_FLAG_HAS_XMAX;
        }
        for chunk in rows.chunks(SIFT_DV_DELTA_MAX_MARKS) {
            added_rows += chunk.len() as u64;
            if gid <= u32::from(u16::MAX) {
                let mut hbuf = [0u8; SIFT_DV_DELTA_HDR_SIZE];
                put_u16(&mut hbuf, 0, SIFT_DV_DELTA_MAGIC);
                put_u16(&mut hbuf, 2, gid as u16);
                put_u16(&mut hbuf, 4, chunk.len() as u16);
                put_u16(&mut hbuf, 6, chunk_flags);
                put_u32(&mut hbuf, 8, xmax);
                put_u32(&mut hbuf, 12, cmax);
                stream.extend_from_slice(&hbuf);
            } else {
                let mut hbuf = [0u8; SIFT_DV_DELTA_HDR32_SIZE];
                put_u16(&mut hbuf, 0, SIFT_DV_DELTA_MAGIC32);
                put_u16(&mut hbuf, 2, chunk.len() as u16);
                put_u32(&mut hbuf, 4, gid);
                put_u16(&mut hbuf, 8, chunk_flags);
                put_u16(&mut hbuf, 10, 0);
                put_u32(&mut hbuf, 12, xmax);
                put_u32(&mut hbuf, 16, cmax);
                stream.extend_from_slice(&hbuf);
            }
            for &r in chunk {
                stream.extend_from_slice(&r.to_le_bytes());
            }
            let pad = align4(chunk.len() * 2) - chunk.len() * 2;
            stream.resize(stream.len() + pad, 0);
        }
    }

    if hdr.is_v2() {
        let cov =
            DvCoverage::decode(&stream[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])?;
        let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
        let bm_end = bm_start + (cov.nwords as usize) * 8;
        for gid in touched_granules {
            let word = (gid / 64) as usize;
            let bit = gid % 64;
            let off = bm_start + word * 8;
            let cur = read_u64(stream, off)?;
            put_u64(stream, off, cur | (1u64 << bit));
        }
        let new_bm_crc = if cov.nwords > 0 {
            crc32c(&stream[bm_start..bm_end])
        } else {
            0
        };
        put_u32(stream, SIFT_DV_HDR_SIZE + 4, new_bm_crc);
    }

    hdr.flags |= SIFT_DV_FLAG_DELTA_TAIL;
    hdr.ndead_total = hdr.ndead_total.saturating_add(added_rows);
    hdr.stream_len =
        u32::try_from(stream.len()).map_err(|_| corrupt("DV20 stream exceeds 4 GiB"))?;
    hdr.pad = base_len as u32;
    hdr.encode(&mut stream[..SIFT_DV_HDR_SIZE]);
    hdr.crc32c = dv_base_crc(stream, base_len)?;
    put_u32(stream, 8, hdr.crc32c);
    Ok(())
}

/// Folds any delta tail of `bytes` into a clean untailed `DV20` v2 stream.
pub fn fold_delta_tail<O: XidOracle + ?Sized>(
    bytes: &[u8],
    part_gen: u64,
    dv_gen: u64,
    new_dv_gen: u64,
    granule_rows: &[u16],
    oracle: &O,
) -> Result<Vec<u8>, SiftError> {
    let mut dv = DelVec::decode(bytes, part_gen, dv_gen, granule_rows, oracle)?;
    dv.dv_gen = new_dv_gen;
    dv.encode_v2(oracle)
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum XmaxForm {
    None,
    Single,
    Rle,
    Rows,
}

fn select_xmax_form(g: &DvGran) -> (XmaxForm, Vec<DvXmaxEntry>) {
    if !g.xmax.iter().any(|x| xid_is_valid(x.xmax)) {
        return (XmaxForm::None, Vec::new());
    }
    let mut uniq = Vec::new();
    let mut all_valid = true;
    for &x in &g.xmax {
        if !xid_is_valid(x.xmax) {
            all_valid = false;
        }
        if !uniq.contains(&x) && uniq.len() <= SIFT_DVG_RLE_MAX_UNIQ {
            uniq.push(x);
        }
    }
    if uniq.len() == 1 && all_valid {
        return (XmaxForm::Single, uniq);
    }
    let ndead = g.rows.len();
    if uniq.len() >= 2
        && uniq.len() <= SIFT_DVG_RLE_MAX_UNIQ
        && 4 + uniq.len() * SIFT_DV_XMAX_SIZE + ndead < ndead * SIFT_DV_XMAX_SIZE
    {
        return (XmaxForm::Rle, uniq);
    }
    (XmaxForm::Rows, Vec::new())
}

pub(crate) fn encode_dv<O: XidOracle + ?Sized>(
    dv: &DelVec,
    oracle: &O,
    v2: bool,
) -> Result<Vec<u8>, SiftError> {
    let mut entries = Vec::with_capacity(dv.gran.len());
    let mut pay = vec![0u8; PAY_LEAD];
    let mut flags = SIFT_DV_FLAG_ALL_SETTLED;
    let mut xid_min = INVALID_FULL_XID;
    let mut xid_max = INVALID_FULL_XID;
    let mut ndead_total = 0u64;

    for g in &dv.gran {
        if g.rows.is_empty() {
            continue;
        }
        let ndead = g.rows.len();
        let kind_base = if ndead == usize::from(g.granule_rows) {
            DvKind::AllDead as u16
        } else if ndead > SIFT_DV_ARRAY_MAX {
            DvKind::Bitmap as u16
        } else {
            DvKind::Array16 as u16
        };

        let payload_off = match DvKind::from_u16(kind_base) {
            Some(DvKind::Array16) => {
                let off = pay.len();
                let need = maxalign(ndead * 2);
                pay.resize(off + need, 0);
                for (i, &r) in g.rows.iter().enumerate() {
                    put_u16(&mut pay, off + i * 2, r);
                }
                off as u32
            }
            Some(DvKind::Bitmap) => {
                let off = pay.len();
                pay.resize(off + SIFT_DV_BITMAP_BYTES, 0);
                for &r in &g.rows {
                    pay[off + (usize::from(r) >> 3)] |= 1u8 << (r & 7);
                }
                off as u32
            }
            _ => 0,
        };

        let (form, palette) = select_xmax_form(g);
        let mut kind = kind_base;
        let mut xmax_off = 0u32;
        let mut gx_max = INVALID_FULL_XID;

        if form != XmaxForm::None {
            let off = pay.len();
            match form {
                XmaxForm::Single => {
                    pay.resize(off + SIFT_DV_XMAX_SIZE, 0);
                    put_u32(&mut pay, off, g.xmax[0].xmax);
                    put_u32(&mut pay, off + 4, g.xmax[0].cmax);
                    kind |= SIFT_DVG_SINGLE_XMAX;
                    flags |= SIFT_DV_FLAG_SINGLE_XMAX;
                }
                XmaxForm::Rle => {
                    let need = maxalign(4 + palette.len() * SIFT_DV_XMAX_SIZE + ndead);
                    pay.resize(off + need, 0);
                    put_u16(&mut pay, off, palette.len() as u16);
                    for (i, &p) in palette.iter().enumerate() {
                        put_u32(&mut pay, off + 4 + i * 8, p.xmax);
                        put_u32(&mut pay, off + 8 + i * 8, p.cmax);
                    }
                    let idx_base = off + 4 + palette.len() * SIFT_DV_XMAX_SIZE;
                    for (r, &xm) in g.xmax.iter().enumerate() {
                        let idx = palette.iter().position(|&p| p == xm).unwrap_or(0);
                        pay[idx_base + r] = idx as u8;
                    }
                    kind |= SIFT_DVG_RLE_XMAX;
                    flags |= SIFT_DV_FLAG_RLE_XMAX;
                }
                XmaxForm::Rows => {
                    pay.resize(off + ndead * SIFT_DV_XMAX_SIZE, 0);
                    for (i, &xm) in g.xmax.iter().enumerate() {
                        put_u32(&mut pay, off + i * 8, xm.xmax);
                        put_u32(&mut pay, off + i * 8 + 4, xm.cmax);
                    }
                }
                XmaxForm::None => unreachable!(),
            }
            xmax_off = off as u32;
            flags |= SIFT_DV_FLAG_HAS_XMAX;
            for &xm in &g.xmax {
                if !xid_is_valid(xm.xmax) {
                    continue;
                }
                let fx = oracle.full_xid(xm.xmax);
                if !fxid_is_valid(xid_min) || fx < xid_min {
                    xid_min = fx;
                }
                if !fxid_is_valid(gx_max) || fx > gx_max {
                    gx_max = fx;
                }
                if !oracle.is_committed(xm.xmax) {
                    flags &= !SIFT_DV_FLAG_ALL_SETTLED;
                }
            }
            if fxid_is_valid(gx_max) && (!fxid_is_valid(xid_max) || gx_max > xid_max) {
                xid_max = gx_max;
            }
        }

        ndead_total += ndead as u64;
        entries.push(DvGranuleEntry {
            granule_id: g.granule_id,
            kind,
            ndead: ndead as u16,
            payload_off,
            xmax_off,
            xid_max: gx_max,
        });
    }

    let nwords = if v2 { dv.ngranules.div_ceil(64) } else { 0 };
    let cov_bytes = if v2 {
        SIFT_DV_COV_SIZE + (nwords as usize) * 8
    } else {
        0
    };
    let entries_off = SIFT_DV_HDR_SIZE + cov_bytes;
    let base = entries_off + entries.len() * SIFT_DV_ENTRY_SIZE;
    let total = base + (pay.len() - PAY_LEAD);
    let total_u32 = u32::try_from(total).map_err(|_| corrupt("DV20 stream exceeds 4 GiB"))?;

    let mut buf = vec![0u8; total];
    let mut dirty = vec![0u64; nwords as usize];
    for e in &mut entries {
        if v2 && e.granule_id < dv.ngranules {
            dirty[(e.granule_id / 64) as usize] |= 1u64 << (e.granule_id % 64);
        }
        if e.payload_off != 0 {
            e.payload_off += (base - PAY_LEAD) as u32;
        }
        if e.xmax_off != 0 {
            e.xmax_off += (base - PAY_LEAD) as u32;
        }
    }

    if v2 {
        let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
        for (i, &w) in dirty.iter().enumerate() {
            put_u64(&mut buf, bm_start + i * 8, w);
        }
        let bm_crc = if nwords > 0 {
            crc32c(&buf[bm_start..entries_off])
        } else {
            0
        };
        let cov = DvCoverage {
            nwords,
            bitmap_crc: bm_crc,
            entries_off: entries_off as u32,
            coverage_flags: 0,
        };
        cov.encode(&mut buf[SIFT_DV_HDR_SIZE..bm_start]);
        flags |= SIFT_DV_FLAG_HAS_COV;
    }

    for (i, e) in entries.iter().enumerate() {
        let off = entries_off + i * SIFT_DV_ENTRY_SIZE;
        e.encode(&mut buf[off..off + SIFT_DV_ENTRY_SIZE]);
    }
    buf[base..total].copy_from_slice(&pay[PAY_LEAD..]);

    let mut hdr = DvHeader {
        magic: SIFT_DV_MAGIC,
        version: if v2 {
            SIFT_DV_VERSION_V2
        } else {
            SIFT_DV_VERSION_BASE
        },
        flags,
        crc32c: 0,
        ngranules: dv.ngranules,
        part_gen: dv.part_gen,
        dv_gen: dv.dv_gen,
        xid_min,
        xid_max,
        ndead_total,
        ndirty_granules: entries.len() as u32,
        stream_len: total_u32,
        nextents: 1,
        pad: 0,
    };
    hdr.encode(&mut buf[..SIFT_DV_HDR_SIZE]);
    hdr.crc32c = crc32c(&buf[12..total]);
    put_u32(&mut buf, 8, hdr.crc32c);
    Ok(buf)
}

pub(crate) fn decode_granule(
    e: &DvGranuleEntry,
    prev_gid: Option<u32>,
    h: &DvHeader,
    bytes: &[u8],
    end: usize,
    granule_rows: &[u16],
) -> Result<DvGran, SiftError> {
    let kind_raw = e.kind & SIFT_DVG_KIND_MASK;
    let single = (e.kind & SIFT_DVG_SINGLE_XMAX) != 0;
    let rle = (e.kind & SIFT_DVG_RLE_XMAX) != 0;
    if (e.kind & !(SIFT_DVG_KIND_MASK | SIFT_DVG_SINGLE_XMAX | SIFT_DVG_RLE_XMAX)) != 0
        || (single && rle)
    {
        return Err(corrupt("granule entry has invalid deleter flags"));
    }
    if (single && ((h.flags & SIFT_DV_FLAG_SINGLE_XMAX) == 0 || e.xmax_off == 0))
        || (rle && ((h.flags & SIFT_DV_FLAG_RLE_XMAX) == 0 || e.xmax_off == 0))
    {
        return Err(corrupt("granule deleter form not advertised in DV header"));
    }
    if e.granule_id >= h.ngranules || prev_gid.is_some_and(|p| e.granule_id <= p) || e.ndead == 0 {
        return Err(corrupt("deletion vector granule out of order or empty"));
    }
    let nr = granule_rows[e.granule_id as usize];
    if usize::from(nr) > GRANULE_ROWS || e.ndead > nr {
        return Err(corrupt("deletion vector granule dead count exceeds rows"));
    }
    let ndead = usize::from(e.ndead);
    let mut rows = Vec::with_capacity(ndead);
    match DvKind::from_u16(kind_raw) {
        Some(DvKind::AllDead) => {
            if e.ndead != nr {
                return Err(corrupt("ALL_DEAD granule count mismatches granule rows"));
            }
            for r in 0..nr {
                rows.push(r);
            }
        }
        Some(DvKind::Array16) => {
            let off = e.payload_off as usize;
            let need = off
                .checked_add(ndead * 2)
                .ok_or_else(|| corrupt("overflow"))?;
            if need > end {
                return Err(corrupt("ARRAY16 payload lies outside base stream"));
            }
            for i in 0..ndead {
                rows.push(read_u16(bytes, off + i * 2)?);
            }
        }
        Some(DvKind::Bitmap) => {
            let off = e.payload_off as usize;
            let need = off
                .checked_add(SIFT_DV_BITMAP_BYTES)
                .ok_or_else(|| corrupt("overflow"))?;
            if need > end {
                return Err(corrupt("BITMAP payload lies outside base stream"));
            }
            for b_idx in 0..SIFT_DV_BITMAP_BYTES {
                let mut byte = bytes[off + b_idx];
                while byte != 0 {
                    let tz = byte.trailing_zeros() as usize;
                    let r = (b_idx * 8 + tz) as u16;
                    if r >= nr {
                        return Err(corrupt("BITMAP has out-of-range dead row"));
                    }
                    rows.push(r);
                    byte &= byte - 1;
                }
            }
            if rows.len() != ndead {
                return Err(corrupt("BITMAP popcount mismatches ndead"));
            }
        }
        _ => return Err(corrupt("unknown DV granule kind")),
    }
    for i in 0..rows.len() {
        if rows[i] >= nr || (i > 0 && rows[i] <= rows[i - 1]) {
            return Err(corrupt("granule dead rows out of order or out of range"));
        }
    }

    let mut xmax = vec![DvXmaxEntry::SETTLED; ndead];
    if e.xmax_off != 0 {
        let xoff = e.xmax_off as usize;
        if rle {
            if xoff + 4 > end {
                return Err(corrupt("RLE deleter palette header outside base stream"));
            }
            let nu = usize::from(read_u16(bytes, xoff)?);
            let idx_off = xoff + 4 + nu * SIFT_DV_XMAX_SIZE;
            if !(2..=SIFT_DVG_RLE_MAX_UNIQ).contains(&nu) || idx_off + ndead > end {
                return Err(corrupt("RLE deleter palette size invalid or truncated"));
            }
            let mut pal = Vec::with_capacity(nu);
            for i in 0..nu {
                pal.push(DvXmaxEntry {
                    xmax: read_u32(bytes, xoff + 4 + i * 8)?,
                    cmax: read_u32(bytes, xoff + 8 + i * 8)?,
                });
            }
            for (r, slot) in xmax.iter_mut().enumerate() {
                let idx = usize::from(bytes[idx_off + r]);
                if idx >= nu {
                    return Err(corrupt("dead row deleter index exceeds palette"));
                }
                *slot = pal[idx];
            }
        } else if single {
            if xoff + SIFT_DV_XMAX_SIZE > end {
                return Err(corrupt("SINGLE_XMAX payload outside base stream"));
            }
            let xm = DvXmaxEntry {
                xmax: read_u32(bytes, xoff)?,
                cmax: read_u32(bytes, xoff + 4)?,
            };
            xmax.fill(xm);
        } else {
            if xoff + ndead * SIFT_DV_XMAX_SIZE > end {
                return Err(corrupt("row deleter array outside base stream"));
            }
            for (r, slot) in xmax.iter_mut().enumerate() {
                *slot = DvXmaxEntry {
                    xmax: read_u32(bytes, xoff + r * 8)?,
                    cmax: read_u32(bytes, xoff + r * 8 + 4)?,
                };
            }
        }
    }

    Ok(DvGran {
        granule_id: e.granule_id,
        granule_rows: nr,
        rows,
        xmax,
        xid_max: e.xid_max,
    })
}

pub(crate) fn apply_delta_tail<O: XidOracle + ?Sized>(
    dv: &mut DelVec,
    bytes: &[u8],
    from: usize,
    granule_rows: &[u16],
    oracle: &O,
) -> Result<(), SiftError> {
    type DeltaBucket = (Vec<(u16, u32, DvXmaxEntry)>, u64);
    let mut buckets: BTreeMap<u32, DeltaBucket> = BTreeMap::new();
    let mut pos = from;
    let mut seq = 0u32;

    while pos < bytes.len() {
        if bytes.len() - pos < 2 {
            return Err(corrupt("delta tail chunk truncated"));
        }
        let magic = read_u16(bytes, pos)?;
        let (gid, nmarks, chunk_flags, xmax, cmax, hdr_size) = if magic == SIFT_DV_DELTA_MAGIC {
            if bytes.len() - pos < SIFT_DV_DELTA_HDR_SIZE {
                return Err(corrupt("DC delta chunk truncated"));
            }
            (
                u32::from(read_u16(bytes, pos + 2)?),
                usize::from(read_u16(bytes, pos + 4)?),
                read_u16(bytes, pos + 6)?,
                read_u32(bytes, pos + 8)?,
                read_u32(bytes, pos + 12)?,
                SIFT_DV_DELTA_HDR_SIZE,
            )
        } else if magic == SIFT_DV_DELTA_MAGIC32 {
            if bytes.len() - pos < SIFT_DV_DELTA_HDR32_SIZE {
                return Err(corrupt("D4 delta chunk truncated"));
            }
            let pad = read_u16(bytes, pos + 10)?;
            if pad != 0 {
                return Err(corrupt("D4 delta chunk has non-zero padding"));
            }
            (
                read_u32(bytes, pos + 4)?,
                usize::from(read_u16(bytes, pos + 2)?),
                read_u16(bytes, pos + 8)?,
                read_u32(bytes, pos + 12)?,
                read_u32(bytes, pos + 16)?,
                SIFT_DV_DELTA_HDR32_SIZE,
            )
        } else {
            return Err(corrupt("delta tail chunk has unknown magic"));
        };

        if nmarks == 0
            || nmarks > SIFT_DV_DELTA_MAX_MARKS
            || gid >= dv.ngranules
            || (chunk_flags & !SIFT_DV_DELTA_SETTLED) != 0
        {
            return Err(corrupt(
                "delta tail chunk invalid nmarks, granule, or flags",
            ));
        }
        let need = hdr_size + align4(nmarks * 2);
        if need > bytes.len() - pos {
            return Err(corrupt("delta tail chunk exceeds stream length"));
        }
        if (chunk_flags & SIFT_DV_DELTA_SETTLED) != 0 && (xmax != INVALID_XID || cmax != 0) {
            return Err(corrupt("settled delta tail chunk carries a deleter"));
        }

        let nr = granule_rows[gid as usize];
        let entry = buckets
            .entry(gid)
            .or_insert_with(|| (Vec::new(), INVALID_FULL_XID));
        let mut prev_row: Option<u16> = None;
        let xm = DvXmaxEntry { xmax, cmax };
        for i in 0..nmarks {
            let r = read_u16(bytes, pos + hdr_size + i * 2)?;
            if r >= nr || prev_row.is_some_and(|p| r <= p) {
                return Err(corrupt("delta tail chunk rows out of order or range"));
            }
            prev_row = Some(r);
            entry.0.push((r, seq, xm));
        }
        if xid_is_valid(xmax) {
            let fx = oracle.full_xid(xmax);
            if !fxid_is_valid(entry.1) || fx > entry.1 {
                entry.1 = fx;
            }
        }
        seq = seq.wrapping_add(1);
        pos += need;
    }

    for (gid, (mut items, gx_max)) in buckets {
        items.sort_by_key(|&(row, s, _)| (row, s));
        items.dedup_by_key(|item| item.0);
        let tail_gran = DvGran {
            granule_id: gid,
            granule_rows: granule_rows[gid as usize],
            rows: items.iter().map(|&(r, _, _)| r).collect(),
            xmax: items.iter().map(|&(_, _, xm)| xm).collect(),
            xid_max: gx_max,
        };
        match dv.gran.binary_search_by_key(&gid, |g| g.granule_id) {
            Ok(idx) => dv.gran[idx].union_with(&tail_gran),
            Err(idx) => dv.gran.insert(idx, tail_gran),
        }
    }
    Ok(())
}
