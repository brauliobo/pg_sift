//! Block 0 Metapage (`MetaPage`) lifecycle, capability negotiation (bits `0..63`),
//! inline partition summary cache (`MINL`, zero extra reads for `<= 16` partitions),
//! optional `SiftOwnerRoot` and tail synopsis preservation, `manifest_version` bump,
//! and generation / partition-ID counters via `XlogGuard` + `SiftPageValidator`.

use sift_f2_wire::caps::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PARTITIONED, SIFT_COMPAT_TIME_BOUNDS, SIFT_F2_FMT_2_4,
    SIFT_F21_DERIVED_INDEX, SIFT_F24_COMPAT_BASE, SIFT_F24_COMPAT_MASK, SIFT_F25_COMPAT_MASK,
    SIFT_FORMAT2_MAJOR, SIFT_FORMAT2_MINOR, SIFT_MAGIC, SIFT_META_TAIL_SYNOPSIS_MASK,
    SIFT_ROCOMPAT_META_INLINE, SiftAmKind, SiftMetaCommon, f24_ext_write_allowed,
    f25_write_allowed, sift_f2_check_caps, validate_meta_common,
};
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_PAYLOAD, SIFT_PART_ID_ANY, SiftPageType,
};
use sift_host::{BlockNo, CommitProof, Host, RelHandle, SiftError, SiftPageValidator, XlogGuard};

use crate::wire::{
    SIFT_COL_META_SIZE, SIFT_FIRST_SLAB_BLKNO, SIFT_META_INLINE_HDR_SIZE, SIFT_META_INLINE_MAGIC,
    SIFT_META_INLINE_MAX_PARTS, SIFT_META_INLINE_VERSION, SIFT_OWNER_HEIGHT, SIFT_OWNER_LAYOUT,
    SIFT_OWNER_ROOT_SIZE, SIFT_PARTDIR_MAX_LEVEL, SIFT_PARTENTRY_SIZE, SiftColMetaPageData,
    SiftMetaInlineHeader, SiftOwnerRoot, SiftPartitionEntry,
};

/// Capability negotiation policy honoring `sift.format_write_ceiling` and
/// `sift.format_24_compat` (`base` vs `latest`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WriteFormatPolicy {
    pub write_ceiling: u16,
    pub format_24_compat: i32,
}

impl Default for WriteFormatPolicy {
    fn default() -> Self {
        Self {
            write_ceiling: SIFT_FORMAT2_MINOR,
            format_24_compat: 1, // SIFT_F24_COMPAT_LATEST
        }
    }
}

impl WriteFormatPolicy {
    /// Checks whether a proposed `(target_minor, add_compat_flags)` is allowed by this policy.
    pub fn validate_upgrade(
        &self,
        current_minor: u16,
        target_minor: u16,
        add_compat_flags: u64,
    ) -> Result<u16, SiftError> {
        let effective_minor = current_minor.max(target_minor);
        if effective_minor > self.write_ceiling {
            return Err(SiftError::unsupported(
                format!(
                    "target format minor 2.{effective_minor} exceeds write ceiling 2.{}",
                    self.write_ceiling
                ),
                "Raise sift.format_write_ceiling before enabling newer format features.",
            ));
        }
        if (add_compat_flags & SIFT_F25_COMPAT_MASK) != 0
            && !f25_write_allowed(self.write_ceiling, effective_minor)
        {
            return Err(SiftError::unsupported(
                "Format 2.5 capability bits disallowed by write ceiling",
                "Set sift.format_write_ceiling to 2.5 before writing Format 2.5 features.",
            ));
        }
        if (add_compat_flags & SIFT_F24_COMPAT_MASK) != 0
            && self.format_24_compat <= SIFT_F24_COMPAT_BASE
            && !f24_ext_write_allowed(self.write_ceiling, self.format_24_compat)
        {
            let ext_bits = sift_f2_wire::caps::SIFT_F24_MERGEABLE_STATS
                | sift_f2_wire::caps::SIFT_F24_FSM_STRUCT_HEAD
                | sift_f2_wire::caps::SIFT_F24_PREAGG_CELL_COUNTS
                | sift_f2_wire::caps::SIFT_F24_PLANNER_COST_SYNOPSIS
                | sift_f2_wire::caps::SIFT_F24_SCOPE_ABSORBED;
            if (add_compat_flags & ext_bits) != 0 {
                return Err(SiftError::unsupported(
                    "Format 2.4 extended capability bits disallowed under base compatibility",
                    "Set sift.format_24_compat to 'latest' to write Format 2.4 extended features.",
                ));
            }
        }
        sift_f2_check_caps(
            SIFT_FORMAT2_MAJOR,
            effective_minor,
            add_compat_flags,
            0,
            true,
        )?;
        Ok(effective_minor)
    }

    /// Returns whether an automatic upgrade of `current_minor` to 2.4 is permitted.
    #[inline]
    pub const fn can_upgrade_to_24(&self, current_minor: u16) -> bool {
        current_minor < SIFT_F2_FMT_2_4 && self.write_ceiling >= SIFT_F2_FMT_2_4
    }

    /// Returns whether Format 2.5 features are permitted.
    #[inline]
    pub const fn allows_25(&self, current_minor: u16) -> bool {
        f25_write_allowed(self.write_ceiling, current_minor)
    }
}

/// Decoded Block 0 metapage including optional `SiftOwnerRoot`, `MINL` inline
/// partition entries, and optional Block 0 tail synopsis (`PCSY`/`CPSY`/`SPSY`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetaPage {
    pub data: SiftColMetaPageData,
    pub owner_root: Option<SiftOwnerRoot>,
    pub inline_entries: Option<Vec<SiftPartitionEntry>>,
    pub tail_synopsis: Vec<u8>,
    pub page_lsn: u64,
}

impl MetaPage {
    /// Builds a fresh Format 2 Block 0 metapage struct for a new relation.
    pub fn build_initial(
        am_kind: SiftAmKind,
        format_minor: u16,
        compat_flags: u64,
        ro_compat_flags: u64,
        schema_hash: u32,
        state_flags: u32,
        initial_entry: SiftPartitionEntry,
    ) -> Result<Self, SiftError> {
        let mut compat = compat_flags | SIFT_COMPAT_PARTITIONED | SIFT_COMPAT_TIME_BOUNDS;
        if am_kind.is_derived() {
            compat |= SIFT_F21_DERIVED_INDEX;
        }
        let ro_compat = ro_compat_flags | SIFT_ROCOMPAT_META_INLINE;
        sift_f2_check_caps(SIFT_FORMAT2_MAJOR, format_minor, compat, ro_compat, true)?;

        let owner_root = if (compat & SIFT_COMPAT_PACK_OWNERS) != 0 {
            Some(SiftOwnerRoot::empty())
        } else {
            None
        };
        let mut data = SiftColMetaPageData {
            common: SiftMetaCommon {
                magic: SIFT_MAGIC,
                format_major: SIFT_FORMAT2_MAJOR,
                format_minor,
                am_kind: am_kind as u16,
                struct_size: SIFT_COL_META_SIZE as u16,
                crc32c: 0,
                compat_flags: compat,
                ro_compat_flags: ro_compat,
            },
            schema_hash,
            state_flags,
            ..SiftColMetaPageData::default()
        };
        data.partdir_root_blk = SIFT_FIRST_SLAB_BLKNO;
        data.partdir_level = 0;
        data.fsm_meta_blk = SIFT_FSM_BLKNO;
        data.npartitions = 1;
        data.next_part_id = 2;
        data.next_gen = 1;
        data.manifest_version = 1;

        let mut meta = Self {
            data,
            owner_root,
            inline_entries: None,
            tail_synopsis: Vec::new(),
            page_lsn: 0,
        };
        meta.set_inline_entries(Some(vec![initial_entry]))?;
        Ok(meta)
    }

    /// Reads and validates Block 0 from `host`.
    pub fn read<H: Host>(
        host: &H,
        rel: RelHandle,
        expected_am: Option<SiftAmKind>,
        for_write: bool,
    ) -> Result<Self, SiftError> {
        let mut page = [0u8; BLCKSZ];
        host.read_page(rel, SIFT_METAPAGE_BLKNO, &mut page)?;
        Self::decode(&page, expected_am, for_write)
    }

    /// Decodes and validates a full 8 KiB Block 0 page image matching `sift_col_meta_validate`.
    pub fn decode(
        page: &[u8; BLCKSZ],
        expected_am: Option<SiftAmKind>,
        for_write: bool,
    ) -> Result<Self, SiftError> {
        let reader = PageReader::open(page)?;
        reader.expect(SiftPageType::Meta, 0, 0)?;
        let payload = reader.payload();

        let am = match expected_am {
            Some(am) => am,
            None => {
                if payload.len() < SiftMetaCommon::WIRE_SIZE {
                    return Err(SiftError::CorruptIndex {
                        msg: "Block 0 is not a metapage.".to_owned(),
                        detail: format!("payload length {} is truncated", payload.len()),
                    });
                }
                let raw_am = crate::le::u16_at(payload, 8);
                SiftAmKind::from_u16(raw_am).ok_or_else(|| SiftError::CorruptIndex {
                    msg: format!("unknown SiftAmKind {raw_am} on Block 0"),
                    detail: String::new(),
                })?
            }
        };

        let _common = validate_meta_common(payload, am, SIFT_COL_META_SIZE, for_write)?;
        let data = SiftColMetaPageData::decode(payload)?;
        let struct_size = usize::from(data.common.struct_size);

        // Optional 16 B SiftOwnerRoot immediately after SiftColMetaPageData.
        let owner_root = if (data.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
            let base_end = data.base_size();
            if struct_size < base_end {
                return Err(SiftError::CorruptIndex {
                    msg: "The packed ownership root is invalid.".to_owned(),
                    detail: format!("struct_size={struct_size}, base_end={base_end}"),
                });
            }
            let root =
                SiftOwnerRoot::decode(&payload[SIFT_COL_META_SIZE..SIFT_COL_META_SIZE + 16])?;
            let root_blk_invalid = root.blk == 0 || root.blk == BlockNo::INVALID.as_u32();
            if root.layout != SIFT_OWNER_LAYOUT
                || root.height != SIFT_OWNER_HEIGHT
                || root.reserved != 0
                || (root_blk_invalid && root.generation != 0)
                || (!root_blk_invalid
                    && (root.generation == 0
                        || root.blk < SIFT_FIRST_SLAB_BLKNO
                        || root.blk >= data.high_water))
            {
                return Err(SiftError::CorruptIndex {
                    msg: "The packed ownership root is invalid.".to_owned(),
                    detail: format!(
                        "blk={} gen={} height={}",
                        root.blk, root.generation, root.height
                    ),
                });
            }
            Some(root)
        } else {
            None
        };

        // Optional inline partition summary (MINL).
        let inline_entries = if data.inline_len == 0 {
            if data.inline_off != 0 {
                return Err(SiftError::CorruptIndex {
                    msg: "The absent inline summary has a nonzero offset.".to_owned(),
                    detail: format!("inline_off={}", data.inline_off),
                });
            }
            None
        } else {
            let fixed = data.fixed_size();
            let off = usize::from(data.inline_off);
            let len = usize::from(data.inline_len);
            let end = off + len;
            if (data.common.ro_compat_flags & SIFT_ROCOMPAT_META_INLINE) == 0
                || off != fixed
                || struct_size < end
                || len < SIFT_META_INLINE_HDR_SIZE
            {
                return Err(SiftError::CorruptIndex {
                    msg: "The inline summary offset or length is invalid.".to_owned(),
                    detail: format!("off={off} len={len} fixed={fixed} struct_size={struct_size}"),
                });
            }
            let hdr = SiftMetaInlineHeader::decode(&payload[off..off + SIFT_META_INLINE_HDR_SIZE])?;
            let n = usize::from(hdr.n_inline_parts);
            let expect_len = SIFT_META_INLINE_HDR_SIZE + n * SIFT_PARTENTRY_SIZE;
            if hdr.magic != SIFT_META_INLINE_MAGIC
                || hdr.version != SIFT_META_INLINE_VERSION
                || hdr.parts_off != SIFT_META_INLINE_HDR_SIZE as u32
                || n > SIFT_META_INLINE_MAX_PARTS
                || len != expect_len
                || n as u32 != data.npartitions
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "The inline summary of the metapage is damaged ({len} bytes at {off}, {n} partitions of {}).",
                        data.npartitions
                    ),
                    detail: String::new(),
                });
            }
            let mut entries = Vec::with_capacity(n);
            let base = off + SIFT_META_INLINE_HDR_SIZE;
            for i in 0..n {
                let start = base + i * SIFT_PARTENTRY_SIZE;
                entries.push(SiftPartitionEntry::decode(
                    &payload[start..start + SIFT_PARTENTRY_SIZE],
                )?);
            }
            Some(entries)
        };

        // Anchor bounds validation matching `sift_col_meta_validate`.
        if data.partdir_level > SIFT_PARTDIR_MAX_LEVEL
            || data.fsm_meta_blk != SIFT_FSM_BLKNO
            || data.high_water < SIFT_FIRST_SLAB_BLKNO
            || data.meta_slab_end > data.high_water
            || data.partdir_root_blk == BlockNo::INVALID.as_u32()
            || data.partdir_root_blk >= data.high_water
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The metapage anchors are out of range (partition directory {} at level {}, allocator {}, high water {}).",
                    data.partdir_root_blk, data.partdir_level, data.fsm_meta_blk, data.high_water
                ),
                detail: String::new(),
            });
        }
        if am.is_derived() {
            let bad = (data.common.compat_flags & SIFT_F21_DERIVED_INDEX) == 0
                || if data.derived_link_blk == BlockNo::INVALID.as_u32() {
                    data.nderived_links != 0 || data.derived_link_gen != 0
                } else {
                    data.derived_link_blk >= data.high_water || data.derived_link_gen == 0
                };
            if bad {
                return Err(SiftError::CorruptIndex {
                    msg: "The derived link ledger anchor is invalid.".to_owned(),
                    detail: String::new(),
                });
            }
        } else if data.derived_link_blk != BlockNo::INVALID.as_u32()
            || data.nderived_links != 0
            || data.derived_link_gen != 0
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The derived link ledger anchor is set on a non-derived relation ({} links, ledger {}).",
                    data.nderived_links, data.derived_link_blk
                ),
                detail: String::new(),
            });
        }
        if data.jrnl_blk != BlockNo::INVALID.as_u32() && data.jrnl_blk >= data.high_water {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "The key journal anchor is out of range (block {}, high water {}).",
                    data.jrnl_blk, data.high_water
                ),
                detail: String::new(),
            });
        }

        // Optional trailing planner synopsis or preserved legacy tail bytes.
        let base_end = data.base_size();
        let tail_synopsis = if struct_size > base_end {
            payload[base_end..struct_size].to_vec()
        } else {
            Vec::new()
        };

        Ok(Self {
            data,
            owner_root,
            inline_entries,
            tail_synopsis,
            page_lsn: reader.lsn(),
        })
    }

    /// Sets or clears the Block 0 `MINL` inline summary (`sift_col_meta_set_inline`).
    /// Automatically clears the inline summary if `entries.len() > 16`.
    pub fn set_inline_entries(
        &mut self,
        entries: Option<Vec<SiftPartitionEntry>>,
    ) -> Result<(), SiftError> {
        let fixed = self.data.fixed_size();
        match entries {
            Some(ents) if !ents.is_empty() && ents.len() <= SIFT_META_INLINE_MAX_PARTS => {
                let len = SIFT_META_INLINE_HDR_SIZE + ents.len() * SIFT_PARTENTRY_SIZE;
                let total = fixed + len + self.tail_synopsis.len();
                if total > SIFT_PAGE_PAYLOAD {
                    // Drop tail synopsis if needed or fall back to non-inline.
                    self.inline_entries = None;
                    self.data.inline_off = 0;
                    self.data.inline_len = 0;
                    self.data.common.struct_size = (fixed + self.tail_synopsis.len()) as u16;
                    return Ok(());
                }
                self.data.common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
                self.data.inline_off = fixed as u16;
                self.data.inline_len = len as u16;
                self.data.common.struct_size = total as u16;
                self.inline_entries = Some(ents);
                Ok(())
            }
            _ => {
                self.inline_entries = None;
                self.data.inline_off = 0;
                self.data.inline_len = 0;
                self.data.common.struct_size = (fixed + self.tail_synopsis.len()) as u16;
                Ok(())
            }
        }
    }

    /// Sets or replaces the optional Block 0 tail synopsis (`PCSY` / `CPSY` / `SPSY`)
    /// and updates the mutually-exclusive tail capability bit.
    pub fn set_tail_synopsis(
        &mut self,
        flag_bit: u64,
        tail_bytes: Vec<u8>,
    ) -> Result<(), SiftError> {
        if flag_bit != 0 && (flag_bit & !SIFT_META_TAIL_SYNOPSIS_MASK) != 0 {
            return Err(SiftError::InvalidParam {
                msg: format!("flag 0x{flag_bit:x} is not a Block 0 tail synopsis bit"),
            });
        }
        let base = self.data.base_size();
        if base + tail_bytes.len() > SIFT_PAGE_PAYLOAD {
            return Err(SiftError::limit(
                format!(
                    "Block 0 tail synopsis ({} bytes) exceeds page payload",
                    tail_bytes.len()
                ),
                "Drop inline summary or reduce synopsis size to fit Block 0.",
            ));
        }
        self.data.common.compat_flags =
            (self.data.common.compat_flags & !SIFT_META_TAIL_SYNOPSIS_MASK) | flag_bit;
        self.tail_synopsis = tail_bytes;
        self.data.common.struct_size = (base + self.tail_synopsis.len()) as u16;
        Ok(())
    }

    /// Enables `SIFT_COMPAT_PACK_OWNERS` and attaches an initial empty `SiftOwnerRoot` if absent.
    pub fn enable_pack_owners(&mut self) -> Result<(), SiftError> {
        if self.owner_root.is_none() {
            self.data.common.compat_flags |= SIFT_COMPAT_PACK_OWNERS;
            self.owner_root = Some(SiftOwnerRoot::empty());
            let entries = self.inline_entries.take();
            self.set_inline_entries(entries)?;
        }
        Ok(())
    }

    /// Encodes and seals this `MetaPage` into an 8 KiB Block 0 page buffer.
    /// Zeroes any shrunk bytes between the new `pd_lower` and previous `pd_lower`
    /// so `SiftPageValidator` (`sift_page_write_violation`) always succeeds on delta commits.
    pub fn encode_into(&self, page: &mut [u8; BLCKSZ], full_init: bool) -> Result<u32, SiftError> {
        let fixed = self.data.fixed_size();
        let inline_len = match &self.inline_entries {
            Some(ents) => SIFT_META_INLINE_HDR_SIZE + ents.len() * SIFT_PARTENTRY_SIZE,
            None => 0,
        };
        let struct_size = fixed + inline_len + self.tail_synopsis.len();
        if struct_size > SIFT_PAGE_PAYLOAD {
            return Err(SiftError::InvalidParam {
                msg: format!("MetaPage struct_size {struct_size} exceeds {SIFT_PAGE_PAYLOAD}"),
            });
        }

        let mut pw = if full_init {
            PageWriter::init(page, SiftPageType::Meta, 0, 0)
        } else {
            PageWriter::from_existing(page)?
        };
        let prev_used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
        pw.set_used(struct_size)?;
        if prev_used > struct_size {
            pw.payload_area_mut()[struct_size..prev_used].fill(0);
        }

        let mut meta_copy = self.data.clone();
        meta_copy.common.struct_size = struct_size as u16;
        if inline_len > 0 {
            meta_copy.inline_off = fixed as u16;
            meta_copy.inline_len = inline_len as u16;
            meta_copy.common.ro_compat_flags |= SIFT_ROCOMPAT_META_INLINE;
        } else {
            meta_copy.inline_off = 0;
            meta_copy.inline_len = 0;
        }

        {
            let area = pw.payload_area_mut();
            meta_copy.encode(&mut area[..SIFT_COL_META_SIZE])?;
            if let Some(root) = &self.owner_root {
                root.encode(
                    &mut area[SIFT_COL_META_SIZE..SIFT_COL_META_SIZE + SIFT_OWNER_ROOT_SIZE],
                )?;
            }
            if let Some(ents) = &self.inline_entries {
                let hdr = SiftMetaInlineHeader::for_parts(ents.len() as u16);
                hdr.encode(&mut area[fixed..fixed + SIFT_META_INLINE_HDR_SIZE])?;
                let base = fixed + SIFT_META_INLINE_HDR_SIZE;
                for (i, e) in ents.iter().enumerate() {
                    let off = base + i * SIFT_PARTENTRY_SIZE;
                    e.encode(&mut area[off..off + SIFT_PARTENTRY_SIZE])?;
                }
            }
            if !self.tail_synopsis.is_empty() {
                let start = fixed + inline_len;
                area[start..start + self.tail_synopsis.len()].copy_from_slice(&self.tail_synopsis);
            }
        }
        pw.seal_meta(struct_size)
    }

    /// Commits a delta update to Block 0 via `XlogGuard` + `SiftPageValidator`.
    pub fn write_delta<H: Host>(&self, host: &H, rel: RelHandle) -> Result<CommitProof, SiftError> {
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        self.encode_into(tx.page_mut(slot), false)?;
        tx.commit(&SiftPageValidator)
    }

    /// Reserves `n` monotonic generations from Block 0 (`sift_manifest_new_gen`).
    pub fn reserve_gens<H: Host>(
        host: &H,
        rel: RelHandle,
        n: u32,
    ) -> Result<(u64, CommitProof), SiftError> {
        if n == 0 {
            return Err(SiftError::InvalidParam {
                msg: "reserve_gens count must be positive".to_owned(),
            });
        }
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = Self::decode(tx.page(slot), None, true)?;
        let first = meta.data.next_gen;
        meta.data.next_gen = first
            .checked_add(u64::from(n))
            .ok_or_else(|| SiftError::limit("generation counter exhausted", "REINDEX relation."))?;
        meta.encode_into(tx.page_mut(slot), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        Ok((first, proof))
    }

    /// Reserves `n` monotonic partition IDs from Block 0 (`sift_manifest_new_part_ids`).
    pub fn reserve_part_ids<H: Host>(
        host: &H,
        rel: RelHandle,
        n: u32,
    ) -> Result<(u64, CommitProof), SiftError> {
        if n == 0 {
            return Err(SiftError::InvalidParam {
                msg: "reserve_part_ids count must be positive".to_owned(),
            });
        }
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = Self::decode(tx.page(slot), None, true)?;
        let first = meta.data.next_part_id;
        let max_id = u64::from(SIFT_PART_ID_ANY);
        if first >= max_id || u64::from(n) > max_id - first {
            return Err(SiftError::limit(
                "partition IDs exhausted",
                "Rebuild the relation to allocate new partition IDs.",
            ));
        }
        meta.data.next_part_id = first + u64::from(n);
        meta.encode_into(tx.page_mut(slot), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        Ok((first, proof))
    }

    /// Monotonically upgrades `format_minor` and ORs `add_compat_flags` in one WAL record
    /// (`sift_col_meta_upgrade_minor`), respecting [`WriteFormatPolicy`].
    pub fn upgrade_minor<H: Host>(
        host: &H,
        rel: RelHandle,
        target_minor: u16,
        add_compat_flags: u64,
        policy: &WriteFormatPolicy,
    ) -> Result<Option<CommitProof>, SiftError> {
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = Self::decode(tx.page(slot), None, true)?;
        let new_minor = policy.validate_upgrade(
            meta.data.common.format_minor,
            target_minor,
            add_compat_flags,
        )?;
        let new_compat = meta.data.common.compat_flags | add_compat_flags;
        if new_minor == meta.data.common.format_minor && new_compat == meta.data.common.compat_flags
        {
            tx.abort();
            return Ok(None);
        }
        meta.data.common.format_minor = new_minor;
        meta.data.common.compat_flags = new_compat;
        meta.encode_into(tx.page_mut(slot), false)?;
        Ok(Some(tx.commit(&SiftPageValidator)?))
    }

    /// Updates `schema_hash` in place (`sift_col_meta_set_schema_hash`).
    pub fn set_schema_hash<H: Host>(
        host: &H,
        rel: RelHandle,
        schema_hash: u32,
    ) -> Result<CommitProof, SiftError> {
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = Self::decode(tx.page(slot), None, true)?;
        meta.data.schema_hash = schema_hash;
        meta.encode_into(tx.page_mut(slot), false)?;
        tx.commit(&SiftPageValidator)
    }

    /// Bumps `manifest_version` on Block 0 in one WAL record.
    pub fn bump_manifest_version<H: Host>(
        host: &H,
        rel: RelHandle,
    ) -> Result<(u64, CommitProof), SiftError> {
        let mut tx = XlogGuard::start(host, rel)?;
        let slot = tx.register_delta(BlockNo::META)?;
        let mut meta = Self::decode(tx.page(slot), None, true)?;
        meta.data.manifest_version =
            meta.data.manifest_version.checked_add(1).ok_or_else(|| {
                SiftError::limit("manifest_version overflow", "REINDEX relation.")
            })?;
        let ver = meta.data.manifest_version;
        meta.encode_into(tx.page_mut(slot), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        Ok((ver, proof))
    }
}

/// Computes the CRC32C of a Format 2 page payload and trailer (`meta.c:page_payload_crc`).
pub fn page_payload_crc_buf(page: &[u8; BLCKSZ]) -> u32 {
    use sift_f2_wire::page::{Crc32cHasher, SIFT_PAGE_CRC_FROM, SIFT_PAGE_DATA_OFFSET};
    let lower = u16::from_ne_bytes([page[12], page[13]]) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    let used = lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
    let mut h = Crc32cHasher::new();
    if used >= SIFT_PAGE_CRC_FROM && SIFT_PAGE_DATA_OFFSET + used <= BLCKSZ {
        h.update(&page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..SIFT_PAGE_DATA_OFFSET + used]);
    }
    if upper <= special && special <= BLCKSZ {
        h.update(&page[upper..special]);
    }
    h.finalize()
}

/// Seals a Format 2 page checksum in-place (`meta.c:sift_page_seal`).
pub fn page_seal_buf(page: &mut [u8; BLCKSZ]) {
    use sift_f2_wire::page::{SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET};
    let crc = page_payload_crc_buf(page);
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    page[off..off + 4].copy_from_slice(&crc.to_ne_bytes());
}

/// Verifies a Format 2 page checksum (`meta.c:sift_page_sum_ok`).
pub fn page_sum_ok_buf(page: &[u8; BLCKSZ]) -> bool {
    use sift_f2_wire::page::{SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET};
    let lower = u16::from_ne_bytes([page[12], page[13]]) as usize;
    let used = lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
    if used < SIFT_PAGE_CRC_FROM {
        return false;
    }
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    let stored = u32::from_ne_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]);
    stored == page_payload_crc_buf(page)
}

/// Seals Block 0 metapage `struct_size`, `pd_lower`, and `crc32c` (`meta.c:sift_meta_seal`).
pub fn meta_seal_buf(page: &mut [u8; BLCKSZ], struct_size: usize) {
    use core::mem::offset_of;
    use sift_f2_wire::caps::{SIFT_META_CRC_FROM, SiftMetaCommon};
    use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, crc32c};
    let lower = (SIFT_PAGE_DATA_OFFSET + struct_size) as u16;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
    let ss_off = SIFT_PAGE_DATA_OFFSET + offset_of!(SiftMetaCommon, struct_size);
    page[ss_off..ss_off + 2].copy_from_slice(&(struct_size as u16).to_ne_bytes());
    let crc = crc32c(
        &page[SIFT_PAGE_DATA_OFFSET + SIFT_META_CRC_FROM..SIFT_PAGE_DATA_OFFSET + struct_size],
    );
    let crc_off = SIFT_PAGE_DATA_OFFSET + offset_of!(SiftMetaCommon, crc32c);
    page[crc_off..crc_off + 4].copy_from_slice(&crc.to_ne_bytes());
}

/// Checks metapage `compat_flags` and `ro_compat_flags` (`meta.c:sift_meta_check_compat`).
pub fn check_compat_flags(
    compat_flags: u64,
    ro_compat_flags: u64,
    known_compat: u64,
    known_ro_compat: u64,
    for_write: bool,
) -> Result<(), SiftError> {
    let unknown_compat = compat_flags & !known_compat;
    if unknown_compat != 0 {
        return Err(SiftError::Unsupported {
            msg: "needs features this pg_sift does not have".to_owned(),
            detail: format!("Required feature bits 0x{unknown_compat:x} are unknown."),
            hint: "Install the pg_sift release that wrote the index.".to_owned(),
        });
    }
    let unknown_ro = ro_compat_flags & !known_ro_compat;
    if for_write && unknown_ro != 0 {
        return Err(SiftError::Unsupported {
            msg: "can be read but not written by this pg_sift".to_owned(),
            detail: format!("Write-protected feature bits 0x{unknown_ro:x} are unknown."),
            hint: "Install the pg_sift release that wrote the index.".to_owned(),
        });
    }
    Ok(())
}
