use super::{pg, sift_par_host_pfree, sift_r3_host_check_interrupts};
use crate::abi::pg_types::CMetaRelInfoOut;
use crate::crt::meta_peek::{
    CMetaPeek, SIFT_FMT_EMPTY, SIFT_FORMAT2_MAJOR, resolve_version,
    sift_rs_r3_maint_storage_failed, sift_rs_r3_maint_storage_step, sift_rs_r3_quar_meta_info,
};
use crate::crt::pg_rs_call;
use crate::crt::verify::{
    CExtent, CExtentVisitFn, CFreeExtent, CSegEntry, sift_rs_r3_store_extent_map,
    sift_rs_r3_store_immutable_extents, sift_rs_r3_store_verify,
};
use crate::pg::externs::{
    sift_host_buffile_read_exact, sift_host_buffile_write, sift_host_pg_blk_read_copy,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_verify_hwm(index: *mut HostRel, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> => crate::crt::host::leaf::op::verify_hwm(index.cast()).map(|v| v as u32).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_read_wbuf_lanes(index: *mut HostRel, s: *const CSegEntry, out_heads: *mut u32, err: *mut SiftErrBuf) -> Result<(), SiftStatus> => crate::crt::host::leaf::op::verify_wbuf_lanes(index.cast(), s.cast_mut().cast(), out_heads.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_wbuf_next(index: *mut HostRel, blk: u32, gen_id: u64, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> => crate::crt::host::leaf::op::verify_wbuf_next(index.cast(), u64::from(blk), gen_id).map(|v| v as u32).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_freelist_walk(index: *mut HostRel, cb: unsafe extern "C" fn(u32, *const CFreeExtent, u32, *mut c_void) -> bool, arg: *mut u8, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> => pg::sift_crt_pg_walk_freelist(index.cast(), (cb as *mut u8).cast(), arg.cast()).map(|v| v as u32).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_store_removable(index: *mut HostRel, fxid: u64, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> => pg::sift_crt_pg_removable(index.cast(), fxid).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_read_view(index: *mut HostRel, err: &mut SiftErrBuf) -> Result<*mut sift_pg_base::abi::engine::CSiftDirSnapshot, SiftStatus> => pg::sift_crt_pg_read_view(index.cast()).map(|v| v.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_release_view(index: *mut HostRel, snap: *mut sift_abi::HostSnap) => { pg::sift_crt_pg_release_view(index.cast(), snap.cast()); };
    pub(crate) fn sift_r3_host_verify_dir_read(index: *mut HostRel, err: &mut SiftErrBuf) -> Result<*mut sift_pg_base::abi::engine::CSiftDirSnapshot, SiftStatus> => pg::sift_crt_pg_read_dir(index.cast()).map(|p| p.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_verify_dir_free(snap: *mut sift_abi::HostSnap) => { super::pg_syms::sift_dir_free(snap.cast()); };
}
pub(crate) unsafe fn sift_r3_host_verify_read_seg_extents(
    index: *mut HostRel,
    s: *const CSegEntry,
    err: *mut SiftErrBuf,
) -> Result<(*mut CExtent, u32, u32, u32), SiftStatus> {
    let (p2, u0, u1, u2) = unsafe {
        crate::crt::host::leaf::op::verify_seg_ext(index.cast(), s.cast_mut().cast())
            .map_err(|e| write_error(err, &e))
    }?;
    Ok((p2.cast(), u0 as u32, u1 as u32, u2 as u32))
}
#[repr(C)]
struct CSnapInfoOut {
    segs: *const CSegEntry,
    nsegs: i32,
    nchain: i32,
    chain: *const u32,
    version: u32,
    hwm: u32,
    next_gen: u64,
}

pub(crate) unsafe fn sift_r3_host_verify_snap_info(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    out_segs: &mut *const CSegEntry,
    out_nsegs: &mut i32,
    out_chain: &mut *const u32,
    out_nchain: &mut i32,
    out_version: &mut u32,
    out_next_gen: &'_ mut u64,
    out_hwm: &'_ mut u32,
) {
    let mut info = CSnapInfoOut {
        segs: ptr::null(),
        nsegs: 0,
        nchain: 0,
        chain: ptr::null(),
        version: 0,
        hwm: 0,
        next_gen: 0,
    };
    unsafe {
        crate::crt::host::leaf::q::verify_snap_info(snap.cast(), (&raw mut info).cast());
        *out_segs = info.segs;
        *out_nsegs = info.nsegs;
        *out_chain = info.chain;
        *out_nchain = info.nchain;
        *out_version = info.version;
        *out_next_gen = info.next_gen;
        *out_hwm = info.hwm;
    }
}
pub(crate) unsafe fn sift_r3_host_verify_page_in_flight(
    index: *mut HostRel,
    blk: u32,
    out_ok: &mut bool,
    out_type: &mut u16,
    out_gen: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut copy = [0u8; 8192];
    let bas = unsafe { super::memory_transactions::sift_r3_host_maint_ring() };
    let st = unsafe {
        sift_host_pg_blk_read_copy(index, blk, bas.cast(), copy.as_mut_ptr().cast(), err)
    };
    if !st.is_ok() {
        return st;
    }
    let pd_lower = u16::from_ne_bytes([copy[12], copy[13]]);
    let pd_upper = u16::from_ne_bytes([copy[14], copy[15]]);
    let pd_special = u16::from_ne_bytes([copy[16], copy[17]]);
    let opaque_sz = 16u16; // sizeof(SiftPageOpaqueData)
    let ok = pd_special == 8192 - opaque_sz
        && pd_lower >= 24
        && pd_lower <= pd_upper
        && pd_upper <= pd_special;
    unsafe {
        *out_ok = ok;
        if ok {
            let opaque = copy.as_ptr().add(pd_special as usize);
            *out_type = opaque.cast::<u16>().read_unaligned();
            *out_gen = opaque.add(8).cast::<u64>().read_unaligned();
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_host_verify_gate19(err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe { pg::sift_crt_pg_gate_verify().map_err(|e| write_error(err, &e)) }
}
pub(crate) unsafe fn sift_r3_host_verify_call_visit(
    visit: CExtentVisitFn,
    arg: *mut u8,
    what: *const c_char,
    gen_id: u64,
    start: u32,
    n: u64,
    pending: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let Some(f) = visit else {
        return Ok(());
    };
    unsafe { pg::try_pg_err(err, || f(arg.cast(), what, gen_id, start, n, pending)) }.into_result()
}
pub(crate) unsafe fn sift_r3_host_bms_add(
    bms: &mut *mut u8,
    b: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    *bms = unsafe { pg::sift_crt_pg_bms_add((*bms).cast(), u64::from(b)) }
        .map(|p| p.cast())
        .map_err(|e| unsafe { write_error(err, &e) })?;
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_r3_host_bms_next(bms: *const sift_abi::PgBitmapset, prev: i32) -> i32 {
    unsafe { sift_pg_base::pg::ast::bms_iter(bms.cast()) }
        .find(|&x| x > prev)
        .unwrap_or(-1)
}
pub unsafe extern "C" fn sift_store_immutable_extents(
    index: *mut HostRel,
    s: *const CSegEntry,
    nextents: *mut c_int,
) -> *mut CExtent {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_immutable_extents(index, s, nextents, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_store_extent_map(
    index: *mut HostRel,
    visit: CExtentVisitFn,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_r3_store_extent_map(index, visit, arg, eb)
        })
    };
}
pub unsafe extern "C" fn sift_store_verify(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_store_verify(index, eb)) };
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_srun_alloc_in(cxt: *mut sift_abi::HostMemCtx, bytes: usize, err: &mut SiftErrBuf) -> Result<*mut u8, SiftStatus> => pg::sift_crt_pg_alloc(cxt.cast(), bytes as u64).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_srun_repalloc_huge(cxt: *mut sift_abi::HostMemCtx, ptr: *mut u8, bytes: usize, err: *mut SiftErrBuf) -> Result<*mut u8, SiftStatus> => pg::sift_crt_pg_resize_huge(cxt.cast(), ptr.cast(), bytes as u64).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_srun_resowner_enter(slot: *mut *mut sift_abi::handles::ResourceOwnerData, err: &mut SiftErrBuf) -> Result<*mut sift_abi::handles::ResourceOwnerData, SiftStatus> => pg::sift_crt_pg_enter_owner(slot.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_srun_resowner_leave(old: *mut sift_abi::handles::ResourceOwnerData) => { super::pg_syms::CurrentResourceOwner = old.cast(); };
    pub(crate) fn sift_r3_host_srun_resowner_release(owner: *mut sift_abi::handles::ResourceOwnerData) => { crate::crt::host::leaf::q::resowner_release(owner.cast_const().cast()); };
    pub(crate) fn sift_r3_host_srun_buffile_create(cxt: *mut sift_abi::HostMemCtx, err: &mut SiftErrBuf) -> Result<*mut sift_abi::HostBufFile, SiftStatus> => pg::sift_crt_pg_create_buffile(cxt.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_srun_buffile_write(file: *mut sift_abi::HostBufFile, data: *const u8, len: usize, err: *mut SiftErrBuf) -> Result<(), SiftStatus> => sift_host_buffile_write(file.cast(), data.cast(), len, err).into_result();
    pub(crate) fn sift_r3_host_srun_buffile_seek_block(file: *mut sift_abi::HostBufFile, blkno: i64, err: *mut SiftErrBuf) -> Result<(), SiftStatus> => pg::sift_crt_pg_seek_block(file.cast(), blkno).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_srun_buffile_read_exact(file: *mut sift_abi::HostBufFile, dst: *mut u8, len: usize, err: &mut SiftErrBuf) -> Result<(), SiftStatus> => sift_host_buffile_read_exact(file.cast(), dst.cast(), len, err).into_result();
    pub(crate) fn sift_r3_host_srun_buffile_close_quiet(file: *mut sift_abi::HostBufFile) => { crate::crt::host::leaf::q::buffile_close_quiet(file.cast()); };
    pub(crate) fn sift_r3_host_srun_test_phase(is_merge: bool, err: &mut SiftErrBuf) -> Result<(), SiftStatus> => pg::sift_crt_pg_run_phase(i64::from(is_merge)).map_err(|e| write_error(err, &e));
}
super::host_fns! {
    pub(crate) fn sift_r3_host_meta_major_memo_slot() -> usize => unsafe { pg::sift_crt_pg_memo_slot() as usize };
    pub(crate) fn sift_r3_host_meta_base_size() -> u32 => unsafe { pg::sift_crt_pg_meta_size() as u32 };
    pub(crate) fn sift_r3_host_meta_module_version() -> *const c_char => unsafe { pg::sift_crt_pg_module_version() };
    pub(crate) fn sift_r3_host_meta_new_format_journal() -> bool => unsafe { super::pg_syms::sift_new_format_journal };
    pub(crate) fn sift_r3_host_meta_test_create_f1() -> bool => crate::crt::host::leaf::q::meta_test_f1() != 0;
    pub(crate) fn sift_r3_host_meta_format_version() -> i32 => unsafe { super::pg_syms::sift_format_version };
    pub(crate) fn sift_r3_host_meta_format_write_ceiling() -> i32 => unsafe { super::pg_syms::sift_format_write_ceiling };
}
pub(crate) unsafe fn sift_r3_host_meta_rel_info(rel: *mut HostRel) -> CMetaRelInfoOut {
    let mut info = CMetaRelInfoOut::default();
    unsafe { crate::crt::host::leaf::q::meta_rel_info(rel.cast(), (&raw mut info).cast()) };
    info
}
pub(crate) unsafe fn sift_r3_host_meta_peek_block0(
    rel: *mut HostRel,
) -> Result<CMetaPeek, SiftError> {
    unsafe {
        let info = sift_r3_host_meta_rel_info(rel);
        if !info.has_storage {
            return Ok(CMetaPeek {
                status: SIFT_FMT_EMPTY,
                ..Default::default()
            });
        }
        let mut peek = CMetaPeek::default();
        if !sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read::sift_struct_read_active()
            && crate::crt::host::leaf::q::plan_cache_peek(
                (&raw const info.loc).cast(),
                (&raw mut peek).cast(),
            ) != 0
        {
            return Ok(peek);
        }
        crate::crt::host::leaf::op::meta_peek_blk0(rel.cast(), &raw mut peek)?;
        Ok(peek)
    }
}
pub(crate) unsafe fn sift_r3_host_meta_inspect_ops_ptrs() -> (*const u8, *const u8, *const u8) {
    let mut ptrs = [ptr::null::<u8>(); 3];
    unsafe { crate::crt::host::leaf::q::meta_ops_ptrs(ptrs.as_mut_ptr().cast()) };
    (ptrs[0], ptrs[1], ptrs[2])
}
#[inline]
pub(crate) fn sift_r3_host_api_am_is_derived(am: i32) -> bool {
    matches!(am, 3..=5)
}
#[inline]
pub(crate) unsafe fn sift_r3_host_tbl_is_table(rel: *mut HostRel) -> bool {
    unsafe { super::pg_syms::sift_tbl_is_table(rel.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_col_is_index(rel: *mut HostRel) -> bool {
    unsafe { super::pg_syms::sift_col_is_index(rel.cast()) }
}
pub unsafe extern "C" fn sift_meta_peek_format(rel: *mut HostRel) -> CMetaPeek {
    unsafe {
        pg_result_out(
            rel,
            CMetaPeek {
                status: SIFT_FMT_EMPTY,
                ..Default::default()
            },
            |out| {
                *out = sift_r3_host_meta_peek_block0(rel)?;
                Ok(())
            },
        )
    }
}
pub unsafe extern "C" fn sift_meta_is_f2(rel: *mut HostRel) -> bool {
    unsafe { sift_meta_peek_format(rel).major == SIFT_FORMAT2_MAJOR }
}
pub unsafe extern "C" fn sift_meta_resolve_major(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_result_out(rel, 0u16, |out| {
            *out = resolve_version(rel)?.0;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_resolve_minor(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_result_out(rel, 0u16, |out| {
            *out = resolve_version(rel)?.1;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_maint_storage_failed(
    rel: *mut HostRel,
    ed: *const sift_abi::PgErrorData,
) {
    unsafe { pg_result(rel, || sift_rs_r3_maint_storage_failed(rel, ed.cast())) };
}
pub unsafe extern "C" fn sift_maint_storage_step(
    rel: *mut HostRel,
    claim: *const sift_abi::handles::SiftMaintClaim,
) -> c_int {
    let is_ts = unsafe { pg::sift_crt_pg_track_seal(claim.cast()) };
    unsafe {
        pg_result_out(rel, 0, |out| {
            *out = sift_rs_r3_maint_storage_step(rel, claim.cast(), is_ts)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_quar_meta_info(
    index: *mut HostRel,
    code: *mut c_int,
    reason: *mut c_char,
    len: usize,
) -> bool {
    unsafe {
        pg_result_out(index, false, |out| {
            *out = sift_rs_r3_quar_meta_info(index, code, reason, len)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_maint_rescan_db() {
    unsafe {
        pg_global::result(|| {
            let (oids_ptr, n) = crate::crt::host::leaf::op::rescan_begin_scan()?;
            let oids_ptr: *mut u32 = oids_ptr.cast();
            let mut loop_res = Ok(());
            for i in 0..(n as usize) {
                if let Err(e) = sift_pg_base::pg::pg_try(|eb| sift_r3_host_check_interrupts(eb)) {
                    loop_res = Err(e);
                    break;
                }
                let oid = *oids_ptr.add(i);
                if let Err(e) = pg::sift_crt_pg_rescan_one(oid) {
                    loop_res = Err(e);
                    break;
                }
            }
            if !oids_ptr.is_null() {
                sift_par_host_pfree(oids_ptr.cast());
            }
            loop_res?;
            pg::sift_crt_pg_end_scan_tx()
        });
    }
}
pub unsafe fn sift_meta_restart_maintenance(index: *mut HostRel, col: bool) {
    unsafe {
        pg_result(index, || {
            let is_der = super::pg_syms::sift_am_oid_is_derived(
                crate::crt::host::leaf::q_sql::sql_rel_am(index.cast()) as u32,
            );
            if is_der {
                let mut wants = false;
                pg::sift_crt_pg_restart_derived(index, &mut wants)?;
                if wants {
                    return pg::sift_crt_pg_derived_request(index.cast());
                }
                return Ok(());
            }
            if col && sift_r3_host_meta_peek_block0(index)?.major == SIFT_FORMAT2_MAJOR {
                return pg::sift_crt_pg_rescan(index.cast());
            }
            pg::sift_crt_pg_request_worker(index.cast(), u64::from(col))
        });
    }
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_verify_rel_nblocks(index: *mut HostRel, err: &mut SiftErrBuf) -> Result<u32, SiftStatus> => pg::sift_crt_pg_nblocks(index.cast()).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_palloc(bytes: usize, err: &mut SiftErrBuf) -> Result<*mut u8, SiftStatus> => crate::crt::host::leaf::op::palloc(bytes as u64).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_repalloc(ptr: *mut sift_abi::HostWriteTarget, bytes: usize, err: *mut SiftErrBuf) -> Result<*mut u8, SiftStatus> => pg::sift_crt_pg_resize(ptr, bytes as u64).map_err(|e| write_error(err, &e));
    pub(crate) fn sift_r3_host_col_meta_note_failure(rel: *mut HostRel, ed: *const u8) -> Result<(), SiftError> => pg::sift_crt_pg_col_failure(rel.cast(), ed.cast_mut().cast());
    pub(crate) fn sift_r3_host_col_f1_track_step(rel: *mut HostRel) -> Result<i32, SiftError> => pg::sift_crt_pg_track_step(rel.cast());
    pub(crate) fn sift_r3_host_f2_maint_step(rel: *mut HostRel, claim: *const u8) -> Result<i32, SiftError> => pg::sift_crt_pg_maint_step(rel.cast(), claim.cast_mut().cast()).map(|v| v as i32);
    pub(crate) fn sift_r3_host_f2_quarantine_info(index: *mut HostRel, sqlerrcode: *mut i32, reason: *mut c_char, reason_len: usize) -> Result<bool, SiftError> => pg::sift_crt_pg_quarantine_info(index.cast(), sqlerrcode.cast(), reason.cast(), reason_len as u64);
}
