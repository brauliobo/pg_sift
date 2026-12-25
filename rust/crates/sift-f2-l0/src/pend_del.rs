//! Pending Deletes (`PDEL`) page log, update-pair run encoding, and O(1) `PendDelIndex`
//! with 100% Format 2.0–2.5 wire parity matching `src/col/f2/del/pend*.{h,c}`.

use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{BlockNo, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard};

use crate::wire::{
    INVALID_BLOCK_NO, INVALID_FULL_XID, INVALID_XID, MvccSnapshot, SIFT_BOUND_TID_MAX, XidOracle,
    fxid_is_valid, put_u16, put_u32, put_u64, read_u32, read_u64, tid_block_bit, xid_is_normal,
};

pub const SIFT_PEND_DEL_MAGIC: u32 = 0x5044_454C; // "PDEL"
pub const SIFT_PEND_DEL_SEALED: u16 = 1 << 0;
pub const SIFT_PEND_DEL_SHARD_DIR: u16 = 1 << 1;
pub const SIFT_PEND_DEL_REV: u16 = 1 << 2;
pub const SIFT_PEND_DEL_SETTLED: u16 = 1 << 3;
pub const SIFT_PEND_DEL_PLAIN: u16 = 1 << 4;
pub const SIFT_PEND_DEL_WAITING: u16 = 1 << 5;
pub const SIFT_PEND_DEL_WAIT_INDEX: u16 = 1 << 6;
pub const SIFT_PEND_DEL_WAIT_SLAB: u16 = 1 << 7;
pub const SIFT_PEND_DEL_WAIT_MASK: u16 =
    SIFT_PEND_DEL_WAITING | SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB;
pub const SIFT_PEND_DEL_FOLD_PAGES: usize = 4;
pub const SIFT_PEND_DEL_PAGES_SHIFT: u16 = 8;
pub const SIFT_PEND_DEL_PAGES_MASK: u16 = 0xFF00;

pub const SIFT_PD_TID_MASK: u64 = SIFT_BOUND_TID_MAX;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;
pub const SIFT_PD_TID_RUN: u64 = 1u64 << 61;

pub const SIFT_PEND_DEL_HDR_SIZE: usize = 32;
pub const SIFT_PEND_DEL_REC_SIZE: usize = 16;
pub const SIFT_PEND_DEL_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PEND_DEL_HDR_SIZE) / SIFT_PEND_DEL_REC_SIZE; // 507
pub const SIFT_XL_PD_APPEND_SIZE: usize = 40;
const PD_MAX_RECS: usize = (u16::MAX - 1) as usize;

#[inline]
pub const fn pd_chain_pages(flags: u16) -> u16 {
    let p = (flags & SIFT_PEND_DEL_PAGES_MASK) >> SIFT_PEND_DEL_PAGES_SHIFT;
    if p == 0 { 1 } else { p }
}

#[inline]
pub const fn pd_set_chain_pages(flags: u16, pages: u16) -> u16 {
    let clamped = if pages > 255 { 255 } else { pages };
    (flags & !SIFT_PEND_DEL_PAGES_MASK) | (clamped << SIFT_PEND_DEL_PAGES_SHIFT)
}

/// Wire 16-byte `SiftPendDelRec`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

impl PendDelRec {
    #[inline]
    pub const fn plain(tid: u64, xmax: u32, cmax: u32) -> Self {
        Self {
            tid: tid & SIFT_PD_TID_MASK,
            xmax,
            cmax,
        }
    }

    /// Creates the two-record adjacent UPDATE pair `{old | UPDATED, xmax, cmax}` and
    /// `{new | SUCC, 0, 0}`.
    #[inline]
    pub const fn update_pair(old_tid: u64, new_tid: u64, xmax: u32, cmax: u32) -> [Self; 2] {
        [
            Self {
                tid: (old_tid & SIFT_PD_TID_MASK) | SIFT_PD_TID_UPDATED,
                xmax,
                cmax,
            },
            Self {
                tid: (new_tid & SIFT_PD_TID_MASK) | SIFT_PD_TID_SUCC,
                xmax: INVALID_XID,
                cmax: 0,
            },
        ]
    }

    #[inline]
    pub const fn is_succ(self) -> bool {
        (self.tid & SIFT_PD_TID_SUCC) != 0
    }

    #[inline]
    pub const fn is_updated(self) -> bool {
        (self.tid & SIFT_PD_TID_UPDATED) != 0
    }

    #[inline]
    pub const fn is_run(self) -> bool {
        (self.tid & SIFT_PD_TID_RUN) != 0
    }

    #[inline]
    pub const fn raw_tid(self) -> u64 {
        self.tid & SIFT_PD_TID_MASK
    }

    pub fn encode(self, dst: &mut [u8]) {
        put_u64(dst, 0, self.tid);
        put_u32(dst, 8, self.xmax);
        put_u32(dst, 12, self.cmax);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        Ok(Self {
            tid: read_u64(buf, 0)?,
            xmax: read_u32(buf, 8)?,
            cmax: read_u32(buf, 12)?,
        })
    }
}

/// Wire 32-byte `SiftPendDelPageData` header.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PendDelPageHeader {
    pub magic: u32,
    pub flags: u16,
    pub nrecs: u16,
    pub crc32c: u32,
    pub link_blk: u32, // `prev_blk` when `REV` is set, else `next_blk`
    pub min_xid: u64,
    pub max_xid: u64,
}

impl PendDelPageHeader {
    pub fn encode(&self, dst: &mut [u8]) {
        put_u32(dst, 0, self.magic);
        put_u16(dst, 4, self.flags);
        put_u16(dst, 6, self.nrecs);
        put_u32(dst, 8, self.crc32c);
        put_u32(dst, 12, self.link_blk);
        put_u64(dst, 16, self.min_xid);
        put_u64(dst, 24, self.max_xid);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        let Some((b, _)) = buf.split_at_checked(SIFT_PEND_DEL_HDR_SIZE) else {
            return Err(SiftError::corrupt_index(
                "sift pend_del: page header truncated",
            ));
        };
        Ok(Self {
            magic: u32_at(b, 0),
            flags: u16_at(b, 4),
            nrecs: u16_at(b, 6),
            crc32c: u32_at(b, 8),
            link_blk: u32_at(b, 12),
            min_xid: u64_at(b, 16),
            max_xid: u64_at(b, 24),
        })
    }
}

/// Wire 40-byte custom-RMGR record `SiftXlPdAppend`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct XlPdAppend {
    pub generation: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub prev_blk: u32,
    pub part_id: u32,
    pub take: u16,
    pub held: u16,
    pub add_flags: u16,
    pub is_new: u16,
}

impl XlPdAppend {
    pub fn encode(&self) -> [u8; SIFT_XL_PD_APPEND_SIZE] {
        let mut buf = [0u8; SIFT_XL_PD_APPEND_SIZE];
        put_u64(&mut buf, 0, self.generation);
        put_u64(&mut buf, 8, self.min_xid);
        put_u64(&mut buf, 16, self.max_xid);
        put_u32(&mut buf, 24, self.prev_blk);
        put_u32(&mut buf, 28, self.part_id);
        put_u16(&mut buf, 32, self.take);
        put_u16(&mut buf, 34, self.held);
        put_u16(&mut buf, 36, self.add_flags);
        put_u16(&mut buf, 38, self.is_new);
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_XL_PD_APPEND_SIZE {
            return Err(SiftError::corrupt_data(
                "sift pend_del: truncated XlPdAppend",
            ));
        }
        Ok(Self {
            generation: u64_at(buf, 0),
            min_xid: u64_at(buf, 8),
            max_xid: u64_at(buf, 16),
            prev_blk: u32_at(buf, 24),
            part_id: u32_at(buf, 28),
            take: u16_at(buf, 32),
            held: u16_at(buf, 34),
            add_flags: u16_at(buf, 36),
            is_new: u16_at(buf, 38),
        })
    }
}

fn is_pair(recs: &[PendDelRec]) -> bool {
    recs.len() > 1 && recs[0].is_updated() && recs[1].is_succ()
}

fn run_pairs(recs: &[PendDelRec], max_pairs: usize) -> usize {
    let mut k = 1usize;
    while k < max_pairs && is_pair(&recs[2 * k..]) {
        let a = recs[2 * k];
        let b = recs[2 * k + 1];
        if a.xmax == recs[0].xmax
            && a.cmax == recs[0].cmax
            && a.tid == recs[0].tid.wrapping_add(k as u64)
            && b.tid == recs[1].tid.wrapping_add(k as u64)
        {
            k += 1;
        } else {
            break;
        }
    }
    k
}

/// Encodes a prefix of `recs` that fits `room` physical slots and `PD_MAX_RECS - have`
/// logical records, collapsing contiguous UPDATE pairs into `SIFT_PD_TID_RUN` runs
/// (`sift_pd_encode`). Returns `(logical_consumed, encoded_records)`.
pub fn pd_encode(recs: &[PendDelRec], room: usize, have: usize) -> (usize, Vec<PendDelRec>) {
    let mut out = Vec::new();
    let mut done = 0usize;
    while done < recs.len() && out.len() < room {
        let pair = is_pair(&recs[done..]);
        let max_pairs = PD_MAX_RECS.saturating_sub(have + done) / 2;
        let pairs = if pair {
            run_pairs(&recs[done..], max_pairs)
        } else {
            0
        };
        let width = if pair { 2 } else { 1 };
        let logical = (2 * pairs).max(1);
        if out.len() + width > room || have + done + logical > PD_MAX_RECS {
            break;
        }
        let mut r0 = recs[done];
        if pair {
            let mut r1 = recs[done + 1];
            if pairs > 1 {
                r0.tid |= SIFT_PD_TID_RUN;
                r1.xmax = pairs as u32;
            }
            out.push(r0);
            out.push(r1);
        } else {
            out.push(r0);
        }
        done += logical;
    }
    (done, out)
}

/// Expands run-encoded `PendDelRec`s from a page back into plain/update records (`pd_decode`).
pub fn pd_decode(
    held: &[PendDelRec],
    expected_logical: usize,
) -> Result<Vec<PendDelRec>, SiftError> {
    let mut out = Vec::with_capacity(expected_logical);
    let mut i = 0usize;
    while i < held.len() {
        let r = held[i];
        if !r.is_run() {
            if out.len() >= expected_logical {
                return Err(corrupt("pending delete page exceeds nrecs"));
            }
            out.push(r);
            i += 1;
            continue;
        }
        if i + 1 >= held.len() {
            return Err(corrupt("pending delete RUN record missing successor half"));
        }
        let succ = held[i + 1];
        let count = succ.xmax as usize;
        if count == 0 || count > (expected_logical - out.len()) / 2 {
            return Err(corrupt("pending delete RUN count overflows nrecs"));
        }
        let base_old = r.tid & !SIFT_PD_TID_RUN;
        for k in 0..count {
            out.push(PendDelRec {
                tid: base_old.wrapping_add(k as u64),
                xmax: r.xmax,
                cmax: r.cmax,
            });
            out.push(PendDelRec {
                tid: succ.tid.wrapping_add(k as u64),
                xmax: INVALID_XID,
                cmax: 0,
            });
        }
        i += 2;
    }
    if out.len() != expected_logical {
        return Err(corrupt("pending delete decoded count mismatches nrecs"));
    }
    Ok(out)
}

/// Applies `rec` + `enc` onto an 8 KiB `SIFT_PT_PEND_DEL` page and seals its CRC32C
/// (`sift_pd_apply`).
pub fn pd_apply_page(
    page: &mut [u8; BLCKSZ],
    rec: &XlPdAppend,
    enc: &[PendDelRec],
) -> Result<(), SiftError> {
    if rec.held as usize != enc.len() {
        return Err(SiftError::InvalidParam {
            msg: "XlPdAppend.held mismatches encoded slice length".to_owned(),
        });
    }
    let mut pw = if rec.is_new != 0 {
        let mut w = PageWriter::init(page, SiftPageType::PendDel, rec.generation, rec.part_id);
        let hdr = PendDelPageHeader {
            magic: SIFT_PEND_DEL_MAGIC,
            flags: rec.add_flags,
            nrecs: 0,
            crc32c: 0,
            link_blk: rec.prev_blk,
            min_xid: INVALID_FULL_XID,
            max_xid: INVALID_FULL_XID,
        };
        let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
        hdr.encode(&mut hbuf);
        w.write_payload_at(0, &hbuf)?;
        w
    } else {
        PageWriter::from_existing(page)?
    };

    let used = usize::from(pw.header().pd_lower) - sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
    if used < SIFT_PEND_DEL_HDR_SIZE {
        return Err(corrupt("pending delete page used < header size"));
    }
    let have = (used - SIFT_PEND_DEL_HDR_SIZE) / SIFT_PEND_DEL_REC_SIZE;
    if have + enc.len() > SIFT_PEND_DEL_CAP {
        return Err(SiftError::Invariant {
            msg: format!("pend_del append {} overflows page (have {have})", enc.len()),
        });
    }
    let mut hdr = PendDelPageHeader::decode(&pw.as_bytes()[24..24 + SIFT_PEND_DEL_HDR_SIZE])?;
    let mut rbuf = vec![0u8; enc.len() * SIFT_PEND_DEL_REC_SIZE];
    for (i, &r) in enc.iter().enumerate() {
        r.encode(&mut rbuf[i * SIFT_PEND_DEL_REC_SIZE..(i + 1) * SIFT_PEND_DEL_REC_SIZE]);
    }
    if !rbuf.is_empty() {
        pw.write_payload_at(
            SIFT_PEND_DEL_HDR_SIZE + have * SIFT_PEND_DEL_REC_SIZE,
            &rbuf,
        )?;
    }
    hdr.nrecs = hdr
        .nrecs
        .checked_add(rec.take)
        .ok_or_else(|| corrupt("pend_del nrecs overflow"))?;
    hdr.flags |= rec.add_flags;
    if fxid_is_valid(rec.min_xid) && (!fxid_is_valid(hdr.min_xid) || rec.min_xid < hdr.min_xid) {
        hdr.min_xid = rec.min_xid;
    }
    if fxid_is_valid(rec.max_xid) && (!fxid_is_valid(hdr.max_xid) || rec.max_xid > hdr.max_xid) {
        hdr.max_xid = rec.max_xid;
    }
    let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)?;
    pw.seal()?;
    Ok(())
}

/// Validates and decodes one `SIFT_PT_PEND_DEL` page (`sift_pd_lock_page` + `pd_decode`).
pub fn pd_read_page(
    page: &[u8; BLCKSZ],
    part_id: u32,
) -> Result<(PendDelPageHeader, Vec<PendDelRec>), SiftError> {
    let pr = PageReader::open(page)?;
    pr.expect(SiftPageType::PendDel, 0, part_id)?;
    let pay = pr.payload();
    if pay.len() < SIFT_PEND_DEL_HDR_SIZE {
        return Err(corrupt("pending delete page truncated"));
    }
    let hdr = PendDelPageHeader::decode(pay)?;
    if hdr.magic != SIFT_PEND_DEL_MAGIC {
        return Err(corrupt("pending delete page bad magic"));
    }
    // Shard-dir pending delete pages use open WAL writes without sealing CRC until sealed.
    if (hdr.flags & SIFT_PEND_DEL_SHARD_DIR) == 0 || (hdr.flags & SIFT_PEND_DEL_SEALED) != 0 {
        pr.verify_sum()?;
    }
    let rem = pay.len() - SIFT_PEND_DEL_HDR_SIZE;
    if !rem.is_multiple_of(SIFT_PEND_DEL_REC_SIZE) {
        return Err(corrupt("pending delete page misaligned record area"));
    }
    let held_n = rem / SIFT_PEND_DEL_REC_SIZE;
    if held_n > SIFT_PEND_DEL_CAP || held_n > usize::from(hdr.nrecs) {
        return Err(corrupt("pending delete held count exceeds cap or nrecs"));
    }
    let mut held = Vec::with_capacity(held_n);
    for i in 0..held_n {
        let off = SIFT_PEND_DEL_HDR_SIZE + i * SIFT_PEND_DEL_REC_SIZE;
        held.push(PendDelRec::decode(&pay[off..off + SIFT_PEND_DEL_REC_SIZE])?);
    }
    let recs = pd_decode(&held, usize::from(hdr.nrecs))?;
    Ok((hdr, recs))
}

/// Computes `min_xid`, `max_xid`, and `SIFT_PEND_DEL_PLAIN` for a record slice.
pub fn pd_range_meta<O: XidOracle + ?Sized>(recs: &[PendDelRec], rec: &mut XlPdAppend, oracle: &O) {
    rec.min_xid = INVALID_FULL_XID;
    rec.max_xid = INVALID_FULL_XID;
    for &r in recs {
        if r.is_succ() {
            continue;
        }
        if !r.is_updated() {
            rec.add_flags |= SIFT_PEND_DEL_PLAIN;
        }
        if xid_is_normal(r.xmax) {
            let fx = oracle.full_xid(r.xmax);
            if !fxid_is_valid(rec.min_xid) || fx < rec.min_xid {
                rec.min_xid = fx;
            }
            if !fxid_is_valid(rec.max_xid) || fx > rec.max_xid {
                rec.max_xid = fx;
            }
        }
    }
}

/// Writes `recs` into new reverse-linked `SIFT_PT_PEND_DEL` pages using `alloc_page`
/// and `XlogGuard`, returning `(new_head, allocated_blocks)`.
pub fn pd_write_chain<H, F, O>(
    host: &H,
    rel: RelHandle,
    part_id: u32,
    mut head: u32,
    base_flags: u16,
    recs: &[PendDelRec],
    oracle: &O,
    mut alloc_page: F,
) -> Result<(u32, Vec<BlockNo>), SiftError>
where
    H: Host,
    F: FnMut() -> Result<(BlockNo, u64), SiftError>,
    O: XidOracle + ?Sized,
{
    let mut created = Vec::new();
    let mut done = 0usize;
    let mut chain_pages = 0u16;
    while done < recs.len() {
        let mut tx = XlogGuard::start(host, rel)?;
        let mut pages_in_tx = 0usize;
        while pages_in_tx < sift_host::MAX_GENERIC_XLOG_PAGES && done < recs.len() {
            let (take, enc) = pd_encode(&recs[done..], SIFT_PEND_DEL_CAP, 0);
            if take == 0 {
                break;
            }
            let (blk, page_gen) = alloc_page()?;
            chain_pages = chain_pages.saturating_add(1);
            let mut xl = XlPdAppend {
                generation: page_gen,
                min_xid: INVALID_FULL_XID,
                max_xid: INVALID_FULL_XID,
                prev_blk: head,
                part_id,
                take: take as u16,
                held: enc.len() as u16,
                add_flags: pd_set_chain_pages(SIFT_PEND_DEL_REV | base_flags, chain_pages),
                is_new: 1,
            };
            pd_range_meta(&recs[done..done + take], &mut xl, oracle);
            let slot = tx.register_full(blk)?;
            pd_apply_page(tx.page_mut(slot), &xl, &enc)?;
            head = blk.as_u32();
            created.push(blk);
            done += take;
            pages_in_tx += 1;
        }
        let _ = tx.commit(&SiftPageValidator)?;
    }
    Ok((head, created))
}

/// Result of reading a pending-delete chain: `(records, visited_blocks, optional_settled_stop)`.
pub type PendDelChainRead = (Vec<PendDelRec>, Vec<BlockNo>, Option<u32>);

/// Reads all records from a pending-delete chain (oldest-first) starting at `head`.
/// If `stop_at_settled` is true, stops before any `SIFT_PEND_DEL_SETTLED` page and returns
/// that settled block in `.2`.
pub fn pd_read_chain<H: Host>(
    host: &H,
    rel: RelHandle,
    part_id: u32,
    head: u32,
    stop_at_settled: bool,
) -> Result<PendDelChainRead, SiftError> {
    let mut chunks: Vec<Vec<PendDelRec>> = Vec::new();
    let mut blks: Vec<BlockNo> = Vec::new();
    let mut settled_blk = None;
    let mut rev = false;
    let mut cur = head;
    let mut page = [0u8; BLCKSZ];
    let mut steps = 0usize;

    while cur != INVALID_BLOCK_NO {
        steps += 1;
        if steps > 65_536 {
            return Err(corrupt("pending delete chain loops"));
        }
        host.read_page(rel, cur, &mut page)?;
        let (hdr, recs) = pd_read_page(&page, part_id)?;
        if stop_at_settled && (hdr.flags & SIFT_PEND_DEL_SETTLED) != 0 {
            settled_blk = Some(cur);
            break;
        }
        if blks.is_empty() {
            rev = (hdr.flags & SIFT_PEND_DEL_REV) != 0;
        }
        blks.push(BlockNo::new(cur));
        chunks.push(recs);
        cur = hdr.link_blk;
    }

    if rev {
        chunks.reverse();
        blks.reverse();
    }
    let out: Vec<PendDelRec> = chunks.into_iter().flatten().collect();
    Ok((out, blks, settled_blk))
}

/// Unpairs pending-delete records for folding into `DV20` (`sift_pend_del_unpair`).
///
/// Strips `SUCC` entries and flag bits to produce plain deletes, while preserving any
/// UPDATE pairs whose deleter is not yet past `removable_horizon` in `keep`.
pub fn pd_unpair<O: XidOracle + ?Sized>(
    recs: &[PendDelRec],
    removable_horizon: u64,
    oracle: &O,
) -> (Vec<PendDelRec>, Vec<PendDelRec>) {
    let mut plain = Vec::with_capacity(recs.len());
    let mut keep = Vec::new();
    let mut i = 0usize;
    while i < recs.len() {
        let r = recs[i];
        if r.is_succ() {
            i += 1;
            continue;
        }
        if r.is_updated()
            && i + 1 < recs.len()
            && recs[i + 1].is_succ()
            && xid_is_normal(r.xmax)
            && oracle.full_xid(r.xmax) >= removable_horizon
        {
            keep.push(r);
            keep.push(recs[i + 1]);
        }
        plain.push(PendDelRec {
            tid: r.raw_tid(),
            xmax: r.xmax,
            cmax: r.cmax,
        });
        i += 1;
    }
    (plain, keep)
}

/// Fast hash + block-Bloom set of pending-deleted TIDs (`SiftPendDelIndex`).
#[derive(Clone, Debug)]
pub struct PendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub count: usize,
    mask: usize,
    htab: Vec<u64>,
    parent: Option<Box<PendDelIndex>>,
}

impl PendDelIndex {
    pub fn build(tids: &[u64]) -> Self {
        let slots = (tids.len().saturating_mul(2)).max(16).next_power_of_two();
        let mask = slots - 1;
        let mut htab = vec![0u64; slots];
        let mut tid_min = u64::MAX;
        let mut tid_max = 0u64;
        let mut blk_bloom = 0u64;
        for &tid in tids {
            if tid == 0 {
                continue;
            }
            tid_min = tid_min.min(tid);
            tid_max = tid_max.max(tid);
            blk_bloom |= tid_block_bit(tid);
            let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize) & mask;
            while htab[slot] != 0 && htab[slot] != tid {
                slot = (slot + 1) & mask;
            }
            htab[slot] = tid;
        }
        Self {
            tid_min,
            tid_max,
            blk_bloom,
            count: tids.len(),
            mask,
            htab,
            parent: None,
        }
    }

    /// Chains a disk pending-delete set atop a transaction-local `parent` set.
    pub fn chain(disk: &[u64], parent: Option<PendDelIndex>) -> Option<Self> {
        if disk.is_empty() {
            return parent;
        }
        let mut idx = Self::build(disk);
        if let Some(p) = parent {
            idx.tid_min = idx.tid_min.min(p.tid_min);
            idx.tid_max = idx.tid_max.max(p.tid_max);
            idx.blk_bloom |= p.blk_bloom;
            idx.parent = Some(Box::new(p));
        }
        Some(idx)
    }

    /// O(1) granule pruning test (`sift_pdel_idx_may_hit_granule`).
    #[inline]
    pub const fn may_hit_granule(
        &self,
        gran_tid_min: u64,
        gran_tid_max: u64,
        gran_bloom: u64,
    ) -> bool {
        gran_tid_max >= self.tid_min
            && gran_tid_min <= self.tid_max
            && (gran_bloom & self.blk_bloom) != 0
    }

    /// Exact membership check across this index and any chained parent (`sift_pdel_idx_has`).
    pub fn contains(&self, tid: u64) -> bool {
        let mut cur = Some(self);
        while let Some(px) = cur {
            if !px.htab.is_empty() && tid != 0 {
                let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize) & px.mask;
                while px.htab[slot] != 0 {
                    if px.htab[slot] == tid {
                        return true;
                    }
                    slot = (slot + 1) & px.mask;
                }
            }
            cur = px.parent.as_deref();
        }
        false
    }
}

/// Filters `recs` to raw TIDs whose deletion is visible to `snap`.
pub fn visible_pending_tids<O: XidOracle + ?Sized>(
    recs: &[PendDelRec],
    snap: &MvccSnapshot,
    oracle: &O,
) -> Vec<u64> {
    let mut out = Vec::new();
    for &r in recs {
        if r.is_succ() {
            continue;
        }
        if snap.sees_xid(r.xmax, r.cmax, oracle) {
            out.push(r.raw_tid());
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_index(format!("sift pend_del: {msg}"))
}
