//! Shared PG leaf helpers deduplicating common FFI call patterns across `pg_leaf`.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;

use crate::c_host::sift_host_alloc;
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::pg_prims::sift_r3_del_manifest_find_entry_try;
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_csys_ffi::shm_dsmreg::{sift_rs_dsm_find_build, sift_rs_dsm_try};
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::tbl_dml::sift_rs_tbl_f2_tid_next;
use crate::r3_tbl2_ffi::tbl_gcache_fb::sift_rs_f2_locate_cached_read;

use crate::r3_core_ffi::core_vis_dsm_ops::dsm_host_code_id as sift_dsm_host_code_id;

use super::{
    CSiftF2PgIo, cd_op, d_op, sift_f2_pg_gc_op_try, sift_f2_pg_rel_info, sift_f2_pg_ser_op_try,
    sift_f2_pg_vm_op_try,
};

#[repr(C)]
#[derive(Default)]
pub(crate) struct CItemPtr {
    pub(crate) bi_hi: u16,
    pub(crate) bi_lo: u16,
    pub(crate) ip_posid: u16,
}

pub(crate) fn rel_locator(rel: *mut c_void) -> RelFileLocator {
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
    RelFileLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}

pub(crate) fn rel_id(rel: *mut c_void) -> u32 {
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

pub(crate) fn rel_is_index(rel: *mut c_void) -> bool {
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
    (flags & (1 << 4)) != 0
}

pub(crate) fn register_mcxt_drop_box<T>(
    cx: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void),
    val: Box<T>,
) -> Result<*mut T, SiftError> {
    let raw = Box::into_raw(val);
    let mut ceb = SiftErrBuf::zeroed();
    let st =
        unsafe { sift_host_mcxt_register_cb(cx.cast::<HostMemCtx>(), cb, raw.cast(), &mut ceb) };
    if st != SiftStatus::Ok {
        unsafe { drop(Box::from_raw(raw)) };
        return Err(crate::guard::err_from_buf(st, &ceb));
    }
    Ok(raw)
}

pub(crate) fn alloc_mcxt_small(parent: *mut c_void, name: &CStr) -> Result<*mut c_void, SiftError> {
    let mut out: *mut c_void = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_gc_op_try(
            11,
            ptr::null_mut(),
            parent,
            name.as_ptr().cast_mut().cast(),
            0,
            0,
            ptr::from_mut(&mut out).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            eb,
        )
    })?;
    Ok(out)
}

pub(crate) fn copy_bytes_in_cx(
    cx: *mut c_void,
    src: *const u8,
    len: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let dst = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), len.max(1), 8, false, &mut eb) };
    if dst.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    if len > 0 {
        unsafe { ptr::copy_nonoverlapping(src, dst.cast(), len) };
    }
    Ok(dst)
}

pub(crate) fn vm_oldest_xid(rel: *mut c_void) -> Result<u64, SiftError> {
    let mut oldest = 0u64;
    host_try(|eb| unsafe {
        sift_f2_pg_vm_op_try(
            rel,
            14,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            &mut oldest,
            ptr::null_mut(),
            eb,
        )
    })?;
    Ok(oldest)
}

pub(crate) fn locate_cached_read_res(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
) -> Result<bool, SiftError> {
    let mut found = false;
    host_try(|eb| unsafe {
        sift_rs_f2_locate_cached_read(rel, store, tid, loc.cast(), &mut found, eb)
    })?;
    Ok(found)
}

pub(crate) fn tid_next_packed(
    rel: *mut c_void,
    rid: u32,
    sub: u32,
    is_temp: bool,
    vm_rmgr: bool,
    store_p: *mut c_void,
) -> Result<(u64, CItemPtr), SiftError> {
    let mut nip = CItemPtr::default();
    host_try(|eb| unsafe {
        sift_rs_tbl_f2_tid_next(
            rel,
            rid,
            sub,
            is_temp,
            vm_rmgr,
            store_p,
            ptr::from_mut(&mut nip).cast(),
            eb,
        )
    })?;
    let pk = ((u64::from(nip.bi_hi) << 16 | u64::from(nip.bi_lo)) << 16) | u64::from(nip.ip_posid);
    Ok((pk, nip))
}

pub(crate) fn ser_insert_check(rel: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        sift_f2_pg_ser_op_try(
            rel,
            ptr::null_mut(),
            u64::from(INVALID_BLOCK_NUMBER) << 16,
            4,
            ptr::null_mut(),
            eb,
        )
    })
}

pub(crate) fn set_slot_tid_for_rel(
    slot: *mut c_void,
    rel: *mut c_void,
    tid: u64,
) -> Result<(), SiftError> {
    let rid = rel_id(rel);
    d_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot,
            u0: tid,
            a: rid,
            ..Default::default()
        },
    )
}

pub(crate) fn cd_visit_n(id: u32, n: u64) {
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

pub(crate) fn cd_check_dsm_fail(pat: &CStr) -> Result<(), SiftError> {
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
                cp0: pat.as_ptr().cast(),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

pub(crate) fn cd_stage_get_cd(ts: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 15,
        p1: ts,
        ..Default::default()
    };
    cd_op(7, &mut io)?;
    Ok(io.p2)
}

pub(crate) fn dsm_attach_or_create(
    name: *const core::ffi::c_char,
    size: usize,
    init: unsafe extern "C" fn(*mut c_void, *mut c_void),
    create: bool,
) -> *mut c_void {
    let mut raw = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    if create {
        let _ = unsafe { sift_rs_dsm_try(name, size, init, false, 0, &mut raw, &mut eb) };
    } else {
        let build = unsafe { sift_dsm_host_code_id() };
        let _ = unsafe { sift_rs_dsm_find_build(name, build, ptr::null_mut(), &mut raw, &mut eb) };
    }
    raw
}

pub(crate) fn find_manifest_entry_res(
    rel: *mut c_void,
    pid: u64,
    key_lo: *const u8,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    let mut e: CSiftPartitionEntry = unsafe { core::mem::zeroed() };
    let mut found = false;
    host_try(|eb| unsafe {
        sift_r3_del_manifest_find_entry_try(rel, pid, key_lo, (&raw mut e).cast(), &mut found, eb)
    })?;
    Ok(if found { Some(e) } else { None })
}
