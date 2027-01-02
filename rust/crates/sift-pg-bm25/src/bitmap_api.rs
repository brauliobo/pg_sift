use super::blob::sift_rs_blob_n;
use super::cursor_list::{sift_rs_cur_blob_init, sift_rs_cur_gid_span, sift_rs_cur_gids, sift_rs_cur_tids_init};
use super::cursor_ops::{self, Op, init_op};
use super::{SiftCur, sift_k};
use crate::host::{pg_raise_err, sift_codec_corrupt};
use crate::seg_abi::GroupPages;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::bitmap::combinator::CurKind;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftCpu;
use sift_pg_base::cpu::{sift_cpu, sift_cpu_register, sift_simd_level_name};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::{SiftGrp, SiftKernels, sift_kern_scalar};
const SIFT_NISA: c_int = 3;
const SIFT_ISA_SCALAR: c_int = 0;
use sift_pg_core::sys::runtime::cpu_api::SIFT_SIMD_MAX_C;
static CUR_ISA: AtomicI32 = AtomicI32::new(SIFT_ISA_SCALAR);
static REGISTERED: AtomicBool = AtomicBool::new(false);
#[inline]
fn kern_for_isa(isa: c_int) -> &'static SiftKernels {
    #[cfg(target_arch = "aarch64")]
    {
        match isa {
            1 => &sift_pg_core::bm25::simd::sift_kern_neon,
            _ => &sift_kern_scalar,
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        match isa {
            1 => &sift_pg_core::bm25::simd::sift_kern_avx2,
            2 => &sift_pg_core::bm25::simd::sift_kern_avx512,
            _ => &sift_kern_scalar,
        }
    }
}
#[inline]
fn apply_isa(isa: c_int) {
    sift_k.store(core::ptr::from_ref(kern_for_isa(isa)).cast_mut(), Ordering::Relaxed);
    CUR_ISA.store(isa, Ordering::Relaxed);
}
unsafe extern "C" fn bitmap_rebind(cpu: *const CSiftCpu) {
    let c = unsafe { *cpu };
    let mut isa = c.active.min(c.detected);
    if !(0..SIFT_NISA).contains(&isa) {
        isa = SIFT_ISA_SCALAR;
    }
    apply_isa(isa);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_set_isa(isa: c_int) -> c_int {
    let detected = sift_cpu.detected.load(Ordering::Relaxed);
    if !(0..SIFT_NISA).contains(&isa) || isa > detected {
        return 0;
    }
    apply_isa(isa);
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
    if (0..=SIFT_SIMD_MAX_C).contains(&isa) { sift_simd_level_name(isa) } else { c"?".as_ptr() }
}
#[inline]
fn cur_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe {
        if st == SiftStatus::ErrCorruptData {
            sift_codec_corrupt(eb.message_buffer().as_ptr().cast::<c_char>());
        }
        pg_raise_err(st, eb);
    }
}
#[inline]
fn cur_call<T: Default>(call: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut eb = SiftErrBuf::default();
    let mut out = T::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            out = call()?;
            Ok(())
        })
    };
    if st != SiftStatus::Ok {
        cur_raise(st, &eb);
    }
    out
}
pub(super) unsafe extern "C" fn gr_seek(c: *mut SiftCur<'_>, target: u32) -> *const SiftGrp {
    cur_call(|| unsafe { cursor_ops::seek_group(&mut *c, target, CurKind::Grouped) }).map_or(ptr::null(), ptr::from_ref)
}
pub(super) unsafe extern "C" fn ls_seek(c: *mut SiftCur<'_>, target: u32) -> *const SiftGrp {
    cur_call(|| unsafe { cursor_ops::seek_group(&mut *c, target, CurKind::List) }).map_or(ptr::null(), ptr::from_ref)
}
pub(super) unsafe extern "C" fn and_seek(c: *mut SiftCur<'_>, target: u32) -> *const SiftGrp {
    cur_call(|| unsafe { cursor_ops::seek_group(&mut *c, target, CurKind::And) }).map_or(ptr::null(), ptr::from_ref)
}
pub(super) unsafe extern "C" fn or_seek(c: *mut SiftCur<'_>, target: u32) -> *const SiftGrp {
    cur_call(|| unsafe { cursor_ops::seek_group(&mut *c, target, CurKind::Or) }).map_or(ptr::null(), ptr::from_ref)
}
pub(super) unsafe extern "C" fn andnot_seek(c: *mut SiftCur<'_>, target: u32) -> *const SiftGrp {
    cur_call(|| unsafe { cursor_ops::seek_group(&mut *c, target, CurKind::AndNot) }).map_or(ptr::null(), ptr::from_ref)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blob_n(blob: *const u8) -> u32 {
    cur_call(|| sift_rs_blob_n(unsafe { opt_slice(blob, 16) }).map_err(cursor_ops::damage))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keylist_decode(blob: *const u8, len: usize, out: *mut u64) -> u32 {
    cur_call(|| unsafe {
        let tids = sift_bm25::bitmap::decode_keylist_cstr(opt_slice(blob, len)).map_err(cursor_ops::damage)?;
        sift_pg_base::guard::write_slice(out, &tids);
        Ok(tids.len() as u32)
    })
}
pub(crate) fn sift_cur_gids(c: &SiftCur<'_>, capacity: usize) -> Vec<u32> {
    cur_call(|| unsafe { sift_rs_cur_gids(c, capacity).map_err(cursor_ops::damage) })
}
pub(crate) fn sift_cur_gid_span(c: &SiftCur<'_>) -> (u32, u32) {
    cur_call(|| unsafe { sift_rs_cur_gid_span(c).map_err(cursor_ops::damage) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_tids(c: &mut SiftCur<'_>, t: *const u64, n: u32, buf: *mut u8) {
    unsafe {
        c.buf = cursor_ops::CursorScratch::new(opt_slice_mut(buf.cast(), crate::consts::SIFT_CUR_BUF));
        sift_rs_cur_tids_init(c, opt_slice(t, n as usize));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_blob(c: &mut SiftCur<'_>, blob: *const u8, len: usize, buf: *mut u8) {
    cur_call(|| unsafe {
        c.buf = cursor_ops::CursorScratch::new(opt_slice_mut(buf.cast(), crate::consts::SIFT_CUR_BUF));
        sift_rs_cur_blob_init(c, opt_slice(blob, len)).map_err(cursor_ops::damage)
    })
}
pub unsafe fn sift_cur_peek_gid(c: &mut SiftCur<'_>, target: u32) -> u32 {
    cur_call(|| unsafe { cursor_ops::peek_gid(c, target) })
}
pub(crate) fn sift_cur_peek_pages(c: &SiftCur<'_>) -> Option<GroupPages> {
    cur_call(|| unsafe { cursor_ops::peek_pages(c) })
}
pub(crate) fn sift_cur_or_kids<'c, 'p>(c: &'c SiftCur<'p>) -> &'c [cursor_ops::PostingCursorRef<'p>] {
    if c.kind() != CurKind::Or {
        return &[];
    }
    unsafe { c.children() }
}
#[inline]
pub(crate) unsafe fn cur_next<'c>(c: &'c mut SiftCur<'_>) -> Option<&'c SiftGrp> {
    let target = if c.state != 0 { c.g.gid.wrapping_add(1) } else { 0 };
    unsafe { cur_seek(c, target) }
}
#[inline]
pub(crate) unsafe fn cur_seek<'c>(c: &'c mut SiftCur<'_>, target: u32) -> Option<&'c SiftGrp> {
    unsafe { c.seek?(c, target).as_ref() }
}
pub(super) unsafe fn cur_seek_eq<'c>(c: &'c mut SiftCur<'_>, gid: u32) -> Option<&'c SiftGrp> {
    cur_call(|| unsafe { cursor_ops::seek_group(c, gid, CurKind::Other) })
}
fn init_cur_op<'p>(
    c: &mut SiftCur<'p>,
    kids: &mut [cursor_ops::PostingCursorRef<'p>],
    buf: &'p mut [core::mem::MaybeUninit<u8>],
    op: Op,
) {
    c.buf = cursor_ops::CursorScratch::new(buf);
    unsafe { init_op(c, kids, op) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_and<'p>(c: &mut SiftCur<'p>, kid: *mut *mut SiftCur<'p>, k: c_int, buf: *mut u8) {
    unsafe {
        init_cur_op(
            c,
            opt_slice_mut(kid.cast(), k.max(0) as usize),
            opt_slice_mut(buf.cast(), crate::consts::SIFT_CUR_BUF),
            Op::And,
        )
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_or<'p>(c: &mut SiftCur<'p>, kid: *mut *mut SiftCur<'p>, k: c_int, buf: *mut u8) {
    unsafe {
        init_cur_op(
            c,
            opt_slice_mut(kid.cast(), k.max(0) as usize),
            opt_slice_mut(buf.cast(), crate::consts::SIFT_CUR_BUF),
            Op::Or,
        )
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_andnot<'p>(c: &mut SiftCur<'p>, kid: *mut *mut SiftCur<'p>, buf: *mut u8) {
    unsafe {
        init_cur_op(c, opt_slice_mut(kid.cast(), 2), opt_slice_mut(buf.cast(), crate::consts::SIFT_CUR_BUF), Op::AndNot)
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cur_count(c: &mut SiftCur<'_>) -> u64 {
    cur_call(|| unsafe { cursor_ops::count(c) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tids(c: &mut SiftCur<'_>, out: *mut u64) -> usize {
    cur_call(|| unsafe {
        cursor_ops::tids(c, |group, at| (crate::active_kernels().tids)(group, ptr::null(), out.add(at)) as usize)
    })
}
