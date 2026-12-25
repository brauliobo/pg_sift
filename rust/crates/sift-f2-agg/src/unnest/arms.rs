//! Fused multi-arm unnest (`unnest/arms.c`) and two-stream unnest
//! (`unnest/two_stream*.c`).

use sift_agg_group::AggGroup;
use sift_host::{Host, SiftError};

use crate::unnest::{UnnestArrayBatch, UnnestElemPred, UnnestStats, pull_unnest_into_group};

/// One arm sharing an unnest array scan (`unnest/arms.c`).
#[derive(Debug)]
pub struct FusedUnnestArm<'g> {
    pub arm_id: usize,
    pub elem_pred: Option<UnnestElemPred>,
    pub group: &'g mut AggGroup,
}

/// Combined stats across fused unnest arms.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FusedUnnestStats {
    pub arms_fed: usize,
    pub total_pairs_emitted: u64,
}

/// Runs multiple unnest arms over one shared [`UnnestArrayBatch`] without re-reading
/// parent columns from storage.
pub fn run_fused_unnest_arms<H: Host>(
    host: &H,
    batch: &UnnestArrayBatch,
    arms: &mut [FusedUnnestArm<'_>],
) -> Result<FusedUnnestStats, SiftError> {
    let mut out = FusedUnnestStats::default();
    for arm in arms.iter_mut() {
        let st = pull_unnest_into_group(host, batch, None, arm.elem_pred.as_ref(), arm.group)?;
        out.arms_fed += 1;
        out.total_pairs_emitted += st.pairs_emitted;
    }
    Ok(out)
}

/// Two-stream unnest input where `gate_stream` acts as an `EXISTS (...)` semi-join
/// filter on parent rows before `emit_stream` expands pairs (`unnest/two_stream.c`).
#[derive(Clone, Debug)]
pub struct TwoStreamBatch<'a> {
    pub gate_stream: &'a UnnestArrayBatch,
    pub gate_pred: &'a UnnestElemPred,
    pub emit_stream: &'a UnnestArrayBatch,
    pub emit_pred: Option<&'a UnnestElemPred>,
}

/// Stats from a two-stream unnest pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TwoStreamRowStats {
    pub parents_checked: u64,
    pub parents_passed_gate: u64,
    pub emit_stats: UnnestStats,
}

/// Evaluates `gate_stream` with `gate_pred` (parent passes iff at least one gate
/// element matches) and expands only passing parent rows from `emit_stream`.
pub fn run_two_stream_unnest<H: Host>(
    host: &H,
    ts: &TwoStreamBatch<'_>,
    group: &mut AggGroup,
) -> Result<TwoStreamRowStats, SiftError> {
    let n = ts.gate_stream.n_parents().min(ts.emit_stream.n_parents());
    let mut passing_parents = Vec::with_capacity(n);

    for p in 0..n {
        let mut matched = false;
        for e in ts.gate_stream.elem_range(p) {
            let ev = ts.gate_stream.elem_vals[e];
            let dc = ts.gate_stream.elem_dict_codes.as_ref().and_then(|c| c[e]);
            if ts.gate_pred.matches(ev, dc) {
                matched = true;
                break;
            }
        }
        if matched {
            passing_parents.push(p);
        }
    }

    let emit_stats = pull_unnest_into_group(
        host,
        ts.emit_stream,
        Some(&passing_parents),
        ts.emit_pred,
        group,
    )?;

    Ok(TwoStreamRowStats {
        parents_checked: n as u64,
        parents_passed_gate: passing_parents.len() as u64,
        emit_stats,
    })
}
