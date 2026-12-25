//! Authoritative binary wire codecs for `SIFT_PT_TIERDIR` (`TRDR`),
//! `SiftTierPartRef` (96 B), and `.siftpart` v1 (`SFP2`/`SFPF`) & Format 2.4
//! v2 (`SFR2`/`SF2T`/`SF2I`, compat bit 49 `SIFT_F24_REMOTE_OBJECT_V2`).
//!
//! Matches `src/core/f2/tier.{h,c}` and `src/col/f2/tier/{tier.h,obj.c,io.c}`
//! byte-for-byte.

use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};

use crate::crypto::crc32c_extend;
use crate::{TierError, TierResult, le};

// ---------------------------------------------------------------------------
// Tier Directory (`core/f2/tier.h`, `SIFT_PT_TIERDIR = 45`)
// ---------------------------------------------------------------------------

pub const SIFT_TIERDIR_MAGIC: u32 = 0x5452_4452; // "TRDR"
pub const SIFT_TIERDIR_VERSION: u16 = 1;
pub const SIFT_TIERDIR_HDR_SIZE: usize = 32;
pub const SIFT_TIERDIR_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_TIERDIR_HDR_SIZE) / TierPartRef::WIRE_SIZE;

const _: () = assert!(SIFT_TIERDIR_CAP == 84);

/// `SiftTierPartRef.flags` bits.
pub const SIFT_TIER_REMOTE_ONLY: u32 = 1 << 0;
pub const SIFT_TIER_LOCAL_CACHE: u32 = 1 << 1;
pub const SIFT_TIER_DELETE_PENDING: u32 = 1 << 2;
pub const SIFT_TIER_OBJ_V2: u32 = 1 << 3;

pub const SIFT_TIER_KNOWN_FLAGS: u32 =
    SIFT_TIER_REMOTE_ONLY | SIFT_TIER_LOCAL_CACHE | SIFT_TIER_DELETE_PENDING | SIFT_TIER_OBJ_V2;

pub const SIFT_TIER_DELETE_GRACE_US: i64 = 3600 * 1_000_000;
pub const SIFT_TIER_MAX_REFS: u32 = 16_777_216;

// ---------------------------------------------------------------------------
// `.siftpart` v1 & v2 constants (`col/f2/tier/tier.h`)
// ---------------------------------------------------------------------------

pub const SIFT_REMOTE_PART_MAGIC: u32 = 0x5346_5032; // "SFP2"
pub const SIFT_REMOTE_FOOTER_MAGIC: u32 = 0x5346_5046; // "SFPF"
pub const SIFT_REMOTE_PART_VERSION: u16 = 1;
pub const SIFT_REMOTE_PART_VERSION_V2: u16 = 2;

pub const SIFT_REMOTE_V2_ROOT_MAGIC: u32 = 0x5346_5232; // "SFR2"
pub const SIFT_REMOTE_TRAILER_V2_MAGIC: u32 = 0x5346_3254; // "SF2T"
pub const SIFT_REMOTE_IDX_BLK_MAGIC: u32 = 0x5346_3249; // "SF2I"

pub const SIFT_REMOTE_V2_ROOT_MAX: u32 = 65_536;
pub const SIFT_REMOTE_V2_INLINE_RANGES: u32 = 2048;
pub const SIFT_REMOTE_V2_LEAF_RANGES: u32 = 2048;
pub const SIFT_REMOTE_V2_INT_FANOUT: u32 = 1536;
pub const SIFT_REMOTE_V2_MAX_LEVELS: u16 = 3;

pub const SIFT_TIER_MAX_RUN_BYTES: u32 = 16 << 20;
pub const SIFT_TIER_SINGLE_PUT_MAX: u64 = 5u64 << 30;
pub const SIFT_REMOTE_MAX_BYTES: u64 = 5u64 << 40;
pub const SIFT_REMOTE_MAX_RANGES_BASE: u32 = 1 << 24;

// ---------------------------------------------------------------------------
// `SiftTierRefV2` (24 B) & `SiftTierPartRef` (96 B)
// ---------------------------------------------------------------------------

/// 24-byte Format 2.4 v2 bounded metadata root locator (`SiftTierRefV2`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TierRefV2 {
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}

impl TierRefV2 {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.root_off);
        le::put_u32_at(dst, 8, self.root_len);
        le::put_u32_at(dst, 12, self.root_crc32c);
        le::put_u64_at(dst, 16, self.root_digest);
    }

    pub fn decode(src: &[u8]) -> Self {
        Self {
            root_off: le::u64_at(src, 0),
            root_len: le::u32_at(src, 8),
            root_crc32c: le::u32_at(src, 12),
            root_digest: le::u64_at(src, 16),
        }
    }
}

/// Tail 24 bytes of `SiftTierPartRef`: v1 ETag or v2 bounded root locator.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierRefTail {
    BaseEtag([u8; 24]),
    V2(TierRefV2),
}

impl Default for TierRefTail {
    fn default() -> Self {
        Self::BaseEtag([0u8; 24])
    }
}

/// 96-byte tier directory entry mirroring `SiftTierPartRef`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TierPartRef {
    pub part_gen: u64,
    pub part_id: u32,
    pub flags: u32,
    pub byte_len: u64,
    pub header_len: u32,
    pub stream_crc32c: u32,
    pub obj_hash: [u64; 2],
    pub policy_id: u32,
    pub rel_number: u32,
    pub tiered_at: i64,
    pub expires_at: i64,
    pub tail: TierRefTail,
}

impl TierPartRef {
    pub const WIRE_SIZE: usize = 96;

    #[inline]
    pub const fn is_v2(&self) -> bool {
        (self.flags & SIFT_TIER_OBJ_V2) != 0
    }

    #[inline]
    pub const fn v2(&self) -> Option<TierRefV2> {
        match self.tail {
            TierRefTail::V2(v) => Some(v),
            TierRefTail::BaseEtag(_) => None,
        }
    }

    pub fn etag_str(&self) -> Option<&str> {
        match &self.tail {
            TierRefTail::BaseEtag(raw) => {
                let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                core::str::from_utf8(&raw[..len]).ok()
            }
            TierRefTail::V2(_) => None,
        }
    }

    /// Marks the ref `SIFT_TIER_DELETE_PENDING` with `expires_at = now + grace_us`
    /// (`sift_tier_ref_expire`).
    pub fn expire(&self, now: i64, grace_us: i64) -> Self {
        let mut out = *self;
        out.flags |= SIFT_TIER_DELETE_PENDING;
        out.expires_at = now.saturating_add(grace_us);
        out
    }

    pub fn encode(&self, dst: &mut [u8]) -> TierResult<()> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(TierError::arg("TierPartRef buffer too short"));
        }
        le::put_u64_at(dst, 0, self.part_gen);
        le::put_u32_at(dst, 8, self.part_id);
        le::put_u32_at(dst, 12, self.flags);
        le::put_u64_at(dst, 16, self.byte_len);
        le::put_u32_at(dst, 24, self.header_len);
        le::put_u32_at(dst, 28, self.stream_crc32c);
        le::put_u64_at(dst, 32, self.obj_hash[0]);
        le::put_u64_at(dst, 40, self.obj_hash[1]);
        le::put_u32_at(dst, 48, self.policy_id);
        le::put_u32_at(dst, 52, self.rel_number);
        le::put_i64_at(dst, 56, self.tiered_at);
        le::put_i64_at(dst, 64, self.expires_at);
        match self.tail {
            TierRefTail::BaseEtag(etag) => dst[72..96].copy_from_slice(&etag),
            TierRefTail::V2(v2) => v2.encode(&mut dst[72..96]),
        }
        Ok(())
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("TierPartRef truncated"));
        }
        let flags = le::u32_at(src, 12);
        let tail = if (flags & SIFT_TIER_OBJ_V2) != 0 {
            TierRefTail::V2(TierRefV2::decode(&src[72..96]))
        } else {
            let mut etag = [0u8; 24];
            etag.copy_from_slice(&src[72..96]);
            TierRefTail::BaseEtag(etag)
        };
        Ok(Self {
            part_gen: le::u64_at(src, 0),
            part_id: le::u32_at(src, 8),
            flags,
            byte_len: le::u64_at(src, 16),
            header_len: le::u32_at(src, 24),
            stream_crc32c: le::u32_at(src, 28),
            obj_hash: [le::u64_at(src, 32), le::u64_at(src, 40)],
            policy_id: le::u32_at(src, 48),
            rel_number: le::u32_at(src, 52),
            tiered_at: le::i64_at(src, 56),
            expires_at: le::i64_at(src, 64),
            tail,
        })
    }
}

/// Binary searches `refs` (ascending `part_gen`) for `part_gen` (`sift_tier_refs_find`).
pub fn refs_find(refs: &[TierPartRef], part_gen: u64) -> Option<&TierPartRef> {
    refs.binary_search_by_key(&part_gen, |r| r.part_gen)
        .ok()
        .map(|i| &refs[i])
}

/// Validates ascending `part_gen`, known flags, non-zero lengths, and v2 root
/// bounds (`sift_tier_refs_check`).
pub fn refs_check(refs: &[TierPartRef]) -> TierResult<()> {
    for (i, r) in refs.iter().enumerate() {
        if i > 0 && refs[i - 1].part_gen >= r.part_gen {
            return Err(TierError::corrupt(
                "the refs of the tier directory are not in ascending part_gen",
            ));
        }
        if r.part_gen == 0 || r.byte_len == 0 || r.header_len == 0 {
            return Err(TierError::corrupt(
                "a ref of the tier directory has no generation, length or header",
            ));
        }
        if (r.flags & !SIFT_TIER_KNOWN_FLAGS) != 0 {
            return Err(TierError::corrupt(
                "a ref of the tier directory has a flag this build does not know",
            ));
        }
        let remote_only = (r.flags & SIFT_TIER_REMOTE_ONLY) != 0;
        let local_cache = (r.flags & SIFT_TIER_LOCAL_CACHE) != 0;
        if remote_only == local_cache {
            return Err(TierError::corrupt(
                "a ref of the tier directory is neither remote only nor a local cache copy",
            ));
        }
        if r.is_v2() {
            let v2 = r.v2().ok_or_else(|| {
                TierError::corrupt("a v2 ref of the tier directory is missing its v2 locator")
            })?;
            if v2.root_len == 0
                || v2.root_off > r.byte_len
                || u64::from(v2.root_len) > r.byte_len - v2.root_off
            {
                return Err(TierError::corrupt(
                    "a v2 ref of the tier directory has an invalid metadata root range",
                ));
            }
        }
    }
    Ok(())
}

/// Decoded `SIFT_PT_TIERDIR` (`TRDR`) page (`core/f2/tier.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierDirPage {
    pub next_blk: u32,
    pub manifest_version: u64,
    pub tier_dir_gen: u64,
    pub refs: Vec<TierPartRef>,
}

impl TierDirPage {
    /// Fills and seals an 8 KiB `SIFT_PT_TIERDIR` page (`sift_tier_page_fill`).
    pub fn fill_page(
        page: &mut [u8; BLCKSZ],
        generation: u64,
        manifest_version: u64,
        next_blk: u32,
        refs: &[TierPartRef],
    ) -> TierResult<()> {
        if refs.len() > SIFT_TIERDIR_CAP {
            return Err(TierError::arg(format!(
                "tier directory page holds at most {SIFT_TIERDIR_CAP} refs, got {}",
                refs.len()
            )));
        }
        let mut writer = PageWriter::init(page, SiftPageType::TierDir, generation, 0);
        let used = SIFT_TIERDIR_HDR_SIZE + refs.len() * TierPartRef::WIRE_SIZE;
        let area = writer.payload_area_mut();
        le::put_u32_at(area, 0, SIFT_TIERDIR_MAGIC);
        le::put_u16_at(area, 4, refs.len() as u16);
        le::put_u16_at(area, 6, SIFT_TIERDIR_VERSION);
        le::put_u32_at(area, 8, 0);
        le::put_u32_at(area, 12, next_blk);
        le::put_u64_at(area, 16, manifest_version);
        le::put_u64_at(area, 24, generation);
        for (i, r) in refs.iter().enumerate() {
            let off = SIFT_TIERDIR_HDR_SIZE + i * TierPartRef::WIRE_SIZE;
            r.encode(&mut area[off..off + TierPartRef::WIRE_SIZE])?;
        }
        writer.set_used(used)?;
        writer.seal()?;
        Ok(())
    }

    /// Validates and decodes a `SIFT_PT_TIERDIR` page (`sift_tier_page_check`).
    pub fn parse_and_check_page(page: &[u8; BLCKSZ], expected_gen: u64) -> TierResult<Self> {
        let reader = PageReader::open(page)?;
        let payload = reader.payload();
        if payload.len() < SIFT_TIERDIR_HDR_SIZE {
            return Err(TierError::corrupt(
                "the tier directory page is shorter than its header",
            ));
        }
        if le::u32_at(payload, 0) != SIFT_TIERDIR_MAGIC {
            return Err(TierError::corrupt(
                "the tier directory page has the wrong magic",
            ));
        }
        if le::u16_at(payload, 6) != SIFT_TIERDIR_VERSION {
            return Err(TierError::corrupt(
                "the tier directory page has a version this build does not read",
            ));
        }
        if !reader.sum_ok() {
            return Err(TierError::corrupt(
                "the tier directory page has the wrong checksum",
            ));
        }
        let tier_dir_gen = le::u64_at(payload, 24);
        if tier_dir_gen != expected_gen {
            return Err(TierError::corrupt(
                "the tier directory page belongs to another generation of the chain",
            ));
        }
        let nentries = usize::from(le::u16_at(payload, 4));
        if nentries == 0
            || nentries > SIFT_TIERDIR_CAP
            || payload.len() != SIFT_TIERDIR_HDR_SIZE + nentries * TierPartRef::WIRE_SIZE
        {
            return Err(TierError::corrupt(
                "the tier directory page holds a count of refs that its bytes do not",
            ));
        }
        let mut refs = Vec::with_capacity(nentries);
        for i in 0..nentries {
            let off = SIFT_TIERDIR_HDR_SIZE + i * TierPartRef::WIRE_SIZE;
            refs.push(TierPartRef::decode(
                &payload[off..off + TierPartRef::WIRE_SIZE],
            )?);
        }
        Ok(Self {
            next_blk: le::u32_at(payload, 12),
            manifest_version: le::u64_at(payload, 16),
            tier_dir_gen,
            refs,
        })
    }
}

// ---------------------------------------------------------------------------
// `.siftpart` v1 & v2 wire structures (`col/f2/tier/tier.h`)
// ---------------------------------------------------------------------------

/// 64-byte `.siftpart` header (`SiftRemotePartHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemotePartHeader {
    pub magic: u32,
    pub version: u16,
    pub hdr_size: u16,
    pub flags: u32,
    pub header_len: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub nranges: u32,
    pub stream_len: u64,
    pub footer_off: u64,
    pub total_len: u64,
    pub image_crc32c: u32,
    pub hdr_crc32c: u32,
}

impl RemotePartHeader {
    pub const WIRE_SIZE: usize = 64;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.hdr_size);
        le::put_u32_at(dst, 8, self.flags);
        le::put_u32_at(dst, 12, self.header_len);
        le::put_u64_at(dst, 16, self.part_gen);
        le::put_u32_at(dst, 24, self.part_id);
        le::put_u32_at(dst, 28, self.nranges);
        le::put_u64_at(dst, 32, self.stream_len);
        le::put_u64_at(dst, 40, self.footer_off);
        le::put_u64_at(dst, 48, self.total_len);
        le::put_u32_at(dst, 56, self.image_crc32c);
        le::put_u32_at(dst, 60, self.hdr_crc32c);
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("RemotePartHeader truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            version: le::u16_at(src, 4),
            hdr_size: le::u16_at(src, 6),
            flags: le::u32_at(src, 8),
            header_len: le::u32_at(src, 12),
            part_gen: le::u64_at(src, 16),
            part_id: le::u32_at(src, 24),
            nranges: le::u32_at(src, 28),
            stream_len: le::u64_at(src, 32),
            footer_off: le::u64_at(src, 40),
            total_len: le::u64_at(src, 48),
            image_crc32c: le::u32_at(src, 56),
            hdr_crc32c: le::u32_at(src, 60),
        })
    }

    /// Computes header CRC32C with `hdr_crc32c` zeroed.
    pub fn compute_crc(&self) -> u32 {
        let mut raw = [0u8; Self::WIRE_SIZE];
        let mut copy = *self;
        copy.hdr_crc32c = 0;
        copy.encode(&mut raw);
        crc32c_extend(0, &raw)
    }
}

/// 24-byte checksummed stream range (`SiftRemoteRange`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteRange {
    pub col: u32,
    pub granule: u32,
    pub off: u64,
    pub len: u32,
    pub crc32c: u32,
}

impl RemoteRange {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.col);
        le::put_u32_at(dst, 4, self.granule);
        le::put_u64_at(dst, 8, self.off);
        le::put_u32_at(dst, 16, self.len);
        le::put_u32_at(dst, 20, self.crc32c);
    }

    pub fn decode(src: &[u8]) -> Self {
        Self {
            col: le::u32_at(src, 0),
            granule: le::u32_at(src, 4),
            off: le::u64_at(src, 8),
            len: le::u32_at(src, 16),
            crc32c: le::u32_at(src, 20),
        }
    }

    #[inline]
    pub const fn end(&self) -> u64 {
        self.off + self.len as u64
    }
}

/// 16-byte v1 footer (`SiftRemoteFooter`, magic `"SFPF"`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteFooter {
    pub magic: u32,
    pub nranges: u32,
    pub table_crc32c: u32,
    pub pad: u32,
}

impl RemoteFooter {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u32_at(dst, 4, self.nranges);
        le::put_u32_at(dst, 8, self.table_crc32c);
        le::put_u32_at(dst, 12, self.pad);
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("RemoteFooter truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            nranges: le::u32_at(src, 4),
            table_crc32c: le::u32_at(src, 8),
            pad: le::u32_at(src, 12),
        })
    }
}

/// 32-byte v2 hierarchical index entry (`SiftRemoteIdxEntry`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteIdxEntry {
    pub first_off: u64,
    pub last_end: u64,
    pub blk_off: u64,
    pub blk_len: u32,
    pub blk_crc32c: u32,
}

impl RemoteIdxEntry {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.first_off);
        le::put_u64_at(dst, 8, self.last_end);
        le::put_u64_at(dst, 16, self.blk_off);
        le::put_u32_at(dst, 24, self.blk_len);
        le::put_u32_at(dst, 28, self.blk_crc32c);
    }

    pub fn decode(src: &[u8]) -> Self {
        Self {
            first_off: le::u64_at(src, 0),
            last_end: le::u64_at(src, 8),
            blk_off: le::u64_at(src, 16),
            blk_len: le::u32_at(src, 24),
            blk_crc32c: le::u32_at(src, 28),
        }
    }
}

/// 16-byte v2 index block header (`SiftRemoteIdxBlockHdr`, magic `"SF2I"`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteIdxBlockHdr {
    pub magic: u32,
    pub level: u16,
    pub pad: u16,
    pub nentries: u32,
    pub payload_crc32c: u32,
}

impl RemoteIdxBlockHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.level);
        le::put_u16_at(dst, 6, self.pad);
        le::put_u32_at(dst, 8, self.nentries);
        le::put_u32_at(dst, 12, self.payload_crc32c);
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("RemoteIdxBlockHdr truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            level: le::u16_at(src, 4),
            pad: le::u16_at(src, 6),
            nentries: le::u32_at(src, 8),
            payload_crc32c: le::u32_at(src, 12),
        })
    }
}

/// 32-byte v2 root metadata header (`SiftRemoteRootMeta`, magic `"SFR2"`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteRootMeta {
    pub magic: u32,
    pub index_levels: u16,
    pub pad: u16,
    pub nentries: u32,
    pub entries_crc32c: u32,
    pub idx_off: u64,
    pub idx_len: u64,
}

impl RemoteRootMeta {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.index_levels);
        le::put_u16_at(dst, 6, self.pad);
        le::put_u32_at(dst, 8, self.nentries);
        le::put_u32_at(dst, 12, self.entries_crc32c);
        le::put_u64_at(dst, 16, self.idx_off);
        le::put_u64_at(dst, 24, self.idx_len);
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("RemoteRootMeta truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            index_levels: le::u16_at(src, 4),
            pad: le::u16_at(src, 6),
            nentries: le::u32_at(src, 8),
            entries_crc32c: le::u32_at(src, 12),
            idx_off: le::u64_at(src, 16),
            idx_len: le::u64_at(src, 24),
        })
    }
}

/// 32-byte v2 object trailer (`SiftRemoteTrailerV2`, magic `"SF2T"`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteTrailerV2 {
    pub magic: u32,
    pub version: u32,
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub total_len: u64,
}

impl RemoteTrailerV2 {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u32_at(dst, 4, self.version);
        le::put_u64_at(dst, 8, self.root_off);
        le::put_u32_at(dst, 16, self.root_len);
        le::put_u32_at(dst, 20, self.root_crc32c);
        le::put_u64_at(dst, 24, self.total_len);
    }

    pub fn decode(src: &[u8]) -> TierResult<Self> {
        if src.len() < Self::WIRE_SIZE {
            return Err(TierError::corrupt("RemoteTrailerV2 truncated"));
        }
        Ok(Self {
            magic: le::u32_at(src, 0),
            version: le::u32_at(src, 4),
            root_off: le::u64_at(src, 8),
            root_len: le::u32_at(src, 16),
            root_crc32c: le::u32_at(src, 20),
            total_len: le::u64_at(src, 24),
        })
    }
}

// ---------------------------------------------------------------------------
// Object key formatting, validation & parsing
// ---------------------------------------------------------------------------

pub(crate) fn path_alphabet_ok(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

pub(crate) fn path_ok(s: &str) -> bool {
    path_alphabet_ok(s) && !s.contains("..") && !s.contains("//")
}

/// Validates an object key (`sift_tier_key_ok` in `io.c`).
pub fn key_ok(key: &str) -> bool {
    !key.is_empty() && !key.starts_with('/') && key.len() < 160 && path_ok(key)
}

/// Formats a canonical `.siftpart` object key (`sift_tier_object_key_ver`).
pub fn object_key(scope_id: u64, rel_number: u32, part_id: u32, part_gen: u64, v2: bool) -> String {
    if v2 {
        format!("r{scope_id:016x}/n{rel_number}-p{part_id}-g{part_gen}-v2.siftpart")
    } else {
        format!("r{scope_id:016x}/n{rel_number}-p{part_id}-g{part_gen}.siftpart")
    }
}

/// Formats the canonical object key for a `TierPartRef` (`sift_tier_ref_key`).
pub fn ref_key(scope_id: u64, r: &TierPartRef) -> String {
    object_key(scope_id, r.rel_number, r.part_id, r.part_gen, r.is_v2())
}

/// Parsed fields of a canonical `.siftpart` key.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ParsedObjectKey {
    pub rel_number: u32,
    pub part_id: u32,
    pub part_gen: u64,
    pub is_v2: bool,
}

/// Parses a canonical v1 or v2 object key belonging to `scope_id` (`key_part` in `tier.c`).
pub fn parse_object_key(scope_id: u64, key: &str) -> Option<ParsedObjectKey> {
    let prefix = format!("r{scope_id:016x}/");
    let rest = key.strip_prefix(&prefix)?;
    let (body, is_v2) = if let Some(b) = rest.strip_suffix("-v2.siftpart") {
        (b, true)
    } else {
        (rest.strip_suffix(".siftpart")?, false)
    };
    let rest = body.strip_prefix('n')?;
    let (rel_s, rest) = rest.split_once("-p")?;
    let (pid_s, gen_s) = rest.split_once("-g")?;
    if rel_s.is_empty() || pid_s.is_empty() || gen_s.is_empty() {
        return None;
    }
    let rel_number: u32 = rel_s.parse().ok()?;
    let part_id: u32 = pid_s.parse().ok()?;
    let part_gen: u64 = gen_s.parse().ok()?;
    if object_key(scope_id, rel_number, part_id, part_gen, is_v2) != key {
        return None;
    }
    Some(ParsedObjectKey {
        rel_number,
        part_id,
        part_gen,
        is_v2,
    })
}
