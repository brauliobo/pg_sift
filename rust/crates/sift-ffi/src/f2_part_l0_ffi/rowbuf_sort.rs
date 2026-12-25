//! C-ABI FFI exports for `SiftRowBuf` sorting (`src/col/f2/rowbuf/rowbuf.h`),
//! replacing `src/col/f2/rowbuf/sort.c` and backed by `sift_f2_l0::rowbuf::cmp_f8`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::slice;
pub(crate) use sift_abi::agg::SIFT_CELL_F8;
pub(crate) use sift_abi::agg::SIFT_CELL_INT;

use sift_abi::HostMemCtx;
use sift_f2_l0::rowbuf::cmp_f8;
use sift_f2_l0::rowbuf_algo::{
    build_generic_perm, build_int_keyed_perm, cmp_nulls, is_already_ordered,
};
use sift_f2_l0::wire::{SIFT_BOUND_BYTES, SIFT_KEY_DESC, SIFT_KEY_ORDER_MAX};

use crate::r3_f2_gp_ffi::{raw_slice, raw_slice_mut};

use super::rowbuf_reorder::sift_rowbuf_permute;

/// C-ABI mirror of `SiftStrArena` in `src/col/f2/batch.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStrArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut c_void,
    pub at: *mut c_char,
    pub left: usize,
    pub nchunks: u64,
    pub bytes: u64,
}

/// C-ABI mirror of `SiftPartSpec` prefix used by `sort.c` (`src/col/f2/rowbuf/rowbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartSpec {
    pub ncols: c_int,
    pub kinds: *const u32,
    pub nsort: c_int,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
}

/// C-ABI mirror of `SiftRowBuf` in `src/col/f2/rowbuf/rowbuf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowBuf {
    pub ncols: c_int,
    pub kinds: *mut u32,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; SIFT_BOUND_BYTES],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub cx: *mut HostMemCtx,
    pub strs: SiftStrArena,
}

#[inline]
unsafe fn cmp_val_ord(rb: &SiftRowBuf, c: usize, r1: usize, r2: usize) -> Ordering {
    // SAFETY: caller guarantees `c < rb.ncols` and `r1, r2 < rb.n`.
    let kind = unsafe { *rb.kinds.add(c) };
    if kind == SIFT_CELL_INT {
        // SAFETY: INT column `c` has `rb.i[c]` holding at least `rb.n` `i64`s.
        let (a, b) = unsafe {
            let col = *rb.i.add(c);
            (*col.add(r1), *col.add(r2))
        };
        return a.cmp(&b);
    }
    if kind == SIFT_CELL_F8 {
        // SAFETY: F8 column `c` has `rb.f[c]` holding at least `rb.n` `f64`s.
        let (a, b) = unsafe {
            let col = *rb.f.add(c);
            (*col.add(r1), *col.add(r2))
        };
        return cmp_f8(a, b);
    }
    // SAFETY: STR column `c` has `rb.s[c]` and `rb.slen[c]` holding at least `rb.n` entries.
    let (a, b) = unsafe {
        let sp = *rb.s.add(c);
        let lp = *rb.slen.add(c);
        let s1 = *sp.add(r1);
        let l1 = *lp.add(r1) as usize;
        let s2 = *sp.add(r2);
        let l2 = *lp.add(r2) as usize;
        (
            if l1 == 0 || s1.is_null() {
                &[][..]
            } else {
                slice::from_raw_parts(s1.cast::<u8>(), l1)
            },
            if l2 == 0 || s2.is_null() {
                &[][..]
            } else {
                slice::from_raw_parts(s2.cast::<u8>(), l2)
            },
        )
    };
    a.cmp(b)
}

#[inline]
unsafe fn row_cmp_ord(
    rb: &SiftRowBuf,
    cols: &[u16],
    flags: &[u8; SIFT_KEY_ORDER_MAX],
    r1: usize,
    r2: usize,
) -> Ordering {
    for (k, &col) in cols.iter().enumerate() {
        let c = usize::from(col);
        // SAFETY: `c < rb.ncols` and `r1, r2 < rb.n`.
        let (n1, n2) = unsafe {
            let np = *rb.isnull.add(c);
            (*np.add(r1), *np.add(r2))
        };
        let fl = flags[k];
        let ord = if n1 || n2 {
            cmp_nulls(n1, n2, fl)
        } else {
            // SAFETY: non-null cells at `c`, `r1`, `r2`.
            let raw = unsafe { cmp_val_ord(rb, c, r1, r2) };
            if (fl & (SIFT_KEY_DESC as u8)) != 0 {
                raw.reverse()
            } else {
                raw
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    // SAFETY: `r1, r2 < rb.n` inside `rb.tid`.
    let (t1, t2) = unsafe { (*rb.tid.add(r1), *rb.tid.add(r2)) };
    t1.cmp(&t2)
}

/// # Safety
/// `rb` must be a valid `SiftRowBuf` with `0 <= c < rb.ncols` and `0 <= r1, r2 < rb.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_cmp_val(
    rb: *const SiftRowBuf,
    c: c_int,
    r1: c_int,
    r2: c_int,
) -> c_int {
    if rb.is_null() || c < 0 || r1 < 0 || r2 < 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid `rb`, `c`, `r1`, `r2`.
    let r = unsafe { &*rb };
    // SAFETY: indices are in bounds per caller contract.
    match unsafe { cmp_val_ord(r, c as usize, r1 as usize, r2 as usize) } {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// # Safety
/// `rb` and `spec` must be valid; `perm` must hold at least `rb.n` writable `c_int`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_sort_perm(
    rb: *const SiftRowBuf,
    spec: *const SiftPartSpec,
    perm: *mut c_int,
) {
    if rb.is_null() || spec.is_null() || perm.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `rb` and `spec`.
    let (r, sp) = unsafe { (&*rb, &*spec) };
    if r.n <= 0 {
        return;
    }
    let n = r.n as usize;
    let nsort = sp.nsort.max(0) as usize;
    // SAFETY: `sp.sort_cols` holds `nsort` entries; `perm` holds `n` writable entries.
    let (cols, perm_out) = unsafe { (raw_slice(sp.sort_cols, nsort), raw_slice_mut(perm, n)) };
    let cmp_rows = |a: usize, b: usize| {
        // SAFETY: row indices are in `0..n`.
        unsafe { row_cmp_ord(r, cols, &sp.sort_flags, a, b) }
    };

    if let Some(&lead_u16) = cols.first() {
        let lead = usize::from(lead_u16);
        // SAFETY: `lead < r.ncols`; when INT, `isnull[lead]` and `i[lead]` hold `n` entries.
        let lead_int = unsafe {
            if *r.kinds.add(lead) == SIFT_CELL_INT {
                Some((
                    raw_slice(*r.isnull.add(lead), n),
                    raw_slice(*r.i.add(lead), n),
                ))
            } else {
                None
            }
        };
        if let Some((nu, iv)) = lead_int {
            build_int_keyed_perm(nu, iv, sp.sort_flags[0], cmp_rows, perm_out);
            return;
        }
    }

    build_generic_perm(cmp_rows, perm_out);
}

/// # Safety
/// `rb` and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_sort(rb: *mut SiftRowBuf, spec: *const SiftPartSpec) -> bool {
    if rb.is_null() || spec.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `rb` and `spec`.
    let (r, sp) = unsafe { (&*rb, &*spec) };
    if r.n <= 1 {
        return false;
    }
    let n = r.n as usize;
    let nsort = sp.nsort.max(0) as usize;
    // SAFETY: caller guarantees `sp.sort_cols` holds `nsort` entries.
    let cols = unsafe { raw_slice(sp.sort_cols, nsort) };
    if is_already_ordered(n, |a, b| {
        // SAFETY: `a` and `b` are in `0..n`.
        unsafe { row_cmp_ord(r, cols, &sp.sort_flags, a, b) }
    }) {
        return false;
    }
    let mut perm: Vec<c_int> = vec![0; n];
    // SAFETY: `rb`, `spec`, and `perm` are valid.
    unsafe {
        sift_rowbuf_sort_perm(rb, spec, perm.as_mut_ptr());
        sift_rowbuf_permute(rb, perm.as_ptr());
    }
    true
}
