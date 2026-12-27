//! Rust orchestration and unified leaf adapters replacing writer and reader
//! sections of `src/host_pg/core_io.c` and `src/host_pg/core_io_ext.c`.

use super::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, HostWriteTarget, SiftErrBuf, SiftStatus};

use crate::crt::verify::CExtent;
use crate::crt::writer::{
    CExtentList, CStreamWriter, CWriteBytesFn, sift_rs_r3_bulk_trim_spare,
    sift_rs_r3_extents_subtract, sift_rs_r3_sw_finish, sift_rs_r3_sw_write, sift_rs_r3_wt_reserve,
};
use crate::crt::{INVALID_BLOCK_NUMBER, pg_rs_call};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

use crate::abi::consts::SIFT_META_BM25_64BIT;

// ---- Writer host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_is_bulk(wt: *const HostWriteTarget) -> bool {
    unsafe { crate::crt::host::leaf::q::wt_is_bulk(wt) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_expect(wt: *const c_void) -> u64 {
    unsafe { crate::crt::host::leaf::q::wt_expect(wt) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_wt_index(wt: *const HostWriteTarget) -> *mut c_void {
    unsafe { crate::crt::host::leaf::q::wt_index(wt) as usize as *mut c_void }
}

pub(crate) unsafe fn sift_r3_host_wt_spare_take(
    wt: *mut HostWriteTarget,
    want: u32,
    min: u32,
    out_start: &mut u32,
    out_got: *mut u32,
) -> bool {
    unsafe {
        let wt = &mut *wt.cast::<super::pg_syms::CSiftWriteTarget>();
        for i in 0..wt.nspare {
            let e = &mut *wt.spare.add(i as usize);
            if e.nblocks >= min {
                let take = e.nblocks.min(want);
                *out_start = e.start;
                *out_got = take;
                e.start += take;
                e.nblocks -= take;
                if e.nblocks == 0 {
                    *e = *wt.spare.add((wt.nspare - 1) as usize);
                    wt.nspare -= 1;
                }
                return true;
            }
        }
        false
    }
}

pub(crate) unsafe fn sift_r3_host_wt_bulk_take(
    wt: *mut HostWriteTarget,
    want: u32,
    out_start: &mut u32,
    out_overflow: &mut bool,
) {
    unsafe {
        let wt = &mut *wt.cast::<super::pg_syms::CSiftWriteTarget>();
        sift_rs_r3_bulk_trim_spare(wt.spare.cast(), &mut wt.nspare, &mut wt.next);
        *out_start = wt.next;
        let end = u64::from(wt.next) + u64::from(want);
        *out_overflow = end > u64::from(crate::crt::MAX_BLOCK_NUMBER);
        if !*out_overflow {
            wt.next = end as u32;
        }
    }
}

pub(crate) unsafe fn sift_r3_host_wt_shared_take(
    wt: *mut HostWriteTarget,
    want: u32,
    min: u32,
    out_start: &mut u32,
    out_got: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: locks meta EXCLUSIVE and allocates blocks under `SIFT_HOST_TRY`.
    match unsafe {
        super::outputs(|(result_u2, result_u3)| {
            crate::crt::host::leaf::op_io::wt_shared_take(
                wt,
                u64::from(want),
                u64::from(min),
                result_u2,
                result_u3,
                err,
            )
        })
    } {
        Ok((result_u2, result_u3)) => {
            // SAFETY: caller out pointers are valid.
            unsafe {
                *out_start = result_u2 as u32;
                *out_got = result_u3 as u32;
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
    unsafe { crate::crt::host::leaf::op_io::wt_spare_push(wt, u64::from(start), u64::from(n), err) }
}

pub(crate) unsafe fn sift_r3_host_wt_log_batch(
    wt: *mut HostWriteTarget,
    blknos: *const u32,
    pages_base: *mut u8,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: logs batch of pages under `SIFT_HOST_TRY`.
    unsafe {
        crate::crt::host::leaf::op_io::wt_log_batch(
            wt,
            blknos.cast_mut().cast(),
            pages_base.cast(),
            i64::from(n),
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
    unsafe { crate::crt::host::leaf::op_io::wt_put_bulk(wt, page.cast(), u64::from(blkno), err) }
}

pub(crate) unsafe fn sift_r3_host_wt_get_page(
    wt: *mut c_void,
    local_slot: *mut u8,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: obtains bulk write buffer or returns `local_slot`.
    unsafe {
        super::return_value(out_page, |result| {
            crate::crt::host::leaf::op_io::wt_get_page(wt, local_slot.cast(), result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_init_data(page: *mut u8, ptype: u16, gen_id: u64) {
    // SAFETY: initializes Sift page header + opaque.
    unsafe {
        crate::crt::host::leaf::q::page_init_data(
            page.cast(),
            (&raw const gen_id).cast(),
            i64::from(ptype),
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_set_used(page: *mut u8, used: usize) {
    // SAFETY: sets `pd_lower` to reflect used payload bytes.
    unsafe { crate::crt::host::leaf::q::page_set_used(page.cast(), used as i64) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_page_data_ptr(page: *mut u8) -> *mut u8 {
    // SAFETY: returns `SiftPageGetData(page)`.
    unsafe {
        (crate::crt::host::leaf::q::page_data_ptr(page.cast()) as usize as *mut c_void).cast()
    }
}

pub(crate) unsafe fn sift_r3_host_extlist_add(
    list: *mut CExtentList,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends block to extent list under `SIFT_HOST_TRY`.
    unsafe { pg::sift_crt_pg_extent_add(list.cast(), u64::from(blk), err) }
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
        pg::sift_crt_pg_write_bytes(
            emit.map_or(ptr::null_mut(), |f| f as *mut c_void),
            arg,
            data.cast_mut(),
            len as u64,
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
    unsafe { pg::sift_crt_pg_spool_write(spool, data.cast_mut(), len as u64, err) }
}

pub(crate) unsafe fn sift_r3_host_wt_alloc_in_owner(
    wt: *mut HostWriteTarget,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates in `GetMemoryChunkContext(wt)` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_alloc_owner(wt, bytes as u64, result, err)
        })
    }
}

// ---- Writer & StreamWriter direct C-ABI exports ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_index(wt: *const HostWriteTarget) -> *mut HostRel {
    unsafe { sift_r3_host_wt_index(wt).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_bm25_f21(wt: *const HostWriteTarget) -> bool {
    unsafe { crate::crt::host::leaf::q::wt_bm25_f21(wt) != 0 }
}

pub unsafe fn sift_wt_bulk_pages(wt: *mut HostWriteTarget, bytes: usize) {
    unsafe { crate::crt::host::leaf::q::wt_set_bulk_pages(wt, bytes as i64) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_expect(wt: *mut HostWriteTarget, bytes: u64) {
    unsafe { crate::crt::host::leaf::q::wt_set_expect(wt, bytes as i64) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_pace_worker(wt: *mut HostWriteTarget) {
    let paced = crate::crt::worker::sift_worker_paced();
    unsafe { crate::crt::host::leaf::q::wt_pace_worker(wt, i64::from(paced)) };
}

pub unsafe fn sift_wt_charge(wt: *mut HostWriteTarget, pages: u64) {
    unsafe { crate::crt::host::leaf::q::wt_charge(wt, pages as i64) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_publish(wt: *mut HostWriteTarget, chg: *const c_void) {
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt).cast(), |eb| {
            pg::sift_crt_pg_publish_dir(wt, chg.cast_mut(), eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_abort(wt: *mut HostWriteTarget) {
    // SAFETY: releases taken extents on abort and resets counts.
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt).cast(), |eb| {
            crate::crt::host::leaf::op_io::wt_store_update_rel(wt, core::ptr::null_mut(), 0, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_begin(index: *mut HostRel, mode: c_int) -> *mut HostWriteTarget {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_io::wt_begin(index.cast(), i64::from(mode), result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_init_meta_ex(
    wt: *mut HostWriteTarget,
    k1: f32,
    b: f32,
    hash: u32,
    flags: u32,
) {
    unsafe { crate::crt::host::leaf::op_io::wt_init_meta(wt, k1, b, hash, flags, ptr::null()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_init_meta(
    wt: *mut HostWriteTarget,
    opts: *const c_void,
    hash: u32,
    cfg: *const c_char,
) {
    // SAFETY: computes flags in Rust using format version and test knobs, then initializes metapage.
    unsafe {
        let mut flags = SIFT_META_LONG_WORDS;
        let fmt_v = super::io_meta::sift_r3_host_meta_format_version();
        let test_f1 = super::io_meta::sift_r3_host_meta_test_create_f1();
        #[cfg(feature = "testing")]
        let segfmt_ok = matches!(super::pg_syms::sift_test_segfmt, 0 | 10..);
        #[cfg(not(feature = "testing"))]
        let segfmt_ok = true;
        if fmt_v >= 1 && segfmt_ok && !test_f1 {
            flags |= SIFT_META_BM25_64BIT;
        }
        let (k1, b) = if opts.is_null() {
            (0.0, 0.0)
        } else {
            let opts = opts.cast::<u8>();
            (
                *opts.add(16).cast::<f64>() as f32,
                *opts.add(24).cast::<f64>() as f32,
            )
        };
        crate::crt::host::leaf::op_io::wt_init_meta(wt, k1, b, hash, flags, cfg);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_reserve(wt: *mut HostWriteTarget, nblocks: u32) -> u32 {
    unsafe {
        pg_rs_call_out(
            sift_r3_host_wt_index(wt).cast(),
            INVALID_BLOCK_NUMBER,
            |out, eb| sift_rs_r3_wt_reserve(wt, nblocks, out, eb),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_reserve_below(
    wt: *mut HostWriteTarget,
    want: u32,
    min: u32,
    limit: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(
            sift_r3_host_wt_index(wt).cast(),
            INVALID_BLOCK_NUMBER,
            |out, eb| match super::outputs(|(result_u3, result_ret)| {
                crate::crt::host::leaf::op_io::wt_reserve_below(
                    wt,
                    u64::from(want),
                    u64::from(min),
                    u64::from(limit),
                    result_ret,
                    result_u3,
                    eb,
                )
            }) {
                Ok((result_u3, result_ret)) => {
                    *got = result_u3 as u32;
                    *out = result_ret as u32;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_put_page(wt: *mut HostWriteTarget, blkno: u32, page: *mut c_char) {
    unsafe {
        pg_rs_call(sift_r3_host_wt_index(wt).cast(), |eb| {
            crate::crt::host::leaf::op_io::wt_put_page(wt, page.cast(), u64::from(blkno), eb)
        });
    }
}

/// Fallible `sift_wt_write_page` returning `SiftStatus` without longjmp.
///
/// # Safety
/// `wt`, `page`, `out_blk`, and `err` must be valid.
pub(crate) unsafe fn wt_write_page_try(
    wt: *mut HostWriteTarget,
    page: *mut c_char,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = 0u32;
    // SAFETY: reserves one block via Rust writer core (never longjmps).
    st_try!(unsafe { sift_rs_r3_wt_reserve(wt, 1, &mut blk, err) });

    st_try!(unsafe {
        crate::crt::host::leaf::op_io::wt_put_page(wt, page.cast(), u64::from(blk), err)
    });
    // SAFETY: `out_blk` is writable.
    unsafe { *out_blk = blk };
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_write_page(wt: *mut HostWriteTarget, page: *mut c_char) -> u32 {
    // SAFETY: reserves one block and puts page.
    unsafe {
        let b = sift_wt_reserve(wt, 1);
        sift_wt_put_page(wt, b, page);
        b
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_finish(wt: *mut HostWriteTarget) {
    unsafe {
        let target = wt.cast::<super::pg_syms::CSiftWriteTarget>();
        let idx = (*target).index;
        if (*target).mode == SIFT_WRITE_LAYOUT {
            pg_rs_call(idx, |eb| {
                crate::crt::host::leaf::op_io::wt_finish_layout(wt, eb)
            });
        } else if sift_r3_host_wt_is_bulk(wt) {
            sift_rs_r3_bulk_trim_spare(
                (*target).spare,
                &raw mut (*target).nspare,
                &raw mut (*target).next,
            );
            pg_rs_call(idx, |eb| {
                crate::crt::host::leaf::op_io::wt_finish_bulk(wt, eb)
            });
        } else if (*target).nspare > 0 {
            sift_wt_release(wt, (*target).spare, (*target).nspare);
        } else {
            (*target).nspare = 0;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_release(wt: *mut HostWriteTarget, ext: *mut CExtent, n: c_int) {
    // SAFETY: releases extents to store and subtracts from `wt->taken` via Rust `sift_rs_r3_extents_subtract`.
    unsafe {
        let idx = sift_r3_host_wt_index(wt);
        pg_rs_call(idx.cast(), |eb| {
            st_try!(crate::crt::host::leaf::op_io::wt_store_update_rel(
                wt,
                ext.cast(),
                i64::from(n),
                eb
            ));
            let target = wt.cast::<super::pg_syms::CSiftWriteTarget>();
            let taken_p = (*target).taken;
            let mut ntaken = (*target).ntaken;
            let mut out_taken = ptr::null_mut();
            st_try!(sift_rs_r3_extents_subtract(
                wt,
                taken_p,
                &mut ntaken,
                ext,
                n,
                &mut out_taken,
                eb
            ));
            (*target).taken = out_taken;
            (*target).ntaken = ntaken;
            (*target).maxtaken = ntaken;
            (*target).nspare = 0;
            SiftStatus::Ok
        });
    }
}

unsafe fn sw_alloc_zero(eb: *mut SiftErrBuf) -> Result<*mut CStreamWriter, SiftStatus> {
    let mut raw: *mut c_void = ptr::null_mut();

    let st = unsafe {
        super::return_value(&mut raw, |result| {
            crate::crt::host::leaf::op::palloc0(
                core::mem::size_of::<CStreamWriter>() as u64,
                result,
                eb,
            )
        })
    };
    if st == SiftStatus::Ok {
        Ok(raw.cast())
    } else {
        Err(st)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin(
    wt: *mut HostWriteTarget,
    gen_id: u64,
) -> *mut CStreamWriter {
    // SAFETY: allocates and initializes `CStreamWriter` matching `core_io_ext.c`.
    unsafe {
        pg_rs_call_out(
            sift_r3_host_wt_index(wt).cast(),
            ptr::null_mut(),
            |out, eb| {
                let sw_ptr = match sw_alloc_zero(eb) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                let sw = &mut *sw_ptr;
                sw.wt = wt.cast();
                sw.gen_id = gen_id;
                sw.grow = 16;
                let mut ext_raw: *mut c_void = ptr::null_mut();
                st_try!(super::return_value(&mut ext_raw, |result| {
                    crate::crt::host::leaf::op::palloc(
                        (16 * core::mem::size_of::<CExtent>()) as u64,
                        result,
                        eb,
                    )
                }));
                sw.ext.ext = ext_raw.cast();
                sw.ext.n = 0;
                sw.ext.cap = 16;
                sw.ext.max = crate::crt::host::leaf::q::test_max_extents() as c_int;
                if !sift_r3_host_wt_is_bulk(wt) {
                    let mut local: *mut c_void = ptr::null_mut();
                    st_try!(super::return_value(&mut local, |result| {
                        pg::sift_crt_pg_alloc_local(result, eb)
                    }));
                    sw.local = local.cast();
                }
                *out = sw_ptr;
                SiftStatus::Ok
            },
        )
    }
}

pub unsafe fn sift_sw_begin_spool(spool: *mut c_void) -> *mut CStreamWriter {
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

pub unsafe fn sift_sw_begin_emit(emit: CWriteBytesFn, arg: *mut c_void) -> *mut CStreamWriter {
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
            sift_r3_host_wt_index(wt.cast())
        };
        pg_rs_call(idx.cast(), |eb| sift_rs_r3_sw_write(sw, data, len, eb));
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
            sift_r3_host_wt_index(wt.cast())
        };
        pg_rs_call_out(idx.cast(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_sw_finish(sw, nextents, out, eb)
        })
    }
}

pub(crate) use super::io_reader::*;
use crate::abi::consts::{SIFT_META_LONG_WORDS, SIFT_WRITE_LAYOUT};
