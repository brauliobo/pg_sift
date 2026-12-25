//! Direct Rust orchestration and C-ABI entrypoints for `SEC_ROW_PACK` reading/checking
//! and Format 2 row state / MVCC / sysattr / latest-TID / index-delete (`table_row_bridge.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::xid::xid_is_normal;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f2::row::{SIFT_ROW_PACK_ROWS, SIFT_ROW_PACK_VER};

use crate::am_table_ffi::table_row_pack::{
    SiftRowPackBlkC, SiftRowPackBlockEntryC, SiftRowPackBlockEntryV2C, SiftRowPackColC,
    SiftRowPackHdrC, SiftRowPackRowC, sift_rs_row_pack_build,
};
use crate::am_table_ffi::table_row_pack_read::{
    sift_rs_row_pack_decode_block, sift_rs_row_pack_holds, sift_rs_row_pack_row,
    sift_rs_row_pack_validate_head,
};
use crate::am_table_ffi::table_row_state::{
    PG_TM_BEING_MODIFIED, PG_TM_DELETED, PG_TM_INVISIBLE, PG_TM_SELF_MODIFIED, PG_TM_UPDATED,
    SiftRowStateC, sift_rs_row_state_judge, sift_rs_row_succ_followable,
    sift_rs_row_sysattr_finalize, sift_rs_row_version_apply,
};
use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::guard::host_try;
use crate::r3_tbl2_ffi::tbl_f2_api_dml_scan::item_ptr_bound_pack;
use crate::r3_tbl2_ffi::tbl_leaf::{
    Q_ROW_SCAN_REL, Q_ROW_SCAN_SNAP, Q_ROW_TMFD_APPLY, tbl_q, tbl_q_ptr, xid_status_flags,
};
use crate::r3_tbl2_ffi::tbl_row_leaf::row_op_impl;
use crate::r3_tbl2_ffi::{rs_out, tbl_pg_val, tbl_pg_void};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub u64_0: u64,
    pub u64_1: u64,
    pub u32_0: u32,
    pub u32_1: u32,
    pub i0: c_int,
    pub i1: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub b3: bool,
}

impl Default for CRowOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            u64_0: 0,
            u64_1: 0,
            u32_0: 0,
            u32_1: 0,
            i0: 0,
            i1: 0,
            b0: false,
            b1: false,
            b2: false,
            b3: false,
        }
    }
}

#[inline]
fn row_op(op: c_int, io: &mut CRowOp) -> Result<(), SiftError> {
    row_op_impl(op, io)
}

/* ---- SEC_ROW_PACK direct exports & orchestration ---- */

/// Direct C-ABI entrypoint `sift_row_pack_build`.
///
/// # Safety
/// `rows` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_pack_build(
    rows: *const c_void,
    granules_len: u64,
    out: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), false, |built, eb| {
            sift_rs_row_pack_build(rows.cast(), granules_len, out, built, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_row_pack_holds`.
///
/// # Safety
/// `b` must be a valid `SiftRowPackBlk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_pack_holds(
    b: *const SiftRowPackBlkC,
    row: u32,
    tid: u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), false, |holds, eb| {
            sift_rs_row_pack_holds(b, row, tid, holds, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_row_pack_row`.
///
/// # Safety
/// `b` must be a valid `SiftRowPackBlk`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_pack_row(
    b: *const SiftRowPackBlkC,
    row: u32,
) -> *mut SiftRowPackRowC {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_row_pack_row(b, row, out, eb)
        })
    }
}

fn read_sec_bytes(
    rel: *mut c_void,
    part: *const c_void,
    se: *const c_void,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    let mut io = CRowOp {
        p0: rel,
        p1: part.cast_mut(),
        p2: se.cast_mut(),
        p3: dst.as_mut_ptr().cast(),
        u64_0: off,
        u64_1: dst.len() as u64,
        ..Default::default()
    };
    row_op(2, &mut io)
}

pub(crate) fn row_pack_read_block_rs(
    rel: *mut c_void,
    part: *const c_void,
    blk: u32,
) -> Result<*mut SiftRowPackBlkC, SiftError> {
    let mut sec_io = CRowOp {
        p0: part.cast_mut(),
        ..Default::default()
    };
    row_op(1, &mut sec_io)?;
    let se = sec_io.p1;
    let sec_len = sec_io.u64_0;
    let ncols = sec_io.i0;
    let hdr_sz = size_of::<SiftRowPackHdrC>();
    if sec_len < hdr_sz as u64 {
        host_try(|eb| {
            // SAFETY: raises standardized corrupt-header error.
            unsafe { sift_rs_row_pack_validate_head(ptr::null(), 0, ncols, sec_len, blk, eb) }
        })?;
    }
    let mut hdr = SiftRowPackHdrC::default();
    let hdr_bytes =
        // SAFETY: `hdr` is `#[repr(C)]` plain data of `hdr_sz` bytes.
        unsafe { core::slice::from_raw_parts_mut((&raw mut hdr).cast::<u8>(), hdr_sz) };
    read_sec_bytes(rel, part, se, 0, hdr_bytes)?;
    let v2 = hdr.version == SIFT_ROW_PACK_VER;
    let meta_len = hdr_sz + (ncols.max(0) as usize) * size_of::<SiftRowPackColC>();
    let head_len = meta_len + if v2 { size_of::<u32>() } else { 0 };
    if sec_len < head_len as u64 {
        host_try(|eb| {
            // SAFETY: raises standardized corrupt-header error.
            unsafe {
                sift_rs_row_pack_validate_head(
                    (&raw const hdr).cast(),
                    hdr_sz,
                    ncols,
                    sec_len,
                    blk,
                    eb,
                )
            }
        })?;
    }
    let mut head = vec![0u8; head_len];
    read_sec_bytes(rel, part, se, 0, &mut head)?;
    host_try(|eb| {
        // SAFETY: validates header + column table + CRC.
        unsafe {
            sift_rs_row_pack_validate_head(head.as_ptr(), head.len(), ncols, sec_len, blk, eb)
        }
    })?;
    let mut ev2 = SiftRowPackBlockEntryV2C::default();
    if v2 {
        let esz = size_of::<SiftRowPackBlockEntryV2C>();
        let eb_slice =
            // SAFETY: `ev2` is `#[repr(C)]` plain data.
            unsafe { core::slice::from_raw_parts_mut((&raw mut ev2).cast::<u8>(), esz) };
        read_sec_bytes(
            rel,
            part,
            se,
            u64::from(hdr.dir_off) + u64::from(blk) * (esz as u64),
            eb_slice,
        )?;
    } else {
        let esz = size_of::<SiftRowPackBlockEntryC>();
        let eb_slice =
            // SAFETY: `ev2.base` is `#[repr(C)]` plain data.
            unsafe { core::slice::from_raw_parts_mut((&raw mut ev2.base).cast::<u8>(), esz) };
        read_sec_bytes(
            rel,
            part,
            se,
            u64::from(hdr.dir_off) + u64::from(blk) * (esz as u64),
            eb_slice,
        )?;
    }
    let comp_len = ev2.base.comp_len;
    let payload_off = hdr
        .data_off
        .saturating_add(u64::from(ev2.base.off_qwords) * 8);
    let mut payload = Vec::new();
    if comp_len > 0 && payload_off.saturating_add(u64::from(comp_len)) <= sec_len {
        payload.resize(comp_len as usize, 0);
        read_sec_bytes(rel, part, se, payload_off, &mut payload)?;
    }
    let mut out_blk: *mut SiftRowPackBlkC = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: decodes block payload into host-allocated `SiftRowPackBlkC`.
        unsafe {
            sift_rs_row_pack_decode_block(
                ncols,
                head.as_ptr().add(hdr_sz),
                &ev2,
                v2,
                hdr.data_off,
                sec_len,
                if payload.is_empty() {
                    ptr::null()
                } else {
                    payload.as_ptr()
                },
                &mut out_blk,
                eb,
            )
        }
    })?;
    Ok(out_blk)
}

/// Direct C-ABI entrypoint `sift_row_pack_read_block`.
///
/// # Safety
/// `rel` and `part` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_pack_read_block(
    rel: *mut c_void,
    part: *const c_void,
    blk: u32,
) -> *mut SiftRowPackBlkC {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || row_pack_read_block_rs(rel, part, blk)) }
}

pub(crate) unsafe fn row_pack_check_rs(
    rel: *mut c_void,
    part: *const c_void,
    nrows: u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut sec_io = CRowOp {
            p0: part.cast_mut(),
            ..Default::default()
        };
        row_op(1, &mut sec_io)?;
        let se = sec_io.p1;
        let sec_len = sec_io.u64_0;
        let hdr_sz = size_of::<SiftRowPackHdrC>();
        if sec_len < hdr_sz as u64 {
            return Err(SiftError::CorruptData {
                msg: "sift: a row pack is shorter than its header".to_owned(),
                detail: String::new(),
            });
        }
        let mut hdr = SiftRowPackHdrC::default();
        let hdr_bytes = core::slice::from_raw_parts_mut((&raw mut hdr).cast::<u8>(), hdr_sz);
        read_sec_bytes(rel, part, se, 0, hdr_bytes)?;
        let expect_blks = nrows.div_ceil(SIFT_ROW_PACK_ROWS as u64);
        if u64::from(hdr.nrows) != nrows || u64::from(hdr.nblocks) != expect_blks {
            return Err(SiftError::CorruptData {
                msg: format!(
                    "sift: a row pack of {} rows in {} blocks is not the {nrows} rows of its part",
                    hdr.nrows, hdr.nblocks
                ),
                detail: String::new(),
            });
        }
        let mut seen = 0u64;
        for blk in 0..hdr.nblocks {
            let b = row_pack_read_block_rs(rel, part, blk)?;
            host_try(|eb| sift_host_check_interrupts(eb))?;
            let bnrows = (*b).nrows;
            for r in 0..bnrows {
                let mut row_p: *mut SiftRowPackRowC = ptr::null_mut();
                host_try(|eb| sift_rs_row_pack_row(b, r, &mut row_p, eb))?;
                sift_host_free(row_p.cast());
            }
            seen += u64::from(bnrows);
            sift_host_free(b.cast());
        }
        if seen != nrows {
            return Err(SiftError::CorruptData {
                msg: format!("sift: the blocks of a row pack hold {seen} rows, its part {nrows}"),
                detail: String::new(),
            });
        }
        Ok(())
    }
}

/// Direct C-ABI entrypoint `sift_row_pack_check`.
///
/// # Safety
/// `rel` and `part` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_pack_check(rel: *mut c_void, part: *const c_void, nrows: u64) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || row_pack_check_rs(rel, part, nrows));
    }
}

/* ---- F2 Row State direct exports & orchestration ---- */

/// Direct C-ABI entrypoint `sift_row_state_at`.
///
/// # Safety
/// `rel` and `loc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_state_at(
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
) -> SiftRowStateC {
    // SAFETY: invokes guarded state reader inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || row_state_at_inner(rel, tid, loc)) }
}

pub(crate) unsafe fn row_state_at_inner(
    rel: *mut c_void,
    tid: u64,
    loc: *const c_void,
) -> Result<SiftRowStateC, SiftError> {
    if loc.is_null() {
        return unsafe { read_row_state_inner(rel, tid) };
    }
    let mut rs = SiftRowStateC::default();
    let mut io = CRowOp {
        p0: rel,
        p1: loc.cast_mut(),
        p2: (&raw mut rs).cast(),
        u64_0: tid,
        ..Default::default()
    };
    row_op(3, &mut io)?;
    Ok(rs)
}

pub(crate) unsafe fn read_row_state_inner(
    rel: *mut c_void,
    tid: u64,
) -> Result<SiftRowStateC, SiftError> {
    let mut rs = SiftRowStateC::default();
    let mut io = CRowOp {
        p0: rel,
        p1: (&raw mut rs).cast(),
        u64_0: tid,
        ..Default::default()
    };
    row_op(4, &mut io)?;
    Ok(rs)
}

/// Direct C-ABI entrypoint `sift_row_state_read`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_state_read(rel: *mut c_void, tid: u64) -> SiftRowStateC {
    // SAFETY: invokes state lookup inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || read_row_state_inner(rel, tid)) }
}

/// Direct C-ABI entrypoint `sift_row_sysattr_read`.
///
/// # Safety
/// `rel` and `snap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_sysattr_read(
    rel: *mut c_void,
    tid: u64,
    snap: *mut c_void,
) -> SiftRowStateC {
    // SAFETY: reads row state + delta writers via host op and finalizes in Rust.
    unsafe {
        tbl_pg_val(rel, || {
            let mut rs = SiftRowStateC::default();
            let mut io = CRowOp {
                p0: rel,
                p1: snap,
                p2: (&raw mut rs).cast(),
                u64_0: tid,
                ..Default::default()
            };
            row_op(5, &mut io)?;
            sift_rs_row_sysattr_finalize(
                &mut rs,
                io.u32_0,
                io.b0,
                io.u32_1,
                io.i0 as u32,
                io.b1,
                (io.u64_0 & 0xFFFF_FFFF) as u32,
                (io.u64_0 >> 32) as u32,
            );
            Ok(rs)
        })
    }
}

/// Direct C-ABI entrypoint `sift_row_version_at`.
///
/// # Safety
/// `rel`, `snap`, and `loc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_version_at(
    rel: *mut c_void,
    tid: u64,
    snap: *mut c_void,
    loc: *const c_void,
    mut base: SiftRowStateC,
) -> SiftRowStateC {
    // SAFETY: reads delta writers via host op and applies in Rust.
    unsafe {
        tbl_pg_val(rel, || {
            let mut io = CRowOp {
                p0: rel,
                p1: snap,
                p2: loc.cast_mut(),
                u64_0: tid,
                ..Default::default()
            };
            row_op(6, &mut io)?;
            sift_rs_row_version_apply(&mut base, io.b0, io.u32_0, io.u32_1);
            Ok(base)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_tuple_get_latest_tid`.
///
/// # Safety
/// `scan` and `tid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_tuple_get_latest_tid(
    scan: *mut c_void,
    tid: *mut CItemPointerData,
) {
    // SAFETY: flushes stage and follows visible successor chain in Rust.
    unsafe {
        let rel = tbl_q_ptr(Q_ROW_SCAN_REL, scan, ptr::null(), 0);
        let snap = tbl_q_ptr(Q_ROW_SCAN_SNAP, scan, ptr::null(), 0);
        tbl_pg_void(rel, || {
            let mut fio = CRowOp {
                p0: rel,
                ..Default::default()
            };
            row_op(7, &mut fio)?;
            let mut cur = item_ptr_bound_pack(*tid);
            let max_tries = sift_host_limit_get(c"chain_tries".as_ptr(), 1_048_576).max(1) as u64;
            for _ in 0..max_tries {
                let mut rs = SiftRowStateC::default();
                let mut sio = CRowOp {
                    p0: rel,
                    p1: (&raw mut rs).cast(),
                    u64_0: cur,
                    ..Default::default()
                };
                row_op(4, &mut sio)?;
                if !rs.found || !rs.has_succ {
                    break;
                }
                let mut vio = CRowOp {
                    p0: snap,
                    u32_0: rs.xmax,
                    u32_1: rs.cmax,
                    ..Default::default()
                };
                row_op(8, &mut vio)?;
                if !vio.b0 || !sift_rs_row_succ_followable(true, rs.succ) {
                    break;
                }
                cur = rs.succ;
            }
            let masked = cur & ((1u64 << 48) - 1);
            *tid = CItemPointerData::new((masked >> 16) as u32, (masked & 0xFFFF) as u16);
            Ok(())
        });
    }
}

/// Direct C-ABI entrypoint `sift_row_state_result`.
///
/// # Safety
/// `rs` and `tmfd` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_state_result(
    rs: *const SiftRowStateC,
    cid: u32,
    tmfd: *mut c_void,
    tid: u64,
) -> c_int {
    // SAFETY: evaluates PG xid flags via leaf helper and judges in Rust.
    unsafe {
        let s = *rs;
        let flags = if s.found {
            xid_status_flags(s.xmin, s.xmax)
        } else {
            0
        };
        let xmin_cur = (flags & 1) != 0;
        let xmin_ip = (flags & 2) != 0;
        let xmin_com = (flags & 4) != 0;
        let xmax_cur = (flags & 8) != 0;
        let xmax_ip = (flags & 16) != 0;
        let (mut out_xmax, mut out_cmax, mut out_ctid) = (0u32, 0u32, 0u64);
        let res = sift_rs_row_state_judge(
            rs,
            cid,
            tid,
            xmin_cur,
            xmin_ip,
            xmin_com,
            xmax_cur,
            xmax_ip,
            &mut out_xmax,
            &mut out_cmax,
            &mut out_ctid,
        );
        if res == PG_TM_SELF_MODIFIED
            || res == PG_TM_BEING_MODIFIED
            || res == PG_TM_UPDATED
            || res == PG_TM_DELETED
            || (res == PG_TM_INVISIBLE && s.xmax != 0 && xmax_cur)
        {
            let set_xid = u64::from(out_xmax != 0);
            let set_ctid = u64::from(res == PG_TM_UPDATED || (res == PG_TM_DELETED && s.found));
            let _ = tbl_q(
                Q_ROW_TMFD_APPLY,
                tmfd,
                (u64::from(out_xmax) | (u64::from(out_cmax) << 32)) as usize as *const c_void,
                ((out_ctid & ((1u64 << 48) - 1)) | ((set_xid | (set_ctid << 1)) << 60)) as i64,
            );
        }
        res
    }
}

pub(crate) unsafe fn row_locked_result_inner(
    rel: *mut c_void,
    tid: u64,
    cid: u32,
    raised: bool,
    delta_snapshot: *mut c_void,
    tmfd: *mut c_void,
    locked: *mut c_void,
) -> Result<c_int, SiftError> {
    let mut io = CRowOp {
        p0: rel,
        p1: delta_snapshot,
        p2: tmfd,
        p3: locked,
        u64_0: tid,
        u32_0: cid,
        b0: raised,
        ..Default::default()
    };
    row_op(9, &mut io)?;
    Ok(io.i0)
}

pub(crate) unsafe fn row_delta_ack_inner(
    rel: *mut c_void,
    tid: u64,
    cid: u32,
) -> Result<bool, SiftError> {
    let mut io = CRowOp {
        p0: rel,
        u64_0: tid,
        u32_0: cid,
        ..Default::default()
    };
    row_op(10, &mut io)?;
    Ok(io.b0)
}

pub(crate) unsafe fn row_part_count_inner(rel: *mut c_void) -> Result<u32, SiftError> {
    let mut io = CRowOp {
        p0: rel,
        ..Default::default()
    };
    row_op(11, &mut io)?;
    Ok(io.u32_0)
}

/// Direct C-ABI entrypoint `sift_row_locked_result`.
///
/// # Safety
/// Required pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_locked_result(
    rel: *mut c_void,
    tid: u64,
    cid: u32,
    raised: bool,
    delta_snapshot: *mut c_void,
    tmfd: *mut c_void,
    locked: *mut c_void,
) -> c_int {
    // SAFETY: invokes locked-row locator + verdict inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            row_locked_result_inner(rel, tid, cid, raised, delta_snapshot, tmfd, locked)
        })
    }
}

/// Direct C-ABI entrypoint `sift_row_delta_ack`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_delta_ack(rel: *mut c_void, tid: u64, cid: u32) -> bool {
    // SAFETY: invokes latest-delta lookup + EPQ ack inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || row_delta_ack_inner(rel, tid, cid)) }
}

/// Direct C-ABI entrypoint `sift_row_part_count`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_part_count(rel: *mut c_void) -> u32 {
    // SAFETY: reads `npartitions` from metapage inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || row_part_count_inner(rel)) }
}

/// Direct C-ABI entrypoint `sift_row_dead_to_all`.
///
/// # Safety
/// `rel`, `vistest`, and `xmax` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_dead_to_all(
    rel: *mut c_void,
    vistest: *mut c_void,
    tid: u64,
    xmax: *mut u32,
) -> bool {
    // SAFETY: checks row dead-to-all visibility inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let rs = read_row_state_inner(rel, tid)?;
            *xmax = rs.xmax;
            if !rs.found || rs.xmax == 0 {
                return Ok(false);
            }
            let mut dio = CRowOp {
                p0: vistest,
                u32_0: rs.xmax,
                ..Default::default()
            };
            row_op(12, &mut dio)?;
            Ok(dio.b0)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_index_delete_tuples`.
///
/// # Safety
/// `rel` and `delstate` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_index_delete_tuples(
    rel: *mut c_void,
    delstate: *mut c_void,
) -> u32 {
    // SAFETY: evaluates index-delete candidates in Rust using thin PG leaf ops.
    unsafe {
        tbl_pg_val(rel, || {
            let mut init_io = CRowOp {
                p0: rel,
                p1: delstate,
                ..Default::default()
            };
            row_op(13, &mut init_io)?;
            let vistest = init_io.p2;
            let ndeltids = init_io.i0;
            let mut horizon = 0u32;
            let mut final_n = 0i32;
            for i in 0..ndeltids {
                let mut step_io = CRowOp {
                    p0: rel,
                    p1: delstate,
                    p2: vistest,
                    u32_0: horizon,
                    i0: i,
                    ..Default::default()
                };
                row_op(14, &mut step_io)?;
                if step_io.b0 && xid_is_normal(step_io.u32_1) && step_io.b1 {
                    horizon = step_io.u32_1;
                }
                if step_io.b2 {
                    final_n = i + 1;
                }
            }
            let mut fin_io = CRowOp {
                p0: delstate,
                i0: final_n,
                ..Default::default()
            };
            row_op(15, &mut fin_io)?;
            Ok(horizon)
        })
    }
}
