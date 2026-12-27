//! Direct Rust orchestration and C-ABI entrypoints for Format 1 table
//! maintenance, promotion, settle, vacuum helpers, and bulk load lifecycle.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use super::core_orch::{
    CF1CoreOp, SIFT_TBL_OP_INSERT, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC, SIFT_TOMB_LOCK, TM_OK,
    TM_UPDATED, TUPLE_LOCK_FLAG_FIND_LAST_VERSION, core_op, tbl_rel_impl, tomb_claim_rs,
    zero_row_ver,
};
use crate::dml::core_gscan::sift_rs_f1_load_reg_find;
use crate::dml::mvcc::CSiftTblDel;
use crate::dml::promote_gscan::{CF1DirSegMeta, sift_rs_f1_promote_sealed};
use crate::table::common::{
    TABLE_ERR_SERIALIZATION_FAILURE, raise_pg_err, tbl_pg_val, tbl_pg_void,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1MaintOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub u64_0: u64,
    pub u32_0: u32,
    pub i0: c_int,
    pub b0: bool,
    pub b1: bool,
    pub _pad: [u8; 2],
}

impl Default for CF1MaintOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            u64_0: 0,
            u32_0: 0,
            i0: 0,
            b0: false,
            b1: false,
            _pad: [0; 2],
        }
    }
}

#[inline]
fn maint_op(op: c_int, io: &mut CF1MaintOp) -> Result<(), SiftError> {
    crate::dml::aux_bulk::maint_op_impl(op, io)
}

fn promote_sealed_impl(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    vacuum: bool,
) -> Result<c_int, SiftError> {
    let mut prep = CF1MaintOp {
        p0: rel.cast(),
        p1: st.cast(),
        ..Default::default()
    };
    maint_op(1, &mut prep)?;
    let pctx = prep.p0;
    let metas = prep.p1.cast::<CF1DirSegMeta>();
    let nsegs = prep.i0;
    let pressure = prep.b0;
    let mut promoted: c_int = 0;
    let res = unsafe {
        sift_rs_f1_promote_sealed(pctx, metas, nsegs, oldest, vacuum, pressure, &mut promoted)
    };
    let mut fin = CF1MaintOp {
        p0: rel.cast(),
        p1: st.cast(),
        p2: pctx,
        u64_0: metas as usize as u64,
        i0: promoted,
        ..Default::default()
    };
    let _ = maint_op(2, &mut fin);
    res?;
    Ok(promoted)
}

fn with_f1_maint_lock(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    wait: bool,
    f: impl FnOnce() -> Result<c_int, SiftError>,
) -> Result<c_int, SiftError> {
    let mut lio = CF1MaintOp {
        p0: rel.cast(),
        p1: st.cast(),
        u32_0: oldest,
        b0: wait,
        ..Default::default()
    };
    maint_op(3, &mut lio)?;
    if !lio.b1 {
        return Ok(0);
    }
    let res = f();
    let mut uio = CF1MaintOp {
        p0: rel.cast(),
        ..Default::default()
    };
    let _ = maint_op(4, &mut uio);
    res
}

pub(crate) fn promote_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    vacuum: bool,
) -> Result<c_int, SiftError> {
    with_f1_maint_lock(rel, st, oldest, vacuum, || {
        promote_sealed_impl(rel, st, oldest, vacuum)
    })
}

pub(crate) fn settle_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    wait: bool,
    steps: c_int,
) -> Result<c_int, SiftError> {
    with_f1_maint_lock(rel, st, oldest, wait, || {
        let p = promote_sealed_impl(rel, st, oldest, false)?;
        let mut fio = CF1MaintOp {
            p0: rel.cast(),
            p1: st.cast(),
            u32_0: oldest,
            i0: steps,
            ..Default::default()
        };
        maint_op(5, &mut fio)?;
        Ok(p)
    })
}

/// Direct C-ABI entrypoint `sift_tbl_promote`.
///
/// # Safety
/// `rel` and `st` must be valid pointers.
pub unsafe fn sift_tbl_promote(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    vacuum: bool,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || promote_rs(rel, st, oldest, vacuum)) }
}

/// Direct C-ABI entrypoint `sift_tbl_settle`.
///
/// # Safety
/// `rel` and `st` must be valid pointers.
pub unsafe fn sift_tbl_settle(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    wait: bool,
    steps: c_int,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || settle_rs(rel, st, oldest, wait, steps)) }
}

/// Direct C-ABI entrypoint `sift_tbl_bulk_load_pending`.
pub fn sift_tbl_bulk_load_pending(relid: u32) -> bool {
    let ld = sift_rs_f1_load_reg_find(relid);
    if ld.is_null() {
        return false;
    }
    // SAFETY: reads `ld->refused` via host op.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let mut io = CF1MaintOp {
                p0: ld,
                ..Default::default()
            };
            maint_op(6, &mut io)?;
            Ok(!io.b0)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_bulk_load_publish`.
pub fn sift_tbl_bulk_load_publish(relid: u32) {
    let ld = sift_rs_f1_load_reg_find(relid);
    if ld.is_null() {
        return;
    }
    // SAFETY: flushes and drops pending load if not refused.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let mut io = CF1MaintOp {
                p0: ld,
                ..Default::default()
            };
            maint_op(7, &mut io)
        });
    }
}

/// Direct Rust implementation for `tbl_tuple_lock`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_lock_rs(
    rel: *mut sift_abi::HostRel,
    tid: *mut CItemPointerData,
    _snap: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    cid: u32,
    _mode: c_int,
    wp: c_int,
    fl: u8,
    tmfd: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut tio = CF1CoreOp {
                p0: tmfd,
                b0: false,
                ..Default::default()
            };
            core_op(25, &mut tio)?;
            loop {
                let mut del = CSiftTblDel::default();
                let mut rv = zero_row_ver();
                let res = tomb_claim_rs(
                    rel,
                    st.cast(),
                    tid,
                    cid,
                    true,
                    wp,
                    true,
                    tmfd,
                    &mut del,
                    &mut rv,
                )?;
                if res == TM_UPDATED && (fl & TUPLE_LOCK_FLAG_FIND_LAST_VERSION) != 0 {
                    let mut cio = CF1CoreOp {
                        p0: tmfd,
                        p1: tid.cast(),
                        ..Default::default()
                    };
                    core_op(26, &mut cio)?;
                    if cio.i0 == 1 {
                        return Err(raise_pg_err(
                            TABLE_ERR_SERIALIZATION_FAILURE,
                            "tuple to be locked was already moved to another partition due to concurrent update",
                            None,
                            None,
                        ));
                    }
                    if cio.i0 == 2 {
                        return Err(raise_pg_err(
                            TABLE_ERR_SERIALIZATION_FAILURE,
                            "could not serialize access due to concurrent update",
                            None,
                            None,
                        ));
                    }
                    continue;
                }
                if res != TM_OK {
                    return Ok(res);
                }
                let mut fio = CF1CoreOp {
                    p0: rel.cast(),
                    p1: st,
                    p2: tid.cast(),
                    p3: slot.cast(),
                    u32_0: cid,
                    i0: SIFT_TOMB_LOCK as i32,
                    b0: !del.self_locked,
                    u64_0: (&raw mut rv) as usize as u64,
                    ..Default::default()
                };
                core_op(27, &mut fio)?;
                return Ok(TM_OK);
            }
        })
    }
}

/// Direct Rust implementation for `tbl_comp_spec`.
///
/// # Safety
/// `rel` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_complete_spec_rs(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    _tok: u32,
    ok: bool,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            let st = tbl_rel_impl(rel)?;
            let mut io = CF1CoreOp {
                p0: rel.cast(),
                p1: st,
                p2: slot.cast(),
                u32_0: if ok { 0 } else { u32::from(SIFT_TBL_REC_DEAD) },
                u32_1: if ok { u32::from(SIFT_TBL_REC_SPEC) } else { 0 },
                i0: SIFT_TBL_OP_INSERT as i32,
                b0: ok,
                ..Default::default()
            };
            core_op(28, &mut io)?;
            Ok(())
        });
    }
}
