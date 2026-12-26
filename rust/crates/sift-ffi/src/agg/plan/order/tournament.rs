//! Thin C-ABI FFI wrapper for zone-pruned Top-N tournament (`src/agg/topn/tourn.h`),
//! backed by `#![forbid(unsafe_code)]` `sift_planner::tourn_sched::TournamentCore`.

use core::mem::size_of;
use core::ops::{Deref, DerefMut};
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, SiftErrBuf};
use sift_host::SiftError;
pub use sift_planner::tourn_sched::{
    MAX_ALLOC_SIZE, SIFT_TOPN_FRONTIER, STOK_GRANULE, STOK_KEY_FRONTIER, STOK_PART, STOK_PARTITION,
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournKey, SiftTournSpec, SiftTournStats,
    TieEffect, TournamentCore, Verdict, best_of, row_cmp, tournament_bytes,
};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_write,
};

pub(crate) use crate::abi::consts::SEEK_SET;

/// Action code returned by `sift_rs_tourn_pop_step` to the C trampoline.
pub const TOURN_STEP_STOP: i32 = 0;
pub const TOURN_STEP_SKIP: i32 = 1;
pub const TOURN_STEP_EXPAND: i32 = 2;
pub const TOURN_STEP_FRONTIER_SCAN: i32 = 3;
pub const TOURN_STEP_SCAN: i32 = 4;

/// Rust backing state for opaque `SiftTournament`, pairing pure `TournamentCore`
/// with the optional PostgreSQL `HostBufFile` tie-spill handle.
#[derive(Debug)]
pub struct SiftRsTournament {
    pub(crate) core: TournamentCore,
    pub(crate) tie_spill: *mut HostBufFile,
    pub(crate) tie_spilled: u64,
    pub(crate) result_at: u64,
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
    pub(crate) fn new(spec: SiftTournSpec, k: u64, max_tie_rows: u64) -> Self {
        Self {
            core: TournamentCore::new(spec, k, max_tie_rows),
            tie_spill: ptr::null_mut(),
            tie_spilled: 0,
            result_at: 0,
        }
    }

    pub(crate) fn sched_add(&mut self, tok: SiftTopNSchedTok) -> Result<(), SiftError> {
        if self.core.sched_add(tok) {
            Ok(())
        } else {
            Err(SiftError::Invariant {
                msg: "Top-N frontier exceeded its token limit".to_owned(),
            })
        }
    }

    fn spill_tie_row(&mut self, row: SiftTopNWinRow) -> Result<(), SiftError> {
        if self.tie_spill.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let mut f = ptr::null_mut();
            // SAFETY: `sift_host_buffile_create_temp` runs inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut f, &mut eb) };
            if !st.is_ok() {
                return Err(SiftError::from_err_buf(st, &eb));
            }
            self.tie_spill = f;
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `row` is a plain `#[repr(C)]` struct valid for `size_of::<SiftTopNWinRow>()` bytes.
        let bytes = unsafe {
            slice::from_raw_parts((&raw const row).cast::<u8>(), size_of::<SiftTopNWinRow>())
        };
        // SAFETY: `self.tie_spill` is valid; callback uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_host_buffile_write(self.tie_spill, bytes.as_ptr(), bytes.len(), &mut eb)
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        self.tie_spilled += 1;
        Ok(())
    }

    fn reset_tie_spill(&mut self) {
        self.tie_spilled = 0;
        if !self.tie_spill.is_null() {
            // SAFETY: `self.tie_spill` is a valid `HostBufFile`.
            unsafe { sift_host_buffile_close(self.tie_spill) };
            self.tie_spill = ptr::null_mut();
        }
    }

    pub(crate) fn offer(&mut self, row: SiftTopNWinRow) -> Result<(bool, Option<u64>), SiftError> {
        let (acc, pub_th, eff) = self.core.offer(row);
        match eff {
            TieEffect::None => {}
            TieEffect::Spill(r) => self.spill_tie_row(r)?,
            TieEffect::ResetSpill => self.reset_tie_spill(),
        }
        Ok((acc, pub_th))
    }
}
