//! The categories `sift_index_size_breakdown` counts the bytes of an index by
//! (`SizeCat` of `src/col/f2/inspect.c`): of a chunk by its encoding, of a
//! part section by its tag, of a page by its type.

use crate::page::SiftPageType as Page;
use crate::tags::SiftSectionTag as Sec;

pub const NAMES: [&core::ffi::CStr; 28] = [
    c"granule_tid",
    c"granule_int",
    c"granule_float",
    c"granule_num",
    c"granule_str",
    c"granule_uuid",
    c"granule_exc",
    c"dicts",
    c"zones_tstride",
    c"preagg",
    c"scope_meta",
    c"tid_index",
    c"delvec_penddel",
    c"l0_slab",
    c"col_delta",
    c"directories",
    c"manifest_meta",
    c"fsm_free",
    c"page_slack",
    c"tstride",
    c"skip_index",
    c"scope_l0_slice",
    c"scope_l1",
    c"scope_l2",
    c"scope_dayblocks",
    c"scope_topk",
    c"scope_monthmap",
    c"scope_entity_month",
];

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Category {
    GranuleTid,
    GranuleInt,
    GranuleFloat,
    GranuleNum,
    GranuleStr,
    GranuleUuid,
    GranuleExc,
    Dicts,
    ZonesTstride,
    Preagg,
    ScopeMeta,
    TidIndex,
    DelvecPendDel,
    L0Slab,
    ColDelta,
    Directories,
    ManifestMeta,
    FsmFree,
    PageSlack,
    GranuleTstride,
    SkipIndex,
    ScopeL0Slice,
    ScopeL1,
    ScopeL2,
    ScopeDayblocks,
    ScopeTopk,
    ScopeMonthmap,
    ScopeEntityMonth,
}

/// The category of a chunk of encoding `enc` (`SIFT_CENC_*` in its low byte).
pub const fn chunk_category(enc: u16) -> Category {
    match enc & 0x00FF {
        1 | 19 => Category::GranuleTid,
        7 | 16 | 17 | 20 | 25 => Category::GranuleFloat,
        11 | 12 => Category::GranuleNum,
        5 | 6 | 18 | 21 | 22 | 26 => Category::GranuleStr,
        13 | 14 | 23 => Category::GranuleUuid,
        _ => Category::GranuleInt,
    }
}

pub const fn section_category(tag: u16) -> Category {
    // The day blocks, year level and entity months of a scope are the cube's own tags.
    match tag {
        0x040C => return Category::ScopeDayblocks,
        0x040D => return Category::ScopeL2,
        0x040F => return Category::ScopeEntityMonth,
        _ => {}
    }
    let Some(tag) = Sec::from_u16(tag) else {
        return Category::ScopeMeta;
    };
    match tag {
        Sec::SecGranuleDir
        | Sec::SecTidIndex
        | Sec::SecTidOffsets
        | Sec::SecTidHash
        | Sec::SecRowPack => Category::TidIndex,
        Sec::SecDicts => Category::Dicts,
        Sec::SecZones
        | Sec::SecKeyMarks
        | Sec::SecColStats
        | Sec::SecMergeableStats
        | Sec::SecAggTotals
        | Sec::SecTimeDaymask => Category::ZonesTstride,
        Sec::SecGranuleTstride => Category::GranuleTstride,
        Sec::SecSkipIndex => Category::SkipIndex,
        Sec::SecDelvec => Category::DelvecPendDel,
        Sec::SecDerivedList
        | Sec::SecLookupDeps
        | Sec::SecLookupRawCube
        | Sec::SecLookupRoute
        | Sec::SecPreaggContrib
        | Sec::SecPreagg
        | Sec::SecPreaggSuper
        | Sec::SecPreaggRollup
        | Sec::SecPreaggExcept
        | Sec::SecPreaggFamilyMeta
        | Sec::SecPreaggCondStreams
        | Sec::SecPreaggCellCounts
        | Sec::SecSets
        | Sec::SecHll
        | Sec::SecKtab
        | Sec::SecRuns
        | Sec::SecPoint
        | Sec::SecKll => Category::Preagg,
        Sec::SecScopeL0Slice => Category::ScopeL0Slice,
        Sec::SecScopeL1 => Category::ScopeL1,
        Sec::SecScopeL2 => Category::ScopeL2,
        Sec::SecScopeTopk => Category::ScopeTopk,
        Sec::SecScopeMonthmap | Sec::SecScopeCowMm => Category::ScopeMonthmap,
        Sec::SecScopeCowEm => Category::ScopeEntityMonth,
        _ => Category::ScopeMeta,
    }
}

/// The category of a metadata page of type `raw` (not `DATA` or free).
pub const fn page_category(raw: u16) -> Category {
    match Page::from_u16(raw) {
        Some(Page::ScopeDir) => Category::ScopeMeta,
        Some(Page::Delvec | Page::PendDel) => Category::DelvecPendDel,
        Some(Page::L0Slab) => Category::L0Slab,
        Some(Page::ColDelta | Page::ColDeltaDir) => Category::ColDelta,
        Some(Page::TierDir | Page::DerivedLink | Page::KeyJrnl) => Category::Directories,
        _ => Category::ManifestMeta,
    }
}

const _: () = assert!(Category::ScopeEntityMonth as usize + 1 == NAMES.len());
