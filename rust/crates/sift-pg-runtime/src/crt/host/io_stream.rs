use super::pg;
use crate::abi::consts::SIFT_META_BM25_64BIT;
use crate::crt::host::leaf::{op, op_io, q};
use crate::crt::verify::CExtent;
use crate::crt::worker;
use crate::crt::writer::{
    CStreamWriter, CWriteBytesFn, sift_rs_r3_bulk_trim_spare, sift_rs_r3_extents_subtract,
    sift_rs_r3_sw_finish, sift_rs_r3_sw_write, sift_rs_r3_wt_reserve,
};
use crate::crt::{INVALID_BLOCK_NUMBER, pg_rs_call};
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRel, HostWriteTarget, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
#[inline]
pub(crate) unsafe fn sift_r3_host_wt_is_bulk(wt: *const HostWriteTarget) -> bool {
    unsafe { q::wt_is_bulk(wt) != 0 }
}
pub(crate) use crate::crt::host::leaf::q::wt_expect as sift_r3_host_wt_expect;
#[inline]
pub(crate) unsafe fn sift_r3_host_wt_index(wt: *const HostWriteTarget) -> *mut u8 {
    unsafe { q::wt_index(wt) }
}
pub(crate) unsafe fn sift_r3_host_wt_spare_take(
    wt: *mut HostWriteTarget,
    want: u32,
    min: u32,
    out_start: &mut u32,
    out_got: &mut u32,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_index(wt: *const HostWriteTarget) -> *mut HostRel {
    unsafe { sift_r3_host_wt_index(wt).cast() }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_bm25_f21(wt: *const HostWriteTarget) -> bool {
    unsafe { q::wt_bm25_f21(wt) != 0 }
}
pub unsafe fn sift_wt_bulk_pages(wt: *mut HostWriteTarget, bytes: usize) {
    unsafe { q::wt_set_bulk_pages(wt, bytes as i64) };
}
pub unsafe extern "C" fn sift_wt_expect(wt: *mut HostWriteTarget, bytes: u64) {
    unsafe { q::wt_set_expect(wt, bytes as i64) };
}
pub unsafe extern "C" fn sift_wt_pace_worker(wt: *mut HostWriteTarget) {
    let paced = worker::sift_worker_paced();
    unsafe { q::wt_pace_worker(wt, i64::from(paced)) };
}
pub unsafe fn sift_wt_charge(wt: *mut HostWriteTarget, pages: u64) {
    unsafe { q::wt_charge(wt, pages as i64) };
}
pub unsafe extern "C" fn sift_wt_publish(wt: *mut HostWriteTarget, chg: *const c_void) {
    unsafe {
        pg_result(sift_r3_host_wt_index(wt).cast(), || {
            pg::sift_crt_pg_publish_dir(wt, chg.cast_mut().cast())
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_abort(wt: *mut HostWriteTarget) {
    unsafe {
        pg_result(sift_r3_host_wt_index(wt).cast(), || {
            op_io::wt_store_update_rel(wt, ptr::null_mut(), 0)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_begin(index: *mut HostRel, mode: c_int) -> *mut HostWriteTarget {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            *out = op_io::wt_begin(index.cast(), i64::from(mode))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_store_init_meta_ex(
    wt: *mut HostWriteTarget,
    k1: f32,
    b: f32,
    hash: u32,
    flags: u32,
) {
    unsafe { op_io::wt_init_meta(wt, k1, b, hash, flags, ptr::null()) };
}
pub unsafe extern "C" fn sift_store_init_meta(
    wt: *mut HostWriteTarget,
    opts: *const sift_abi::handles::SiftOptions,
    hash: u32,
    cfg: *const c_char,
) {
    let opts: *const u8 = opts.cast();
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
                opts.add(16).cast::<f64>().read_unaligned() as f32,
                opts.add(24).cast::<f64>().read_unaligned() as f32,
            )
        };
        op_io::wt_init_meta(wt, k1, b, hash, flags, cfg);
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
pub unsafe extern "C" fn sift_wt_reserve_below(
    wt: *mut HostWriteTarget,
    want: u32,
    min: u32,
    limit: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_result_out(
            sift_r3_host_wt_index(wt).cast(),
            INVALID_BLOCK_NUMBER,
            |out| {
                let (ret, got_n) =
                    op_io::wt_reserve_below(wt, u64::from(want), u64::from(min), u64::from(limit))?;
                *got = got_n as u32;
                *out = ret as u32;
                Ok(())
            },
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_put_page(wt: *mut HostWriteTarget, blkno: u32, page: *mut c_char) {
    unsafe {
        pg_result(sift_r3_host_wt_index(wt).cast(), || {
            op_io::wt_put_page(wt, page.cast(), u64::from(blkno))
        });
    }
}
pub(crate) unsafe fn wt_write_page_try(
    wt: *mut HostWriteTarget,
    page: *mut c_char,
    out_blk: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = 0u32;
    let st = unsafe { sift_rs_r3_wt_reserve(wt, 1, &mut blk, err) };
    if !st.is_ok() {
        return st;
    }
    let st = unsafe {
        super::write_res(
            err,
            crate::crt::host::leaf::op_io::wt_put_page(wt, page.cast(), u64::from(blk)),
        )
    };
    if !st.is_ok() {
        return st;
    }
    *out_blk = blk;
    SiftStatus::Ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_write_page(wt: *mut HostWriteTarget, page: *mut c_char) -> u32 {
    unsafe {
        let b = sift_wt_reserve(wt, 1);
        sift_wt_put_page(wt, b, page);
        b
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_finish(wt: *mut HostWriteTarget) {
    unsafe {
        let target = &mut *wt.cast::<super::pg_syms::CSiftWriteTarget>();
        let idx = target.index;
        if target.mode == SIFT_WRITE_LAYOUT {
            pg_result(idx, || op_io::wt_finish_layout(wt));
        } else if sift_r3_host_wt_is_bulk(wt) {
            sift_rs_r3_bulk_trim_spare(target.spare, &raw mut target.nspare, &raw mut target.next);
            pg_result(idx, || op_io::wt_finish_bulk(wt));
        } else if target.nspare > 0 {
            sift_wt_release(wt, target.spare, target.nspare);
        } else {
            target.nspare = 0;
        }
    }
}
pub unsafe extern "C" fn sift_wt_release(wt: *mut HostWriteTarget, ext: *mut CExtent, n: c_int) {
    unsafe {
        let idx = sift_r3_host_wt_index(wt);
        pg_result(idx.cast(), || {
            op_io::wt_store_update_rel(wt, ext.cast(), i64::from(n))?;
            let target = &mut *wt.cast::<super::pg_syms::CSiftWriteTarget>();
            let taken_p = target.taken;
            let mut ntaken = target.ntaken;
            let mut out_taken = ptr::null_mut();
            sift_pg_base::pg::pg_try(|eb| {
                sift_rs_r3_extents_subtract(wt, taken_p, &mut ntaken, ext, n, &mut out_taken, eb)
            })?;
            target.taken = out_taken;
            target.ntaken = ntaken;
            target.maxtaken = ntaken;
            target.nspare = 0;
            Ok(())
        });
    }
}
unsafe fn sw_alloc_zero() -> Result<*mut CStreamWriter, SiftError> {
    Ok(unsafe { op::palloc0(mem::size_of::<CStreamWriter>() as u64)? }.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin(
    wt: *mut HostWriteTarget,
    gen_id: u64,
) -> *mut CStreamWriter {
    unsafe {
        pg_result_out(sift_r3_host_wt_index(wt).cast(), ptr::null_mut(), |out| {
            let sw_ptr = sw_alloc_zero()?;
            let sw = &mut *sw_ptr;
            sw.wt = wt.cast();
            sw.gen_id = gen_id;
            sw.grow = 16;
            sw.ext.ext = op::palloc((16 * mem::size_of::<CExtent>()) as u64)?.cast();
            sw.ext.n = 0;
            sw.ext.cap = 16;
            sw.ext.max = q::test_max_extents() as i32;
            if !sift_r3_host_wt_is_bulk(wt) {
                sw.local = pg::sift_crt_pg_alloc_local()?.cast();
            }
            *out = sw_ptr;
            Ok(())
        })
    }
}
pub unsafe fn sift_sw_begin_spool(spool: *mut u8) -> *mut CStreamWriter {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let sw = &mut *sw_alloc_zero()?;
            sw.spool = spool.cast();
            *out = sw;
            Ok(())
        })
    }
}
pub unsafe fn sift_sw_begin_emit(emit: CWriteBytesFn, arg: *mut u8) -> *mut CStreamWriter {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let sw = &mut *sw_alloc_zero()?;
            sw.emit = emit;
            sw.emit_arg = arg.cast();
            *out = sw;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write(sw: *mut CStreamWriter, data: *const u8, len: usize) {
    let data: *const u8 = data.cast();
    unsafe {
        let wt = (*sw).wt;
        let idx = if wt.is_null() {
            ptr::null_mut()
        } else {
            sift_r3_host_wt_index(wt.cast())
        };
        pg_rs_call(idx.cast(), |eb| {
            sift_rs_r3_sw_write(sw, data.cast(), len, eb)
        });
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
