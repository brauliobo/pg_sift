use super::{pg, sift_par_host_pfree, sift_r3_host_check_interrupts};
use crate::abi::pg_types::CMetaRelInfoOut;
use crate::crt::meta_peek::{
    CMetaPeek, SIFT_FMT_EMPTY, SIFT_FORMAT2_MAJOR, sift_rs_r3_maint_storage_failed,
    sift_rs_r3_maint_storage_step, sift_rs_r3_meta_resolve_major, sift_rs_r3_meta_resolve_minor,
    sift_rs_r3_quar_meta_info,
};
use crate::crt::verify::{
    CExtent, CExtentVisitFn, CFreeExtent, CSegEntry, sift_rs_r3_store_extent_map,
    sift_rs_r3_store_immutable_extents, sift_rs_r3_store_verify,
};
use crate::crt::{CRelFileLocator, pg_rs_call};
use crate::pg::externs::{
    sift_host_buffile_read_exact, sift_host_buffile_write, sift_host_pg_blk_read_copy,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
pub(crate) unsafe fn sift_r3_host_verify_hwm(
    index: *mut HostRel,
    out_hwm: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_hwm, |result| {
            crate::crt::host::leaf::op::verify_hwm(index.cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_verify_read_seg_extents(
    index: *mut HostRel,
    s: *const CSegEntry,
    out_ext: &mut *mut CExtent,
    out_n: &mut u32,
    out_live_first: &mut u32,
    out_live_npages: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match super::outputs(|(result_p2, result_u0, result_u1, result_u2)| {
            crate::crt::host::leaf::op::verify_seg_ext(
                index.cast(),
                s.cast_mut().cast(),
                result_p2,
                result_u0,
                result_u1,
                result_u2,
                err,
            )
        }) {
            Ok((result_p2, result_u0, result_u1, result_u2)) => {
                *out_ext = result_p2.cast();
                *out_n = result_u0 as u32;
                *out_live_first = result_u1 as u32;
                *out_live_npages = result_u2 as u32;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn sift_r3_host_verify_read_wbuf_lanes(
    index: *mut HostRel,
    s: *const CSegEntry,
    out_heads: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::leaf::op::verify_wbuf_lanes(
            index.cast(),
            s.cast_mut().cast(),
            out_heads.cast(),
            err,
        )
    }
}
pub(crate) unsafe fn sift_r3_host_verify_wbuf_next(
    index: *mut HostRel,
    blk: u32,
    gen_id: u64,
    out_next: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_next, |result| {
            crate::crt::host::leaf::op::verify_wbuf_next(
                index.cast(),
                u64::from(blk),
                gen_id,
                result,
                err,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_host_verify_freelist_walk(
    index: *mut HostRel,
    out_hwm: &mut u32,
    cb: unsafe extern "C" fn(u32, *const CFreeExtent, u32, *mut c_void) -> bool,
    arg: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_hwm, |result| {
            pg::sift_crt_pg_walk_freelist(
                index.cast(),
                (cb as *mut u8).cast(),
                arg.cast(),
                result,
                err,
            )
        })
    }
}
pub(crate) unsafe fn sift_r3_host_store_removable(
    index: *mut HostRel,
    fxid: u64,
    out_rem: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_rem, |result| {
            pg::sift_crt_pg_removable(index.cast(), fxid, result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_verify_read_view(
    index: *mut HostRel,
    out_snap: &mut *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_snap, |result| {
            pg::sift_crt_pg_read_view(index.cast(), result, err)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_verify_release_view(
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe { pg::sift_crt_pg_release_view(index.cast(), snap.cast()) };
}
pub(crate) unsafe fn sift_r3_host_verify_dir_read(
    index: *mut HostRel,
    out_snap: &mut *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_snap, |result| {
            pg::sift_crt_pg_read_dir(index.cast(), result, err)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_verify_dir_free(snap: *mut sift_abi::HostSnap) {
    unsafe { crate::crt::host::leaf::q::verify_dir_free(snap.cast()) };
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
pub(crate) struct SiftR3HostVerifySnapInfoArgs<'a0, 'a1> {
    pub(crate) out_next_gen: &'a0 mut u64,
    pub(crate) out_hwm: &'a1 mut u32,
}
pub(crate) unsafe fn sift_r3_host_verify_snap_info(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    out_segs: &mut *const CSegEntry,
    out_nsegs: &mut i32,
    out_chain: &mut *const u32,
    out_nchain: &mut i32,
    out_version: &mut u32,
    SiftR3HostVerifySnapInfoArgs {
        out_next_gen,
        out_hwm,
    }: SiftR3HostVerifySnapInfoArgs<'_, '_>,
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
    st_try!(unsafe {
        sift_host_pg_blk_read_copy(index, blk, bas.cast(), copy.as_mut_ptr().cast(), err)
    });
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
pub(crate) unsafe fn sift_r3_host_verify_rel_nblocks(
    index: *mut HostRel,
    out_nblks: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_nblks, |result| {
            pg::sift_crt_pg_nblocks(index.cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_verify_gate19(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_gate_verify(err) }
}
pub(crate) struct SiftR3HostVerifyCallVisitArgs {
    pub(crate) visit: CExtentVisitFn,
    pub(crate) arg: *mut u8,
    pub(crate) what: *const c_char,
    pub(crate) gen_id: u64,
    pub(crate) start: u32,
    pub(crate) n: u64,
    pub(crate) pending: bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_host_verify_call_visit(
    SiftR3HostVerifyCallVisitArgs {
        visit,
        arg,
        what,
        gen_id,
        start,
        n,
        pending,
        err,
    }: SiftR3HostVerifyCallVisitArgs,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_visit_extent(
            visit.map_or(ptr::null_mut(), |f| (f as *mut u8).cast()),
            arg.cast(),
            what.cast_mut().cast(),
            gen_id,
            u64::from(start),
            n,
            u64::from(pending),
            err,
        )
    }
}
pub(crate) unsafe fn sift_r3_host_bms_add(
    bms: &mut *mut u8,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur = *bms;
    unsafe {
        super::return_value(bms, |result| {
            pg::sift_crt_pg_bms_add(cur.cast(), u64::from(b), result, err)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_bms_next(bms: *const sift_abi::PgBitmapset, prev: i32) -> i32 {
    unsafe {
        (i64::from(super::pg_syms::bms_next_member(
            bms.cast(),
            (i64::from(prev)) as c_int,
        )) as u64) as i32
    }
}
pub(crate) unsafe fn sift_r3_host_palloc(
    bytes: usize,
    out_ptr: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ptr, |result| {
            crate::crt::host::leaf::op::palloc(bytes as u64, result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_repalloc(
    ptr: *mut sift_abi::HostWriteTarget,
    bytes: usize,
    out_ptr: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_resize(ptr, bytes as u64, result, err)
        })
    }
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
pub(crate) unsafe fn sift_r3_host_srun_alloc_in(
    cxt: *mut sift_abi::HostMemCtx,
    bytes: usize,
    out_ptr: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_alloc(cxt.cast(), bytes as u64, result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_srun_repalloc_huge(
    cxt: *mut sift_abi::HostMemCtx,
    ptr: *mut u8,
    bytes: usize,
    out_ptr: &mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_resize_huge(cxt.cast(), ptr.cast(), bytes as u64, result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_srun_resowner_enter(
    slot: *mut *mut sift_abi::handles::ResourceOwnerData,
    out_old: &mut *mut sift_abi::handles::ResourceOwnerData,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_old, |result| {
            pg::sift_crt_pg_enter_owner(slot.cast(), result, err)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_leave(
    old: *mut sift_abi::handles::ResourceOwnerData,
) {
    unsafe { crate::crt::host::leaf::q::resowner_leave(old.cast_const().cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_release(
    owner: *mut sift_abi::handles::ResourceOwnerData,
) {
    unsafe { crate::crt::host::leaf::q::resowner_release(owner.cast_const().cast()) };
}
pub(crate) unsafe fn sift_r3_host_srun_buffile_create(
    cxt: *mut sift_abi::HostMemCtx,
    out_file: &mut *mut sift_abi::HostBufFile,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_file, |result| {
            pg::sift_crt_pg_create_buffile(cxt.cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_srun_buffile_write(
    file: *mut sift_abi::HostBufFile,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_buffile_write(file.cast(), data.cast(), len, err) }
}
pub(crate) unsafe fn sift_r3_host_srun_buffile_seek_block(
    file: *mut sift_abi::HostBufFile,
    blkno: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_seek_block(file.cast(), blkno, err) }
}
pub(crate) unsafe fn sift_r3_host_srun_buffile_read_exact(
    file: *mut sift_abi::HostBufFile,
    dst: *mut u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_buffile_read_exact(file.cast(), dst.cast(), len, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_srun_buffile_close_quiet(file: *mut sift_abi::HostBufFile) {
    unsafe { crate::crt::host::leaf::q::buffile_close_quiet(file.cast_const().cast()) };
}
pub(crate) unsafe fn sift_r3_host_srun_test_phase(
    is_merge: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_run_phase(i64::from(is_merge), err) }
}
#[inline]
pub(crate) fn sift_r3_host_meta_major_memo_slot() -> usize {
    unsafe { pg::sift_crt_pg_memo_slot() as usize }
}
#[inline]
pub(crate) fn sift_r3_host_meta_base_size() -> u32 {
    unsafe { pg::sift_crt_pg_meta_size() as u32 }
}
#[inline]
pub(crate) fn sift_r3_host_meta_module_version() -> *const c_char {
    unsafe { (pg::sift_crt_pg_module_version() as usize as *mut u8).cast() }
}
#[inline]
pub(crate) fn sift_r3_host_meta_new_format_journal() -> bool {
    unsafe { super::pg_syms::sift_new_format_journal }
}
#[inline]
pub(crate) fn sift_r3_host_meta_test_create_f1() -> bool {
    crate::crt::host::leaf::q::meta_test_f1() != 0
}
#[inline]
pub(crate) fn sift_r3_host_meta_format_version() -> i32 {
    unsafe { super::pg_syms::sift_format_version }
}
#[inline]
pub(crate) fn sift_r3_host_meta_format_write_ceiling() -> i32 {
    unsafe { super::pg_syms::sift_format_write_ceiling }
}
pub(crate) unsafe fn sift_r3_host_meta_rel_info(
    rel: *mut HostRel,
    out_oid: &mut u32,
    out_loc: &mut CRelFileLocator,
    out_relkind: &mut c_char,
    out_persistence: &mut c_char,
    out_has_storage: &mut bool,
) {
    let mut info = CMetaRelInfoOut::default();
    unsafe {
        crate::crt::host::leaf::q::meta_rel_info(rel.cast(), (&raw mut info).cast());
        (
            *out_oid,
            *out_loc,
            *out_relkind,
            *out_persistence,
            *out_has_storage,
        ) = (info.oid, info.loc, info.rk, info.pers, info.has_storage);
    }
}
pub(crate) unsafe fn sift_r3_host_meta_peek_block0(
    rel: *mut HostRel,
    out_peek: *mut CMetaPeek,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut oid = 0u32;
    let mut loc = CRelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    let mut rk: c_char = 0;
    let mut pers: c_char = 0;
    let mut has_storage = false;
    unsafe {
        sift_r3_host_meta_rel_info(
            rel,
            &mut oid,
            &mut loc,
            &mut rk,
            &mut pers,
            &mut has_storage,
        );
        if !has_storage {
            *out_peek = CMetaPeek {
                status: SIFT_FMT_EMPTY,
                major: 0,
                minor: 0,
                flags: 0,
                magic: 0,
                used: 0,
            };
            return SiftStatus::Ok;
        }
        if !(crate::crt::host::leaf::q::struct_read_active() != 0)
            && (crate::crt::host::leaf::q::plan_cache_peek(
                (&raw const loc).cast(),
                out_peek.cast(),
            ) != 0)
        {
            return SiftStatus::Ok;
        }
        crate::crt::host::leaf::op::meta_peek_blk0(rel.cast(), out_peek.cast(), err)
    }
}
pub(crate) unsafe fn sift_r3_host_meta_inspect_ops_ptrs(
    out_f2: &mut *const u8,
    out_f1_tbl: &mut *const u8,
    out_f1_dir: &mut *const u8,
) {
    let mut ptrs = [ptr::null::<u8>(); 3];
    unsafe {
        crate::crt::host::leaf::q::meta_ops_ptrs(ptrs.as_mut_ptr().cast());
        *out_f2 = ptrs[0].cast();
        *out_f1_tbl = ptrs[1].cast();
        *out_f1_dir = ptrs[2].cast();
    }
}
#[inline]
pub(crate) fn sift_r3_host_api_am_is_derived(am: i32) -> bool {
    matches!(am, 3..=5)
}
#[inline]
pub(crate) unsafe fn sift_r3_host_tbl_is_table(rel: *mut HostRel) -> bool {
    unsafe { crate::crt::host::leaf::q::tbl_is_table(rel.cast()) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_col_is_index(rel: *mut HostRel) -> bool {
    unsafe { crate::crt::host::leaf::q::col_is_index(rel.cast()) != 0 }
}
pub(crate) unsafe fn sift_r3_host_col_meta_note_failure(
    rel: *mut HostRel,
    ed: *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_col_failure(rel.cast(), ed.cast_mut().cast(), err) }
}
pub(crate) unsafe fn sift_r3_host_col_f1_track_step(
    rel: *mut HostRel,
    out_step: *mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_step, |result| {
            pg::sift_crt_pg_track_step(rel.cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_f2_maint_step(
    rel: *mut HostRel,
    claim: *const u8,
    out_step: *mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_step, |result| {
            pg::sift_crt_pg_maint_step(rel.cast(), claim.cast_mut().cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_r3_host_f2_quarantine_info(
    index: *mut HostRel,
    sqlerrcode: *mut i32,
    reason: *mut c_char,
    reason_len: usize,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ok, |result| {
            pg::sift_crt_pg_quarantine_info(
                index.cast(),
                sqlerrcode.cast(),
                reason.cast(),
                reason_len as u64,
                result,
                err,
            )
        })
    }
}
pub unsafe extern "C" fn sift_meta_peek_format(rel: *mut HostRel) -> CMetaPeek {
    let mut peek = CMetaPeek {
        status: SIFT_FMT_EMPTY,
        major: 0,
        minor: 0,
        flags: 0,
        magic: 0,
        used: 0,
    };
    unsafe { pg_rs_call(rel, |eb| sift_r3_host_meta_peek_block0(rel, &mut peek, eb)) };
    peek
}
pub unsafe extern "C" fn sift_meta_is_f2(rel: *mut HostRel) -> bool {
    unsafe { sift_meta_peek_format(rel).major == SIFT_FORMAT2_MAJOR }
}
pub unsafe extern "C" fn sift_meta_resolve_major(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_rs_call_out(rel, 0u16, |out, eb| {
            sift_rs_r3_meta_resolve_major(rel, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_resolve_minor(rel: *mut HostRel) -> u16 {
    unsafe {
        pg_rs_call_out(rel, 0u16, |out, eb| {
            sift_rs_r3_meta_resolve_minor(rel, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_maint_storage_failed(
    rel: *mut HostRel,
    ed: *const sift_abi::PgErrorData,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_r3_maint_storage_failed(rel, ed.cast(), eb)
        })
    };
}
pub unsafe extern "C" fn sift_maint_storage_step(
    rel: *mut HostRel,
    claim: *const sift_abi::handles::SiftMaintClaim,
) -> c_int {
    let is_ts = unsafe { pg::sift_crt_pg_track_seal(claim.cast()) };
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
            sift_rs_r3_maint_storage_step(rel, claim.cast(), is_ts, out, eb)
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
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_r3_quar_meta_info(index, code, reason, len, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_maint_rescan_db() {
    unsafe {
        pg_global::call(|eb| {
            let (oids_ptr, n): (*mut u32, usize) = match super::outputs(|(result_p0, result_u0)| {
                crate::crt::host::leaf::op::rescan_begin_scan(result_p0, result_u0, eb)
            }) {
                Ok((result_p0, result_u0)) => (result_p0.cast(), result_u0 as usize),
                Err(st) => return st,
            };
            let mut res_st = SiftStatus::Ok;
            for i in 0..n {
                let st_int = sift_r3_host_check_interrupts(eb);
                if st_int != SiftStatus::Ok {
                    res_st = st_int;
                    break;
                }
                let oid = *oids_ptr.add(i);
                let st_one = pg::sift_crt_pg_rescan_one(oid, eb);
                if st_one != SiftStatus::Ok {
                    res_st = st_one;
                    break;
                }
            }
            if !oids_ptr.is_null() {
                sift_par_host_pfree(oids_ptr.cast());
            }
            sift_pg_base::try_status!(res_st);
            pg::sift_crt_pg_end_scan_tx(eb)
        });
    }
}
pub unsafe fn sift_meta_restart_maintenance(index: *mut HostRel, col: bool) {
    unsafe {
        pg_rs_call(index, |eb| {
            let is_der = super::pg_syms::sift_am_oid_is_derived(
                crate::crt::host::leaf::q_sql::sql_rel_am(index.cast()) as u32,
            );
            if is_der {
                let mut wants = false;
                st_try!(pg::sift_crt_pg_restart_derived(index, &mut wants, eb));
                if wants {
                    return pg::sift_crt_pg_derived_request(index.cast(), eb);
                }
                return SiftStatus::Ok;
            }
            let mut peek = CMetaPeek {
                status: SIFT_FMT_EMPTY,
                major: 0,
                minor: 0,
                flags: 0,
                magic: 0,
                used: 0,
            };
            if col {
                st_try!(sift_r3_host_meta_peek_block0(index, &mut peek, eb));
                if peek.major == SIFT_FORMAT2_MAJOR {
                    return pg::sift_crt_pg_rescan(index.cast(), eb);
                }
            }
            pg::sift_crt_pg_request_worker(index.cast(), u64::from(col), eb)
        });
    }
}
