use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::dml::sift_rs_tbl_f2_tid_next;
use crate::f2::gcache_fb::sift_rs_f2_locate_cached_read;
use crate::host::dsm_host_code_id as sift_dsm_host_code_id;
use crate::host::{sift_r3_del_manifest_find_entry_try, sift_rs_dsm_find_build, sift_rs_dsm_try};
use crate::leaf::{
    CSiftF2PgIo, SiftF2PgVmOpTryArgs, cd_op, d_op, sift_f2_pg_rel_info, sift_f2_pg_vm_op_try,
};
use crate::types::{CSiftF2Loc, CSiftPartitionEntry, sift_host_mcxt_register_cb};
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::c::sift_host_alloc;
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
#[repr(C)]
#[derive(Default, Debug)]
pub struct CItemPtr {
    pub bi_hi: u16,
    pub bi_lo: u16,
    pub ip_posid: u16,
}
pub(crate) fn file_locator(rel: *mut HostRel) -> CRelFileLocator {
    let mut loc = CRelFileLocator::default();
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            &mut loc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    loc
}
pub fn rel_locator(rel: *mut HostRel) -> RelFileLocator {
    let loc = file_locator(rel);
    RelFileLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}
pub fn rel_id(rel: *mut HostRel) -> u32 {
    let mut rid = 0u32;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            &mut rid,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    rid
}
pub(crate) fn rel_flags(rel: *mut HostRel) -> u8 {
    let mut flags = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
        );
    }
    flags
}
pub fn rel_is_index(rel: *mut HostRel) -> bool {
    (rel_flags(rel) & (1 << 4)) != 0
}
pub fn register_mcxt_drop_box<T>(
    cx: *mut sift_abi::HostMemCtx,
    cb: unsafe extern "C" fn(*mut c_void),
    val: Box<T>,
) -> Result<*mut T, SiftError> {
    unsafe {
        let raw = Box::into_raw(val);
        let mut ceb = SiftErrBuf::default();
        let st = sift_host_mcxt_register_cb(cx, cb, raw.cast(), &mut ceb);
        if st != SiftStatus::Ok {
            drop(Box::from_raw(raw));
            return Err(crate::guard::err_from_buf(st, &ceb));
        }
        Ok(raw)
    }
}
pub fn copy_bytes_in_cx(
    cx: *mut c_void,
    src: *const u8,
    len: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let dst = sift_host_alloc(cx.cast(), ptr::null_mut(), len.max(1), 8, false, &mut eb);
        if dst.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if len > 0 {
            ptr::copy_nonoverlapping(src, dst.cast(), len);
        }
        Ok(dst)
    }
}
pub fn vm_oldest_xid(rel: *mut HostRel) -> Result<u64, SiftError> {
    sift_pg_base::guard::host_out(0u64, |output, eb| unsafe {
        sift_f2_pg_vm_op_try(
            rel,
            14,
            0,
            0,
            0,
            0,
            SiftF2PgVmOpTryArgs {
                p0: ptr::null_mut(),
                p1: ptr::null_mut(),
                cp0: ptr::null(),
                cp1: ptr::null(),
                out_u64: output,
                out_b: ptr::null_mut(),
                err: eb,
            },
        )
    })
}
pub fn locate_cached_read_res(
    rel: *mut HostRel,
    store: *mut crate::types::CSiftF2Store,
    tid: u64,
    loc: *mut CSiftF2Loc,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_rs_f2_locate_cached_read(rel, store, tid, loc.cast(), output, eb)
    })
}
pub fn tid_next_packed(
    rel: *mut HostRel,
    rid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store_p: *mut crate::types::CSiftF2Store,
) -> Result<(u64, CItemPtr), SiftError> {
    let mut nip = CItemPtr::default();
    unsafe {
        sift_rs_tbl_f2_tid_next(
            rel,
            rid,
            sub,
            is_temp,
            vm_rmgr,
            store_p,
            ptr::from_mut(&mut nip).cast(),
        )
    }?;
    let pk = ((u64::from(nip.bi_hi) << 16 | u64::from(nip.bi_lo)) << 16) | u64::from(nip.ip_posid);
    Ok((pk, nip))
}
pub fn ser_insert_check(rel: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        crate::leaf::serializable_check(
            rel,
            ptr::null_mut(),
            u64::from(INVALID_BLOCK_NUMBER) << 16,
            4,
        )
    }
}
pub fn set_slot_tid_for_rel(
    slot: *mut sift_abi::HostSlot,
    rel: *mut HostRel,
    tid: u64,
) -> Result<(), SiftError> {
    let rid = rel_id(rel);
    d_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot.cast(),
            u0: tid,
            a: rid,
            ..Default::default()
        },
    )
}
pub fn cd_visit_n(id: u32, n: u64) {
    for _ in 0..n {
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: id,
                ..Default::default()
            },
        );
    }
}
pub fn cd_check_dsm_fail(pat: &CStr) -> Result<(), SiftError> {
    let mut fio = CSiftF2PgIo {
        a: 2,
        cp0: pat.as_ptr().cast(),
        ..Default::default()
    };
    let _ = cd_op(2, &mut fio);
    if fio.b0 {
        cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 5,
                cp0: match pat.to_bytes() {
                    b"col_delta_dir_commit" => {
                        c"col_delta dir commit failed (col_delta_dir_commit)"
                    }
                    _ => pat,
                }
                .as_ptr()
                .cast(),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}
pub fn cd_stage_get_cd(ts: *mut sift_abi::HostTransactionStage) -> Result<*mut c_void, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 15,
        p1: ts.cast(),
        ..Default::default()
    };
    cd_op(7, &mut io)?;
    Ok(io.p2)
}
pub fn dsm_attach_or_create(
    name: *const core::ffi::c_char,
    size: usize,
    init: unsafe extern "C" fn(*mut c_void, *mut c_void),
    create: bool,
) -> *mut c_void {
    unsafe {
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        if create {
            let _ = sift_rs_dsm_try(name, size, init, false, 0, &mut raw, &mut eb);
        } else {
            let build = sift_dsm_host_code_id();
            let _ = sift_rs_dsm_find_build(name, build, ptr::null_mut(), &mut raw, &mut eb);
        }
        raw
    }
}
pub fn find_manifest_entry_res(
    rel: *mut HostRel,
    pid: u64,
    key_lo: *const u8,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    unsafe {
        let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
        let mut found = false;
        (sift_r3_del_manifest_find_entry_try(rel, pid, key_lo, (&raw mut e).cast(), &mut found))?;
        Ok(if found { Some(e) } else { None })
    }
}
