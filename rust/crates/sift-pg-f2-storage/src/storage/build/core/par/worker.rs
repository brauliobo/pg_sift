//! What a worker of a build does.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;
use std::borrow::Cow;

use sift_abi::handles::DsmSegment;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

use super::{BuildSegment, CParMember, CParWorker, CSortCoordinateData, EMPTY_MEMBER, cancel_wait};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::build::core::build::Build;
use crate::f2::storage::build::core::pg::build::sift_r3_bld_gate_scan_try;
use crate::f2::storage::build::core::pg::par::{
    sift_r3_par_add_worker_batches, sift_r3_par_barrier_arrive_try, sift_r3_par_fuse_par_worker_try,
    sift_r3_par_tranche_register, sift_r3_par_tuplesort_attach_try, sift_r3_par_worker_begin_try,
    sift_r3_par_worker_enter_globals, sift_r3_par_worker_leave_globals, sift_r3_par_worker_number,
};
use crate::f2::storage::build::core::staging::SharedArea;
use crate::f2::storage::codec::p1::sift_r3_shared_codecs_deserialize;

struct StagingWorker {
    of: CParWorker,
    shared: BuildSegment,
    segment: *mut c_void,
    phase: CParMember,
    sort: CSortCoordinateData,
    area: Option<SharedArea>,
}

impl StagingWorker {
    unsafe fn run(&mut self, build: &mut Build) -> Result<(), SiftError> {
        let shared = self.shared;
        // SAFETY: the leader keeps what it shares until this worker has ended.
        unsafe {
            let number = sift_r3_par_worker_number() as usize + 1;
            if shared.is_staged {
                build.ranges = Cow::Borrowed(shared.ranges());
                let (files, segment) = (shared.files.get(), self.segment);
                guard(|| pg::SharedFileSetAttach(files, segment.cast()))?;
                sift_r3_par_tranche_register(shared.area_tranche, true);
                let area = shared.attach_area(self.segment)?;
                self.area = Some(area);
                shared.begin_stage(build, area, (self.of.parts.cast(), number))?;
            } else {
                sift_r3_par_tranche_register(shared.commit_tranche, false);
                shared.begin_hand(build, (self.of.parts.cast(), number));
            }
            if shared.places.sort != 0 {
                self.sort.sharedsort = shared.at(shared.places.sort);
                sift_r3_par_tuplesort_attach_try(self.sort.sharedsort, self.segment)?;
            }
            (crate::host::bindings().crt.sift_par_barrier_join)(
                &mut self.phase,
                shared.phase.get().cast(),
                ptr::null_mut(),
            );
            if !shared.is_staged {
                (crate::host::bindings().crt.sift_par_barrier_finish)(&mut self.phase);
            }
            sift_r3_bld_gate_scan_try()?;
            let scan = shared.begin_scan(&*self.of.heap)?;
            let heap_rows = build.scan(self.of.info, scan, false, self.sort.arg())?;
            if let Some(area) = self.area
                && self.leader_is_ready(build)?
            {
                (crate::host::bindings().crt.sift_par_barrier_finish)(&mut self.phase);
                self.take_codecs(build, area, number)?;
                shared.merge(build)?;
                let fuse = shared.fuse.load(Ordering::Acquire);
                if fuse != 0 {
                    let (at, files) = (area.address(fuse)?, shared.files.get().cast());
                    sift_r3_par_fuse_par_worker_try(at, files, area.as_ptr().cast())?;
                }
            }
            shared.heap_rows.fetch_add(heap_rows as u64, Ordering::Relaxed);
            shared.index_rows.fetch_add(build.count, Ordering::Relaxed);
            shared.parts_written.fetch_add(build.parts_written as u32, Ordering::Relaxed);
            let mut batches = 0;
            sift_r3_par_add_worker_batches(&mut batches);
            shared.entity_batches.fetch_max(batches, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Waits until the leader has the codecs. Returns false when it has given up.
    unsafe fn leader_is_ready(&mut self, build: &mut Build) -> Result<bool, SiftError> {
        // SAFETY: the worker has joined the barrier.
        unsafe {
            if !sift_r3_par_barrier_arrive_try(&mut self.phase)? {
                return Ok(false);
            }
            if self.shared.check_staged_keys(build)? && !sift_r3_par_barrier_arrive_try(&mut self.phase)? {
                return Ok(false);
            }
            sift_r3_par_barrier_arrive_try(&mut self.phase)
        }
    }

    unsafe fn take_codecs(&self, build: &mut Build, area: SharedArea, number: usize) -> Result<(), SiftError> {
        let shared = self.shared;
        // SAFETY: the leader left the codecs there before it let the workers go on, and the stage gets the copy.
        unsafe {
            let len = shared.codecs_bytes.load(Ordering::Relaxed);
            let blob = area.bytes(shared.codecs.load(Ordering::Acquire), len)?;
            let codecs = sift_r3_shared_codecs_deserialize(&*build.f(), blob)?;
            build.with_stage(|stage, _| {
                stage.set_codecs(codecs);
                Ok(())
            })?;
            let fuse = shared.fuse.load(Ordering::Acquire);
            if fuse != 0 {
                build.fuse_attach(area.address(fuse)?, shared.files.get().cast(), number as i32)?;
            }
        }
        Ok(())
    }

    unsafe fn end(&mut self, mut build: Build, unwind: bool) {
        cancel_wait();
        // SAFETY: the build lets go of what is shared before that is detached.
        unsafe {
            (crate::host::bindings().crt.sift_par_barrier_leave)(&mut self.phase);
            // The parts belong to the leader now.
            build.outs = None;
            build.close(unwind);
            if let Some(area) = self.area.take() {
                area.detach();
            }
            build.end();
        }
    }
}

unsafe fn build_worker(segment: *mut c_void, toc: *mut c_void) -> Result<(), SiftError> {
    let mut of = CParWorker::new_zeroed();
    // SAFETY: PostgreSQL hands over the segment that the leader filled.
    unsafe {
        let cx = sift_r3_mcxt_current();
        sift_r3_par_worker_begin_try(&mut of, toc)?;
        let shared = BuildSegment(of.shared.cast());
        let (mut outer, mut outer_bulk) = (0, 0);
        sift_r3_par_worker_enter_globals(&*of.index, shared.has_private_file, &mut outer, &mut outer_bulk);
        let mut build = Build::begin(of.heap, of.index, shared.participants)?;
        if of.restored {
            let derived = &mut *build.derived;
            (derived.snapshot, derived.stamps, derived.cx) = (of.snapshot, shared.derived_stamps, cx);
            if shared.places.probe != 0 {
                derived.probe = shared.at(shared.places.probe);
            }
        }
        let sort = CSortCoordinateData::of_worker(ptr::null_mut());
        let mut worker = StagingWorker { of, shared, segment, phase: EMPTY_MEMBER, sort, area: None };
        let done = worker.run(&mut build);
        worker.end(build, done.is_err());
        sift_r3_par_worker_leave_globals(outer, outer_bulk);
        (crate::host::bindings().crt.sift_par_worker_end)((&raw mut worker.of).cast());
        done
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_build_worker(segment: *mut DsmSegment, toc: *mut c_void) {
    // SAFETY: PostgreSQL calls this in a worker that the leader launched.
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || build_worker(segment.cast(), toc)) };
}
