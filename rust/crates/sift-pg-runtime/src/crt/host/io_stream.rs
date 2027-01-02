use super::pg;
use super::pg_syms::{CSiftWriteTarget, sift_f2_pace_pages};
use crate::abi::consts::{SIFT_META_BM25_64BIT, SIFT_META_LONG_WORDS};
use crate::crt::host::leaf::{op, op_io};
use crate::crt::verify::CExtent;
use crate::crt::worker;
use crate::crt::writer::{CStreamWriter, CWriteBytesFn, sw_finish, sw_write};
use crate::f1::store::entry::sift_store_meta_peek;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRel, HostWriteTarget};
use sift_host::SiftError;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::entry;
/// # Safety
/// `wt` came from `sift_wt_begin`, is not finished, and nothing else uses it during `'a`.
/// The extents one stream may take; a test can lower it.
fn max_extents() -> i32 {
    #[cfg(feature = "testing")]
    {
        let lowered = sift_pg_f1::store::upd::sift_test_max_extents.load(core::sync::atomic::Ordering::Relaxed);
        if lowered > 0 {
            return lowered as i32;
        }
    }
    sift_f1_store::wire::SIFT_MAX_EXTENTS as i32
}
unsafe fn target<'a>(wt: *mut HostWriteTarget) -> &'a mut CSiftWriteTarget {
    unsafe { &mut *wt.cast() }
}
pub(super) fn with_target<T>(wt: &HostWriteTarget, f: impl FnOnce(&mut CSiftWriteTarget) -> T) -> T {
    // SAFETY: the backend owns the live target. The operation cannot retain the borrow.
    f(unsafe { target(wt.as_ptr()) })
}
/// Runs `f` on the target and raises its error with the name of the relation.
///
/// # Safety
/// As [`target`] and [`entry::run`].
fn on_target<T>(wt: &mut HostWriteTarget, f: impl FnOnce(&mut CSiftWriteTarget) -> Result<T, SiftError>) -> T {
    unsafe {
        let wt = target(wt);
        entry::run(wt.index, || Ok(f(wt)?))
    }
}
/// Runs `f` on the stream and raises its error with the name of the relation, if it writes to one.
fn on_stream<T>(sw: &mut CStreamWriter, f: impl FnOnce(&mut CStreamWriter) -> Result<T, SiftError>) -> T {
    unsafe {
        let rel = sw.wt.cast::<CSiftWriteTarget>().as_ref().map_or(ptr::null_mut(), |wt| wt.index);
        entry::run(rel, || Ok(f(sw)?))
    }
}
fn has_64bit_text(wt: &CSiftWriteTarget) -> bool {
    if wt.have_meta {
        let flags = u32::from_ne_bytes([wt.meta[20], wt.meta[21], wt.meta[22], wt.meta[23]]);
        return flags & SIFT_META_BM25_64BIT != 0;
    }
    let (mut hash, mut flags) = (0u32, 0u32);
    !wt.index.is_null()
        && unsafe { sift_store_meta_peek(wt.index.cast(), &mut hash, &mut flags) }
        && flags & SIFT_META_BM25_64BIT != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_index(wt: *const HostWriteTarget) -> *mut HostRel {
    unsafe { (*wt.cast::<CSiftWriteTarget>()).index }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_bm25_f21(wt: *const HostWriteTarget) -> bool {
    unsafe { wt.cast::<CSiftWriteTarget>().as_ref() }.is_some_and(has_64bit_text)
}
pub fn sift_wt_bulk_pages(wt: &HostWriteTarget, bytes: usize) {
    with_target(wt, |wt| wt.bulk_pages = (bytes / sift_abi::pg::BLCKSZ).clamp(1, 64) as u16);
}
pub unsafe extern "C" fn sift_wt_expect(wt: *mut HostWriteTarget, bytes: u64) {
    unsafe { target(wt) }.expect = bytes / sift_abi::pg::BLCKSZ as u64;
}
pub unsafe extern "C" fn sift_wt_pace_worker(wt: *mut HostWriteTarget) {
    unsafe { target(wt) }.paced = worker::sift_worker_paced();
}
pub fn sift_wt_charge(wt: &HostWriteTarget, pages: u64) {
    if with_target(wt, |wt| wt.paced) {
        sift_f2_pace_pages(pages);
    }
}
pub unsafe extern "C" fn sift_wt_publish(wt: *mut HostWriteTarget, chg: *const c_void) {
    unsafe { on_target(&mut *wt, |wt| pg::sift_crt_pg_publish_dir(wt.raw(), crate::ffi_ptr(chg))) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_abort(wt: *mut HostWriteTarget) {
    unsafe { on_target(&mut *wt, CSiftWriteTarget::abort) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_begin(index: *mut HostRel, mode: c_int) -> *mut HostWriteTarget {
    unsafe { entry::run(index, || Ok(op_io::wt_begin(&*index, mode)?)) }
}
pub extern "C" fn sift_store_init_meta_ex(wt: Option<&mut HostWriteTarget>, k1: f32, b: f32, hash: u32, flags: u32) {
    let Some(wt) = wt else { return };
    unsafe { target(wt) }.init_meta(k1, b, hash, flags, &[]);
}
pub unsafe extern "C" fn sift_store_init_meta(
    wt: *mut HostWriteTarget,
    opts: *const sift_abi::handles::SiftOptions,
    hash: u32,
    cfg: *const c_char,
) {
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
            let bytes = opt_slice(opts.cast::<u8>(), 32);
            (
                f64::from_ne_bytes(bytes[16..24].try_into().unwrap_or_default()) as f32,
                f64::from_ne_bytes(bytes[24..32].try_into().unwrap_or_default()) as f32,
            )
        };
        target(wt).init_meta(k1, b, hash, flags, cstr_bytes(cfg));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_wt_reserve(wt: Option<&mut HostWriteTarget>, nblocks: u32) -> u32 {
    let Some(wt) = wt else { return 0 };
    on_target(wt, |wt| wt.reserve(nblocks))
}
pub extern "C" fn sift_wt_reserve_below(
    wt: Option<&mut HostWriteTarget>,
    want: u32,
    min: u32,
    limit: u32,
    got: Option<&mut u32>,
) -> u32 {
    let Some(wt) = wt else { return 0 };
    let (start, taken) = on_target(wt, |wt| wt.reserve_below(want, min, limit));
    if let Some(got) = got {
        *got = taken;
    }
    start
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_wt_put_page(wt: Option<&mut HostWriteTarget>, blkno: u32, page: Option<&sift_page::PageBytes>) {
    let (Some(wt), Some(page)) = (wt, page) else { return };
    on_target(wt, |wt| wt.put_page(page, blkno));
}
pub(crate) fn wt_write_page_try(wt: &mut HostWriteTarget, page: &sift_page::PageBytes) -> Result<u32, SiftError> {
    let wt = unsafe { target(wt) };
    let blk = wt.reserve(1)?;
    wt.put_page(page, blk)?;
    Ok(blk)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_wt_write_page(wt: Option<&mut HostWriteTarget>, page: Option<&sift_page::PageBytes>) -> u32 {
    let (Some(wt), Some(page)) = (wt, page) else { return 0 };
    on_target(wt, |wt| unsafe { wt_write_page_try(&mut *wt.raw(), page) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wt_finish(wt: *mut HostWriteTarget) {
    if let Some(wt) = unsafe { wt.as_mut() } {
        on_target(wt, CSiftWriteTarget::finish);
    }
}
pub unsafe extern "C" fn sift_wt_release(wt: *mut HostWriteTarget, ext: *mut CExtent, n: c_int) {
    unsafe { on_target(&mut *wt, |wt| wt.release(opt_slice(ext, n.max(0) as usize))) }
}
fn sw_alloc_zero() -> Result<*mut CStreamWriter, SiftError> {
    Ok(op::palloc0(mem::size_of::<CStreamWriter>() as u64)?.cast())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_begin(wt: *mut HostWriteTarget, gen_id: u64) -> *mut CStreamWriter {
    unsafe {
        on_target(&mut *wt, |wt| {
            let sw = &mut *sw_alloc_zero()?;
            sw.wt = wt.raw().cast();
            sw.gen_id = gen_id;
            sw.grow = 16;
            sw.ext.ext = op::palloc((16 * mem::size_of::<CExtent>()) as u64)?.cast();
            sw.ext.cap = 16;
            sw.ext.max = max_extents();
            if !wt.is_bulk() {
                sw.local = sift_pg_base::pg::guard(|| {
                    sift_pg_sys::pg::MemoryContextAllocAligned(sift_pg_sys::pg::CurrentMemoryContext, 8 * 8192, 4096, 0)
                })?
                .cast();
            }
            Ok(ptr::from_mut(sw))
        })
    }
}
pub unsafe fn sift_sw_begin_spool(spool: *mut u8) -> *mut CStreamWriter {
    unsafe {
        entry::run(ptr::null_mut(), || {
            let sw = sw_alloc_zero()?;
            (*sw).spool = spool.cast();
            Ok(sw)
        })
    }
}
pub unsafe fn sift_sw_begin_emit(emit: CWriteBytesFn, arg: *mut u8) -> *mut CStreamWriter {
    unsafe {
        entry::run(ptr::null_mut(), || {
            let sw = sw_alloc_zero()?;
            (*sw).emit = emit;
            (*sw).emit_arg = arg.cast();
            Ok(sw)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write(sw: *mut CStreamWriter, data: *const u8, len: usize) {
    unsafe { on_stream(&mut *sw, |sw| sw_write(sw, opt_slice(data, len))) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_finish(sw: *mut CStreamWriter, nextents: *mut c_int) -> *mut CExtent {
    unsafe {
        on_stream(&mut *sw, |sw| {
            sw_finish(sw)?;
            *nextents = sw.ext.n;
            Ok(sw.ext.ext)
        })
    }
}
pub(crate) use super::io_reader::*;
