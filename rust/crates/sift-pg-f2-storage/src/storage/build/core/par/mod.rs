//! A build with workers: what they share, and what the leader does.

mod worker;

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ops::Deref;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use sift_abi::{HostIndexScan, HostRel, HostSnap, PgIndexInfo};
use sift_alloc::SharedBudget;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

pub use self::worker::sift_rs_f2_build_worker;
use super::build::{Build, CBuildGens, CBuildHand, CIndexBuildResult, Hand, Outs, build_budget, show_phase};
use super::pg::build::{
    BuildInfo, sift_r3_bld_f2_progress_phase, sift_r3_bld_info_flags, sift_r3_bld_manifest_new_gen_try,
    sift_r3_bld_stats_on_error, sift_r3_bld_stats_set,
};
use super::staging::{
    ClaimBoard, SharedArea, SharedFiles, SharedStage, StageSlot, pool_memory, shared_pool_memory, spills_at_once,
};
use super::{CBuildRange, CBuildRangeOut, SIFT_TIER_COLD_L2, sift_r3_bs_granule_rows};
use crate::f2::consts::SIFT_F2_PHASE_WRITE;
use crate::f2::storage::codec::p1::merge::WorkerSummary;
use crate::f2::storage::codec::p1::{sift_r3_p1_build_shared_codecs, sift_r3_shared_codecs_serialize};
use crate::f2::storage::common::{maxalign, scope_free};
use crate::f2::storage::l0::uniq::build::KeySort;
use sift_pg_base::pg::lwlock::{LwLock, Tranche};

pub use super::pg::par::{
    sift_r3_par_barrier_arrive_try, sift_r3_par_common_init, sift_r3_par_enter_try, sift_r3_par_spin_acquire,
    sift_r3_par_spin_init, sift_r3_par_spin_release, sift_r3_par_wait_try, sift_r3_par_worker_begin_try,
    sift_r3_par_worker_number,
};
use super::pg::par::{
    sift_r3_par_barrier_await_try, sift_r3_par_barrier_init, sift_r3_par_barrier_lead_try,
    sift_r3_par_beginscan_parallel_try, sift_r3_par_bulk_file_private, sift_r3_par_commit_tranche_try,
    sift_r3_par_fuse_par_cleanup_try, sift_r3_par_fuse_par_leader_try, sift_r3_par_fuse_share_try,
    sift_r3_par_init_scan_try, sift_r3_par_launch_try, sift_r3_par_merge_worker_batches, sift_r3_par_pcxt_nworkers,
    sift_r3_par_pcxt_seg, sift_r3_par_scan_est_try, sift_r3_par_set_col_workers, sift_r3_par_setup_try,
    sift_r3_par_stage_dsa_tranche_try, sift_r3_par_tuplesort_est, sift_r3_par_tuplesort_init_try,
    sift_r3_par_workers_info_try,
};
pub use crate::host::CParLeader;
pub use sift_pg_base::abi::engine::CParMember;

const GENS_PER_PARTICIPANT: c_int = 4;
const AREA_MIN: usize = 64 * 1024;
const SEGMENT_MIN: usize = 256 * 1024;
const SEGMENT_FIRST: usize = 1024 * 1024;
const SEGMENT_MAX: usize = 1 << 40;

/// C-ABI mirror of `SortCoordinateData` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSortCoordinateData {
    pub is_worker: bool,
    pub _pad: [u8; 3],
    pub n_participants: c_int,
    pub sharedsort: *mut c_void,
}

impl CSortCoordinateData {
    const fn of_worker(sharedsort: *mut c_void) -> Self {
        Self { is_worker: true, _pad: [0; 3], n_participants: -1, sharedsort }
    }

    fn arg(&mut self) -> *mut c_void {
        if self.sharedsort.is_null() { ptr::null_mut() } else { ptr::from_mut(self).cast() }
    }
}

/// C-ABI mirror of `SiftParWorker` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParWorker {
    pub _f0: u64,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub info: *mut PgIndexInfo,
    pub snapshot: *mut HostSnap,
    pub _f56: u64,
    pub restored: bool,
    pub _pad: [u8; 7],
}
sift_pg_base::from_zeros!(CParWorker);

const _: () = assert!(size_of::<CSortCoordinateData>() == 16);
const _: () = assert!(size_of::<CParLeader>() == 56);
const _: () = assert!(size_of::<CParWorker>() == 72);
const _: () = assert!(size_of::<CParMember>() == 32);

const EMPTY_MEMBER: CParMember =
    CParMember { b: ptr::null_mut(), pcxt: ptr::null_mut(), joined: false, next: ptr::null_mut() };

/// Where the parts of the shared memory start that depend on the build.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct Places {
    sort: usize,
    ranges: usize,
    outs: usize,
    area: usize,
    area_bytes: usize,
    /// Of the lists derived from the parts, or 0.
    probe: usize,
}

/// What the participants share. The leader sets the plain fields before it launches the workers.
#[repr(C)]
#[derive(Debug)]
struct BuildHeader {
    /// `SiftParCommon`, which PostgreSQL's side of a worker reads first.
    common: UnsafeCell<[u32; 11]>,
    derived_stamps: crate::storage::lookup::route::CDerivedListStamps,
    places: Places,
    participants: c_int,
    range_count: usize,
    is_staged: bool,
    spills_at_once: bool,
    has_private_file: bool,
    est_bytes: usize,
    area_tranche: c_int,
    commit_tranche: c_int,
    codecs: AtomicU64,
    codecs_bytes: AtomicUsize,
    fuse: AtomicU64,
    is_tiny: AtomicBool,
    gens: CBuildGens,
    commit_lock: UnsafeCell<[u64; 2]>,
    files: UnsafeCell<pg::SharedFileSet>,
    board: ClaimBoard,
    unique_next: AtomicU32,
    pool: SharedBudget,
    heap_rows: AtomicU64,
    index_rows: AtomicU64,
    parts_written: AtomicU32,
    entity_batches: AtomicI32,
    phase: UnsafeCell<[u64; 7]>,
    stats: [AtomicU64; 15],
}

const fn bufferalign(bytes: usize) -> usize {
    (bytes + 31) & !31
}

/// The shared memory of a build, which stays attached for as long as a participant uses this.
#[derive(Copy, Clone, Debug)]
struct BuildSegment(*mut BuildHeader);

impl Deref for BuildSegment {
    type Target = BuildHeader;

    fn deref(&self) -> &BuildHeader {
        // SAFETY: the memory is attached, and all that changes in it is atomic or in a cell.
        unsafe { &*self.0 }
    }
}

impl BuildSegment {
    /// The place `at` bytes behind the start.
    fn at<T>(self, at: usize) -> *mut T {
        // SAFETY: the places lie in the shared memory.
        unsafe { self.0.byte_add(at).cast() }
    }

    fn table_scan(self) -> *mut c_void {
        self.at(bufferalign(size_of::<BuildHeader>()))
    }

    fn ranges(self) -> &'static [CBuildRange] {
        // SAFETY: the leader left the ranges there before it launched the workers.
        unsafe { opt_slice(self.at(self.places.ranges), self.range_count) }
    }

    fn outs(self) -> *mut CBuildRangeOut {
        self.at(self.places.outs)
    }

    /// # Safety
    /// `segment` must be the attached segment of the build.
    unsafe fn attach_area(self, segment: *mut c_void) -> Result<SharedArea, SiftError> {
        // SAFETY: the leader made the area there, and it is detached after its last use.
        unsafe {
            let area = guard(|| pg::dsa_attach_in_place(self.at(self.places.area), segment.cast()))?;
            Ok(SharedArea::new(area))
        }
    }

    /// Lets `build` stage its rows for the merge of all participants. `slots` has one for each of them.
    fn begin_stage(
        self,
        build: &mut Build,
        area: SharedArea,
        (slots, worker): (*const StageSlot, usize),
    ) -> Result<(), SiftError> {
        // SAFETY: the memory stays attached until the build has ended.
        unsafe {
            let header = &*self.0;
            build.gens = Some(&header.gens);
            build.outs = Some(Outs::Shared { area, ranges: self.outs() });
            let slots = opt_slice(slots, self.participants as usize);
            let shared =
                SharedStage { area, files: SharedFiles::new(header.files.get()), pool: &header.pool, slots, worker };
            let stats = header.stats.as_ptr().cast_mut().cast();
            build.begin_stage((self.spills_at_once, self.est_bytes), Some(shared), stats)
        }
    }

    /// Lets `build` leave its parts to the leader. `hands` has one for each participant.
    fn begin_hand(self, build: &mut Build, (hands, worker): (*mut CBuildHand, usize)) {
        // SAFETY: as in `begin_stage`.
        unsafe {
            build.gens = Some(&(*self.0).gens);
            let at = hands.add(worker);
            build.hand = Some(Hand { at, commit_lock: self.commit_lock.get().cast() });
        }
    }

    /// Looks for equal keys in the staged rows, and returns whether their order tells.
    fn check_staged_keys(self, build: &mut Build) -> Result<bool, SiftError> {
        let checked = build.with_stage(|stage, build| stage.check_unique(build, Some(&self.unique_next)))?;
        Ok(checked.unwrap_or(false))
    }

    fn merge(self, build: &mut Build) -> Result<(), SiftError> {
        build.with_stage(|stage, build| stage.merge(build, Some(&self.board)))?;
        build.fuse_flush()?;
        if build.tiny {
            self.is_tiny.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn begin_scan(self, heap: &HostRel) -> Result<*mut HostIndexScan, SiftError> {
        let mut scan = ptr::null_mut();
        // SAFETY: the leader set the scan up for this heap.
        unsafe { sift_r3_par_beginscan_parallel_try(heap, self.table_scan(), &mut scan)? };
        Ok(scan.cast())
    }
}

/// How many workers the build of an index gets.
///
/// # Safety
/// `heap` must be open, and `info` that of an index of it.
pub unsafe fn sift_r3_f2_build_workers(heap: *mut HostRel, info: *mut PgIndexInfo) -> Result<c_int, SiftError> {
    let (mut asked, mut blocks, mut rows) = (0, 0, 0.0);
    // SAFETY: the caller promises it.
    unsafe { sift_r3_par_workers_info_try(&*heap, info, &mut asked, &mut blocks, &mut rows)? };
    if asked < 1 || blocks == 0 {
        return Ok(0);
    }
    let granules = rows / f64::from(sift_r3_bs_granule_rows());
    Ok(asked.min(granules as c_int - 1).max(0))
}

/// Builds with workers, or returns `None` when there are none.
///
/// # Safety
/// `info` must be that of the index.
pub unsafe fn build_parallel(
    build: &mut Build,
    info: *mut PgIndexInfo,
) -> Result<Option<CIndexBuildResult>, SiftError> {
    // SAFETY: the caller promises it.
    unsafe {
        let flags = sift_r3_bld_info_flags(info);
        if flags.workers < 1 {
            return Ok(None);
        }
        let is_staged = build.ranges.len() > 1 || flags.is_unique;
        if is_staged {
            build.fuse_begin()?;
        }
        let mut leader = Leader {
            at: sift_r3_par_enter_try(flags.is_concurrent)?,
            phase: EMPTY_MEMBER,
            sort: CSortCoordinateData::of_worker(ptr::null_mut()),
            area: None,
            is_entered: true,
            is_live: false,
        };
        let done = leader.run(build, (info, flags), is_staged);
        leader.end(build, done.is_err());
        done
    }
}

struct Leader {
    at: *mut CParLeader,
    phase: CParMember,
    sort: CSortCoordinateData,
    area: Option<SharedArea>,
    is_entered: bool,
    is_live: bool,
}

impl Leader {
    /// The memory that each participant has a `T` in.
    fn parts<T>(&self) -> *mut T {
        // SAFETY: the leader is live until `end`.
        unsafe { (*self.at).parts.cast() }
    }

    fn segment(&self) -> *mut c_void {
        // SAFETY: as above.
        unsafe { sift_r3_par_pcxt_seg((*self.at).pcxt) }
    }

    unsafe fn run(
        &mut self,
        build: &mut Build,
        (info, flags): (*mut PgIndexInfo, BuildInfo),
        is_staged: bool,
    ) -> Result<Option<CIndexBuildResult>, SiftError> {
        // SAFETY: the caller hands over the description of the index, and the leader is live until `end`.
        unsafe {
            let Some(shared) = self.launch(build, flags, is_staged)? else {
                return Ok(None);
            };
            let launched = sift_r3_par_pcxt_nworkers((*self.at).pcxt);
            if is_staged {
                let area = shared.attach_area(self.segment())?;
                self.area = Some(area);
                shared.begin_stage(build, area, (self.parts(), 0))?;
            } else {
                shared.begin_hand(build, (self.parts(), 0));
            }
            sift_r3_par_barrier_await_try(&mut self.phase, launched + 1)?;
            if !is_staged {
                (crate::host::bindings().crt.sift_par_barrier_finish)(&mut self.phase);
            }
            sift_r3_par_set_col_workers(launched);
            let scan = shared.begin_scan(&*build.heap)?;
            let heap_rows = build.scan(info, scan, true, self.sort.arg())?;
            if let Some(area) = self.area {
                self.merge(build, shared, area, (flags, launched + 1))?;
            }
            sift_r3_par_wait_try(self.at)?;
            if !is_staged {
                self.check_sorted_keys(build, launched + 1)?;
            }
            sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
            show_phase(c"write", 1);
            if let Some(area) = self.area {
                build.commit_ranges()?;
                build.fuse_finish(flags.is_concurrent)?;
                let (fuse, codecs) = (shared.fuse.swap(0, Ordering::Relaxed), shared.codecs.swap(0, Ordering::Relaxed));
                if fuse != 0 {
                    sift_r3_par_fuse_par_cleanup_try(area.address(fuse)?, area.as_ptr().cast())?;
                    area.free(fuse)?;
                }
                if codecs != 0 {
                    area.free(codecs)?;
                }
                build.tiny |= shared.is_tiny.load(Ordering::Relaxed);
            } else {
                build.commit_hands(opt_slice(self.parts(), launched as usize + 1))?;
            }
            (crate::host::bindings().crt.sift_progress_build_unit)();
            sift_r3_par_merge_worker_batches(shared.entity_batches.load(Ordering::Relaxed));
            let parts = shared.parts_written.load(Ordering::Relaxed) as c_int + build.parts_written;
            sift_r3_bld_stats_set(shared.stats.as_ptr().cast(), shared.range_count as c_int, parts, launched);
            Ok(Some(CIndexBuildResult {
                heap_tuples: heap_rows + shared.heap_rows.load(Ordering::Relaxed) as f64,
                index_tuples: shared.index_rows.load(Ordering::Relaxed) as f64,
            }))
        }
    }

    /// Starts the workers, or returns `None` when there are none to be had.
    unsafe fn launch(
        &mut self,
        build: &Build,
        flags: BuildInfo,
        is_staged: bool,
    ) -> Result<Option<BuildSegment>, SiftError> {
        // SAFETY: the leader is live, and the derived lists as long as the build.
        unsafe {
            let (snapshot, probe_bytes) = ((*build.derived).snapshot, (*build.derived).probe_bytes);
            let participants = flags.workers + 1;
            let slot = if is_staged { size_of::<StageSlot>() } else { size_of::<CBuildHand>() };
            let parts_bytes = slot * participants as usize;
            let places = Places::new(build, (*self.at).snapshot, participants, is_staged)?;
            let bytes = places.probe + probe_bytes;
            sift_r3_par_setup_try(self.at, flags.workers, bytes, parts_bytes, snapshot, &mut self.is_live)?;
            self.is_entered = self.is_live;
            if !self.is_live {
                return Ok(None);
            }
            self.parts::<u8>().write_bytes(0, parts_bytes);
            let shared = self.share(build, places, flags, is_staged)?;
            let leader = &*self.at;
            (crate::host::bindings().crt.sift_par_barrier_join)(
                &mut self.phase,
                shared.phase.get().cast(),
                leader.pcxt,
            );
            (self.is_live, self.is_entered) = (false, false);
            sift_r3_par_launch_try(self.at, &*build.index, flags.workers, &mut self.phase, &mut self.is_live)?;
            self.is_entered = self.is_live;
            Ok(self.is_live.then_some(shared))
        }
    }

    /// Fills the shared memory of a new parallel context.
    unsafe fn share(
        &mut self,
        build: &Build,
        places: Places,
        flags: BuildInfo,
        is_staged: bool,
    ) -> Result<BuildSegment, SiftError> {
        // SAFETY: the memory is new, as large as `places` tells, and no worker runs yet.
        unsafe {
            let (at, segment) = ((*self.at).shared.cast::<BuildHeader>(), self.segment());
            at.write_bytes(0, 1);
            let (common, participants, derived) = (BuildSegment(at), flags.workers + 1, &*build.derived);
            let header = &mut *at;
            let head = header.common.get_mut().as_mut_ptr().cast();
            sift_r3_par_common_init(head, &*build.heap, &*build.index, flags.is_concurrent);
            header.participants = participants;
            header.has_private_file = sift_r3_par_bulk_file_private(&*build.index);
            header.places = places;
            header.range_count = build.ranges.len();
            header.is_staged = is_staged;
            header.derived_stamps = derived.stamps;
            sift_r3_par_barrier_init(header.phase.get_mut().as_mut_ptr().cast());
            if is_staged {
                let budget = build_budget(participants, if places.sort != 0 { 2 } else { 1 });
                let pool = shared_pool_memory(budget, participants as usize);
                let gens = build.ranges.len() as u64;
                let first = sift_r3_bld_manifest_new_gen_try(build.index, gens as c_int)?;
                header.spills_at_once = spills_at_once(build.est_bytes, pool);
                header.est_bytes = build.est_bytes as usize;
                header.gens = CBuildGens { first, end: first + gens, next: AtomicU64::new(first + gens) };
                header.pool = SharedBudget::new(if header.spills_at_once { 0 } else { pool });
                header.area_tranche = sift_r3_par_stage_dsa_tranche_try()?;
                let (files, tranche) = (header.files.get(), header.area_tranche);
                common.at::<CBuildRange>(places.ranges).copy_from_nonoverlapping(build.ranges.as_ptr(), gens as usize);
                common.outs().write_bytes(0, gens as usize);
                let first_segment = pool_memory(budget).clamp(SEGMENT_MIN, SEGMENT_FIRST);
                guard(|| {
                    pg::SharedFileSetInit(files, segment.cast());
                    pg::dsa_detach(pg::dsa_create_in_place_ext(
                        common.at(places.area),
                        places.area_bytes,
                        tranche,
                        segment.cast(),
                        first_segment,
                        SEGMENT_MAX,
                    ));
                })?;
            } else {
                let gens = GENS_PER_PARTICIPANT * participants;
                let first = sift_r3_bld_manifest_new_gen_try(build.index, gens)?;
                header.gens = CBuildGens { first: 0, end: first + gens as u64, next: AtomicU64::new(first) };
                header.commit_tranche = sift_r3_par_commit_tranche_try()?;
                if let Some(lock) = LwLock::from_ptr(header.commit_lock.get().cast()) {
                    lock.init(Tranche::from_id(header.commit_tranche));
                }
            }
            if derived.probe_bytes > 0 {
                let probe = common.at::<u8>(places.probe);
                probe.copy_from_nonoverlapping(derived.probe.cast(), derived.probe_bytes);
            } else {
                header.places.probe = 0;
            }
            sift_r3_par_init_scan_try(&*build.heap, common.table_scan(), (*self.at).snapshot)?;
            if places.sort != 0 {
                self.sort.sharedsort = common.at(places.sort);
                sift_r3_par_tuplesort_init_try(self.sort.sharedsort, participants, segment)?;
            }
            Ok(common)
        }
    }

    /// Merges what all participants staged, together with the workers.
    unsafe fn merge(
        &mut self,
        build: &mut Build,
        shared: BuildSegment,
        area: SharedArea,
        (flags, participants): (BuildInfo, c_int),
    ) -> Result<(), SiftError> {
        // SAFETY: the leader is live, and the workers wait for it.
        unsafe {
            sift_r3_par_barrier_lead_try(&mut self.phase)?;
            if shared.check_staged_keys(build)? {
                sift_r3_par_barrier_lead_try(&mut self.phase)?;
            }
            self.check_sorted_keys(build, participants)?;
            sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
            show_phase(c"spill_merge", shared.range_count);
            self.publish_codecs(build, shared, area, participants)?;
            sift_r3_par_barrier_lead_try(&mut self.phase)?;
            (crate::host::bindings().crt.sift_par_barrier_finish)(&mut self.phase);
            shared.merge(build)?;
            if !build.fuse.is_null() {
                sift_r3_par_fuse_par_leader_try(
                    build.fuse,
                    shared.files.get().cast(),
                    area.as_ptr().cast(),
                    shared.ranges().as_ptr(),
                    shared.outs(),
                    shared.range_count as c_int,
                    flags.is_concurrent,
                )?;
            }
            Ok(())
        }
    }

    /// Chooses the codecs of all parts from what the participants saw, and lets the workers have them.
    unsafe fn publish_codecs(
        &self,
        build: &mut Build,
        shared: BuildSegment,
        area: SharedArea,
        participants: c_int,
    ) -> Result<(), SiftError> {
        let count = participants as usize;
        let codecs = build.with_stage(|stage, build| {
            // SAFETY: the workers have left their summaries and wait for the leader, and the stage gets the codecs.
            let codecs = unsafe {
                let slots = opt_slice(self.parts::<StageSlot>(), count);
                let mut workers: Vec<_> = stage.summary().as_ref().map(WorkerSummary::Local).into_iter().collect();
                for slot in slots {
                    let (blob, len) =
                        (slot.summary.load(Ordering::Acquire), slot.summary_bytes.load(Ordering::Relaxed));
                    if blob != 0 {
                        workers.push(WorkerSummary::Serialized(area.bytes(blob, len)?));
                    }
                }
                let codecs = sift_r3_p1_build_shared_codecs(&*build.f(), SIFT_TIER_COLD_L2, workers)?;
                stage.set_codecs(codecs);
                for slot in slots {
                    let blob = slot.summary.swap(0, Ordering::Relaxed);
                    if blob != 0 {
                        area.free(blob)?;
                    }
                }
                let (blob, len) = sift_r3_shared_codecs_serialize(&*codecs)?;
                let kept = area.keep(opt_slice(blob.cast_const(), len));
                scope_free(blob);
                shared.codecs_bytes.store(len, Ordering::Relaxed);
                shared.codecs.store(kept?, Ordering::Release);
                codecs
            };
            stage.plan_claims(&shared.board)?;
            Ok(codecs)
        })?;
        let Some(codecs) = codecs else {
            return Ok(());
        };
        // SAFETY: the stage keeps the codecs, and the leader is live.
        unsafe {
            build.fuse_decide(codecs, participants)?;
            if !build.fuse.is_null() {
                let bytes = (crate::host::bindings().scope.sift_f2_scope_fuse_size)(build.fuse.cast());
                let chunk = area.reserve(bytes)?;
                shared.fuse.store(chunk, Ordering::Release);
                let (at, files) = (area.address(chunk)?, shared.files.get().cast());
                sift_r3_par_fuse_share_try(build.fuse, at, files, (*self.at).pcxt.cast())?;
            }
        }
        Ok(())
    }

    /// Looks for equal keys in the sort of all participants, if there is one.
    unsafe fn check_sorted_keys(&mut self, build: &Build, participants: c_int) -> Result<(), SiftError> {
        if self.sort.sharedsort.is_null() {
            return Ok(());
        }
        (self.sort.is_worker, self.sort.n_participants) = (false, participants);
        // SAFETY: the relations are open, and the participants have sorted their keys.
        let sorted = unsafe { KeySort::new(&*build.heap, &*build.index, 1, self.sort.arg())? };
        sorted.map_or(Ok(()), |keys| keys.finish(false))
    }

    unsafe fn end(&mut self, build: &mut Build, unwind: bool) {
        // SAFETY: the workers stop before what they share goes away, and nothing is used after it is freed.
        unsafe {
            if self.is_live {
                (crate::host::bindings().crt.sift_par_barrier_leave)(&mut self.phase);
                (crate::host::bindings().crt.sift_par_stop)(self.at.cast());
                if unwind {
                    sift_r3_bld_stats_on_error();
                }
                build.abort_ranges();
            }
            build.close(unwind);
            if self.is_live {
                cancel_wait();
                if let Some(area) = self.area.take() {
                    area.detach();
                }
            }
            if self.is_entered {
                (crate::host::bindings().crt.sift_par_end)(self.at.cast());
            }
            (build.gens, build.hand) = (None, None);
        }
    }
}

impl Places {
    unsafe fn new(
        build: &Build,
        snapshot: *mut HostSnap,
        participants: c_int,
        is_staged: bool,
    ) -> Result<Self, SiftError> {
        // SAFETY: the relations are open, and the snapshot is that of the leader.
        unsafe {
            let ranges = if is_staged { build.ranges.len() } else { 0 };
            let scan_bytes = sift_r3_par_scan_est_try(&*build.heap, snapshot)?;
            let scan_end = bufferalign(bufferalign(size_of::<BuildHeader>()) + scan_bytes);
            let sort_bytes = if build.needs_unique_sort()? { sift_r3_par_tuplesort_est(participants)? } else { 0 };
            let first = maxalign(scan_end + sort_bytes);
            let outs = maxalign(first + ranges * size_of::<CBuildRange>());
            let area = maxalign(outs + ranges * size_of::<CBuildRangeOut>());
            let area_bytes = if is_staged { maxalign(pg::dsa_minimum_size().max(AREA_MIN)) } else { 0 };
            let sort = if sort_bytes > 0 { scan_end } else { 0 };
            Ok(Self { sort, ranges: first, outs, area, area_bytes, probe: area + area_bytes })
        }
    }
}

/// Leaves the queue of the condition variable for which an error interrupted the wait.
pub(super) fn cancel_wait() {
    // SAFETY: this does nothing when there was no wait.
    unsafe { pg::ConditionVariableCancelSleep() };
}
