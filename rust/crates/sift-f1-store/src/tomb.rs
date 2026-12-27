#![forbid(unsafe_code)]

//! Format 1 tombstone log (`TOMB`), pair journal directory (`PJD1`/`PJD2` with
//! CRC32C), and unit deletion vectors (`DVEC`/`DVEC_BODY`).
//!
//! Strictly isolated from `dir_substrate` (`bm25 ⊥ f1`): `tomb` depends on
//! `crate::wire` and `sift-host`, while `dir_substrate` never imports `tomb`.
//!
//! Mirrors `src/core/f1/tomb/{tomb.h,tomb.c,hdr.c,write.c,iter.c,dv.h,dv.c}`.

use sift_abi::align::align8;
use std::collections::HashMap;

use crate::wire::{
    SIFT_WBUF_HEADER_SIZE, SiftLaneData, SiftLanePageHead, SiftPageType, SiftWbufHeader,
    WireCursor, check_f1_page, corrupt_data, corrupt_index, page_data_mut, page_payload,
};
use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, Host, RelHandle, SIFT_PAGE_PAYLOAD, SiftError, SiftPageValidator, XlogGuard,
    init_sift_page, set_page_used,
};

/// Tombstone header magic (`"TOMB"`).
pub const SIFT_TOMB_MAGIC: u32 = 0x544F_4D42;
/// Completeness flags (`SiftTombChan.flags`).
pub const SIFT_TOMB_COMPLETE: u32 = 0x0001;
pub const SIFT_TOMB_FIXED: u32 = 0x0002;
pub const SIFT_TOMB_CURRENT: u32 = SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED;

/// Exact byte size of `SiftTomb` entry.
pub const SIFT_TOMB_SIZE: usize = 32;
/// `SIFT_TOMB_PAGE_INIT = MAXALIGN(sizeof(SiftTombPage)) = 8`.
pub const SIFT_TOMB_PAGE_INIT: usize = 8;
/// Entries per `SIFT_PT_WBUFDATA` tombstone page (`(8152 - 8) / 32 = 254`).
pub const SIFT_TOMB_CAP: usize = (SIFT_PAGE_PAYLOAD - SIFT_TOMB_PAGE_INIT) / SIFT_TOMB_SIZE;

/// Key-journal sentinel key (`1 << 48`).
pub const SIFT_TOMB_KEYS_KEY: u64 = 1u64 << 48;
/// Deletion-vector key base (`1 << 49`).
pub const SIFT_TOMB_DV_BASE: u64 = 1u64 << 49;
pub const SIFT_DV_UNIT_BITS: u32 = 24;

/// Tombstone entry flag bits.
pub const SIFT_TOMB_HOT: u16 = 0x0001;
pub const SIFT_TOMB_KEPT: u16 = 0x0002;
pub const SIFT_TOMB_TAG_SHIFT: u32 = 2;
pub const SIFT_TOMB_TAG_MAX: u16 = 0x3FFF;
pub const SIFT_TOMB_KEYS_TAGATT_SHIFT: u32 = 16;

/// Deletion-vector payload constants (`src/core/f1/tomb/tomb.h`).
pub const SIFT_DV_SLOT_BYTES: usize = 16;
pub const SIFT_DV_DATA_MAX: usize = (SIFT_TOMB_CAP - 2) * SIFT_DV_SLOT_BYTES;
pub const SIFT_DV_BITMAP: u16 = 0x0001;

/// Pair-journal directory lane & magic constants (`PJD1`/`PJD2`).
pub const SIFT_TOMB_DIR_LANE: usize = 1;
pub const SIFT_PJDIR_MAGIC: u32 = 0x504A_4431;
pub const SIFT_PJDIR_VERSION: u16 = 1;
pub const SIFT_PJDIR_V2_MAGIC: u32 = 0x504A_4432;
pub const SIFT_PJDIR_V2_VERSION: u16 = 2;
pub const SIFT_PJ_TAG_WORDS: usize = 4;
pub const SIFT_PJ_SUM_UNTAGGED: u32 = 0x0001;
pub const SIFT_PJ_SUM_WIDE_XID: u32 = 0x0002;

pub const SIFT_PJ_SUMMARY_SIZE: usize = 56;
pub const SIFT_PJDIR_INIT: usize = 16;
pub const SIFT_PJDIR_V2_INIT: usize = 24;
pub const SIFT_PJDIR_CAP: usize = (SIFT_PAGE_PAYLOAD - SIFT_PJDIR_INIT) / SIFT_PJ_SUMMARY_SIZE;
pub const SIFT_PJDIR_V2_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_PJDIR_V2_INIT) / SIFT_PJ_SUMMARY_SIZE;

/// `SiftTombHdr` size without `keys` (legacy 4.2.1): 32 bytes; full size: 48 bytes.
pub const SIFT_TOMB_HDR_NOKEYS_SIZE: usize = 32;
pub const SIFT_TOMB_HDR_SIZE: usize = 48;

#[inline]
pub const fn sift_dv_key(generation: u64, part: u32) -> u64 {
    SIFT_TOMB_DV_BASE
        | ((generation & ((1u64 << 25) - 1)) << SIFT_DV_UNIT_BITS)
        | ((part as u64) & ((1u64 << SIFT_DV_UNIT_BITS) - 1))
}

#[inline]
pub const fn sift_tomb_tag(flags: u16) -> u16 {
    (flags >> SIFT_TOMB_TAG_SHIFT) & SIFT_TOMB_TAG_MAX
}

#[inline]
pub const fn sift_tomb_keys_tagatt(flags: u32) -> u32 {
    flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT
}

/// Tombstone record kind (`SiftTombKind`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftTombKind {
    Delete = 1,
    Update = 2,
    Lock = 3,
    KeyChg = 4,
    KeyAdd = 5,
    Dvec = 6,
    DvecBody = 7,
}

impl SiftTombKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Delete),
            2 => Some(Self::Update),
            3 => Some(Self::Lock),
            4 => Some(Self::KeyChg),
            5 => Some(Self::KeyAdd),
            6 => Some(Self::Dvec),
            7 => Some(Self::DvecBody),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_journal(self) -> bool {
        matches!(self, Self::KeyChg | Self::KeyAdd)
    }
}

/// Completeness header (`SiftTombChan`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTombChan {
    pub flags: u32,
    pub base_xid: u32,
    pub witness: [u32; 2],
}

/// Key journal descriptor (`SiftTombKeys`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTombKeys {
    pub lineage: u64,
    pub trim: u32,
    pub flags: u32,
}

/// Tombstone segment header (`SiftTombHdr`, follows `SiftWbufHeader` at offset 104).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftTombHdr {
    pub magic: u32,
    pub pad: u32,
    pub nentries: u64,
    pub chan: SiftTombChan,
    pub keys: SiftTombKeys,
    pub has_keys: bool,
}

impl Default for SiftTombHdr {
    fn default() -> Self {
        Self {
            magic: SIFT_TOMB_MAGIC,
            pad: 0,
            nentries: 0,
            chan: SiftTombChan::default(),
            keys: SiftTombKeys::default(),
            has_keys: true,
        }
    }
}

impl SiftTombHdr {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.nentries.to_le_bytes());
        out.extend_from_slice(&self.chan.flags.to_le_bytes());
        out.extend_from_slice(&self.chan.base_xid.to_le_bytes());
        out.extend_from_slice(&self.chan.witness[0].to_le_bytes());
        out.extend_from_slice(&self.chan.witness[1].to_le_bytes());
        if self.has_keys {
            out.extend_from_slice(&self.keys.lineage.to_le_bytes());
            out.extend_from_slice(&self.keys.trim.to_le_bytes());
            out.extend_from_slice(&self.keys.flags.to_le_bytes());
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c = WireCursor::open_with_magic(
            bytes,
            SIFT_TOMB_HDR_NOKEYS_SIZE,
            SIFT_TOMB_MAGIC,
            "TOMB",
            true,
        )?;
        let pad = c.read_u32()?;
        let nentries = c.read_u64()?;
        let chan = SiftTombChan {
            flags: c.read_u32()?,
            base_xid: c.read_u32()?,
            witness: [c.read_u32()?, c.read_u32()?],
        };
        let (keys, has_keys) = if c.remaining() >= 16 {
            (
                SiftTombKeys {
                    lineage: c.read_u64()?,
                    trim: c.read_u32()?,
                    flags: c.read_u32()?,
                },
                true,
            )
        } else {
            (SiftTombKeys::default(), false)
        };
        Ok(Self {
            magic: SIFT_TOMB_MAGIC,
            pad,
            nentries,
            chan,
            keys,
            has_keys,
        })
    }
}

/// 32-byte tombstone log entry (`SiftTomb`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTomb {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
}

impl SiftTomb {
    #[inline]
    pub const fn tomb_kind(&self) -> Option<SiftTombKind> {
        SiftTombKind::from_u16(self.kind)
    }

    /// Reads the 16-byte payload carried in `(xid, cid, succ)` by `DVEC_BODY` slots.
    pub fn body_payload(&self) -> [u8; SIFT_DV_SLOT_BYTES] {
        let mut out = [0u8; SIFT_DV_SLOT_BYTES];
        out[0..4].copy_from_slice(&self.xid.to_le_bytes());
        out[4..8].copy_from_slice(&self.cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.succ.to_le_bytes());
        out
    }

    /// Writes the 16-byte payload into `(xid, cid, succ)` for `DVEC_BODY` slots.
    pub fn set_body_payload(&mut self, data: &[u8; SIFT_DV_SLOT_BYTES]) {
        self.xid = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        self.cid = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        self.succ = u64::from_le_bytes([
            data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
        ]);
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key.to_le_bytes());
        out.extend_from_slice(&self.xid.to_le_bytes());
        out.extend_from_slice(&self.cid.to_le_bytes());
        out.extend_from_slice(&self.succ.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            key: c.read_u64()?,
            xid: c.read_u32()?,
            cid: c.read_u32()?,
            succ: c.read_u64()?,
            kind: c.read_u16()?,
            flags: c.read_u16()?,
            seq: c.read_u32()?,
        })
    }
}

pub use crate::tomb_dv::*;

// ============================================================================
// Page-backed Tombstone Log + In-Memory Sorted Index & MVCC Verdicts
// ============================================================================

/// Transaction commit-log state (`SiftXidState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum XidState {
    Unknown,
    Committed,
    Open,
    Aborted,
}

/// MVCC deletion verdict (`SiftTombVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TombVerdict {
    Keeps,
    Deletes,
    Unknown,
}

/// 4-slot ring memo for repeated XID verdict lookups (`SiftTombMemo`).
#[derive(Clone, Debug)]
pub struct TombMemo {
    xids: [u32; 4],
    verdicts: [TombVerdict; 4],
    cursor: usize,
}

impl Default for TombMemo {
    fn default() -> Self {
        Self {
            xids: [0; 4],
            verdicts: [TombVerdict::Unknown; 4],
            cursor: 0,
        }
    }
}

impl TombMemo {
    pub fn lookup<F>(&mut self, xid: u32, eval: F) -> TombVerdict
    where
        F: FnOnce(u32) -> TombVerdict,
    {
        for i in 0..4 {
            if self.xids[i] == xid && xid != 0 {
                return self.verdicts[i];
            }
        }
        let v = eval(xid);
        self.xids[self.cursor] = xid;
        self.verdicts[self.cursor] = v;
        self.cursor = (self.cursor + 1) & 3;
        v
    }
}

/// Evaluates whether a tombstone entry deletes its row for a snapshot with horizon `snap_xmax`
/// and active set `running_xids`, given commit-log state `state`.
pub fn tomb_verdict(
    entry: &SiftTomb,
    state: XidState,
    snap_xmax: u32,
    running_xids: &[u32],
    cur_xid: Option<u32>,
    cur_cid: u32,
) -> TombVerdict {
    if entry.kind == SiftTombKind::Lock as u16 {
        return TombVerdict::Keeps;
    }
    if cur_xid == Some(entry.xid) {
        return if entry.cid < cur_cid {
            TombVerdict::Deletes
        } else {
            TombVerdict::Keeps
        };
    }
    match state {
        XidState::Unknown => TombVerdict::Unknown,
        XidState::Aborted | XidState::Open => TombVerdict::Keeps,
        XidState::Committed => {
            if entry.xid >= snap_xmax || running_xids.contains(&entry.xid) {
                TombVerdict::Keeps
            } else {
                TombVerdict::Deletes
            }
        }
    }
}

/// In-memory sorted tombstone cache (`SiftTombLog`) backed by `SIFT_PT_WBUFHEADER`
/// + `SIFT_PT_WBUFDATA` pages.
#[derive(Clone, Debug, Default)]
pub struct TombLog {
    pub generation: u64,
    pub hdr_blk: BlockNo,
    pub hdr: SiftTombHdr,
    /// Entries sorted by `(key, seq)`.
    ents: Vec<SiftTomb>,
    /// HOT chain predecessor map: `succ -> pred`.
    hot_pred: HashMap<u64, u64>,
}

impl TombLog {
    /// Initializes a new tombstone segment (header page + first data page on lane 0) via `XlogGuard`.
    pub fn create<H: Host>(
        host: &H,
        rel: RelHandle,
        generation: u64,
        hdr_blk: BlockNo,
        first_data_blk: BlockNo,
        chan: SiftTombChan,
        keys: SiftTombKeys,
    ) -> Result<Self, SiftError> {
        let mut wh = SiftWbufHeader {
            generation,
            lanes: [SiftLaneData::default(); crate::wire::SIFT_LANES],
        };
        wh.lanes[0] = SiftLaneData {
            head: first_data_blk.as_u32(),
            tail: first_data_blk.as_u32(),
            npages: 1,
        };
        let th = SiftTombHdr {
            magic: SIFT_TOMB_MAGIC,
            pad: 0,
            nentries: 0,
            chan,
            keys,
            has_keys: true,
        };
        let mut hbytes = Vec::with_capacity(align8(SIFT_WBUF_HEADER_SIZE) + SIFT_TOMB_HDR_SIZE);
        wh.encode(&mut hbytes);
        hbytes.resize(align8(SIFT_WBUF_HEADER_SIZE), 0);
        th.encode(&mut hbytes);

        let mut tx = XlogGuard::start(host, rel)?;
        let sh = tx.register_full(hdr_blk)?;
        init_sift_page(
            tx.page_mut(sh),
            SiftPageType::WbufHeader as u16,
            0,
            0,
            generation,
        );
        page_data_mut(tx.page_mut(sh))[..hbytes.len()].copy_from_slice(&hbytes);
        set_page_used(tx.page_mut(sh), hbytes.len() as u16)?;

        let sd = tx.register_full(first_data_blk)?;
        init_sift_page(
            tx.page_mut(sd),
            SiftPageType::WbufData as u16,
            0,
            0,
            generation,
        );
        let mut head_bytes = Vec::with_capacity(SIFT_TOMB_PAGE_INIT);
        SiftLanePageHead::default().encode(&mut head_bytes);
        page_data_mut(tx.page_mut(sd))[..head_bytes.len()].copy_from_slice(&head_bytes);
        set_page_used(tx.page_mut(sd), SIFT_TOMB_PAGE_INIT as u16)?;

        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(Self {
            generation,
            hdr_blk,
            hdr: th,
            ents: Vec::new(),
            hot_pred: HashMap::new(),
        })
    }

    /// Appends `entries` (keeping multi-slot `DVEC` records whole on a single page) via `XlogGuard`.
    pub fn append<H: Host, A>(
        &mut self,
        host: &H,
        rel: RelHandle,
        entries: &[SiftTomb],
        mut alloc_block: A,
    ) -> Result<Vec<BlockNo>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let mut hdr_raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, self.hdr_blk.as_u32(), &mut hdr_raw)?;
        let _ = check_f1_page(
            self.hdr_blk,
            &hdr_raw,
            SiftPageType::WbufHeader,
            self.generation,
        )?;
        let mut wh = SiftWbufHeader::decode(page_payload(&hdr_raw)?)?;
        let mut th =
            SiftTombHdr::decode(&page_payload(&hdr_raw)?[align8(SIFT_WBUF_HEADER_SIZE)..])?;

        // Follow lane 0 to true tail.
        let mut tail_blk = BlockNo::new(wh.lanes[0].tail);
        let mut tail_raw = [0u8; SIFT_RS_BLCKSZ];
        loop {
            host.read_page(rel, tail_blk.as_u32(), &mut tail_raw)?;
            let _ = check_f1_page(tail_blk, &tail_raw, SiftPageType::WbufData, self.generation)?;
            let head = SiftLanePageHead::decode(page_payload(&tail_raw)?)?;
            if head.next == BlockNo::INVALID.as_u32() {
                break;
            }
            tail_blk = BlockNo::new(head.next);
        }

        let mut allocated = Vec::new();
        let mut idx = 0usize;
        while idx < entries.len() {
            let group_len = if entries[idx].kind == SiftTombKind::Dvec as u16 {
                dv_slots_of(&entries[idx..]).ok_or_else(|| SiftError::InvalidParam {
                    msg: "attempted to append malformed DVEC record".to_owned(),
                })?
            } else {
                1
            };
            let head = SiftLanePageHead::decode(page_payload(&tail_raw)?)?;
            let nent = usize::from(head.nrecs);
            if nent + group_len > SIFT_TOMB_CAP {
                // Allocate and link a fresh page in one atomic WAL tx (old tail + new tail + header).
                let new_blk = alloc_block()?;
                allocated.push(new_blk);
                let mut new_tail = [0u8; SIFT_RS_BLCKSZ];
                init_sift_page(
                    &mut new_tail,
                    SiftPageType::WbufData as u16,
                    0,
                    0,
                    self.generation,
                );
                let mut hb = Vec::with_capacity(SIFT_TOMB_PAGE_INIT);
                SiftLanePageHead::default().encode(&mut hb);
                page_data_mut(&mut new_tail)[..hb.len()].copy_from_slice(&hb);
                set_page_used(&mut new_tail, SIFT_TOMB_PAGE_INIT as u16)?;

                let mut old_head = head;
                old_head.next = new_blk.as_u32();
                let mut ohb = Vec::with_capacity(SIFT_TOMB_PAGE_INIT);
                old_head.encode(&mut ohb);
                page_data_mut(&mut tail_raw)[..ohb.len()].copy_from_slice(&ohb);

                wh.lanes[0].tail = new_blk.as_u32();
                wh.lanes[0].npages += 1;
                let mut hbytes =
                    Vec::with_capacity(align8(SIFT_WBUF_HEADER_SIZE) + SIFT_TOMB_HDR_SIZE);
                wh.encode(&mut hbytes);
                hbytes.resize(align8(SIFT_WBUF_HEADER_SIZE), 0);
                th.encode(&mut hbytes);
                page_data_mut(&mut hdr_raw)[..hbytes.len()].copy_from_slice(&hbytes);
                set_page_used(&mut hdr_raw, hbytes.len() as u16)?;

                let mut tx = XlogGuard::start(host, rel)?;
                let _s_old = tx.register_full_page(tail_blk, &tail_raw)?;
                let _s_new = tx.register_full_page(new_blk, &new_tail)?;
                let _s_hdr = tx.register_full_page(self.hdr_blk, &hdr_raw)?;
                let _proof = tx.commit(&SiftPageValidator)?;

                tail_blk = new_blk;
                tail_raw = new_tail;
                continue;
            }

            // Pack as many entries/groups as fit into the current tail page.
            let mut take = 0usize;
            while idx + take < entries.len() {
                let gl = if entries[idx + take].kind == SiftTombKind::Dvec as u16 {
                    dv_slots_of(&entries[idx + take..])
                        .ok_or_else(|| corrupt_data("malformed DVEC during batch append"))?
                } else {
                    1
                };
                if nent + take + gl > SIFT_TOMB_CAP {
                    break;
                }
                take += gl;
            }

            let mut cur_head = head;
            let mut write_off = SIFT_TOMB_PAGE_INIT + nent * SIFT_TOMB_SIZE;
            for ent in &entries[idx..idx + take] {
                let mut e = *ent;
                e.seq = th.nentries as u32;
                let mut eb = Vec::with_capacity(SIFT_TOMB_SIZE);
                e.encode(&mut eb);
                page_data_mut(&mut tail_raw)[write_off..write_off + SIFT_TOMB_SIZE]
                    .copy_from_slice(&eb);
                write_off += SIFT_TOMB_SIZE;
                cur_head.nrecs += 1;
                th.nentries += 1;
                self.push_cached(e);
            }
            let mut chb = Vec::with_capacity(SIFT_TOMB_PAGE_INIT);
            cur_head.encode(&mut chb);
            page_data_mut(&mut tail_raw)[..chb.len()].copy_from_slice(&chb);
            set_page_used(&mut tail_raw, write_off as u16)?;

            let mut hbytes = Vec::with_capacity(align8(SIFT_WBUF_HEADER_SIZE) + SIFT_TOMB_HDR_SIZE);
            wh.encode(&mut hbytes);
            hbytes.resize(align8(SIFT_WBUF_HEADER_SIZE), 0);
            th.encode(&mut hbytes);
            page_data_mut(&mut hdr_raw)[..hbytes.len()].copy_from_slice(&hbytes);
            set_page_used(&mut hdr_raw, hbytes.len() as u16)?;

            let mut tx = XlogGuard::start(host, rel)?;
            let _s_tail = tx.register_full_page(tail_blk, &tail_raw)?;
            let _s_hdr = tx.register_full_page(self.hdr_blk, &hdr_raw)?;
            let _proof = tx.commit(&SiftPageValidator)?;

            idx += take;
        }
        self.hdr = th;
        self.sort_cached();
        Ok(allocated)
    }

    /// Loads and validates every entry from the on-disk tombstone log chain.
    pub fn load<H: Host>(
        host: &H,
        rel: RelHandle,
        generation: u64,
        hdr_blk: BlockNo,
    ) -> Result<Self, SiftError> {
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, hdr_blk.as_u32(), &mut raw)?;
        let _ = check_f1_page(hdr_blk, &raw, SiftPageType::WbufHeader, generation)?;
        let payload = page_payload(&raw)?;
        let wh = SiftWbufHeader::decode(payload)?;
        let hdr = SiftTombHdr::decode(&payload[align8(SIFT_WBUF_HEADER_SIZE)..])?;

        let mut log = Self {
            generation,
            hdr_blk,
            hdr,
            ents: Vec::new(),
            hot_pred: HashMap::new(),
        };
        let mut seq = 0u32;
        let mut blk = wh.lanes[0].head;
        while blk != BlockNo::INVALID.as_u32() {
            let bno = BlockNo::new(blk);
            host.read_page(rel, blk, &mut raw)?;
            let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, generation)?;
            let p = page_payload(&raw)?;
            if p.len() < SIFT_TOMB_PAGE_INIT {
                return Err(corrupt_index("TOMB data page truncated"));
            }
            let head = SiftLanePageHead::decode(p)?;
            let nent = usize::from(head.nrecs);
            let want = SIFT_TOMB_PAGE_INIT + nent * SIFT_TOMB_SIZE;
            if nent > SIFT_TOMB_CAP || p.len() < want {
                return Err(corrupt_index(format!(
                    "TOMB page {blk} holds {nent} entries in {} bytes",
                    p.len()
                )));
            }
            let mut c = WireCursor::new(&p[SIFT_TOMB_PAGE_INIT..want]);
            for _ in 0..nent {
                let mut e = SiftTomb::decode(&mut c)?;
                e.seq = seq;
                seq = seq.wrapping_add(1);
                log.push_cached(e);
            }
            blk = head.next;
        }
        log.sort_cached();
        Ok(log)
    }

    fn push_cached(&mut self, e: SiftTomb) {
        if e.kind == SiftTombKind::Update as u16 && (e.flags & SIFT_TOMB_HOT) != 0 {
            self.hot_pred.insert(e.succ, e.key);
        }
        self.ents.push(e);
    }

    fn sort_cached(&mut self) {
        self.ents.sort_by_key(|e| (e.key, e.seq));
    }

    pub fn entries(&self) -> &[SiftTomb] {
        &self.ents
    }

    /// Returns all entries matching `key` in ascending `seq` order (`sift_tomb_find`).
    pub fn find(&self, key: u64) -> &[SiftTomb] {
        let lo = self.ents.partition_point(|e| e.key < key);
        let hi = self.ents.partition_point(|e| e.key <= key);
        &self.ents[lo..hi]
    }

    /// Returns true if any entry lies in `[lo, hi]`.
    pub fn any_in_range(&self, lo: u64, hi: u64) -> bool {
        let idx = self.ents.partition_point(|e| e.key < lo);
        idx < self.ents.len() && self.ents[idx].key <= hi
    }

    /// Follows HOT update predecessors back to the chain root (`sift_tomb_hot_roots`).
    pub fn hot_root(&self, mut key: u64) -> u64 {
        let mut hops = 0usize;
        while let Some(&pred) = self.hot_pred.get(&key) {
            key = pred;
            hops += 1;
            if hops > self.hot_pred.len() {
                break;
            }
        }
        key
    }

    /// Extracts all decoded `DVEC` records for `(seg_gen, part)`.
    pub fn dvec_records(&self, seg_gen: u64, part: u32) -> Result<Vec<SiftDvRec>, SiftError> {
        let key = sift_dv_key(seg_gen, part);
        let slice = self.find(key);
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < slice.len() {
            if slice[i].kind != SiftTombKind::Dvec as u16 {
                i += 1;
                continue;
            }
            let n = dv_slots_of(&slice[i..])
                .ok_or_else(|| corrupt_data("damaged DVEC record in tombstone log"))?;
            out.push(dv_decode(&slice[i..i + n])?);
            i += n;
        }
        Ok(out)
    }

    /// Filters entries via `keep` (keeping `DVEC` records whole via `keep_dv`) and returns
    /// the surviving entry list ready to be written into a compacted tombstone segment.
    pub fn compact_entries<F, G>(
        &self,
        mut keep: F,
        mut keep_dv: G,
    ) -> Result<Vec<SiftTomb>, SiftError>
    where
        F: FnMut(&SiftTomb) -> bool,
        G: FnMut(&[SiftTomb]) -> bool,
    {
        let mut out = Vec::with_capacity(self.ents.len());
        let mut i = 0usize;
        while i < self.ents.len() {
            if self.ents[i].kind == SiftTombKind::Dvec as u16 {
                let n = dv_slots_of(&self.ents[i..])
                    .ok_or_else(|| corrupt_data("damaged DVEC during compact"))?;
                if keep_dv(&self.ents[i..i + n]) {
                    out.extend_from_slice(&self.ents[i..i + n]);
                }
                i += n;
            } else if self.ents[i].kind == SiftTombKind::DvecBody as u16 {
                i += 1;
            } else {
                if keep(&self.ents[i]) {
                    out.push(self.ents[i]);
                }
                i += 1;
            }
        }
        Ok(out)
    }
}
