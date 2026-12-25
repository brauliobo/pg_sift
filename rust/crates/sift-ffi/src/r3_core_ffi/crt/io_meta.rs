//! Rust orchestration and unified leaf adapters replacing verify, sortruns, and
//! meta_peek sections of `src/host_pg/core_io.c` and `src/host_pg/core_io_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_BMS_ADD, OP_BUFFILE_CREATE, OP_BUFFILE_SEEK, OP_COL_F1_TRACK_STEP, OP_COL_NOTE_FAILURE,
    OP_DER_REQUEST, OP_DER_RESTART_SUBXACT, OP_F2_MAINT_STEP, OP_F2_QUAR_INFO, OP_F2_RESCAN_REL,
    OP_MAINT_REQ_WORKER, OP_MCXT_ALLOC, OP_MCXT_REPALLOC_HUGE, OP_META_PEEK_BLK0, OP_PALLOC,
    OP_REL_NBLOCKS, OP_REPALLOC, OP_RESCAN_BEGIN_SCAN, OP_RESCAN_END_TX, OP_RESCAN_SUBXACT_ONE,
    OP_RESOWNER_ENTER, OP_SRUN_TEST_PHASE, OP_VERIFY_CALL_VISIT, OP_VERIFY_DIR_READ,
    OP_VERIFY_FREELIST, OP_VERIFY_GATE19, OP_VERIFY_HWM, OP_VERIFY_READ_VIEW, OP_VERIFY_SEG_EXT,
    OP_VERIFY_STORE_REM, OP_VERIFY_WBUF_LANES, OP_VERIFY_WBUF_NEXT, Q_API_AM_IS_DER, Q_BMS_NEXT,
    Q_BUFFILE_CLOSE_QUIET, Q_COL_IS_INDEX, Q_META_BASE_SIZE, Q_META_FMT_CEIL, Q_META_FMT_VER,
    Q_META_MEMO_SLOT, Q_META_MOD_VER, Q_META_NEW_FMT_J, Q_META_OPS_PTRS, Q_META_REL_INFO,
    Q_META_TEST_F1, Q_PLAN_CACHE_PEEK, Q_RESOWNER_LEAVE, Q_RESOWNER_RELEASE, Q_STRUCT_READ_ACTIVE,
    Q_TBL_IS_TABLE, Q_VERIFY_DIR_FREE, Q_VERIFY_REL_VIEW, Q_VERIFY_SNAP_INFO, crt_call, crt_q,
    crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_i32, crt_ret_ptr, crt_ret_u32, crt_void,
    sift_par_host_pfree, sift_r3_host_check_interrupts,
};
use crate::r3_core_ffi::meta_peek::{
    CMetaPeek, SIFT_FMT_EMPTY, SIFT_FORMAT2_MAJOR, sift_rs_r3_maint_storage_failed,
    sift_rs_r3_maint_storage_step, sift_rs_r3_meta_peek_page, sift_rs_r3_meta_resolve_major,
    sift_rs_r3_meta_resolve_minor, sift_rs_r3_quar_meta_info,
};
use crate::r3_core_ffi::sortruns::{
    CSortRun, CSortRunCur, CSortRunSet, sift_rs_r3_srun_add, sift_rs_r3_srun_cur_chunk,
    sift_rs_r3_srun_cur_init, sift_rs_r3_srun_cur_peek, sift_rs_r3_srun_range,
};
use crate::r3_core_ffi::verify::{
    CExtent, CExtentVisitFn, CFreeExtent, CSegEntry, sift_rs_r3_store_block_extents,
    sift_rs_r3_store_extent_map, sift_rs_r3_store_immutable_extents, sift_rs_r3_store_orphans,
    sift_rs_r3_store_segment_blocks_since, sift_rs_r3_store_verify,
};
use crate::r3_core_ffi::{CRelFileLocator, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

unsafe extern "C" {
    fn sift_host_pg_buffile_write(
        f: *mut c_void,
        data: *const c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_host_pg_buffile_read(
        f: *mut c_void,
        dst: *mut c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_host_pg_blk_read_copy(
        rel: *mut c_void,
        blk: u32,
        bas: *mut c_void,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

// ---- Verify host adapters ----

pub(crate) unsafe fn sift_r3_host_verify_hwm(
    index: *mut c_void,
    out_hwm: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads metapage high_water under SHARE lock.
    unsafe { crt_ret_u32(OP_VERIFY_HWM, &[index], &[], &[], out_hwm, err) }
}

pub(crate) unsafe fn sift_r3_host_verify_read_seg_extents(
    index: *mut c_void,
    s: *const CSegEntry,
    out_ext: *mut *mut CExtent,
    out_n: *mut u32,
    out_live_first: *mut u32,
    out_live_npages: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads segment header block and copies extents under `SIFT_HOST_TRY`.
    match unsafe {
        crt_call(
            OP_VERIFY_SEG_EXT,
            &[index, s.cast_mut().cast()],
            &[],
            &[],
            err,
        )
    } {
        Ok(a) => {
            // SAFETY: caller pointers are valid and writable.
            unsafe {
                *out_ext = a.p[2].cast();
                *out_n = a.u[0] as u32;
                *out_live_first = a.u[1] as u32;
                *out_live_npages = a.u[2] as u32;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_verify_read_wbuf_lanes(
    index: *mut c_void,
    s: *const CSegEntry,
    out_heads: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads write-buffer header lane heads under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_VERIFY_WBUF_LANES,
            &[index, s.cast_mut().cast(), out_heads.cast()],
            &[],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_verify_wbuf_next(
    index: *mut c_void,
    blk: u32,
    gen_id: u64,
    out_next: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads next wbuf block under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_u32(
            OP_VERIFY_WBUF_NEXT,
            &[index],
            &[u64::from(blk), gen_id],
            &[],
            out_next,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_verify_freelist_walk(
    index: *mut c_void,
    out_hwm: *mut u32,
    cb: unsafe extern "C" fn(u32, *const CFreeExtent, u32, *mut c_void) -> bool,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: walks freelist pages under meta SHARE lock.
    unsafe {
        crt_ret_u32(
            OP_VERIFY_FREELIST,
            &[index, cb as *mut c_void, arg],
            &[],
            &[],
            out_hwm,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_store_removable(
    index: *mut c_void,
    fxid: u64,
    out_rem: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `sift_store_removable` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_bool(OP_VERIFY_STORE_REM, &[index], &[fxid], &[], out_rem, err) }
}

pub(crate) unsafe fn sift_r3_host_verify_read_view(
    index: *mut c_void,
    out_snap: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: locks maint page SHARE and calls `sift_dir_read`.
    unsafe { crt_ret_ptr(OP_VERIFY_READ_VIEW, &[index], &[], &[], out_snap, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_verify_release_view(index: *mut c_void, snap: *mut c_void) {
    // SAFETY: frees snapshot and unlocks maint page.
    unsafe {
        crt_q(Q_VERIFY_REL_VIEW, index, snap, 0);
    }
}

pub(crate) unsafe fn sift_r3_host_verify_dir_read(
    index: *mut c_void,
    out_snap: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `sift_dir_read` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_VERIFY_DIR_READ, &[index], &[], &[], out_snap, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_verify_dir_free(snap: *mut c_void) {
    // SAFETY: calls `sift_dir_free`.
    unsafe {
        crt_q(Q_VERIFY_DIR_FREE, snap, ptr::null(), 0);
    }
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
    snap: *const c_void,
    out_segs: *mut *const CSegEntry,
    out_nsegs: *mut i32,
    out_chain: *mut *const u32,
    out_nchain: *mut i32,
    out_version: *mut u32,
    out_next_gen: *mut u64,
    out_hwm: *mut u32,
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
    // SAFETY: extracts fields from `SiftDirSnapshot`.
    unsafe {
        crt_q(Q_VERIFY_SNAP_INFO, snap, (&raw mut info).cast(), 0);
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
    index: *mut c_void,
    blk: u32,
    out_ok: *mut bool,
    out_type: *mut u16,
    out_gen: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads 8 KiB page copy via `sift_host_pg_blk_read_copy` and validates layout in Rust.
    let mut copy = [0u8; 8192];
    let bas = unsafe { super::runtime_ext::sift_r3_host_maint_ring() };
    st_try!(unsafe { sift_host_pg_blk_read_copy(index, blk, bas, copy.as_mut_ptr().cast(), err) });
    // Standard PG page layout check: pd_lower >= 24, pd_upper >= pd_lower, pd_special == 8192 - 16 = 8176, pd_pagesize_version == 8192 | 4
    let pd_lower = u16::from_ne_bytes([copy[12], copy[13]]);
    let pd_upper = u16::from_ne_bytes([copy[14], copy[15]]);
    let pd_special = u16::from_ne_bytes([copy[16], copy[17]]);
    let opaque_sz = 16u16; // sizeof(SiftPageOpaqueData)
    let ok = pd_special == 8192 - opaque_sz
        && pd_lower >= 24
        && pd_lower <= pd_upper
        && pd_upper <= pd_special;
    // SAFETY: caller pointers are valid.
    unsafe {
        *out_ok = ok;
        if ok {
            let op = copy.as_ptr().add(pd_special as usize);
            *out_type = u16::from_ne_bytes([*op.add(8), *op.add(9)]);
            // Read opaque via C query to stay 100% layout-exact across versions
            let mut gen_v = 0u64;
            let ty = crt_q(
                super::Q_WT_META_STATE,
                copy.as_ptr().cast(),
                (&raw mut gen_v).cast(),
                10,
            );
            *out_ok = (ty >> 16) != 0;
            if *out_ok {
                *out_type = (ty & 0xFFFF) as u16;
                *out_gen = gen_v;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_host_verify_rel_nblocks(
    index: *mut c_void,
    out_nblks: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `RelationGetNumberOfBlocks` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_u32(OP_REL_NBLOCKS, &[index], &[], &[], out_nblks, err) }
}

pub(crate) unsafe fn sift_r3_host_verify_gate19(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `SIFT_TEST_GATE(sift_test_check_gate, 19)` under `SIFT_HOST_TRY`.
    unsafe { crt_void(OP_VERIFY_GATE19, &[], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_verify_call_visit(
    visit: CExtentVisitFn,
    arg: *mut c_void,
    what: *const c_char,
    gen_id: u64,
    start: u32,
    n: u64,
    pending: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `SiftExtentVisit` callback under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_VERIFY_CALL_VISIT,
            &[
                visit.map_or(ptr::null_mut(), |f| f as *mut c_void),
                arg,
                what.cast_mut().cast(),
            ],
            &[gen_id, u64::from(start), n, u64::from(pending)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_bms_add(
    bms: *mut *mut c_void,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur = unsafe { *bms };
    // SAFETY: `bms_add_member` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_BMS_ADD, &[cur], &[u64::from(b)], &[], bms, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_bms_next(bms: *const c_void, prev: i32) -> i32 {
    // SAFETY: `bms_next_member`.
    unsafe { crt_q(Q_BMS_NEXT, bms, ptr::null(), i64::from(prev)) as i32 }
}

pub(crate) unsafe fn sift_r3_host_palloc(
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `palloc` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_PALLOC, &[], &[bytes as u64], &[], out_ptr, err) }
}

pub(crate) unsafe fn sift_r3_host_repalloc(
    ptr: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `repalloc` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_REPALLOC, &[ptr], &[bytes as u64], &[], out_ptr, err) }
}

// ---- Verify direct C-ABI exports ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_immutable_extents(
    index: *mut c_void,
    s: *const CSegEntry,
    nextents: *mut c_int,
) -> *mut CExtent {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_immutable_extents`.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_immutable_extents(index, s, nextents, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_extent_map(
    index: *mut c_void,
    visit: CExtentVisitFn,
    arg: *mut c_void,
) {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_extent_map`.
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_r3_store_extent_map(index, visit, arg, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_segment_blocks_since(
    index: *mut c_void,
    snap: *const c_void,
    before: *const c_void,
) -> *mut c_void {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_segment_blocks_since`.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_segment_blocks_since(index, snap, before, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_orphans(
    index: *mut c_void,
    seen: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_orphans`.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_orphans(index, seen, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_block_extents(
    set: *const c_void,
    n: *mut c_int,
) -> *mut CExtent {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_block_extents`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_store_block_extents(set, n, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_verify(index: *mut c_void) {
    // SAFETY: calls Rust `verify::sift_rs_r3_store_verify`.
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_store_verify(index, eb)) };
}

// ---- Sortruns host adapters & direct C-ABI exports ----

pub(crate) unsafe fn sift_r3_host_srun_alloc_in(
    cxt: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `MemoryContextAlloc` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_MCXT_ALLOC, &[cxt], &[bytes as u64], &[], out_ptr, err) }
}

pub(crate) unsafe fn sift_r3_host_srun_repalloc_huge(
    cxt: *mut c_void,
    ptr: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `repalloc_huge` or `MemoryContextAllocHuge` under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_ptr(
            OP_MCXT_REPALLOC_HUGE,
            &[cxt, ptr],
            &[bytes as u64],
            &[],
            out_ptr,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_srun_resowner_enter(
    slot: *mut *mut c_void,
    out_old: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates/enters `sift_sortruns` ResourceOwner under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_RESOWNER_ENTER, &[slot.cast()], &[], &[], out_old, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_leave(old: *mut c_void) {
    // SAFETY: restores `CurrentResourceOwner`.
    unsafe {
        crt_q(Q_RESOWNER_LEAVE, old, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_release(owner: *mut c_void) {
    // SAFETY: releases and deletes ResourceOwner.
    unsafe {
        crt_q(Q_RESOWNER_RELEASE, owner, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_srun_buffile_create(
    cxt: *mut c_void,
    out_file: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates temp BufFile in `cxt` under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_BUFFILE_CREATE, &[cxt], &[], &[], out_file, err) }
}

pub(crate) unsafe fn sift_r3_host_srun_buffile_write(
    file: *mut c_void,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to canonical `sift_host_pg_buffile_write`.
    unsafe { sift_host_pg_buffile_write(file, data.cast(), len, err) }
}

pub(crate) unsafe fn sift_r3_host_srun_buffile_seek_block(
    file: *mut c_void,
    blkno: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `BufFileSeekBlock` under `SIFT_HOST_TRY`.
    unsafe { crt_void(OP_BUFFILE_SEEK, &[file], &[], &[blkno], err) }
}

pub(crate) unsafe fn sift_r3_host_srun_buffile_read_exact(
    file: *mut c_void,
    dst: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates directly to canonical `sift_host_pg_buffile_read`.
    unsafe { sift_host_pg_buffile_read(file, dst.cast(), len, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_srun_buffile_close_quiet(file: *mut c_void) {
    // SAFETY: closes BufFile ignoring errors.
    unsafe {
        crt_q(Q_BUFFILE_CLOSE_QUIET, file, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_srun_test_phase(
    is_merge: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: waits on sortrun test phase gate under `SIFT_TESTING`.
    unsafe { crt_void(OP_SRUN_TEST_PHASE, &[], &[], &[i64::from(is_merge)], err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_cur_init(
    c: *mut CSortRunCur,
    run: *const CSortRun,
    recsz: u32,
    cxt: *mut c_void,
) {
    // SAFETY: initializes sort-run cursor.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_srun_cur_init(c, run, recsz, cxt, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_cur_peek(c: *mut CSortRunCur) -> *const c_void {
    // SAFETY: peeks next sort-run record.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_r3_srun_cur_peek(c, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_cur_chunk(c: *mut CSortRunCur, n: *mut u32) -> *const c_void {
    // SAFETY: reads contiguous sort-run chunk.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_r3_srun_cur_chunk(c, n, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_add(s: *mut CSortRunSet, recs: *const c_void, n: u64) {
    // SAFETY: appends records to sort-run set.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_r3_srun_add(s, recs, n, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_range(
    s: *const CSortRunSet,
    lo: u64,
    hi: u64,
    out: *mut *mut c_void,
    n: *mut u32,
    cap: *mut u32,
) {
    // SAFETY: reads range of sort-run records.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_srun_range(s, lo, hi, out, n, cap, eb)
        });
    }
}

// ---- MetaPeek host adapters & direct C-ABI exports ----

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_major_memo_slot() -> usize {
    unsafe { crt_q(Q_META_MEMO_SLOT, ptr::null(), ptr::null(), 0) as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_base_size() -> u32 {
    unsafe { crt_q(Q_META_BASE_SIZE, ptr::null(), ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_module_version() -> *const c_char {
    unsafe { crt_q_ptr(Q_META_MOD_VER, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_new_format_journal() -> bool {
    unsafe { crt_q_bool(Q_META_NEW_FMT_J, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_test_create_f1() -> bool {
    unsafe { crt_q_bool(Q_META_TEST_F1, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_format_version() -> i32 {
    unsafe { crt_q(Q_META_FMT_VER, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_format_write_ceiling() -> i32 {
    unsafe { crt_q(Q_META_FMT_CEIL, ptr::null(), ptr::null(), 0) as i32 }
}

#[repr(C)]
#[derive(Default)]
struct CMetaRelInfoOut {
    oid: u32,
    loc: CRelFileLocator,
    rk: c_char,
    pers: c_char,
    has_storage: bool,
}

pub(crate) unsafe fn sift_r3_host_meta_rel_info(
    rel: *mut c_void,
    out_oid: *mut u32,
    out_loc: *mut CRelFileLocator,
    out_relkind: *mut c_char,
    out_persistence: *mut c_char,
    out_has_storage: *mut bool,
) {
    let mut info = CMetaRelInfoOut::default();
    // SAFETY: reads PG `Relation` header fields.
    unsafe {
        crt_q(Q_META_REL_INFO, rel, (&raw mut info).cast(), 0);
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
    rel: *mut c_void,
    out_peek: *mut CMetaPeek,
    err: *mut SiftErrBuf,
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
    // SAFETY: checks storage flag and plan cache before reading block 0.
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
        if !crt_q_bool(Q_STRUCT_READ_ACTIVE, ptr::null(), ptr::null(), 0)
            && crt_q_bool(
                Q_PLAN_CACHE_PEEK,
                (&raw const loc).cast(),
                out_peek.cast(),
                0,
            )
        {
            return SiftStatus::Ok;
        }
        crt_void(OP_META_PEEK_BLK0, &[rel, out_peek.cast()], &[], &[], err)
    }
}

pub(crate) unsafe extern "C" fn sift_crt_meta_peek_page(
    is_new: bool,
    layout_ok: bool,
    ptype: u16,
    used: u32,
    data: *const u8,
) -> CMetaPeek {
    // SAFETY: delegates directly to `meta_peek::sift_rs_r3_meta_peek_page`.
    unsafe { sift_rs_r3_meta_peek_page(is_new, layout_ok, ptype, used, data) }
}

pub(crate) unsafe fn sift_r3_host_meta_inspect_ops_ptrs(
    out_f2: *mut *const c_void,
    out_f1_tbl: *mut *const c_void,
    out_f1_dir: *mut *const c_void,
) {
    let mut ptrs = [ptr::null::<c_void>(); 3];
    // SAFETY: reads static inspect ops vtable pointers.
    unsafe {
        crt_q(Q_META_OPS_PTRS, ptrs.as_mut_ptr().cast(), ptr::null(), 0);
        *out_f2 = ptrs[0];
        *out_f1_tbl = ptrs[1];
        *out_f1_dir = ptrs[2];
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_api_am_is_derived(am: i32) -> bool {
    unsafe { crt_q_bool(Q_API_AM_IS_DER, ptr::null(), ptr::null(), i64::from(am)) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_tbl_is_table(rel: *mut c_void) -> bool {
    unsafe { crt_q_bool(Q_TBL_IS_TABLE, rel, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_col_is_index(rel: *mut c_void) -> bool {
    unsafe { crt_q_bool(Q_COL_IS_INDEX, rel, ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_col_meta_note_failure(
    rel: *mut c_void,
    ed: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_COL_NOTE_FAILURE, &[rel, ed.cast_mut()], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_col_f1_track_step(
    rel: *mut c_void,
    out_step: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_i32(OP_COL_F1_TRACK_STEP, &[rel], &[], &[], out_step, err) }
}

pub(crate) unsafe fn sift_r3_host_f2_maint_step(
    rel: *mut c_void,
    claim: *const c_void,
    out_step: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_i32(
            OP_F2_MAINT_STEP,
            &[rel, claim.cast_mut()],
            &[],
            &[],
            out_step,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_f2_quarantine_info(
    index: *mut c_void,
    sqlerrcode: *mut i32,
    reason: *mut c_char,
    reason_len: usize,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_F2_QUAR_INFO,
            &[index, sqlerrcode.cast(), reason.cast()],
            &[reason_len as u64],
            &[],
            out_ok,
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_peek_format(rel: *mut c_void) -> CMetaPeek {
    let mut peek = CMetaPeek {
        status: SIFT_FMT_EMPTY,
        major: 0,
        minor: 0,
        flags: 0,
        magic: 0,
        used: 0,
    };
    // SAFETY: peeks block 0 format via `sift_r3_host_meta_peek_block0`.
    unsafe { pg_rs_call(rel, |eb| sift_r3_host_meta_peek_block0(rel, &mut peek, eb)) };
    peek
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_is_f2(rel: *mut c_void) -> bool {
    // SAFETY: delegates to `sift_meta_peek_format`.
    unsafe { sift_meta_peek_format(rel).major == SIFT_FORMAT2_MAJOR }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_resolve_major(rel: *mut c_void) -> u16 {
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_meta_resolve_major`.
    unsafe {
        pg_rs_call_out(rel, 0u16, |out, eb| {
            sift_rs_r3_meta_resolve_major(rel, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_resolve_minor(rel: *mut c_void) -> u16 {
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_meta_resolve_minor`.
    unsafe {
        pg_rs_call_out(rel, 0u16, |out, eb| {
            sift_rs_r3_meta_resolve_minor(rel, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_storage_failed(rel: *mut c_void, ed: *const c_void) {
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_maint_storage_failed`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_r3_maint_storage_failed(rel, ed, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_storage_step(rel: *mut c_void, claim: *const c_void) -> c_int {
    // `claim->kind` is the third field (`Oid db, Oid rel, SiftMaintKind kind`, offset 8).
    let kind = unsafe { *(claim.cast::<u8>().add(8).cast::<c_int>()) };
    let is_track_seal = kind == 2; // SIFT_MK_TRACK_SEAL == 2 (verified via query if needed)
    let is_ts = unsafe { crt_q_bool(Q_API_AM_IS_DER, claim, ptr::null(), -1) };
    let _ = is_track_seal;
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_maint_storage_step`.
    unsafe {
        pg_rs_call_out(rel, 0 as c_int, |out, eb| {
            sift_rs_r3_maint_storage_step(rel, claim, is_ts, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_quar_meta_info(
    index: *mut c_void,
    code: *mut c_int,
    reason: *mut c_char,
    len: usize,
) -> bool {
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_quar_meta_info`.
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_r3_quar_meta_info(index, code, reason, len, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rescan_db() {
    // SAFETY: begins tx, scans pg_class for sift rels, runs per-rel subxact rescan loop, commits tx.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut oids_ptr: *mut u32 = ptr::null_mut();
            let mut n = 0usize;
            match crt_call(OP_RESCAN_BEGIN_SCAN, &[], &[], &[], eb) {
                Ok(a) => {
                    oids_ptr = a.p[0].cast();
                    n = a.u[0] as usize;
                }
                Err(st) => return st,
            }
            let mut res_st = SiftStatus::Ok;
            for i in 0..n {
                let st_int = sift_r3_host_check_interrupts(eb);
                if st_int != SiftStatus::Ok {
                    res_st = st_int;
                    break;
                }
                let oid = *oids_ptr.add(i);
                let st_one = crt_void(OP_RESCAN_SUBXACT_ONE, &[], &[u64::from(oid)], &[], eb);
                if st_one != SiftStatus::Ok {
                    res_st = st_one;
                    break;
                }
            }
            sift_par_host_pfree(oids_ptr.cast());
            if res_st != SiftStatus::Ok {
                return res_st;
            }
            crt_void(OP_RESCAN_END_TX, &[], &[], &[], eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_restart_maintenance(index: *mut c_void, col: bool) {
    // SAFETY: restarts maintenance for derived, f2, or f1 index.
    unsafe {
        pg_rs_call(index, |eb| {
            let is_der = crt_q_bool(Q_API_AM_IS_DER, index, ptr::null(), -2);
            if is_der {
                let mut wants = false;
                st_try!(crt_ret_bool(
                    OP_DER_RESTART_SUBXACT,
                    &[index],
                    &[],
                    &[],
                    &mut wants,
                    eb
                ));
                if wants {
                    return crt_void(OP_DER_REQUEST, &[index], &[], &[], eb);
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
                    return crt_void(OP_F2_RESCAN_REL, &[index], &[], &[], eb);
                }
            }
            crt_void(OP_MAINT_REQ_WORKER, &[index], &[u64::from(col)], &[], eb)
        });
    }
}
