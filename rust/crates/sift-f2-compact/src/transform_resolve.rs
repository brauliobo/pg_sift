//! Multi-hop compaction lineage replay (`transform_resolve.c`) feeding
//! `sift-f2-derived` and `sift-f2-scope-store` zero-decode handoffs, plus a
//! bounded LRU `TransformRootCache` (`transform_root_cache.c`).

use sift_f2_wire::transform_log::{
    SIFT_XFORM_DICT_REMAPPED, SIFT_XFORM_PART_DICT_IDENTITY, SIFT_XFORM_PART_FOLDED,
    SiftTransformPart,
};

use crate::digest::{
    CompactLineageDict, CompactLineageSrc, SIFT_CLNG_DICT_UNMAPPED, SIFT_CLNG_SRC_DICT_IDENTITY,
    SIFT_CLNG_SRC_FOLDED,
};

// ---------------------------------------------------------------------------
// Bounded Per-Relation `TransformRootCache` (`transform_root_cache.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Multi-Hop Compaction Replay (`transform_resolve.c`)
// ---------------------------------------------------------------------------

pub(crate) fn lineage_src_from_xform(
    sp: &SiftTransformPart,
    parent_flags: u32,
) -> CompactLineageSrc {
    let dict_id = (sp.flags & SIFT_XFORM_PART_DICT_IDENTITY) != 0
        && (parent_flags & SIFT_CLNG_SRC_DICT_IDENTITY) != 0;
    let folded =
        (sp.flags & SIFT_XFORM_PART_FOLDED) != 0 || (parent_flags & SIFT_CLNG_SRC_FOLDED) != 0;
    CompactLineageSrc {
        src_gen: sp.generation,
        dv_gen: sp.dv_gen,
        live_rows: sp.rows.saturating_sub(sp.ndead.min(sp.rows)),
        ndead: sp.ndead.min(u64::from(u32::MAX)) as u32,
        ngranules: sp.ngranules,
        flags: (if folded { SIFT_CLNG_SRC_FOLDED } else { 0 })
            | (if dict_id {
                SIFT_CLNG_SRC_DICT_IDENTITY
            } else {
                0
            }),
        reserved: 0,
    }
}

pub(crate) fn pack_lineage_dict_entry(
    src_idx: u32,
    leaf: u16,
    dict_flags: u16,
    codes: &[u32],
    packed_codes: &mut Vec<u32>,
    cap_bytes: u64,
) -> CompactLineageDict {
    let mut entry = CompactLineageDict {
        src_idx: src_idx as u16,
        leaf,
        ncodes: 0,
        off: 0,
        flags: 0,
    };
    if (dict_flags & SIFT_XFORM_DICT_REMAPPED) != 0
        && !codes.is_empty()
        && ((packed_codes.len() + codes.len()) as u64) * 4 <= cap_bytes
    {
        entry.ncodes = codes.len() as u32;
        entry.off = packed_codes.len() as u32;
        packed_codes.extend_from_slice(codes);
    } else {
        entry.flags |= SIFT_CLNG_DICT_UNMAPPED;
    }
    entry
}
