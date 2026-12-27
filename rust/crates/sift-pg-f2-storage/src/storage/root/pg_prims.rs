use crate::f2::storage::abi::base::{CExtent, CPartDesc};
pub use crate::f2::storage::abi::consts::{PG_EXCLUSIVE_LOCK, SIFT_PART_CHANGE};
use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartitionEntry};
use crate::f2::storage::common::err_from_buf;
pub use crate::f2::storage::l0::del::pg_hooks::sift_r3_del_manifest_find_entry_try;
pub use crate::f2::storage::l0::ops::pg::l0::{
    sift_r3_l0_pace_pay_try, sift_r3_l0_part_lock_acquire_try,
};
use crate::host::{sift_horizon_vacuum_read_end, sift_part_lock_release};
use core::ffi::c_int;
use core::mem::zeroed;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    pub fn sift_f2_pg_mf_read_parts_try(
        rel: *mut HostRel,
        e: *const CSiftPartitionEntry,
        out: *mut *mut CPartDesc,
        np_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_mf_read_range_try(
        rel: *mut HostRel,
        lo: *const u8,
        hi: *const u8,
        out: *mut CSiftManifestRead,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_mf_commit_update_try(
        rel: *mut HostRel,
        part_id: u64,
        key_lo: *const u8,
        update: *const CPartDesc,
        expect: *const CPartDesc,
        nupdate: c_int,
        release: *const CExtent,
        nrelease: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_meta_manifest_version_try(
        rel: *mut HostRel,
        ver_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2_pg_maint_step_budget_spent() -> bool;
}
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::sift_f2_pg_horizon_vac_begin_try;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::sift_f2_pg_vac_delay_point_try;
#[inline]
pub unsafe fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    (unsafe {
        crate::f2::storage::compact::runner::vac::pg_leaves::sift_f2_pg_check_interrupts_try(err)
    }) as SiftStatus
}
#[derive(Debug)]
pub struct VacReadGuard {
    rel: *mut HostRel,
}
impl VacReadGuard {
    pub unsafe fn begin(rel: *mut HostRel) -> Result<Self, SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe { sift_f2_pg_horizon_vac_begin_try(rel, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(Self { rel })
    }
}
impl Drop for VacReadGuard {
    fn drop(&mut self) {
        unsafe { sift_horizon_vacuum_read_end(self.rel) };
    }
}
#[derive(Debug)]
pub struct PartChangeLockGuard {
    rel: *mut HostRel,
    part_id: u64,
}
impl PartChangeLockGuard {
    pub unsafe fn acquire(rel: *mut HostRel, part_id: u64) -> Result<Self, SiftError> {
        let mut got = false;
        let mut eb = SiftErrBuf::zeroed();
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
pub unsafe fn mf_read_parts(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
) -> Result<(*mut CPartDesc, c_int), SiftError> {
    let mut out = ptr::null_mut();
    let mut np: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2_pg_mf_read_parts_try(rel, e, &mut out, &mut np, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((out, np))
}
pub unsafe fn mf_read_range(
    rel: *mut HostRel,
    lo: *const u8,
    hi: *const u8,
) -> Result<CSiftManifestRead, SiftError> {
    unsafe {
        let mut out: CSiftManifestRead = zeroed();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_f2_pg_mf_read_range_try(rel, lo, hi, &mut out, &mut eb);
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }
}
pub unsafe fn mf_find_entry(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    unsafe {
        let mut entry: CSiftPartitionEntry = zeroed();
        let mut found = false;
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_r3_del_manifest_find_entry_try(
            rel,
            part_id,
            key_lo,
            (&raw mut entry).cast(),
            &mut found,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(found.then_some(entry))
    }
}
pub fn vac_delay_point() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2_pg_vac_delay_point_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}
pub fn pace_pay() -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_r3_l0_pace_pay_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}
pub unsafe fn meta_manifest_version(rel: *mut HostRel) -> Result<u64, SiftError> {
    let mut ver = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2_pg_meta_manifest_version_try(rel, &mut ver, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(ver)
}
