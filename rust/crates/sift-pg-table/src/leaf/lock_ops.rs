use crate::common::CSiftTouched;
use crate::leaf::{CSiftF2PgIo, sift_f2_pg_lock_op_try};
use core::ffi::c_int;
use core::mem::{size_of, size_of_val};
use core::ptr::NonNull;
use sift_abi::{HostBufFile, HostRel, PgDsaArea};
use sift_host::SiftError;
use sift_pg_base::host_result;

#[inline]
fn raw_lock_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_lock_op_try(op, io)) }
}

/* ---- Spill Buffile ops (1..6) ---- */

/// A temporary file of the row lock spill. The spill keeps it until `close` or `lock_spill_reset_host`.
#[derive(Copy, Clone, Debug)]
#[repr(transparent)]
pub struct LockSpillFile(NonNull<HostBufFile>);
impl LockSpillFile {
    pub fn create(rows: &[CSiftTouched]) -> Result<Self, SiftError> {
        let mut io = CSiftF2PgIo { cp0: rows.as_ptr().cast(), u0: size_of_val(rows) as u64, ..Default::default() };
        raw_lock_op(1, &mut io)?;
        NonNull::new(io.p1.cast()).map(Self).ok_or_else(|| SiftError::invariant("no spill file"))
    }

    /// Writes after the rows of the file in `slot`, which is created first if there is none.
    pub fn append(slot: &mut Option<Self>, rows: &[CSiftTouched]) -> Result<(), SiftError> {
        let (p1, cp0) = (core::ptr::from_mut(slot).cast(), rows.as_ptr().cast());
        raw_lock_op(2, &mut CSiftF2PgIo { p1, cp0, u0: size_of_val(rows) as u64, ..Default::default() })
    }

    pub fn rewind(self, aborting: bool) -> Result<bool, SiftError> {
        let mut io = CSiftF2PgIo { p1: self.0.as_ptr().cast(), b0: aborting, b1: true, ..Default::default() };
        raw_lock_op(3, &mut io)?;
        Ok(io.b1)
    }

    /// The number of whole rows read.
    pub fn read(self, rows: &mut [CSiftTouched], aborting: bool) -> Result<usize, SiftError> {
        let (p1, p2) = (self.0.as_ptr().cast(), rows.as_mut_ptr().cast());
        let mut io = CSiftF2PgIo { p1, p2, u0: size_of_val(rows) as u64, b0: aborting, ..Default::default() };
        raw_lock_op(4, &mut io)?;
        Ok(io.u1 as usize / size_of::<CSiftTouched>())
    }

    pub fn close(self) {
        let _ = raw_lock_op(5, &mut CSiftF2PgIo { p1: self.0.as_ptr().cast(), ..Default::default() });
    }
}

#[inline]
pub fn lock_spill_reset_host() {
    let _ = raw_lock_op(6, &mut CSiftF2PgIo::default());
}

/* ---- Transaction / XID / Snapshot queries (op 8) ---- */

#[inline]
pub fn lock_cur_fxid() -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo { a: 0, ..Default::default() };
    raw_lock_op(8, &mut io)?;
    Ok(io.u0)
}

#[inline]
pub fn lock_cur_xid() -> Result<u32, SiftError> {
    lock_cur_fxid().map(|u| u as u32)
}

#[inline]
pub fn lock_top_xid() -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo { a: 1, ..Default::default() };
    raw_lock_op(8, &mut io)?;
    Ok(io.u0)
}

#[inline]
pub fn lock_top_fxid_if_assigned() -> u64 {
    let mut io = CSiftF2PgIo { a: 2, ..Default::default() };
    let _ = raw_lock_op(8, &mut io);
    io.u0
}

#[inline]
pub fn lock_xact_xmin() -> u32 {
    let mut io = CSiftF2PgIo { a: 3, ..Default::default() };
    let _ = raw_lock_op(8, &mut io);
    io.b
}

#[inline]
pub fn lock_in_recovery() -> bool {
    let mut io = CSiftF2PgIo { a: 4, ..Default::default() };
    raw_lock_op(8, &mut io).is_ok() && io.b0
}

#[inline]
pub unsafe fn lock_latest_snap<'a>() -> Result<Option<&'a sift_abi::HostSnap>, SiftError> {
    let mut io = CSiftF2PgIo { a: 5, ..Default::default() };
    raw_lock_op(8, &mut io)?;
    Ok(unsafe { io.p1.cast::<sift_abi::HostSnap>().as_ref() })
}

/* ---- 2PC & Page locks (op 9) ---- */

#[inline]
pub fn lock_2pc_acquire(dbid: u32, relid: u32, tid: u64, lockmode: c_int, first: bool) -> Result<(), SiftError> {
    raw_lock_op(
        9,
        &mut CSiftF2PgIo { a: 0, b: dbid, c: relid, u0: tid, i0: i64::from(lockmode), b0: first, ..Default::default() },
    )
}

#[inline]
pub fn lock_2pc_present_host(dbid: u32, relid: u32) -> bool {
    let mut io = CSiftF2PgIo { a: 1, b: dbid, c: relid, ..Default::default() };
    let _ = raw_lock_op(9, &mut io);
    io.b0
}

#[inline]
pub fn lock_2pc_probe_host(
    dbid: u32,
    relid: u32,
    tid: u64,
    lm: c_int,
    tmfd: &mut crate::leaf::lock::CTmFailureData,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: dbid,
        c: relid,
        u0: tid,
        i0: i64::from(lm),
        p1: core::ptr::from_mut(tmfd).cast(),
        ..Default::default()
    };
    raw_lock_op(9, &mut io)?;
    Ok(io.u1 != 0)
}

#[inline]
pub fn lock_page_acquire(db: u32, rel: u32, blk: u32, mode: c_int, dontwait: bool) -> Result<bool, SiftError> {
    page_acquire(CSiftF2PgIo {
        b: db,
        c: rel,
        u0: u64::from(blk),
        i0: i64::from(mode),
        b0: dontwait,
        ..Default::default()
    })
}
/// Waits for the lock and keeps it to the end of the top transaction, whichever subtransaction asks for it.
pub fn lock_page_acquire_top(db: u32, rel: u32, blk: u32, mode: c_int) -> Result<(), SiftError> {
    page_acquire(CSiftF2PgIo {
        b: db,
        c: rel,
        u0: u64::from(blk),
        i0: i64::from(mode),
        b2: true,
        ..Default::default()
    })?;
    Ok(())
}
fn page_acquire(io: CSiftF2PgIo) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 3, ..io };
    raw_lock_op(9, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub fn lock_page_release(db: u32, rel: u32, blk: u32, mode: c_int) {
    let _ = raw_lock_op(
        9,
        &mut CSiftF2PgIo { a: 4, b: db, c: rel, u0: u64::from(blk), i0: i64::from(mode), ..Default::default() },
    );
}

/* ---- MultiXact ops (op 10) ---- */

#[inline]
pub fn lock_mx_read(mx: u32, members: &mut crate::common::CSiftMxMembers) -> Result<(), SiftError> {
    let mut io =
        CSiftF2PgIo { a: 0, b: mx, p1: core::ptr::from_mut(&mut members.members).cast(), ..Default::default() };
    raw_lock_op(10, &mut io)?;
    members.n = io.i0 as c_int;
    Ok(())
}

#[inline]
pub fn lock_mx_grow(base: u32, first: u32, first_st: u32, st: u32) -> Result<u32, SiftError> {
    let mut io =
        CSiftF2PgIo { a: 2, b: base, c: first, u0: (u64::from(first_st) << 32) | u64::from(st), ..Default::default() };
    raw_lock_op(10, &mut io)?;
    Ok(io.u1 as u32)
}

/* ---- Xact wait / GUC / DSA ops (ops 11, 12, 14) ---- */

#[inline]
pub fn lock_xact_wait(xid: u32) -> Result<(), SiftError> {
    raw_lock_op(11, &mut CSiftF2PgIo { a: xid, b0: false, ..Default::default() })
}

#[inline]
pub fn lock_xact_wait_tuple(rel: &HostRel, xmax: u32, tid: u64) -> Result<(), SiftError> {
    raw_lock_op(11, &mut CSiftF2PgIo { a: xmax, p0: rel.as_ptr().cast(), u0: tid, b0: true, ..Default::default() })
}

#[inline]
pub fn lock_rowlock_gucs() -> CSiftF2PgIo {
    let mut io = CSiftF2PgIo { a: 14, ..Default::default() };
    let _ = raw_lock_op(12, &mut io);
    io
}

#[inline]
pub fn lock_ovf_dsa_area(
    handle: &core::sync::atomic::AtomicU32,
    tranche: c_int,
    init: bool,
    create: bool,
) -> Option<&'static PgDsaArea> {
    let p1 = core::ptr::from_ref(handle).cast_mut().cast();
    let mut io = CSiftF2PgIo { p1, a: tranche as u32, b0: init, b1: create, ..Default::default() };
    let _ = raw_lock_op(14, &mut io);
    unsafe { io.p2.cast::<PgDsaArea>().as_ref() }
}
