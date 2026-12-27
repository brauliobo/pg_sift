//! Full 8 KiB Format 2 FSM page codecs (`FsmRootPage`, `FsmChainPage`,
//! `FsmListPage`, `FsmMetaBlock0`) with CRC32C sealing and trailer verification.

use sift_f2_wire::caps::{SIFT_FORMAT2_MAJOR, SIFT_MAGIC, SiftAmKind, SiftMetaCommon};
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType,
};
use sift_host::{BlockNo, SiftError};

use crate::wire::{
    INVALID_FULL_XID, SIFT_COL_META_FSM_BLK_OFF, SIFT_COL_META_HIGH_WATER_OFF,
    SIFT_COL_META_LAST_SHRINK_AT_OFF, SIFT_COL_META_PARTDIR_ROOT_OFF,
    SIFT_COL_META_SHRINK_BLOCKED_OFF, SIFT_COL_META_SLAB_END_OFF, SIFT_COL_META_WIRE_SIZE,
    SIFT_FSM_CHAIN_HDR_SIZE, SIFT_FSM_CHAIN_MAGIC, SIFT_FSM_CHAIN_SLAB_ARRAY_OFF,
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_EXTENT_SIZE,
    SIFT_FSM_MAGIC, SIFT_FSM_META_SIZE, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DIRECTORY,
    SIFT_FSM_PAGE_HDR_SIZE, SIFT_FSM_QUEUE_CAP, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3,
    SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_SLAB_ARRAY_OFF, SIFT_FSM_SLAB_FIRST, SIFT_FSM_SLAB_SIZE,
    SIFT_FSM_SLABS_OFF, SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF,
    SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES, SIFT_QUEUE_DIRECTORY_SIZE, SiftFsmChainHeader,
    SiftFsmExtent, SiftFsmMetaPageData, SiftFsmPageHeader, SiftFsmRootV2, SiftFsmSlab,
    SiftFsmStructFence, SiftFsmStructQueue, SiftQueueDirectory, SiftShrinkBlock, le_i64, le_u16,
    le_u32, le_u64, put_le_i64, put_le_u16, put_le_u32, put_le_u64, validate_slab_bounds,
};

/// Decoded Block 1 FSM root page (`SIFT_PT_FSM_META`) including fixed trailers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsmRootPage {
    pub meta: SiftFsmMetaPageData,
    pub chain: u32,
    pub slabs: Vec<SiftFsmSlab>,
    pub has_replay_fence: bool,
    pub fence: SiftFsmStructFence,
    pub struct_queue: SiftFsmStructQueue,
    pub root_v2: SiftFsmRootV2,
    pub chain_stamp: u64,
    pub page_lsn: u64,
}

impl FsmRootPage {
    /// Constructs a fresh Block 1 FSM root page (`sift_fsm_build_root`).
    pub fn build_initial(slab_start: BlockNo) -> Self {
        let mut slab0 = SiftFsmSlab {
            start: slab_start.as_u32(),
            nblocks: SIFT_FSM_SLAB_FIRST,
            free: [0; 4],
        };
        slab0.free[0] = ((1u64 << SIFT_FSM_SLAB_FIRST) - 1) & !1u64;
        let meta = SiftFsmMetaPageData {
            meta_free_count: SIFT_FSM_SLAB_FIRST - 1,
            ..SiftFsmMetaPageData::default()
        };
        Self {
            meta,
            chain: 0,
            slabs: vec![slab0],
            has_replay_fence: false,
            fence: SiftFsmStructFence::default(),
            struct_queue: SiftFsmStructQueue::default(),
            root_v2: SiftFsmRootV2::default(),
            chain_stamp: 0,
            page_lsn: 0,
        }
    }

    #[inline]
    pub(crate) const fn max_root_slabs(&self) -> usize {
        if self.has_replay_fence {
            SIFT_FSM_ROOT_SLABS
        } else {
            SIFT_FSM_ROOT_SLABS_V3
        }
    }

    #[inline]
    pub(crate) const fn window_slot(&self, cls: usize) -> Option<usize> {
        let first = self.meta.window_first as usize;
        if cls >= first && cls - first < SIFT_FSM_WINDOW_CLASSES {
            Some(cls - first)
        } else {
            None
        }
    }

    pub(crate) fn window_forget(&mut self, cls: usize) {
        if let Some(slot) = self.window_slot(cls) {
            self.root_v2.window_prev[slot] = BlockNo::INVALID.as_u32();
        }
    }

    pub(crate) fn window_popped(&mut self, cls: usize, head: u32) {
        if let Some(slot) = self.window_slot(cls)
            && self.root_v2.window_prev[slot] == head
        {
            self.root_v2.window_prev[slot] = BlockNo::INVALID.as_u32();
        }
    }

    /// Decodes and validates Block 1 (`sift_fsm_check_root`).
    pub fn decode(page: &[u8; BLCKSZ]) -> Result<Self, SiftError> {
        let reader = open_fsm_reader(
            page,
            SiftPageType::FsmMeta,
            SIFT_FSM_SLAB_ARRAY_OFF,
            "The allocator root (block 1) is damaged.",
        )?;
        let payload = reader.payload();
        let meta = SiftFsmMetaPageData::decode(payload)?;
        if meta.magic == SIFT_FSM_MAGIC && meta.version < SIFT_FSM_VERSION {
            return Err(SiftError::unsupported(
                format!("FSM root version {} is retired", meta.version),
                "REINDEX the index to rebuild it in Format 2.3+.",
            ));
        }
        if meta.magic != SIFT_FSM_MAGIC || meta.version != SIFT_FSM_VERSION {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root (block 1) is damaged.".to_owned(),
                detail: format!("magic=0x{:08x} version={}", meta.magic, meta.version),
            });
        }

        let pd_upper = usize::from(reader.header().pd_upper);
        let fence_upper = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF;
        let struct_upper = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF;
        let has_replay_fence = if pd_upper == fence_upper {
            true
        } else if pd_upper == struct_upper {
            false
        } else {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root (block 1) is damaged.".to_owned(),
                detail: format!("unexpected pd_upper={pd_upper}"),
            });
        };

        let nslabs = le_u32(payload, SIFT_FSM_SLABS_OFF) as usize;
        let chain = le_u32(payload, SIFT_FSM_SLABS_OFF + 4);
        let expected_used = SIFT_FSM_SLAB_ARRAY_OFF + nslabs * SIFT_FSM_SLAB_SIZE;
        if reader.used() != expected_used {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root (block 1) is damaged.".to_owned(),
                detail: format!(
                    "used={} != expected {expected_used} for {nslabs} slabs",
                    reader.used()
                ),
            });
        }
        reader.verify_sum()?;

        let cap = if has_replay_fence {
            SIFT_FSM_ROOT_SLABS
        } else {
            SIFT_FSM_ROOT_SLABS_V3
        };
        if nslabs > cap {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator root (block 1) is damaged.".to_owned(),
                detail: format!("nslabs={nslabs} exceeds capacity {cap}"),
            });
        }

        let mut slabs = Vec::with_capacity(nslabs);
        for i in 0..nslabs {
            let off = SIFT_FSM_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
            let slab = SiftFsmSlab::decode(&payload[off..off + SIFT_FSM_SLAB_SIZE])?;
            validate_slab_bounds(&slab)?;
            slabs.push(slab);
        }

        let raw_payload = &page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_PAYLOAD];
        let fence = if has_replay_fence {
            SiftFsmStructFence::decode(
                &raw_payload[SIFT_FSM_STRUCT_FENCE_OFF..SIFT_FSM_STRUCT_OFF],
            )?
        } else {
            SiftFsmStructFence::default()
        };
        let struct_queue =
            SiftFsmStructQueue::decode(&raw_payload[SIFT_FSM_STRUCT_OFF..SIFT_FSM_ROOT_V2_OFF])?;
        let root_v2 =
            SiftFsmRootV2::decode(&raw_payload[SIFT_FSM_ROOT_V2_OFF..SIFT_FSM_STAMP_OFF])?;
        let chain_stamp = le_u64(raw_payload, SIFT_FSM_STAMP_OFF);

        Ok(Self {
            meta,
            chain,
            slabs,
            has_replay_fence,
            fence,
            struct_queue,
            root_v2,
            chain_stamp,
            page_lsn: reader.lsn(),
        })
    }

    /// Encodes and seals Block 1 into `page` (`sift_fsm_root_seal`).
    pub fn encode_into(&self, page: &mut [u8; BLCKSZ], full_init: bool) -> Result<u32, SiftError> {
        let cap = self.max_root_slabs();
        if self.slabs.len() > cap {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "root slab count {} exceeds capacity {cap}",
                    self.slabs.len()
                ),
            });
        }
        let used = SIFT_FSM_SLAB_ARRAY_OFF + self.slabs.len() * SIFT_FSM_SLAB_SIZE;
        let upper = SIFT_PAGE_DATA_OFFSET
            + if self.has_replay_fence {
                SIFT_FSM_STRUCT_FENCE_OFF
            } else {
                SIFT_FSM_STRUCT_OFF
            };
        let mut pw = open_fsm_writer(page, SiftPageType::FsmMeta, full_init, used, Some(upper))?;

        {
            let area = pw.payload_area_mut();
            self.meta.encode(&mut area[..SIFT_FSM_META_SIZE])?;
            put_le_u32(area, SIFT_FSM_SLABS_OFF, self.slabs.len() as u32);
            put_le_u32(area, SIFT_FSM_SLABS_OFF + 4, self.chain);
            for (i, slab) in self.slabs.iter().enumerate() {
                let off = SIFT_FSM_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
                slab.encode(&mut area[off..off + SIFT_FSM_SLAB_SIZE])?;
            }
        }

        {
            let trailer = pw.trailer_mut();
            let base = upper - SIFT_PAGE_DATA_OFFSET;
            if self.has_replay_fence {
                self.fence.encode(
                    &mut trailer[SIFT_FSM_STRUCT_FENCE_OFF - base..SIFT_FSM_STRUCT_OFF - base],
                )?;
            }
            self.struct_queue
                .encode(&mut trailer[SIFT_FSM_STRUCT_OFF - base..SIFT_FSM_ROOT_V2_OFF - base])?;
            self.root_v2
                .encode(&mut trailer[SIFT_FSM_ROOT_V2_OFF - base..SIFT_FSM_STAMP_OFF - base])?;
            put_le_u64(trailer, SIFT_FSM_STAMP_OFF - base, self.chain_stamp);
        }

        pw.seal()
    }
}

/// Decoded `SIFT_PT_FSM_SLABS` (`FSLB`) chain page (`src/core/f2/fsm/chain.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsmChainPage {
    pub chain: u32,
    pub slabs: Vec<SiftFsmSlab>,
}

impl FsmChainPage {
    /// Decodes and validates a slab chain page at `blk` (`check_chain_page`).
    pub fn decode(blk: BlockNo, page: &[u8; BLCKSZ]) -> Result<Self, SiftError> {
        let reader = PageReader::open(page)?;
        reader.expect(SiftPageType::FsmSlabs, 0, 0)?;
        reader.verify_sum()?;

        let payload = reader.payload();
        if payload.len() < SIFT_FSM_CHAIN_SLAB_ARRAY_OFF {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The page of metadata slabs at block {} is damaged.",
                    blk.as_u32()
                ),
                detail: "chain page truncated".to_owned(),
            });
        }
        let hdr = SiftFsmChainHeader::decode(payload)?;
        if hdr.magic != SIFT_FSM_CHAIN_MAGIC {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The page of metadata slabs at block {} is damaged.",
                    blk.as_u32()
                ),
                detail: format!("bad magic 0x{:08x}", hdr.magic),
            });
        }
        let nslabs = le_u32(payload, SIFT_FSM_CHAIN_HDR_SIZE) as usize;
        let chain = le_u32(payload, SIFT_FSM_CHAIN_HDR_SIZE + 4);
        if nslabs == 0 || nslabs > SIFT_FSM_CHAIN_SLABS {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The page of metadata slabs at block {} is damaged.",
                    blk.as_u32()
                ),
                detail: format!("invalid chain nslabs={nslabs}"),
            });
        }
        let expected_used = SIFT_FSM_CHAIN_SLAB_ARRAY_OFF + nslabs * SIFT_FSM_SLAB_SIZE;
        if payload.len() != expected_used {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The page of metadata slabs at block {} is damaged.",
                    blk.as_u32()
                ),
                detail: format!("used={} != expected {expected_used}", payload.len()),
            });
        }

        let mut slabs = Vec::with_capacity(nslabs);
        for i in 0..nslabs {
            let off = SIFT_FSM_CHAIN_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
            let slab = SiftFsmSlab::decode(&payload[off..off + SIFT_FSM_SLAB_SIZE])?;
            validate_slab_bounds(&slab)?;
            slabs.push(slab);
        }

        let host = &slabs[0];
        let b = blk.as_u32();
        if b < host.start || b - host.start >= host.nblocks {
            return Err(SiftError::CorruptIndex {
                msg: format!("The page of metadata slabs at block {b} is damaged."),
                detail: "chain page outside its host slab[0]".to_owned(),
            });
        }
        let bit_idx = (b - host.start) as usize;
        if (host.free[bit_idx / 64] & (1u64 << (bit_idx % 64))) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("The page of metadata slabs at block {b} is damaged."),
                detail: "chain page host block is marked free in slab[0]".to_owned(),
            });
        }

        Ok(Self { chain, slabs })
    }

    /// Encodes and seals the chain page into `page` (`sift_fsm_slab_page_seal`).
    pub fn encode_into(&self, page: &mut [u8; BLCKSZ], full_init: bool) -> Result<u32, SiftError> {
        if self.slabs.is_empty() || self.slabs.len() > SIFT_FSM_CHAIN_SLABS {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid chain slab count {}", self.slabs.len()),
            });
        }
        let used = SIFT_FSM_CHAIN_SLAB_ARRAY_OFF + self.slabs.len() * SIFT_FSM_SLAB_SIZE;
        let mut pw = open_fsm_writer(page, SiftPageType::FsmSlabs, full_init, used, None)?;
        {
            let area = pw.payload_area_mut();
            let hdr = SiftFsmChainHeader {
                magic: SIFT_FSM_CHAIN_MAGIC,
                flags: 0,
                pad: 0,
                crc32c: 0,
                pad2: 0,
            };
            hdr.encode(&mut area[..SIFT_FSM_CHAIN_HDR_SIZE])?;
            put_le_u32(area, SIFT_FSM_CHAIN_HDR_SIZE, self.slabs.len() as u32);
            put_le_u32(area, SIFT_FSM_CHAIN_HDR_SIZE + 4, self.chain);
            for (i, slab) in self.slabs.iter().enumerate() {
                let off = SIFT_FSM_CHAIN_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
                slab.encode(&mut area[off..off + SIFT_FSM_SLAB_SIZE])?;
            }
        }
        pw.seal()
    }
}

/// Decoded `SIFT_PT_FSM_PAGE` list / quarantine / structural queue page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsmListPage {
    pub flags: u16,
    pub size_class: u16,
    pub next_blk: u32,
    pub struct_head: u32,
    pub entries: Vec<SiftFsmExtent>,
    pub directory: Option<SiftQueueDirectory>,
    pub raw_pad: u32,
    pub page_lsn: u64,
}

impl FsmListPage {
    pub fn new(size_class: u16, flags: u16, next_blk: u32) -> Self {
        Self {
            flags,
            size_class,
            next_blk,
            struct_head: 0,
            entries: Vec::new(),
            directory: if (flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
                Some(SiftQueueDirectory::default())
            } else {
                None
            },
            raw_pad: 0,
            page_lsn: 0,
        }
    }

    /// Recomputes `raw_pad` and `directory.min_safexid` (`sift_fsm_queue_summarize`).
    pub(crate) fn summarize_queue(&mut self) {
        if self.size_class != SIFT_FSM_CLASS_QUEUE {
            return;
        }
        let mut slot = 0u32;
        let mut count = 0u32;
        for (i, e) in self.entries.iter().enumerate() {
            if i == 0 || e.fence < self.entries[slot as usize].fence {
                slot = i as u32;
                count = 1;
            } else if e.fence == self.entries[slot as usize].fence {
                count += 1;
            }
        }
        self.raw_pad = (count << 16) | slot;
        if let Some(dir) = self.directory.as_mut() {
            dir.min_safexid = if count > 0 {
                self.entries[slot as usize].fence
            } else {
                INVALID_FULL_XID
            };
        }
    }

    /// Decodes and validates a list/queue page (`sift_fsm_list_page_ok`).
    pub fn decode(page: &[u8; BLCKSZ], expected_class: u16) -> Result<Self, SiftError> {
        let reader = PageReader::open(page)?;
        reader.expect(SiftPageType::FsmPage, 0, 0)?;
        reader.verify_sum()?;

        let payload = reader.payload();
        let hdr = SiftFsmPageHeader::decode(payload)?;
        let head = hdr.struct_head() as usize;
        let nentries = hdr.nentries as usize;
        let has_dir = (hdr.flags & SIFT_FSM_PAGE_DIRECTORY) != 0;

        if hdr.magic != SIFT_FSM_MAGIC
            || hdr.size_class != expected_class
            || head > SIFT_FSM_PAGE_CAP
            || nentries > SIFT_FSM_PAGE_CAP - head
            || (nentries == 0 && head != 0)
            || reader.used() != hdr.list_bytes()
            || (nentries == 0 && expected_class < SIFT_FSM_CLASS_QUEUE)
        {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator list page is damaged.".to_owned(),
                detail: format!(
                    "magic=0x{:08x} class={} expected={} head={} nentries={} used={}",
                    hdr.magic,
                    hdr.size_class,
                    expected_class,
                    head,
                    nentries,
                    reader.used()
                ),
            });
        }

        let mut entries = Vec::with_capacity(nentries);
        for i in 0..nentries {
            let off = SIFT_FSM_PAGE_HDR_SIZE + (head + i) * SIFT_FSM_EXTENT_SIZE;
            entries.push(SiftFsmExtent::decode(
                &payload[off..off + SIFT_FSM_EXTENT_SIZE],
            )?);
        }

        let directory = if has_dir {
            if expected_class != SIFT_FSM_CLASS_QUEUE || nentries > SIFT_FSM_QUEUE_CAP {
                return Err(SiftError::CorruptIndex {
                    msg: "The allocator list page directory trailer is invalid.".to_owned(),
                    detail: format!("class={expected_class} nentries={nentries}"),
                });
            }
            let dir_off = SIFT_FSM_PAGE_HDR_SIZE + (head + nentries) * SIFT_FSM_EXTENT_SIZE;
            let dir =
                SiftQueueDirectory::decode(&payload[dir_off..dir_off + SIFT_QUEUE_DIRECTORY_SIZE])?;
            if dir.rank >= 32 {
                return Err(SiftError::CorruptIndex {
                    msg: "The quarantine directory rank is out of range.".to_owned(),
                    detail: format!("rank={}", dir.rank),
                });
            }
            if nentries > 0 {
                let min_slot = (hdr.pad & 0xFFFF) as usize;
                let min_cnt = hdr.pad >> 16;
                if min_slot >= nentries
                    || min_cnt == 0
                    || dir.min_safexid != entries[min_slot].fence
                {
                    return Err(SiftError::CorruptIndex {
                        msg: "The quarantine directory minimum disagrees with its entries."
                            .to_owned(),
                        detail: format!(
                            "slot={min_slot} count={min_cnt} min_safexid={}",
                            dir.min_safexid
                        ),
                    });
                }
            }
            Some(dir)
        } else {
            None
        };

        Ok(Self {
            flags: hdr.flags,
            size_class: hdr.size_class,
            next_blk: hdr.next_blk,
            struct_head: hdr.struct_head(),
            entries,
            directory,
            raw_pad: hdr.pad,
            page_lsn: reader.lsn(),
        })
    }

    /// Encodes and seals the list page (`sift_fsm_list_seal`).
    pub fn encode_into(
        &mut self,
        page: &mut [u8; BLCKSZ],
        full_init: bool,
    ) -> Result<u32, SiftError> {
        if self.size_class == SIFT_FSM_CLASS_QUEUE {
            self.summarize_queue();
        }
        let head = if self.size_class == SIFT_FSM_CLASS_STRUCT_Q {
            if self.entries.is_empty() {
                self.struct_head = 0;
            }
            self.struct_head
        } else {
            0
        };
        let nentries = self.entries.len();
        let max_cap = if self.directory.is_some() {
            SIFT_FSM_QUEUE_CAP
        } else {
            SIFT_FSM_PAGE_CAP
        };
        if (head as usize) + nentries > max_cap {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "FSM list page overflow: head={head} + nentries={nentries} > cap={max_cap}"
                ),
            });
        }

        let flags = if self.directory.is_some() {
            self.flags | SIFT_FSM_PAGE_DIRECTORY
        } else {
            self.flags & !SIFT_FSM_PAGE_DIRECTORY
        };
        let pad = if self.size_class == SIFT_FSM_CLASS_STRUCT_Q {
            head
        } else {
            self.raw_pad
        };

        let hdr = SiftFsmPageHeader {
            magic: SIFT_FSM_MAGIC,
            flags,
            size_class: self.size_class,
            crc32c: 0,
            nentries: nentries as u32,
            next_blk: self.next_blk,
            pad,
        };
        let used = hdr.list_bytes();
        let mut pw = open_fsm_writer(page, SiftPageType::FsmPage, full_init, used, None)?;

        {
            let area = pw.payload_area_mut();
            hdr.encode(&mut area[..SIFT_FSM_PAGE_HDR_SIZE])?;
            let prefix_end = SIFT_FSM_PAGE_HDR_SIZE + (head as usize) * SIFT_FSM_EXTENT_SIZE;
            area[SIFT_FSM_PAGE_HDR_SIZE..prefix_end].fill(0);
            for (i, e) in self.entries.iter().enumerate() {
                let off = prefix_end + i * SIFT_FSM_EXTENT_SIZE;
                e.encode(&mut area[off..off + SIFT_FSM_EXTENT_SIZE])?;
            }
            if let Some(dir) = &self.directory {
                let dir_off = prefix_end + nentries * SIFT_FSM_EXTENT_SIZE;
                dir.encode(&mut area[dir_off..dir_off + SIFT_QUEUE_DIRECTORY_SIZE])?;
            }
        }
        pw.seal()
    }

    /// Inserts `ext` into a descending-start-sorted free-list page buffer and seals it
    /// (`sift_fsm_push_class_in` in `lists.c`). Works on both newly initialized and
    /// already-sealed list pages; returns the number of extents inserted (`<= ext.len()`).
    pub fn insert_sorted_desc_in_buf(
        page: &mut [u8; BLCKSZ],
        ext: &[SiftFsmExtent],
    ) -> Result<usize, SiftError> {
        let hdr = SiftFsmPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..])?;
        let old_n = hdr.nentries as usize;
        let room = SIFT_FSM_PAGE_CAP.saturating_sub(old_n);
        let take = room.min(ext.len());
        if take == 0 {
            return Ok(0);
        }
        let mut entries = Vec::with_capacity(old_n + take);
        for i in 0..old_n {
            let off = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_PAGE_HDR_SIZE + i * SIFT_FSM_EXTENT_SIZE;
            entries.push(SiftFsmExtent::decode(
                &page[off..off + SIFT_FSM_EXTENT_SIZE],
            )?);
        }
        if take == 1 && !entries.is_empty() {
            let item = ext[0];
            let at = entries
                .iter()
                .position(|e| e.start <= item.start)
                .unwrap_or(entries.len());
            entries.insert(at, item);
        } else {
            entries.extend_from_slice(&ext[..take]);
            if take > 1 {
                entries.sort_by_key(|b| std::cmp::Reverse(b.start));
            }
        }
        let mut list_page = Self {
            flags: hdr.flags,
            size_class: hdr.size_class,
            next_blk: hdr.next_blk,
            struct_head: 0,
            entries,
            directory: None,
            raw_pad: hdr.pad,
            page_lsn: 0,
        };
        list_page.encode_into(page, false)?;
        Ok(take)
    }
}

/// Minimal Block 0 metapage view covering the fields read and updated by the FSM.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FsmMetaBlock0 {
    pub common: SiftMetaCommon,
    pub partdir_root_blk: u32,
    pub fsm_meta_blk: u32,
    pub high_water: u32,
    pub meta_slab_end: u32,
    pub last_shrink_at: i64,
    pub shrink_blocked: u16,
    pub page_lsn: u64,
}

impl FsmMetaBlock0 {
    pub fn build_initial(
        am_kind: SiftAmKind,
        format_minor: u16,
        compat_flags: u64,
        ro_compat_flags: u64,
        high_water: u32,
        meta_slab_end: u32,
    ) -> Self {
        Self {
            common: SiftMetaCommon {
                magic: SIFT_MAGIC,
                format_major: SIFT_FORMAT2_MAJOR,
                format_minor,
                am_kind: am_kind as u16,
                struct_size: SIFT_COL_META_WIRE_SIZE as u16,
                crc32c: 0,
                compat_flags,
                ro_compat_flags,
            },
            partdir_root_blk: 2,
            fsm_meta_blk: 1,
            high_water,
            meta_slab_end,
            last_shrink_at: 0,
            shrink_blocked: SiftShrinkBlock::Open as u16,
            page_lsn: 0,
        }
    }

    pub fn decode(page: &[u8; BLCKSZ]) -> Result<Self, SiftError> {
        let reader = open_fsm_reader(
            page,
            SiftPageType::Meta,
            SIFT_COL_META_WIRE_SIZE,
            "Block 0 metapage truncated",
        )?;
        let payload = reader.payload();
        let common = SiftMetaCommon::decode(payload)?;
        if common.magic != SIFT_MAGIC {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block 0 magic 0x{:08x} mismatch", common.magic),
                detail: String::new(),
            });
        }
        Ok(Self {
            common,
            partdir_root_blk: le_u32(payload, SIFT_COL_META_PARTDIR_ROOT_OFF),
            fsm_meta_blk: le_u32(payload, SIFT_COL_META_FSM_BLK_OFF),
            high_water: le_u32(payload, SIFT_COL_META_HIGH_WATER_OFF),
            meta_slab_end: le_u32(payload, SIFT_COL_META_SLAB_END_OFF),
            last_shrink_at: le_i64(payload, SIFT_COL_META_LAST_SHRINK_AT_OFF),
            shrink_blocked: le_u16(payload, SIFT_COL_META_SHRINK_BLOCKED_OFF),
            page_lsn: reader.lsn(),
        })
    }

    /// Writes FSM-owned Block 0 fields into `page` and reseals `SiftMetaCommon.crc32c`.
    pub(crate) fn write_into(
        &self,
        page: &mut [u8; BLCKSZ],
        full_init: bool,
    ) -> Result<u32, SiftError> {
        let mut pw = if full_init {
            PageWriter::init(page, SiftPageType::Meta, 0, 0)
        } else {
            PageWriter::from_existing(page)?
        };
        let struct_size = usize::from(self.common.struct_size).max(SIFT_COL_META_WIRE_SIZE);
        pw.set_used(struct_size)?;
        {
            let area = pw.payload_area_mut();
            self.common.encode(&mut area[..SiftMetaCommon::WIRE_SIZE])?;
            put_le_u32(area, SIFT_COL_META_PARTDIR_ROOT_OFF, self.partdir_root_blk);
            put_le_u32(area, SIFT_COL_META_FSM_BLK_OFF, self.fsm_meta_blk);
            put_le_u32(area, SIFT_COL_META_HIGH_WATER_OFF, self.high_water);
            put_le_u32(area, SIFT_COL_META_SLAB_END_OFF, self.meta_slab_end);
            put_le_i64(area, SIFT_COL_META_LAST_SHRINK_AT_OFF, self.last_shrink_at);
            put_le_u16(area, SIFT_COL_META_SHRINK_BLOCKED_OFF, self.shrink_blocked);
        }
        pw.seal_meta(struct_size)
    }
}

fn open_fsm_reader<'a>(
    page: &'a [u8; BLCKSZ],
    page_type: SiftPageType,
    min_len: usize,
    msg: &str,
) -> Result<PageReader<'a>, SiftError> {
    let reader = PageReader::open(page)?;
    reader.expect(page_type, 0, 0)?;
    let payload_len = reader.payload().len();
    if payload_len < min_len {
        return Err(SiftError::CorruptIndex {
            msg: msg.to_owned(),
            detail: format!("payload length {payload_len} < {min_len}"),
        });
    }
    Ok(reader)
}

fn open_fsm_writer<'a>(
    page: &'a mut [u8; BLCKSZ],
    page_type: SiftPageType,
    full_init: bool,
    used: usize,
    trailer_upper: Option<usize>,
) -> Result<PageWriter<'a>, SiftError> {
    let mut pw = if full_init {
        PageWriter::init(page, page_type, 0, 0)
    } else {
        PageWriter::from_existing(page)?
    };
    let prev_used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
    pw.set_used(used)?;
    if let Some(upper) = trailer_upper {
        pw.set_fsm_trailer_upper(upper)?;
        if prev_used > used {
            let clear_end = prev_used.min(upper - SIFT_PAGE_DATA_OFFSET);
            pw.payload_area_mut()[used..clear_end].fill(0);
        }
    } else if prev_used > used {
        pw.payload_area_mut()[used..prev_used].fill(0);
    }
    Ok(pw)
}
