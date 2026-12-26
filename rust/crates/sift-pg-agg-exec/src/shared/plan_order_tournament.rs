//! C-ABI data shared by aggregate execution and `sift-ffi` (plan order tournament).

use core::mem::size_of;
use core::ops::Deref;
use core::ops::DerefMut;
use core::ptr;
use sift_abi::HostBufFile;
use sift_host::SiftError;
use sift_pg_base::c_host::sift_host_buffile_close;
use sift_pg_base::c_host::sift_host_buffile_create_temp;
use sift_pg_base::c_host::sift_host_buffile_write;
use sift_planner::tourn_sched::SiftTopNSchedTok;
use sift_planner::tourn_sched::SiftTopNWinRow;
use sift_planner::tourn_sched::SiftTournSpec;
use sift_planner::tourn_sched::TournamentCore;

/// Rust backing state for opaque `SiftTournament`, pairing pure `TournamentCore`
/// with the optional PostgreSQL `HostBufFile` tie-spill handle.
#[derive(Debug)]
pub struct SiftRsTournament {
    pub core: TournamentCore,
    pub tie_spill: *mut HostBufFile,
    pub tie_spilled: u64,
    pub result_at: u64,
}

impl Deref for SiftRsTournament {
    type Target = TournamentCore;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl DerefMut for SiftRsTournament {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

impl Drop for SiftRsTournament {
    fn drop(&mut self) {
        if !self.tie_spill.is_null() {
            // SAFETY: `self.tie_spill` was created via `sift_host_buffile_create_temp`.
            unsafe { sift_host_buffile_close(self.tie_spill) };
            self.tie_spill = ptr::null_mut();
        }
    }
}

impl SiftRsTournament {
    pub fn new(spec: SiftTournSpec, k: u64, max_tie_rows: u64) -> Self {
        Self {
            core: sift_planner::tourn_sched::TournamentCore::new(spec, k, max_tie_rows),
            tie_spill: ptr::null_mut(),
            tie_spilled: 0,
            result_at: 0,
        }
    }

    pub fn sched_add(&mut self, tok: SiftTopNSchedTok) -> Result<(), SiftError> {
        if self.core.sched_add(tok) {
            Ok(())
        } else {
            Err(sift_host::SiftError::Invariant {
                msg: "Top-N frontier exceeded its token limit".to_owned(),
            })
        }
    }

    pub fn spill_tie_row(&mut self, row: SiftTopNWinRow) -> Result<(), SiftError> {
        if self.tie_spill.is_null() {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let mut f = ptr::null_mut();
            // SAFETY: `sift_host_buffile_create_temp` runs inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut f, &mut eb) };
            if !st.is_ok() {
                return Err(sift_host::SiftError::from_err_buf(st, &eb));
            }
            self.tie_spill = f;
        }
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        // SAFETY: `row` is a plain `#[repr(C)]` struct valid for `size_of::<SiftTopNWinRow>()` bytes.
        let bytes = unsafe {
            core::slice::from_raw_parts((&raw const row).cast::<u8>(), size_of::<SiftTopNWinRow>())
        };
        // SAFETY: `self.tie_spill` is valid; callback uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_host_buffile_write(self.tie_spill, bytes.as_ptr(), bytes.len(), &mut eb)
        };
        if !st.is_ok() {
            return Err(sift_host::SiftError::from_err_buf(st, &eb));
        }
        self.tie_spilled += 1;
        Ok(())
    }

    pub fn reset_tie_spill(&mut self) {
        self.tie_spilled = 0;
        if !self.tie_spill.is_null() {
            // SAFETY: `self.tie_spill` is a valid `HostBufFile`.
            unsafe { sift_host_buffile_close(self.tie_spill) };
            self.tie_spill = ptr::null_mut();
        }
    }

    pub fn offer(&mut self, row: SiftTopNWinRow) -> Result<(bool, Option<u64>), SiftError> {
        let (acc, pub_th, eff) = self.core.offer(row);
        match eff {
            sift_planner::tourn_sched::TieEffect::None => {}
            sift_planner::tourn_sched::TieEffect::Spill(r) => self.spill_tie_row(r)?,
            sift_planner::tourn_sched::TieEffect::ResetSpill => self.reset_tie_spill(),
        }
        Ok((acc, pub_th))
    }
}
