//! Thin C-ABI FFI shims for Format 1 XID stamp arithmetic (`src/col/f1/xstamp.h`),
//! delegating logic to `#![forbid(unsafe_code)]` `sift_f1_store::ver_xstamp`.

use core::ffi::c_int;

use sift_f1_store::ver_xstamp::{
    SIFT_XSTAMP_OPEN_MAX, XStamp, xstamp_pack, xstamp_union, xwait_note,
};

/// C-ABI mirror of `SiftXStamp` in `src/col/f1/xstamp.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftXStampC {
    pub next: u32,
    pub base: u32,
    pub open: u64,
}

/// C-ABI mirror of `SiftXWait` in `src/col/f1/xstamp.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftXWaitC {
    pub top: u32,
    pub n: c_int,
    pub xid: [u32; SIFT_XSTAMP_OPEN_MAX],
}

/// Records an in-progress inserter XID in `w` (`sift_xwait_note`).
///
/// # Safety
/// `w` must be a valid writable `SiftXWait`.
pub unsafe extern "C" fn sift_xwait_note(w: *mut SiftXWaitC, x: u32) -> bool {
    if w.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `w`.
    let wr = unsafe { &mut *w };
    let mut n = wr.n.max(0) as usize;
    let ok = xwait_note(&mut wr.xid, &mut n, x);
    wr.n = n as c_int;
    ok
}

/// Packs `(top, xid[0..n])` into a `SiftXStamp` (`sift_xstamp_pack`).
///
/// # Safety
/// `xid` must hold `n` readable `u32`s when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xstamp_pack(top: u32, xid: *const u32, n: c_int) -> SiftXStampC {
    // SAFETY: caller guarantees `xid` holds `n` readable entries when non-null and positive.
    let xs = unsafe { crate::guard::opt_slice(xid, n.max(0) as usize) };
    let s = xstamp_pack(top, xs);
    SiftXStampC {
        next: s.next,
        base: s.base,
        open: s.open,
    }
}

/// Computes the union of two XID stamps (`sift_xstamp_union`).
///
/// # Safety
/// `a` and `b` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xstamp_union(a: *mut SiftXStampC, b: *const SiftXStampC) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `a` and `b`.
    let (ar, br) = unsafe { (&mut *a, &*b) };
    let mut xa = XStamp {
        next: ar.next,
        base: ar.base,
        open: ar.open,
    };
    let xb = XStamp {
        next: br.next,
        base: br.base,
        open: br.open,
    };
    let ok = xstamp_union(&mut xa, xb);
    ar.next = xa.next;
    ar.base = xa.base;
    ar.open = xa.open;
    ok
}
