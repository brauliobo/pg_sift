//! Derived directory V0..V4 root headers, branch entries, and V4 normalized leaf codecs.

use sift_host::SiftError;

use crate::caps::SiftDerivedLinkHeader;
use crate::epoch_wire::{
    DERIVED_ROOT_V3_DIAG_VERSION, DERIVED_ROOT_V3_HAS_DIAG, DERIVED_ROOT_V3_KNOWN_FLAGS,
    LOOKUP_CERT_BYTES, SIFT_PART_DESC_WIRE_SIZE, SiftConnStamp, SiftDerivedResumeCursor,
    SiftDerivedWatermark, V4_FLAG_LEAF_HASH, V4_LEAF_FLAG_LZ4,
};

// ---------------------------------------------------------------------------
// Derived Directory V0..V4 Headers (`src/col/f2/preagg/ffi.h`)
// ---------------------------------------------------------------------------

/// 64-byte derived granule directory page header (`GranuleDirPage` prefix before `entries[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleDirPageHdr {
    pub magic: u32,
    pub level: u16,
    pub n: u16,
    pub crc32c: u32,
    pub ordinal: u32,
    pub root: SiftDerivedLinkHeader,
}

crate::impl_wire_codec!(
    GranuleDirPageHdr,
    size = 64,
    fields = [
        magic: u32 => 0,
        level: u16 => 4,
        n: u16 => 6,
        crc32c: u32 => 8,
        ordinal: u32 => 12,
        root: SiftDerivedLinkHeader => 16,
    ]
);

/// 24-byte V3/V4 branch separator entry (`DerivedBranchEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedBranchEntry {
    pub max_src_gen: u64,
    pub max_subkey: u64,
    pub child_blk: u32,
    pub subtree_records: u32,
}

crate::impl_wire_codec!(
    DerivedBranchEntry,
    size = 24,
    fields = [
        max_src_gen: u64 => 0,
        max_subkey: u64 => 8,
        child_blk: u32 => 16,
        subtree_records: u32 => 20,
    ]
);

/// 32-byte V4 branch separator entry with 64-bit leaf content hash (`V4_FLAG_LEAF_HASH`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedBranchEntryV2 {
    pub max_src_gen: u64,
    pub max_subkey: u64,
    pub child_blk: u32,
    pub subtree_records: u32,
    pub content_hash: u64,
}

crate::impl_wire_codec!(
    DerivedBranchEntryV2,
    size = 32,
    fields = [
        max_src_gen: u64 => 0,
        max_subkey: u64 => 8,
        child_blk: u32 => 16,
        subtree_records: u32 => 20,
        content_hash: u64 => 24,
    ]
);

impl DerivedBranchEntryV2 {
    #[inline]
    pub const fn from_base(base: DerivedBranchEntry, content_hash: u64) -> Self {
        Self {
            max_src_gen: base.max_src_gen,
            max_subkey: base.max_subkey,
            child_blk: base.child_blk,
            subtree_records: base.subtree_records,
            content_hash,
        }
    }

    #[inline]
    pub const fn to_base(self) -> DerivedBranchEntry {
        DerivedBranchEntry {
            max_src_gen: self.max_src_gen,
            max_subkey: self.max_subkey,
            child_blk: self.child_blk,
            subtree_records: self.subtree_records,
        }
    }
}

/// Deterministic, platform-independent 64-bit content hasher over raw 384-byte records
/// in a V4 directory leaf (`V4_FLAG_LEAF_HASH`).
#[derive(Copy, Clone, Debug)]
pub struct V4LeafContentHasher {
    state: u64,
    count: u64,
}

impl Default for V4LeafContentHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl V4LeafContentHasher {
    const SEED: u64 = 0x5634_4C48_4153_4831;

    #[inline]
    pub const fn new() -> Self {
        Self {
            state: Self::SEED,
            count: 0,
        }
    }

    #[inline]
    pub fn push_record(&mut self, raw: &[u8; 384]) {
        let mut h = self.state;
        for chunk in raw.chunks_exact(8) {
            let w = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            h = sift_abi::hash::fold64(h, w);
        }
        self.state = h;
        self.count += 1;
    }

    #[inline]
    pub const fn finish(self) -> u64 {
        sift_abi::hash::fmix64(sift_abi::hash::fold64(self.state, self.count))
    }
}

/// Computes the deterministic 64-bit content hash over a slice of raw 384-byte records.
#[inline]
pub fn v4_leaf_content_hash(raws: &[[u8; 384]]) -> u64 {
    let mut h = V4LeafContentHasher::new();
    for r in raws {
        h.push_record(r);
    }
    h.finish()
}

/// 96-byte Format 2.3/2.4 derived directory root extension (`DerivedRootV3`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedRootV3 {
    pub validated: SiftDerivedWatermark,
    pub resume: SiftDerivedResumeCursor,
    pub certified_lookup: [SiftConnStamp; 2],
    pub flags: u32,
    pub next_slice_id: u32,
    pub corr_ack_seq: u64,
    pub total_slack_bytes: u64,
    pub diag_version: u32,
    pub diag_dirty_granules: u32,
}

crate::impl_wire_codec!(
    DerivedRootV3,
    size = 96,
    fields = [
        validated: SiftDerivedWatermark => 0,
        resume: SiftDerivedResumeCursor => 16,
        certified_lookup: [SiftConnStamp; 2] => 32,
        flags: u32 => 64,
        next_slice_id: u32 => 68,
        corr_ack_seq: u64 => 72,
        total_slack_bytes: u64 => 80,
        diag_version: u32 => 88,
        diag_dirty_granules: u32 => 92,
    ],
    validate = |v| {
        if (v.flags & !DERIVED_ROOT_V3_KNOWN_FLAGS) != 0 {
            return Err(SiftError::corrupt_index("DerivedRootV3 has unknown extension flags").with_detail(format!("flags=0x{:x}", v.flags)));
        }
        if (v.flags & DERIVED_ROOT_V3_HAS_DIAG) != 0
            && (v.diag_version & 0xFFFF) != DERIVED_ROOT_V3_DIAG_VERSION
        {
            return Err(SiftError::corrupt_index("DerivedRootV3 has unsupported diagnostic version").with_detail(format!("diag_version=0x{:x}", v.diag_version)));
        }
    }
);

/// 112-byte Format 2.5 derived directory root extension (`DerivedRootV4`, bit 59).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedRootV4 {
    pub v3: DerivedRootV3,
    pub epoch_digest: u64,
    pub epoch_levels: u16,
    pub v4_flags: u16,
    pub epoch_pages: u32,
}

crate::impl_wire_codec!(
    DerivedRootV4,
    size = 112,
    fields = [
        v3: DerivedRootV3 => 0,
        epoch_digest: u64 => 96,
        epoch_levels: u16 => 104,
        v4_flags: u16 => 106,
        epoch_pages: u32 => 108,
    ],
    validate = |v| {
        if (v.v4_flags & !V4_FLAG_LEAF_HASH) != 0 {
            return Err(SiftError::corrupt_index("DerivedRootV4 has unknown v4_flags").with_detail(format!("v4_flags=0x{:x}", v.v4_flags)));
        }
    }
);

// ---------------------------------------------------------------------------
// V4 Normalized Leaf Structures (`DerivedV4LeafHeader`, `SiftDerivedSliceRecord`, `DerivedCompactPart`)
// ---------------------------------------------------------------------------

/// 8-byte V4 leaf header (`DerivedV4LeafHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedV4LeafHeader {
    pub ncompact: u16,
    pub nfull: u16,
    pub nstamps: u16,
    pub flags: u16,
}

crate::impl_wire_codec!(
    DerivedV4LeafHeader,
    size = 8,
    fields = [ncompact: u16 => 0, nfull: u16 => 2, nstamps: u16 => 4, flags: u16 => 6],
    validate = |v| {
        if (v.flags & !V4_LEAF_FLAG_LZ4) != 0 {
            return Err(SiftError::corrupt_index("DerivedV4LeafHeader has unknown flags").with_detail(format!("flags=0x{:x}", v.flags)));
        }
    }
);

impl DerivedV4LeafHeader {
    /// Raw uncompressed byte size of a V4 leaf body with `n` slice records.
    pub fn raw_body_bytes(&self, n_slices: usize) -> Option<usize> {
        n_slices
            .checked_mul(SiftDerivedSliceRecord::WIRE_SIZE)?
            .checked_add(usize::from(self.ncompact).checked_mul(DerivedCompactPart::WIRE_SIZE)?)?
            .checked_add(usize::from(self.nfull).checked_mul(SIFT_PART_DESC_WIRE_SIZE)?)?
            .checked_add(usize::from(self.nstamps).checked_mul(LOOKUP_CERT_BYTES)?)
    }
}

/// 48-byte normalized slice record (`SiftDerivedSliceRecord`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedSliceRecord {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
    pub granule: u32,
    pub payload_slice: u32,
    pub nrows_lo: u32,
    pub part_slot: u16,
    pub slice_flags: u16,
}

crate::impl_wire_codec!(
    SiftDerivedSliceRecord,
    size = 48,
    fields = [
        src_gen: u64 => 0,
        derived_gen: u64 => 8,
        src_dv_gen: u64 => 16,
        src_ndead: u32 => 24,
        flags: u32 => 28,
        granule: u32 => 32,
        payload_slice: u32 => 36,
        nrows_lo: u32 => 40,
        part_slot: u16 => 44,
        slice_flags: u16 => 46,
    ]
);

/// 16-byte deduplicated compact part descriptor (`DerivedCompactPart`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedCompactPart {
    pub header_blk: u32,
    pub nbytes: u32,
    pub ngranules: u16,
    pub section_flags: u16,
    pub flags: u16,
    pub level: u8,
    pub ext_flags: u8,
}

crate::impl_wire_codec!(
    DerivedCompactPart,
    size = 16,
    fields = [
        header_blk: u32 => 0,
        nbytes: u32 => 4,
        ngranules: u16 => 8,
        section_flags: u16 => 10,
        flags: u16 => 12,
        level: u8 => 14,
        ext_flags: u8 => 15,
    ]
);
