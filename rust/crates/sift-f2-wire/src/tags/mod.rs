//! Authoritative section wire registry (`SiftSectionTag`, `SiftSectionWireSpec`)
//! and part container wire headers (`PHD2`, `SFBS`, `SFPK`) matching
//! `src/col/f2/part/format.h` and `src/col/f2/part/format.h`.

// ---------------------------------------------------------------------------
// Section directory entry flags (`SiftSecDirEntry.flags`)
// ---------------------------------------------------------------------------

pub const SIFT_SEC_FLAG_REQUIRED: u16 = 1u16 << 0;
pub const SIFT_SEC_FLAG_INLINE: u16 = 1u16 << 1;
pub const SIFT_SEC_FLAG_COMPRESSED: u16 = 1u16 << 2;
pub const SIFT_SEC_FLAG_NO_CRC: u16 = 1u16 << 3;
pub const SIFT_SEC_FLAG_BLOCKED: u16 = 1u16 << 4;
pub const SIFT_SEC_FLAG_KNOWN_MASK: u16 = SIFT_SEC_FLAG_REQUIRED
    | SIFT_SEC_FLAG_INLINE
    | SIFT_SEC_FLAG_COMPRESSED
    | SIFT_SEC_FLAG_NO_CRC
    | SIFT_SEC_FLAG_BLOCKED;

pub const SIFT_SEC_FLAGS_BASE: u16 = SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE;
pub const SIFT_SEC_FLAGS_COMP: u16 = SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_COMPRESSED;
pub const SIFT_SEC_FLAGS_BLOCKED: u16 = SIFT_SEC_FLAGS_COMP | SIFT_SEC_FLAG_BLOCKED;
pub const SIFT_SEC_FLAGS_SELF_CRC: u16 = SIFT_SEC_FLAGS_BASE | SIFT_SEC_FLAG_NO_CRC;

// Permitted section compression codecs (matching SIFT_CC_ALG_LZ4=1, SIFT_CC_ALG_ZSTD=2)
pub const SIFT_SEC_CODEC_NONE: u8 = 0;
pub const SIFT_SEC_CODEC_LZ4: u8 = 1u8 << 1;
pub const SIFT_SEC_CODEC_ZSTD: u8 = 1u8 << 2;
pub const SIFT_SEC_CODEC_ALL: u8 = SIFT_SEC_CODEC_LZ4 | SIFT_SEC_CODEC_ZSTD;

/// Wire contract for a registered section tag (`SiftSectionWireSpec` in `tags.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftSectionWireSpec {
    pub tag: u16,
    pub allowed_flags: u16,
    pub min_ver: u16,
    pub max_ver: u16,
    pub allowed_codecs: u8,
}

macro_rules! define_section_registry {
    ($(($variant:ident, $val:expr, $flags:expr, $minv:expr, $maxv:expr, $codecs:expr)),* $(,)?) => {
        /// Every active on-disk section tag from `SIFT_SECTION_REGISTRY` (`src/col/f2/part/format.h`).
        /// Retired/reserved tags (`0x020A`, `0x0301..=0x0304`) are intentionally omitted.
        #[repr(u16)]
        #[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
        pub enum SiftSectionTag {
            $($variant = $val,)*
        }

        /// Complete ordered registry table of all active Format 2.0–2.5 section tags.
        pub const SECTION_REGISTRY: &[SiftSectionWireSpec] = &[
            $(
                SiftSectionWireSpec {
                    tag: $val,
                    allowed_flags: $flags,
                    min_ver: $minv,
                    max_ver: $maxv,
                    allowed_codecs: $codecs,
                },
            )*
        ];

        impl SiftSectionTag {
            pub const fn from_u16(raw: u16) -> Option<Self> {
                match raw {
                    $($val => Some(Self::$variant),)*
                    _ => None,
                }
            }

            pub const fn wire_spec(self) -> SiftSectionWireSpec {
                match self {
                    $(
                        Self::$variant => SiftSectionWireSpec {
                            tag: $val,
                            allowed_flags: $flags,
                            min_ver: $minv,
                            max_ver: $maxv,
                            allowed_codecs: $codecs,
                        },
                    )*
                }
            }
        }
    };
}

define_section_registry!(
    (
        SecSchema,
        0x0001,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecGranuleDir,
        0x0002,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecGranules,
        0x0003,
        SIFT_SEC_FLAGS_SELF_CRC,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecDicts,
        0x0004,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecVers,
        0x0100,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecTidIndex,
        0x0101,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecDelvec,
        0x0102,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecTidHash,
        0x0103,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecRowPack,
        0x0104,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecTidOffsets,
        0x0105,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecGranuleTstride,
        0x0110,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecVariantExc,
        0x0111,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecWideStreams,
        0x0112,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecDynJsonb,
        0x0113,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecZones,
        0x0200,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPreagg,
        0x0201,
        SIFT_SEC_FLAGS_BLOCKED,
        2,
        8,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecPreaggSuper,
        0x0202,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPreaggRollup,
        0x0203,
        SIFT_SEC_FLAGS_BLOCKED,
        2,
        8,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecPreaggExcept,
        0x0204,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecSets,
        0x0205,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecHll,
        0x0206,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecKtab,
        0x0207,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecRuns,
        0x0208,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPoint,
        0x0209,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecSkipIndex,
        0x020B,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecKll,
        0x020C,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecKeyMarks,
        0x020D,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecColStats,
        0x020E,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecRangeZones,
        0x020F,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecDerivedList,
        0x0210,
        SIFT_SEC_FLAGS_BLOCKED,
        1,
        2,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecJoinSourceGens,
        0x0211,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecCompactSourceGens,
        0x0212,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecGranuleSourceGens,
        0x0213,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecCompactLineage,
        0x0214,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPreaggCdStamps,
        0x0215,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecAggTotals,
        0x0216,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecUniqueFilter,
        0x0217,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecTransformEvent,
        0x0218,
        SIFT_SEC_FLAGS_COMP,
        1,
        1,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecTransformCorrections,
        0x0219,
        SIFT_SEC_FLAGS_COMP,
        1,
        1,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecGranuleState,
        0x021A,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecLookupDeps,
        0x021B,
        SIFT_SEC_FLAGS_BLOCKED,
        1,
        2,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecLookupRawCube,
        0x021C,
        SIFT_SEC_FLAGS_BLOCKED,
        0,
        0,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecMergeableStats,
        0x021D,
        SIFT_SEC_FLAGS_COMP,
        0,
        0,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecPreaggFamilyMeta,
        0x021E,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPreaggCondStreams,
        0x021F,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecPreaggContrib,
        0x0220,
        SIFT_SEC_FLAGS_COMP,
        0,
        0,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecPreaggCellCounts,
        0x0221,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecLookupRoute,
        0x0222,
        SIFT_SEC_FLAGS_COMP,
        1,
        2,
        SIFT_SEC_CODEC_ALL
    ),
    (
        SecTimeDaymask,
        0x0223,
        SIFT_SEC_FLAGS_BASE,
        1,
        1,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecLeafStats,
        0x0300,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecSchemaDefaults,
        0x0305,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeHdr,
        0x0401,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeDict,
        0x0402,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeL0Slice,
        0x0403,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeL1,
        0x0404,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeTopk,
        0x0405,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeMonthmap,
        0x0406,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeL2,
        0x0407,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeKeydir,
        0x0408,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeEntRoute,
        0x0409,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeMapMeas,
        0x040A,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeMemberKeys,
        0x040B,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeRoot,
        0x0413,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeChunk,
        0x0414,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeCowDir,
        0x0415,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeCowChunk,
        0x0416,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeCowEm,
        0x0417,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeCowMm,
        0x0418,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeLineage,
        0x0419,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopePartOwner,
        0x041A,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopePartContrib,
        0x041B,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopePartDir,
        0x041C,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopePartCubes,
        0x041D,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeDsetStreams,
        0x041E,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopePairCkptV2,
        0x041F,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeMemberPostings,
        0x0420,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeLazyGroups,
        0x0421,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeKeyPartRoute,
        0x0422,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeAbsorbed,
        0x0423,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeOptDir,
        0x0424,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeListCube,
        0x0425,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
    (
        SecScopeDeltaJournal,
        0x0426,
        SIFT_SEC_FLAGS_BASE,
        0,
        0,
        SIFT_SEC_CODEC_NONE
    ),
);

#[inline]
pub const fn section_wire_spec(tag: u16) -> Option<SiftSectionWireSpec> {
    match SiftSectionTag::from_u16(tag) {
        Some(t) => Some(t.wire_spec()),
        None => None,
    }
}

#[inline]
pub const fn section_known(tag: u16) -> bool {
    SiftSectionTag::from_u16(tag).is_some()
}

#[inline]
pub const fn section_allows_compress(tag: u16) -> bool {
    match section_wire_spec(tag) {
        Some(spec) => (spec.allowed_flags & SIFT_SEC_FLAG_COMPRESSED) != 0,
        None => false,
    }
}

#[inline]
pub const fn section_allows_blocked(tag: u16) -> bool {
    match section_wire_spec(tag) {
        Some(spec) => (spec.allowed_flags & SIFT_SEC_FLAG_BLOCKED) != 0,
        None => false,
    }
}

#[inline]
pub const fn section_allows_no_crc(tag: u16) -> bool {
    match section_wire_spec(tag) {
        Some(spec) => (spec.allowed_flags & SIFT_SEC_FLAG_NO_CRC) != 0,
        None => false,
    }
}

#[inline]
pub const fn section_codec_valid(tag: u16, alg: u8) -> bool {
    if alg == 0 || alg >= 8 {
        return false;
    }
    match section_wire_spec(tag) {
        Some(spec) => (spec.allowed_codecs & (1u8 << alg)) != 0,
        None => false,
    }
}

/// Mirrors `sift_section_flags_allowed()` in `src/col/f2/part/format.h`.
#[inline]
pub const fn section_flags_allowed(tag: u16, flags: u16) -> bool {
    if (flags & !SIFT_SEC_FLAG_KNOWN_MASK) != 0 {
        return false;
    }
    match section_wire_spec(tag) {
        None => (flags & !(SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE)) == 0,
        Some(spec) => {
            if (flags & !spec.allowed_flags) != 0 {
                return false;
            }
            if (flags & SIFT_SEC_FLAG_COMPRESSED) != 0
                && (flags & (SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_BLOCKED)) != 0
            {
                return false;
            }
            true
        }
    }
}

pub mod part_hdr;
pub use part_hdr::*;
