//! The scan of a build, and the runs that it writes when they are not staged.

use crate::f2::storage::l0::ops::pg::calls::test_fails;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostIndexScan, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartSpec;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::{HostRow, new_rows};

use super::sample::BuildSample;
use super::{Build, SIFT_PARTLIST_CAP, show_phase};
use crate::f2::consts::{SIFT_F2_PHASE_SCAN, SIFT_F2_PHASE_WRITE};
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::build::core::pg::build::{
    sift_r3_bld_f2_progress_phase, sift_r3_bld_f2_progress_row, sift_r3_bld_f2_progress_rows_flush,
    sift_r3_bld_f2_row_try, sift_r3_bld_gate_write_try, sift_r3_bld_info_flags, sift_r3_bld_part_write_rows_try,
    sift_r3_bld_read_ended_try, sift_r3_bld_table_index_scan_try,
};
use crate::f2::storage::build::core::validate::sift_r3_f2_concurrent_build_scan;
use crate::f2::storage::build::core::{
    SIFT_MAX_PART_LEVEL, SIFT_PACKED_SLOT_MAX_BYTES, SIFT_TIER_COLD_L2, sift_r3_bs_granule_rows,
    sift_r3_bs_shred_reset_keys_try,
};
use crate::f2::storage::codec::p1::sift_r3_p1_ctx_mem_allocated;
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::compact::epoch::EpochCut;
use crate::f2::storage::granule::part::write_abi::SIFT_PART_FLAG_BUILT;
use crate::f2::storage::l0::rowbuf::{FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES};
use crate::f2::storage::l0::rows::{cluster, lend};
use crate::f2::storage::l0::uniq::build::KeySort;

/// A row as the scan of the heap hands it over.
#[derive(Copy, Clone, Debug)]
pub struct ScanRow {
    pub tid: *const CItemPointerData,
    pub values: *const u64,
    pub isnull: *const bool,
}

fn renew_rows(spec: &CSiftPartSpec) -> Result<Rows, SiftError> {
    if test_fails(c"build_rows_renew") {
        return Err(SiftError::invariant("sift test: build_rows_renew"));
    }
    new_rows(spec)
}

impl Build {
    /// Whether a part is small enough to be packed with others.
    pub fn note_part(&mut self, desc: &CPartDesc) {
        // SAFETY: both are mirrors of the same struct.
        let bytes = unsafe { (*ptr::from_ref(desc).cast::<CSiftPartDesc>()).nbytes };
        self.tiny |= bytes <= SIFT_PACKED_SLOT_MAX_BYTES;
        self.parts_written += 1;
    }

    fn write_part(&mut self, mut rows: Rows, epoch_flag: u32) -> Result<(), SiftError> {
        let spec = &self.rel.spec;
        cluster(&mut rows, spec, SIFT_TIER_COLD_L2, None, false, None)?;
        let mut lent = lend(&rows, spec)?;
        lent.part_flags = SIFT_PART_FLAG_BUILT | epoch_flag;
        lent.derived = self.derived.cast();
        lent.bulk_tail = true;
        let (part_id, part_gen) = (self.ranges[0].id as u32, self.next_gen()?);
        let (level, tier) = (SIFT_MAX_PART_LEVEL, SIFT_TIER_COLD_L2);
        let mut desc = CPartDesc::new_zeroed();
        // SAFETY: the index is open.
        unsafe { sift_r3_bld_part_write_rows_try(self.index, part_id, part_gen, level, tier, &*lent, &mut desc)? };
        self.note_part(&desc);
        self.written.push(desc);
        if self.written.len() == SIFT_PARTLIST_CAP { self.commit_written(false) } else { Ok(()) }
    }

    fn write_epochs(&mut self, rows: Rows) -> Result<(), SiftError> {
        let Some(cut) = EpochCut::of_relation(self.rel) else {
            return self.write_part(rows, 0);
        };
        let first = cut.of_row(&rows, 0);
        if (1..rows.len()).all(|row| cut.of_row(&rows, row) == first) {
            return self.write_part(rows, cut.part_flag(first));
        }
        let split = cut.split(&rows)?;
        drop(rows);
        split.into_iter().try_for_each(|(epoch, rows)| self.write_part(rows, cut.part_flag(epoch)))
    }

    /// Sorts the rows in memory and writes them as a part, or as one for each epoch.
    fn write_run(&mut self) -> Result<(), SiftError> {
        if self.rows.is_empty() {
            return Ok(());
        }
        // SAFETY: the index is open, and what the run allocated is not used again.
        unsafe {
            sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_WRITE);
            sift_r3_bld_gate_write_try()?;
            let mut rows = core::mem::replace(&mut self.rows, renew_rows(&self.rel.spec)?);
            let held = rows.mem_bytes();
            let in_run = PgMcxtGuard::switch(self.run_cx);
            rows.sort()?;
            self.write_epochs(rows)?;
            if !self.ended.is_empty() {
                self.commit_written(true)?;
            }
            drop(in_run);
            let held = held + sift_r3_p1_ctx_mem_allocated(&*self.run_cx);
            pg_mcxt_reset(self.run_cx);
            sift_r3_bs_shred_reset_keys_try(&*self.index)?;
            (crate::host::bindings().crt.sift_mem_release_os)(held);
        }
        Ok(())
    }

    /// Whether the rows fill the memory, or would before the next granule of them is complete.
    fn is_run_full(&self) -> bool {
        let granule = sift_r3_bs_granule_rows() as usize;
        let (rows, bytes) = (self.rows.len(), self.rows.mem_bytes() + self.ended.len() * size_of::<CPendDelRec>());
        self.rows.at_limit(0)
            || bytes >= self.budget
            || rows > 0
                && rows.is_multiple_of(granule)
                && bytes as f64 * (rows + granule) as f64 / rows as f64 > self.budget as f64
    }

    fn flush_stage(&mut self) -> Result<(), SiftError> {
        let Some(stage) = self.stage.as_mut().filter(|_| !self.rows.is_empty()) else {
            return Ok(());
        };
        stage.flush(&self.rows, &self.ended, &self.ranges)?;
        self.ended.clear();
        self.rows.clear();
        // SAFETY: the index is open.
        unsafe { sift_r3_bs_shred_reset_keys_try(&*self.index) }
    }

    /// Reads the cells of a row, and its key.
    pub(super) fn read_row(&mut self, row: ScanRow) -> Result<(u64, RowKey), SiftError> {
        let (mut key, mut tid) = ([0; SIFT_BOUND_BYTES], 0);
        // SAFETY: the scan hands over a live row, and the build has a cell for each column.
        unsafe {
            sift_r3_bld_f2_row_try(
                self.index,
                self.f(),
                self.row_cx,
                row.tid.cast(),
                row.values.cast(),
                row.isnull,
                self.cells.as_mut_ptr(),
                self.elems.as_mut_ptr(),
                key.as_mut_ptr(),
                &mut tid,
            )?;
        }
        Ok((tid, key))
    }

    /// The cells that `read_row` read.
    pub(super) fn cells(&self) -> HostRow<'_> {
        // SAFETY: there is a cell for each column, and what they point to lives until the row context is reset.
        unsafe { HostRow::new(&self.rel.spec, self.cells.as_ptr(), self.elems.as_ptr().cast()) }
    }

    /// Frees what `read_row` allocated.
    pub(super) fn forget_row(&mut self) {
        // SAFETY: the cells read from the row before are not used again.
        unsafe { pg_mcxt_reset(self.row_cx) };
    }

    fn add(&mut self, row: ScanRow, is_alive: bool) -> Result<(), SiftError> {
        let mut del = CPendDelRec { tid: 0, xmax: 0, cmax: 0 };
        let (mut xmin, mut cmin) = (FROZEN_TRANSACTION_ID, 0);
        // SAFETY: the scan hands over a live row.
        unsafe {
            if let Some(unique) = self.unique.as_mut().filter(|_| is_alive) {
                unique.add(row.values.cast(), row.isnull)?;
            }
            if !is_alive {
                let mut held = false;
                sift_r3_bld_read_ended_try(self.heap, row.tid.cast(), &mut xmin, &mut cmin, &mut del, &mut held)?;
                if !held {
                    return Ok(());
                }
            }
        }
        let (tid, key) = self.read_row(row)?;
        if del.xmax != 0 {
            self.ended.push(del)?;
        }
        // SAFETY: as in `cells`, which would borrow all of the build.
        let cells = unsafe { HostRow::new(&self.rel.spec, self.cells.as_ptr(), self.elems.as_ptr().cast()) };
        self.rows.push(RowHead { tid, xmin, cmin, subxid: 0 }, key, &cells)?;
        self.forget_row();
        self.count += 1;
        // SAFETY: the ticker is a counter.
        unsafe { sift_r3_bld_f2_progress_row(ptr::from_mut(&mut self.tick).cast()) };
        match &self.stage {
            Some(stage) if stage.is_full(&self.rows, self.ended.len()) => self.flush_stage(),
            None if self.is_run_full() => {
                self.write_run()?;
                // SAFETY: this only shows the phase.
                unsafe { sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SCAN) };
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Reads the heap, `scan` of it when workers share the scan, and stages or writes its rows. Returns how many there
    /// were.
    ///
    /// # Safety
    /// `info` must be that of the index, `scan` and `sort` null or live.
    pub unsafe fn scan(
        &mut self,
        info: *mut PgIndexInfo,
        mut scan: *mut HostIndexScan,
        is_leader: bool,
        sort: *mut c_void,
    ) -> Result<f64, SiftError> {
        // SAFETY: the caller promises it, and nothing uses the build through `self` while the scan hands it rows.
        let count = unsafe {
            let flags = sift_r3_bld_info_flags(info);
            if is_leader && flags.is_concurrent {
                sift_pg_base::host_result!(sift_r3_f2_concurrent_build_scan(
                    self.heap,
                    self.index,
                    scan,
                    (&raw mut scan).cast()
                ))?;
            }
            if !sort.is_null() || self.needs_unique_sort()? {
                self.unique = KeySort::new(&*self.heap, &*self.index, self.participants, sort)?;
            }
            let (heap, index) = (self.heap, self.index);
            let build = ptr::from_mut(self).cast();
            let count = sift_r3_bld_table_index_scan_try(heap, index, info, is_leader, build, scan)?;
            if let Some(unique) = self.unique.take() {
                unique.finish(!sort.is_null())?;
            }
            sift_r3_bld_f2_progress_rows_flush(ptr::from_mut(&mut self.tick).cast());
            count
        };
        self.flush_stage()?;
        if let Some(stage) = &mut self.stage {
            let held = self.rows.mem_bytes();
            self.rows = renew_rows(&self.rel.spec)?;
            (crate::host::bindings().crt.sift_mem_release_os)(held);
            stage.scan_done()?;
            return Ok(count);
        }
        if self.hand.is_none() {
            show_phase(c"write", 1);
        }
        self.write_run()?;
        match self.hand {
            Some(hand) => self.hand_over(hand),
            None => {
                self.commit_written(false)?;
                (crate::host::bindings().crt.sift_progress_build_unit)();
            }
        }
        Ok(count)
    }
}

pub unsafe extern "C" fn sift_r3_build_cb(
    build: *mut c_void,
    tid: *const CItemPointerData,
    values: *const u64,
    isnull: *const bool,
    is_alive: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `scan` gave its build to the scan that calls this.
    let build = unsafe { &mut *build.cast::<Build>() };
    // SAFETY: the caller hands over a place for the error.
    unsafe { crate::guard::run_ffi(err, || build.add(ScanRow { tid, values, isnull }, is_alive)) }
}

pub unsafe extern "C" fn sift_r3_build_sample_row(
    sample: *mut c_void,
    tid: *const CItemPointerData,
    values: *const u64,
    isnull: *const bool,
    range: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the build gave its sample to the scan that calls this.
    let sample = unsafe { &mut *sample.cast::<BuildSample<'_>>() };
    // SAFETY: the caller hands over a place for the error.
    unsafe { crate::guard::run_ffi(err, || sample.add(ScanRow { tid, values, isnull }, range as usize)) }
}

#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_build_core_build_run: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_r3_build_cb as *const (), sift_r3_build_sample_row as *const ()]);
