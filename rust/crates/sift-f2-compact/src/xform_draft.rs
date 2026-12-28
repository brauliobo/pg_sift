//! Safe Rust draft capture, fold correction encoding, legacy SLNG conversion,
//! and legacy lineage fallback (`transform_draft.c`, `transform_log.c`, `lineage.c`).

use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_CORR_MAGIC, SIFT_TRANSFORM_DICT_CAP, SIFT_TRANSFORM_VERSION,
    SIFT_XFORM_CORR_DELETE, SIFT_XFORM_CORR_SIGNED, SIFT_XFORM_DICT_IDENTITY,
    SIFT_XFORM_DICT_REMAPPED, SIFT_XFORM_DICT_UNAVAILABLE, SIFT_XFORM_F_ABORTED_REMOVED,
    SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_COMPLETE_CORR, SIFT_XFORM_F_COMPLETE_DST,
    SIFT_XFORM_F_COMPLETE_SRC, SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED,
    SIFT_XFORM_F_EXACT_RUNS, SIFT_XFORM_F_PARTIAL_RUNS, SIFT_XFORM_F_WHOLE_UNION,
    SIFT_XFORM_PART_DICT_IDENTITY, SIFT_XFORM_PART_DV_SETTLED, SIFT_XFORM_PART_FOLDED,
    SIFT_XFORM_PART_HAS_DV, SIFT_XFORM_RUN_EXACT, SIFT_XFORM_STATE_COL_LINEAGE,
    SIFT_XFORM_STATE_GRAN_FOLD, SIFT_XFORM_STATE_OVERFLOW, SIFT_XFORM_STATE_PART_FOLD,
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformPart,
    SiftTransformRun, SiftTransformState, xform_state_pack_cols,
};

use crate::dict::is_code_map_identity;
use crate::digest::{
    CompactLineageHdr, CompactLineageSrc, SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED,
    SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_SRC_DICT_IDENTITY, SIFT_CLNG_WHOLE_PARTS,
    SIFT_COMPACT_LINEAGE_MAGIC, SIFT_COMPACT_LINEAGE_VERSION,
};
use crate::lineage_codec::{HybridRunGran, build_concat_runs, coalesce_granule_runs};
use crate::visit::CompactVisit;
use crate::xform::SIFT_LINEAGE_F_FOLDED_DEL;
use crate::xform::SIFT_LINEAGE_F_FOLDED_DELTA;
use crate::xform::SIFT_LINEAGE_F_GRANULE_MAP;
use crate::xform::SIFT_LINEAGE_ROW_DELTA;

/// Builds a `CompactLineageHdr` + `CompactLineageSrc` slice for legacy source-gen sections.
pub fn build_legacy_lineage_fallback(
    gens: &[u64],
    joined: bool,
    gran_concat: bool,
    out_nrows: u64,
) -> (CompactLineageHdr, Vec<CompactLineageSrc>) {
    let srcs: Vec<CompactLineageSrc> = gens
        .iter()
        .map(|&g| CompactLineageSrc {
            src_gen: g,
            flags: if joined {
                SIFT_CLNG_SRC_DICT_IDENTITY
            } else {
                0
            },
            ..Default::default()
        })
        .collect();
    let flags = SIFT_CLNG_WHOLE_PARTS
        | if gran_concat {
            SIFT_CLNG_GRANULE_CONCAT
        } else {
            0
        }
        | if joined {
            SIFT_CLNG_DICT_IDENTITY
        } else {
            SIFT_CLNG_DICT_REMAPPED
        };
    let hdr = CompactLineageHdr {
        magic: SIFT_COMPACT_LINEAGE_MAGIC,
        version: SIFT_COMPACT_LINEAGE_VERSION,
        reserved: 0,
        flags,
        nsources: srcs.len() as u32,
        ngranules: 0,
        ndicts: 0,
        ncodes: 0,
        pad: 0,
        folded_att_bloom: 0,
        folded_delta_gen: 0,
        out_nrows,
    };
    (hdr, srcs)
}

/// Encodes `SEC_TRANSFORM_CORRECTIONS` (`SiftTransformCorrHdr` + `corrs` + `payload`).
pub fn encode_corr_section_wire(
    ncorrections: u32,
    fold_overflow: bool,
    corrs_bytes: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let flags = if fold_overflow {
        SIFT_XFORM_STATE_OVERFLOW as u16
    } else {
        0u16
    };
    let mut out = Vec::with_capacity(16 + corrs_bytes.len() + payload.len());
    out.extend_from_slice(&SIFT_TRANSFORM_CORR_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_TRANSFORM_VERSION.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&ncorrections.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(corrs_bytes);
    out.extend_from_slice(payload);
    out
}

/// Returns true when a batch of drafts has no useful work and no lineage dependents/consumers.
pub fn should_skip_noop_drafts(
    has_consumers: bool,
    has_dep: bool,
    draft_summaries: &[(u32, u32, u16)],
) -> bool {
    if has_consumers || has_dep {
        return false;
    }
    let useful_flags = SIFT_XFORM_F_EXACT_RUNS
        | SIFT_XFORM_F_PARTIAL_RUNS
        | SIFT_XFORM_F_DV_EXCISED
        | SIFT_XFORM_F_DELTA_FOLDED
        | SIFT_XFORM_F_COMPLETE_CORR
        | SIFT_XFORM_F_ABORTED_REMOVED;
    !draft_summaries
        .iter()
        .any(|&(nruns, ncorrs, flags)| nruns > 0 || ncorrs > 0 || (flags & useful_flags) != 0)
}

/// One folded row from `SiftLineageFoldBuf`.
pub use sift_f2_wire::common::LineageFoldedRow as FoldedRowInput;

/// Appends folded rows as `SiftTransformCorrection` + `SiftTransformFoldPayload` bytes.
pub fn build_fold_corrections(
    existing_pb: u32,
    rows: &[FoldedRowInput],
) -> (Vec<SiftTransformCorrection>, Vec<u8>) {
    let mut corrs = Vec::with_capacity(rows.len());
    let mut payload = Vec::with_capacity(rows.len() * 16);
    for (i, fr) in rows.iter().enumerate() {
        let off = existing_pb.saturating_add((i as u32) * 16);
        payload.extend_from_slice(&fr.tid.to_le_bytes());
        payload.extend_from_slice(&fr.old_row.to_le_bytes());
        payload.extend_from_slice(&fr.flags.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        let kind = if (fr.flags & SIFT_LINEAGE_ROW_DELTA) != 0 {
            SIFT_XFORM_CORR_SIGNED
        } else {
            SIFT_XFORM_CORR_DELETE
        };
        corrs.push(SiftTransformCorrection {
            consumer_identity: 0,
            source_gen: fr.old_gen,
            src_granule: fr.old_granule,
            dst_idx: 0,
            dst_granule: 0,
            kind,
            flags: fr.flags,
            payload_off: off,
            payload_len: 16,
        });
    }
    (corrs, payload)
}

/// Per-source input descriptor for `build_draft_core`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DraftSrcInput {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub ngranules: u32,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub folded: bool,
    pub delta_digest: u64,
}

/// Per-(source, leaf) dictionary mapping input for `build_draft_core`.
#[derive(Clone, Debug)]
pub struct DraftDictInput<'a> {
    pub src_idx: u32,
    pub leaf: u16,
    pub identity: bool,
    pub check_identity: bool,
    pub codes: &'a [u32],
}

/// Per-granule folded state input for `build_draft_core`.
#[derive(Clone, Debug)]
pub struct DraftGranFoldInput {
    pub src_idx: u32,
    pub granule: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub gbloom: u64,
    pub col_digests: Vec<SiftTransformColDigest>,
}

/// Per-output-granule column lineage input for `build_draft_core`.
#[derive(Clone, Debug)]
pub struct DraftColLineageInput<'a> {
    pub src_part: u32,
    pub src_g: u32,
    pub col_diff_bloom: u64,
    pub digests: &'a [SiftTransformColDigest],
}

/// Fully assembled draft payload returned by [`build_draft_core`].
#[derive(Clone, Debug, Default)]
pub struct DraftBuildOut {
    pub flags: u16,
    pub srcs: Vec<SiftTransformPart>,
    pub outs: Vec<SiftTransformPart>,
    pub runs: Vec<SiftTransformRun>,
    pub states: Vec<SiftTransformState>,
    pub dicts: Vec<SiftTransformDict>,
    pub codes: Vec<u32>,
    pub col_digests: Vec<SiftTransformColDigest>,
}

pub struct BuildDraftCoreArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub srcs_in: &'a0 [DraftSrcInput],
    pub dicts_in: &'a1 [DraftDictInput<'a2>],
    pub want_dicts: bool,
    pub part_fold_bloom_cut: Option<(u64, u64)>,
    pub gran_folds: &'a3 [DraftGranFoldInput],
    pub col_lineage_grans: &'a4 [DraftColLineageInput<'a5>],
    pub out_gen: u64,
    pub out_nrows: u64,
    pub out_ndead: u64,
    pub out_ngranules: u32,
    pub all_settled_ok: bool,
    pub aborted_removed: bool,
    pub concat: bool,
    pub hybrid_grans: Option<&'a6 [HybridRunGran]>,
    pub all_grans_mapped: bool,
    pub visit: &'a7 mut dyn FnMut(CompactVisit),
}
impl core::fmt::Debug for BuildDraftCoreArgs<'_, '_, '_, '_, '_, '_, '_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BuildDraftCoreArgs").finish_non_exhaustive()
    }
}
/// Builds a complete Format 2.3/2.4 transformation draft for hybrid or full compaction.
pub fn build_draft_core(
    BuildDraftCoreArgs {
        srcs_in,
        dicts_in,
        want_dicts,
        part_fold_bloom_cut,
        gran_folds,
        col_lineage_grans,
        out_gen,
        out_nrows,
        out_ndead,
        out_ngranules,
        mut all_settled_ok,
        aborted_removed,
        concat,
        hybrid_grans,
        all_grans_mapped,
        visit,
    }: BuildDraftCoreArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> DraftBuildOut {
    let mut out = DraftBuildOut {
        flags: SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST,
        outs: vec![SiftTransformPart {
            generation: out_gen,
            rows: out_nrows,
            ndead: out_ndead,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: out_ngranules,
            flags: 0,
        }],
        ..Default::default()
    };
    let mut expected_live = 0u64;
    let mut any_dv = false;
    let mut any_fold = false;

    out.srcs.reserve(srcs_in.len());
    let mut src_dict_id = vec![want_dicts; srcs_in.len()];
    for s in srcs_in {
        let settled = s.has_dv && s.dv_settled;
        let ndead = if settled { s.ndead.min(s.nrows) } else { 0 };
        if s.has_dv && !settled {
            all_settled_ok = false;
        }
        let mut pflags = 0u32;
        if s.has_dv {
            pflags |= SIFT_XFORM_PART_HAS_DV;
        }
        if settled {
            pflags |= SIFT_XFORM_PART_DV_SETTLED;
        }
        if s.folded {
            pflags |= SIFT_XFORM_PART_FOLDED;
            any_fold = true;
        }
        expected_live = expected_live.saturating_add(s.nrows.saturating_sub(ndead));
        any_dv |= ndead > 0;
        out.srcs.push(SiftTransformPart {
            generation: s.part_gen,
            rows: s.nrows,
            ndead,
            dv_gen: if settled { s.dv_gen } else { 0 },
            delta_digest: if s.folded { s.delta_digest } else { 0 },
            ngranules: s.ngranules,
            flags: pflags,
        });
    }

    if want_dicts {
        for di in dicts_in {
            let ident = if di.check_identity {
                visit(CompactVisit::CodeMapIsIdentity);
                is_code_map_identity(di.codes)
            } else {
                di.identity
            };
            if !ident && (di.src_idx as usize) < src_dict_id.len() {
                src_dict_id[di.src_idx as usize] = false;
            }
            let mut de = SiftTransformDict {
                src_idx: di.src_idx,
                dst_idx: 0,
                leaf: di.leaf,
                flags: 0,
                ncodes: 0,
                code_off: 0,
                reserved: 0,
            };
            if ident {
                de.flags = SIFT_XFORM_DICT_IDENTITY;
            } else if !di.codes.is_empty()
                && ((out.codes.len() as u64) + (di.codes.len() as u64)) * 4
                    <= SIFT_TRANSFORM_DICT_CAP
            {
                de.flags = SIFT_XFORM_DICT_REMAPPED;
                de.ncodes = di.codes.len() as u32;
                de.code_off = out.codes.len() as u32;
                out.codes.extend_from_slice(di.codes);
            } else {
                de.flags = SIFT_XFORM_DICT_UNAVAILABLE;
            }
            out.dicts.push(de);
        }
    }
    for (i, &id) in src_dict_id.iter().enumerate() {
        if id {
            out.srcs[i].flags |= SIFT_XFORM_PART_DICT_IDENTITY;
        }
    }

    if all_settled_ok && out_nrows == expected_live {
        out.flags |= SIFT_XFORM_F_WHOLE_UNION;
    }
    if any_dv {
        out.flags |= SIFT_XFORM_F_DV_EXCISED;
    }
    if aborted_removed {
        out.flags |= SIFT_XFORM_F_ABORTED_REMOVED;
    }

    if any_fold {
        let (bloom, cut) = part_fold_bloom_cut.unwrap_or((0, 0));
        out.flags |= SIFT_XFORM_F_DELTA_FOLDED;
        out.states.push(SiftTransformState {
            src_idx: 0,
            granule: u32::MAX,
            dv_gen: 0,
            delta_cut: cut,
            delta_hash_lo: bloom,
            delta_hash_hi: 0,
            ndead: 0,
            flags: SIFT_XFORM_STATE_PART_FOLD,
        });
        for gf in gran_folds {
            let col_off = out.col_digests.len() as u32;
            let gncols = gf.col_digests.len() as u32;
            out.col_digests.extend_from_slice(&gf.col_digests);
            out.states.push(SiftTransformState {
                src_idx: gf.src_idx,
                granule: gf.granule,
                dv_gen: gf.dv_gen,
                delta_cut: gf.delta_cut,
                delta_hash_lo: gf.gbloom,
                delta_hash_hi: xform_state_pack_cols(col_off, gncols),
                ndead: 0,
                flags: SIFT_XFORM_STATE_GRAN_FOLD,
            });
            out.flags |= SIFT_XFORM_F_COL_LINEAGE;
        }
    }
    for cl in col_lineage_grans {
        let col_off = out.col_digests.len() as u32;
        let ncols = cl.digests.len() as u32;
        out.col_digests.extend_from_slice(cl.digests);
        out.states.push(SiftTransformState {
            src_idx: cl.src_part,
            granule: cl.src_g,
            dv_gen: 0,
            delta_cut: 0,
            delta_hash_lo: cl.col_diff_bloom,
            delta_hash_hi: xform_state_pack_cols(col_off, ncols),
            ndead: 0,
            flags: SIFT_XFORM_STATE_COL_LINEAGE,
        });
        out.flags |= SIFT_XFORM_F_COL_LINEAGE;
    }

    visit(CompactVisit::FinalizeDraftFoldState);
    if let Some(grans) = hybrid_grans
        && all_grans_mapped
    {
        visit(CompactVisit::CoalesceGranuleRuns);
        out.runs = coalesce_granule_runs(grans, &out.srcs, false);
        out.flags |= SIFT_XFORM_F_EXACT_RUNS;
        return out;
    }
    if concat && (out.flags & SIFT_XFORM_F_WHOLE_UNION) != 0 {
        visit(CompactVisit::FinalizeDraftConcatRuns);
        if let Some(runs) = build_concat_runs(&out.srcs, out_ngranules) {
            out.runs = runs;
            out.flags |= SIFT_XFORM_F_EXACT_RUNS;
        }
    } else if let Some(grans) = hybrid_grans
        && !grans.is_empty()
    {
        visit(CompactVisit::CoalesceGranuleRuns);
        out.runs = coalesce_granule_runs(grans, &out.srcs, true);
        if !out.runs.is_empty() {
            out.flags |= SIFT_XFORM_F_PARTIAL_RUNS;
        }
    }
    out
}

/// Converts a legacy Format 2.2 SLNG event into a Format 2.3 draft payload.
pub fn draft_from_legacy_slng(
    ev_flags: u32,
    old_parts: &[(u64, u64, u64, u32)],
    new_parts: &[(u64, u64, u64, u32)],
    gran_maps: &[(u64, u32, u32, u32)],
) -> DraftBuildOut {
    let mut flags =
        SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST | SIFT_XFORM_F_WHOLE_UNION;
    if (ev_flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0 {
        flags |= SIFT_XFORM_F_EXACT_RUNS;
    }
    if (ev_flags & SIFT_LINEAGE_F_FOLDED_DEL) != 0 {
        flags |= SIFT_XFORM_F_DV_EXCISED;
    }
    if (ev_flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0 {
        flags |= SIFT_XFORM_F_DELTA_FOLDED;
    }
    let to_parts = |ps: &[(u64, u64, u64, u32)]| -> Vec<SiftTransformPart> {
        ps.iter()
            .map(|&(generation, rows, ndead, ngranules)| SiftTransformPart {
                generation,
                rows,
                ndead,
                dv_gen: 0,
                delta_digest: 0,
                ngranules,
                flags: 0,
            })
            .collect()
    };
    let srcs = to_parts(old_parts);
    let outs = to_parts(new_parts);
    let runs: Vec<SiftTransformRun> = gran_maps
        .iter()
        .map(|&(old_gen, old_g, new_g, count)| {
            let si = srcs
                .iter()
                .position(|s| s.generation == old_gen)
                .unwrap_or(0) as u32;
            SiftTransformRun {
                src_idx: si,
                src_first: old_g,
                dst_idx: 0,
                dst_first: new_g,
                count,
                flags: SIFT_XFORM_RUN_EXACT,
            }
        })
        .collect();
    DraftBuildOut {
        flags,
        srcs,
        outs,
        runs,
        ..Default::default()
    }
}
