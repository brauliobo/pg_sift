//! Canonical Rust interface & RAII `Drop` guards for `src/host_pg/f2_pg_prims.c`.

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_core_ffi::part_lock::sift_part_lock_release;

pub use crate::f2::storage::abi::consts::PG_EXCLUSIVE_LOCK;
pub use crate::f2::storage::abi::consts::SIFT_PART_CHANGE;

pub use crate::r3_f2_gp_ffi::del_ops_ffi::pg_hooks::sift_r3_del_manifest_find_entry_try;
pub use crate::r3_f2_gp_ffi::l0_ffi::pg_l0::{
    sift_r3_l0_pace_pay_try, sift_r3_l0_part_lock_acquire_try,
};

unsafe extern "C" {
    pub fn sift_f2_pg_mf_read_parts_try(
        rel: *mut c_void,
        e: *const CSiftPartitionEntry,
        out: *mut *mut CPartDesc,
        np_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_mf_read_range_try(
        rel: *mut c_void,
        lo: *const u8,
        hi: *const u8,
        out: *mut CSiftManifestRead,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_mf_commit_update_try(
        rel: *mut c_void,
        part_id: u64,
        key_lo: *const u8,
        update: *const CPartDesc,
        expect: *const CPartDesc,
        nupdate: c_int,
        release: *const CExtent,
        nrelease: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_horizon_vac_begin_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2_pg_vac_delay_point_try(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_f2_pg_meta_manifest_version_try(
        rel: *mut c_void,
        ver_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_maint_step_budget_spent() -> bool;

}

#[inline]
pub unsafe fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    (unsafe {
        crate::f2::storage::compact::exec_core::vac_pg_leaves::sift_f2_pg_check_interrupts_try(err)
    }) as SiftStatus
}

/// RAII guard for `sift_horizon_vacuum_read_begin` / `sift_horizon_vacuum_read_end`.
#[derive(Debug)]
pub struct VacReadGuard {
    rel: *mut c_void,
}

impl VacReadGuard {
    /// Begins a vacuum read horizon on `rel` (released automatically on `Drop`).
    ///
    /// # Safety
    /// `rel` must be a valid open PostgreSQL `Relation`.
    pub unsafe fn begin(rel: *mut c_void) -> Result<Self, SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2_pg_horizon_vac_begin_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2_pg_horizon_vac_begin_try(rel, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(Self { rel })
    }
}

impl Drop for VacReadGuard {
    fn drop(&mut self) {
        // SAFETY: `sift_horizon_vacuum_read_end` is non-throwing Rust.
        unsafe { sift_horizon_vacuum_read_end(self.rel) };
    }
}

/// RAII guard for an exclusive `SIFT_PART_CHANGE` partition lock.
#[derive(Debug)]
pub struct PartChangeLockGuard {
    rel: *mut c_void,
    part_id: u64,
}

impl PartChangeLockGuard {
    /// Acquires `SIFT_PART_CHANGE` exclusive lock on `(rel, part_id)`.
    ///
    /// # Safety
    /// `rel` must be a valid open PostgreSQL `Relation`.
    pub unsafe fn acquire(rel: *mut c_void, part_id: u64) -> Result<Self, SiftError> {
        let mut got = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_r3_l0_part_lock_acquire_try` maps `0 -> SIFT_PART_CHANGE` under `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_r3_l0_part_lock_acquire_try(rel, part_id, 0, false, &mut got, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(Self { rel, part_id })
    }
}

impl Drop for PartChangeLockGuard {
    fn drop(&mut self) {
        // SAFETY: `sift_part_lock_release` is non-throwing Rust.
        unsafe {
            sift_part_lock_release(
                self.rel,
                self.part_id as u32,
                SIFT_PART_CHANGE,
                PG_EXCLUSIVE_LOCK,
            );
        }
    }
}

/// Reads all part descriptors of manifest partition entry `e`.
///
/// # Safety
/// `rel` and `e` must be valid.
pub unsafe fn mf_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
) -> Result<(*mut CPartDesc, c_int), SiftError> {
    let mut out = ptr::null_mut();
    let mut np: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2_pg_mf_read_parts_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2_pg_mf_read_parts_try(rel, e, &mut out, &mut np, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((out, np))
}

/// Reads manifest range `[lo, hi)` (null pointers mean full range).
///
/// # Safety
/// `rel` must be valid.
pub unsafe fn mf_read_range(
    rel: *mut c_void,
    lo: *const u8,
    hi: *const u8,
) -> Result<CSiftManifestRead, SiftError> {
    // SAFETY: `CSiftManifestRead` is POD.
    let mut out: CSiftManifestRead = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2_pg_mf_read_range_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2_pg_mf_read_range_try(rel, lo, hi, &mut out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(out)
}

/// Looks up one manifest entry by `(part_id, key_lo)`.
///
/// # Safety
/// `rel` and `key_lo` must be valid.
pub unsafe fn mf_find_entry(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    // SAFETY: `CSiftPartitionEntry` is POD.
    let mut entry: CSiftPartitionEntry = unsafe { zeroed() };
    let mut found = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_del_manifest_find_entry_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_del_manifest_find_entry_try(
            rel,
            part_id,
            key_lo,
            (&raw mut entry).cast(),
            &mut found,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(found.then_some(entry))
}

/// Invokes `sift_vacuum_delay_point()` under `SIFT_HOST_TRY`.
pub fn vac_delay_point() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2_pg_vac_delay_point_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2_pg_vac_delay_point_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// Invokes `sift_f2_pace_pay()` under `SIFT_HOST_TRY`.
pub fn pace_pay() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_l0_pace_pay_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_l0_pace_pay_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// Reads current manifest version from metapage under `SIFT_HOST_TRY`.
///
/// # Safety
/// `rel` must be valid.
pub unsafe fn meta_manifest_version(rel: *mut c_void) -> Result<u64, SiftError> {
    let mut ver = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2_pg_meta_manifest_version_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2_pg_meta_manifest_version_try(rel, &mut ver, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(ver)
}
