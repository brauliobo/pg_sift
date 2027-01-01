//! The predicates of a scan on the chunks of a granule, before its other columns are read.

use super::adaptive::{ConjunctRun, SiftAdaptiveFilter};
use crate::consts::{SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED};
use crate::storage::abi::consts::SIFT_CFILT_WORDS;
use crate::storage::abi::granule::CGranuleView;
use crate::storage::abi::granule_gp::{CCfiltPred, sift_cfstr_memo_active};
use crate::storage::granule::filter::fsst::eval::granule_filter_ex_impl;
use sift_f2_part::store::state::{PredChunk, plan_whole_granule_chunks};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
use std::time::Instant;

/// The predicates of a scan bound to one granule, by their number in the scan.
pub(crate) trait GranuleConjuncts {
    /// Whether the chunk can answer the predicate and nothing has answered it yet.
    fn runnable(&self, slot: usize) -> bool;
    /// The chunk of the predicate, unless it is in memory.
    fn missing_chunk(&self, slot: usize) -> Option<PredChunk>;
    /// Where the granule starts in its part, and how many of its bytes were read with its header.
    fn placement(&self) -> (u64, u32);
    /// Reads chunks and returns the bytes that took.
    fn load(&mut self, chunks: &[i32]) -> Result<u64, SiftError>;
    fn view(&self) -> &CGranuleView;
    fn compiled(&self, slot: usize) -> &CCfiltPred;
    /// Notes that a predicate ran, and whether its answer needs no second look.
    fn ran(&mut self, slot: usize, decided: bool);
}

/// The number of rows in `active`.
pub(crate) fn count_rows(active: &[u64]) -> u32 {
    active.iter().map(|word| word.count_ones()).sum()
}

/// Clears the rows of `active` that fail a predicate and returns how many are left.
pub(crate) fn filter_granule(
    order: &mut SiftAdaptiveFilter,
    granule: &mut impl GranuleConjuncts,
    nrows: u32,
    active: &mut [u64],
) -> Result<u32, SiftError> {
    let timed = order.samples_cpu();
    let mut live = count_rows(&active[..nrows.div_ceil(64) as usize]);
    if live > 0 {
        load_together(order, granule)?;
    }
    for at in 0..order.order().len() {
        let slot = order.order()[at] as usize;
        if !granule.runnable(slot) {
            continue;
        }
        if live == 0 {
            order.skipped(slot);
            continue;
        }
        let io_bytes = granule.missing_chunk(slot).map_or(Ok(0), |chunk| granule.load(&[chunk.chunk_idx]))? as u32;
        let started = timed.then(Instant::now);
        let Some((rows_out, decided)) = run_conjunct(granule.view(), granule.compiled(slot), nrows, active, live)?
        else {
            continue;
        };
        let cpu_ns = started.map_or(0.0, |start| start.elapsed().as_nanos() as f64);
        granule.ran(slot, decided);
        order.record(slot, ConjunctRun { rows_in: live, rows_out, cpu_ns, io_bytes, granule_rows: nrows });
        live = rows_out;
    }
    order.granule_done(live > 0);
    Ok(live)
}

/// Reads the chunks of all predicates at once when they lie close together or most granules keep rows.
fn load_together(order: &SiftAdaptiveFilter, granule: &mut impl GranuleConjuncts) -> Result<(), SiftError> {
    let missing = (0..order.order().len()).filter(|&slot| granule.runnable(slot));
    let chunks: Vec<PredChunk> = missing.filter_map(|slot| granule.missing_chunk(slot)).collect();
    let (base, prefix_len) = granule.placement();
    if let Some(together) = plan_whole_granule_chunks(&chunks, base, prefix_len, order.is_dense()) {
        granule.load(&together)?;
    }
    Ok(())
}

/// Runs one predicate on its chunk as it is stored. `None` when the chunk cannot answer it.
fn run_conjunct(
    view: &CGranuleView,
    pred: &CCfiltPred,
    nrows: u32,
    active: &mut [u64],
    live: u32,
) -> Result<Option<(u32, bool)>, SiftError> {
    let mut mask = [0u64; SIFT_CFILT_WORDS + 2];
    let mut recheck = [0u64; SIFT_CFILT_WORDS + 2];
    let mut has_recheck = false;
    // SAFETY: the frame below owns nothing that an error of PostgreSQL could leave behind, and the masks outlive it.
    let answer = unsafe {
        pg_try_call(|| {
            granule_filter_ex_impl(
                sift_cfstr_memo_active().as_mut(),
                view,
                pred,
                Some(active),
                &mut mask,
                Some(&mut recheck),
                Some(&mut has_recheck),
            )
        })
    }??;
    let recheck = has_recheck.then_some(&recheck[..]);
    Ok(apply_chunk_answer(answer, &mask, recheck, nrows, active, live))
}

/// Applies the answer of a chunk to `active`. Returns the rows that are left and whether the predicate is decided.
pub fn apply_chunk_answer(
    answer: i32,
    mask: &[u64],
    recheck: Option<&[u64]>,
    nrows: u32,
    active: &mut [u64],
    live: u32,
) -> Option<(u32, bool)> {
    match answer {
        SIFT_CFILT_UNSUPPORTED => None,
        SIFT_CFILT_ALL_FALSE => {
            active.fill(0);
            Some((0, true))
        }
        SIFT_CFILT_BITS => {
            let words = nrows.div_ceil(64) as usize;
            let (mut left, mut doubt) = (0, 0);
            for (w, (row, pass)) in active[..words].iter_mut().zip(mask).enumerate() {
                let unsure = recheck.map_or(0, |bits| bits[w]);
                *row &= pass | unsure;
                if w + 1 == words && nrows % 64 != 0 {
                    *row &= (1 << (nrows % 64)) - 1;
                }
                left += row.count_ones();
                doubt |= *row & unsure;
            }
            Some((left, doubt == 0))
        }
        _ => Some((live, true)),
    }
}
