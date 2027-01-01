use super::budget::Budget;
use super::directory::IndexDirectory;
use super::exports::{bm25_merge_step_cb, bm25_promote_step_cb};
use super::host;
use super::open_segment::TextSegment;
use super::pg_syms::{ConditionalLockPage, vacuum_delay_point};
use super::promotion::now;
use super::run_step::in_transaction;
use super::step::{claim, merge_next, promote_next, unclaim};
use super::wbuf::wbuf_seal;
use super::wbuf_open::wbuf_summary;
use crate::SiftSegEntry;
use crate::bm25::{
    RowIsDead, maint_lock_mode, maint_unlock_mode, sift_index_known_out, sift_log_maint, sift_maint_register_worker,
    sift_maint_request_worker, sift_maint_worker_options, sift_maint_worker_stay, sift_worker_ok,
};
use crate::consts::SIFT_SEG_WBUF_OPEN;
pub(crate) use crate::consts::SIFT_STEP_IDLE;
use crate::index_access::in_context;
use crate::text_index::{self, TextIndex};
use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
pub use sift_abi::engine::SIFT_STEP_FAILED;
pub(crate) use sift_abi::engine::{SIFT_GOAL_BACKGROUND, SIFT_GOAL_VACUUM};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK};
pub(crate) use sift_pg_base::abi::consts::{SIFT_GOAL_ANY, SIFT_STEP_DONE};
use sift_pg_base::abi::engine::SIFT_WK_BM25_READ_PROMOTE;
use sift_pg_base::pg::{LockMode, guard};

pub(crate) const SIFT_STEP_BUSY: i32 = 3;
const SIFT_WK_BM25_MAINT: u32 = 0;
const WBUF_WALK_PRICE: f64 = 250.0;
const WBUF_PROMOTE_PRICE: f64 = 55000.0;
const WBUF_PROMOTE_HALF: f64 = 0.5;
const WBUF_READ_MIN_DOCS: u64 = 2000;

sift_pg_base::pg_backend_local! {
    static WBUF_LOOKED: RefCell<([(u32, i64); 8], usize)> = const { RefCell::new(([(0, 0); 8], 0)) };
}

/// Work that a maintenance worker does in one transaction for each step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Job {
    Promote = 1,
    Merge = 2,
}

impl Job {
    /// The page whose lock keeps other workers from the same job.
    const fn lock_block(self) -> u32 {
        match self {
            Self::Promote => 0xFFFF_FFFB,
            Self::Merge => 0xFFFF_FFFC,
        }
    }
}

fn with_segment<T>(
    name: &'static CStr,
    index: &TextIndex,
    entry: &SiftSegEntry,
    work: impl FnOnce(&mut TextSegment<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    in_context(name, false, |cx| {
        let mut seg = TextSegment::open(index, entry, cx, true)?;
        // SAFETY: the function takes no pointers.
        guard(|| unsafe { vacuum_delay_point(false) })?;
        work(&mut seg)
    })
}

/// Marks the rows dead that VACUUM removes. Returns how many were removed and kept.
///
/// # Safety
/// `dead` must accept `state`.
pub(crate) unsafe fn bulkdelete_immutable(
    index: &TextIndex,
    entry: &SiftSegEntry,
    dead: RowIsDead,
    state: *mut c_void,
) -> Result<crate::liveness::VacuumCounts, SiftError> {
    // SAFETY: the caller's.
    with_segment(c"sift bulkdelete segment", index, entry, |seg| unsafe { seg.bulkdelete(dead, state) })
}

/// Brings the bounds and counts of dead documents up to date in the segments that lost some.
pub(crate) fn refresh_dead_tables(index: &TextIndex) -> Result<(), SiftError> {
    let dir = IndexDirectory::read(index)?;
    let score = dir.score_ref();
    for entry in dir.dirty() {
        claim(index, entry.seg_gen, true)?;
        if IndexDirectory::read(index)?.dirty().any(|now| now.seg_gen == entry.seg_gen) {
            with_segment(c"sift dead refresh segment", index, entry, |seg| seg.refresh_dead(&score))?;
        }
        unclaim(index, entry.seg_gen)?;
    }
    Ok(())
}

/// Whether the open write buffer has enough documents to become a segment. With `reads_paid`, searches must
/// have spent half of that cost on it before.
pub(crate) fn open_buffer_due(index: &TextIndex, reads_paid: bool) -> Result<bool, SiftError> {
    let dir = IndexDirectory::read(index)?;
    for entry in dir.segs.iter().filter(|entry| entry.kind == SIFT_SEG_WBUF_OPEN) {
        let paid = dir.decoded(index, entry.seg_gen) as f64 * WBUF_WALK_PRICE;
        let enough = |docs: u64| !reads_paid || paid >= WBUF_PROMOTE_HALF * WBUF_PROMOTE_PRICE * docs as f64;
        if !enough(WBUF_READ_MIN_DOCS) {
            continue;
        }
        let (docs, _, _) = wbuf_summary(index, entry)?;
        if docs >= WBUF_READ_MIN_DOCS && enough(docs) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether this backend has looked at index `oid` in the last `nap` microseconds.
fn looked(oid: u32, now: i64, nap: i64) -> bool {
    WBUF_LOOKED.with(|cell| {
        let (seen, next) = &mut *cell.borrow_mut();
        if let Some((_, at)) = seen.iter_mut().find(|(seen, _)| *seen == oid) {
            let recent = now - *at < nap;
            if !recent {
                *at = now;
            }
            return recent;
        }
        seen[*next] = (oid, now);
        *next = (*next + 1) % seen.len();
        false
    })
}

/// Counts the documents that a search decoded in write buffer `seg_gen`, and asks for a worker when it is due.
pub(super) fn note_walked(index: &TextIndex, seg_gen: u64, docs: u64, ndocs: u64) -> Result<(), SiftError> {
    if docs == 0 || ndocs < WBUF_READ_MIN_DOCS {
        return Ok(());
    }
    let noted = host::note_decoded(index, seg_gen, docs)?;
    if !noted.enabled || looked(noted.oid as u32, noted.now, noted.naptime * 1000) || !open_buffer_due(index, true)? {
        return Ok(());
    }
    // SAFETY: the index is open.
    guard(|| unsafe {
        if !sift_index_known_out(index.as_ptr()) {
            sift_maint_register_worker(index.as_ptr(), SIFT_WK_BM25_READ_PROMOTE);
        }
    })?;
    Ok(())
}

fn locked_step(index: &TextIndex, start: i64, job: Job) -> Result<i32, SiftError> {
    let began = now();
    // SAFETY: the index is open. The end of the transaction releases the locks after an error.
    let locked = guard(|| unsafe {
        let index = index.as_ptr();
        sift_maint_worker_options(index)
            && ConditionalLockPage(index, job.lock_block(), EXCLUSIVE_LOCK)
            && maint_lock_mode(&*index, false, ROW_EXCLUSIVE_LOCK)
    })?;
    if !locked {
        return Ok(SIFT_STEP_BUSY);
    }
    let mut busy = 0;
    let step = match job {
        Job::Promote => promote_next(index, false, &mut busy),
        Job::Merge => merge_next(index, false, SIFT_GOAL_BACKGROUND, false, &mut busy),
    }?;
    // SAFETY: as above.
    guard(|| unsafe {
        let index = index.as_ptr();
        maint_unlock_mode(&*index, ROW_EXCLUSIVE_LOCK);
        if step == SIFT_STEP_DONE {
            sift_worker_ok(index, job as c_int, began);
            if job == Job::Promote {
                sift_maint_request_worker(index, SIFT_WK_BM25_MAINT);
            }
        } else if step == SIFT_STEP_FAILED {
            sift_log_maint(index, c"maintenance worker finished".as_ptr(), start, -1, -1);
        }
    })?;
    Ok(if step == SIFT_STEP_IDLE && busy != 0 { SIFT_STEP_BUSY } else { step })
}

pub(crate) fn worker_step(oid: u32, start: i64, job: Job) -> Result<i32, SiftError> {
    in_transaction(|| {
        in_context(c"sift maintenance step", true, |cx| {
            let budget = Budget::new(c"maint_worker_step", cx)?;
            let Some(index) = text_index::try_open(oid, LockMode::ROW_EXCLUSIVE)? else { return Ok(SIFT_STEP_IDLE) };
            let step = TextIndex::of(&index)?.map_or(Ok(SIFT_STEP_IDLE), |text| locked_step(text, start, job))?;
            budget.check()?;
            Ok(step)
        })
    })
}

/// Closes the open write buffer when it is due.
fn seal_due(oid: u32) -> Result<(), SiftError> {
    in_transaction(|| {
        let Some(index) = text_index::try_open(oid, LockMode::ROW_EXCLUSIVE)? else { return Ok(()) };
        if let Some(text) = TextIndex::of(&index)? {
            // SAFETY: the index is open.
            let allowed = guard(|| unsafe { sift_maint_worker_options(text.as_ptr()) })?;
            if allowed && open_buffer_due(text, false)? {
                wbuf_seal(text, true)?;
            }
        }
        Ok(())
    })
}

pub(crate) fn worker_main(arg: u64, promote: bool) -> Result<(), SiftError> {
    let kind = if promote { SIFT_WK_BM25_READ_PROMOTE } else { SIFT_WK_BM25_MAINT };
    let worker = host::worker_connect(arg, i64::from(kind))?;
    if !worker.stay {
        return Ok(());
    }
    let oid = worker.relid as u32;
    if promote {
        seal_due(oid)?;
    }
    let step = if promote { bm25_promote_step_cb as *const () } else { bm25_merge_step_cb as *const () };
    // SAFETY: the worker calls a step with these arguments.
    guard(|| unsafe { sift_maint_worker_stay(oid, worker.start, step.cast()) })?;
    Ok(())
}
