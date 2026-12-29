//! Single-pass planned micro-block decoders for PAG2 v8/v9 SoA granules.
//!
//! Used after [`crate::soa::prune::soa_plan_blocks`] has already parsed and
//! filtered the block directory so callers read only surviving micro-block byte
//! ranges and decode them without re-parsing the directory.

use sift_host::SiftError;

use crate::soa::prune::{PreaggReadSpec, SoaDecodeStats, SoaSkipPlan};
use crate::soa_read::aos::{AosCellLayout, SoaAosUnpackResult, decode_aos_blocks_into};
use crate::soa_read::{PreaggSoaGran, SoaReuseResult, decode_block};
use crate::wire::{PreaggCubeDesc, corrupt};

fn prepare_planned(plan: &SoaSkipPlan, blocks: &[&[u8]]) -> Result<(SoaDecodeStats, bool), SiftError> {
    let stats = SoaDecodeStats {
        blocks_total: plan.verdict.blocks_total,
        blocks_decoded: plan.kept_blocks.len() as u32,
        blocks_pruned: plan.verdict.blocks_pruned,
        stream_bytes_decoded: 0,
    };
    if plan.verdict.budget_exceeded || plan.kept_cells == 0 {
        return Ok((stats, true));
    }
    if blocks.len() != plan.kept_blocks.len() {
        return Err(corrupt("planned block slice count mismatch"));
    }
    Ok((stats, false))
}

/// Decodes pre-selected micro-block byte slices directly into a flat AoS buffer
/// using an existing [`SoaSkipPlan`] without re-parsing the block directory.
pub fn soa_decode_planned_blocks_into<'a, F>(
    cd: &PreaggCubeDesc,
    plan: &SoaSkipPlan,
    blocks: &[&[u8]],
    spec: Option<&PreaggReadSpec>,
    alloc_buf: F,
) -> Result<SoaAosUnpackResult, SiftError>
where
    F: FnOnce(usize) -> Option<&'a mut [u8]>,
{
    let (stats, empty) = prepare_planned(plan, blocks)?;
    if empty {
        return Ok(SoaAosUnpackResult {
            ncells: 0,
            pruned_all: !plan.verdict.budget_exceeded,
            budget_exceeded: plan.verdict.budget_exceeded,
            stats,
        });
    }
    let layout = AosCellLayout::from_cube(cd);
    let iter = plan
        .kept_blocks
        .iter()
        .zip(blocks.iter())
        .map(|(kb, &blk)| (kb.ncells as usize, blk));
    decode_aos_blocks_into(
        cd,
        &layout,
        plan.kept_cells,
        plan.max_blk_cells,
        iter,
        spec,
        stats,
        alloc_buf,
    )
}

/// Decodes pre-selected micro-block byte slices directly into a reusable
/// [`PreaggSoaGran`] using an existing [`SoaSkipPlan`].
pub fn soa_decode_planned_blocks_into_soa(
    cd: &PreaggCubeDesc,
    plan: &SoaSkipPlan,
    blocks: &[&[u8]],
    spec: Option<&PreaggReadSpec>,
    soa_dst: &mut PreaggSoaGran,
) -> Result<SoaReuseResult, SiftError> {
    let (mut stats, empty) = prepare_planned(plan, blocks)?;
    if empty {
        return Ok(SoaReuseResult {
            ncells: 0,
            pruned_all: !plan.verdict.budget_exceeded,
            budget_exceeded: plan.verdict.budget_exceeded,
            stats,
        });
    }
    let (dm, mm) = spec.map_or((u16::MAX, u16::MAX), |s| (s.dim_mask, s.meas_mask));
    soa_dst.prepare_for(cd, dm, mm, plan.kept_cells);
    let mut out_pos = 0usize;
    for (kb, &blk) in plan.kept_blocks.iter().zip(blocks.iter()) {
        let n = kb.ncells as usize;
        decode_block(cd, blk, n, spec, None, Some(soa_dst), out_pos, &mut stats)?;
        out_pos += n;
    }
    Ok(SoaReuseResult {
        ncells: plan.kept_cells,
        pruned_all: false,
        budget_exceeded: false,
        stats,
    })
}
