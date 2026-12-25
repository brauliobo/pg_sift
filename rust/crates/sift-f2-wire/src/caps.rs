//! Format 2.0–2.5 capability registry, metapage common header, derived link
//! headers, and unknown-bit refusal rules matching `src/core/f2/meta.h`,
//! `src/core/f2/meta.c`, and `src/core/sift.h`.

use sift_host::SiftError;

use crate::le;
use crate::page::crc32c;

/// Metapage magic (`"SIFT"`).
pub const SIFT_MAGIC: u32 = 0x5349_4654;

/// Format major version 2.
pub const SIFT_FORMAT2_MAJOR: u16 = 2;
/// Format minor constants (`2.0..2.5`).
pub use sift_abi::format::{
    SIFT_F2_FMT_2_0, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_2, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4,
    SIFT_F2_FMT_2_5,
};
/// Highest Format major 2 minor supported by this build.
pub const SIFT_FORMAT2_MINOR: u16 = SIFT_F2_FMT_2_5;

/// Intra-Format 2.4 feature cap modes (`sift.format_24_compat`).
pub const SIFT_F24_COMPAT_BASE: i32 = 0;
pub const SIFT_F24_COMPAT_LATEST: i32 = 1;

// ---------------------------------------------------------------------------
// Required-to-read `compat_flags` (bits 0..63; unknown bit refuses open)
// ---------------------------------------------------------------------------

// Format 2.0 (bits 0..7)
pub const SIFT_COMPAT_PARTITIONED: u64 = 1u64 << 0;
pub const SIFT_COMPAT_NATIVE_MVCC: u64 = 1u64 << 1;
pub const SIFT_COMPAT_TRACK_DELETES: u64 = 1u64 << 2;
pub const SIFT_COMPAT_SCOPES: u64 = 1u64 << 3;
pub const SIFT_COMPAT_TIME_BOUNDS: u64 = 1u64 << 4;
pub const SIFT_COMPAT_REMOTE_PARTS: u64 = 1u64 << 5;
pub const SIFT_COMPAT_NATIVE_STRINGS: u64 = 1u64 << 6;
pub const SIFT_COMPAT_COL_DELTA_DIR: u64 = 1u64 << 7;

// Format 2.1 (bits 8..24)
pub const SIFT_F21_WIDE_PARTS: u64 = 1u64 << 8;
pub const SIFT_F21_LOG_MANIFEST: u64 = 1u64 << 9;
pub const SIFT_F21_DYN_JSONB: u64 = 1u64 << 10;
pub const SIFT_F21_BM25_64BIT: u64 = 1u64 << 11;
pub const SIFT_F21_COPART_HYBRID: u64 = 1u64 << 12;
pub const SIFT_F21_L1_MEAS_ONLY: u64 = 1u64 << 13;
pub const SIFT_COMPAT_FSM_STRUCT_Q: u64 = 1u64 << 14;
pub const SIFT_COMPAT_PART_TAIL: u64 = 1u64 << 15;
pub const SIFT_F21_DERIVED_INDEX: u64 = 1u64 << 16;
pub const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 1u64 << 17;
pub const SIFT_F21_SEC_COMP: u64 = 1u64 << 18;
pub const SIFT_F21_SCOPE_COW_V2: u64 = 1u64 << 19;
pub const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1u64 << 20;
pub const SIFT_COMPAT_PART_L1_COUNT: u64 = 1u64 << 21;
pub const SIFT_F21_LOOKUP_REFS: u64 = 1u64 << 22;
pub const SIFT_COMPAT_PACK_OWNERS: u64 = 1u64 << 23;
pub const SIFT_F21_GRANULE_SOURCES: u64 = 1u64 << 24;

pub const SIFT_F21_COMPAT_MASK: u64 = SIFT_F21_WIDE_PARTS
    | SIFT_F21_LOG_MANIFEST
    | SIFT_F21_DYN_JSONB
    | SIFT_F21_BM25_64BIT
    | SIFT_F21_COPART_HYBRID
    | SIFT_F21_L1_MEAS_ONLY
    | SIFT_F21_DERIVED_INDEX
    | SIFT_F21_PREAGG_GRANULE_DIR
    | SIFT_F21_SEC_COMP
    | SIFT_F21_SCOPE_COW_V2
    | SIFT_F21_PREAGG_GRANULE_RANGES
    | SIFT_F21_LOOKUP_REFS
    | SIFT_F21_GRANULE_SOURCES;

// Format 2.3 (bits 25..36; bits 28 and 36 permanently reserved)
pub const SIFT_F23_PTAL_V2: u64 = 1u64 << 25;
pub const SIFT_F23_CDDIR_V2: u64 = 1u64 << 26;
pub const SIFT_F23_DV_V2: u64 = 1u64 << 27;
/// PERMANENTLY RESERVED: rc8 treats bit 28 as supported; never reuse.
pub const SIFT_F23_EXC_CLASS: u64 = 1u64 << 28;
pub const SIFT_F23_TRANSFORM_LOG: u64 = 1u64 << 29;
pub const SIFT_F23_DERIVED_DIR_V3: u64 = 1u64 << 30;
pub const SIFT_F23_GRANULE_STATE: u64 = 1u64 << 31;
pub const SIFT_F23_LOOKUP_DEPS_V2: u64 = 1u64 << 32;
pub const SIFT_F23_LOOKUP_JOURNAL_V2: u64 = 1u64 << 33;
pub const SIFT_F23_SCOPE_NATIVE: u64 = 1u64 << 34;
pub const SIFT_F23_PAIR_JOURNAL: u64 = 1u64 << 35;
/// PERMANENTLY RESERVED: rc8 treats bit 36 as supported; never reuse.
pub const SIFT_F23_BLOCK_SECTIONS: u64 = 1u64 << 36;

pub const SIFT_F23_COMPAT_MASK: u64 = SIFT_F23_PTAL_V2
    | SIFT_F23_CDDIR_V2
    | SIFT_F23_DV_V2
    | SIFT_F23_EXC_CLASS
    | SIFT_F23_TRANSFORM_LOG
    | SIFT_F23_DERIVED_DIR_V3
    | SIFT_F23_GRANULE_STATE
    | SIFT_F23_LOOKUP_DEPS_V2
    | SIFT_F23_LOOKUP_JOURNAL_V2
    | SIFT_F23_SCOPE_NATIVE
    | SIFT_F23_PAIR_JOURNAL
    | SIFT_F23_BLOCK_SECTIONS;

// Format 2.4 (bits 37..54)
pub const SIFT_F24_CAP_BASE_BIT: u32 = 37;
pub const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 1u64 << 37;
pub const SIFT_F24_BLOCKED_SECTIONS: u64 = 1u64 << 38;
pub const SIFT_F24_COMPACT_VERS: u64 = 1u64 << 39;
pub const SIFT_F24_LDEP_V2: u64 = 1u64 << 40;
pub const SIFT_F24_SMP2: u64 = 1u64 << 41;
pub const SIFT_F24_REVERSE_DEP_POSTINGS: u64 = 1u64 << 42;
pub const SIFT_F24_CUBE_FAMILY_META: u64 = 1u64 << 43;
pub const SIFT_F24_LOGICAL_LINEAGE: u64 = 1u64 << 44;
pub const SIFT_F24_CONTRIB_TREE: u64 = 1u64 << 45;
pub const SIFT_F24_SOA_PAG2: u64 = 1u64 << 46;
pub const SIFT_F24_PAG2_COMPACT: u64 = 1u64 << 47;
pub const SIFT_F24_DERIVED_DIAGNOSTICS: u64 = 1u64 << 48;
pub const SIFT_F24_REMOTE_OBJECT_V2: u64 = 1u64 << 49;
pub const SIFT_F24_MERGEABLE_STATS: u64 = 1u64 << 50;
pub const SIFT_F24_FSM_STRUCT_HEAD: u64 = 1u64 << 51;
pub const SIFT_F24_PREAGG_CELL_COUNTS: u64 = 1u64 << 52;
pub const SIFT_F24_PLANNER_COST_SYNOPSIS: u64 = 1u64 << 53;
pub const SIFT_F24_SCOPE_ABSORBED: u64 = 1u64 << 54;

pub const SIFT_F24_COMPAT_MASK: u64 = SIFT_F24_DERIVED_PAYLOAD_SLICES
    | SIFT_F24_BLOCKED_SECTIONS
    | SIFT_F24_COMPACT_VERS
    | SIFT_F24_LDEP_V2
    | SIFT_F24_SMP2
    | SIFT_F24_REVERSE_DEP_POSTINGS
    | SIFT_F24_CUBE_FAMILY_META
    | SIFT_F24_LOGICAL_LINEAGE
    | SIFT_F24_CONTRIB_TREE
    | SIFT_F24_SOA_PAG2
    | SIFT_F24_PAG2_COMPACT
    | SIFT_F24_DERIVED_DIAGNOSTICS
    | SIFT_F24_REMOTE_OBJECT_V2
    | SIFT_F24_MERGEABLE_STATS
    | SIFT_F24_FSM_STRUCT_HEAD
    | SIFT_F24_PREAGG_CELL_COUNTS
    | SIFT_F24_PLANNER_COST_SYNOPSIS
    | SIFT_F24_SCOPE_ABSORBED;

// Format 2.5 (bits 55..61; bit 62 unassigned; bit 63 permanently reserved)
pub const SIFT_F25_CAP_BASE_BIT: u32 = 55;
pub const SIFT_F25_PAG2_SEEK: u64 = 1u64 << 55;
pub const SIFT_F25_SCOPE_OPT_SPLIT: u64 = 1u64 << 56;
pub const SIFT_F25_SUBGRAN_MARKS: u64 = 1u64 << 57;
pub const SIFT_F25_COL_LINEAGE_DIGEST: u64 = 1u64 << 58;
pub const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 1u64 << 59;
pub const SIFT_F25_COL_SYNOPSIS: u64 = 1u64 << 60;
pub const SIFT_F25_SCOPE_SYNOPSIS: u64 = 1u64 << 61;

/// Mask of mutually-exclusive Block 0 tail synopsis capability bits.
pub const SIFT_META_TAIL_SYNOPSIS_MASK: u64 =
    SIFT_F24_PLANNER_COST_SYNOPSIS | SIFT_F25_COL_SYNOPSIS | SIFT_F25_SCOPE_SYNOPSIS;

/// Bit 62 is currently unassigned and MUST be refused on open.
pub const SIFT_COMPAT_UNASSIGNED_62: u64 = 1u64 << 62;
/// PERMANENTLY RESERVED: extended capability word (MUST be refused on open by this build).
pub const SIFT_COMPAT_EXT_WORD: u64 = 1u64 << 63;

pub const SIFT_F25_COMPAT_MASK: u64 = SIFT_F25_PAG2_SEEK
    | SIFT_F25_SCOPE_OPT_SPLIT
    | SIFT_F25_SUBGRAN_MARKS
    | SIFT_F25_COL_LINEAGE_DIGEST
    | SIFT_F25_DERIVED_EPOCH_TREE
    | SIFT_F25_COL_SYNOPSIS
    | SIFT_F25_SCOPE_SYNOPSIS;

/// Full mask of all required-to-read `compat_flags` bits known by Format 2.5.
pub const SIFT_KNOWN_COMPAT_MASK: u64 = SIFT_COMPAT_PACK_OWNERS
    | SIFT_COMPAT_PARTITIONED
    | SIFT_COMPAT_NATIVE_MVCC
    | SIFT_COMPAT_TRACK_DELETES
    | SIFT_COMPAT_SCOPES
    | SIFT_COMPAT_TIME_BOUNDS
    | SIFT_COMPAT_REMOTE_PARTS
    | SIFT_COMPAT_NATIVE_STRINGS
    | SIFT_COMPAT_COL_DELTA_DIR
    | SIFT_F21_COMPAT_MASK
    | SIFT_F23_COMPAT_MASK
    | SIFT_F24_COMPAT_MASK
    | SIFT_F25_COMPAT_MASK
    | SIFT_COMPAT_FSM_STRUCT_Q
    | SIFT_COMPAT_PART_TAIL
    | SIFT_COMPAT_PART_L1_COUNT;

// Compile-time invariants matching `StaticAssertDecl` in `src/core/f2/meta.h`.
const _: () = assert!(SIFT_F23_EXC_CLASS == (1u64 << 28));
const _: () = assert!(SIFT_F23_BLOCK_SECTIONS == (1u64 << 36));
const _: () = assert!(SIFT_F24_CAP_BASE_BIT == 37);
const _: () = assert!((SIFT_F24_COMPAT_MASK & ((1u64 << SIFT_F24_CAP_BASE_BIT) - 1)) == 0);
const _: () = assert!(SIFT_F25_CAP_BASE_BIT == 55);
const _: () = assert!(SIFT_F25_COL_LINEAGE_DIGEST == (1u64 << 58));
const _: () = assert!(SIFT_F25_DERIVED_EPOCH_TREE == (1u64 << 59));
const _: () = assert!((SIFT_F25_COMPAT_MASK & ((1u64 << SIFT_F25_CAP_BASE_BIT) - 1)) == 0);
const _: () = assert!((SIFT_F25_COMPAT_MASK & SIFT_COMPAT_EXT_WORD) == 0);
const _: () = assert!((SIFT_KNOWN_COMPAT_MASK & SIFT_COMPAT_UNASSIGNED_62) == 0);
const _: () = assert!((SIFT_KNOWN_COMPAT_MASK & SIFT_COMPAT_EXT_WORD) == 0);

// ---------------------------------------------------------------------------
// Required-to-write `ro_compat_flags` (bits 0..10; unknown bit allows read, refuses write)
// ---------------------------------------------------------------------------

pub const SIFT_ROCOMPAT_PREAGG_V2: u64 = 1u64 << 0;
/// Bit 1 is retired for good (Format 1 group ordinals) and excluded from `SIFT_KNOWN_ROCOMPAT_MASK`.
pub const SIFT_ROCOMPAT_RETIRED_1: u64 = 1u64 << 1;
pub const SIFT_ROCOMPAT_META_INLINE: u64 = 1u64 << 2;
/// Bit 3 is retired (Format 2.0 secondary projections) and excluded from `SIFT_KNOWN_ROCOMPAT_MASK`.
pub const SIFT_ROCOMPAT_RETIRED_3: u64 = 1u64 << 3;
pub const SIFT_ROCOMPAT_TTL: u64 = 1u64 << 4;
pub const SIFT_ROCOMPAT_TABLE_VM: u64 = 1u64 << 5;
pub const SIFT_ROCOMPAT_FSM_CHAIN: u64 = 1u64 << 6;
pub const SIFT_ROCOMPAT_PACK_COUNTS: u64 = 1u64 << 7;
pub const SIFT_ROCOMPAT_FSM_ROOT_V2: u64 = 1u64 << 8;
pub const SIFT_ROCOMPAT_PREAGG_EXTREMA: u64 = 1u64 << 9;
pub const SIFT_ROCOMPAT_SCOPE_BASE_ROWS: u64 = 1u64 << 10;

pub const SIFT_KNOWN_ROCOMPAT_MASK: u64 = SIFT_ROCOMPAT_PREAGG_V2
    | SIFT_ROCOMPAT_META_INLINE
    | SIFT_ROCOMPAT_TTL
    | SIFT_ROCOMPAT_TABLE_VM
    | SIFT_ROCOMPAT_FSM_CHAIN
    | SIFT_ROCOMPAT_PACK_COUNTS
    | SIFT_ROCOMPAT_FSM_ROOT_V2
    | SIFT_ROCOMPAT_PREAGG_EXTREMA
    | SIFT_ROCOMPAT_SCOPE_BASE_ROWS;

const _: () = assert!((SIFT_KNOWN_ROCOMPAT_MASK & SIFT_ROCOMPAT_RETIRED_1) == 0);
const _: () = assert!((SIFT_KNOWN_ROCOMPAT_MASK & SIFT_ROCOMPAT_RETIRED_3) == 0);

// ---------------------------------------------------------------------------
// Metapage state flags (`SiftColMetaPageData.state_flags`)
// ---------------------------------------------------------------------------

pub const SIFT_META_FLAG_QUARANTINED: u32 = 1u32 << 0;
pub const SIFT_META_FLAG_UNKEYED: u32 = 1u32 << 1;
pub const SIFT_META_FLAG_AUTO_PENDING: u32 = 1u32 << 2;
pub const SIFT_META_FLAG_DELETES_HEARD: u32 = 1u32 << 3;
pub const SIFT_META_FLAG_VM_ORPHANS: u32 = 1u32 << 4;
pub const SIFT_META_FLAG_TRACK_PROBED: u32 = 1u32 << 5;
pub const SIFT_META_FLAG_QUARANTINE_INFO: u32 = 1u32 << 6;
pub const SIFT_META_FLAG_L0_COUNT: u32 = 1u32 << 7;

// ---------------------------------------------------------------------------
// Access method kind (`enum SiftAmKind`)
// ---------------------------------------------------------------------------

#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftAmKind {
    Bm25 = 1,
    Col = 2,
    Table = 3,
    // 4 is retired and never written
    Proj = 5,
    Preagg = 6,
    Scope = 7,
}

impl SiftAmKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Bm25),
            2 => Some(Self::Col),
            3 => Some(Self::Table),
            5 => Some(Self::Proj),
            6 => Some(Self::Preagg),
            7 => Some(Self::Scope),
            _ => None,
        }
    }

    /// Mirrors `sift_am_is_derived()` in `src/core/f2/meta.h`.
    #[inline]
    pub const fn is_derived(self) -> bool {
        matches!(self, Self::Proj | Self::Preagg | Self::Scope)
    }
}

// ---------------------------------------------------------------------------
// Block 0 Metapage Common Prefix (`SiftMetaCommon`, 32 bytes)
// ---------------------------------------------------------------------------

/// Byte offset inside `SiftMetaCommon` where CRC32C starts (`offsetof(compat_flags) == 16`).
pub const SIFT_META_CRC_FROM: usize = 16;

/// 32-byte common metapage prefix mirroring `SiftMetaCommon` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftMetaCommon {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub am_kind: u16,
    pub struct_size: u16,
    pub crc32c: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
}

crate::impl_wire_codec!(
    SiftMetaCommon,
    size = 32,
    decode_msg = "metapage is shorter than SiftMetaCommon",
    decode_detail = true,
    fields = [
        magic: u32 => 0,
        format_major: u16 => 4,
        format_minor: u16 => 6,
        am_kind: u16 => 8,
        struct_size: u16 => 10,
        crc32c: u32 => 12,
        compat_flags: u64 => 16,
        ro_compat_flags: u64 => 24,
    ]
);

impl SiftMetaCommon {
    #[inline]
    pub const fn is_f21(&self) -> bool {
        self.format_major == SIFT_FORMAT2_MAJOR && self.format_minor >= SIFT_F2_FMT_2_1
    }
}

/// Checks Format 2 version and capability bitmasks (`sift_f2_check_caps`).
///
/// Mirrors the exact refusal order in `sift_store_open_meta` / `sift_meta_check_compat`:
/// 1. `format_major != 2` -> `Err(Prereq)` (rebuild required, not corruption)
/// 2. `format_minor > 5` -> `Err(Unsupported)` (newer release required)
/// 3. `(compat_flags & !known_compat) != 0` -> `Err(Unsupported)` (unknown required-to-read bit,
///    including bit 62 and reserved bit 63 `SIFT_COMPAT_EXT_WORD`)
/// 4. `for_write && (ro_compat_flags & !known_ro_compat) != 0` -> `Err(Unsupported)`
///    (unknown required-to-write bit; read-only open still succeeds)
pub fn sift_f2_check_caps_with_masks(
    format_major: u16,
    format_minor: u16,
    compat_flags: u64,
    ro_compat_flags: u64,
    known_compat: u64,
    known_ro_compat: u64,
    for_write: bool,
) -> Result<(), SiftError> {
    if format_major != SIFT_FORMAT2_MAJOR {
        return Err(SiftError::Prereq {
            msg: format!(
                "relation uses on-disk format major {format_major}.{format_minor}, \
                 but this pg_sift requires format major {SIFT_FORMAT2_MAJOR}"
            ),
            detail: String::new(),
            hint: format!("Rebuild the relation in format major {SIFT_FORMAT2_MAJOR}."),
        });
    }
    if format_minor > SIFT_FORMAT2_MINOR {
        return Err(SiftError::Unsupported {
            msg: format!(
                "relation uses on-disk format {format_major}.{format_minor}, \
                 but this pg_sift reads up to {SIFT_FORMAT2_MAJOR}.{SIFT_FORMAT2_MINOR}"
            ),
            detail: String::new(),
            hint: "Install the pg_sift release that wrote the relation.".to_owned(),
        });
    }
    let unknown_compat = compat_flags & !known_compat;
    if unknown_compat != 0 {
        return Err(SiftError::Unsupported {
            msg: "sift relation needs features this pg_sift does not have".to_owned(),
            detail: format!("Required feature bits 0x{unknown_compat:x} are unknown."),
            hint: "Install the pg_sift release that wrote the index.".to_owned(),
        });
    }
    if for_write {
        let unknown_ro = ro_compat_flags & !known_ro_compat;
        if unknown_ro != 0 {
            return Err(SiftError::Unsupported {
                msg: "sift relation can be read but not written by this pg_sift".to_owned(),
                detail: format!("Write-protected feature bits 0x{unknown_ro:x} are unknown."),
                hint: "Install the pg_sift release that wrote the index.".to_owned(),
            });
        }
    }
    Ok(())
}

/// Checks Format 2.0–2.5 version and capability bitmasks against this build's known masks.
#[inline]
pub fn sift_f2_check_caps(
    format_major: u16,
    format_minor: u16,
    compat_flags: u64,
    ro_compat_flags: u64,
    for_write: bool,
) -> Result<(), SiftError> {
    sift_f2_check_caps_with_masks(
        format_major,
        format_minor,
        compat_flags,
        ro_compat_flags,
        SIFT_KNOWN_COMPAT_MASK,
        SIFT_KNOWN_ROCOMPAT_MASK,
        for_write,
    )
}

/// Validates a Block 0 metapage payload in the exact order of `sift_store_open_meta`:
/// magic -> format_major -> format_minor -> am_kind -> struct_size == payload.len() ->
/// CRC32C over `[16..struct_size)` -> `struct_size >= min_size` -> capability bits.
pub fn validate_meta_common(
    payload: &[u8],
    expected_am: SiftAmKind,
    min_size: usize,
    for_write: bool,
) -> Result<SiftMetaCommon, SiftError> {
    if payload.len() < 10 {
        return Err(SiftError::CorruptIndex {
            msg: "Block 0 is not a metapage.".to_owned(),
            detail: format!("payload length {} is truncated", payload.len()),
        });
    }
    let magic = le::u32_at(payload, 0);
    if magic != SIFT_MAGIC {
        return Err(SiftError::CorruptIndex {
            msg: format!("The metapage magic 0x{magic:08x} does not match 0x{SIFT_MAGIC:08x}."),
            detail: String::new(),
        });
    }
    let format_major = le::u16_at(payload, 4);
    let format_minor = le::u16_at(payload, 6);
    if format_major != SIFT_FORMAT2_MAJOR || format_minor > SIFT_FORMAT2_MINOR {
        sift_f2_check_caps(format_major, format_minor, 0, 0, for_write)?;
    }
    let am_kind = le::u16_at(payload, 8);
    if am_kind != expected_am as u16 {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The metapage is of access method {am_kind}, not {}.",
                expected_am as u16
            ),
            detail: String::new(),
        });
    }
    let hdr = SiftMetaCommon::decode(payload)?;
    let struct_size = usize::from(hdr.struct_size);
    if payload.len() != struct_size || struct_size < SiftMetaCommon::WIRE_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The metapage holds {} bytes in a struct of {struct_size} bytes.",
                payload.len()
            ),
            detail: String::new(),
        });
    }
    let computed = crc32c(&payload[SIFT_META_CRC_FROM..struct_size]);
    if hdr.crc32c != computed {
        return Err(SiftError::CorruptIndex {
            msg: "The metapage checksum does not match its bytes.".to_owned(),
            detail: format!("stored 0x{:08x}, computed 0x{computed:08x}", hdr.crc32c),
        });
    }
    if struct_size < min_size {
        return Err(SiftError::Prereq {
            msg: format!(
                "metapage of {struct_size} bytes was written by a pre-release layout; \
                 this pg_sift needs {min_size} bytes"
            ),
            detail: String::new(),
            hint: format!("Rebuild the relation in format major {SIFT_FORMAT2_MAJOR}."),
        });
    }
    sift_f2_check_caps(
        hdr.format_major,
        hdr.format_minor,
        hdr.compat_flags,
        hdr.ro_compat_flags,
        for_write,
    )?;
    Ok(hdr)
}

/// Checks whether Format 2.4 extended writes (bits 50..54, PCSY) are allowed.
#[inline]
pub const fn f24_ext_write_allowed(write_ceiling: u16, format_24_compat: i32) -> bool {
    write_ceiling >= SIFT_F2_FMT_2_4 && format_24_compat >= SIFT_F24_COMPAT_LATEST
}

/// Checks whether Format 2.5 writes (bits 55..61) are allowed.
#[inline]
pub const fn f25_write_allowed(write_ceiling: u16, format_version: u16) -> bool {
    write_ceiling >= SIFT_F2_FMT_2_5 && format_version >= SIFT_F2_FMT_2_5
}

// ---------------------------------------------------------------------------
// Derived Link Common Types (`src/core/f2/meta.h`)
// ---------------------------------------------------------------------------

pub const SIFT_DERIVED_LINK_MAGIC: u32 = 0x444C_4E4B; // "DLNK"

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftDerivedState {
    Building = 1,
    Ready = 2,
    Detached = 3,
    Stale = 4,
}

impl SiftDerivedState {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Building),
            2 => Some(Self::Ready),
            3 => Some(Self::Detached),
            4 => Some(Self::Stale),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftDerivedLinkMode {
    Part1To1 = 1,
    MultiGen = 2,
    GranuleLinks = 3,
}

impl SiftDerivedLinkMode {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Part1To1),
            2 => Some(Self::MultiGen),
            3 => Some(Self::GranuleLinks),
            _ => None,
        }
    }
}

pub const SIFT_DERIVED_HAS_WHERE_EXC: u32 = 1u32 << 1;
pub const SIFT_DERIVED_GLOBAL_MEMBER: u32 = 1u32 << 2;
pub const SIFT_DERIVED_BASE_DICT_REF: u32 = 1u32 << 3;
pub const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1u32 << 4;
pub const SIFT_DERIVED_UNSETTLED_DV: u32 = 1u32 << 6;
pub const SIFT_DERIVED_LOOKUP_REFS: u32 = 1u32 << 7;
pub const SIFT_DERIVED_LOOKUP_STAMPS: u32 = 1u32 << 9;
pub const SIFT_DERIVED_RETAINED: u32 = 1u32 << 10;
pub const SIFT_DERIVED_PAYLOAD_SLICE: u32 = 1u32 << 13;
pub const SIFT_DERIVED_CONTRIB_NODE: u32 = 1u32 << 14;

/// 48-byte derived index link header mirroring `SiftDerivedLinkHeader` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedLinkHeader {
    pub base_relnumber: u32,
    pub base_spc_oid: u32,
    pub base_schema_hash: u32,
    pub spec_hash: u32,
    pub derived_state: u8,
    pub link_mode: u8,
    pub global_derived_bytes: [u8; 6],
    pub synced_base_manifest_version: u64,
    pub total_linked_rows: u64,
    pub total_derived_bytes: u64,
}

crate::impl_wire_codec!(
    SiftDerivedLinkHeader,
    size = 48,
    decode_msg = "SiftDerivedLinkHeader truncated",
    decode_detail = true,
    fields = [
        base_relnumber: u32 => 0,
        base_spc_oid: u32 => 4,
        base_schema_hash: u32 => 8,
        spec_hash: u32 => 12,
        derived_state: u8 => 16,
        link_mode: u8 => 17,
        global_derived_bytes: [u8; 6] => 18,
        synced_base_manifest_version: u64 => 24,
        total_linked_rows: u64 => 32,
        total_derived_bytes: u64 => 40,
    ]
);

/// 32-byte derived index link entry mirroring `SiftDerivedLinkEntry` in `src/core/f2/meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedLinkEntry {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftDerivedLinkEntry,
    size = 32,
    decode_msg = "SiftDerivedLinkEntry truncated",
    decode_detail = true,
    fields = [
        src_gen: u64 => 0,
        derived_gen: u64 => 8,
        src_dv_gen: u64 => 16,
        src_ndead: u32 => 24,
        flags: u32 => 28,
    ]
);
