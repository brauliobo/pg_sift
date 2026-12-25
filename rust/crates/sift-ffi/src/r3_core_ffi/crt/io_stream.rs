//! Rust orchestration and unified leaf adapters replacing writer and reader
//! sections of `src/host_pg/core_io.c` and `src/host_pg/core_io_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_MCXT_ALLOC_OWNER, OP_PALLOC0, OP_SR_COPY_STREAM, OP_SR_INIT_ENV, OP_SR_LOCK_CHECK,
    OP_SR_MULTI_WAVE, OP_SR_READ_BUF, OP_SR_READ_RANGE, OP_SR_READ_RANGES, OP_SR_STREAM_BEGIN,
    OP_SR_STREAM_NEXT, OP_SW_ALLOC_LOCAL, OP_SW_CALL_EMIT, OP_SW_EXTLIST_ADD, OP_SW_SPOOL_WRITE,
    OP_WT_BEGIN, OP_WT_FINISH_BULK, OP_WT_FINISH_LAYOUT, OP_WT_GET_PAGE, OP_WT_INIT_META_EX,
    OP_WT_LOG_BATCH, OP_WT_PUBLISH, OP_WT_PUT_BULK, OP_WT_PUT_PAGE, OP_WT_RESERVE_BELOW,
    OP_WT_SHARED_TAKE, OP_WT_SPARE_PUSH, OP_WT_STORE_UPDATE_REL, Q_PAGE_DATA_PTR, Q_PAGE_INIT_DATA,
    Q_PAGE_SET_USED, Q_SR_EFF_IO_CONC, Q_SR_IO_COMBINE, Q_SR_PREFETCH_LIM, Q_SR_RELEASE_BUF,
    Q_SR_SH_BLKS_READ, Q_SR_STREAM_END, Q_SR_TEST_AHEAD_COLD, Q_SR_UNLOCK_BUF, Q_TEST_MAX_EXTENTS,
    Q_WT_BM25_F21, Q_WT_BULK_TAKE, Q_WT_CHARGE, Q_WT_EXPECT, Q_WT_INDEX, Q_WT_IS_BULK,
    Q_WT_META_STATE, Q_WT_PACE_WORKER, Q_WT_SET_BULK_PAGES, Q_WT_SET_EXPECT, Q_WT_SPARE_TAKE,
    crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_ptr, crt_ret_u32, crt_ret_u64, crt_void,
};
use crate::r3_core_ffi::reader::{
    CMultiRange, CSrRange, CStreamReader, sift_rs_r3_sr_get, sift_rs_r3_sr_init,
    sift_rs_r3_sr_page_block, sift_rs_r3_sr_prefetch, sift_rs_r3_sr_prefetch_multi,
    sift_rs_r3_sr_read_ranges,
};
use crate::r3_core_ffi::verify::CExtent;
use crate::r3_core_ffi::writer::{
    CExtentList, CStreamWriter, CWriteBytesFn, sift_rs_r3_bulk_trim_spare,
    sift_rs_r3_extents_subtract, sift_rs_r3_sw_finish, sift_rs_r3_sw_write, sift_rs_r3_wt_reserve,
};
use crate::r3_core_ffi::{INVALID_BLOCK_NUMBER, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

const SIFT_WRITE_SHARED: c_int = 1;
const SIFT_WRITE_LAYOUT: c_int = 3;
const SIFT_META_LONG_WORDS: u32 = 256;
const SIFT_META_BM25_64BIT: u32 = 2048;

// ---- Writer host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_is_bulk(wt: *const c_void) -> bool {
    unsafe { crt_q_bool(Q_WT_IS_BULK, wt, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_expect(wt: *const c_void) -> u64 {
    unsafe { crt_q(Q_WT_EXPECT, wt, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_index(wt: *const c_void) -> *mut c_void {
    unsafe { crt_q_ptr(Q_WT_INDEX, wt, ptr::null(), 0) }
}

#[repr(C)]
struct CWtTakeArgs {
    want: u32,
    min: u32,
    start: u32,
    got: u32,
}

pub(crate) unsafe fn sift_r3_host_wt_spare_take(
    wt: *mut c_void,
    want: u32,
    min: u32,
    out_start: *mut u32,
    out_got: *mut u32,
) -> bool {
    let mut args = CWtTakeArgs {
        want,
        min,
        start: 0,
        got: 0,
    };
    // SAFETY: takes spare extent from `SiftWriteTarget`.
    let ok = unsafe { crt_q_bool(Q_WT_SPARE_TAKE, wt, (&raw mut args).cast(), 0) };
    if ok {
        // SAFETY: caller out pointers are valid.
        unsafe {
            *out_start = args.start;
            *out_got = args.got;
        }
    }
    ok
}

pub(crate) unsafe fn sift_r3_host_wt_bulk_take(
    wt: *mut c_void,
    want: u32,
    out_start: *mut u32,
    out_overflow: *mut bool,
) {
    let mut start = 0u32;
    // SAFETY: reserves blocks in bulk write target.
    let ovf = unsafe { crt_q_bool(Q_WT_BULK_TAKE, wt, (&raw mut start).cast(), i64::from(want)) };
    // SAFETY: caller out pointers are valid.
    unsafe {
        *out_overflow = ovf;
        if !ovf {
            *out_start = start;
        }
    }
}

pub(super) unsafe fn call_p_u2(
    op: u32,
    p0: *mut c_void,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> Result<super::SiftCrtLeafArgs, SiftStatus> {
    // SAFETY: dispatches `(p0, u0, u1)` leaf call under `SIFT_HOST_TRY`.
    unsafe { crt_call(op, &[p0], &[u0, u1], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_wt_shared_take(
    wt: *mut c_void,
    want: u32,
    min: u32,
    out_start: *mut u32,
    out_got: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: locks meta EXCLUSIVE and allocates blocks under `SIFT_HOST_TRY`.
    match unsafe { call_p_u2(OP_WT_SHARED_TAKE, wt, u64::from(want), u64::from(min), err) } {
        Ok(a) => {
            // SAFETY: caller out pointers are valid.
            unsafe {
                *out_start = a.u[2] as u32;
                *out_got = a.u[3] as u32;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_wt_spare_push(
    wt: *mut c_void,
    start: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends spare extent under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_WT_SPARE_PUSH,
            &[wt],
            &[u64::from(start), u64::from(n)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_wt_log_batch(
    wt: *mut c_void,
    blknos: *const u32,
    pages_base: *mut u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: logs batch of pages under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_WT_LOG_BATCH,
            &[wt, blknos.cast_mut().cast(), pages_base.cast()],
            &[],
            &[i64::from(n)],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_wt_put_bulk(
    wt: *mut c_void,
    blkno: u32,
    page: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: puts bulk/logged page under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_WT_PUT_BULK,
            &[wt, page.cast()],
            &[u64::from(blkno)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_wt_get_page(
    wt: *mut c_void,
    local_slot: *mut u8,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: obtains bulk write buffer or returns `local_slot`.
    unsafe {
        crt_ret_ptr(
            OP_WT_GET_PAGE,
            &[wt, local_slot.cast()],
            &[],
            &[],
            out_page.cast(),
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_init_data(page: *mut u8, ptype: u16, gen_id: u64) {
    // SAFETY: initializes Sift page header + opaque.
    unsafe {
        crt_q(
            Q_PAGE_INIT_DATA,
            page.cast(),
            (&raw const gen_id).cast(),
            i64::from(ptype),
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_set_used(page: *mut u8, used: usize) {
    // SAFETY: sets `pd_lower` to reflect used payload bytes.
    unsafe {
        crt_q(Q_PAGE_SET_USED, page.cast(), ptr::null(), used as i64);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_data_ptr(page: *mut u8) -> *mut u8 {
    // SAFETY: returns `SiftPageGetData(page)`.
    unsafe { crt_q_ptr(Q_PAGE_DATA_PTR, page.cast(), ptr::null(), 0).cast() }
}

pub(crate) unsafe fn sift_r3_host_extlist_add(
    list: *mut CExtentList,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends block to extent list under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_SW_EXTLIST_ADD,
            &[list.cast()],
            &[u64::from(blk)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sw_call_emit(
    emit: CWriteBytesFn,
    arg: *mut c_void,
    data: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `SiftWriteBytes` callback under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_SW_CALL_EMIT,
            &[
                emit.map_or(ptr::null_mut(), |f| f as *mut c_void),
                arg,
                data.cast_mut(),
            ],
            &[len as u64],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_sw_spool_write(
    spool: *mut c_void,
    data: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: writes bytes to `SiftSpool` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_SW_SPOOL_WRITE,
            &[spool, data.cast_mut()],
            &[len as u64],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_wt_alloc_in_owner(
    wt: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates in `GetMemoryChunkContext(wt)` under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_ptr(
            OP_MCXT_ALLOC_OWNER,
            &[wt],
            &[bytes as u64],
            &[],
            out_ptr,
            err,
        )
    }
}

// ---- Writer & StreamWriter direct C-ABI exports ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_index(wt: *const c_void) -> *mut c_void {
    unsafe { sift_r3_host_wt_index(wt) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_bm25_f21(wt: *const c_void) -> bool {
    unsafe { crt_q_bool(Q_WT_BM25_F21, wt, ptr::null(), 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_bulk_pages(wt: *mut c_void, bytes: usize) {
    unsafe {
        crt_q(Q_WT_SET_BULK_PAGES, wt, ptr::null(), bytes as i64);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_expect(wt: *mut c_void, bytes: u64) {
    unsafe {
        crt_q(Q_WT_SET_EXPECT, wt, ptr::null(), bytes as i64);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_pace_worker(wt: *mut c_void) {
    let paced = crate::r3_core_ffi::worker::sift_worker_paced();
    unsafe {
        crt_q(Q_WT_PACE_WORKER, wt, ptr::null(), i64::from(paced));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_charge(wt: *mut c_void, pages: u64) {
    unsafe {
        crt_q(Q_WT_CHARGE, wt, ptr::null(), pages as i64);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_publish(wt: *mut c_void, chg: *const c_void) {
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt), |eb| {
            crt_void(OP_WT_PUBLISH, &[wt, chg.cast_mut()], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_abort(wt: *mut c_void) {
    // SAFETY: releases taken extents on abort and resets counts.
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt), |eb| {
            crt_void(OP_WT_STORE_UPDATE_REL, &[wt], &[], &[0], eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_begin(index: *mut c_void, mode: c_int) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            crt_ret_ptr(OP_WT_BEGIN, &[index], &[], &[i64::from(mode)], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_init_meta_ex(
    wt: *mut c_void,
    k1: f32,
    b: f32,
    hash: u32,
    flags: u32,
) {
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt), |eb| {
            crt_void(
                OP_WT_INIT_META_EX,
                &[wt, ptr::null_mut()],
                &[
                    u64::from(k1.to_bits()),
                    u64::from(b.to_bits()),
                    u64::from(hash),
                    u64::from(flags),
                ],
                &[0],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_init_meta(
    wt: *mut c_void,
    opts: *const c_void,
    hash: u32,
    cfg: *const c_char,
) {
    // SAFETY: computes flags in Rust using format version and test knobs, then initializes metapage.
    unsafe {
        let mut flags = SIFT_META_LONG_WORDS;
        let fmt_v = super::io_meta::sift_r3_host_meta_format_version();
        let test_f1 = super::io_meta::sift_r3_host_meta_test_create_f1();
        let segfmt_ok = crt_q_bool(Q_WT_META_STATE, ptr::null(), ptr::null(), 11);
        if fmt_v >= 1 && segfmt_ok && !test_f1 {
            flags |= SIFT_META_BM25_64BIT;
        }
        pg_rs_call(sift_r3_host_wt_index(wt), |eb| {
            crt_void(
                OP_WT_INIT_META_EX,
                &[wt, opts.cast_mut(), cfg.cast_mut().cast()],
                &[0, 0, u64::from(hash), u64::from(flags)],
                &[1],
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_reserve(wt: *mut c_void, nblocks: u32) -> u32 {
    unsafe {
        pg_rs_call_out(
            sift_r3_host_wt_index(wt),
            INVALID_BLOCK_NUMBER,
            |out, eb| sift_rs_r3_wt_reserve(wt, nblocks, out, eb),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_reserve_below(
    wt: *mut c_void,
    want: u32,
    min: u32,
    limit: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(
            sift_r3_host_wt_index(wt),
            INVALID_BLOCK_NUMBER,
            |out, eb| match crt_call(
                OP_WT_RESERVE_BELOW,
                &[wt],
                &[u64::from(want), u64::from(min), u64::from(limit)],
                &[],
                eb,
            ) {
                Ok(a) => {
                    *got = a.u[3] as u32;
                    *out = a.ret as u32;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_put_page(wt: *mut c_void, blkno: u32, page: *mut c_char) {
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt), |eb| {
            crt_void(
                OP_WT_PUT_PAGE,
                &[wt, page.cast()],
                &[u64::from(blkno)],
                &[],
                eb,
            )
        });
    }
}

/// Fallible `sift_wt_write_page` returning `SiftStatus` without longjmp.
///
/// # Safety
/// `wt`, `page`, `out_blk`, and `err` must be valid.
pub(crate) unsafe fn wt_write_page_try(
    wt: *mut c_void,
    page: *mut c_char,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = 0u32;
    // SAFETY: reserves one block via Rust writer core (never longjmps).
    st_try!(unsafe { sift_rs_r3_wt_reserve(wt, 1, &mut blk, err) });
    // SAFETY: writes page via `OP_WT_PUT_PAGE` under `SIFT_HOST_TRY`.
    st_try!(unsafe {
        crt_void(
            OP_WT_PUT_PAGE,
            &[wt, page.cast()],
            &[u64::from(blk)],
            &[],
            err,
        )
    });
    // SAFETY: `out_blk` is writable.
    unsafe { *out_blk = blk };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_write_page(wt: *mut c_void, page: *mut c_char) -> u32 {
    // SAFETY: reserves one block and puts page.
    unsafe {
        let b = sift_wt_reserve(wt, 1);
        sift_wt_put_page(wt, b, page);
        b
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_finish(wt: *mut c_void) {
    // SAFETY: handles LAYOUT, SHARED, and BULK finish modes, delegating spare trimming/subtraction to Rust.
    unsafe {
        let idx = sift_r3_host_wt_index(wt);
        let mode = crt_q(Q_WT_META_STATE, wt, ptr::null(), 0) as c_int;
        if mode == SIFT_WRITE_LAYOUT {
            pg_rs_call(idx, |eb| crt_void(OP_WT_FINISH_LAYOUT, &[wt], &[], &[], eb));
            return;
        }
        if !sift_r3_host_wt_is_bulk(wt) {
            pg_rs_call(idx, |eb| {
                let mut spare_p: *mut CExtent = ptr::null_mut();
                let mut nspare = 0i32;
                let mut taken_p: *mut CExtent = ptr::null_mut();
                let mut ntaken = 0i32;
                let mut info = [ptr::null_mut::<c_void>(); 2];
                let counts = crt_q(Q_WT_META_STATE, wt, info.as_mut_ptr().cast(), 1);
                spare_p = info[0].cast();
                taken_p = info[1].cast();
                nspare = (counts & 0xFFFF_FFFF) as i32;
                ntaken = (counts >> 32) as i32;
                if nspare > 0 {
                    st_try!(crt_void(
                        OP_WT_STORE_UPDATE_REL,
                        &[wt, spare_p.cast()],
                        &[],
                        &[i64::from(nspare)],
                        eb
                    ));
                    let mut out_taken: *mut CExtent = ptr::null_mut();
                    st_try!(sift_rs_r3_extents_subtract(
                        wt,
                        taken_p,
                        &mut ntaken,
                        spare_p,
                        nspare,
                        &mut out_taken,
                        eb,
                    ));
                    crt_q(
                        Q_WT_META_STATE,
                        wt,
                        out_taken.cast(),
                        20 + i64::from(ntaken),
                    );
                } else {
                    crt_q(Q_WT_META_STATE, wt, ptr::null(), 2);
                }
                SiftStatus::Ok
            });
            return;
        }
        // Bulk finish: trim spare tail in Rust, then write freelist/meta/dir via leaf op.
        let mut spare_ptr: *mut CExtent = ptr::null_mut();
        let mut nspare: i32 = 0;
        let mut next_blk: u32 = 0;
        let mut params = [0u64; 3];
        crt_q(Q_WT_META_STATE, wt, params.as_mut_ptr().cast(), 3);
        spare_ptr = params[0] as usize as *mut CExtent;
        nspare = params[1] as i32;
        next_blk = params[2] as u32;
        sift_rs_r3_bulk_trim_spare(spare_ptr, &mut nspare, &mut next_blk);
        params[1] = nspare as u32 as u64;
        params[2] = u64::from(next_blk);
        crt_q(Q_WT_META_STATE, wt, params.as_ptr().cast(), 4);
        pg_rs_call(idx, |eb| crt_void(OP_WT_FINISH_BULK, &[wt], &[], &[], eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_release(wt: *mut c_void, ext: *mut CExtent, n: c_int) {
    // SAFETY: releases extents to store and subtracts from `wt->taken` via Rust `sift_rs_r3_extents_subtract`.
    unsafe {
        let idx = sift_r3_host_wt_index(wt);
        pg_rs_call(idx, |eb| {
            st_try!(crt_void(
                OP_WT_STORE_UPDATE_REL,
                &[wt, ext.cast()],
                &[],
                &[i64::from(n)],
                eb
            ));
            let mut info = [ptr::null_mut::<c_void>(); 2];
            let counts = crt_q(Q_WT_META_STATE, wt, info.as_mut_ptr().cast(), 1);
            let taken_p: *mut CExtent = info[1].cast();
            let mut ntaken = (counts >> 32) as i32;
            let mut out_taken: *mut CExtent = ptr::null_mut();
            st_try!(sift_rs_r3_extents_subtract(
                wt,
                taken_p,
                &mut ntaken,
                ext,
                n,
                &mut out_taken,
                eb
            ));
            crt_q(
                Q_WT_META_STATE,
                wt,
                out_taken.cast(),
                20 + i64::from(ntaken),
            );
            SiftStatus::Ok
        });
    }
}

unsafe fn sw_alloc_zero(eb: *mut SiftErrBuf) -> Result<*mut CStreamWriter, SiftStatus> {
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY: allocates zeroed `CStreamWriter` via `OP_PALLOC0`.
    let st = unsafe {
        crt_ret_ptr(
            OP_PALLOC0,
            &[],
            &[core::mem::size_of::<CStreamWriter>() as u64],
            &[],
            &mut raw,
            eb,
        )
    };
    if st == SiftStatus::Ok {
        Ok(raw.cast())
    } else {
        Err(st)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin(wt: *mut c_void, gen_id: u64) -> *mut CStreamWriter {
    // SAFETY: allocates and initializes `CStreamWriter` matching `core_io_ext.c`.
    unsafe {
        pg_rs_call_out(sift_r3_host_wt_index(wt), ptr::null_mut(), |out, eb| {
            let sw_ptr = match sw_alloc_zero(eb) {
                Ok(p) => p,
                Err(st) => return st,
            };
            let sw = &mut *sw_ptr;
            sw.wt = wt;
            sw.gen_id = gen_id;
            sw.grow = 16;
            let mut ext_raw: *mut c_void = ptr::null_mut();
            st_try!(crt_ret_ptr(
                super::OP_PALLOC,
                &[],
                &[(16 * core::mem::size_of::<CExtent>()) as u64],
                &[],
                &mut ext_raw,
                eb,
            ));
            sw.ext.ext = ext_raw.cast();
            sw.ext.n = 0;
            sw.ext.cap = 16;
            sw.ext.max = crt_q(Q_TEST_MAX_EXTENTS, ptr::null(), ptr::null(), 0) as c_int;
            if !sift_r3_host_wt_is_bulk(wt) {
                let mut local: *mut c_void = ptr::null_mut();
                st_try!(crt_ret_ptr(
                    OP_SW_ALLOC_LOCAL,
                    &[],
                    &[],
                    &[],
                    &mut local,
                    eb
                ));
                sw.local = local.cast();
            }
            *out = sw_ptr;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin_spool(spool: *mut c_void) -> *mut CStreamWriter {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let sw_ptr = match sw_alloc_zero(eb) {
                Ok(p) => p,
                Err(st) => return st,
            };
            (*sw_ptr).spool = spool;
            *out = sw_ptr;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin_emit(
    emit: CWriteBytesFn,
    arg: *mut c_void,
) -> *mut CStreamWriter {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let sw_ptr = match sw_alloc_zero(eb) {
                Ok(p) => p,
                Err(st) => return st,
            };
            (*sw_ptr).emit = emit;
            (*sw_ptr).emit_arg = arg;
            *out = sw_ptr;
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write(sw: *mut CStreamWriter, data: *const c_void, len: usize) {
    unsafe {
        let wt = (*sw).wt;
        let idx = if wt.is_null() {
            ptr::null_mut()
        } else {
            sift_r3_host_wt_index(wt)
        };
        pg_rs_call(idx, |eb| sift_rs_r3_sw_write(sw, data, len, eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_finish(
    sw: *mut CStreamWriter,
    nextents: *mut c_int,
) -> *mut CExtent {
    unsafe {
        let wt = (*sw).wt;
        let idx = if wt.is_null() {
            ptr::null_mut()
        } else {
            sift_r3_host_wt_index(wt)
        };
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_r3_sw_finish(sw, nextents, out, eb)
        })
    }
}

pub(crate) use super::io_reader::*;
