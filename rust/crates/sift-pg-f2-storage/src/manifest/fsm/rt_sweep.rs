//! The orphan sweep: frees the blocks that a crash or a failed writer left without a name.

use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::core_f2_dsm_rt::{self as shared, orphan_hints, orphan_hints_life};
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;

use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog};
use crate::f2::manifest::fsm::rt::read_root;
use crate::f2::manifest::fsm::rt_release::{meta_pool_drain, reclaim_rel, release};
use crate::f2::manifest::fsm::slab_sweep::{
    alloc_touch_abort, alloc_touch_clear, alloc_touch_commit, alloc_touch_drain, alloc_touch_track, locator,
};
use crate::f2::manifest::mf::state::ScratchMcxtGuard;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::{
    SIFT_FSM_BLKNO, SweepLock, pg_call_res, rel_nblocks, sift_f2_pg_cur_subxid, sift_f2_pg_in_xact, sift_f2_pg_log,
    sift_f2_pg_phase_visit, sift_f2_pg_recovery, sift_f2_pg_register_alloc_cbs, sift_f2_pg_rel_can_sweep,
    sift_f2_pg_standby_streams, sift_f2_pg_xact_touch,
};
use crate::f2::manifest::rt::walk::{CSiftF2BlockWalk, walk_blocks_inner};
use crate::f2::storage::root::rel::meta_ops::read_meta_inner;
use core::cell::RefCell;
use core::ffi::{CStr, c_void};
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_fsm::sweep::{
    OrphanHintSnapshot, OrphanHints, RelLocator, SweepAbortReason, SweepAccumulator, SweepPlan, check_orphans_safe,
};
use sift_f2_fsm::wire::SIFT_FSM_PAGE_CAP;
use sift_f2_manifest::block_walk::c_block_kind_label;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use std::ffi::CString;
const SIFT_NBLK_KINDS: usize = 22;
const TOO_MANY: &str = "the orphans are over half of the index and no restart or failed writer explains them";

fn log(level: i32, text: String) {
    if let Ok(text) = CString::new(text) {
        sift_f2_pg_log(level, &text);
    }
}

fn note_orphans_at(relations: impl IntoIterator<Item = RelLocator>) {
    match orphan_hints() {
        Ok(Some(hints)) => relations.into_iter().for_each(|at| hints.note_orphans(at)),
        Ok(None) => {}
        Err(e) => log(1, format!("sift: no sweep was asked for blocks that may be lost: {e}")),
    }
}

/// Asks for a sweep of the relation: it may have lost blocks.
pub(crate) fn note_orphans(rel: &HostRel) {
    note_orphans_at([locator(rel)]);
}

pub extern "C" fn sift_fsm_note_orphans(at: &CRelFileLocator) {
    note_orphans_at([locator_of(at)]);
}

const fn locator_of(file: &CRelFileLocator) -> RelLocator {
    RelLocator::new(file.spc_oid, file.db_oid, file.rel_number)
}

/// After an abort: the relations that lost the blocks it took need a sweep, but not those whose file goes with it.
fn note_aborted(relations: Vec<RelLocator>) {
    if relations.is_empty() {
        return;
    }
    let deleted = xact::files_to_delete(false).unwrap_or_else(|e| {
        log(1, format!("sift: a sweep is asked for files that may be deleted: {e}"));
        Vec::new()
    });
    let deleted: Vec<_> = deleted.iter().map(locator_of).collect();
    if let Ok(Some(hints)) = orphan_hints() {
        deleted.iter().for_each(|&at| hints.clear(at, hints.read(at)));
    }
    note_orphans_at(relations.into_iter().filter(|at| !deleted.contains(at)));
}

type DeletedHint = (&'static OrphanHints, RelLocator, OrphanHintSnapshot);

sift_pg_base::pg_backend_local! {
    static DELETED_HINTS: RefCell<Vec<DeletedHint>> = const { RefCell::new(Vec::new()) };
}

/// Before a commit that deletes the files. Their hints stay until `files_deleted`, because the commit can still fail.
pub fn files_to_delete(files: &[CRelFileLocator]) -> Result<(), SiftError> {
    let hints = if files.is_empty() { None } else { orphan_hints()? };
    let pending = hints.into_iter().flat_map(|hints| {
        files.iter().map(locator_of).map(move |at| (hints, at, hints.read(at))).filter(|(_, _, hint)| hint.is_pending())
    });
    let pending = pending.collect();
    DELETED_HINTS.with(|cell| cell.replace(pending));
    Ok(())
}

/// The commit happened: the slots of the deleted files are free for others.
pub fn files_deleted() {
    let deleted = DELETED_HINTS.with(RefCell::take);
    deleted.into_iter().for_each(|(hints, at, hint)| hints.clear(at, hint));
}

pub(crate) fn swept_clean_forget(rel: &HostRel) {
    shared::swept_clean_forget(&rel.locator());
}

extern "C" fn on_transaction_end(event: i32) {
    use sift_pg_base::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_PARALLEL_ABORT};
    on_backend_exit(!matches!(event, XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT));
}

extern "C" fn on_subtransaction_end(is_abort: bool, subid: u32, parent_subid: u32) {
    if is_abort {
        note_aborted(alloc_touch_abort(subid));
    } else {
        alloc_touch_commit(subid, parent_subid);
    }
}

extern "C" fn on_backend_exit(clear_only: bool) {
    if clear_only {
        alloc_touch_clear();
    } else {
        note_aborted(alloc_touch_drain());
    }
}

/// Remembers that this transaction takes blocks of the relation: an abort can lose them.
pub(crate) fn track_alloc(rel: &HostRel) -> Result<(), SiftError> {
    orphan_hints()?;
    sift_f2_pg_register_alloc_cbs(on_transaction_end, on_subtransaction_end, on_backend_exit);
    if sift_f2_pg_in_xact() {
        sift_f2_pg_xact_touch();
    }
    alloc_touch_track(locator(rel), sift_f2_pg_cur_subxid());
    Ok(())
}

/// # Safety
/// The call raises the error: no Rust frame is above it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_track_alloc(rel: &HostRel) {
    pg_call_res(rel.as_ptr(), || track_alloc(rel));
}

fn orphan_hint(rel: &HostRel) -> Result<OrphanHintSnapshot, SiftError> {
    Ok(orphan_hints()?.map_or_else(OrphanHintSnapshot::default, |hints| hints.read(locator(rel))))
}

pub(crate) fn sweep_due(rel: &HostRel) -> Result<bool, SiftError> {
    if orphan_hint(rel)?.is_pending() {
        return Ok(true);
    }
    let life = orphan_hints_life()?;
    if shared::swept_clean_known(&rel.locator(), life) {
        return Ok(false);
    }
    let root = PgBuf::read(rel, SIFT_FSM_BLKNO, Lock::Share)?;
    Ok(life == 0 || root.page().meta().swept_start != life)
}

pub unsafe fn sift_fsm_sweep_due(rel: &HostRel) -> bool {
    pg_call_res(rel.as_ptr(), || sweep_due(rel))
}

/// Records a sweep that began in that life of the hints.
fn mark_swept(rel: &HostRel, life: u32) -> Result<(), SiftError> {
    let _meta = PgBuf::lock_meta(rel, Lock::Exclusive)?;
    let mut x = PgXlog::start(rel)?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let root = x.page_mut(root);
    let m = root.meta_mut();
    m.swept_start = life;
    m.pool_lo = 0;
    m.pool_mask = 0;
    root.seal_root();
    x.finish()
}

pub unsafe extern "C" fn sift_fsm_mark_clean_init(rel: &HostRel) {
    if sift_f2_pg_recovery() {
        return;
    }
    pg_call_res(rel.as_ptr(), || {
        let life = orphan_hints_life()?;
        mark_swept(rel, life)?;
        shared::swept_clean_remember(&rel.locator(), life);
        Ok(())
    });
}

/// The blocks that the walk named so far.
#[derive(Debug, Default, PartialEq)]
struct Named {
    held: Vec<(u32, u32)>,
    kinds: [u32; SIFT_NBLK_KINDS],
}

unsafe extern "C" fn on_extent(named: *mut c_void, kind: u32, _generation: u64, start: u32, nblocks: u32) {
    sift_pg_base::ffi_catch_keep!((), {
        // SAFETY: the walk passes the value of `sweep_walk` that it was made with.
        let named = unsafe { &mut *named.cast::<Named>() };
        if let Some(count) = named.kinds.get_mut(kind as usize) {
            *count = count.wrapping_add(nblocks);
        }
        match named.held.last_mut() {
            Some(last) if last.0.wrapping_add(last.1) == start => last.1 = last.1.wrapping_add(nblocks),
            _ => named.held.push((start, nblocks)),
        }
    })
}

/// What one walk over the relation found.
#[derive(Debug)]
struct SweepPass {
    file: CRelFileLocator,
    nblocks: u32,
    meta: SiftColMetaPageData,
    root: Page,
    named: Named,
    orphans: Vec<CSiftExtent>,
    blocks: u64,
}

impl SweepPass {
    fn agrees(&self, other: &Self) -> bool {
        self.file == other.file
            && self.nblocks == other.nblocks
            && self.meta == other.meta
            && *self.root == *other.root
            && self.named == other.named
            && self.blocks == other.blocks
            && self.orphans == other.orphans
    }
}

const fn abort_text(reason: SweepAbortReason) -> &'static str {
    match reason {
        SweepAbortReason::OverlappingNames => "two names, or a name and a free list, overlap",
        SweepAbortReason::PastHighWater => "a name lies past the high-water mark",
        SweepAbortReason::UnexplainedMajorityOrphans => TOO_MANY,
        SweepAbortReason::SecondWalkDisagreed => "a second walk named other extents or orphans",
    }
}

/// Names every block of the relation. The inner error says why the names do not add up.
fn sweep_walk(rel: &HostRel) -> Result<Result<SweepPass, String>, SiftError> {
    let (file, nblocks) = (rel.locator(), rel_nblocks(rel)?);
    let meta = read_meta_inner(rel)?;
    let mut named = Named::default();
    let mut walk = CSiftF2BlockWalk::new(rel.as_ptr(), meta.clone(), on_extent, (&raw mut named).cast());
    walk.walk_free = true;
    walk.keep_slabs = true;
    if !walk_blocks_inner(&mut walk)? {
        // SAFETY: the reason is a constant of the walk, or null.
        let why = (!walk.why.is_null()).then(|| unsafe { CStr::from_ptr(walk.why) }.to_string_lossy().into_owned());
        return Ok(Err(why.unwrap_or_else(|| "walk failed".to_owned())));
    }
    sift_f2_pg_phase_visit(9);
    let mut names = SweepAccumulator::new();
    named.held.iter().for_each(|&(start, nblocks)| names.record(0, start, nblocks));
    Ok(match names.finish(meta.high_water, &walk.slabs)? {
        SweepPlan::Aborted(reason) => Err(abort_text(reason).to_owned()),
        SweepPlan::Complete { orphans, total_blocks } => {
            let orphan = |r: sift_host::ExtentRange| CSiftExtent { start: r.start.as_u32(), nblocks: r.nblocks };
            let orphans = orphans.into_iter().map(orphan).collect();
            Ok(SweepPass { file, nblocks, meta, root: walk.root, named, orphans, blocks: total_blocks })
        }
    })
}

/// Walks the relation, and once more when the first walk calls most of it lost.
fn checked_walk(rel: &HostRel, life: u32, hinted: bool) -> Result<Result<SweepPass, String>, SiftError> {
    let pass = match sweep_walk(rel)? {
        Ok(pass) => pass,
        gave_up => return Ok(gave_up),
    };
    let high_water = pass.meta.high_water;
    if pass.blocks.saturating_mul(100) <= u64::from(high_water).saturating_mul(50) {
        return Ok(Ok(pass));
    }
    if check_orphans_safe(high_water, pass.blocks, pass.root.meta().swept_start, life, hinted, || true).is_err() {
        return Ok(Err(TOO_MANY.to_owned()));
    }
    let same = sweep_walk(rel)?.is_ok_and(|second| second.agrees(&pass));
    Ok(if same { Ok(pass) } else { Err(abort_text(SweepAbortReason::SecondWalkDisagreed).to_owned()) })
}

fn sweep_locked(rel: &HostRel) -> Result<u64, SiftError> {
    let (life, hint, name) = (orphan_hints_life()?, orphan_hint(rel)?, rel.name());
    let pass = match checked_walk(rel, life, hint.is_pending())? {
        Ok(pass) => pass,
        Err(why) => {
            log(0, format!("sift index \"{name}\": the orphan sweep gave up: {why}"));
            return Ok(0);
        }
    };
    let kinds = pass.named.kinds.iter().enumerate().filter(|&(_, &count)| count > 0);
    let kinds: Vec<_> = kinds.map(|(kind, count)| format!("{} {count}", c_block_kind_label(kind as u32))).collect();
    let (kinds, extents, blocks) = (kinds.join(", "), pass.named.held.len(), pass.blocks);
    log(0, format!("sift index \"{name}\": the orphan sweep named {kinds}; named extents {extents}; orphans {blocks}"));
    if blocks > 0 {
        let safexid = if sift_f2_pg_standby_streams() { xact::next_full_xid() } else { 0 };
        sift_f2_pg_phase_visit(10);
        for chunk in pass.orphans.chunks(SIFT_FSM_PAGE_CAP) {
            release(rel, chunk, safexid)?;
        }
        reclaim_rel(rel, false, false)?;
        log(1, format!("sift index \"{name}\": the orphan sweep freed {blocks} blocks"));
    }
    let remembered = shared::swept_clean_remember(&pass.file, life);
    if blocks > 0 || pass.root.meta().pool_mask != 0 || !remembered {
        mark_swept(rel, life)?;
    }
    if let Some(hints) = orphan_hints()? {
        hints.clear(locator(rel), hint);
    }
    Ok(blocks)
}

/// Frees the lost blocks of the relation, unless somebody else works on it.
pub(crate) fn sweep_orphans(rel: &HostRel) -> Result<u64, SiftError> {
    if !sift_f2_pg_rel_can_sweep(rel) {
        return Ok(0);
    }
    let Some(_lock) = SweepLock::try_take(rel)? else {
        return Ok(0);
    };
    meta_pool_drain(rel)?;
    let _scratch = ScratchMcxtGuard::enter(c"sift orphan sweep")?;
    sweep_locked(rel)
}

pub unsafe extern "C" fn sift_fsm_sweep_orphans(rel: &HostRel) -> u64 {
    pg_call_res(rel.as_ptr(), || sweep_orphans(rel))
}
