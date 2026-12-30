use crate::leaf::{CSiftF2PgIo, sift_f2_pg_lock_op_try};
use core::ffi::c_int;
use sift_abi::{HostBufFile, HostRel, PgDsaArea};
use sift_host::SiftError;
use sift_pg_base::host_result;

#[inline]
fn raw_lock_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_lock_op_try(op, io)) }
}

/* ---- Spill Buffile ops (1..6) ---- */

#[inline]
pub fn lock_spill_create_write(src: *const u8, bytes: u64) -> Result<*mut HostBufFile, SiftError> {
    let mut io = CSiftF2PgIo {
        cp0: src.cast(),
        u0: bytes,
        ..Default::default()
    };
    raw_lock_op(1, &mut io)?;
    Ok(io.p1.cast())
}

#[inline]
pub fn lock_spill_append(
    bf_slot: &mut *mut HostBufFile,
    src: *const u8,
    bytes: u64,
) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo {
        p1: core::ptr::from_mut(bf_slot).cast(),
        cp0: src.cast(),
        u0: bytes,
        ..Default::default()
    };
    raw_lock_op(2, &mut io)
}

#[inline]
pub fn lock_spill_rewind(file: *mut HostBufFile, aborting: bool) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        p1: file.cast(),
        b0: aborting,
        b1: true,
        ..Default::default()
    };
    raw_lock_op(3, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub fn lock_spill_read(
    file: *mut HostBufFile,
    dst: *mut u8,
    bytes: u64,
    aborting: bool,
) -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo {
        p1: file.cast(),
        p2: dst.cast(),
        u0: bytes,
        b0: aborting,
        ..Default::default()
    };
    raw_lock_op(4, &mut io)?;
    Ok(io.u1)
}

#[inline]
pub fn lock_spill_close(file: *mut HostBufFile) {
    let _ = raw_lock_op(
        5,
        &mut CSiftF2PgIo {
            p1: file.cast(),
            ..Default::default()
        },
    );
}

#[inline]
pub fn lock_spill_reset_host() {
    let _ = raw_lock_op(6, &mut CSiftF2PgIo::default());
}

/* ---- Transaction / XID / Snapshot queries (op 8) ---- */

#[inline]
pub fn lock_cur_fxid() -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        ..Default::default()
    };
    raw_lock_op(8, &mut io)?;
    Ok(io.u0)
}

#[inline]
pub fn lock_cur_xid() -> Result<u32, SiftError> {
    lock_cur_fxid().map(|u| u as u32)
}

#[inline]
pub fn lock_top_xid() -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 1,
        ..Default::default()
    };
    raw_lock_op(8, &mut io)?;
    Ok(io.u0)
}

#[inline]
pub fn lock_top_fxid_if_assigned() -> u64 {
    let mut io = CSiftF2PgIo {
        a: 2,
        ..Default::default()
    };
    let _ = raw_lock_op(8, &mut io);
    io.u0
}

#[inline]
pub fn lock_xact_xmin() -> u32 {
    let mut io = CSiftF2PgIo {
        a: 3,
        ..Default::default()
    };
    let _ = raw_lock_op(8, &mut io);
    io.b
}

#[inline]
pub fn lock_in_recovery() -> bool {
    let mut io = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    raw_lock_op(8, &mut io).is_ok() && io.b0
}

#[inline]
pub fn lock_latest_snap() -> Result<*mut u8, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 5,
        ..Default::default()
    };
    raw_lock_op(8, &mut io)?;
    Ok(io.p1.cast())
}

/* ---- 2PC & Page locks (op 9) ---- */

#[inline]
pub fn lock_2pc_acquire(
    dbid: u32,
    relid: u32,
    tid: u64,
    lockmode: c_int,
    first: bool,
) -> Result<(), SiftError> {
    raw_lock_op(
        9,
        &mut CSiftF2PgIo {
            a: 0,
            b: dbid,
            c: relid,
            u0: tid,
            i0: i64::from(lockmode),
            b0: first,
            ..Default::default()
        },
    )
}

#[inline]
pub fn lock_2pc_present_host(dbid: u32, relid: u32) -> bool {
    let mut io = CSiftF2PgIo {
        a: 1,
        b: dbid,
        c: relid,
        ..Default::default()
    };
    let _ = raw_lock_op(9, &mut io);
    io.b0
}

#[inline]
pub fn lock_2pc_probe_host(
    dbid: u32,
    relid: u32,
    tid: u64,
    lm: c_int,
    tmfd: *mut u8,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: dbid,
        c: relid,
        u0: tid,
        i0: i64::from(lm),
        p1: tmfd.cast(),
        ..Default::default()
    };
    raw_lock_op(9, &mut io)?;
    Ok(io.u1 != 0)
}

#[inline]
pub fn lock_page_acquire(
    db: u32,
    rel: u32,
    blk: u32,
    mode: c_int,
    dontwait: bool,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 3,
        b: db,
        c: rel,
        u0: u64::from(blk),
        i0: i64::from(mode),
        b0: dontwait,
        ..Default::default()
    };
    raw_lock_op(9, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub fn lock_page_release(db: u32, rel: u32, blk: u32, mode: c_int) {
    let _ = raw_lock_op(
        9,
        &mut CSiftF2PgIo {
            a: 4,
            b: db,
            c: rel,
            u0: u64::from(blk),
            i0: i64::from(mode),
            ..Default::default()
        },
    );
}

/* ---- MultiXact ops (op 10) ---- */

#[inline]
pub fn lock_mx_read(mx: u32, members_out: *mut u8) -> Result<c_int, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        b: mx,
        p1: members_out.cast(),
        ..Default::default()
    };
    raw_lock_op(10, &mut io)?;
    Ok(io.i0 as c_int)
}

#[inline]
pub fn lock_mx_grow(base: u32, first: u32, first_st: u32, st: u32) -> Result<u32, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: base,
        c: first,
        u0: (u64::from(first_st) << 32) | u64::from(st),
        ..Default::default()
    };
    raw_lock_op(10, &mut io)?;
    Ok(io.u1 as u32)
}

/* ---- Xact wait / GUC / DSA ops (ops 11, 12, 14) ---- */

#[inline]
pub fn lock_xact_wait(xid: u32) -> Result<(), SiftError> {
    raw_lock_op(
        11,
        &mut CSiftF2PgIo {
            a: xid,
            b0: false,
            ..Default::default()
        },
    )
}

#[inline]
pub fn lock_xact_wait_tuple(rel: *mut HostRel, xmax: u32, tid: u64) -> Result<(), SiftError> {
    raw_lock_op(
        11,
        &mut CSiftF2PgIo {
            a: xmax,
            p0: rel.cast(),
            u0: tid,
            b0: true,
            ..Default::default()
        },
    )
}

#[inline]
pub fn lock_rowlock_gucs() -> CSiftF2PgIo {
    let mut io = CSiftF2PgIo {
        a: 14,
        ..Default::default()
    };
    let _ = raw_lock_op(12, &mut io);
    io
}

#[inline]
pub fn lock_ovf_dsa_area(tbl: *mut u8, init: bool, create: bool) -> *mut PgDsaArea {
    let mut io = CSiftF2PgIo {
        p1: tbl.cast(),
        b0: init,
        b1: create,
        ..Default::default()
    };
    let _ = raw_lock_op(14, &mut io);
    io.p2.cast()
}
