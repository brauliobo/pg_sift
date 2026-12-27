//! Direct C-ABI entrypoints for BM25 bitmap ISA dispatch and cursor APIs
//! (replaces `src/bm25/bridge/bitmap.c`).

use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use sift_pg_base::cpu::{sift_cpu, sift_cpu_register, sift_simd_level_name};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::host::{pg_raise_err, sift_codec_corrupt};
use sift_pg_base::abi::engine::CSiftCpu;
use sift_pg_core::bm25_simd::{SiftGrp, SiftKernels, sift_kern_scalar};

use super::blob::sift_rs_blob_n;
use super::chunk::{sift_rs_chunk_grp, sift_rs_keylist_decode};
use super::cursor_list::{
    sift_rs_cur_blob_init, sift_rs_cur_gid_span, sift_rs_cur_gids, sift_rs_cur_tids_init,
    sift_rs_ls_seek,
};
use super::cursor_ops::{
    SiftCurHostOps, sift_rs_cur_and_seek, sift_rs_cur_andnot_seek, sift_rs_cur_count,
    sift_rs_cur_gr_seek, sift_rs_cur_init_and, sift_rs_cur_init_andnot, sift_rs_cur_init_or,
    sift_rs_cur_init_window, sift_rs_cur_or_seek, sift_rs_cur_peek_gid, sift_rs_cur_peek_pages,
    sift_rs_cur_seek_eq, sift_rs_cur_tids,
};
use super::{SiftCur, sift_k};

const SIFT_NISA: c_int = 3;
const SIFT_ISA_SCALAR: c_int = 0;

use sift_pg_core::sys::runtime::cpu_api::SIFT_SIMD_TOP_C;

static CUR_ISA: AtomicI32 = AtomicI32::new(SIFT_ISA_SCALAR);
static REGISTERED: AtomicBool = AtomicBool::new(false);

use crate::host_ops::io_ops::{
    cur_group_peek_try, cur_group_read_try, cur_locate_try, cur_seek_ext_try,
};

#[inline]
fn kern_for_isa(isa: c_int) -> *const SiftKernels {
    #[cfg(target_arch = "aarch64")]
    {
        match isa {
            1 => &raw const sift_pg_core::bm25_simd::sift_kern_neon,
            _ => &raw const sift_kern_scalar,
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        match isa {
            1 => &raw const sift_pg_core::bm25_simd::sift_kern_avx2,
            2 => &raw const sift_pg_core::bm25_simd::sift_kern_avx512,
            _ => &raw const sift_kern_scalar,
        }
    }
}

unsafe extern "C" fn bitmap_rebind(cpu: *const CSiftCpu) {
    // SAFETY: `cpu` is a valid `SiftCpu` pointer passed by `sift_cpu_register`.
    let c = unsafe { *cpu };
    let mut isa = c.active.min(c.detected);
    if !(0..SIFT_NISA).contains(&isa) {
        isa = SIFT_ISA_SCALAR;
    }
    sift_k.store(kern_for_isa(isa).cast_mut(), Ordering::Relaxed);
    CUR_ISA.store(isa, Ordering::Relaxed);
}

/// Overrides the active BM25 bitmap SIMD dispatch level (`sift_set_isa`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_set_isa(isa: c_int) -> c_int {
    let detected = sift_cpu.detected.load(Ordering::Relaxed);
    if !(0..SIFT_NISA).contains(&isa) || isa > detected {
        return 0;
    }
    sift_k.store(kern_for_isa(isa).cast_mut(), Ordering::Relaxed);
    CUR_ISA.store(isa, Ordering::Relaxed);
    1
}

/// Initializes BM25 bitmap ISA dispatch and registers CPU rebind callback (`sift_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_init() -> c_int {
    if !REGISTERED.swap(true, Ordering::AcqRel) {
        // SAFETY: registers static `bitmap_rebind` callback.
        unsafe { sift_cpu_register(bitmap_rebind) };
    } else {
        // SAFETY: `sift_cpu` is static and has matching `CSiftCpu` layout.
        unsafe { bitmap_rebind((&raw const sift_cpu).cast::<CSiftCpu>()) };
    }
    CUR_ISA.load(Ordering::Relaxed)
}

/// Returns the active BM25 bitmap ISA level (`sift_isa`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_isa() -> c_int {
    CUR_ISA.load(Ordering::Relaxed)
}

/// Returns the human-readable name of `isa` (`sift_isa_name`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_isa_name(isa: c_int) -> *const c_char {
    if (0..=SIFT_SIMD_TOP_C).contains(&isa) {
        sift_simd_level_name(isa)
    } else {
        c"?".as_ptr()
    }
}

#[inline]
unsafe fn cur_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    if st == SiftStatus::ErrCorruptData {
        // SAFETY: `eb.msg` is NUL-terminated; zero live `Drop` locals.
        unsafe { sift_codec_corrupt(eb.msg.as_ptr().cast::<c_char>()) };
    }
    // SAFETY: zero live `Drop` locals; `pg_raise_err` diverges.
    unsafe { pg_raise_err(st, eb) };
}

#[inline]
unsafe fn cur_check(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        // SAFETY: zero live `Drop` locals.
        unsafe { cur_raise(st, eb) };
    }
}

#[inline]
unsafe fn corrupt_if_err(err: *const c_char) {
    if !err.is_null() {
        // SAFETY: `err` is a static NUL-terminated string; zero live `Drop` locals.
        unsafe { sift_codec_corrupt(err) };
    }
}

static CUR_HOST_OPS: SiftCurHostOps = SiftCurHostOps {
    gr_seek_fn: Some(gr_seek),
    ls_seek_fn: Some(ls_seek),
    and_seek_fn: Some(and_seek),
    or_seek_fn: Some(or_seek),
    andnot_seek_fn: Some(andnot_seek),
    seek_ext_try: Some(cur_seek_ext_try),
    locate_try: Some(cur_locate_try),
    group_read_try: Some(cur_group_read_try),
    group_peek_try: Some(cur_group_peek_try),
};

unsafe extern "C" fn gr_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is a valid GROUPED `SiftCur`.
    let st = unsafe { sift_rs_cur_gr_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    g
}

unsafe extern "C" fn ls_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut err: *const c_char = ptr::null();
    // SAFETY: `c` is a valid LIST `SiftCur`.
    let g = unsafe { sift_rs_ls_seek(c, target, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
    g
}

unsafe extern "C" fn and_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is a valid AND `SiftCur`.
    let st = unsafe { sift_rs_cur_and_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    g
}

unsafe extern "C" fn or_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is a valid OR `SiftCur`.
    let st = unsafe { sift_rs_cur_or_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    g
}

unsafe extern "C" fn andnot_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is a valid ANDNOT `SiftCur`.
    let st = unsafe { sift_rs_cur_andnot_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    g
}

/// Returns posting count of an encoded bitmap blob (`sift_blob_n`).
///
/// # Safety
/// `blob` must point to a valid posting blob header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blob_n(blob: *const u8) -> u32 {
    let mut err: *const c_char = ptr::null();
    // SAFETY: `blob` is readable per caller contract.
    let n = unsafe { sift_rs_blob_n(blob, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
    n
}

/// Decodes a standalone chunk into `g` (`sift_chunk_grp`).
///
/// # Safety
/// `chunk`, `g`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_grp(chunk: *const u8, gid: u32, g: *mut SiftGrp, buf: *mut u8) {
    let mut err: *const c_char = ptr::null();
    // SAFETY: caller provides valid buffers.
    unsafe { sift_rs_chunk_grp(chunk, gid, g, buf, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
}

/// Decodes a LIST blob into `out` (`sift_keylist_decode`).
///
/// # Safety
/// `blob[..len]` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keylist_decode(blob: *const u8, len: usize, out: *mut u64) -> u32 {
    let mut err: *const c_char = ptr::null();
    // SAFETY: caller provides valid buffers.
    let n = unsafe { sift_rs_keylist_decode(blob, len, out, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
    n
}

/// Collects ascending distinct gids from a LIST cursor (`sift_cur_gids`).
///
/// # Safety
/// `c` and `out` must be valid.
pub(crate) unsafe extern "C" fn sift_cur_gids(c: *mut SiftCur, out: *mut u32) -> u32 {
    let mut err: *const c_char = ptr::null();
    // SAFETY: caller provides valid pointers.
    let ng = unsafe { sift_rs_cur_gids(c, out, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
    ng
}

/// Computes first and last gid of a cursor (`sift_cur_gid_span`).
///
/// # Safety
/// `c`, `lo`, and `hi` must be valid.
pub(crate) unsafe extern "C" fn sift_cur_gid_span(c: *const SiftCur, lo: *mut u32, hi: *mut u32) {
    let mut err: *const c_char = ptr::null();
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_gid_span(c, lo, hi, &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
}

/// Initializes a cursor over sorted raw TIDs (`sift_cur_tids`).
///
/// # Safety
/// `c`, `t[..n]`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_tids(c: *mut SiftCur, t: *const u64, n: u32, buf: *mut u8) {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_tids_init(c, t, n, buf, Some(ls_seek)) };
}

/// Initializes a windowed GROUPED cursor (`sift_cur_window`).
///
/// # Safety
/// `c` and `buf` must be valid.
pub(crate) unsafe extern "C" fn sift_cur_window(
    c: *mut SiftCur,
    ng: u32,
    total: u32,
    plen: u64,
    buf: *mut u8,
    locate: Option<unsafe extern "C" fn(*mut SiftCur, u32, u32) -> u32>,
    read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
) {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_init_window(c, ng, total, plen, buf, locate, read, Some(gr_seek)) };
}

/// Initializes a cursor over an encoded blob (`sift_cur_blob`).
///
/// # Safety
/// `c`, `blob[..len]`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_blob(c: *mut SiftCur, blob: *const u8, len: usize, buf: *mut u8) {
    let mut err: *const c_char = ptr::null();
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_blob_init(c, blob, len, buf, Some(ls_seek), Some(gr_seek), &mut err) };
    // SAFETY: zero live `Drop` locals.
    unsafe { corrupt_if_err(err) };
}

/// Peeks the next gid >= `target` (`sift_cur_peek_gid`).
///
/// # Safety
/// `c` must be valid.
pub unsafe fn sift_cur_peek_gid(c: *mut SiftCur, target: u32) -> u32 {
    let mut gid = u32::MAX;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is valid.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_cur_peek_gid(&CUR_HOST_OPS, c, target, &mut gid)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    gid
}

/// Peeks the 256-bit page mask of the current peeked GROUPED group (`sift_cur_peek_pages`).
///
/// # Safety
/// `c` and `pages_out[..4]` must be valid.
pub(crate) unsafe fn sift_cur_peek_pages(c: *const SiftCur, pages_out: *mut u64) -> c_int {
    let mut ok = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            sift_rs_cur_peek_pages(&CUR_HOST_OPS, c, pages_out, &mut ok)
        })
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    ok
}

/// Returns the child cursors of an OR cursor, or NULL otherwise (`sift_cur_or_kids`).
///
/// # Safety
/// `c` and `k` must be valid.
pub(crate) unsafe fn sift_cur_or_kids(c: *const SiftCur, k: *mut c_int) -> *mut *mut SiftCur {
    // SAFETY: `c` is a valid `SiftCur`.
    unsafe {
        let is_or = (*c)
            .seek
            .is_some_and(|f| (f as usize) == (or_seek as *const () as usize));
        if !is_or {
            return ptr::null_mut();
        }
        *k = (*c).u.op.k;
        (*c).u.op.kid
    }
}

/// Inline helper matching `sift_next` in `src/bm25/bitmap/bitmap.h`.
#[inline]
pub(crate) unsafe fn cur_next(c: *mut SiftCur) -> *const SiftGrp {
    // SAFETY: `c` is valid and `c->seek` is initialized.
    unsafe {
        let target = if (*c).state != 0 {
            (*c).g.gid.wrapping_add(1)
        } else {
            0
        };
        match (*c).seek {
            Some(f) => f(c, target),
            None => ptr::null(),
        }
    }
}

/// Inline helper matching `sift_seek` in `src/bm25/bitmap/bitmap.h`.
#[inline]
pub(crate) unsafe fn cur_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    // SAFETY: `c` is valid and `c->seek` is initialized.
    unsafe {
        match (*c).seek {
            Some(f) => f(c, target),
            None => ptr::null(),
        }
    }
}

/// Seeks `c` to exact group `gid` or returns NULL (`sift_seek_eq`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seek_eq(c: *mut SiftCur, gid: u32) -> *const SiftGrp {
    let mut g: *const SiftGrp = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is valid.
    let st = unsafe { sift_rs_cur_seek_eq(&CUR_HOST_OPS, c, gid, &mut g, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    g
}

/// Initializes an AND combinator cursor (`sift_cur_and`).
///
/// # Safety
/// `c`, `kid[..k]`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_and(
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_init_and(&CUR_HOST_OPS, c, kid, k, buf) };
}

/// Initializes an OR combinator cursor (`sift_cur_or`).
///
/// # Safety
/// `c`, `kid[..k]`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_or(
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_init_or(&CUR_HOST_OPS, c, kid, k, buf) };
}

/// Attaches a min-heap backing array to an OR cursor (`sift_cur_or_heap`).
///
/// # Safety
/// `c` and `hp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_or_heap(c: *mut SiftCur, hp: *mut *mut SiftCur) {
    // SAFETY: `c` is an OR cursor.
    unsafe { (*c).u.op.hp = hp };
}

/// Initializes an ANDNOT combinator cursor (`sift_cur_andnot`).
///
/// # Safety
/// `c`, `kid[..2]`, and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_andnot(c: *mut SiftCur, kid: *mut *mut SiftCur, buf: *mut u8) {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_cur_init_andnot(&CUR_HOST_OPS, c, kid, buf) };
}

/// Counts total postings yielded by `c` (`sift_cur_count`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_count(c: *mut SiftCur) -> u64 {
    let mut total = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` is valid.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_cur_count(&CUR_HOST_OPS, c, &mut total))
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    total
}

/// Materializes all TIDs from `c` into `out` (`sift_tids`).
///
/// # Safety
/// `c` and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tids(c: *mut SiftCur, out: *mut u64) -> usize {
    let mut n = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: caller provides valid pointers.
    let st = unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || sift_rs_cur_tids(&CUR_HOST_OPS, c, out, &mut n))
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { cur_check(st, &eb) };
    n
}
