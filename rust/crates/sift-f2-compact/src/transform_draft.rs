//! Mutable transformation log draft builder (`src/col/f2/compact/transform_draft.c`)
//! capturing hybrid, full, and join compactions into wire-exact `TRME` v1..v2
//! events with bit-58 per-column content digests and Format 2.4 row corrections.

use sift_f2_manifest::SiftPartDesc;
use sift_f2_wire::tags::SIFT_PART_FLAG_DV_SETTLED;
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_DICT_CAP, SIFT_TRANSFORM_EVENT_MAGIC, SIFT_TRANSFORM_VERSION,
    SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_DICT_IDENTITY, SIFT_XFORM_DICT_REMAPPED,
    SIFT_XFORM_DICT_UNAVAILABLE, SIFT_XFORM_F_ABORTED_REMOVED, SIFT_XFORM_F_COL_LINEAGE,
    SIFT_XFORM_F_COMPLETE_CORR, SIFT_XFORM_F_COMPLETE_DST, SIFT_XFORM_F_COMPLETE_SRC,
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED, SIFT_XFORM_F_EXACT_RUNS,
    SIFT_XFORM_F_PARTIAL_RUNS, SIFT_XFORM_F_WHOLE_UNION, SIFT_XFORM_PART_DICT_IDENTITY,
    SIFT_XFORM_PART_DV_SETTLED, SIFT_XFORM_PART_FOLDED, SIFT_XFORM_PART_HAS_DV,
    SIFT_XFORM_RUN_COL_LINEAGE, SIFT_XFORM_RUN_DELTA_FOLDED, SIFT_XFORM_RUN_DV_EXCISED,
    SIFT_XFORM_RUN_EXACT, SIFT_XFORM_STATE_COL_LINEAGE, SIFT_XFORM_STATE_PART_FOLD,
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformEvent,
    SiftTransformPart, SiftTransformRun, SiftTransformState, TransformEventWire,
    xform_state_pack_cols,
};
use sift_host::BlockNo;

use crate::dead::CompactResult;
use crate::dict::{CorrRowBuf, DictMerge, is_code_map_identity};
use crate::hybrid::{HybridDictPlan, HybridOutGran};

/// Mutable draft built during compaction before manifest commit (`SiftTransformDraft`).
#[derive(Clone, Debug, Default)]
pub struct TransformDraft {
    pub part_id: u64,
    pub flags: u16,
    pub srcs: Vec<SiftTransformPart>,
    pub outs: Vec<SiftTransformPart>,
    pub runs: Vec<SiftTransformRun>,
    pub states: Vec<SiftTransformState>,
    pub dicts: Vec<SiftTransformDict>,
    pub codes: Vec<u32>,
    pub col_digests: Vec<SiftTransformColDigest>,
    pub corrs: Vec<SiftTransformCorrection>,
    pub corr_payload: Vec<u8>,
    pub fold_overflow: bool,
}

fn make_xform_part(d: &SiftPartDesc, dict_identity: bool, folded: bool) -> SiftTransformPart {
    let has_dv = BlockNo::new(d.dv_blk).is_valid();
    let settled = has_dv && (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0;
    let mut flags = 0u32;
    if folded {
        flags |= SIFT_XFORM_PART_FOLDED;
    }
    if dict_identity {
        flags |= SIFT_XFORM_PART_DICT_IDENTITY;
    }
    if settled {
        flags |= SIFT_XFORM_PART_DV_SETTLED;
    }
    if has_dv {
        flags |= SIFT_XFORM_PART_HAS_DV;
    }
    SiftTransformPart {
        generation: d.part_gen,
        rows: d.nrows,
        ndead: if settled { d.ndead.min(d.nrows) } else { 0 },
        dv_gen: if settled { d.dv_gen } else { 0 },
        delta_digest: 0,
        ngranules: d.ngranules,
        flags,
    }
}

impl TransformDraft {
    /// Captures a hybrid compaction draft including exact/partial granule runs,
    /// dictionary remaps, and Format 2.5 bit-58 per-column content digests
    /// (`sift_transform_draft_capture_hybrid`).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_hybrid(
        part_id: u64,
        inputs: &[SiftPartDesc],
        out_desc: &SiftPartDesc,
        grans: &[HybridOutGran],
        dp: Option<&HybridDictPlan>,
        res: &CompactResult,
        emit_v2_col_lineage: bool,
    ) -> Self {
        let mut d = Self {
            part_id,
            flags: SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST,
            ..Self::default()
        };
        let mut expected_live = 0u64;
        let mut all_settled = res.aborted_dropped == 0;
        let mut any_dv = res.dead_dropped > 0;
        for (i, sd) in inputs.iter().enumerate() {
            let has_dv = BlockNo::new(sd.dv_blk).is_valid();
            let settled = has_dv && (sd.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0;
            if has_dv && !settled {
                all_settled = false;
            }
            let dict_id = dp
                .is_none_or(|plan| (0..plan.ncols).all(|c| plan.map_identity[i * plan.ncols + c]));
            let xp = make_xform_part(sd, dict_id, false);
            expected_live = expected_live.saturating_add(xp.rows.saturating_sub(xp.ndead));
            any_dv |= xp.ndead > 0;
            d.srcs.push(xp);
            if let Some(plan) = dp {
                for c in 0..plan.ncols {
                    let id = plan.map_identity[i * plan.ncols + c];
                    if id {
                        d.dicts.push(SiftTransformDict {
                            src_idx: i as u32,
                            dst_idx: 0,
                            leaf: c as u16,
                            flags: SIFT_XFORM_DICT_IDENTITY,
                            ncodes: 0,
                            code_off: 0,
                            reserved: 0,
                        });
                    } else {
                        let cm = &plan.code_maps[i * plan.ncols + c];
                        d.push_dict_map(i as u32, 0, c as u16, (!cm.is_empty()).then_some(cm));
                    }
                }
            }
        }
        d.outs.push(make_xform_part(out_desc, true, false));
        if all_settled && out_desc.nrows == expected_live {
            d.flags |= SIFT_XFORM_F_WHOLE_UNION;
        }
        if any_dv {
            d.flags |= SIFT_XFORM_F_DV_EXCISED;
        }
        if res.aborted_dropped > 0 {
            d.flags |= SIFT_XFORM_F_ABORTED_REMOVED;
        }

        let mut mapped_count = 0usize;
        let mut has_col_lineage = false;
        for (dst_g, og) in grans.iter().enumerate() {
            if !og.is_pass && !og.has_lineage_src && !og.has_col_lineage {
                continue;
            }
            mapped_count += 1;
            let mut rflags = SIFT_XFORM_RUN_EXACT;
            if !og.is_pass && d.srcs[usize::from(og.src_part)].ndead > 0 {
                rflags |= SIFT_XFORM_RUN_DV_EXCISED;
            }
            if og.has_col_lineage && emit_v2_col_lineage {
                rflags |= SIFT_XFORM_RUN_COL_LINEAGE;
                has_col_lineage = true;
                if let Some(ref cds) = og.out_col_digests {
                    let col_off = d.col_digests.len() as u32;
                    let col_cnt = cds.len() as u32;
                    d.col_digests.extend_from_slice(cds);
                    d.states.push(SiftTransformState {
                        src_idx: u32::from(og.src_part),
                        granule: og.src_g,
                        dv_gen: d.srcs[usize::from(og.src_part)].dv_gen,
                        delta_cut: 0,
                        delta_hash_lo: og.col_diff_bloom,
                        delta_hash_hi: xform_state_pack_cols(col_off, col_cnt),
                        ndead: 0,
                        flags: SIFT_XFORM_STATE_COL_LINEAGE,
                    });
                }
            }
            if let Some(last) = d.runs.last_mut()
                && last.src_idx == u32::from(og.src_part)
                && last.src_first + last.count == og.src_g
                && last.dst_idx == 0
                && last.dst_first + last.count == dst_g as u32
                && last.flags == rflags
            {
                last.count += 1;
            } else {
                d.runs.push(SiftTransformRun {
                    src_idx: u32::from(og.src_part),
                    src_first: og.src_g,
                    dst_idx: 0,
                    dst_first: dst_g as u32,
                    count: 1,
                    flags: rflags,
                });
            }
        }
        if mapped_count == grans.len() && !grans.is_empty() {
            d.flags |= SIFT_XFORM_F_EXACT_RUNS;
        } else if mapped_count > 0 {
            d.flags |= SIFT_XFORM_F_PARTIAL_RUNS;
        }
        if has_col_lineage {
            d.flags |= SIFT_XFORM_F_COL_LINEAGE;
        }
        d
    }

    /// Captures a full/join compaction draft (`sift_transform_draft_capture_full`).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_full(
        part_id: u64,
        inputs: &[SiftPartDesc],
        outputs: &[SiftPartDesc],
        dm: Option<&DictMerge>,
        whole_parts: bool,
        concat: bool,
        folded_att_bloom: Option<(u64, u64)>,
        res: &CompactResult,
    ) -> Self {
        let mut d = Self {
            part_id,
            flags: SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST,
            ..Self::default()
        };
        let mut expected_live = 0u64;
        let mut any_dv = res.dead_dropped > 0;
        let has_fold = folded_att_bloom.is_some();

        for (i, sd) in inputs.iter().enumerate() {
            let dict_id = dm.is_none_or(|m| {
                (0..m.ncols).all(|c| {
                    let cm = &m.maps[i * m.ncols + c];
                    cm.is_empty() || is_code_map_identity(&cm.to)
                })
            });
            let xp = make_xform_part(sd, dict_id, has_fold);
            expected_live = expected_live.saturating_add(xp.rows.saturating_sub(xp.ndead));
            any_dv |= xp.ndead > 0;
            d.srcs.push(xp);
            if let Some(m) = dm {
                for c in 0..m.ncols {
                    let cm = &m.maps[i * m.ncols + c];
                    if !cm.is_empty() {
                        if is_code_map_identity(&cm.to) {
                            d.dicts.push(SiftTransformDict {
                                src_idx: i as u32,
                                dst_idx: 0,
                                leaf: c as u16,
                                flags: SIFT_XFORM_DICT_IDENTITY,
                                ncodes: 0,
                                code_off: 0,
                                reserved: 0,
                            });
                        } else {
                            d.push_dict_map(i as u32, 0, c as u16, Some(&cm.to));
                        }
                    }
                }
            }
        }
        let mut out_rows = 0u64;
        for od in outputs {
            out_rows = out_rows.saturating_add(od.nrows);
            d.outs.push(make_xform_part(od, true, false));
        }
        if whole_parts && out_rows == expected_live {
            d.flags |= SIFT_XFORM_F_WHOLE_UNION;
        }
        if any_dv {
            d.flags |= SIFT_XFORM_F_DV_EXCISED;
        }
        if res.aborted_dropped > 0 {
            d.flags |= SIFT_XFORM_F_ABORTED_REMOVED;
        }
        if let Some((bloom, delta_cut)) = folded_att_bloom {
            d.flags |= SIFT_XFORM_F_DELTA_FOLDED;
            d.states.push(SiftTransformState {
                src_idx: 0,
                granule: 0,
                dv_gen: 0,
                delta_cut,
                delta_hash_lo: bloom,
                delta_hash_hi: 0,
                ndead: 0,
                flags: SIFT_XFORM_STATE_PART_FOLD,
            });
        }
        if concat && outputs.len() == 1 {
            let mut dst_g = 0u32;
            let rflags = SIFT_XFORM_RUN_EXACT
                | if any_dv { SIFT_XFORM_RUN_DV_EXCISED } else { 0 }
                | if has_fold {
                    SIFT_XFORM_RUN_DELTA_FOLDED
                } else {
                    0
                };
            for (i, sd) in inputs.iter().enumerate() {
                if sd.ngranules > 0 {
                    d.runs.push(SiftTransformRun {
                        src_idx: i as u32,
                        src_first: 0,
                        dst_idx: 0,
                        dst_first: dst_g,
                        count: sd.ngranules,
                        flags: rflags,
                    });
                    dst_g += sd.ngranules;
                }
            }
            if !d.runs.is_empty() {
                d.flags |= SIFT_XFORM_F_EXACT_RUNS;
            }
        }
        d
    }

    /// Attaches Format 2.4 row-delta corrections captured in `buf` (`sift_corr_row_attach_draft`).
    pub fn attach_corr_buf(&mut self, buf: &CorrRowBuf) {
        if !buf.enabled {
            return;
        }
        self.corrs = buf.corrs.clone();
        self.corr_payload = buf.payload.clone();
        self.fold_overflow = buf.overflow;
        if !buf.overflow && !buf.corrs.is_empty() {
            self.flags |= SIFT_XFORM_F_COMPLETE_CORR;
        }
    }

    pub fn push_dict_map(&mut self, src_idx: u32, dst_idx: u32, leaf: u16, map: Option<&[u32]>) {
        if let Some(m) = map
            && !m.is_empty()
            && ((self.codes.len() + m.len()) as u64) * 4 <= SIFT_TRANSFORM_DICT_CAP
        {
            let code_off = self.codes.len() as u32;
            self.codes.extend_from_slice(m);
            self.dicts.push(SiftTransformDict {
                src_idx,
                dst_idx,
                leaf,
                flags: SIFT_XFORM_DICT_REMAPPED,
                ncodes: m.len() as u32,
                code_off,
                reserved: 0,
            });
        } else {
            self.dicts.push(SiftTransformDict {
                src_idx,
                dst_idx,
                leaf,
                flags: SIFT_XFORM_DICT_UNAVAILABLE,
                ncodes: 0,
                code_off: 0,
                reserved: 0,
            });
        }
    }

    /// Converts this draft into a wire-exact [`TransformEventWire`] (`TRME` v1 or v2).
    pub fn to_event_wire(
        &self,
        seq: u64,
        manifest_before: u64,
        manifest_after: u64,
    ) -> TransformEventWire {
        let use_v2 = (self.flags & SIFT_XFORM_F_COL_LINEAGE) != 0 || !self.col_digests.is_empty();
        TransformEventWire {
            hdr: SiftTransformEvent {
                magic: SIFT_TRANSFORM_EVENT_MAGIC,
                version: if use_v2 {
                    SIFT_TRANSFORM_VERSION_V2
                } else {
                    SIFT_TRANSFORM_VERSION
                },
                flags: self.flags,
                bytes: 0,
                crc32c: 0,
                seq,
                manifest_before,
                manifest_after,
                part_id: self.part_id,
                nsrc: self.srcs.len() as u32,
                nout: self.outs.len() as u32,
                nruns: self.runs.len() as u32,
                nstates: self.states.len() as u32,
                ndicts: self.dicts.len() as u32,
                ncodes: self.codes.len() as u32,
                ncorrections: self.corrs.len() as u32,
                ncol_digests: if use_v2 {
                    self.col_digests.len() as u32
                } else {
                    0
                },
            },
            srcs: self.srcs.clone(),
            outs: self.outs.clone(),
            runs: self.runs.clone(),
            states: self.states.clone(),
            dicts: self.dicts.clone(),
            codes: self.codes.clone(),
            col_digests: if use_v2 {
                self.col_digests.clone()
            } else {
                Vec::new()
            },
        }
    }
}
