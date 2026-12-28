pub(crate) use super::live::{PgSegcacheGetSrArgs, SegLive2WriteArgs, SegcacheGetArgs};
use crate::dispatch::{host_try_out, host_try_void};
use crate::runs::CSiftSpoolRef;
use crate::seg_abi::CSiftSpoolPool;
use crate::{SiftCur, SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_leaf;
use sift_pg_core::bm25::simd::SiftGrp;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_delete, sift_spool_export,
    sift_spool_limit_resident, sift_spool_open, sift_spool_pool, sift_spool_read,
    sift_spool_rewind, sift_spool_seek, sift_spool_shared, sift_spool_write,
};
/* ---- Spool (direct C calls under pg_try) & LZ4 (op 21) ---- */
#[inline]
pub(crate) unsafe fn pg_spool_budget(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_budget(bytes).cast()) }
}
#[inline]
pub(crate) unsafe fn pg_spool_write(
    s: *mut c_void,
    src: *const u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_write(s.cast(), src.cast(), bytes)) }
}
#[inline]
pub(crate) unsafe fn pg_spool_read(
    s: *mut c_void,
    dst: *mut u8,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_read(s.cast(), dst.cast(), bytes)) }
}
#[inline]
pub(crate) unsafe fn pg_spool_seek(s: *mut c_void, off: u64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_seek(s.cast(), off)) }
}
#[inline]
pub(crate) unsafe fn pg_spool_rewind(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { host_try_void(err, || sift_spool_rewind(s.cast())) }
}
#[inline]
pub(crate) unsafe fn pg_spool_close(s: *mut c_void) {
    if !s.is_null() {
        let mut eb = SiftErrBuf::default();
        let _ = unsafe { host_try_void(&raw mut eb, || sift_spool_close(s.cast())) };
    }
}
#[inline]
pub(crate) unsafe fn pg_spool_shared_named(
    arena: *mut c_void,
    fileset: *mut sift_abi::handles::FileSet,
    name: *const c_char,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            sift_spool_shared(arena.cast(), fileset.cast(), name).cast()
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_spool_limit_resident(
    sp: *mut sift_abi::handles::SiftAggSpec,
    limit: usize,
) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { host_try_void(&raw mut eb, || sift_spool_limit_resident(sp.cast(), limit)) };
}
#[inline]
pub(crate) unsafe fn pg_spool_open(
    arena: *mut c_void,
    fileset: *mut sift_abi::handles::FileSet,
    name: *const c_char,
    storage: CSiftSpoolRef,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            sift_spool_open(arena.cast(), fileset.cast(), name, storage).cast()
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_spool_delete(
    arena: *mut c_void,
    fileset: *mut sift_abi::handles::FileSet,
    name: *const c_char,
    storage: CSiftSpoolRef,
) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            sift_spool_delete(arena.cast(), fileset.cast(), name, storage)
        })
    };
}
#[inline]
pub(crate) unsafe fn seg_spool_pool(
    pool: *mut CSiftSpoolPool,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_pool(pool).cast()) }
}
#[inline]
pub(crate) unsafe fn seg_spool_shared(
    arena: *mut c_void,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_spool_shared_named(arena, ptr::null_mut(), ptr::null(), out, err) }
}
#[inline]
pub(crate) unsafe fn runs_spool_export(
    sp: *mut sift_abi::handles::SiftAggSpec,
    out: *mut CSiftSpoolRef,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || sift_spool_export(sp.cast())) }
}
#[inline]
pub(crate) fn pg_lz4_supported() -> bool {
    unsafe { pg_leaf!(crate::dispatch::Bm25Lz4; i0: 0).run() }.b0
}
#[inline]
pub(crate) fn pg_lz4_bound(n: c_int) -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Lz4; i0: 1, i1: i64::from(n)).run() }.i1 as i32
}
#[inline]
pub(crate) unsafe fn pg_lz4_compress(
    src: *const u8,
    dst: *mut u8,
    src_len: c_int,
    dst_cap: c_int,
) -> c_int {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Lz4; i0: 2, p0: src.cast_mut(), p1: dst, i1: i64::from(src_len), i2: i64::from(dst_cap))
        .run()
    }
    .i3 as i32
}
#[inline]
pub(crate) unsafe fn pg_lz4_decompress(
    src: *const u8,
    dst: *mut u8,
    comp_len: c_int,
    raw_len: c_int,
) -> c_int {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Lz4; i0: 3, p0: src.cast_mut(), p1: dst, i1: i64::from(comp_len), i2: i64::from(raw_len))
        .run()
    }
    .i3 as i32
}
/* ---- Cursor, pos, walk callbacks (direct under pg_try) ---- */
#[inline]
pub(crate) unsafe extern "C" fn cur_seek_ext_try(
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
pub(crate) unsafe extern "C" fn cur_locate_try(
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
pub(crate) unsafe extern "C" fn cur_group_read_try(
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
pub(crate) unsafe extern "C" fn cur_group_peek_try(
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
pub(crate) struct PgWalkVisitTryArgs<'a0> {
    pub(crate) cb: Option<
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
    pub(crate) arg: *mut c_void,
    pub(crate) term: *const c_char,
    pub(crate) len: c_int,
    pub(crate) info: *const SiftTermInfo,
    pub(crate) keys: *const u64,
    pub(crate) tf: *const u8,
    pub(crate) dl: *const u16,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn pg_walk_visit_try(
    PgWalkVisitTryArgs {
        cb,
        arg,
        term,
        len,
        info,
        keys,
        tf,
        dl,
        n,
        err,
    }: PgWalkVisitTryArgs<'_>,
) -> SiftStatus {
    let Some(f) = cb else {
        return SiftStatus::Ok;
    };
    unsafe { host_try_void(err, || f(arg, term, len, info, keys, tf, dl, n)) }
}
#[inline]
pub(crate) unsafe fn pg_call_mostly_dead_try(
    cb: unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool,
    index: *mut HostRel,
    e: *const SiftSegEntry,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(index.cast(), e)) }
}
#[inline]
pub(crate) unsafe fn pos_sr_read_try(
    sr: *mut c_void,
    off: u64,
    dst: *mut u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_sr_read(sr.cast(), off, len, dst.cast(), err) }
}
/* ---- Knobs & phase visits (op 23) ---- */
#[inline]
pub(crate) fn pg_dict_max(fmt64: bool) -> u64 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).run() }.u0
}
#[inline]
pub(crate) fn pg_blob_max(fmt64: bool) -> u64 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0, b0: fmt64).run() }.u1
}
#[inline]
pub(crate) fn pg_inv_run_docs_limit() -> u32 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.u2 as u32
}
#[inline]
pub(crate) fn seg_maint_budget() -> usize {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.u5 as usize
}
#[inline]
pub(crate) fn pg_inv_pool_max() -> u32 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.i1 as u32
}
#[inline]
pub(crate) fn pg_seg_postings_knob() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.i2 as i32
}
#[inline]
pub(crate) fn seg_test_segfmt() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.i3 as i32
}
#[inline]
pub(crate) fn pg_block_tf_check_on() -> bool {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.b0
}
#[inline]
pub(crate) fn seg_bump_dead_windows() {
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 2).run() };
}
#[inline]
pub(crate) fn seg_note_docdir_read(bytes: usize) {
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 3, u0: bytes as u64).run() };
}
#[inline]
pub(crate) fn host_phase_visit(idx: u64) {
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 4, u0: idx).run() };
}
#[inline]
pub(crate) fn pg_post_phase(code: c_int) {
    if (0..=6).contains(&code) {
        host_phase_visit(code as u64);
    }
}
#[inline]
pub(crate) fn pg_merge_phase(kind: c_int) {
    let idx = match kind {
        0 => 10,
        1 => 11,
        _ => 12,
    };
    host_phase_visit(idx);
}
pub(crate) use crate::dispatch::live::*;
pub(crate) use crate::dispatch::seg::*;
