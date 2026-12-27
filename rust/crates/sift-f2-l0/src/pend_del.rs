//! Pending Deletes (`PDEL`) page log, update-pair run encoding, and O(1) `PendDelIndex`
//! with 100% Format 2.0–2.5 wire parity matching `src/col/f2/del/pend*.{h,c}`.

use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::wire::{
    INVALID_BLOCK_NO, INVALID_XID, SIFT_BOUND_TID_MAX, put_u32, put_u64, read_u32, read_u64,
};

pub(crate) const SIFT_PEND_DEL_MAGIC: u32 = 0x5044_454C; // "PDEL"
pub(crate) const SIFT_PEND_DEL_SEALED: u16 = 1 << 0;
pub(crate) const SIFT_PEND_DEL_SHARD_DIR: u16 = 1 << 1;
pub(crate) const SIFT_PEND_DEL_REV: u16 = 1 << 2;
pub(crate) const SIFT_PEND_DEL_SETTLED: u16 = 1 << 3;
pub(crate) const SIFT_PEND_DEL_PLAIN: u16 = 1 << 4;
pub const SIFT_PEND_DEL_FOLD_PAGES: usize = 4;
pub(crate) const SIFT_PEND_DEL_PAGES_SHIFT: u16 = 8;
pub(crate) const SIFT_PEND_DEL_PAGES_MASK: u16 = 0xFF00;

pub const SIFT_PD_TID_MASK: u64 = SIFT_BOUND_TID_MAX;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;
pub(crate) const SIFT_PD_TID_RUN: u64 = 1u64 << 61;

pub(crate) const SIFT_PEND_DEL_HDR_SIZE: usize = 32;
pub(crate) const SIFT_PEND_DEL_REC_SIZE: usize = 16;
pub(crate) const SIFT_PEND_DEL_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PEND_DEL_HDR_SIZE) / SIFT_PEND_DEL_REC_SIZE; // 507

#[inline]
pub(crate) const fn pd_set_chain_pages(flags: u16, pages: u16) -> u16 {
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
    pub(crate) const fn is_succ(self) -> bool {
        (self.tid & SIFT_PD_TID_SUCC) != 0
    }

    #[inline]
    pub(crate) const fn is_run(self) -> bool {
        (self.tid & SIFT_PD_TID_RUN) != 0
    }

    #[inline]
    pub(crate) const fn raw_tid(self) -> u64 {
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
pub(crate) struct PendDelPageHeader {
    pub magic: u32,
    pub flags: u16,
    pub nrecs: u16,
    pub crc32c: u32,
    pub link_blk: u32, // `prev_blk` when `REV` is set, else `next_blk`
    pub min_xid: u64,
    pub max_xid: u64,
}

impl PendDelPageHeader {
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

/// Expands run-encoded `PendDelRec`s from a page back into plain/update records (`pd_decode`).
pub(crate) fn pd_decode(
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

/// Validates and decodes one `SIFT_PT_PEND_DEL` page (`sift_pd_lock_page` + `pd_decode`).
pub(crate) fn pd_read_page(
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

/// Result of reading a pending-delete chain: `(records, visited_blocks, optional_settled_stop)`.
pub(crate) type PendDelChainRead = (Vec<PendDelRec>, Vec<BlockNo>, Option<u32>);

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

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_index(format!("sift pend_del: {msg}"))
}
