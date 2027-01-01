//! The commit of the parts that a staged build wrote, and the summaries that are written along with them.

use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;

use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

use super::build::Build;
use super::externs::{
    sift_r3_bs_count_stream_part, sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try, sift_r3_bs_fuse_can_begin_try,
    sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try, sift_r3_bs_fuse_finish_try, sift_r3_bs_fuse_flush_try,
    sift_r3_bs_fuse_part_try, sift_r3_bs_manifest_commit_many_try, sift_r3_bs_shred_reset_keys_try,
};
use super::pg::par::sift_r3_st_stats_set_cur;
use super::stream_finish::part_stream_release_parts_impl;
use super::{CManifestEdit, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT};
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::codec::p1::CBuildSharedCodecs;

sift_pg_base::pg_backend_local! {
    /// The summaries that this worker has joined, for an exit that ends no build.
    static ATTACHED: Cell<*mut sift_abi::handles::SiftF2ScopeFuse> = const { Cell::new(ptr::null_mut()) };
}

unsafe extern "C-unwind" fn leave_attached(_code: c_int, _arg: pg::Datum) {
    let fuse = ATTACHED.replace(ptr::null_mut());
    if !fuse.is_null() {
        // SAFETY: the build that joined them did not end.
        unsafe { pg_global::result(|| sift_r3_bs_fuse_end_try(&*fuse, true)) };
    }
}

impl Build {
    /// Notes a part of `range` for the commit; `ended` are its rows that the heap has deleted.
    pub fn record_part(&mut self, range: usize, desc: &CPartDesc, ended: &[CPendDelRec]) -> Result<(), SiftError> {
        let id = self.ranges[range].id;
        // SAFETY: the fuse is null or live.
        unsafe {
            if !self.fuse.is_null() {
                sift_r3_bs_fuse_part_try(&*self.fuse, range as c_int, id, desc)?;
            }
            if let Some(outs) = &mut self.outs {
                outs.record(range, desc, ended)?;
            }
            sift_r3_bs_count_stream_part()?;
        }
        self.note_part(desc);
        Ok(())
    }

    /// Commits the parts of all ranges, each where its range is.
    pub fn commit_ranges(&mut self) -> Result<(), SiftError> {
        let Some(outs) = &mut self.outs else {
            return Ok(());
        };
        let mut edits = Vec::with_capacity(self.ranges.len());
        for (at, range) in self.ranges.iter().enumerate() {
            let parts = outs.parts(at)?;
            if !parts.is_empty() {
                edits.push(CManifestEdit {
                    part_id: range.id,
                    key_lo: range.lo.as_ptr(),
                    add_parts: parts.as_ptr(),
                    nadd: parts.len() as c_int,
                    ..CManifestEdit::new_zeroed()
                });
            }
        }
        if !edits.is_empty() {
            // SAFETY: the index is open, and the edits point to live parts.
            unsafe { sift_r3_bs_manifest_commit_many_try(&*self.index, edits.as_ptr(), edits.len() as c_int)? };
        }
        let Some(mut outs) = self.outs.take() else {
            return Ok(());
        };
        for (at, range) in self.ranges.iter().enumerate() {
            self.route_ended(range, outs.ended(at)?)?;
            outs.clear(at)?;
        }
        // SAFETY: the index is open.
        unsafe { sift_r3_bs_shred_reset_keys_try(&*self.index) }
    }

    /// Gives back the parts that were not committed.
    pub fn abort_ranges(&mut self) {
        let Some(mut outs) = self.outs.take() else {
            return;
        };
        for (at, range) in self.ranges.iter().enumerate() {
            if let Ok(parts) = outs.parts(at) {
                // SAFETY: the index is open, and nobody else knows the parts.
                unsafe {
                    part_stream_release_parts_impl(&*self.index, range.id, parts.as_ptr(), parts.len() as c_int);
                }
            }
            // The error that ended the build is the one to report.
            let _ = outs.clear(at);
        }
    }

    /// Lets the summaries be written along with the parts, if the index has any.
    pub fn fuse_begin(&mut self) -> Result<(), SiftError> {
        // SAFETY: the relations are open.
        unsafe {
            if self.fuse.is_null() && sift_r3_bs_fuse_can_begin_try(&*self.index)? {
                let (ranges, participants) = (self.ranges.len() as c_int, self.participants.max(1));
                self.fuse = sift_r3_bs_fuse_begin_try(&*self.heap, &*self.index, ranges, participants)?;
            }
        }
        Ok(())
    }

    /// Drops the summaries again when `codecs` tell that this does not pay.
    ///
    /// # Safety
    /// `codecs` must be live.
    pub unsafe fn fuse_decide(
        &mut self,
        codecs: *const CBuildSharedCodecs,
        participants: c_int,
    ) -> Result<(), SiftError> {
        // SAFETY: the fuse is live, and the caller promises the rest.
        unsafe {
            if !self.fuse.is_null() && !sift_r3_bs_fuse_decide_try(&*self.fuse, codecs.as_ref(), participants)? {
                self.fuse_end(false)?;
            }
        }
        Ok(())
    }

    /// Joins the summaries of the leader in `area`.
    ///
    /// # Safety
    /// `chunk` in `area` and `files` must be those that the leader shares.
    pub unsafe fn fuse_attach(
        &mut self,
        area: super::staging::SharedArea,
        chunk: u64,
        files: &core::cell::UnsafeCell<pg::SharedFileSet>,
        who: c_int,
    ) -> Result<(), SiftError> {
        // SAFETY: the caller promises it, and the relations are open.
        self.fuse = unsafe { sift_r3_bs_fuse_attach_try(&*self.heap, &*self.index, area, chunk, files, who)? };
        ATTACHED.set(self.fuse);
        // SAFETY: the callback only ends summaries that are still attached.
        guard(|| unsafe { pg::before_shmem_exit(Some(leave_attached), pg::Datum::default()) })?;
        Ok(())
    }

    /// Writes what the summaries still hold of the parts merged here.
    pub fn fuse_flush(&mut self) -> Result<(), SiftError> {
        // SAFETY: the fuse is live.
        if self.fuse.is_null() { Ok(()) } else { unsafe { sift_r3_bs_fuse_flush_try(&*self.fuse) } }
    }

    /// Publishes the summaries.
    pub fn fuse_finish(&mut self, is_concurrent: bool) -> Result<(), SiftError> {
        if self.fuse.is_null() {
            return Ok(());
        }
        let state = if is_concurrent { SIFT_SCOPEREF_PREBUILT } else { SIFT_SCOPEREF_ACTIVE };
        // SAFETY: the fuse is live.
        self.scopes_fused = unsafe { sift_r3_bs_fuse_finish_try(&*self.fuse, state as c_int)? };
        self.fuse_end(false)
    }

    pub fn fuse_end(&mut self, unwind: bool) -> Result<(), SiftError> {
        let fuse = core::mem::replace(&mut self.fuse, ptr::null_mut());
        ATTACHED.set(ptr::null_mut());
        // SAFETY: the fuse is live, and is not used again.
        if fuse.is_null() { Ok(()) } else { unsafe { sift_r3_bs_fuse_end_try(&*fuse, unwind) } }
    }

    /// Lets go of what the build shares with others.
    pub fn close(&mut self, unwind: bool) {
        // The parts are committed or given back, so what the summaries still have to say does not matter.
        let _ = self.fuse_end(unwind);
        if let Some(stage) = self.stage.take() {
            stage.close();
            // SAFETY: `begin_stage` set the statistics, which the stage no longer counts in.
            unsafe { sift_r3_st_stats_set_cur(ptr::null_mut()) };
        }
    }
}
