//! Merges segments of similar size, so that their number stays small and each document is rewritten once for each size.
//!
//! The sources are read through mappings of their own while queries go on. The manifest is replaced first, then what queries
//! read, then the old files go: a crash leaves the old state or the new one, and what neither names is removed at the next open.
use std::sync::Arc;

use sift_bm25::merge_policy::{MergePlanSeg, merge_reducible_counts, pick_merge_plan};
use sift_host::SiftError;

use crate::bridge::{Mapped, SegmentEntry};
use crate::index::{Index, NewSegment, State};
use crate::manifest::{Segment, log_file, segment_file};
use crate::{files, rewrite};

const SMALLEST_TIER: u64 = 1 << 20;
const PAGES_PER_SUPERBLOCK: i64 = 256;
const MIN_LOG: u64 = 65536;

struct Plan {
    sources: Vec<Arc<Mapped>>,
    /// Writes the event log anew, also when no document goes.
    compact: bool,
}

/// Merges what the policy picks until it picks nothing. `full` merges everything once and drops every dead document.
pub fn merge(index: &Index, full: bool) -> Result<(), SiftError> {
    let _merging = index.merging();
    while let Some(plan) = pick(index, full)? {
        run(index, &plan)?;
        if full {
            break;
        }
    }
    Ok(())
}

fn pick(index: &Index, full: bool) -> Result<Option<Plan>, SiftError> {
    let state = index.read()?;
    let any_dead = full && !state.documents.dead().is_empty();
    let mut order: Vec<&Arc<Mapped>> = state.segments.iter().collect();
    order.sort_by_key(|segment| segment.entry().bytes);
    let sizes: Vec<_> = order.iter().map(|segment| segment.entry().bytes).collect();
    let plans: Vec<_> = order
        .iter()
        .map(|segment| MergePlanSeg { bytes: segment.entry().bytes, ndocs: segment.entry().ndocs, dirty: any_dead })
        .collect();
    let (eligible, _) = merge_reducible_counts(&sizes, u64::MAX);
    let count = order.len() as i32;
    let (first, picked) =
        pick_merge_plan(&plans, eligible, count, SMALLEST_TIER, index.fan_in, 0, u64::MAX, false, full);
    let mut sources: Vec<Arc<Mapped>> = match usize::try_from(picked) {
        Ok(picked) => order[first..first + picked].iter().copied().cloned().collect(),
        Err(_) => first_mostly_dead(index, &state, &order)?.into_iter().collect(),
    };
    let needed = 2 * (state.documents.len() + state.documents.dead().len()) as u64 * files::EVENT as u64;
    let compact = full || (sources.is_empty() && state.manifest.log_len > MIN_LOG.max(needed));
    if sources.is_empty() && state.manifest.log_len <= MIN_LOG.max(needed) {
        return Ok(None);
    }
    sources.sort_by_key(|segment| segment.entry().generation);
    Ok(Some(Plan { sources, compact }))
}

/// All dead, or more than 64 and a quarter of its documents: such a segment is rewritten alone.
const fn mostly_dead(dead: usize, documents: u64) -> bool {
    dead > 0 && (dead as u64 == documents || (dead > 64 && dead as u64 * 4 >= documents))
}

/// The dead documents in the range of pages of a segment. Other segments may hold some of them.
fn dead_in_range<'d>(dead: &'d [i64], entry: &SegmentEntry, docs_per_page: u32) -> &'d [i64] {
    let superblock = PAGES_PER_SUPERBLOCK * i64::from(docs_per_page);
    let at = |first: i64| dead.partition_point(|&doc| doc < first * superblock);
    dead.get(at(entry.sb_lo.into())..at(i64::from(entry.sb_hi) + 1)).unwrap_or_default()
}

fn first_mostly_dead(index: &Index, state: &State, order: &[&Arc<Mapped>]) -> Result<Option<Arc<Mapped>>, SiftError> {
    for segment in order {
        let dead = dead_in_range(state.documents.dead(), segment.entry(), state.manifest.docs_per_page);
        let documents = segment.entry().ndocs;
        if mostly_dead(dead.len(), documents)
            && mostly_dead(
                rewrite::held(
                    &index.path(&segment_file(segment.entry().generation)),
                    segment.entry(),
                    &index.recipe,
                    dead,
                )?,
                documents,
            )
        {
            return Ok(Some(Arc::clone(segment)));
        }
    }
    Ok(None)
}

fn run(index: &Index, plan: &Plan) -> Result<(), SiftError> {
    let (dead, old_log) = {
        let state = index.read()?;
        (state.documents.dead().to_vec(), state.manifest.log)
    };
    let mut new = index.new_segment()?;
    let source = |segment: &Arc<Mapped>| (index.path(&segment_file(segment.entry().generation)), *segment.entry());
    let sources: Vec<_> = plan.sources.iter().map(source).collect();
    let merged = rewrite::merge(&sources, &dead, &index.recipe, new.generation, new.slot, &new.path())?;
    let segment = merged.entry.map(|entry| new.finish(entry)).transpose()?;
    publish(index, plan, new, segment, &merged.dropped)?;
    plan.sources.iter().for_each(|source| files::remove(&index.path(&segment_file(source.entry().generation))));
    if index.read()?.manifest.log != old_log {
        files::remove(&index.path(&log_file(old_log)));
    }
    Ok(())
}

fn publish(
    index: &Index,
    plan: &Plan,
    new: NewSegment<'_>,
    segment: Option<Arc<Mapped>>,
    dropped: &[i64],
) -> Result<(), SiftError> {
    let _publishing = index.publishing();
    let state = index.read()?;
    let is_source = |slot: u32| plan.sources.iter().any(|source| source.slot() == slot);
    let mut segments: Vec<_> = state.segments.iter().filter(|kept| !is_source(kept.slot())).cloned().collect();
    if segments.len() + plan.sources.len() != state.segments.len() {
        return Err(SiftError::invariant("sift: a segment of the merge is gone"));
    }
    segments.extend(segment);
    let mut manifest = state.manifest.clone();
    manifest.segments =
        segments.iter().map(|segment| Segment { entry: *segment.entry(), slot: segment.slot() }).collect();
    // without a dropped document the log stays: a new one would bring back what the index has already forgotten
    let mut remaining = (plan.compact || !dropped.is_empty()).then(|| state.documents.without(dropped));
    if let Some(remaining) = &remaining {
        manifest.log += 1;
        manifest.log_len = index.write_log(manifest.log, remaining.events(&state.documents))?;
    }
    index.commit(&mut manifest)?;
    drop(state);
    {
        let mut state = index.write();
        state.manifest = manifest;
        state.segments = segments;
        if let Some(remaining) = &mut remaining {
            state.documents.keep(remaining);
        }
        state.merges += 1;
    }
    new.published();
    Ok(())
}
