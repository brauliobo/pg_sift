//! Derived directory V0..V4 root headers, branch entries, and V4 normalized leaf codecs.

use sift_host::SiftError;

use crate::caps::{SiftDerivedLinkHeader, SiftDerivedLinkMode, SiftDerivedState};
use crate::epoch_wire::{
    DERIVED_DIR_V3_MAGIC, DERIVED_DIR_V4_MAGIC, DERIVED_ROOT_V3_DIAG_VERSION,
    DERIVED_ROOT_V3_HAS_DIAG, DERIVED_ROOT_V3_KNOWN_FLAGS, GRANULE_DIR_MAGIC, HAS_DV_LINK_MODE,
    HAS_LOOKUP_CERT_MODE, KEYED_DIR_MAGIC, KEYED_LINK_MODE, LOOKUP_CERT_BYTES, RESUME_LINK_MODE,
    SIFT_PART_DESC_WIRE_SIZE, SiftConnStamp, SiftDerivedResumeCursor, SiftDerivedWatermark,
    V2_LINK_MODE_FLAGS, V4_LEAF_FLAG_LZ4,
};

// ---------------------------------------------------------------------------
// Derived Directory V0..V4 Headers (`src/col/f2/derived/ledger_dir_int.h`)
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
            return Err(SiftError::CorruptIndex {
                msg: "DerivedRootV3 has unknown extension flags".to_owned(),
                detail: format!("flags=0x{:x}", v.flags),
            });
        }
        if (v.flags & DERIVED_ROOT_V3_HAS_DIAG) != 0
            && (v.diag_version & 0xFFFF) != DERIVED_ROOT_V3_DIAG_VERSION
        {
            return Err(SiftError::CorruptIndex {
                msg: "DerivedRootV3 has unsupported diagnostic version".to_owned(),
                detail: format!("diag_version=0x{:x}", v.diag_version),
            });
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
        if v.v4_flags != 0 {
            return Err(SiftError::CorruptIndex {
                msg: "DerivedRootV4 has unknown v4_flags".to_owned(),
                detail: format!("v4_flags=0x{:x}", v.v4_flags),
            });
        }
    }
);

/// Unified `DerivedRootV0..V4` root-page wire representation.
///
/// - `V0V1`: `PGD1` (`GRANULE_DIR_MAGIC`), 0 extension bytes after 64 B `GranuleDirPageHdr`
/// - `V2`: `PGD2` (`KEYED_DIR_MAGIC`), 16 B watermark or resume cursor + optional 32 B lookup cert
/// - `V3`: `PGD3` (`DERIVED_DIR_V3_MAGIC`), 96 B `DerivedRootV3`
/// - `V4`: `PGD4` (`DERIVED_DIR_V4_MAGIC`), 112 B `DerivedRootV4`
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DerivedRootWire {
    V0V1 {
        page_hdr: GranuleDirPageHdr,
    },
    V2 {
        page_hdr: GranuleDirPageHdr,
        has_dv: bool,
        validated: Option<SiftDerivedWatermark>,
        resume: Option<SiftDerivedResumeCursor>,
        certified_lookup: Option<[SiftConnStamp; 2]>,
    },
    V3 {
        page_hdr: GranuleDirPageHdr,
        root: DerivedRootV3,
    },
    V4 {
        page_hdr: GranuleDirPageHdr,
        root: DerivedRootV4,
    },
}

impl DerivedRootWire {
    /// Wire size of the root header + extension bytes (offset where entries start).
    pub const fn header_bytes(&self) -> usize {
        match self {
            Self::V0V1 { .. } => GranuleDirPageHdr::WIRE_SIZE,
            Self::V2 {
                certified_lookup, ..
            } => {
                GranuleDirPageHdr::WIRE_SIZE
                    + SiftDerivedWatermark::WIRE_SIZE
                    + if certified_lookup.is_some() {
                        LOOKUP_CERT_BYTES
                    } else {
                        0
                    }
            }
            Self::V3 { .. } => GranuleDirPageHdr::WIRE_SIZE + DerivedRootV3::WIRE_SIZE,
            Self::V4 { .. } => GranuleDirPageHdr::WIRE_SIZE + DerivedRootV4::WIRE_SIZE,
        }
    }

    /// Decodes a `DerivedRootV0..V4` root header from a page payload (`GranuleDirPage` bytes).
    pub fn decode(payload: &[u8]) -> Result<Self, SiftError> {
        let mut page_hdr = GranuleDirPageHdr::decode(payload)?;
        if SiftDerivedState::from_u8(page_hdr.root.derived_state).is_none() {
            return Err(SiftError::CorruptIndex {
                msg: "invalid derived_state in directory root".to_owned(),
                detail: format!("derived_state={}", page_hdr.root.derived_state),
            });
        }
        let ext = &payload[GranuleDirPageHdr::WIRE_SIZE..];
        match page_hdr.magic {
            GRANULE_DIR_MAGIC => {
                if SiftDerivedLinkMode::from_u8(page_hdr.root.link_mode).is_none() {
                    return Err(SiftError::CorruptIndex {
                        msg: "invalid V0/V1 link_mode in directory root".to_owned(),
                        detail: format!("link_mode=0x{:02x}", page_hdr.root.link_mode),
                    });
                }
                Ok(Self::V0V1 { page_hdr })
            }
            KEYED_DIR_MAGIC => {
                let raw_mode = page_hdr.root.link_mode;
                if (raw_mode & KEYED_LINK_MODE) == 0 {
                    return Err(SiftError::CorruptIndex {
                        msg: "PGD2 root missing KEYED_LINK_MODE bit".to_owned(),
                        detail: String::new(),
                    });
                }
                let base_mode = raw_mode & !V2_LINK_MODE_FLAGS;
                if SiftDerivedLinkMode::from_u8(base_mode).is_none() {
                    return Err(SiftError::CorruptIndex {
                        msg: "invalid V2 base link_mode".to_owned(),
                        detail: format!("link_mode=0x{raw_mode:02x}"),
                    });
                }
                page_hdr.root.link_mode = base_mode;
                let has_dv = (raw_mode & HAS_DV_LINK_MODE) != 0;
                let is_resume = (raw_mode & RESUME_LINK_MODE) != 0;
                let has_cert = (raw_mode & HAS_LOOKUP_CERT_MODE) != 0;
                let (validated, resume) = if is_resume {
                    let r = SiftDerivedResumeCursor::decode(ext)?;
                    if r.src_gen == 0 {
                        return Err(SiftError::CorruptIndex {
                            msg: "V2 resume cursor has zero src_gen".to_owned(),
                            detail: String::new(),
                        });
                    }
                    (None, Some(r))
                } else {
                    (Some(SiftDerivedWatermark::decode(ext)?), None)
                };
                let certified_lookup = if has_cert {
                    if ext.len() < SiftDerivedWatermark::WIRE_SIZE + LOOKUP_CERT_BYTES {
                        return Err(SiftError::CorruptIndex {
                            msg: "V2 root truncated before lookup certification".to_owned(),
                            detail: String::new(),
                        });
                    }
                    Some([
                        SiftConnStamp::decode(&ext[16..32])?,
                        SiftConnStamp::decode(&ext[32..48])?,
                    ])
                } else {
                    None
                };
                Ok(Self::V2 {
                    page_hdr,
                    has_dv,
                    validated,
                    resume,
                    certified_lookup,
                })
            }
            DERIVED_DIR_V3_MAGIC | DERIVED_DIR_V4_MAGIC => {
                let is_v4 = page_hdr.magic == DERIVED_DIR_V4_MAGIC;
                if SiftDerivedLinkMode::from_u8(page_hdr.root.link_mode).is_none() {
                    return Err(SiftError::CorruptIndex {
                        msg: format!("invalid {} link_mode", if is_v4 { "V4" } else { "V3" }),
                        detail: String::new(),
                    });
                }
                if is_v4 {
                    Ok(Self::V4 {
                        page_hdr,
                        root: DerivedRootV4::decode(ext)?,
                    })
                } else {
                    Ok(Self::V3 {
                        page_hdr,
                        root: DerivedRootV3::decode(ext)?,
                    })
                }
            }
            other => Err(SiftError::CorruptIndex {
                msg: "unknown derived directory root magic".to_owned(),
                detail: format!("magic=0x{other:08x}"),
            }),
        }
    }

    /// Encodes the root header + version-specific extension into `dst`, returning bytes written.
    pub fn encode(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let need = self.header_bytes();
        if dst.len() < need {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "DerivedRootWire output buffer too short: {} < {need}",
                    dst.len()
                ),
            });
        }
        match *self {
            Self::V0V1 { mut page_hdr } => {
                page_hdr.magic = GRANULE_DIR_MAGIC;
                page_hdr.encode(dst)?;
            }
            Self::V2 {
                mut page_hdr,
                has_dv,
                validated,
                resume,
                certified_lookup,
            } => {
                page_hdr.magic = KEYED_DIR_MAGIC;
                let mut mode = (page_hdr.root.link_mode & !V2_LINK_MODE_FLAGS) | KEYED_LINK_MODE;
                if has_dv {
                    mode |= HAS_DV_LINK_MODE;
                }
                if resume.is_some() {
                    mode |= RESUME_LINK_MODE;
                }
                if certified_lookup.is_some() {
                    mode |= HAS_LOOKUP_CERT_MODE;
                }
                page_hdr.root.link_mode = mode;
                page_hdr.encode(dst)?;
                let ext = &mut dst[GranuleDirPageHdr::WIRE_SIZE..];
                if let Some(r) = resume {
                    r.encode(&mut ext[0..16])?;
                } else {
                    validated.unwrap_or_default().encode(&mut ext[0..16])?;
                }
                if let Some(cert) = certified_lookup {
                    cert[0].encode(&mut ext[16..32])?;
                    cert[1].encode(&mut ext[32..48])?;
                }
            }
            Self::V3 { mut page_hdr, root } => {
                page_hdr.magic = DERIVED_DIR_V3_MAGIC;
                page_hdr.encode(dst)?;
                root.encode(&mut dst[GranuleDirPageHdr::WIRE_SIZE..])?;
            }
            Self::V4 { mut page_hdr, root } => {
                page_hdr.magic = DERIVED_DIR_V4_MAGIC;
                page_hdr.encode(dst)?;
                root.encode(&mut dst[GranuleDirPageHdr::WIRE_SIZE..])?;
            }
        }
        Ok(need)
    }
}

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
            return Err(SiftError::CorruptIndex {
                msg: "DerivedV4LeafHeader has unknown flags".to_owned(),
                detail: format!("flags=0x{:x}", v.flags),
            });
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
