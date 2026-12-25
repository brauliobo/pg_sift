//! Portable Rust wrappers over `sift_bm25_host_op` for spool, LZ4, cursor,
//! posting-writer, segment I/O, liveness, cache, and host-misc leaves.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op, call_op_ok};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::bmw128::SiftLive2BoundEntryC;
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::livebounds_api::CSiftLive2BoundsHdr;
use crate::flip1_bm25::{SiftCur, SiftSegEntry, SiftTermInfo};
use crate::r3_bm25_ffi::runs::CSiftSpoolRef;
use crate::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftDocSBRef, CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData,
    CSiftSegHeaderData, CSiftSegment, CSiftSpoolPool, CSiftStreamReader,
};

/* ---- Spool & LZ4 (op 20..21) ---- */

#[inline]
pub(crate) unsafe fn r3_host_spool_len(s: *const c_void) -> u64 {
    unsafe { call_op_ok(20, 0, |c| c.p[0] = s.cast_mut()) }.u[0]
}

#[inline]
pub(crate) unsafe fn r3_host_spool_begin(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(20, 1, |_| {}, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_spool_budget(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(20, 2, |c| c.u[0] = bytes as u64, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_spool_write(
    s: *mut c_void,
    src: *const c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            20,
            3,
            |c| {
                c.p[0] = s;
                c.p[1] = src.cast_mut();
                c.u[0] = bytes as u64;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_read(
    s: *mut c_void,
    dst: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            20,
            4,
            |c| {
                c.p[0] = s;
                c.p[1] = dst;
                c.u[0] = bytes as u64;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_seek(
    s: *mut c_void,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            20,
            5,
            |c| {
                c.p[0] = s;
                c.u[0] = off;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_rewind(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { call_op(20, 6, |c| c.p[0] = s, err).0 }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_close(s: *mut c_void) {
    if !s.is_null() {
        let _ = unsafe { call_op_ok(20, 7, |c| c.p[0] = s) };
    }
}

#[inline]
pub(crate) unsafe fn r3_host_spool_arena_free(arena: *mut c_void) -> usize {
    unsafe { call_op_ok(20, 8, |c| c.p[0] = arena) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_host_spool_shared_named(
    arena: *mut c_void,
    fileset: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            20,
            9,
            |c| {
                c.p[0] = arena;
                c.p[1] = fileset;
                c.p[2] = name.cast_mut().cast();
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[3] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_spool_limit_resident(sp: *mut c_void, limit: usize) {
    let _ = unsafe {
        call_op_ok(20, 10, |c| {
            c.p[0] = sp;
            c.u[0] = limit as u64;
        })
    };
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
    let (st, c) = unsafe {
        call_op(
            20,
            11,
            |c| {
                c.p[0] = arena;
                c.p[1] = fileset;
                c.p[2] = name.cast_mut().cast();
                c.p[3] = (&raw const storage).cast_mut().cast();
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[4] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_spool_delete(
    arena: *mut c_void,
    fileset: *mut c_void,
    name: *const c_char,
    storage: CSiftSpoolRef,
) {
    let _ = unsafe {
        call_op_ok(20, 12, |c| {
            c.p[0] = arena;
            c.p[1] = fileset;
            c.p[2] = name.cast_mut().cast();
            c.p[3] = (&raw const storage).cast_mut().cast();
        })
    };
}

#[inline]
pub(crate) unsafe fn r3_host_spool_spilled(sp: *const c_void) -> bool {
    unsafe { call_op_ok(20, 13, |c| c.p[0] = sp.cast_mut()) }.b[0]
}

#[inline]
pub(crate) unsafe fn r3_host_spool_resident(storage: CSiftSpoolRef) -> usize {
    unsafe { call_op_ok(20, 14, |c| c.p[0] = (&raw const storage).cast_mut().cast()) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_seg_spool_pool(
    pool: *mut CSiftSpoolPool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(20, 15, |c| c.p[0] = pool.cast(), err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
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
    unsafe {
        call_op(
            20,
            16,
            |c| {
                c.p[0] = sp;
                c.p[1] = out.cast();
            },
            err,
        )
        .0
    }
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

/* ---- Cursor, pos, walk, postw callbacks (op 14, 22, 31, 32) ---- */

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_seek_ext_try(
    c: *mut SiftCur,
    target: u32,
    out: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, res) = unsafe {
        call_op(
            14,
            6,
            |x| {
                x.p[0] = c.cast();
                x.u[0] = u64::from(target);
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = res.p[1].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_locate_try(
    c: *mut SiftCur,
    start: u32,
    target: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, res) = unsafe {
        call_op(
            14,
            7,
            |x| {
                x.p[0] = c.cast();
                x.u[0] = u64::from(start);
                x.u[1] = u64::from(target);
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = res.u[2] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_group_read_try(
    c: *mut SiftCur,
    off: u64,
    len: u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, res) = unsafe {
        call_op(
            14,
            8,
            |x| {
                x.p[0] = c.cast();
                x.u[0] = off;
                x.u[1] = u64::from(len);
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = res.p[1].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe extern "C" fn r3_cur_group_peek_try(
    c: *const SiftCur,
    off: u64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            14,
            9,
            |x| {
                x.p[0] = c.cast_mut().cast();
                x.u[0] = off;
                x.p[1] = out.cast();
            },
            err,
        )
        .0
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
    let p = [
        f as *mut c_void,
        arg,
        term.cast_mut().cast(),
        info.cast_mut().cast(),
        keys.cast_mut().cast(),
        tf.cast_mut().cast(),
        dl.cast_mut().cast(),
    ];
    unsafe { super::host_call(14, 10, &p, &[i64::from(len), i64::from(n)], &[], &[], err).0 }
}

#[inline]
pub(crate) unsafe fn r3_host_call_mostly_dead_try(
    cb: unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool,
    index: *mut c_void,
    e: *const SiftSegEntry,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call_bool(
            14,
            11,
            &[cb as *mut c_void, index, e.cast_mut().cast()],
            &[],
            &[],
            &[],
            out,
            err,
        )
    }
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
