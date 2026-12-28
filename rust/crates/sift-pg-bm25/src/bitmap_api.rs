use super::blob::sift_rs_blob_n;
use super::chunk::{sift_rs_chunk_grp, sift_rs_keylist_decode};
use super::cursor_list::{
    sift_rs_cur_blob_init, sift_rs_cur_gid_span, sift_rs_cur_gids, sift_rs_cur_tids_init,
    sift_rs_ls_seek,
};
use super::cursor_ops::{
    SiftCurHostOps, SiftRsCurInitWindowArgs, sift_rs_cur_and_seek, sift_rs_cur_andnot_seek,
    sift_rs_cur_count, sift_rs_cur_gr_seek, sift_rs_cur_init_and, sift_rs_cur_init_andnot,
    sift_rs_cur_init_or, sift_rs_cur_init_window, sift_rs_cur_or_seek, sift_rs_cur_peek_gid,
    sift_rs_cur_peek_pages, sift_rs_cur_seek_eq, sift_rs_cur_tids,
};
use super::{SiftCur, sift_k};
use crate::host::{pg_raise_err, sift_codec_corrupt};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::engine::CSiftCpu;
use sift_pg_base::cpu::{sift_cpu, sift_cpu_register, sift_simd_level_name};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::{SiftGrp, SiftKernels, sift_kern_scalar};
const SIFT_NISA: c_int = 3;
const SIFT_ISA_SCALAR: c_int = 0;
use sift_pg_core::sys::runtime::cpu_api::SIFT_SIMD_MAX_C;
static CUR_ISA: AtomicI32 = AtomicI32::new(SIFT_ISA_SCALAR);
static REGISTERED: AtomicBool = AtomicBool::new(false);
use crate::dispatch::io::{
    cur_group_peek_try, cur_group_read_try, cur_locate_try, cur_seek_ext_try,
};
#[inline]
fn kern_for_isa(isa: c_int) -> *const SiftKernels {
    #[cfg(target_arch = "aarch64")]
    {
        match isa {
            1 => &raw const sift_pg_core::bm25::simd::sift_kern_neon,
            _ => &raw const sift_kern_scalar,
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        match isa {
            1 => &raw const sift_pg_core::bm25::simd::sift_kern_avx2,
            2 => &raw const sift_pg_core::bm25::simd::sift_kern_avx512,
            _ => &raw const sift_kern_scalar,
        }
    }
}
unsafe extern "C" fn bitmap_rebind(cpu: *const CSiftCpu) {
    let c = unsafe { *cpu };
    let mut isa = c.active.min(c.detected);
    if !(0..SIFT_NISA).contains(&isa) {
        isa = SIFT_ISA_SCALAR;
    }
    sift_k.store(kern_for_isa(isa).cast_mut(), Ordering::Relaxed);
    CUR_ISA.store(isa, Ordering::Relaxed);
}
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_init() -> c_int {
    unsafe {
        if !REGISTERED.swap(true, Ordering::AcqRel) {
            sift_cpu_register(bitmap_rebind);
        } else {
            bitmap_rebind((&raw const sift_cpu).cast::<CSiftCpu>());
        }
        CUR_ISA.load(Ordering::Relaxed)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_isa() -> c_int {
    CUR_ISA.load(Ordering::Relaxed)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_isa_name(isa: c_int) -> *const c_char {
    if (0..=SIFT_SIMD_MAX_C).contains(&isa) {
        sift_simd_level_name(isa)
    } else {
        c"?".as_ptr()
    }
}
#[inline]
fn cur_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe {
        if st == SiftStatus::ErrCorruptData {
            sift_codec_corrupt(eb.msg.as_ptr().cast::<c_char>());
        }
        pg_raise_err(st, eb);
    }
}
#[inline]
fn cur_check(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        cur_raise(st, eb);
    }
}
#[inline]
unsafe fn corrupt_if_err(err: *const c_char) {
    if !err.is_null() {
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
    let mut g = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cur_gr_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    cur_check(st, &eb);
    g
}
unsafe extern "C" fn ls_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    unsafe {
        let mut err = ptr::null();
        let g = sift_rs_ls_seek(c, target, &mut err);
        corrupt_if_err(err);
        g
    }
}
unsafe extern "C" fn and_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cur_and_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    cur_check(st, &eb);
    g
}
unsafe extern "C" fn or_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cur_or_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    cur_check(st, &eb);
    g
}
unsafe extern "C" fn andnot_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cur_andnot_seek(&CUR_HOST_OPS, c, target, &mut g, &mut eb) };
    cur_check(st, &eb);
    g
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blob_n(blob: *const u8) -> u32 {
    unsafe {
        let mut err = ptr::null();
        let n = sift_rs_blob_n(blob, &mut err);
        corrupt_if_err(err);
        n
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_grp(chunk: *const u8, gid: u32, g: *mut SiftGrp, buf: *mut u8) {
    let mut err = ptr::null();
    unsafe {
        sift_rs_chunk_grp(chunk, gid, g, buf, &mut err);
        corrupt_if_err(err);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keylist_decode(blob: *const u8, len: usize, out: *mut u64) -> u32 {
    unsafe {
        let mut err = ptr::null();
        let n = sift_rs_keylist_decode(opt_slice(blob, len), out, &mut err);
        corrupt_if_err(err);
        n
    }
}
pub(crate) unsafe fn sift_cur_gids(c: *mut SiftCur, out: *mut u32) -> u32 {
    unsafe {
        let mut err = ptr::null();
        let ng = sift_rs_cur_gids(c, out, &mut err);
        corrupt_if_err(err);
        ng
    }
}
pub(crate) unsafe fn sift_cur_gid_span(c: *const SiftCur, lo: &mut u32, hi: &mut u32) {
    let mut err = ptr::null();
    unsafe {
        sift_rs_cur_gid_span(c, lo, hi, &mut err);
        corrupt_if_err(err);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_tids(c: *mut SiftCur, t: *const u64, n: u32, buf: *mut u8) {
    unsafe { sift_rs_cur_tids_init(c, t, n, buf, Some(ls_seek)) };
}
pub(crate) unsafe fn sift_cur_window(
    c: *mut SiftCur,
    ng: u32,
    total: u32,
    plen: u64,
    buf: *mut u8,
    locate: Option<unsafe extern "C" fn(*mut SiftCur, u32, u32) -> u32>,
    read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
) {
    unsafe {
        sift_rs_cur_init_window(SiftRsCurInitWindowArgs {
            c,
            ng,
            total,
            plen,
            buf,
            locate,
            read,
            gr_seek_fn: Some(gr_seek),
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_blob(c: *mut SiftCur, blob: *const u8, len: usize, buf: *mut u8) {
    let mut err = ptr::null();
    unsafe {
        sift_rs_cur_blob_init(c, blob, len, buf, Some(ls_seek), Some(gr_seek), &mut err);
        corrupt_if_err(err);
    }
}
pub unsafe fn sift_cur_peek_gid(c: *mut SiftCur, target: u32) -> u32 {
    unsafe {
        let mut gid = u32::MAX;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_cur_peek_gid(&CUR_HOST_OPS, c, target, &mut gid)
        });
        cur_check(st, &eb);
        gid
    }
}
pub(crate) unsafe fn sift_cur_peek_pages(c: *const SiftCur, pages_out: *mut u64) -> c_int {
    unsafe {
        let mut ok = 0;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_cur_peek_pages(&CUR_HOST_OPS, c, pages_out, &mut ok)
        });
        cur_check(st, &eb);
        ok
    }
}
pub(crate) unsafe fn sift_cur_or_kids(c: *const SiftCur, k: *mut c_int) -> *mut *mut SiftCur {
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
#[inline]
pub(crate) unsafe fn cur_next(c: *mut SiftCur) -> *const SiftGrp {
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
#[inline]
pub(crate) unsafe fn cur_seek(c: *mut SiftCur, target: u32) -> *const SiftGrp {
    unsafe {
        match (*c).seek {
            Some(f) => f(c, target),
            None => ptr::null(),
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seek_eq(c: *mut SiftCur, gid: u32) -> *const SiftGrp {
    let mut g = ptr::null();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_rs_cur_seek_eq(&CUR_HOST_OPS, c, gid, &mut g, &mut eb) };
    cur_check(st, &eb);
    g
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_and(
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    unsafe { sift_rs_cur_init_and(&CUR_HOST_OPS, c, kid, k, buf) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_or(
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    unsafe { sift_rs_cur_init_or(&CUR_HOST_OPS, c, kid, k, buf) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_or_heap(c: *mut SiftCur, hp: *mut *mut SiftCur) {
    unsafe { (*c).u.op.hp = hp };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_andnot(c: *mut SiftCur, kid: *mut *mut SiftCur, buf: *mut u8) {
    unsafe { sift_rs_cur_init_andnot(&CUR_HOST_OPS, c, kid, buf) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_count(c: *mut SiftCur) -> u64 {
    unsafe {
        let mut total = 0u64;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_cur_count(&CUR_HOST_OPS, c, &mut total));
        cur_check(st, &eb);
        total
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tids(c: *mut SiftCur, out: *mut u64) -> usize {
    unsafe {
        let mut n = 0usize;
        let mut eb = SiftErrBuf::default();
        let st = crate::guard::run_ffi(&mut eb, || sift_rs_cur_tids(&CUR_HOST_OPS, c, out, &mut n));
        cur_check(st, &eb);
        n
    }
}
