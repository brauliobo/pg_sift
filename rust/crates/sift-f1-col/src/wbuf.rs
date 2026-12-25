#![forbid(unsafe_code)]

//! Format 1 multi-lane row write buffers (`src/col/f1/wbuf/*`).
//!
//! Supports multi-lane (`SIFT_LANES = 8`) row append over `SIFT_PT_WBUFHEADER` /
//! `SIFT_PT_WBUFDATA` pages via `XlogGuard`, piece splitting (`SIFT_COLR_CONT`),
//! `XMIN` tracking (`SIFT_COLR_XMIN`), heap-reference records (`REFBUF`, minor 44),
//! and key-range page headers (`WBUFKEY`, minor 55).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{
    ColDef, ColKind, ColRow, ColSchema, ColStore, ColValue, SIFT_COL_FORMAT_MINOR_DEFAULT,
    SIFT_COL_FORMAT_REFBUF, SIFT_COL_FORMAT_ROWKEY, SIFT_COL_FORMAT_WBUFKEY, col_ovf_bit,
};
use sift_f1_store::enc::ColWbufKeyPageHead;
use sift_f1_store::wire::{
    SIFT_LANE_PAGE_HEAD_SIZE, SIFT_LANES, SIFT_WBUF_HEADER_SIZE, SIFT_WBUFPAGE_DELETED,
    SIFT_WBUFPAGE_KEYS, SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT,
    SIFT_WBUFPAGE_SEALED, SIFT_WBUFPAGE_SPANS, SiftKey, SiftLaneData, SiftLanePageHead,
    SiftPageType, SiftSegEntry, SiftSegKind, SiftWbufHeader, WireCursor, align4, check_f1_page,
    corrupt_index, page_data_mut, page_payload, put_varint_u64, put_zigzag_i64, sift_key_block,
    sift_key_make, sift_key_offset,
};
use sift_host::{
    BlockNo, ExtentRange, Host, RelHandle, SIFT_PAGE_PAYLOAD, SiftError, SiftPageValidator,
    XlogGuard, init_sift_page, set_page_used,
};

pub use crate::wbuf_read::{
    WbufDecodedRec, WbufStream, wbuf_dir_masks, wbuf_lookup, wbuf_read_records, wbuf_verify,
};

/// Record flags (`src/col/f1/wbuf/int.h`).
pub const SIFT_COLR_DELETED: u16 = 0x0001;
pub const SIFT_COLR_CONT: u16 = 0x0002;
pub const SIFT_COLR_XMIN: u16 = 0x0004;
pub const SIFT_COLR_REF: u16 = 0x0008;

/// Value encoding flag bits (`COLV_*`).
pub const COLV_NULL: u8 = 0x01;
pub const COLV_OVERFLOW: u8 = 0x02;
pub const COLV_TAG_SHIFT: u32 = 4;

/// Exact 12-byte serialized `SiftColRecHead` (`blk: u32, off: u16, flags: u16, len: u32`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColRecHead {
    pub tid: SiftKey,
    pub flags: u16,
    pub len: u32,
}

impl ColRecHead {
    pub const WIRE_SIZE: usize = 12;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&sift_key_block(self.tid).to_le_bytes());
        out.extend_from_slice(&sift_key_offset(self.tid).to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt_index("wbuf ColRecHead truncated"));
        }
        let blk = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let off = u16::from_le_bytes([bytes[4], bytes[5]]);
        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        let len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        Ok(Self {
            tid: sift_key_make(blk, off),
            flags,
            len,
        })
    }

    #[inline]
    pub const fn aligned_size(payload_len: usize) -> usize {
        align4(Self::WIRE_SIZE + payload_len)
    }
}

/// Key range filter for `WBUFKEY` (minor 55) page pruning (`SiftCWbufKeys`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WbufKeys {
    pub leaf: usize,
    pub lo: i64,
    pub hi: i64,
}

/// Key extracted from a row for updating a `WBUFKEY` page header (`WbufKey`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WbufKey {
    pub leaf: usize,
    pub has: bool,
    pub unknown: bool,
    pub value: i64,
}

/// Returns the page header size (`24` bytes for `WBUFKEY` minor 55, else `8` bytes).
#[inline]
pub const fn wbuf_head_size(format: u8) -> usize {
    if format >= SIFT_COL_FORMAT_WBUFKEY {
        ColWbufKeyPageHead::WIRE_SIZE
    } else {
        SIFT_LANE_PAGE_HEAD_SIZE
    }
}

/// Returns true iff a `WBUFKEY` page provably holds no row matching `keys` (`wbuf_page_misses`).
#[inline]
pub const fn wbuf_page_misses(head: &ColWbufKeyPageHead, keys: &WbufKeys) -> bool {
    let flags = head.base.flags;
    if (flags & SIFT_WBUFPAGE_KEYUNK) != 0 {
        return false;
    }
    let leaf = ((flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT) as usize;
    if leaf == 0 {
        return head.base.nrecs == 0;
    }
    if leaf != keys.leaf + 1 {
        return false;
    }
    (flags & SIFT_WBUFPAGE_KEYS) == 0 || head.kmax < keys.lo || head.kmin > keys.hi
}

/// Per-relation cached write-buffer hint (`SiftCWbufHint`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WbufHint {
    pub generation: u64,
    pub hdr_blk: u32,
    pub tail: [u32; SIFT_LANES],
    pub ovf_mask: u32,
    pub jnull_mask: u32,
    pub format: u8,
    pub key_leaf: Option<usize>,
}

impl Default for WbufHint {
    fn default() -> Self {
        Self {
            generation: 0,
            hdr_blk: BlockNo::INVALID.as_u32(),
            tail: [BlockNo::INVALID.as_u32(); SIFT_LANES],
            ovf_mask: 0,
            jnull_mask: 0,
            format: SIFT_COL_FORMAT_MINOR_DEFAULT,
            key_leaf: None,
        }
    }
}

/// Transaction-local pending row queue (`col/f1/wbuf/pending.c`).
#[derive(Clone, Debug, Default)]
pub struct WbufPending {
    pub rows: Vec<(ColRow, u32, bool)>,
    pub max_pending_rows: usize,
}

impl WbufPending {
    pub fn new(max_pending_rows: usize) -> Self {
        Self {
            rows: Vec::new(),
            max_pending_rows: max_pending_rows.max(1),
        }
    }

    pub fn push(&mut self, row: ColRow, xmin: u32, is_ref: bool) -> bool {
        self.rows.push((row, xmin, is_ref));
        self.rows.len() >= self.max_pending_rows
    }

    pub fn discard(&mut self) {
        self.rows.clear();
    }

    pub fn take(&mut self) -> Vec<(ColRow, u32, bool)> {
        core::mem::take(&mut self.rows)
    }
}

/// Reads and validates a write-buffer `SIFT_PT_WBUFHEADER` page.
pub(crate) fn load_wbuf_header<H: Host>(
    host: &H,
    rel: RelHandle,
    hdr_blk: u32,
    generation: u64,
) -> Result<([u8; SIFT_RS_BLCKSZ], SiftWbufHeader), SiftError> {
    let mut hdr_raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, hdr_blk, &mut hdr_raw)?;
    let _ = check_f1_page(
        BlockNo::new(hdr_blk),
        &hdr_raw,
        SiftPageType::WbufHeader,
        generation,
    )?;
    let wh = SiftWbufHeader::decode(page_payload(&hdr_raw)?)?;
    Ok((hdr_raw, wh))
}

fn write_wbuf_header_into_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    wh: &SiftWbufHeader,
) -> Result<(), SiftError> {
    let mut hbytes = Vec::with_capacity(SIFT_WBUF_HEADER_SIZE);
    wh.encode(&mut hbytes);
    page_data_mut(page)[..hbytes.len()].copy_from_slice(&hbytes);
    set_page_used(page, hbytes.len() as u16)
}

/// Encodes a row payload in exact `col/f1/wbuf/wbuf.c` wire format, returning `(bytes, ovf_mask, jnull_mask)`.
pub fn encode_wbuf_row(
    schema: &ColSchema,
    row: &ColRow,
    xmin: u32,
    is_ref: bool,
) -> Result<(Vec<u8>, u32, u32), SiftError> {
    if row.vals.len() != schema.ncols() {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "wbuf row value count {} != schema ncols {}",
                row.vals.len(),
                schema.ncols()
            ),
        });
    }
    let mut out = Vec::new();
    let mut ovf_mask = 0u32;
    let mut jnull_mask = 0u32;
    if xmin != 0 {
        out.extend_from_slice(&xmin.to_le_bytes());
    }
    if is_ref {
        if xmin == 0 {
            return Err(SiftError::InvalidParam {
                msg: "SIFT_COLR_REF requires a valid xmin".to_owned(),
            });
        }
        return Ok((out, 0, 0));
    }

    for (c, def) in schema.cols.iter().enumerate() {
        if def.parent >= 0 {
            continue;
        }
        let v = &row.vals[c];
        note_val_flags(c, v, &mut ovf_mask, &mut jnull_mask);
        encode_wbuf_val(&mut out, def, v)?;
    }
    for (g, def) in schema.cols.iter().enumerate() {
        if def.kind != ColKind::Group {
            continue;
        }
        let count = row.vals[g].as_i64().unwrap_or(0).max(0) as usize;
        for &child_id in schema.children_of(g) {
            let cid = child_id as usize;
            let cdef = &schema.cols[cid];
            let elems = row.elems.get(cid).map(Vec::as_slice).unwrap_or(&[]);
            if elems.len() != count {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "group child {cid} has {} elems != group count {count}",
                        elems.len()
                    ),
                });
            }
            for v in elems {
                note_val_flags(cid, v, &mut ovf_mask, &mut jnull_mask);
                encode_wbuf_val(&mut out, cdef, v)?;
            }
        }
    }
    Ok((out, ovf_mask, jnull_mask))
}

#[inline]
fn note_val_flags(col: usize, v: &ColValue, ovf: &mut u32, jnull: &mut u32) {
    if v.overflow {
        *ovf |= col_ovf_bit(col);
    }
    if v.is_null() && v.tag == sift_col_api::SIFT_COLTAG_JNULL {
        *jnull |= col_ovf_bit(col);
    }
}

fn encode_wbuf_val(out: &mut Vec<u8>, def: &ColDef, v: &ColValue) -> Result<(), SiftError> {
    let mut flag = (v.tag & 0x0F) << COLV_TAG_SHIFT;
    if v.overflow {
        out.push(flag | COLV_NULL | COLV_OVERFLOW);
        return Ok(());
    }
    if v.is_null() {
        out.push(flag | COLV_NULL);
        return Ok(());
    }
    flag &= !(COLV_NULL | COLV_OVERFLOW);
    out.push(flag);
    match def.store {
        ColStore::Int => {
            let x = v.as_i64().ok_or_else(|| SiftError::InvalidParam {
                msg: format!("expected Int value for leaf {}", def.id),
            })?;
            if def.kind == ColKind::Group {
                put_varint_u64(out, x.max(0) as u64);
            } else {
                put_zigzag_i64(out, x);
            }
        }
        ColStore::F4 | ColStore::F8 => {
            let f = v.as_f64().ok_or_else(|| SiftError::InvalidParam {
                msg: format!("expected Float value for leaf {}", def.id),
            })?;
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        ColStore::Str | ColStore::Var => {
            let b = v.as_bytes().ok_or_else(|| SiftError::InvalidParam {
                msg: format!("expected Bytes value for leaf {}", def.id),
            })?;
            put_varint_u64(out, b.len() as u64);
            out.extend_from_slice(b);
        }
    }
    Ok(())
}

/// Decodes a non-REF write-buffer row payload back into `(xmin, ColRow)`.
pub fn decode_wbuf_row(
    schema: &ColSchema,
    tid: SiftKey,
    rec_flags: u16,
    payload: &[u8],
) -> Result<(u32, ColRow), SiftError> {
    let mut c = WireCursor::new(payload);
    let xmin = if (rec_flags & SIFT_COLR_XMIN) != 0 {
        c.read_u32()?
    } else {
        0
    };
    let mut vals = vec![ColValue::null(); schema.ncols()];
    let mut elems = vec![Vec::new(); schema.ncols()];
    for (i, def) in schema.cols.iter().enumerate() {
        if def.parent < 0 {
            vals[i] = decode_wbuf_val(&mut c, def)?;
        }
    }
    for (g, def) in schema.cols.iter().enumerate() {
        if def.kind != ColKind::Group {
            continue;
        }
        let count = vals[g].as_i64().unwrap_or(0).max(0) as usize;
        for &child_id in schema.children_of(g) {
            let cid = child_id as usize;
            let cdef = &schema.cols[cid];
            let mut ev = Vec::with_capacity(count);
            for _ in 0..count {
                ev.push(decode_wbuf_val(&mut c, cdef)?);
            }
            elems[cid] = ev;
        }
    }
    Ok((xmin, ColRow { tid, vals, elems }))
}

fn decode_wbuf_val(c: &mut WireCursor<'_>, def: &ColDef) -> Result<ColValue, SiftError> {
    let flag = c.read_u8()?;
    let tag = (flag >> COLV_TAG_SHIFT) & 0x0F;
    if (flag & COLV_OVERFLOW) != 0 {
        return Ok(ColValue::overflow_with(tag, None));
    }
    if (flag & COLV_NULL) != 0 {
        let mut v = ColValue::null();
        v.tag = tag;
        return Ok(v);
    }
    let mut v = match def.store {
        ColStore::Int => {
            if def.kind == ColKind::Group {
                ColValue::int(c.read_varint_u64()? as i64)
            } else {
                ColValue::int(c.read_zigzag_i64()?)
            }
        }
        ColStore::F4 | ColStore::F8 => ColValue::float(c.read_f64()?),
        ColStore::Str | ColStore::Var => {
            let len = c.read_varint_u64()? as usize;
            ColValue::bytes(c.read_bytes(len)?.to_vec())
        }
    };
    v.tag = tag;
    Ok(v)
}

/// Initializes a new open multi-lane write-buffer segment (`SIFT_PT_WBUFHEADER` + lane 0 first page).
pub fn wbuf_create<H: Host, A>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    format: u8,
    key_leaf: Option<usize>,
    mut alloc_block: A,
) -> Result<(SiftSegEntry, WbufHint), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let hdr_blk = alloc_block()?;
    let first_data = alloc_block()?;
    let mut wh = SiftWbufHeader {
        generation,
        lanes: [SiftLaneData::default(); SIFT_LANES],
    };
    wh.lanes[0] = SiftLaneData {
        head: first_data.as_u32(),
        tail: first_data.as_u32(),
        npages: 1,
    };

    let mut hdr_page = [0u8; SIFT_RS_BLCKSZ];
    init_sift_page(
        &mut hdr_page,
        SiftPageType::WbufHeader as u16,
        0,
        0,
        generation,
    );
    write_wbuf_header_into_page(&mut hdr_page, &wh)?;
    let mut data_page = [0u8; SIFT_RS_BLCKSZ];
    init_wbuf_data_page(&mut data_page, generation, format, key_leaf)?;

    let mut tx = XlogGuard::start(host, rel)?;
    let _sh = tx.register_full_page(hdr_blk, &hdr_page)?;
    let _sd = tx.register_full_page(first_data, &data_page)?;
    let _proof = tx.commit(&SiftPageValidator)?;

    let mut hint = WbufHint {
        generation,
        hdr_blk: hdr_blk.as_u32(),
        format,
        key_leaf,
        ..WbufHint::default()
    };
    hint.tail[0] = first_data.as_u32();

    let entry = SiftSegEntry {
        generation,
        kind: SiftSegKind::WbufOpen as u8,
        format,
        header_blk: hdr_blk.as_u32(),
        ..SiftSegEntry::default()
    };
    Ok((entry, hint))
}

fn init_wbuf_data_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    generation: u64,
    format: u8,
    key_leaf: Option<usize>,
) -> Result<(), SiftError> {
    init_sift_page(page, SiftPageType::WbufData as u16, 0, 0, generation);
    let leaf_bits = key_leaf.map_or(0u16, |l| {
        ((l as u16 + 1) << SIFT_WBUFPAGE_LEAF_SHIFT) & SIFT_WBUFPAGE_LEAF_MASK
    });
    if format >= SIFT_COL_FORMAT_WBUFKEY {
        let kh = ColWbufKeyPageHead {
            base: SiftLanePageHead {
                next: BlockNo::INVALID.as_u32(),
                nrecs: 0,
                flags: leaf_bits,
            },
            kmin: i64::MAX,
            kmax: i64::MIN,
        };
        let raw = kh.encode();
        page_data_mut(page)[..raw.len()].copy_from_slice(&raw);
        set_page_used(page, raw.len() as u16)
    } else {
        let mut raw = Vec::with_capacity(SIFT_LANE_PAGE_HEAD_SIZE);
        SiftLanePageHead::default().encode(&mut raw);
        page_data_mut(page)[..raw.len()].copy_from_slice(&raw);
        set_page_used(page, raw.len() as u16)
    }
}

/// Appends one row to lane `lane_idx % SIFT_LANES` of an open write buffer, splitting across
/// pages with `SIFT_COLR_CONT` when needed and updating `WBUFKEY` min/max ranges.
#[allow(clippy::too_many_arguments)]
pub fn wbuf_append<H: Host, A>(
    host: &H,
    rel: RelHandle,
    hint: &mut WbufHint,
    schema: &ColSchema,
    lane_idx: usize,
    row: &ColRow,
    xmin: u32,
    is_ref: bool,
    mut alloc_block: A,
) -> Result<Vec<BlockNo>, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let lane = lane_idx % SIFT_LANES;
    let (payload, ovf, jnull) = encode_wbuf_row(schema, row, xmin, is_ref)?;
    hint.ovf_mask |= ovf;
    hint.jnull_mask |= jnull;
    if is_ref && hint.format < SIFT_COL_FORMAT_REFBUF {
        hint.format = SIFT_COL_FORMAT_REFBUF;
    } else if xmin != 0 && hint.format < SIFT_COL_FORMAT_ROWKEY {
        hint.format = SIFT_COL_FORMAT_ROWKEY;
    }

    let row_key = hint.key_leaf.and_then(|leaf| {
        row.vals.get(leaf).map(|v| WbufKey {
            leaf,
            has: !v.is_null() && !v.overflow && v.as_i64().is_some(),
            unknown: v.overflow || is_ref,
            value: v.as_i64().unwrap_or(0),
        })
    });

    let hs = wbuf_head_size(hint.format);
    let (mut hdr_raw, mut wh) = load_wbuf_header(host, rel, hint.hdr_blk, hint.generation)?;
    let mut allocated = Vec::new();

    if wh.lanes[lane].tail == BlockNo::INVALID.as_u32() {
        let new_blk = alloc_block()?;
        allocated.push(new_blk);
        let mut p = [0u8; SIFT_RS_BLCKSZ];
        init_wbuf_data_page(&mut p, hint.generation, hint.format, hint.key_leaf)?;
        wh.lanes[lane] = SiftLaneData {
            head: new_blk.as_u32(),
            tail: new_blk.as_u32(),
            npages: 1,
        };
        write_wbuf_header_into_page(&mut hdr_raw, &wh)?;
        let mut tx = XlogGuard::start(host, rel)?;
        let _s1 = tx.register_full_page(new_blk, &p)?;
        let _s2 = tx.register_full_page(BlockNo::new(hint.hdr_blk), &hdr_raw)?;
        let _proof = tx.commit(&SiftPageValidator)?;
    }

    let mut tail_blk = BlockNo::new(wh.lanes[lane].tail);
    let mut tail_raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, tail_blk.as_u32(), &mut tail_raw)?;
    let mut used = check_f1_page(tail_blk, &tail_raw, SiftPageType::WbufData, hint.generation)?;

    let base_flags =
        (if xmin != 0 { SIFT_COLR_XMIN } else { 0 }) | (if is_ref { SIFT_COLR_REF } else { 0 });
    let mut off = 0usize;
    let mut first = true;
    while first || off < payload.len() {
        let room = SIFT_PAGE_PAYLOAD.saturating_sub(used);
        if room < ColRecHead::aligned_size(if first { 1.min(payload.len()) } else { 1 }) {
            let new_blk = alloc_block()?;
            allocated.push(new_blk);
            let mut new_raw = [0u8; SIFT_RS_BLCKSZ];
            init_wbuf_data_page(&mut new_raw, hint.generation, hint.format, hint.key_leaf)?;
            set_lane_head_next(&mut tail_raw, new_blk.as_u32(), !first)?;
            wh.lanes[lane].tail = new_blk.as_u32();
            wh.lanes[lane].npages += 1;
            write_wbuf_header_into_page(&mut hdr_raw, &wh)?;
            let mut tx = XlogGuard::start(host, rel)?;
            let _s_old = tx.register_full_page(tail_blk, &tail_raw)?;
            let _s_new = tx.register_full_page(new_blk, &new_raw)?;
            let _s_hdr = tx.register_full_page(BlockNo::new(hint.hdr_blk), &hdr_raw)?;
            let _proof = tx.commit(&SiftPageValidator)?;
            tail_blk = new_blk;
            tail_raw = new_raw;
            used = hs;
            continue;
        }

        let max_pay = room.saturating_sub(ColRecHead::WIRE_SIZE) & !3;
        let rem = payload.len() - off;
        let take = if rem <= max_pay || (max_pay == 0 && rem <= room - ColRecHead::WIRE_SIZE) {
            rem
        } else {
            max_pay.max(1).min(rem)
        };
        let is_last = off + take == payload.len();
        let rec_head = ColRecHead {
            tid: row.tid,
            flags: if first { base_flags } else { SIFT_COLR_CONT },
            len: take as u32,
        };
        let aligned = ColRecHead::aligned_size(take);
        let mut rb = Vec::with_capacity(aligned);
        rec_head.encode(&mut rb);
        rb.extend_from_slice(&payload[off..off + take]);
        rb.resize(aligned, 0);

        page_data_mut(&mut tail_raw)[used..used + aligned].copy_from_slice(&rb);
        used += aligned;
        update_page_head_after_put(
            &mut tail_raw,
            hint.format,
            first,
            !is_last,
            if first { row_key.as_ref() } else { None },
        )?;
        set_page_used(&mut tail_raw, used as u16)?;

        let mut tx = XlogGuard::start(host, rel)?;
        let _s = tx.register_full_page(tail_blk, &tail_raw)?;
        let _proof = tx.commit(&SiftPageValidator)?;

        off += take;
        first = false;
    }
    hint.tail[lane] = tail_blk.as_u32();
    Ok(allocated)
}

fn set_lane_head_next(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    next_blk: u32,
    spans: bool,
) -> Result<(), SiftError> {
    let mut lh = SiftLanePageHead::decode(page_payload(page)?)?;
    lh.next = next_blk;
    if spans {
        lh.flags |= SIFT_WBUFPAGE_SPANS;
    }
    let mut hb = Vec::with_capacity(SIFT_LANE_PAGE_HEAD_SIZE);
    lh.encode(&mut hb);
    page_data_mut(page)[..hb.len()].copy_from_slice(&hb);
    Ok(())
}

fn update_page_head_after_put(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    format: u8,
    count_rec: bool,
    spans: bool,
    key: Option<&WbufKey>,
) -> Result<(), SiftError> {
    if format >= SIFT_COL_FORMAT_WBUFKEY {
        let mut kh = ColWbufKeyPageHead::decode(page_payload(page)?)?;
        if count_rec {
            kh.base.nrecs = kh.base.nrecs.saturating_add(1);
        }
        if spans {
            kh.base.flags |= SIFT_WBUFPAGE_SPANS;
        }
        if let Some(k) = key {
            if k.unknown {
                kh.base.flags |= SIFT_WBUFPAGE_KEYUNK;
            } else if k.has {
                if (kh.base.flags & SIFT_WBUFPAGE_KEYS) == 0 {
                    kh.kmin = k.value;
                    kh.kmax = k.value;
                    kh.base.flags |= SIFT_WBUFPAGE_KEYS;
                } else {
                    kh.kmin = kh.kmin.min(k.value);
                    kh.kmax = kh.kmax.max(k.value);
                }
            }
        }
        let raw = kh.encode();
        page_data_mut(page)[..raw.len()].copy_from_slice(&raw);
    } else {
        let mut lh = SiftLanePageHead::decode(page_payload(page)?)?;
        if count_rec {
            lh.nrecs = lh.nrecs.saturating_add(1);
        }
        if spans {
            lh.flags |= SIFT_WBUFPAGE_SPANS;
        }
        let mut hb = Vec::with_capacity(SIFT_LANE_PAGE_HEAD_SIZE);
        lh.encode(&mut hb);
        page_data_mut(page)[..hb.len()].copy_from_slice(&hb);
    }
    Ok(())
}

fn commit_single_page<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    raw: &[u8; SIFT_RS_BLCKSZ],
) -> Result<(), SiftError> {
    let mut tx = XlogGuard::start(host, rel)?;
    let _s = tx.register_full_page(blk, raw)?;
    let _proof = tx.commit(&SiftPageValidator)?;
    Ok(())
}

/// Marks the tail of every non-empty lane of `entry` sealed (`SIFT_WBUFPAGE_SEALED`).
pub fn wbuf_seal<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &mut SiftSegEntry,
) -> Result<(), SiftError> {
    let (_, wh) = load_wbuf_header(host, rel, entry.header_blk, entry.generation)?;
    for lane in &wh.lanes {
        if lane.tail == BlockNo::INVALID.as_u32() {
            continue;
        }
        let tblk = BlockNo::new(lane.tail);
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, tblk.as_u32(), &mut raw)?;
        let _ = check_f1_page(tblk, &raw, SiftPageType::WbufData, entry.generation)?;
        let mut lh = SiftLanePageHead::decode(page_payload(&raw)?)?;
        lh.flags |= SIFT_WBUFPAGE_SEALED;
        let mut hb = Vec::with_capacity(SIFT_LANE_PAGE_HEAD_SIZE);
        lh.encode(&mut hb);
        page_data_mut(&mut raw)[..hb.len()].copy_from_slice(&hb);
        commit_single_page(host, rel, tblk, &raw)?;
    }
    entry.kind = SiftSegKind::WbufSealed as u8;
    Ok(())
}

/// Flags live write-buffer records for which `is_dead(tid)` returns true (`sift_cwbuf_bulkdelete`).
pub fn wbuf_bulkdelete<H: Host, F>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
    mut is_dead: F,
) -> Result<u64, SiftError>
where
    F: FnMut(SiftKey) -> bool,
{
    let hs = wbuf_head_size(entry.format);
    let (_, wh) = load_wbuf_header(host, rel, entry.header_blk, entry.generation)?;
    let mut removed = 0u64;

    for lane in &wh.lanes {
        let mut blk = lane.head;
        while blk != BlockNo::INVALID.as_u32() {
            let bno = BlockNo::new(blk);
            let mut raw = [0u8; SIFT_RS_BLCKSZ];
            host.read_page(rel, blk, &mut raw)?;
            let used = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
            let next_blk = SiftLanePageHead::decode(page_payload(&raw)?)?.next;
            let mut dirty = false;
            let mut pos = hs;
            while pos < used {
                let mut rh = ColRecHead::decode(&page_payload(&raw)?[pos..])?;
                let rec_end = pos + ColRecHead::aligned_size(rh.len as usize);
                if (rh.flags & (SIFT_COLR_CONT | SIFT_COLR_DELETED)) == 0 && is_dead(rh.tid) {
                    rh.flags |= SIFT_COLR_DELETED;
                    let mut hb = Vec::with_capacity(ColRecHead::WIRE_SIZE);
                    rh.encode(&mut hb);
                    page_data_mut(&mut raw)[pos..pos + ColRecHead::WIRE_SIZE].copy_from_slice(&hb);
                    dirty = true;
                    removed += 1;
                }
                pos = rec_end;
            }
            if dirty {
                let mut lh = SiftLanePageHead::decode(page_payload(&raw)?)?;
                lh.flags |= SIFT_WBUFPAGE_DELETED;
                let mut lhb = Vec::with_capacity(SIFT_LANE_PAGE_HEAD_SIZE);
                lh.encode(&mut lhb);
                page_data_mut(&mut raw)[..lhb.len()].copy_from_slice(&lhb);
                let mut tx = XlogGuard::start(host, rel)?;
                let _s = tx.register_full_page(bno, &raw)?;
                let _proof = tx.commit(&SiftPageValidator)?;
            }
            blk = next_blk;
        }
    }
    Ok(removed)
}

/// Collects every page block (header + lane data pages) owned by a write buffer for freelist release.
pub fn wbuf_extents<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<Vec<ExtentRange>, SiftError> {
    let (_, wh) = load_wbuf_header(host, rel, entry.header_blk, entry.generation)?;
    let mut out = vec![ExtentRange::single(BlockNo::new(entry.header_blk))?];
    for lane in &wh.lanes {
        let mut blk = lane.head;
        while blk != BlockNo::INVALID.as_u32() {
            let bno = BlockNo::new(blk);
            out.push(ExtentRange::single(bno)?);
            let mut raw = [0u8; SIFT_RS_BLCKSZ];
            host.read_page(rel, blk, &mut raw)?;
            let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
            blk = SiftLanePageHead::decode(page_payload(&raw)?)?.next;
        }
    }
    Ok(out)
}
