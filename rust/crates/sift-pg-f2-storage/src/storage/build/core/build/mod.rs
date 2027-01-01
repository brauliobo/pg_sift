//! A build of an index: the rows of a scan, sorted in memory and written as parts.

mod am;
mod outs;
mod run;
mod sample;

use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::borrow::Cow;

use sift_abi::{HostMemCtx, HostRel};
use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::rows::Rows;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::lwlock::LwLock;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::{new_rows, rows_budget};
use sift_pg_table::types::CSiftF2Rel;

pub use self::am::{CIndexBuildResult, sift_f2_ambuild, sift_f2_ambuildempty, sift_f2_forget_file};
pub use self::outs::Outs;
pub(super) use self::run::ScanRow;
pub(super) use self::sample::BuildSample;
pub use self::sample::{CColSample, sample_plan};
use super::pg::build::{sift_r3_bld_manifest_commit_try, sift_r3_bld_manifest_new_gen_try};
use super::pg::par::sift_r3_st_stats_set_cur;
use super::staging::{BuildStage, SharedStage, StagePlan};
use super::{CBuildRange, CManifestEdit};
use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::abi::sift_types::CSiftCell;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::codec::p1::{CF2Rel, sift_r3_p1_ctx_mem_allocated};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::del::route_slab::route_deletes;
use crate::f2::storage::l0::rowbuf::SIFT_BOUND_BYTES;
use crate::f2::storage::l0::uniq::build::{KeySort, order_is_unique};
use crate::f2::storage::lookup::route::CDerivedListBuildView;

pub const SIFT_PARTLIST_CAP: usize = 25;

/// C-ABI mirror of `SiftF2BuildGens` (24 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CBuildGens {
    pub next: AtomicU64,
    pub end: u64,
    pub first: u64,
}

/// The parts that a participant of a parallel build leaves for the commit of the leader.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildHand {
    pub n: u32,
    pub tiny: bool,
    pub _pad: [u8; 3],
    pub parts: [CPartDesc; SIFT_PARTLIST_CAP],
}

/// What the participants of a parallel build that is not staged share.
#[derive(Copy, Clone, Debug)]
pub struct Hand {
    pub at: *mut CBuildHand,
    pub commit_lock: *mut c_void,
}

/// The memory of a participant that sorts `sorts` sets of rows at once.
pub fn build_budget(participants: c_int, sorts: c_int) -> usize {
    // SAFETY: the settings are read on the backend thread.
    let bytes = unsafe { crate::c::sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, participants, sorts) };
    (bytes as u64 * 3 / 4) as usize
}

/// A build in one participant.
#[derive(Debug)]
pub struct Build<'r> {
    pub heap: &'r HostRel,
    pub index: &'r HostRel,
    pub rel: &'r CSiftF2Rel,
    /// What the lists derived from the parts are made of.
    pub derived: Box<CDerivedListBuildView>,
    rows: Rows,
    cells: Vec<CSiftCell>,
    elems: Vec<*mut CSiftCell>,
    pub cx: &'r HostMemCtx,
    /// What writing a run or merging a part allocates.
    pub run_cx: sift_pg_base::pg::PgMemCtx<'r>,
    row_cx: sift_pg_base::pg::PgMemCtx<'r>,
    /// The rows of the run that the heap has deleted but a snapshot may still see.
    ended: BudgetVec<CPendDelRec>,
    /// The parts that are not committed yet, at most `SIFT_PARTLIST_CAP`.
    written: Vec<CPartDesc>,
    pub budget: usize,
    pub count: u64,
    tick: crate::manifest::prog_vm_rt::CSiftF2RowTicker,
    pub participants: c_int,
    unique: Option<KeySort<'r>>,
    pub hand: Option<Hand>,
    pub gens: Option<&'static CBuildGens>,
    /// The ranges whose first part took the generation reserved for it.
    gens_taken: Vec<bool>,
    pub ranges: Cow<'static, [CBuildRange]>,
    /// The parts of each range, once the build is staged and until it is committed.
    pub outs: Option<Outs>,
    pub est_bytes: f64,
    pub stage: Option<BuildStage<'r>>,
    /// Whether a part is small enough to be packed with others.
    pub tiny: bool,
    pub fuse: *mut sift_abi::handles::SiftF2ScopeFuse,
    pub scopes_fused: u32,
    pub parts_written: c_int,

    _rows_budget: Budget,
}

impl<'r> Build<'r> {
    /// # Safety
    /// The relations must be open for as long as the build, in whose current memory context it allocates.
    pub unsafe fn begin(heap: &'r HostRel, index: &'r HostRel, participants: c_int) -> Result<Self, SiftError> {
        // SAFETY: the caller promises it.
        let cx = unsafe { sift_pg_base::pg::context(sift_r3_mcxt_current()) };
        let rel = unsafe { &*crate::storage::root::rel::rel::sift_f2_rel(index.as_ptr()).cast::<CSiftF2Rel>() };
        let rows_budget = rows_budget()?;
        let row_cx = sift_pg_base::pg::PgMemCtx::small(cx, c"sift f2 build row")?;
        let run_cx = unsafe { crate::storage::abi::base::sift_f2d_mcxt_create(Some(cx), c"sift f2 build run")? };
        let derived = Box::new(sift_pg_base::zero::FromZeros::new_zeroed());
        let first = CBuildRange { lo: [0; SIFT_BOUND_BYTES], id: 1 };
        let mut build = Self {
            heap,
            index,
            rel,
            derived,
            rows: new_rows(&rel.spec)?,
            cells: vec![CSiftCell::default(); rel.spec.ncols as usize],
            elems: vec![ptr::null_mut(); rel.spec.ncols as usize],
            cx,
            run_cx,
            row_cx,
            ended: BudgetVec::new(&rows_budget)?,
            written: Vec::with_capacity(SIFT_PARTLIST_CAP),
            budget: 0,
            count: 0,
            tick: crate::manifest::prog_vm_rt::CSiftF2RowTicker { pending: 0 },
            participants,
            unique: None,
            hand: None,
            gens: None,
            gens_taken: Vec::new(),
            ranges: Cow::Owned(vec![first]),
            outs: None,
            est_bytes: 0.0,
            stage: None,
            tiny: false,
            fuse: ptr::null_mut(),
            scopes_fused: 0,
            parts_written: 0,

            _rows_budget: rows_budget,
        };
        build.refresh_budget(participants)?;
        Ok(build)
    }

    pub fn f(&self) -> &'r CF2Rel {
        unsafe { &*ptr::from_ref(self.rel).cast::<CF2Rel>() }
    }

    /// Whether a sort has to find the rows with equal keys, because the order of the parts does not.
    pub fn needs_unique_sort(&self) -> Result<bool, SiftError> {
        // SAFETY: the index is open.
        let index = self.index;
        Ok(index.index().is_some_and(|shape| shape.unique) && !order_is_unique(index, self.rel)?)
    }

    pub fn refresh_budget(&mut self, participants: c_int) -> Result<(), SiftError> {
        self.participants = participants;
        self.budget = build_budget(participants, if self.needs_unique_sort()? { 2 } else { 1 });
        Ok(())
    }

    /// Stages the rows of the scan instead of writing them run by run.
    ///
    /// # Safety
    /// What is `shared` and `stats` must outlive the build.
    pub unsafe fn begin_stage(
        &mut self,
        (spills_at_once, est_bytes): (bool, usize),
        shared: Option<SharedStage<'r>>,
        stats: &'r [AtomicU64; 15],
    ) -> Result<(), SiftError> {
        let plan = StagePlan {
            budget: self.budget,
            parts: self.ranges.len(),
            participants: if shared.is_some() { self.participants as usize } else { 1 },
            spills_at_once,
            est_bytes,
        };
        if self.outs.is_none() {
            self.outs = Some(Outs::own(self.ranges.len())?);
        }
        // SAFETY: the relation is open for as long as the build, which owns the context; the caller promises the rest.
        self.stage = Some(unsafe { BuildStage::new((self.index, self.rel), plan, shared, stats, self.cx)? });
        // SAFETY: `close` takes them back.
        unsafe { sift_r3_st_stats_set_cur(Some(stats)) };
        Ok(())
    }

    /// Runs `work` with the stage, which itself works on the build. Returns `None` when there is no stage.
    pub fn with_stage<T>(
        &mut self,
        work: impl FnOnce(&mut BuildStage<'r>, &mut Self) -> Result<T, SiftError>,
    ) -> Result<Option<T>, SiftError> {
        let Some(mut stage) = self.stage.take() else {
            return Ok(None);
        };
        let done = work(&mut stage, self);
        self.stage = Some(stage);
        done.map(Some)
    }

    pub fn is_staged(&self) -> bool {
        self.outs.is_some()
    }

    fn next_gen(&self) -> Result<u64, SiftError> {
        if let Some(gens) = self.gens {
            let next = gens.next.fetch_add(1, Ordering::SeqCst);
            if next < gens.end {
                return Ok(next);
            }
        }
        // SAFETY: the index is open.
        unsafe { sift_r3_bld_manifest_new_gen_try(self.index, 1) }
    }

    /// The generation for the next part of `range`.
    pub fn part_gen(&mut self, range: usize) -> Result<u64, SiftError> {
        let Some(gens) = self.gens.filter(|_| self.is_staged()) else {
            return self.next_gen();
        };
        self.gens_taken.resize(self.ranges.len(), false);
        if core::mem::replace(&mut self.gens_taken[range], true) {
            // SAFETY: the index is open.
            return unsafe { sift_r3_bld_manifest_new_gen_try(self.index, 1) };
        }
        Ok(gens.first + range as u64)
    }

    fn commit_parts(&self, parts: &[CPartDesc]) -> Result<(), SiftError> {
        if parts.is_empty() {
            return Ok(());
        }
        let range = &self.ranges[0];
        let edit = CManifestEdit {
            part_id: range.id,
            key_lo: range.lo.as_ptr(),
            add_parts: parts.as_ptr(),
            nadd: parts.len() as c_int,
            ..CManifestEdit::new_zeroed()
        };
        // SAFETY: the index is open, and the edit points to live parts.
        unsafe { sift_r3_bld_manifest_commit_try(self.index, &edit) }
    }

    /// Marks rows of the parts of `range` as deleted.
    pub(super) fn route_ended(&self, range: &CBuildRange, ended: &[CPendDelRec]) -> Result<(), SiftError> {
        if ended.is_empty() {
            return Ok(());
        }
        route_deletes(self.index, range.id, &range.lo, ended, Some(&self.rel.spec)).map(|_| ())
    }

    /// Commits the parts written so far, and what the heap has deleted from them when the run is complete.
    fn commit_written(&mut self, is_complete: bool) -> Result<(), SiftError> {
        // SAFETY: the lock is in the shared memory of the build.
        let lock = self.hand.and_then(|hand| unsafe { LwLock::from_ptr(hand.commit_lock.cast()) });
        let _held = lock.map(LwLock::lock);
        self.commit_parts(&self.written)?;
        self.written.clear();
        if is_complete {
            self.route_ended(&self.ranges[0], &self.ended)?;
            self.ended.clear();
        }
        Ok(())
    }

    /// Leaves the parts to the leader.
    fn hand_over(&mut self, hand: Hand) {
        // SAFETY: each participant has a place of its own, which the leader reads after it has waited for all.
        let to = unsafe { &mut *hand.at };
        to.parts[..self.written.len()].copy_from_slice(&self.written);
        (to.n, to.tiny) = (self.written.len() as u32, self.tiny);
        self.written.clear();
    }

    /// Commits what the participants left.
    pub fn commit_hands(&mut self, hands: &[CBuildHand]) -> Result<(), SiftError> {
        let mut parts = Vec::with_capacity(hands.len() * SIFT_PARTLIST_CAP);
        for (who, hand) in hands.iter().enumerate() {
            let left = hand.parts.get(..hand.n as usize).ok_or_else(|| {
                corrupt_err(format!("parallel build participant {who} left {} parts, more than a list holds", hand.n))
            })?;
            parts.extend_from_slice(left);
            self.tiny |= hand.tiny;
        }
        self.commit_parts(&parts)
    }

    /// Frees what PostgreSQL would keep until the end of the statement.
    pub fn end(mut self) {
        // SAFETY: nobody uses the contexts of the build any more.
        unsafe {
            (crate::host::bindings().preagg.sift_derived_list_view_end)(ptr::from_mut(&mut *self.derived).cast());
            let held = self.budget + self.rows.mem_bytes() + sift_r3_p1_ctx_mem_allocated(self.run_cx.mcxt());
            drop(self);
            (crate::host::bindings().crt.sift_mem_release_os)(held);
        }
    }
}

/// Says which phase the build is in, with `total` units to come.
pub fn show_phase(name: &CStr, total: usize) {
    // SAFETY: the name ends with a zero byte.
    unsafe { (crate::host::bindings().crt.sift_progress_build_phase)(name.as_ptr(), total as u64) };
}

const _: () = assert!(size_of::<CBuildGens>() == 24);
const _: () = assert!(size_of::<CBuildHand>() == 7808);
