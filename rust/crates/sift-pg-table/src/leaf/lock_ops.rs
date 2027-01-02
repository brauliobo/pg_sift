use crate::common::CSiftTouched;
use core::ffi::c_int;
use core::mem::{size_of, size_of_val};
use core::ptr::NonNull;
use sift_abi::{HostBufFile, HostRel, PgDsaArea};
use sift_host::SiftError;

/// A temporary file of the row lock spill. The spill keeps it until `close` or `lock_spill_reset_host`.
#[derive(Copy, Clone, Debug)]
#[repr(transparent)]
pub struct LockSpillFile(NonNull<HostBufFile>);
impl LockSpillFile {
    pub fn create(rows: &[CSiftTouched]) -> Result<Self, SiftError> {
        let file = crate::f2::pg::spill_create(rows.as_ptr().cast(), size_of_val(rows) as u64)?;
        NonNull::new(file).map(Self).ok_or_else(|| SiftError::invariant("no spill file"))
    }

    /// Writes after the rows of the file in `slot`, which is created first if there is none.
    pub fn append(slot: &mut Option<Self>, rows: &[CSiftTouched]) -> Result<(), SiftError> {
        crate::f2::pg::spill_append(core::ptr::from_mut(slot).cast(), rows.as_ptr().cast(), size_of_val(rows) as u64)
    }

    pub fn rewind(self, aborting: bool) -> Result<bool, SiftError> {
        crate::f2::pg::spill_rewind(self.0.as_ptr(), aborting)
    }

    /// The number of whole rows read.
    pub fn read(self, rows: &mut [CSiftTouched], aborting: bool) -> Result<usize, SiftError> {
        let n =
            crate::f2::pg::spill_read(self.0.as_ptr(), rows.as_mut_ptr().cast(), size_of_val(rows) as u64, aborting)?;
        Ok(n as usize / size_of::<CSiftTouched>())
    }

    pub fn close(self) {
        sift_pg_base::kept::keep_err(crate::f2::pg::spill_close(self.0.as_ptr()));
    }
}

#[inline]
pub fn lock_spill_reset_host() {
    let _ = crate::f2::pg::spill_reset();
}

#[inline]
pub fn lock_cur_fxid() -> Result<u64, SiftError> {
    crate::f2::pg::cur_fxid()
}

#[inline]
pub fn lock_cur_xid() -> Result<u32, SiftError> {
    lock_cur_fxid().map(|u| u as u32)
}

#[inline]
pub fn lock_top_xid() -> Result<u64, SiftError> {
    crate::f2::pg::top_fxid()
}

fn lock_top_fxid_res(res: Result<u64, SiftError>) -> Result<u64, SiftError> {
    res
}
fn lock_xact_xmin_res(res: Result<u32, SiftError>) -> Result<u32, SiftError> {
    res
}
fn lock_in_recovery_res(res: Result<bool, SiftError>) -> Result<bool, SiftError> {
    res
}

#[inline]
pub fn lock_top_fxid_if_assigned() -> Result<u64, SiftError> {
    lock_top_fxid_res(crate::f2::pg::top_fxid_if_assigned())
}

#[inline]
pub fn lock_xact_xmin() -> Result<u32, SiftError> {
    lock_xact_xmin_res(crate::f2::pg::xact_xmin())
}

#[inline]
pub fn lock_in_recovery() -> Result<bool, SiftError> {
    lock_in_recovery_res(crate::f2::pg::isolation_xact_snap())
}

#[test]
fn lock_ops_xid_and_isolation_errors_are_propagated() {
    assert!(lock_top_fxid_res(Err(SiftError::canceled())).is_err());
    assert!(lock_xact_xmin_res(Err(SiftError::canceled())).is_err());
    assert!(lock_in_recovery_res(Err(SiftError::canceled())).is_err());
}

#[inline]
pub fn lock_latest_snap<'a>() -> Result<Option<&'a sift_abi::HostSnap>, SiftError> {
    Ok(unsafe { crate::f2::pg::latest_snap()?.as_ref() })
}

#[inline]
pub fn lock_2pc_acquire(dbid: u32, relid: u32, tid: u64, lockmode: c_int, first: bool) -> Result<(), SiftError> {
    crate::f2::pg::lock_2pc_acquire(dbid, relid, tid, lockmode, first)
}

#[inline]
pub fn lock_2pc_present_host(dbid: u32, relid: u32) -> bool {
    crate::f2::pg::lock_2pc_present(dbid, relid).unwrap_or(false)
}

#[inline]
pub fn lock_2pc_probe_host(
    dbid: u32,
    relid: u32,
    tid: u64,
    lm: c_int,
    tmfd: &mut crate::leaf::lock::TM_FailureData,
) -> Result<bool, SiftError> {
    crate::f2::pg::lock_2pc_probe(dbid, relid, tid, lm, core::ptr::from_mut(tmfd).cast())
}

#[inline]
pub fn lock_page_acquire(db: u32, rel: u32, blk: u32, mode: c_int, dontwait: bool) -> Result<bool, SiftError> {
    crate::f2::pg::lock_page_acquire(db, rel, blk, mode, dontwait, false)
}
/// Waits for the lock and keeps it to the end of the top transaction, whichever subtransaction asks for it.
pub fn lock_page_acquire_top(db: u32, rel: u32, blk: u32, mode: c_int) -> Result<(), SiftError> {
    crate::f2::pg::lock_page_acquire(db, rel, blk, mode, false, true)?;
    Ok(())
}

#[inline]
pub fn lock_page_release(db: u32, rel: u32, blk: u32, mode: c_int) {
    let _ = crate::f2::pg::lock_page_release(db, rel, blk, mode);
}

#[inline]
pub fn lock_mx_read(mx: u32, members: &mut crate::common::CSiftMxMembers) -> Result<(), SiftError> {
    members.n = crate::f2::pg::mx_read(mx, core::ptr::from_mut(&mut members.members).cast())?;
    Ok(())
}

#[inline]
pub fn lock_mx_grow(base: u32, first: u32, first_st: u32, st: u32) -> Result<u32, SiftError> {
    crate::f2::pg::mx_grow(base, first, first_st, st)
}

#[inline]
pub fn lock_xact_wait(xid: u32) -> Result<(), SiftError> {
    crate::f2::pg::xact_wait(xid)
}

#[inline]
pub fn lock_xact_wait_tuple(rel: &HostRel, xmax: u32, tid: u64) -> Result<(), SiftError> {
    crate::f2::pg::xact_wait_tuple(rel.as_ptr(), xmax, tid)
}

pub use crate::f2::pg::RowlockGucs;

#[inline]
pub fn lock_rowlock_gucs() -> RowlockGucs {
    crate::f2::pg::rowlock_gucs().unwrap_or_default()
}

#[inline]
pub fn lock_ovf_dsa_area(
    handle: &core::sync::atomic::AtomicU32,
    tranche: c_int,
    init: bool,
    create: bool,
) -> Option<&'static PgDsaArea> {
    crate::f2::pg::ovf_dsa_area(core::ptr::from_ref(handle).cast_mut().cast(), tranche, init, create)
        .ok()
        .and_then(|p| unsafe { p.as_ref() })
}
