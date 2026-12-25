//! Safe Rust raw-cube planning, deduplication, and `SEC_LOOKUP_RAW_CUBE`
//! section assembly (`src/col/f2/lookup/raw_cube.c`).

use crate::le;
use crate::lookup::{RawCubeShape, SIFT_PREAGG_MAX_DIMS, raw_cube_same_payload};
use crate::lookup_codecs::{SIFT_LOOKUP_RAW_MAGIC, SIFT_LOOKUP_RAW_VERSION};
use crate::rup8;

use sift_abi::format::SIFT_PCUBE_PER_FACT;
const RAW_HDR_BYTES: usize = 40;

/// Returns true iff every dimension `(leaf, kind)` of `sub` appears in `sup`.
pub fn cube_dims_subset(sub: &RawCubeShape, sup: &RawCubeShape) -> bool {
    let sub_n = usize::from(sub.ndims);
    let sup_n = usize::from(sup.ndims);
    (0..sub_n).all(|i| {
        (0..sup_n).any(|j| sup.dim_leaf[j] == sub.dim_leaf[i] && sup.dim_kind[j] == sub.dim_kind[i])
    })
}

/// Decision for placing one mapped raw cube candidate into the deduplicated raw plan.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RawPlanMergeAction {
    /// Merged into existing slot `slot` (keep existing dims, bump max_groups/exempt).
    KeepExisting(usize),
    /// Replaced existing slot `slot` with wider `cand` (preserve max_groups/exempt).
    ReplaceExisting(usize),
    /// Appended as new slot `slot`.
    AppendNew(usize),
}

/// Deduplicates raw-cube candidates by payload equality and dimension-subset containment
/// (`sift_lookup_raw_begin` in `raw_cube.c`).
pub fn deduplicate_raw_cubes(
    cands: &[(RawCubeShape, u32, bool)],
) -> (Vec<(usize, u32, bool)>, Vec<RawPlanMergeAction>) {
    let mut kept_shapes: Vec<RawCubeShape> = Vec::new();
    let mut kept_meta: Vec<(usize, u32, bool)> = Vec::new(); // (source cand idx, max_groups, exempt)
    let mut actions = Vec::with_capacity(cands.len());

    for (ci, &(cand, cand_max_g, is_exempt)) in cands.iter().enumerate() {
        let per_fact = (cand.flags & SIFT_PCUBE_PER_FACT) != 0;
        let mut matched = None;
        for j in 0..kept_shapes.len() {
            let ex = &kept_shapes[j];
            if !raw_cube_same_payload(&cand, ex) {
                continue;
            }
            if (!per_fact || cand.ndims == ex.ndims) && cube_dims_subset(&cand, ex) {
                if cand_max_g > kept_meta[j].1 {
                    kept_meta[j].1 = cand_max_g;
                }
                if is_exempt {
                    kept_meta[j].2 = true;
                }
                matched = Some(RawPlanMergeAction::KeepExisting(j));
                break;
            }
            if !per_fact && cube_dims_subset(ex, &cand) {
                let mg = kept_meta[j].1.max(cand_max_g);
                let exm = kept_meta[j].2 || is_exempt;
                kept_shapes[j] = cand;
                kept_meta[j] = (ci, mg, exm);
                matched = Some(RawPlanMergeAction::ReplaceExisting(j));
                break;
            }
        }
        match matched {
            Some(act) => actions.push(act),
            None => {
                let j = kept_shapes.len();
                kept_shapes.push(cand);
                kept_meta.push((ci, cand_max_g, is_exempt));
                actions.push(RawPlanMergeAction::AppendNew(j));
            }
        }
    }
    (kept_meta, actions)
}

/// Assembles a complete `SEC_LOOKUP_RAW_CUBE` section from serialized dicts and embedded PAG2 bytes.
pub fn assemble_raw_cube_section(
    ng: u32,
    ncubes: u16,
    dict_wires: &[&[u8]],
    pa_bytes: &[u8],
) -> Vec<u8> {
    let n_raw = dict_wires.len().min(2);
    let mut out = vec![0u8; RAW_HDR_BYTES];
    let mut dict_off = [0u32; 2];
    let mut dict_len = [0u32; 2];
    for (i, dw) in dict_wires.iter().enumerate().take(n_raw) {
        let padded = rup8(out.len());
        out.resize(padded, 0);
        dict_off[i] = out.len() as u32;
        out.extend_from_slice(dw);
        dict_len[i] = dw.len() as u32;
    }
    let padded = rup8(out.len());
    out.resize(padded, 0);
    let preagg_off = out.len() as u32;
    let preagg_len = pa_bytes.len() as u32;
    out.extend_from_slice(pa_bytes);

    le::put_u32_at(&mut out, 0, SIFT_LOOKUP_RAW_MAGIC);
    le::put_u16_at(&mut out, 4, SIFT_LOOKUP_RAW_VERSION);
    le::put_u16_at(&mut out, 6, 0);
    le::put_u32_at(&mut out, 8, ng);
    le::put_u16_at(&mut out, 12, ncubes);
    le::put_u16_at(&mut out, 14, n_raw as u16);
    le::put_u32_at(&mut out, 16, dict_off[0]);
    le::put_u32_at(&mut out, 20, dict_off[1]);
    le::put_u32_at(&mut out, 24, dict_len[0]);
    le::put_u32_at(&mut out, 28, dict_len[1]);
    le::put_u32_at(&mut out, 32, preagg_off);
    le::put_u32_at(&mut out, 36, preagg_len);
    out
}

/// Helper keeping `SIFT_PREAGG_MAX_DIMS` accessible for raw cube callers.
pub const fn max_raw_cube_dims() -> usize {
    SIFT_PREAGG_MAX_DIMS
}
