#![forbid(unsafe_code)]

//! Format 1 `DLTA` (`0x444C5441`) write buffers, `SiftTblPageHdr` slot pages,
//! `SiftTblRec` records, and `OVFDATA` / `TAIL` wide rows (minor `WIDE_ROWS = 11`,
//! up to 1 GiB).
//!
//! Mirrors `src/table/f1/{wbuf.c, wbpage.c, page_rec.c}` over `Host` + `XlogGuard`.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::align::align8;
use sift_col_api::{ColRow, ColValue};
use sift_f1_store::enc::{
    DltaRowRec, DltaWbufHeader, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_TBL_MAX_WBUF_PAGES,
    SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_PAGE_SEALED, SIFT_TBL_PAGE_TAIL, SIFT_TBL_REC_DEAD,
    SIFT_TBL_REC_OVF, SIFT_TBL_REC_SPEC, SIFT_TBL_ROW_MAX_INLINE,
};
use sift_f1_store::wire::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_LANES, SIFT_SB_PAGES, SIFT_TBL_SEG_WBUF, SIFT_WBUF_HEADER_SIZE,
    SiftKey, SiftLaneData, SiftPageType, SiftSegEntry, SiftSegKind, SiftWbufHeader, WireCursor,
    check_f1_page, corrupt_data, corrupt_index, page_data_mut, page_payload, sift_key_make,
};
use sift_host::{
    BlockNo, ExtentRange, Host, RelHandle, SIFT_PAGE_PAYLOAD, SiftError, SiftPageValidator,
    XlogGuard, init_sift_page, set_page_used,
};

use crate::options::{F1OptId, F1TableOptions};

/// Maximum offsets per virtual block (`SIFT_TBL_MAX_OFF`).
pub const SIFT_TBL_MAX_OFF: u16 = MAX_HEAP_TUPLES_PER_PAGE;
/// `SiftTblPageHdr` serialized byte size: `16 + 291 * 2 = 598`, aligned to 8 = `600`.
pub const TBL_PAGE_HDR_RAW_SIZE: usize = 16 + (SIFT_TBL_MAX_OFF as usize) * 2;
pub const TBL_PAGE_INIT: usize = align8(TBL_PAGE_HDR_RAW_SIZE);
/// Continuation bytes per `OVFDATA` page (`SIFT_PAGE_PAYLOAD - TBL_PAGE_INIT = 7552`).
pub const OVF_PAYLOAD: usize = SIFT_PAGE_PAYLOAD - TBL_PAGE_INIT;
/// `TBL_WBUF_HDR_USED = align8(104) + 24 + 1024 * 4 = 4224 <= SIFT_PAGE_PAYLOAD`.
pub const TBL_WBUF_HDR_OFF: usize = align8(SIFT_WBUF_HEADER_SIZE);
pub const TBL_WBUF_HDR_USED: usize = TBL_WBUF_HDR_OFF + 24 + SIFT_TBL_MAX_WBUF_PAGES * 4;
/// Maximum wide row payload supported when `wide_rows = on` (1 GiB).
pub const SIFT_TBL_WIDE_ROW_MAX: usize = 1usize << 30;
/// `SiftTblRec` header wire size (24 bytes).
pub const TBL_REC_HDR_SIZE: usize = 24;

const ROW_PAYLOAD_MAGIC: u32 = 0x5752_3146; // "F1RW"

/// Wire-exact `SiftTblPageHdr` on `SIFT_PT_WBUFDATA` pages.
///
/// The first 8 bytes (`next`, `nrows`, `flags`) match `SiftLanePageHead` so
/// `sift_f1_store::store::verify_store` walks lane 0 chains natively.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TblPageHdr {
    pub next: u32,
    pub nrows: u16,
    pub flags: u16,
    pub vblock: u32,
    pub ovf_next: u32,
    pub slot: [u16; SIFT_TBL_MAX_OFF as usize],
}

impl Default for TblPageHdr {
    fn default() -> Self {
        Self {
            next: BlockNo::INVALID.as_u32(),
            nrows: 0,
            flags: 0,
            vblock: 0,
            ovf_next: BlockNo::INVALID.as_u32(),
            slot: [0u16; SIFT_TBL_MAX_OFF as usize],
        }
    }
}

impl TblPageHdr {
    pub fn write_into(&self, dst: &mut [u8]) {
        dst[0..4].copy_from_slice(&self.next.to_le_bytes());
        dst[4..6].copy_from_slice(&self.nrows.to_le_bytes());
        dst[6..8].copy_from_slice(&self.flags.to_le_bytes());
        dst[8..12].copy_from_slice(&self.vblock.to_le_bytes());
        dst[12..16].copy_from_slice(&self.ovf_next.to_le_bytes());
        for (i, &s) in self.slot.iter().enumerate() {
            let off = 16 + i * 2;
            dst[off..off + 2].copy_from_slice(&s.to_le_bytes());
        }
        dst[TBL_PAGE_HDR_RAW_SIZE..TBL_PAGE_INIT].fill(0);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < TBL_PAGE_INIT {
            return Err(corrupt_data("DLTA data page header truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let next = c.read_u32()?;
        let nrows = c.read_u16()?;
        let flags = c.read_u16()?;
        let vblock = c.read_u32()?;
        let ovf_next = c.read_u32()?;
        let mut slot = [0u16; SIFT_TBL_MAX_OFF as usize];
        for s in &mut slot {
            *s = c.read_u16()?;
        }
        Ok(Self {
            next,
            nrows,
            flags,
            vblock,
            ovf_next,
            slot,
        })
    }
}

/// Cached per-write-buffer metadata (`SiftTblSeg` in `src/table/f1/table.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WbufSeg {
    pub generation: u64,
    pub hdr_blk: BlockNo,
    pub vbase: u64,
    pub vcap: u32,
    pub sealed: bool,
    pub format_minor: u8,
    pub pages: Vec<BlockNo>,
}

/// Portable lossless row payload encoder for `ColValue` slices (used inside `DLTA` records).
pub fn encode_row_values(vals: &[ColValue]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + vals.len() * 10);
    out.extend_from_slice(&ROW_PAYLOAD_MAGIC.to_le_bytes());
    out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
    for v in vals {
        if v.overflow {
            out.push(5);
            out.push(v.tag);
        } else if v.is_null() {
            out.push(0);
        } else if let Some(i) = v.as_i64() {
            out.push(1);
            out.extend_from_slice(&i.to_le_bytes());
        } else if let Some(f) = v.as_f64() {
            out.push(2);
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        } else if let Some(b) = v.as_bytes() {
            out.push(3);
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        } else {
            out.push(0);
        }
    }
    out
}

/// Decodes a row payload produced by [`encode_row_values`].
pub fn decode_row_values(bytes: &[u8]) -> Result<Vec<ColValue>, SiftError> {
    let mut c = WireCursor::new(bytes);
    let magic = c.read_u32()?;
    if magic != ROW_PAYLOAD_MAGIC {
        return Err(corrupt_data(format!(
            "invalid F1 table row payload magic 0x{magic:08x}"
        )));
    }
    let ncols = c.read_u32()? as usize;
    let mut vals = Vec::with_capacity(ncols);
    for _ in 0..ncols {
        match c.read_u8()? {
            0 => vals.push(ColValue::null()),
            1 => vals.push(ColValue::int(c.read_i64()?)),
            2 => vals.push(ColValue::float(c.read_f64()?)),
            3 => {
                let len = c.read_u32()? as usize;
                let b = c.read_bytes(len)?;
                vals.push(ColValue::bytes(b));
            }
            5 => {
                let tag = c.read_u8()?;
                vals.push(ColValue::overflow_with(tag, None));
            }
            other => {
                return Err(corrupt_data(format!(
                    "unknown F1 table row value tag {other}"
                )));
            }
        }
    }
    Ok(vals)
}

/// Encodes a `ColRow` (its scalar `vals`) into `DLTA` row payload bytes.
pub fn encode_col_row(row: &ColRow) -> Vec<u8> {
    encode_row_values(&row.vals)
}

/// Decodes a `DLTA` row payload into a `ColRow` at `tid`.
pub fn decode_col_row(tid: SiftKey, payload: &[u8]) -> Result<ColRow, SiftError> {
    Ok(ColRow::new(tid, decode_row_values(payload)?))
}

/// Initializes a fresh `DLTA` write buffer header page + first data page on `host`.
pub fn write_wbuf_header_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    generation: u64,
    wh: &SiftWbufHeader,
    dlta: &DltaWbufHeader,
) -> Result<(), SiftError> {
    let mut buf = Vec::with_capacity(TBL_WBUF_HDR_USED);
    wh.encode(&mut buf);
    buf.resize(TBL_WBUF_HDR_OFF, 0);
    let dh = dlta.encode()?;
    buf.extend_from_slice(&dh);
    init_sift_page(page, SiftPageType::WbufHeader as u16, 0, 0, generation);
    page_data_mut(page)[..buf.len()].copy_from_slice(&buf);
    set_page_used(page, buf.len() as u16)
}

/// Reads and validates both `SiftWbufHeader` and `DltaWbufHeader` from a `DLTA` header block.
pub fn read_wbuf_header<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    hdr_blk: u32,
) -> Result<(SiftWbufHeader, DltaWbufHeader), SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, hdr_blk, &mut raw)?;
    let _ = check_f1_page(
        BlockNo::new(hdr_blk),
        &raw,
        SiftPageType::WbufHeader,
        generation,
    )?;
    let payload = page_payload(&raw)?;
    let wh = SiftWbufHeader::decode(payload)?;
    if payload.len() < TBL_WBUF_HDR_OFF + 24 {
        return Err(corrupt_index(
            "DLTA header page truncated before SiftTblWbufHdr",
        ));
    }
    let dlta = DltaWbufHeader::decode(&payload[TBL_WBUF_HDR_OFF..])?;
    if dlta.pages.len() > SIFT_TBL_MAX_WBUF_PAGES {
        return Err(corrupt_index(format!(
            "DLTA write buffer lists {} pages (max {SIFT_TBL_MAX_WBUF_PAGES})",
            dlta.pages.len()
        )));
    }
    Ok((wh, dlta))
}

/// Initializes a `DLTA` data page (`SIFT_PT_WBUFDATA`) with `vblock` and `flags`.
pub fn init_dlta_data_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    generation: u64,
    vblock: u32,
    flags: u16,
) -> Result<(), SiftError> {
    init_sift_page(page, SiftPageType::WbufData as u16, 0, 0, generation);
    let hdr = TblPageHdr {
        vblock,
        flags,
        ..TblPageHdr::default()
    };
    hdr.write_into(page_data_mut(page));
    set_page_used(page, TBL_PAGE_INIT as u16)
}

/// Creates a brand-new open `DLTA` write buffer segment (header + initial data page)
/// starting at superblock-aligned `vbase` with reserved capacity `vcap`.
pub fn create_wbuf_segment<H: Host, A>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    vbase: u64,
    vcap: u32,
    first_flags: u16,
    mut alloc_block: A,
) -> Result<(SiftSegEntry, WbufSeg, BlockNo), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let hdr_blk = alloc_block()?;
    let first_blk = alloc_block()?;

    let mut wh = SiftWbufHeader {
        generation,
        lanes: [SiftLaneData::default(); SIFT_LANES],
    };
    wh.lanes[0] = SiftLaneData {
        head: first_blk.as_u32(),
        tail: first_blk.as_u32(),
        npages: 1,
    };
    let dlta = DltaWbufHeader {
        flags: 0,
        vbase,
        vcap,
        pages: vec![first_blk],
    };

    let mut tx = XlogGuard::start(host, rel)?;
    let sh = tx.register_full(hdr_blk)?;
    write_wbuf_header_page(tx.page_mut(sh), generation, &wh, &dlta)?;
    let sd = tx.register_full(first_blk)?;
    init_dlta_data_page(tx.page_mut(sd), generation, vbase as u32, first_flags)?;
    let _proof = tx.commit(&SiftPageValidator)?;

    let sb_lo = (vbase / SIFT_SB_PAGES as u64) as u32;
    let sb_hi = ((vbase + u64::from(vcap) - 1) / SIFT_SB_PAGES as u64) as u32;
    let entry = SiftSegEntry {
        generation,
        kind: SiftSegKind::WbufOpen as u8,
        format: 0,
        flags: SIFT_TBL_SEG_WBUF,
        header_blk: hdr_blk.as_u32(),
        sb_lo,
        sb_hi,
        reserved: 0,
        pad: 0,
        ndocs: 0,
        sum_dl: 0,
        bytes: 0,
    };
    let seg = WbufSeg {
        generation,
        hdr_blk,
        vbase,
        vcap,
        sealed: false,
        format_minor: 0,
        pages: vec![first_blk],
    };
    Ok((entry, seg, first_blk))
}

/// Extends an open `DLTA` write buffer by linking one new page onto lane 0.
/// If `is_tail` is true, the page carries `SIFT_TBL_PAGE_OVFDATA | SIFT_TBL_PAGE_TAIL`,
/// stays out of `dlta.pages[]`, and consumes no vblock.
/// Returns `Ok(None)` if `!is_tail` and the buffer reached `vcap`.
pub fn extend_wbuf_page<H: Host, A>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    flags: u16,
    is_tail: bool,
    mut alloc_block: A,
) -> Result<Option<(BlockNo, u32)>, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let (mut wh, mut dlta) = read_wbuf_header(host, rel, seg.generation, seg.hdr_blk.as_u32())?;
    if !is_tail && dlta.pages.len() >= dlta.vcap as usize {
        seg.pages = dlta.pages;
        return Ok(None);
    }

    // Walk lane 0 to the actual tail block.
    let mut tail_blk = BlockNo::new(wh.lanes[0].tail);
    let mut tail_raw = [0u8; SIFT_RS_BLCKSZ];
    loop {
        host.read_page(rel, tail_blk.as_u32(), &mut tail_raw)?;
        let _ = check_f1_page(tail_blk, &tail_raw, SiftPageType::WbufData, seg.generation)?;
        let th = TblPageHdr::decode(page_payload(&tail_raw)?)?;
        if (th.flags & SIFT_TBL_PAGE_SEALED) != 0 {
            seg.sealed = true;
            return Ok(None);
        }
        if th.next == BlockNo::INVALID.as_u32() {
            break;
        }
        tail_blk = BlockNo::new(th.next);
    }

    let new_blk = alloc_block()?;
    let (vblock, page_flags) = if is_tail {
        (0u32, SIFT_TBL_PAGE_OVFDATA | SIFT_TBL_PAGE_TAIL)
    } else {
        let vb = (dlta.vbase + dlta.pages.len() as u64) as u32;
        dlta.pages.push(new_blk);
        (vb, flags)
    };

    // Update old tail's `next`, lane 0 tail, and header page in one atomic WAL tx.
    let mut old_hdr = TblPageHdr::decode(page_payload(&tail_raw)?)?;
    old_hdr.next = new_blk.as_u32();
    old_hdr.write_into(page_data_mut(&mut tail_raw));

    wh.lanes[0].tail = new_blk.as_u32();
    wh.lanes[0].npages += 1;

    let mut hdr_raw = [0u8; SIFT_RS_BLCKSZ];
    write_wbuf_header_page(&mut hdr_raw, seg.generation, &wh, &dlta)?;

    let mut new_raw = [0u8; SIFT_RS_BLCKSZ];
    init_dlta_data_page(&mut new_raw, seg.generation, vblock, page_flags)?;

    let mut tx = XlogGuard::start(host, rel)?;
    let _s_old = tx.register_full_page(tail_blk, &tail_raw)?;
    let _s_new = tx.register_full_page(new_blk, &new_raw)?;
    let _s_hdr = tx.register_full_page(seg.hdr_blk, &hdr_raw)?;
    let _proof = tx.commit(&SiftPageValidator)?;

    seg.pages = dlta.pages;
    Ok(Some((new_blk, vblock)))
}

/// Flags every page in lane 0 of a sealed `DLTA` write buffer with `SIFT_TBL_PAGE_SEALED`.
pub fn flag_wbuf_sealed_pages<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    hdr_blk: BlockNo,
) -> Result<(), SiftError> {
    let (wh, _) = read_wbuf_header(host, rel, generation, hdr_blk.as_u32())?;
    let mut blk = wh.lanes[0].head;
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    while blk != BlockNo::INVALID.as_u32() {
        let bno = BlockNo::new(blk);
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, generation)?;
        let mut ph = TblPageHdr::decode(page_payload(&raw)?)?;
        let next = ph.next;
        if (ph.flags & SIFT_TBL_PAGE_SEALED) == 0 {
            ph.flags |= SIFT_TBL_PAGE_SEALED;
            ph.write_into(page_data_mut(&mut raw));
            let mut tx = XlogGuard::start(host, rel)?;
            let _s = tx.register_full_page(bno, &raw)?;
            let _proof = tx.commit(&SiftPageValidator)?;
        }
        blk = next;
    }
    Ok(())
}

/// Validates and reads record at 1-based TID offset `off` from a `DLTA` data page
/// (`sift_tbl_page_rec` in `src/table/f1/page_rec.c`).
pub fn read_page_rec(
    page: &[u8; SIFT_RS_BLCKSZ],
    generation: u64,
    off: u16,
) -> Result<Option<DltaRowRec>, SiftError> {
    let (ty, flags, part_id, pgen) = sift_f1_store::wire::read_page_opaque(page);
    if ty != SiftPageType::WbufData as u16 || flags != 0 || part_id != 0 || pgen != generation {
        return Ok(None);
    }
    let payload = page_payload(page)?;
    let ph = TblPageHdr::decode(payload)?;
    if (ph.flags & SIFT_TBL_PAGE_OVFDATA) != 0 || off < 1 || off > ph.nrows {
        return Ok(None);
    }
    if ph.nrows > SIFT_TBL_MAX_OFF {
        return Err(corrupt_data(format!(
            "DLTA page counts {} rows (max {SIFT_TBL_MAX_OFF})",
            ph.nrows
        )));
    }
    let slot = usize::from(ph.slot[usize::from(off - 1)]);
    if slot == 0 {
        return Ok(None);
    }
    if slot % 8 != 0 || slot < TBL_PAGE_INIT || slot + TBL_REC_HDR_SIZE > SIFT_PAGE_PAYLOAD {
        return Err(corrupt_data(format!(
            "DLTA page record slot offset {slot} misaligned or out of bounds"
        )));
    }
    let full_data = &page[sift_host::SIFT_PAGE_DATA_OFFSET as usize
        ..sift_host::SIFT_PAGE_DATA_OFFSET as usize + SIFT_PAGE_PAYLOAD];
    let rec = DltaRowRec::decode(&full_data[slot..])?;
    if slot + TBL_REC_HDR_SIZE + rec.payload.len() > SIFT_PAGE_PAYLOAD {
        return Err(corrupt_data("DLTA record payload reaches past page"));
    }
    Ok(Some(rec))
}

/// Validates an `OVFDATA` continuation page and returns its written continuation bytes
/// (`sift_tbl_ovf_piece` in `src/table/f1/wbuf.c`).
pub fn ovf_piece(page: &[u8; SIFT_RS_BLCKSZ], generation: u64) -> Result<(usize, u32), SiftError> {
    let used = check_f1_page(BlockNo::new(0), page, SiftPageType::WbufData, generation)?;
    let ph = TblPageHdr::decode(page_payload(page)?)?;
    if (ph.flags & SIFT_TBL_PAGE_OVFDATA) == 0 {
        return Err(corrupt_data(
            "DLTA page is not an OVFDATA continuation page",
        ));
    }
    if used <= TBL_PAGE_INIT || used > SIFT_PAGE_PAYLOAD {
        return Err(corrupt_data(format!(
            "DLTA OVFDATA continuation page has invalid used={used}"
        )));
    }
    Ok((used - TBL_PAGE_INIT, ph.ovf_next))
}

/// Reassembles the complete row payload bytes for `rec` (inline or across its `OVFDATA` chain).
pub fn read_rec_payload<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    rec: &DltaRowRec,
) -> Result<Vec<u8>, SiftError> {
    if (rec.flags & SIFT_TBL_REC_OVF) == 0 {
        return Ok(rec.payload.clone());
    }
    let total = rec.len as usize;
    let mut out = Vec::with_capacity(total);
    let mut blk = rec.aux;
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    while blk != BlockNo::INVALID.as_u32() && out.len() < total {
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(BlockNo::new(blk), &raw, SiftPageType::WbufData, generation)?;
        let (piece_len, next) = ovf_piece(&raw, generation)?;
        let take = piece_len.min(total - out.len());
        let data_start = sift_host::SIFT_PAGE_DATA_OFFSET as usize + TBL_PAGE_INIT;
        out.extend_from_slice(&raw[data_start..data_start + take]);
        blk = next;
    }
    if out.len() != total {
        return Err(corrupt_index(format!(
            "DLTA overflow chain yielded {} of {total} bytes",
            out.len()
        )));
    }
    Ok(out)
}

/// Writes an overflow row's continuation pages into `seg` (`write_overflow` in `wbuf.c`).
/// Returns `(first_ovf_blk, used_tail_pages)` or `Ok(None)` if the buffer cannot fit the pages.
pub fn write_overflow_chain<H: Host, A>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    opts: &F1TableOptions,
    payload: &[u8],
    mut alloc_block: A,
) -> Result<Option<(BlockNo, bool)>, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if payload.len() > SIFT_TBL_WIDE_ROW_MAX {
        return Err(SiftError::limit(
            format!("row payload {} bytes exceeds 1 GiB limit", payload.len()),
            "Keep documents above 1 GiB outside the row.",
        ));
    }
    let npg = payload.len().div_ceil(OVF_PAYLOAD);
    let wide = npg >= seg.vcap as usize;
    if wide && !opts.get_bool(F1OptId::WideRows) {
        return Err(SiftError::limit(
            format!(
                "row of sift_table is too large: {} bytes (write_buffer_limit={} kB)",
                payload.len(),
                opts.get_int(F1OptId::WriteBufferLimit)
            ),
            "Set wide_rows = on to accept rows up to 1 GiB, or raise write_buffer_limit.",
        ));
    }
    let mut blks = Vec::with_capacity(npg);
    for _ in 0..npg {
        let Some((blk, _)) = extend_wbuf_page(
            host,
            rel,
            seg,
            SIFT_TBL_PAGE_OVFDATA,
            wide,
            &mut alloc_block,
        )?
        else {
            return Ok(None);
        };
        blks.push(blk);
    }

    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    for (i, &blk) in blks.iter().enumerate() {
        host.read_page(rel, blk.as_u32(), &mut raw)?;
        let _ = check_f1_page(blk, &raw, SiftPageType::WbufData, seg.generation)?;
        let mut ph = TblPageHdr::decode(page_payload(&raw)?)?;
        let chunk_start = i * OVF_PAYLOAD;
        let chunk_end = (chunk_start + OVF_PAYLOAD).min(payload.len());
        let n = chunk_end - chunk_start;
        ph.ovf_next = if i + 1 < blks.len() {
            blks[i + 1].as_u32()
        } else {
            BlockNo::INVALID.as_u32()
        };
        ph.write_into(page_data_mut(&mut raw));
        page_data_mut(&mut raw)[TBL_PAGE_INIT..TBL_PAGE_INIT + n]
            .copy_from_slice(&payload[chunk_start..chunk_end]);
        set_page_used(&mut raw, (TBL_PAGE_INIT + n) as u16)?;

        let mut tx = XlogGuard::start(host, rel)?;
        let _s = tx.register_full_page(blk, &raw)?;
        let _proof = tx.commit(&SiftPageValidator)?;
    }
    if wide {
        seg.format_minor = SIFT_COL_FORMAT_WIDE_ROWS;
    }
    Ok(Some((blks[0], wide)))
}

/// Appends one `DltaRowRec` onto an already-allocated target data page `tgt_blk`.
/// Returns `Ok(Some((tid, remaining_room)))` on success, or `Ok(None)` if `tgt_blk` is
/// sealed, full, or an `OVFDATA` page (caller should claim a fresh page).
pub fn try_append_rec_to_page<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    tgt_blk: BlockNo,
    rec: &DltaRowRec,
) -> Result<Option<(SiftKey, usize)>, SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, tgt_blk.as_u32(), &mut raw)?;
    let used = check_f1_page(tgt_blk, &raw, SiftPageType::WbufData, generation)?;
    let mut ph = TblPageHdr::decode(page_payload(&raw)?)?;
    let need = align8(TBL_REC_HDR_SIZE + rec.payload.len());
    if (ph.flags & (SIFT_TBL_PAGE_SEALED | SIFT_TBL_PAGE_OVFDATA)) != 0
        || ph.nrows >= SIFT_TBL_MAX_OFF
        || used + need > SIFT_PAGE_PAYLOAD
    {
        return Ok(None);
    }
    let slot_off = align8(used);
    if slot_off + need > SIFT_PAGE_PAYLOAD {
        return Ok(None);
    }
    let mut encoded = Vec::with_capacity(need);
    rec.encode(&mut encoded);
    let data = page_data_mut(&mut raw);
    data[used..slot_off].fill(0);
    data[slot_off..slot_off + encoded.len()].copy_from_slice(&encoded);
    ph.slot[usize::from(ph.nrows)] = slot_off as u16;
    ph.nrows += 1;
    let off = ph.nrows;
    let new_used = slot_off + encoded.len();
    ph.write_into(data);
    set_page_used(&mut raw, new_used as u16)?;

    let mut tx = XlogGuard::start(host, rel)?;
    let _s = tx.register_full_page(tgt_blk, &raw)?;
    let _proof = tx.commit(&SiftPageValidator)?;

    let room = if off >= SIFT_TBL_MAX_OFF {
        0
    } else {
        SIFT_PAGE_PAYLOAD.saturating_sub(new_used)
    };
    Ok(Some((sift_key_make(ph.vblock, off), room)))
}

/// Updates flag bits on the record at `(vblock, off)` inside `seg` (`sift_tbl_rec_flag`).
pub fn set_wbuf_rec_flags<H: Host>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    vblock: u32,
    off: u16,
    set_bits: u16,
    clear_bits: u16,
) -> Result<bool, SiftError> {
    let idx = (u64::from(vblock) - seg.vbase) as usize;
    let Some(blk) = wbuf_page_at(host, rel, seg, idx)? else {
        return Ok(false);
    };
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, blk.as_u32(), &mut raw)?;
    let _ = check_f1_page(blk, &raw, SiftPageType::WbufData, seg.generation)?;
    let Some(mut rec) = read_page_rec(&raw, seg.generation, off)? else {
        return Ok(false);
    };
    let ph = TblPageHdr::decode(page_payload(&raw)?)?;
    let slot = usize::from(ph.slot[usize::from(off - 1)]);
    rec.flags = (rec.flags | set_bits) & !clear_bits;
    let flags_off = slot + 12;
    page_data_mut(&mut raw)[flags_off..flags_off + 2].copy_from_slice(&rec.flags.to_le_bytes());

    let mut tx = XlogGuard::start(host, rel)?;
    let _s = tx.register_full_page(blk, &raw)?;
    let _proof = tx.commit(&SiftPageValidator)?;
    Ok(true)
}

/// Looks up physical block for virtual-block offset `idx` in `seg`, lazily reloading
/// `DltaWbufHeader` from disk when cached `seg.pages` is behind (`sift_tbl_wbuf_page`).
pub fn wbuf_page_at<H: Host>(
    host: &H,
    rel: RelHandle,
    seg: &mut WbufSeg,
    idx: usize,
) -> Result<Option<BlockNo>, SiftError> {
    if idx >= seg.pages.len() {
        let (_, dlta) = read_wbuf_header(host, rel, seg.generation, seg.hdr_blk.as_u32())?;
        seg.pages = dlta.pages;
    }
    Ok(seg.pages.get(idx).copied())
}

/// Collects every physical block owned by a `DLTA` write buffer (header + all lane-0 pages
/// including `OVFDATA`/`TAIL` pages) as coalesced `ExtentRange`s for freelist release.
pub fn wbuf_extents<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<Vec<ExtentRange>, SiftError> {
    let hdr_blk = BlockNo::new(entry.header_blk);
    let (wh, _) = read_wbuf_header(host, rel, entry.generation, entry.header_blk)?;
    let mut blks = vec![hdr_blk];
    let mut blk = wh.lanes[0].head;
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    while blk != BlockNo::INVALID.as_u32() {
        let bno = BlockNo::new(blk);
        blks.push(bno);
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
        let ph = TblPageHdr::decode(page_payload(&raw)?)?;
        blk = ph.next;
    }
    sift_f1_store::dirchain::blocks_to_extents(&blks)
}

/// Summary of verifying one `DLTA` write buffer segment.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WbufVerifyStats {
    pub data_pages: u32,
    pub ovf_pages: u32,
    pub tail_pages: u32,
    pub total_rows: u64,
    pub live_non_dead_rows: u64,
}

/// Structurally verifies a `DLTA` write buffer segment, its lane-0 chain, all slot records,
/// and all `OVFDATA` / `TAIL` overflow chains.
pub fn wbuf_verify<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<WbufVerifyStats, SiftError> {
    let (wh, dlta) = read_wbuf_header(host, rel, entry.generation, entry.header_blk)?;
    let mut stats = WbufVerifyStats::default();
    let mut blk = wh.lanes[0].head;
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    let mut has_tail = false;

    while blk != BlockNo::INVALID.as_u32() {
        let bno = BlockNo::new(blk);
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
        let ph = TblPageHdr::decode(page_payload(&raw)?)?;
        if (ph.flags & SIFT_TBL_PAGE_TAIL) != 0 {
            has_tail = true;
            stats.tail_pages += 1;
        }
        if (ph.flags & SIFT_TBL_PAGE_OVFDATA) != 0 {
            let _ = ovf_piece(&raw, entry.generation)?;
            stats.ovf_pages += 1;
        } else {
            stats.data_pages += 1;
            for off in 1..=ph.nrows {
                if let Some(rec) = read_page_rec(&raw, entry.generation, off)? {
                    stats.total_rows += 1;
                    if (rec.flags & SIFT_TBL_REC_DEAD) == 0 {
                        stats.live_non_dead_rows += 1;
                    }
                    let _ = read_rec_payload(host, rel, entry.generation, &rec)?;
                }
            }
        }
        blk = ph.next;
    }

    if has_tail && entry.format < SIFT_COL_FORMAT_WIDE_ROWS {
        return Err(corrupt_index(format!(
            "DLTA segment gen {} holds TAIL pages without WIDE_ROWS minor (format={})",
            entry.generation, entry.format
        )));
    }
    if (stats.data_pages as usize + (stats.ovf_pages - stats.tail_pages) as usize)
        != dlta.pages.len()
    {
        return Err(corrupt_index(format!(
            "DLTA segment gen {} page table count {} != non-tail lane pages",
            entry.generation,
            dlta.pages.len()
        )));
    }
    Ok(stats)
}

/// Helper: computes record size including header and 8-byte alignment.
#[inline]
pub const fn rec_aligned_size(inline_len: usize) -> usize {
    align8(TBL_REC_HDR_SIZE + inline_len)
}

/// Builds a `DltaRowRec` for an inline or overflow row.
pub fn make_dlta_rec(
    payload: &[u8],
    xmin: u32,
    cmin: u32,
    token: u32,
    ovf_blk: Option<BlockNo>,
) -> DltaRowRec {
    let mut flags = 0u16;
    if token != 0 {
        flags |= SIFT_TBL_REC_SPEC;
    }
    if let Some(blk) = ovf_blk {
        flags |= SIFT_TBL_REC_OVF;
        DltaRowRec {
            len: payload.len() as u32,
            xmin,
            cmin,
            flags,
            aux: blk.as_u32(),
            token,
            payload: Vec::new(),
        }
    } else {
        debug_assert!(payload.len() <= SIFT_TBL_ROW_MAX_INLINE);
        DltaRowRec {
            len: payload.len() as u32,
            xmin,
            cmin,
            flags,
            aux: 0,
            token,
            payload: payload.to_vec(),
        }
    }
}
