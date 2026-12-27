//! Rust orchestration and unified leaf adapters replacing verify, sortruns, and
//! meta_peek sections of `src/host_pg/core_io.c` and `src/host_pg/core_io_ext.c`.

use super::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{sift_par_host_pfree, sift_r3_host_check_interrupts};
use crate::abi::pg_types::CMetaRelInfoOut;
use crate::crt::meta_peek::{
    CMetaPeek, SIFT_FMT_EMPTY, SIFT_FORMAT2_MAJOR, sift_rs_r3_maint_storage_failed,
    sift_rs_r3_maint_storage_step, sift_rs_r3_meta_peek_page, sift_rs_r3_meta_resolve_major,
    sift_rs_r3_meta_resolve_minor, sift_rs_r3_quar_meta_info,
};
use crate::crt::sortruns::{
    CSortRun, CSortRunCur, CSortRunSet, sift_rs_r3_srun_add, sift_rs_r3_srun_cur_chunk,
    sift_rs_r3_srun_cur_init, sift_rs_r3_srun_cur_peek, sift_rs_r3_srun_range,
};
use crate::crt::verify::{
    CExtent, CExtentVisitFn, CFreeExtent, CSegEntry, sift_rs_r3_store_block_extents,
    sift_rs_r3_store_extent_map, sift_rs_r3_store_immutable_extents, sift_rs_r3_store_orphans,
    sift_rs_r3_store_segment_blocks_since, sift_rs_r3_store_verify,
};
use crate::crt::{CRelFileLocator, pg_rs_call};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

use crate::pg::externs::sift_host_pg_blk_read_copy;
use crate::pg::externs::sift_host_pg_buffile_read;
use crate::pg::externs::sift_host_pg_buffile_write;

// ---- Verify host adapters ----

pub(crate) unsafe fn sift_r3_host_verify_hwm(
    index: *mut c_void,
    out_hwm: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads metapage high_water under SHARE lock.
    unsafe {
        super::return_value(out_hwm, |result| {
            super::leaf_op::verify_hwm(index, result, err)
        })
    }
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
        super::outputs(|(result_p2, result_u0, result_u1, result_u2)| {
            super::leaf_op::verify_seg_ext(
                index,
                s.cast_mut().cast(),
                result_p2,
                result_u0,
                result_u1,
                result_u2,
                err,
            )
        })
    } {
        Ok((result_p2, result_u0, result_u1, result_u2)) => {
            // SAFETY: caller pointers are valid and writable.
            unsafe {
                *out_ext = result_p2.cast();
                *out_n = result_u0 as u32;
                *out_live_first = result_u1 as u32;
                *out_live_npages = result_u2 as u32;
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
    unsafe { super::leaf_op::verify_wbuf_lanes(index, s.cast_mut().cast(), out_heads.cast(), err) }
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
        super::return_value(out_next, |result| {
            super::leaf_op::verify_wbuf_next(index, u64::from(blk), gen_id, result, err)
        })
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
        super::return_value(out_hwm, |result| {
            pg::sift_crt_pg_walk_freelist(index, cb as *mut c_void, arg, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_store_removable(
    index: *mut c_void,
    fxid: u64,
    out_rem: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `sift_store_removable` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_rem, |result| {
            pg::sift_crt_pg_removable(index, fxid, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_verify_read_view(
    index: *mut c_void,
    out_snap: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: locks maint page SHARE and calls `sift_dir_read`.
    unsafe {
        super::return_value(out_snap, |result| {
            pg::sift_crt_pg_read_view(index, result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_verify_release_view(index: *mut c_void, snap: *mut c_void) {
    // SAFETY: frees snapshot and unlocks maint page.
    unsafe {
        super::leaf_q::verify_rel_view(index, snap);
    }
}

pub(crate) unsafe fn sift_r3_host_verify_dir_read(
    index: *mut c_void,
    out_snap: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `sift_dir_read` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_snap, |result| {
            pg::sift_crt_pg_read_dir(index, result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_verify_dir_free(snap: *mut c_void) {
    // SAFETY: calls `sift_dir_free`.
    unsafe {
        super::leaf_q::verify_dir_free(snap);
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
        super::leaf_q::verify_snap_info(snap, (&raw mut info).cast());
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
    let bas = unsafe { super::memory_transactions::sift_r3_host_maint_ring() };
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
            let opaque = copy.as_ptr().add(pd_special as usize);
            *out_type = opaque.cast::<u16>().read_unaligned();
            *out_gen = opaque.add(8).cast::<u64>().read_unaligned();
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
    unsafe {
        super::return_value(out_nblks, |result| {
            pg::sift_crt_pg_nblocks(index, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_verify_gate19(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `SIFT_TEST_GATE(sift_test_check_gate, 19)` under `SIFT_HOST_TRY`.
    unsafe { pg::sift_crt_pg_gate_verify(err) }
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
        pg::sift_crt_pg_visit_extent(
            visit.map_or(ptr::null_mut(), |f| f as *mut c_void),
            arg,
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
    bms: *mut *mut c_void,
    b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur = unsafe { *bms };
    // SAFETY: `bms_add_member` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(bms, |result| {
            pg::sift_crt_pg_bms_add(cur, u64::from(b), result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_bms_next(bms: *const c_void, prev: i32) -> i32 {
    // SAFETY: `bms_next_member`.
    unsafe {
        (i64::from(super::pg_syms::bms_next_member(
            bms,
            (i64::from(prev)) as c_int,
        )) as u64) as i32
    }
}

pub(crate) unsafe fn sift_r3_host_palloc(
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `palloc` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_ptr, |result| {
            super::leaf_op::palloc(bytes as u64, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_repalloc(
    ptr: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `repalloc` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_resize(ptr, bytes as u64, result, err)
        })
    }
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
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_alloc(cxt, bytes as u64, result, err)
        })
    }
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
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_resize_huge(cxt, ptr, bytes as u64, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_srun_resowner_enter(
    slot: *mut *mut c_void,
    out_old: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates/enters `sift_sortruns` ResourceOwner under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_old, |result| {
            pg::sift_crt_pg_enter_owner(slot.cast(), result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_leave(old: *mut c_void) {
    // SAFETY: restores `CurrentResourceOwner`.
    unsafe {
        super::leaf_q::resowner_leave(old);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_srun_resowner_release(owner: *mut c_void) {
    // SAFETY: releases and deletes ResourceOwner.
    unsafe {
        super::leaf_q::resowner_release(owner);
    }
}

pub(crate) unsafe fn sift_r3_host_srun_buffile_create(
    cxt: *mut c_void,
    out_file: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates temp BufFile in `cxt` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_file, |result| {
            pg::sift_crt_pg_create_buffile(cxt, result, err)
        })
    }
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
    unsafe { pg::sift_crt_pg_seek_block(file, blkno, err) }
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
        super::leaf_q::buffile_close_quiet(file);
    }
}

pub(crate) unsafe fn sift_r3_host_srun_test_phase(
    is_merge: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: waits on sortrun test phase gate under `SIFT_TESTING`.
    unsafe { pg::sift_crt_pg_run_phase(i64::from(is_merge), err) }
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
    unsafe { pg::sift_crt_pg_memo_slot() as usize }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_base_size() -> u32 {
    unsafe { pg::sift_crt_pg_meta_size() as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_module_version() -> *const c_char {
    unsafe { (pg::sift_crt_pg_module_version() as usize as *mut c_void).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_new_format_journal() -> bool {
    unsafe { super::pg_syms::sift_new_format_journal }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_test_create_f1() -> bool {
    unsafe { super::leaf_q::meta_test_f1() != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_format_version() -> i32 {
    unsafe { super::pg_syms::sift_format_version }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_format_write_ceiling() -> i32 {
    unsafe { super::pg_syms::sift_format_write_ceiling }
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
        super::leaf_q::meta_rel_info(rel, (&raw mut info).cast());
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
        if !(super::leaf_q::struct_read_active() != 0)
            && (super::leaf_q::plan_cache_peek((&raw const loc).cast(), out_peek.cast()) != 0)
        {
            return SiftStatus::Ok;
        }
        super::leaf_op::meta_peek_blk0(rel, out_peek.cast(), err)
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
        super::leaf_q::meta_ops_ptrs(ptrs.as_mut_ptr().cast());
        *out_f2 = ptrs[0];
        *out_f1_tbl = ptrs[1];
        *out_f1_dir = ptrs[2];
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_api_am_is_derived(am: i32) -> bool {
    matches!(am, 3..=5)
}

#[inline]
pub(crate) unsafe fn sift_r3_host_tbl_is_table(rel: *mut c_void) -> bool {
    unsafe { super::leaf_q::tbl_is_table(rel) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_col_is_index(rel: *mut c_void) -> bool {
    unsafe { super::leaf_q::col_is_index(rel) != 0 }
}

pub(crate) unsafe fn sift_r3_host_col_meta_note_failure(
    rel: *mut c_void,
    ed: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_col_failure(rel, ed.cast_mut(), err) }
}

pub(crate) unsafe fn sift_r3_host_col_f1_track_step(
    rel: *mut c_void,
    out_step: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_step, |result| {
            pg::sift_crt_pg_track_step(rel, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_f2_maint_step(
    rel: *mut c_void,
    claim: *const c_void,
    out_step: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_step, |result| {
            pg::sift_crt_pg_maint_step(rel, claim.cast_mut(), result, err)
        })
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
        super::return_value(out_ok, |result| {
            pg::sift_crt_pg_quarantine_info(
                index,
                sqlerrcode.cast(),
                reason.cast(),
                reason_len as u64,
                result,
                err,
            )
        })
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
    let is_ts = unsafe { pg::sift_crt_pg_track_seal(claim) };
    // SAFETY: calls Rust `meta_peek::sift_rs_r3_maint_storage_step`.
    unsafe {
        pg_rs_call_out(rel, 0, |out, eb| {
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
            let (oids_ptr, n): (*mut u32, usize) = match super::outputs(|(result_p0, result_u0)| {
                super::leaf_op::rescan_begin_scan(result_p0, result_u0, eb)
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
            if res_st != SiftStatus::Ok {
                return res_st;
            }
            pg::sift_crt_pg_end_scan_tx(eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_restart_maintenance(index: *mut c_void, col: bool) {
    // SAFETY: restarts maintenance for derived, f2, or f1 index.
    unsafe {
        pg_rs_call(index, |eb| {
            let is_der =
                super::pg_syms::sift_am_oid_is_derived(super::leaf_q_sql::sql_rel_am(index) as u32);
            if is_der {
                let mut wants = false;
                st_try!(pg::sift_crt_pg_restart_derived(index, &mut wants, eb));
                if wants {
                    return pg::sift_crt_pg_derived_request(index, eb);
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
                    return pg::sift_crt_pg_rescan(index, eb);
                }
            }
            pg::sift_crt_pg_request_worker(index, u64::from(col), eb)
        });
    }
}
