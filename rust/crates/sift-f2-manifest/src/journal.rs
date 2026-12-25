//! Connected-index `KeyJournal` (`SIFT_PT_KEYJRNL = 46`, `"KJRN"` v1 & v2)
//! header page + 16-slot ring buffer pages, append/spill/evict, dirty-key lookup,
//! trim, and structural verification.
//!
//! Mirrors `src/col/f2/journal*.{h,c}`.

use core::mem::{offset_of, size_of};
use std::collections::BTreeSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_CRC_OFF, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_host::{
    BlockNo, BlockOwnerKind, CommitProof, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard,
    check_interrupts,
};

use crate::io::{ChainWriter, read_checked_page, read_checked_page_exact, write_sealed_page};
use crate::le;
use crate::meta::MetaPage;

// ---------------------------------------------------------------------------
// Wire constants & ABI assertions (`src/col/f2/journal.h`)
// ---------------------------------------------------------------------------

pub const SIFT_KJ_MAGIC: u32 = 0x4B4A_524E; // "KJRN"
pub const SIFT_KJ_VERSION_LEGACY: u16 = 1;
pub const SIFT_KJ_VERSION_V2: u16 = 2;
pub const SIFT_KJ_VER_MASK: u16 = 0x3FFF;
pub const SIFT_KJ_SUMMARY: u16 = 0x4000;
pub const SIFT_KJ_CLEAN: u16 = 0x8000;
pub const SIFT_KJ_SLOTS: usize = 16;
pub const SIFT_KJ_HDR_EMPTY: u32 = 1;

pub const SIFT_KJ_OP_UPDATE: u8 = 2;

pub const SIFT_KJ_DOM_ENTITY: u8 = 1;

pub const SIFT_KJ_FL_BEFORE: u16 = 1;
pub const SIFT_KJ_FL_AFTER: u16 = 2;

pub const SIFT_KJ_HEADER_SIZE: usize = 104;
pub const SIFT_KJ_PAGE_HDR_SIZE: usize = 24;
pub const SIFT_KJ_REC_SIZE: usize = 16;
pub const SIFT_KJ_SUMMARY_SIZE: usize = 16;
pub const SIFT_KJ_EDIT_SIZE: usize = 32;

pub const SIFT_KJ_LEGACY_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_KJ_PAGE_HDR_SIZE) / SIFT_KJ_REC_SIZE;
pub const SIFT_KJ_CAP: usize = SIFT_KJ_LEGACY_CAP - 1;
pub const SIFT_KJ_V2_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_KJ_PAGE_HDR_SIZE - SIFT_KJ_SUMMARY_SIZE) / SIFT_KJ_EDIT_SIZE;

// ---------------------------------------------------------------------------
// Wire structs
// ---------------------------------------------------------------------------

/// 104-byte `KJRN` header page payload (`SiftKeyJrnlHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftKeyJrnlHeader {
    pub magic: u32,
    pub version: u16,
    pub nslots: u16,
    pub crc32c: u32,
    pub flags: u32,
    pub trim: u32,
    pub witness: [u32; 2],
    pub baseline_xid: u32,
    pub lineage: u64,
    pub slot_blk: [u32; SIFT_KJ_SLOTS],
}

impl Default for SiftKeyJrnlHeader {
    fn default() -> Self {
        Self {
            magic: SIFT_KJ_MAGIC,
            version: SIFT_KJ_VERSION_V2,
            nslots: SIFT_KJ_SLOTS as u16,
            crc32c: 0,
            flags: SIFT_KJ_HDR_EMPTY,
            trim: 3,
            witness: [0; 2],
            baseline_xid: 3,
            lineage: 1,
            slot_blk: [BlockNo::INVALID.as_u32(); SIFT_KJ_SLOTS],
        }
    }
}

le::impl_wire_codec!(SiftKeyJrnlHeader, SIFT_KJ_HEADER_SIZE, {
    magic,
    version,
    nslots,
    crc32c,
    flags,
    trim,
    witness,
    baseline_xid,
    lineage,
    slot_blk,
});

/// 16-byte `KJRN` v1 record (`SiftKeyJrnlRec`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyJrnlRec {
    pub key: i64,
    pub xid: u32,
    pub kind: u32,
}

impl SiftKeyJrnlRec {
    pub fn decode(bytes: &[u8]) -> Self {
        Self {
            key: le::i64_at(bytes, 0),
            xid: le::u32_at(bytes, 8),
            kind: le::u32_at(bytes, 12),
        }
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i64_at(dst, 0, self.key);
        le::put_u32_at(dst, 8, self.xid);
        le::put_u32_at(dst, 12, self.kind);
    }
}

/// 32-byte `KJRN` v2 LookupEdit record (`SiftKeyJrnlEdit`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyJrnlEdit {
    pub xid: u32,
    pub flags: u16,
    pub operation: u8,
    pub domain: u8,
    pub spec: u64,
    pub before_key: i64,
    pub after_key: i64,
}

impl SiftKeyJrnlEdit {
    pub fn decode(bytes: &[u8]) -> Self {
        Self {
            xid: le::u32_at(bytes, 0),
            flags: le::u16_at(bytes, 4),
            operation: bytes[6],
            domain: bytes[7],
            spec: le::u64_at(bytes, 8),
            before_key: le::i64_at(bytes, 16),
            after_key: le::i64_at(bytes, 24),
        }
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.xid);
        le::put_u16_at(dst, 4, self.flags);
        dst[6] = self.operation;
        dst[7] = self.domain;
        le::put_u64_at(dst, 8, self.spec);
        le::put_i64_at(dst, 16, self.before_key);
        le::put_i64_at(dst, 24, self.after_key);
    }
}

/// 16-byte trailing slot summary (`SiftKeyJrnlSummary`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyJrnlSummary {
    pub min_xid: u32,
    pub max_xid: u32,
    pub attrs: u64,
}

impl SiftKeyJrnlSummary {
    pub fn decode(bytes: &[u8]) -> Self {
        Self {
            min_xid: le::u32_at(bytes, 0),
            max_xid: le::u32_at(bytes, 4),
            attrs: le::u64_at(bytes, 8),
        }
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.min_xid);
        le::put_u32_at(dst, 4, self.max_xid);
        le::put_u64_at(dst, 8, self.attrs);
    }
}

/// 24-byte `KJRN` record slot page header (`SiftKeyJrnlPage` prefix).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyJrnlPageHdr {
    pub magic: u32,
    pub version: u16,
    pub nrec: u16,
    pub crc32c: u32,
    pub trim: u32,
    pub lineage: u64,
}

le::impl_wire_codec!(infallible_encode SiftKeyJrnlPageHdr, SIFT_KJ_PAGE_HDR_SIZE, {
    magic,
    version,
    nrec,
    crc32c,
    trim,
    lineage,
});

const _: () = assert!(size_of::<SiftKeyJrnlHeader>() == SIFT_KJ_HEADER_SIZE);
const _: () = assert!(offset_of!(SiftKeyJrnlHeader, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(size_of::<SiftKeyJrnlPageHdr>() == SIFT_KJ_PAGE_HDR_SIZE);
const _: () = assert!(offset_of!(SiftKeyJrnlPageHdr, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(size_of::<SiftKeyJrnlRec>() == SIFT_KJ_REC_SIZE);
const _: () = assert!(size_of::<SiftKeyJrnlSummary>() == SIFT_KJ_REC_SIZE);
const _: () = assert!(size_of::<SiftKeyJrnlEdit>() == SIFT_KJ_EDIT_SIZE);

/// Decoded contents of one `KJRN` slot page (either v1 records or v2 edits).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyJrnlSlotEntries {
    V1(Vec<SiftKeyJrnlRec>),
    V2(Vec<SiftKeyJrnlEdit>),
}

/// Decoded `KJRN` slot page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedKeyJrnlSlot {
    pub hdr: SiftKeyJrnlPageHdr,
    pub entries: KeyJrnlSlotEntries,
    pub summary: Option<SiftKeyJrnlSummary>,
}

/// Modulo-2^32 PostgreSQL TransactionId precedes (`a < b`).
#[inline]
pub const fn txid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

// ---------------------------------------------------------------------------
// Page codecs & operations
// ---------------------------------------------------------------------------

/// Formats the `KJRN` header page into `img`.
pub fn format_journal_header_page(
    img: &mut [u8; BLCKSZ],
    hdr: &SiftKeyJrnlHeader,
    full_init: bool,
) -> Result<(), SiftError> {
    write_sealed_page(
        img,
        SiftPageType::KeyJrnl,
        hdr.lineage,
        0,
        SIFT_KJ_HEADER_SIZE,
        full_init,
        |area| hdr.encode(&mut area[..SIFT_KJ_HEADER_SIZE]),
    )
}

/// Formats one `KJRN` slot page (v1 or v2) into `img`.
pub fn format_journal_slot_page(
    img: &mut [u8; BLCKSZ],
    hdr: &SiftKeyJrnlPageHdr,
    entries: &KeyJrnlSlotEntries,
    summary: Option<SiftKeyJrnlSummary>,
    full_init: bool,
) -> Result<(), SiftError> {
    let (nrec, body_len, base_ver) = match entries {
        KeyJrnlSlotEntries::V1(recs) => {
            if recs.len() > SIFT_KJ_CAP {
                return Err(SiftError::InvalidParam {
                    msg: format!("KJRN v1 slot count {} > cap {SIFT_KJ_CAP}", recs.len()),
                });
            }
            (
                recs.len(),
                recs.len() * SIFT_KJ_REC_SIZE,
                SIFT_KJ_VERSION_LEGACY,
            )
        }
        KeyJrnlSlotEntries::V2(edits) => {
            if edits.len() > SIFT_KJ_V2_CAP {
                return Err(SiftError::InvalidParam {
                    msg: format!("KJRN v2 slot count {} > cap {SIFT_KJ_V2_CAP}", edits.len()),
                });
            }
            (
                edits.len(),
                edits.len() * SIFT_KJ_EDIT_SIZE,
                SIFT_KJ_VERSION_V2,
            )
        }
    };
    let mut h = *hdr;
    h.magic = SIFT_KJ_MAGIC;
    h.nrec = nrec as u16;
    h.version = (h.version & !SIFT_KJ_VER_MASK) | base_ver;
    if summary.is_some() {
        h.version |= SIFT_KJ_SUMMARY;
    } else {
        h.version &= !SIFT_KJ_SUMMARY;
    }
    let used = SIFT_KJ_PAGE_HDR_SIZE
        + body_len
        + if summary.is_some() {
            SIFT_KJ_SUMMARY_SIZE
        } else {
            0
        };

    write_sealed_page(
        img,
        SiftPageType::KeyJrnl,
        h.lineage,
        0,
        used,
        full_init,
        |area| {
            h.encode(&mut area[..SIFT_KJ_PAGE_HDR_SIZE]);
            let mut off = SIFT_KJ_PAGE_HDR_SIZE;
            match entries {
                KeyJrnlSlotEntries::V1(recs) => {
                    for r in recs {
                        r.encode(&mut area[off..off + SIFT_KJ_REC_SIZE]);
                        off += SIFT_KJ_REC_SIZE;
                    }
                }
                KeyJrnlSlotEntries::V2(edits) => {
                    for e in edits {
                        e.encode(&mut area[off..off + SIFT_KJ_EDIT_SIZE]);
                        off += SIFT_KJ_EDIT_SIZE;
                    }
                }
            }
            if let Some(s) = summary {
                s.encode(&mut area[off..off + SIFT_KJ_SUMMARY_SIZE]);
            }
            Ok(())
        },
    )
}

/// Reads and validates the `KJRN` header page at `jrnl_blk`.
pub fn read_journal_header<H: Host>(
    host: &H,
    rel: RelHandle,
    jrnl_blk: BlockNo,
) -> Result<SiftKeyJrnlHeader, SiftError> {
    let page = read_checked_page_exact(
        host,
        rel,
        jrnl_blk,
        SiftPageType::KeyJrnl,
        SIFT_KJ_MAGIC,
        0,
        0,
        SIFT_KJ_HEADER_SIZE,
        "KeyJournal header",
    )?;
    let reader = PageReader::open(&page)?;
    let hdr = SiftKeyJrnlHeader::decode(reader.payload())?;
    let ver = hdr.version & SIFT_KJ_VER_MASK;
    if hdr.magic != SIFT_KJ_MAGIC
        || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2)
        || usize::from(hdr.nslots) != SIFT_KJ_SLOTS
        || hdr.lineage == 0
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: invalid KeyJournal header.", jrnl_blk.as_u32()),
            detail: String::new(),
        });
    }
    Ok(hdr)
}

/// Reads and validates one `KJRN` slot page against `expected_lineage`.
pub fn read_journal_slot<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    expected_lineage: u64,
) -> Result<DecodedKeyJrnlSlot, SiftError> {
    let page = read_checked_page(
        host,
        rel,
        blk,
        SiftPageType::KeyJrnl,
        SIFT_KJ_MAGIC,
        expected_lineage,
        0,
    )?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let hdr = SiftKeyJrnlPageHdr::decode(payload)?;
    let ver = hdr.version & SIFT_KJ_VER_MASK;
    let has_summary = (hdr.version & SIFT_KJ_SUMMARY) != 0;
    let n = usize::from(hdr.nrec);
    if hdr.magic != SIFT_KJ_MAGIC || hdr.lineage != expected_lineage {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: KeyJournal slot header mismatch.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let (entry_size, cap) = match ver {
        SIFT_KJ_VERSION_LEGACY => (SIFT_KJ_REC_SIZE, SIFT_KJ_CAP),
        SIFT_KJ_VERSION_V2 => (SIFT_KJ_EDIT_SIZE, SIFT_KJ_V2_CAP),
        other => {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: unknown KeyJournal slot version {other}.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
    };
    let expect_used =
        SIFT_KJ_PAGE_HDR_SIZE + n * entry_size + if has_summary { SIFT_KJ_SUMMARY_SIZE } else { 0 };
    if n > cap || payload.len() != expect_used {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: KeyJournal slot size {} != expected {expect_used}.",
                blk.as_u32(),
                payload.len()
            ),
            detail: String::new(),
        });
    }
    let mut off = SIFT_KJ_PAGE_HDR_SIZE;
    let entries = if ver == SIFT_KJ_VERSION_LEGACY {
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(SiftKeyJrnlRec::decode(
                &payload[off..off + SIFT_KJ_REC_SIZE],
            ));
            off += SIFT_KJ_REC_SIZE;
        }
        KeyJrnlSlotEntries::V1(v)
    } else {
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(SiftKeyJrnlEdit::decode(
                &payload[off..off + SIFT_KJ_EDIT_SIZE],
            ));
            off += SIFT_KJ_EDIT_SIZE;
        }
        KeyJrnlSlotEntries::V2(v)
    };
    let summary = if has_summary {
        Some(SiftKeyJrnlSummary::decode(
            &payload[off..off + SIFT_KJ_SUMMARY_SIZE],
        ))
    } else {
        None
    };
    Ok(DecodedKeyJrnlSlot {
        hdr,
        entries,
        summary,
    })
}

/// Allocates and initializes a 17-page `KeyJournal` (1 header + 16 slot pages) and
/// links `jrnl_blk` into Block 0 (`sift_f2_journal_create`).
#[allow(clippy::too_many_arguments)]
pub fn create_key_journal<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    lineage: u64,
    baseline_xid: u32,
    v2: bool,
) -> Result<(BlockNo, SiftKeyJrnlHeader, CommitProof), SiftError> {
    let hdr_ext = fsm.alloc_meta_page(horizons)?;
    let hdr_blk = hdr_ext.start();
    let mut slot_exts = Vec::with_capacity(SIFT_KJ_SLOTS);
    let mut slot_blk = [BlockNo::INVALID.as_u32(); SIFT_KJ_SLOTS];
    for slot in &mut slot_blk {
        let ext = fsm.alloc_meta_page(horizons)?;
        *slot = ext.start().as_u32();
        slot_exts.push(ext);
    }

    let ver = if v2 {
        SIFT_KJ_VERSION_V2
    } else {
        SIFT_KJ_VERSION_LEGACY
    };
    let hdr = SiftKeyJrnlHeader {
        magic: SIFT_KJ_MAGIC,
        version: ver,
        nslots: SIFT_KJ_SLOTS as u16,
        crc32c: 0,
        flags: SIFT_KJ_HDR_EMPTY,
        trim: baseline_xid,
        witness: [0; 2],
        baseline_xid,
        lineage,
        slot_blk,
    };

    let mut pages = Vec::with_capacity(SIFT_KJ_SLOTS + 1);
    let mut hdr_img = [0u8; BLCKSZ];
    format_journal_header_page(&mut hdr_img, &hdr, true)?;
    pages.push((hdr_ext, hdr_img));

    let empty_entries = if v2 {
        KeyJrnlSlotEntries::V2(Vec::new())
    } else {
        KeyJrnlSlotEntries::V1(Vec::new())
    };
    for ext in slot_exts {
        let mut img = [0u8; BLCKSZ];
        let shdr = SiftKeyJrnlPageHdr {
            magic: SIFT_KJ_MAGIC,
            version: ver | SIFT_KJ_CLEAN,
            nrec: 0,
            crc32c: 0,
            trim: baseline_xid,
            lineage,
        };
        format_journal_slot_page(&mut img, &shdr, &empty_entries, None, true)?;
        pages.push((ext, img));
    }

    let writer = ChainWriter::new(host, rel);
    let _ = writer.write_and_promote_pages(lifecycle, pages, BlockOwnerKind::Manifest, lineage)?;

    // Publish jrnl_blk on Block 0 in one WAL record.
    let mut tx = XlogGuard::start(host, rel)?;
    let slot = tx.register_delta(BlockNo::META)?;
    let mut meta = MetaPage::decode(tx.page(slot), None, true)?;
    meta.data.jrnl_blk = hdr_blk.as_u32();
    meta.encode_into(tx.page_mut(slot), false)?;
    let proof = tx.commit(&SiftPageValidator)?;
    Ok((hdr_blk, hdr, proof))
}

/// Appends `v2` edits for transaction `xid` to the journal, spilling across the
/// 16 ring slots as needed and evicting the oldest slot (raising `trim`) if all are full.
pub fn append_journal_edits<H: Host>(
    host: &H,
    rel: RelHandle,
    jrnl_blk: BlockNo,
    xid: u32,
    attrs_mask: u64,
    edits: &[SiftKeyJrnlEdit],
) -> Result<(), SiftError> {
    if edits.is_empty() {
        return Ok(());
    }
    let mut hdr = read_journal_header(host, rel, jrnl_blk)?;
    let start_slot = (xid as usize) % SIFT_KJ_SLOTS;
    let mut remaining = edits;

    for probe in 0..SIFT_KJ_SLOTS {
        if remaining.is_empty() {
            break;
        }
        let sidx = (start_slot + probe) % SIFT_KJ_SLOTS;
        let sblk = BlockNo::new(hdr.slot_blk[sidx]);
        let mut slot = read_journal_slot(host, rel, sblk, hdr.lineage)?;
        let KeyJrnlSlotEntries::V2(ref mut cur) = slot.entries else {
            return Err(SiftError::InvalidParam {
                msg: "append_journal_edits requires a KJRN v2 journal".to_owned(),
            });
        };
        let room = SIFT_KJ_V2_CAP.saturating_sub(cur.len());
        if room == 0 {
            continue;
        }
        let take = room.min(remaining.len());
        cur.extend_from_slice(&remaining[..take]);
        remaining = &remaining[take..];

        let summary = update_summary(slot.summary, xid, attrs_mask);
        let mut tx = XlogGuard::start(host, rel)?;
        let s = tx.register_delta(sblk)?;
        format_journal_slot_page(
            tx.page_mut(s),
            &slot.hdr,
            &slot.entries,
            Some(summary),
            false,
        )?;
        let _ = tx.commit(&SiftPageValidator)?;
    }

    // If still remaining, evict the oldest slot and raise header trim.
    if !remaining.is_empty() {
        let mut oldest_idx = 0usize;
        let mut oldest_max = u32::MAX;
        for (i, &b) in hdr.slot_blk.iter().enumerate() {
            let slot = read_journal_slot(host, rel, BlockNo::new(b), hdr.lineage)?;
            let max_x = slot.summary.map_or(hdr.trim, |s| s.max_xid);
            if oldest_max == u32::MAX || txid_precedes(max_x, oldest_max) {
                oldest_max = max_x;
                oldest_idx = i;
            }
        }
        let new_trim = oldest_max.wrapping_add(1).max(3);
        let sblk = BlockNo::new(hdr.slot_blk[oldest_idx]);
        let take = remaining.len().min(SIFT_KJ_V2_CAP);
        let new_entries = KeyJrnlSlotEntries::V2(remaining[..take].to_vec());
        let shdr = SiftKeyJrnlPageHdr {
            magic: SIFT_KJ_MAGIC,
            version: SIFT_KJ_VERSION_V2 | SIFT_KJ_SUMMARY,
            nrec: take as u16,
            crc32c: 0,
            trim: new_trim,
            lineage: hdr.lineage,
        };
        let summary = SiftKeyJrnlSummary {
            min_xid: xid,
            max_xid: xid,
            attrs: attrs_mask,
        };
        if txid_precedes(hdr.trim, new_trim) {
            hdr.trim = new_trim;
        }
        hdr.flags &= !SIFT_KJ_HDR_EMPTY;
        let mut tx = XlogGuard::start(host, rel)?;
        let sh = tx.register_delta(jrnl_blk)?;
        format_journal_header_page(tx.page_mut(sh), &hdr, false)?;
        let ss = tx.register_delta(sblk)?;
        format_journal_slot_page(tx.page_mut(ss), &shdr, &new_entries, Some(summary), false)?;
        let _ = tx.commit(&SiftPageValidator)?;
    } else if (hdr.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        hdr.flags &= !SIFT_KJ_HDR_EMPTY;
        let mut tx = XlogGuard::start(host, rel)?;
        let sh = tx.register_delta(jrnl_blk)?;
        format_journal_header_page(tx.page_mut(sh), &hdr, false)?;
        let _ = tx.commit(&SiftPageValidator)?;
    }
    Ok(())
}

fn update_summary(
    cur: Option<SiftKeyJrnlSummary>,
    xid: u32,
    attrs_mask: u64,
) -> SiftKeyJrnlSummary {
    match cur {
        Some(mut s) => {
            if txid_precedes(xid, s.min_xid) {
                s.min_xid = xid;
            }
            if txid_precedes(s.max_xid, xid) {
                s.max_xid = xid;
            }
            s.attrs |= attrs_mask;
            s
        }
        None => SiftKeyJrnlSummary {
            min_xid: xid,
            max_xid: xid,
            attrs: attrs_mask,
        },
    }
}

/// Collects dirty entity keys recorded in the journal with `xid >= since_xid`,
/// returning `None` if `since_xid` precedes the journal's `trim` watermark (fallback required).
pub fn query_journal_dirty_keys<H: Host>(
    host: &H,
    rel: RelHandle,
    jrnl_blk: BlockNo,
    since_xid: u32,
) -> Result<Option<BTreeSet<i64>>, SiftError> {
    let hdr = read_journal_header(host, rel, jrnl_blk)?;
    if txid_precedes(since_xid, hdr.trim) {
        return Ok(None);
    }
    let mut dirty = BTreeSet::new();
    if (hdr.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        return Ok(Some(dirty));
    }
    for &b in &hdr.slot_blk {
        check_interrupts(host)?;
        let slot = read_journal_slot(host, rel, BlockNo::new(b), hdr.lineage)?;
        match slot.entries {
            KeyJrnlSlotEntries::V1(recs) => {
                for r in recs {
                    if !txid_precedes(r.xid, since_xid) {
                        dirty.insert(r.key);
                    }
                }
            }
            KeyJrnlSlotEntries::V2(edits) => {
                for e in edits {
                    if !txid_precedes(e.xid, since_xid) {
                        if (e.flags & SIFT_KJ_FL_BEFORE) != 0 {
                            dirty.insert(e.before_key);
                        }
                        if (e.flags & SIFT_KJ_FL_AFTER) != 0 {
                            dirty.insert(e.after_key);
                        }
                    }
                }
            }
        }
    }
    Ok(Some(dirty))
}

/// Trims all journal entries strictly older than `new_trim`, raising header `trim`.
pub fn trim_key_journal<H: Host>(
    host: &H,
    rel: RelHandle,
    jrnl_blk: BlockNo,
    new_trim: u32,
) -> Result<usize, SiftError> {
    let mut hdr = read_journal_header(host, rel, jrnl_blk)?;
    if txid_precedes(hdr.trim, new_trim) {
        hdr.trim = new_trim;
        let mut tx = XlogGuard::start(host, rel)?;
        let sh = tx.register_delta(jrnl_blk)?;
        format_journal_header_page(tx.page_mut(sh), &hdr, false)?;
        let _ = tx.commit(&SiftPageValidator)?;
    }

    let mut dropped = 0usize;
    for &b in &hdr.slot_blk {
        let sblk = BlockNo::new(b);
        let mut slot = read_journal_slot(host, rel, sblk, hdr.lineage)?;
        let (before, after, new_min, new_max) = match &mut slot.entries {
            KeyJrnlSlotEntries::V1(recs) => trim_slot_entries(recs, new_trim, |r| r.xid),
            KeyJrnlSlotEntries::V2(edits) => trim_slot_entries(edits, new_trim, |e| e.xid),
        };
        if after < before {
            dropped += before - after;
            slot.hdr.trim = new_trim;
            let summary = if after > 0 {
                Some(SiftKeyJrnlSummary {
                    min_xid: new_min,
                    max_xid: new_max,
                    attrs: slot.summary.map_or(0, |s| s.attrs),
                })
            } else {
                None
            };
            let mut tx = XlogGuard::start(host, rel)?;
            let ss = tx.register_delta(sblk)?;
            format_journal_slot_page(tx.page_mut(ss), &slot.hdr, &slot.entries, summary, false)?;
            let _ = tx.commit(&SiftPageValidator)?;
        }
    }
    Ok(dropped)
}

fn trim_slot_entries<T>(
    items: &mut Vec<T>,
    new_trim: u32,
    xid_of: impl Fn(&T) -> u32,
) -> (usize, usize, u32, u32) {
    let before = items.len();
    items.retain(|item| !txid_precedes(xid_of(item), new_trim));
    let after = items.len();
    let mut new_min = u32::MAX;
    let mut new_max = 0u32;
    for item in items.iter() {
        let xid = xid_of(item);
        if new_min == u32::MAX || txid_precedes(xid, new_min) {
            new_min = xid;
        }
        if new_max == 0 || txid_precedes(new_max, xid) {
            new_max = xid;
        }
    }
    (before, after, new_min, new_max)
}

/// Validates the `KeyJournal` header and all 16 slot pages (`sift_f2_journal_check`),
/// returning all 17 physical block numbers owned by the journal.
pub fn check_key_journal<H: Host>(
    host: &H,
    rel: RelHandle,
    jrnl_blk: BlockNo,
    high_water: u32,
) -> Result<Vec<BlockNo>, SiftError> {
    if !jrnl_blk.is_valid() {
        return Ok(Vec::new());
    }
    if jrnl_blk.as_u32() >= high_water {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "KeyJournal header block {} >= high_water {high_water}.",
                jrnl_blk.as_u32()
            ),
            detail: String::new(),
        });
    }
    let hdr = read_journal_header(host, rel, jrnl_blk)?;
    let mut blocks = Vec::with_capacity(SIFT_KJ_SLOTS + 1);
    let mut seen = BTreeSet::new();
    blocks.push(jrnl_blk);
    seen.insert(jrnl_blk);
    for (i, &b) in hdr.slot_blk.iter().enumerate() {
        let sblk = BlockNo::new(b);
        if !sblk.is_valid() || sblk.as_u32() >= high_water || !seen.insert(sblk) {
            return Err(SiftError::CorruptIndex {
                msg: format!("KeyJournal slot {i} block {} is invalid or duplicated.", b),
                detail: String::new(),
            });
        }
        let _ = read_journal_slot(host, rel, sblk, hdr.lineage)?;
        blocks.push(sblk);
    }
    Ok(blocks)
}
