//! The two ends of a parallel run: the leader that owns it and a worker attached to it.
use crate::preagg::api::abi::CDerivedBase;
use crate::preagg::pdl::derived_bind::derived_base_of_rs;
use crate::preagg::pdl::*;
use core::mem::ManuallyDrop;
use sift_abi::handles::{SiftParLeader, SiftParMember};
use sift_abi::{HostRel, HostSnap};

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct ParCommonHead {
    pub(super) heapoid: u32,
    pub(super) indexoid: u32,
    pub(super) concurrent: bool,
    pub(super) _pad: [u8; 3],
}

/// A parallel run led by this backend. Dropping it before [`BuildLeader::finish`] abandons the run.
pub(super) struct BuildLeader {
    raw: *mut SiftParLeader,
    index: *mut HostRel,
    phase: *mut SiftParMember,
}

impl BuildLeader {
    /// # Safety
    /// `index` is open and `phase` is null or a barrier member; both outlive the value.
    pub(super) const unsafe fn new(index: *mut HostRel, phase: *mut SiftParMember) -> Self {
        Self { raw: ptr::null_mut(), index, phase }
    }

    /// Enters parallel mode and maps the shared areas; `false` when no worker can be registered.
    ///
    /// # Safety
    /// `snapshot` is null or a live snapshot.
    pub(super) fn setup(
        &mut self,
        concurrent: bool,
        worker: &CStr,
        nworkers: c_int,
        snapshot: Option<&HostSnap>,
        shared_bytes: usize,
        area_bytes: usize,
    ) -> Result<bool, SiftError> {
        unsafe { sift_pg_base::pg::pg_try_call(|| crate::host::sift_f2_journal_flush()) }?;
        self.raw = sift_pdl_pg_par_enter(u64::from(concurrent))?;
        let ready = sift_pdl_pg_par_setup(
            i64::from(nworkers),
            self.raw,
            worker.as_ptr(),
            snapshot.map_or(ptr::null_mut(), |s| s.as_ptr()),
            shared_bytes as u64,
            area_bytes as u64,
        )?;
        if ready == 0 {
            self.raw = ptr::null_mut();
        }
        Ok(ready != 0)
    }

    /// Starts the workers; `false` when none started, which ends the run.
    pub(super) fn launch(&mut self, nworkers: c_int) -> Result<bool, SiftError> {
        let method = sift_pdl_pg_get_am_name(u64::from(rel_am(self.index)))?;
        let raw = core::mem::replace(&mut self.raw, ptr::null_mut());
        let launched = sift_pdl_pg_par_launch(i64::from(nworkers), raw, method, self.index, self.phase)?;
        if launched != 0 {
            self.raw = raw;
        }
        Ok(launched != 0)
    }

    pub(super) fn wait(&self) -> Result<(), SiftError> {
        sift_pdl_pg_par_wait(self.raw)
    }

    pub(super) fn finish(self) -> Result<(), SiftError> {
        let run = ManuallyDrop::new(self);
        if run.raw.is_null() { Ok(()) } else { sift_pdl_pg_par_end(run.raw) }
    }

    fn fields(&self) -> [u64; 5] {
        let mut fields = [0u64; 5];
        if !self.raw.is_null() {
            sift_pdl_leader(self.raw, fields.as_mut_ptr());
        }
        fields
    }

    pub(super) fn shared(&self) -> *mut u8 {
        self.fields()[0] as *mut u8
    }

    pub(super) fn area(&self) -> *mut u8 {
        self.fields()[1] as *mut u8
    }

    pub(super) fn context(&self) -> *mut SiftParLeader {
        self.fields()[2] as *mut SiftParLeader
    }

    pub(super) fn segment(&self) -> *mut SiftParLeader {
        self.fields()[3] as *mut SiftParLeader
    }

    pub(super) fn launched(&self) -> c_int {
        self.fields()[4] as c_int
    }
}

impl Drop for BuildLeader {
    fn drop(&mut self) {
        // The error that abandoned the run is the one to report.
        let _ = sift_pdl_pg_fsm_note_orphans(self.index);
        if !self.phase.is_null() {
            let _ = sift_pdl_pg_par_barrier_leave(self.phase);
        }
        if !self.raw.is_null() {
            let _ = sift_pdl_pg_par_end(self.raw);
        }
    }
}

/// This backend as a worker of a parallel run.
pub(super) struct BuildWorker {
    raw: *mut SiftParMember,
    pub(super) shared: *mut u8,
    pub(super) area: *mut u8,
    pub(super) heap: *mut HostRel,
    pub(super) index: *mut HostRel,
    pub(super) snapshot: *mut HostSnap,
    restored: bool,
}

impl BuildWorker {
    /// # Safety
    /// `toc` is the table of contents PostgreSQL passed to this worker's entry point.
    pub(super) unsafe fn begin(toc: *mut c_void) -> Result<Self, SiftError> {
        let raw = palloc_pg(sift_pdl_worker_size(), true)?.cast::<SiftParMember>();
        sift_pdl_pg_par_worker_begin(raw, toc)?;
        let mut fields = [0u64; 6];
        sift_pdl_worker(raw.cast(), fields.as_mut_ptr());
        let [shared, area, heap, index, snapshot, restored] = fields;
        Ok(Self {
            raw,
            shared: shared as *mut u8,
            area: area as *mut u8,
            heap: heap as *mut HostRel,
            index: index as *mut HostRel,
            snapshot: snapshot as *mut HostSnap,
            restored: restored != 0,
        })
    }

    /// Opens the relation the index derives from; a refresh names its table in `refresh_heap`.
    pub(super) fn open_base(&mut self, refresh_heap: u32, base_oid: u32) -> Result<CDerivedBase, SiftError> {
        if refresh_heap != 0 {
            self.heap = sift_pdl_pg_table_open(u64::from(refresh_heap), PDL_ACCESS_SHARE_LOCK, 0)?.cast();
            sift_pdl_worker_heap(self.raw.cast(), self.heap);
        }
        let rel = if base_oid == rel_oid(self.heap) {
            self.heap
        } else {
            sift_pdl_pg_index_open(u64::from(base_oid), PDL_ACCESS_SHARE_LOCK, 0)?.cast()
        };
        let store = sift_pdl_pg_f2_store_open(rel)?;
        derived_base_of_rs(
            unsafe { &*self.heap },
            unsafe { &*self.index },
            unsafe { sift_pg_base::pg::held(rel) },
            store.cast(),
        )
    }

    pub(super) fn with_snapshot<R>(&self, body: impl FnOnce() -> Result<R, SiftError>) -> Result<R, SiftError> {
        if !self.restored {
            return body();
        }
        sift_pdl_pg_push_active_snapshot(self.snapshot.cast())?;
        let result = body();
        let popped = sift_pdl_pg_pop_active_snapshot();
        let value = result?;
        popped.map(|_| value)
    }

    pub(super) fn end(self, base: &CDerivedBase) -> Result<(), SiftError> {
        if base.rel != self.heap {
            sift_pdl_pg_index_close(base.rel.cast(), PDL_ACCESS_SHARE_LOCK)?;
        }
        sift_pdl_pg_par_worker_end(self.raw)
    }
}
