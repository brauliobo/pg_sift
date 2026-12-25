//! Flip 1 — Whole-Subsystem BM25 C-ABI FFI Cutover (`sift-ffi/src/flip1_bm25/`).
//!
//! Replaces portable C modules under `src/bm25/` with Rust `sift-bm25`
//! implementations behind zero-longjmp C-ABI entrypoints.

pub mod bitmap_api;
pub mod blob;
pub mod caches_api;
pub mod chunk;
pub mod cursor;
pub mod cursor_list;
pub mod cursor_ops;
pub mod deadkeys;
pub mod dict_api;
pub mod dict_driver;
pub mod dict_read_api;
pub mod fielddl_api;
pub mod inv;
pub mod inv_api;
pub mod inv_driver_ffi;
pub mod livebounds_api;
pub mod livebounds_walk;
pub mod merge;
pub mod phrase_api;
pub mod pos_api;
pub mod pos_driver;
pub mod pos_phrase;
pub mod post_stream;
pub mod posting;
pub mod posting_api;
pub mod posting_tf_api;
pub mod postw_api;
pub mod postw_driver_ffi;
pub mod prefix_cache;
pub mod walk_api;
pub mod walk_driver_ffi;
pub mod walk_verify_api;
pub mod wmemo;
pub mod wmemo_prefix_api;

/// C-ABI mirror of `SiftTermInfo` in `src/bm25/dict/dict.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTermInfo {
    pub df: u32,
    pub ldf: u32,
    pub post_off: u64,
    pub post_len: u64,
    pub codec_len: u64,
    pub nnib: u32,
    pub pos_len: u64,
    pub inline_pos: *const u8,
    pub inline_keys: [u64; 2],
    pub inline_tf: [u8; 2],
    pub flags: u8,
    pub max_bound: u8,
    pub slot: i32,
}

/// C-ABI mirror of `SiftSegEntry` in `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSegEntry {
    pub seg_gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

/// C-ABI mirror of `SiftBm25` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftBm25 {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub c0: f32,
    pub c1: f32,
}

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_codec::kernels::bits_of;

use crate::bm25_simd::{SiftGrp, SiftKernels};

/// `SIFT_LIST_BLOCK` (256) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_LIST_BLOCK: usize = 256;
/// `SIFT_LIST_SLICE` (16) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_LIST_SLICE: u32 = 16;
/// `SIFT_GROUP_SHIFT` (8) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_GROUP_SHIFT: u32 = 8;
/// `SIFT_GROUP_PAGES` (256) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_GROUP_PAGES: u32 = 256;
/// `SIFT_LIST_OB_MAX` (9) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_LIST_OB_MAX: u32 = 9;
/// `SIFT_MAX_W` (64) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_MAX_W: u32 = 64;
/// `SIFT_GRP_BYTES` (256 * 64 = 16384) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_GRP_BYTES: usize = (SIFT_GROUP_PAGES as usize) * (SIFT_MAX_W as usize);
/// `SIFT_OR_HEAP_MIN` (8) matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_OR_HEAP_MIN: c_int = 8;

/// Blob kinds matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_LIST: c_int = 1;
pub const SIFT_GROUPED: c_int = 2;

/// Blob flags matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_F_TF: u8 = 1;
pub const SIFT_F_POFF64: u8 = 2;

/// Container types matching `src/bm25/bitmap/bitmap.h`.
pub const SIFT_CT_AUTO: c_int = 0;
pub const SIFT_CT_ARRAY: c_int = 2;
pub const SIFT_CT_PACKED: c_int = 3;

/// `PACKED_TYPE` marker matching `src/bm25/bitmap/int.h`.
pub const PACKED_TYPE: u32 = 0xE0;
/// `packed_w[]` matching `src/bm25/bitmap/int.h`.
pub const PACKED_W: [u8; 11] = [1, 2, 4, 8, 16, 24, 32, 40, 48, 56, 64];

/// C-ABI mirror of `sift_enc_opts` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftEncOpts {
    pub kind: c_int,
    pub ctype: c_int,
    pub bias: f64,
    pub tf: c_int,
    pub poff64: c_int,
}

/// C-ABI mirror of `sift_list_enc` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftListEnc {
    pub ob: u32,
    pub prev: u64,
}

/// C-ABI mirror of `ef_blk` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EfBlk {
    pub x0: u64,
    pub u: u64,
    pub cnt: u32,
    pub l: u32,
    pub lows: *const u8,
    pub highs: *const u8,
    pub end: *const u8,
}

/// C-ABI mirror of `sift_cur.gr` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurGr {
    pub payload: *const u8,
    pub poff64: *const u8,
    pub key: *const u32,
    pub poff: *const u32,
    pub base: *const u32,
    pub plen: u64,
    pub ng: u32,
    pub i: u32,
    pub pi: u32,
    pub first: u32,
    pub total: u32,
    pub poff_is_64: u8,
    pub locate: Option<unsafe extern "C" fn(*mut SiftCur, u32, u32) -> u32>,
}

/// C-ABI mirror of `sift_cur.ls` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurLs {
    pub t: *const u64,
    pub p: *const u8,
    pub end: *const u8,
    pub prev: u64,
    pub lim: u64,
    pub n: u32,
    pub i: u32,
    pub bi: u32,
    pub bn: u32,
    pub w: u32,
    pub ob: u32,
    pub cb: EfBlk,
    pub cstart: u32,
    pub ck: u32,
    pub cw: u32,
    pub cpos: u64,
    pub blk: [u64; SIFT_LIST_BLOCK],
}

/// C-ABI mirror of `sift_cur.op` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurOp {
    pub kid: *mut *mut SiftCur,
    pub k: c_int,
    pub hp: *mut *mut SiftCur,
    pub hlen: c_int,
    pub heapified: u8,
    pub est: u64,
}

/// Union payload of `sift_cur`.
#[repr(C)]
#[derive(Copy, Clone)]
pub union SiftCurPayload {
    pub gr: SiftCurGr,
    pub ls: SiftCurLs,
    pub op: SiftCurOp,
}

impl core::fmt::Debug for SiftCurPayload {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SiftCurPayload { .. }")
    }
}

/// C-ABI mirror of `struct sift_cur` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
pub struct SiftCur {
    pub seek: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub g: SiftGrp,
    pub state: c_int,
    pub cur_kind: u8,
    pub buf: *mut u8,
    pub tf: *const u8,
    pub ub: *const u8,
    pub blk: *const u8,
    pub group_read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
    pub group_peek: Option<unsafe extern "C" fn(*const SiftCur, u64, *mut u8)>,
    pub ub1: u32,
    pub u: SiftCurPayload,
}

impl core::fmt::Debug for SiftCur {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftCur")
            .field("state", &self.state)
            .field("cur_kind", &self.cur_kind)
            .field("g", &self.g)
            .finish()
    }
}

/// Active BM25 bitmap SIMD kernel dispatch table (exported directly from Rust).
#[unsafe(no_mangle)]
pub static sift_k: core::sync::atomic::AtomicPtr<SiftKernels> =
    core::sync::atomic::AtomicPtr::new((&raw const crate::bm25_simd::sift_kern_scalar).cast_mut());

/// Returns the active `SiftKernels` table pointer (never null).
#[inline]
pub(crate) fn active_kernels() -> &'static SiftKernels {
    // SAFETY: `sift_k` is initialized to `&sift_kern_scalar` and only ever points
    // to static `SiftKernels` tables (`sift_kern_scalar`, `avx2`, `avx512`, `neon`).
    unsafe { &*sift_k.load(core::sync::atomic::Ordering::Relaxed) }
}

/// Software SWAR 64-bit popcount (zero `popcnt` instruction for x86-64 baseline ISA).
#[inline]
pub(crate) const fn swar_pc64(mut x: u64) -> u32 {
    x -= (x >> 1) & 0x5555_5555_5555_5555;
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    (((x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F).wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32
}

#[inline]
pub(crate) const fn tid_blk(t: u64) -> u32 {
    (t >> 16) as u32
}

#[inline]
pub(crate) const fn tid_off(t: u64) -> u32 {
    (t & 0xffff) as u32
}

#[inline]
pub(crate) const fn tid_gid(t: u64) -> u32 {
    (t >> (16 + SIFT_GROUP_SHIFT)) as u32
}

#[inline]
pub(crate) const fn sift_tid(blk: u32, off: u32) -> u64 {
    ((blk as u64) << 16) | (off as u64)
}

#[inline]
pub(crate) const fn packed_w_of(ctype: u32) -> u32 {
    let idx = (ctype & 0x1f) as usize;
    if idx < PACKED_W.len() {
        PACKED_W[idx] as u32
    } else {
        0
    }
}

#[inline]
pub(crate) const fn packed_bytes(n: u32, ob: u32) -> usize {
    33 + ((n as usize) * (ob as usize)).div_ceil(8) + (n as usize).div_ceil(8)
}

#[inline]
pub(crate) const fn ef_l(u: u64, cnt: u32) -> u32 {
    if u > cnt as u64 {
        bits_of(u / cnt as u64) - 1
    } else {
        0
    }
}

#[inline]
pub(crate) const fn ef_lows(cnt: u32, l: u32) -> usize {
    ((cnt as usize) * (l as usize)).div_ceil(8)
}

#[inline]
pub(crate) const fn ef_highs(u: u64, cnt: u32, l: u32) -> usize {
    (cnt as u64 + ((u - 1) >> l)).div_ceil(8) as usize
}

#[inline]
pub(crate) const fn blk_cnt(n: u32, i: u32) -> u32 {
    let rem = n - i;
    if rem < SIFT_LIST_BLOCK as u32 {
        rem
    } else {
        SIFT_LIST_BLOCK as u32
    }
}

#[inline]
pub(crate) const fn group_width_ok(w: u32) -> bool {
    w != 0 && ((w <= 8 && (w & (w - 1)) == 0) || (w <= SIFT_MAX_W && (w & 7) == 0))
}

#[inline]
pub(crate) unsafe fn ld32(p: *const u8) -> u32 {
    // SAFETY: caller ensures `p` has 4 readable bytes.
    u32::from_le_bytes(unsafe { ptr::read_unaligned(p.cast::<[u8; 4]>()) })
}

#[inline]
pub(crate) unsafe fn ld64u(p: *const u8) -> u64 {
    // SAFETY: caller ensures `p` has 8 readable bytes.
    u64::from_le_bytes(unsafe { ptr::read_unaligned(p.cast::<[u8; 8]>()) })
}

#[inline]
pub(crate) unsafe fn ld_upto8(p: *const u8, end: *const u8) -> u64 {
    // SAFETY: caller ensures `p <= end` within the same allocation.
    let rem = unsafe { end.offset_from(p) } as usize;
    if rem >= 8 {
        // SAFETY: at least 8 bytes readable.
        return unsafe { ld64u(p) };
    }
    let mut buf = [0u8; 8];
    if rem > 0 {
        // SAFETY: `rem < 8`, `p[..rem]` is readable.
        unsafe { ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), rem) };
    }
    u64::from_le_bytes(buf)
}

#[inline]
pub(crate) unsafe fn sift_stn(p: *mut u8, w: u32, v: u64) {
    // SAFETY: caller guarantees `w` is 1, 2, 4, or 8 and `p[..w]` is writable.
    unsafe {
        match w {
            1 => *p = v as u8,
            2 => ptr::write_unaligned(p.cast::<[u8; 2]>(), (v as u16).to_le_bytes()),
            4 => ptr::write_unaligned(p.cast::<[u8; 4]>(), (v as u32).to_le_bytes()),
            _ => ptr::write_unaligned(p.cast::<[u8; 8]>(), v.to_le_bytes()),
        }
    }
}

#[inline]
pub(crate) unsafe fn get_varint_n(mut p: *const u8, end: *const u8) -> Option<(u64, *const u8)> {
    let mut x = 0u64;
    let mut s = 0u32;
    while p < end && s < 56 {
        // SAFETY: `p < end` within caller's slice.
        let b = unsafe { *p };
        // SAFETY: advancing by 1 within `..=end`.
        p = unsafe { p.add(1) };
        x |= u64::from(b & 0x7f) << s;
        if (b & 0x80) == 0 {
            return Some((x, p));
        }
        s += 7;
    }
    None
}

#[inline]
pub(crate) unsafe fn get_varint_padded(
    mut p: *const u8,
) -> Result<(u64, *const u8), *const c_char> {
    let mut x = 0u64;
    let mut s = 0u32;
    while s < 56 {
        // SAFETY: caller guarantees blob is followed by SIFT_KERN_PAD zero bytes.
        let b = unsafe { *p };
        // SAFETY: advancing by 1 within padded blob.
        p = unsafe { p.add(1) };
        x |= u64::from(b & 0x7f) << s;
        if (b & 0x80) == 0 {
            return Ok((x, p));
        }
        s += 7;
    }
    Err(c"varint longer than 56 bits".as_ptr())
}

#[inline]
pub(crate) fn cb_status_ok(
    st: sift_abi::SiftStatus,
    eb: &sift_abi::SiftErrBuf,
) -> Result<(), sift_host::SiftError> {
    if st == sift_abi::SiftStatus::Ok {
        Ok(())
    } else {
        Err(sift_host::SiftError::from_err_buf(st, eb))
    }
}

#[inline]
pub(crate) fn cb_missing(name: &str) -> sift_host::SiftError {
    sift_host::SiftError::Invariant {
        msg: format!("missing {name}"),
    }
}

#[inline]
pub(crate) fn cb_call_bytes(
    cb: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *const u8,
            usize,
            *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus,
    >,
    ctx: *mut core::ffi::c_void,
    data: &[u8],
    name: &str,
) -> Result<(), sift_host::SiftError> {
    let f = cb.ok_or_else(|| cb_missing(name))?;
    let mut eb = sift_abi::SiftErrBuf::default();
    // SAFETY: `f` wraps a zero-longjmp C host write callback.
    cb_status_ok(unsafe { f(ctx, data.as_ptr(), data.len(), &mut eb) }, &eb)
}

#[inline]
pub(crate) fn cb_call_unit(
    cb: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus,
    >,
    ctx: *mut core::ffi::c_void,
    name: &str,
) -> Result<(), sift_host::SiftError> {
    let f = cb.ok_or_else(|| cb_missing(name))?;
    let mut eb = sift_abi::SiftErrBuf::default();
    // SAFETY: `f` wraps a zero-longjmp C host callback.
    cb_status_ok(unsafe { f(ctx, &mut eb) }, &eb)
}

#[inline]
pub(crate) fn cb_call_interrupts(
    cb: Option<unsafe extern "C" fn(*mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus>,
) -> Result<(), sift_host::SiftError> {
    if let Some(f) = cb {
        let mut eb = sift_abi::SiftErrBuf::default();
        // SAFETY: `f` wraps `CHECK_FOR_INTERRUPTS` in `R3_TRY`.
        cb_status_ok(unsafe { f(&mut eb) }, &eb)?;
    }
    Ok(())
}

#[inline]
pub(crate) fn cb_call_term(
    cb: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *const c_char,
            c_int,
            *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus,
    >,
    ctx: *mut core::ffi::c_void,
    term: &[u8],
    name: &str,
) -> Result<(), sift_host::SiftError> {
    let f = cb.ok_or_else(|| cb_missing(name))?;
    let mut eb = sift_abi::SiftErrBuf::default();
    // SAFETY: `f` wraps a zero-longjmp C term callback.
    let st = unsafe {
        f(
            ctx,
            term.as_ptr().cast::<c_char>(),
            term.len() as c_int,
            &mut eb,
        )
    };
    cb_status_ok(st, &eb)
}

#[inline]
pub(crate) fn cb_call_term_arg<T>(
    cb: Option<
        unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *const c_char,
            c_int,
            T,
            *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus,
    >,
    ctx: *mut core::ffi::c_void,
    term: &[u8],
    arg: T,
    name: &str,
) -> Result<(), sift_host::SiftError> {
    let f = cb.ok_or_else(|| cb_missing(name))?;
    let mut eb = sift_abi::SiftErrBuf::default();
    // SAFETY: `f` wraps a zero-longjmp C term callback with extra value argument.
    let st = unsafe {
        f(
            ctx,
            term.as_ptr().cast::<c_char>(),
            term.len() as c_int,
            arg,
            &mut eb,
        )
    };
    cb_status_ok(st, &eb)
}
