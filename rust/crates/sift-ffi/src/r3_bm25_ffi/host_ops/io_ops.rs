//! Portable Rust wrappers over `r3_host_try` and `sift_bm25_host_op` for spool, LZ4,
//! cursor/walk callbacks, and knobs/phase visits.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op_ok, host_try_out, host_try_void};
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::{SiftCur, SiftSegEntry, SiftTermInfo};
use crate::r3_bm25_ffi::runs::CSiftSpoolRef;
use crate::r3_bm25_ffi::seg_abi::CSiftSpoolPool;

unsafe extern "C" {
    fn sift_spool_len(sp: *const c_void) -> u64;
    fn sift_spool_begin() -> *mut c_void;
    fn sift_spool_budget(budget: usize) -> *mut c_void;
    fn sift_spool_write(sp: *mut c_void, data: *const c_void, len: usize);
    fn sift_spool_read(sp: *mut c_void, dst: *mut c_void, len: usize);
    fn sift_spool_seek(sp: *mut c_void, pos: u64);
    fn sift_spool_rewind(sp: *mut c_void);
    fn sift_spool_close(sp: *mut c_void);
    fn sift_spool_arena_free(arena: *mut c_void) -> usize;
    fn sift_spool_shared(arena: *mut c_void, fs: *mut c_void, name: *const c_char) -> *mut c_void;
    fn sift_spool_limit_resident(sp: *mut c_void, bytes: usize);
    fn sift_spool_open(
        arena: *mut c_void,
        fs: *mut c_void,
        name: *const c_char,
        r: CSiftSpoolRef,
    ) -> *mut c_void;
    fn sift_spool_delete(arena: *mut c_void, fs: *mut c_void, name: *const c_char, r: CSiftSpoolRef);
    fn sift_spool_spilled(sp: *const c_void) -> bool;
    fn sift_spool_resident(r: CSiftSpoolRef) -> usize;
    fn sift_spool_pool(pool: *mut CSiftSpoolPool) -> *mut c_void;
    fn sift_spool_export(sp: *mut c_void) -> CSiftSpoolRef;
}

/* ---- Spool (direct C calls under r3_host_try) & LZ4 (op 21) ---- */

#[inline]
pub(crate) unsafe fn r3_host_spool_len(s: *const c_void) -> u64 {
    unsafe { sift_spool_len(s) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_begin(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_begin()) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_budget(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_budget(bytes)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_write(
    s: *mut c_void,
    src: *const c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_write(s, src, bytes)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_read(
    s: *mut c_void,
    dst: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_read(s, dst, bytes)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_seek(
    s: *mut c_void,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_seek(s, off)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_rewind(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_rewind(s)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_close(s: *mut c_void) {
    if !s.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let _ = unsafe { host_try_void(&raw mut eb, || sift_spool_close(s)) };
    }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_arena_free(arena: *mut c_void) -> usize {
    unsafe { sift_spool_arena_free(arena) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_shared_named(
    arena: *mut c_void,
    fileset: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_shared(arena, fileset, name)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_limit_resident(sp: *mut c_void, limit: usize) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { host_try_void(&raw mut eb, || sift_spool_limit_resident(sp, limit)) };
}

#[inline]
pub(crate) unsafe fn r3_host_spool_open(
    arena: *mut c_void,
    fileset: *mut c_void,
    name: *const c_char,
    storage: CSiftSpoolRef,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_open(arena, fileset, name, storage)) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_delete(
    arena: *mut c_void,
    fileset: *mut c_void,
    name: *const c_char,
    storage: CSiftSpoolRef,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            sift_spool_delete(arena, fileset, name, storage)
        })
    };
}

#[inline]
pub(crate) unsafe fn r3_host_spool_spilled(sp: *const c_void) -> bool {
    unsafe { sift_spool_spilled(sp) }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_resident(storage: CSiftSpoolRef) -> usize {
    unsafe { sift_spool_resident(storage) }
}

#[inline]
pub(crate) unsafe fn r3_seg_spool_pool(
    pool: *mut CSiftSpoolPool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_pool(pool)) }
}

#[inline]
pub(crate) unsafe fn r3_seg_spool_shared(
    arena: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_host_spool_shared_named(arena, ptr::null_mut(), ptr::null(), out, err) }
}

#[inline]
pub(crate) unsafe fn r3_runs_spool_export(
    sp: *mut c_void,
    out: *mut CSiftSpoolRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_export(sp)) }
}

#[inline]
pub(crate) unsafe fn r3_host_lz4_supported() -> bool {
    unsafe { call_op_ok(21, 0, |_| {}) }.b[0]
}

#[inline]
pub(crate) unsafe fn r3_host_lz4_bound(n: c_int) -> c_int {
    unsafe { call_op_ok(21, 1, |c| c.i[1] = i64::from(n)) }.i[1] as c_int
}

#[inline]
pub(crate) unsafe fn r3_host_lz4_compress(
    src: *const u8,
    dst: *mut u8,
    src_len: c_int,
    dst_cap: c_int,
) -> c_int {
    unsafe {
        call_op_ok(21, 2, |c| {
            c.p[0] = src.cast_mut().cast();
            c.p[1] = dst.cast();
            c.i[1] = i64::from(src_len);
            c.i[2] = i64::from(dst_cap);
        })
    }
    .i[3] as c_int
}

#[inline]
pub(crate) unsafe fn r3_host_lz4_decompress(
    src: *const u8,
    dst: *mut u8,
    comp_len: c_int,
    raw_len: c_int,
) -> c_int {
    unsafe {
        call_op_ok(21, 3, |c| {
            c.p[0] = src.cast_mut().cast();
            c.p[1] = dst.cast();
            c.i[1] = i64::from(comp_len);
            c.i[2] = i64::from(raw_len);
        })
    }
    .i[3] as c_int
}

/* ---- Cursor, pos, walk callbacks (direct under r3_host_try) ---- */

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_seek_ext_try(
    c: *mut SiftCur,
    target: u32,
    out: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || match (*c).seek {
            Some(f) => f(c, target),
            None => ptr::null(),
        })
    }
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_locate_try(
    c: *mut SiftCur,
    start: u32,
    target: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || match (*c).u.gr.locate {
            Some(f) => f(c, start, target),
            None => 0,
        })
    }
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_group_read_try(
    c: *mut SiftCur,
    off: u64,
    len: u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || match (*c).group_read {
            Some(f) => f(c, off, len),
            None => ptr::null(),
        })
    }
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_group_peek_try(
    c: *const SiftCur,
    off: u64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            if let Some(f) = (*c).group_peek {
                f(c, off, out);
            }
        })
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_host_walk_visit_try(
    cb: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *const SiftTermInfo,
            *const u64,
            *const u8,
            *const u16,
            c_int,
        ),
    >,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        return SiftStatus::Ok;
    };
    unsafe { host_try_void(err, || f(arg, term, len, info, keys, tf, dl, n)) }
}

#[inline]
pub(crate) unsafe fn r3_host_call_mostly_dead_try(
    cb: unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool,
    index: *mut c_void,
    e: *const SiftSegEntry,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(index, e)) }
}

#[inline]
pub(crate) unsafe fn r3_pos_sw_write_try(
    sw: *mut c_void,
    d: *const u8,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_seg_sw_write(sw, d.cast(), n, err) }
}

#[inline]
pub(crate) unsafe fn r3_pos_sr_read_try(
    sr: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { r3_seg_sr_read(sr.cast(), off, len, dst.cast(), err) }
}

/* ---- Knobs & phase visits (op 23) ---- */

#[inline]
pub(crate) unsafe fn r3_host_dict_max(fmt64: bool) -> u64 {
    unsafe { call_op_ok(23, 0, |c| c.b[0] = fmt64) }.u[0]
}

#[inline]
pub(crate) unsafe fn r3_host_blob_max(fmt64: bool) -> u64 {
    unsafe { call_op_ok(23, 0, |c| c.b[0] = fmt64) }.u[1]
}

#[inline]
pub(crate) unsafe fn r3_host_inv_run_docs_limit() -> u32 {
    unsafe { call_op_ok(23, 0, |_| {}) }.u[2] as u32
}

#[inline]
pub(crate) unsafe fn r3_seg_maint_budget() -> usize {
    unsafe { call_op_ok(23, 0, |_| {}) }.u[5] as usize
}

#[inline]
pub(crate) unsafe fn r3_host_inv_pool_max() -> u32 {
    unsafe { call_op_ok(23, 1, |_| {}) }.i[1] as u32
}

#[inline]
pub(crate) unsafe fn r3_host_seg_postings_knob() -> c_int {
    unsafe { call_op_ok(23, 1, |_| {}) }.i[2] as c_int
}

#[inline]
pub(crate) unsafe fn r3_seg_test_segfmt() -> c_int {
    unsafe { call_op_ok(23, 1, |_| {}) }.i[3] as c_int
}

#[inline]
pub(crate) unsafe fn r3_host_block_tf_check_on() -> bool {
    unsafe { call_op_ok(23, 1, |_| {}) }.b[0]
}

#[inline]
pub(crate) unsafe fn r3_seg_bump_dead_windows() {
    let _ = unsafe { call_op_ok(23, 2, |c| c.i[1] = 2) };
}

#[inline]
pub(crate) unsafe fn r3_seg_note_docdir_read(bytes: usize) {
    let _ = unsafe {
        call_op_ok(23, 2, |c| {
            c.i[1] = 3;
            c.u[0] = bytes as u64;
        })
    };
}

#[inline]
pub(crate) unsafe fn host_phase_visit(idx: u64) {
    let _ = unsafe {
        call_op_ok(23, 2, |c| {
            c.i[1] = 4;
            c.u[0] = idx;
        })
    };
}

#[inline]
pub(crate) unsafe fn r3_host_post_phase(code: c_int) {
    if (0..=6).contains(&code) {
        unsafe { host_phase_visit(code as u64) };
    }
}

#[inline]
pub(crate) unsafe fn r3_host_merge_phase(kind: c_int) {
    let idx = match kind {
        0 => 10,
        1 => 11,
        _ => 12,
    };
    unsafe { host_phase_visit(idx) };
}

pub(crate) use super::live_ops::*;
pub(crate) use super::seg_ops::*;
