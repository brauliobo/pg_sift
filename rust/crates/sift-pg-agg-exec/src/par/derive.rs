//! Live C-ABI exports for `src/agg/par/ffi.h`, replacing `src/agg/par/derive.c` (185 LOC).
//!
//! Thin FFI boundary delegating integer/timestamp derivation loops and varlena decoding
//! to `#![forbid(unsafe_code)]` `sift_agg_exec::par::derive` and `sift_agg_exec::win::carry`.

use crate::vexpr::expr_str::{sift_vx_url_host, sift_vx_utf8_len};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::agg::SIFT_STR_NULL;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;

use sift_agg_exec::par::derive::{
    extract_active_ts, fill_active_int_extract, fill_active_int_plain, for_each_active_bit,
    gather_active_i64,
};
use sift_agg_exec::win::carry::pg_varlena_header;

use crate::abi::vec::CSiftGranuleDict;

use crate::abi::agg::{CSiftAggDerive, SIFT_AGG_MAX_CASE};

use crate::consts::SVD_STRLEN;
pub use crate::consts::SVD_URL_HOST;

/// C-ABI mirror of `ParSrc` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParSrc {
    pub d: *const CSiftAggDerive,
    pub at: i32,
    pub cond: [i32; SIFT_AGG_MAX_CASE],
    pub _pad0: u32,
}

pub use ParColView as CColView;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ParColView {
    pub _pad0: [u8; 8],
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const u8,
    pub slen: *const u32,
    pub isnull: *const u8,
    pub tag: *const u8,
    pub _pad2: [u8; 24],
    pub dcode: *const u32,
    pub dict: *const CSiftGranuleDict,
}

/// C-ABI mirror of `ParLoad` (`src/agg/par/run_int.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParLoad {
    pub n: u32,
    pub nact: u32,
    pub table: bool,
    pub _pad0: [u8; 7],
    pub active: *mut u64,
    pub cv: *mut CColView,
}

#[inline]
unsafe fn vx_strlen(d: &CSiftAggDerive, p: *const u8, len: u32) -> u32 {
    if d.utf8 {
        // SAFETY: `p` covers `len` bytes.
        unsafe { sift_vx_utf8_len(p, len) }
    } else {
        len
    }
}

/// C-ABI mirror of `SiftStrRef` (`src/agg/par/group.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrRef {
    pub p: *const u8,
    pub len: u32,
}

#[inline]
pub unsafe fn par_str_at(ld: &CParLoad, cv: &CColView, r: usize) -> CSiftStrRef {
    // SAFETY: reads dict entry or string pointer and unwraps inline varlena when tagged.
    unsafe {
        let (p, len) = if !cv.dcode.is_null() {
            let dict = &*cv.dict;
            let code = *cv.dcode.add(r) as usize;
            let off0 = *dict.off.add(code) as usize;
            let off1 = *dict.off.add(code + 1) as usize;
            (dict.bytes.cast::<u8>().add(off0), (off1 - off0) as u32)
        } else {
            (*cv.s.add(r), *cv.slen.add(r))
        };
        if ld.table && !cv.tag.is_null() && *cv.tag.add(r) == SIFT_COLTAG_WIDE_BLOB {
            let b0 = *p;
            let (hdr_len, total) = if (b0 & 1) != 0 {
                pg_varlena_header([b0, 0, 0, 0])
            } else {
                pg_varlena_header(*(p.cast::<[u8; 4]>()))
            };
            return CSiftStrRef {
                p: p.add(hdr_len),
                len: total.saturating_sub(hdr_len) as u32,
            };
        }
        CSiftStrRef { p, len }
    }
}

/// Computes derived integer values for active rows (`par_src_ints`).
///
/// # Safety
/// `s_raw`, `ld_raw`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_src_ints(
    s_raw: *const c_void,
    ld_raw: *const c_void,
    xor_mask: u64,
    out: *mut u64,
) -> bool {
    // SAFETY: `s_raw`, `ld_raw`, `ld.active`, `ld.cv[s.at]`, and `out[..nact]` are valid.
    let (s, ld, cv, active, out_s) = unsafe {
        let s = &*s_raw.cast::<CParSrc>();
        let ld = &*ld_raw.cast::<CParLoad>();
        let cv = &*ld.cv.add(s.at as usize);
        let words = (ld.n as usize).div_ceil(64);
        let active = slice::from_raw_parts(ld.active, words);
        let out_s = slice::from_raw_parts_mut(out, ld.nact as usize);
        (s, ld, cv, active, out_s)
    };
    let n = ld.n as usize;
    if s.d.is_null() {
        // SAFETY: `cv.i` covers `n` elements.
        let src = unsafe { slice::from_raw_parts(cv.i, n) };
        gather_active_i64(active, src, xor_mask, out_s);
        return true;
    }
    // SAFETY: `s.d` is non-null and valid.
    let d = unsafe { &*s.d };
    if d.kind == SVD_STRLEN {
        for_each_active_bit(active, |i, r| {
            // SAFETY: reads string view at `r` and computes `vx_strlen`.
            out_s[i] = unsafe {
                let v = par_str_at(ld, cv, r);
                u64::from(vx_strlen(d, v.p, v.len)) ^ xor_mask
            };
        });
        return true;
    }
    // SAFETY: `cv.i` covers `n` elements.
    let src = unsafe { slice::from_raw_parts(cv.i, n) };
    extract_active_ts(active, src, d.aux, xor_mask, out_s)
}

#[inline]
unsafe fn case_holds(
    s: &CParSrc,
    d: &CSiftAggDerive,
    ld: &CParLoad,
    r: usize,
    check_null: bool,
) -> bool {
    let ncond = d.ncond as usize;
    // SAFETY: `ld.cv` covers `s.cond[0..ncond]` and each column covers `r`.
    unsafe {
        for i in 0..ncond {
            let ccv = &*ld.cv.add(s.cond[i] as usize);
            if (check_null && *ccv.isnull.add(r) != 0) || *ccv.i.add(r) != d.cval[i] {
                return false;
            }
        }
    }
    true
}

unsafe fn fill_strs_impl(s: &CParSrc, ld: &CParLoad, out: *mut CSiftStrRef, null_aware: bool) {
    let n = ld.n as usize;
    let words = n.div_ceil(64);
    // SAFETY: `ld.cv[s.at]`, `ld.active[..words]`, `cv.isnull`, and `out[..ld.nact]` are valid.
    let (cv, active, isnull_s, out_s) = unsafe {
        let cv = &*ld.cv.add(s.at as usize);
        let active = slice::from_raw_parts(ld.active, words);
        let isnull_s = if null_aware && !cv.isnull.is_null() {
            slice::from_raw_parts(cv.isnull, n)
        } else {
            &[]
        };
        let out_s = slice::from_raw_parts_mut(out, ld.nact as usize);
        (cv, active, isnull_s, out_s)
    };
    let nullref = CSiftStrRef {
        p: ptr::null(),
        len: SIFT_STR_NULL,
    };

    if s.d.is_null() {
        for_each_active_bit(active, |i, r| {
            out_s[i] = if null_aware && isnull_s[r] != 0 {
                nullref
            } else {
                // SAFETY: reads string at `r`.
                unsafe { par_str_at(ld, cv, r) }
            };
        });
        return;
    }

    // SAFETY: `s.d` is non-null and valid.
    let d = unsafe { &*s.d };
    if d.kind == SVD_URL_HOST {
        for_each_active_bit(active, |i, r| {
            if null_aware && isnull_s[r] != 0 {
                out_s[i] = nullref;
            } else {
                // SAFETY: extracts host into `out_s[i]`.
                unsafe {
                    let v = par_str_at(ld, cv, r);
                    let _ = sift_vx_url_host(v.p, v.len, &mut out_s[i].p, &mut out_s[i].len);
                }
            }
        });
        return;
    }

    let other = CSiftStrRef {
        p: d.else_bytes.as_ptr(),
        len: d.else_len as u32,
    };
    for_each_active_bit(active, |i, r| {
        // SAFETY: evaluates CASE condition and reads string on match.
        let holds = unsafe { case_holds(s, d, ld, r, null_aware) };
        out_s[i] = if holds {
            if null_aware && isnull_s[r] != 0 {
                nullref
            } else {
                // SAFETY: reads string at `r`.
                unsafe { par_str_at(ld, cv, r) }
            }
        } else {
            other
        };
    });
}

/// Computes derived strings for active non-NULL rows (`par_src_strs`).
///
/// # Safety
/// `s_raw`, `ld_raw`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn par_src_strs(
    s_raw: *const c_void,
    ld_raw: *const c_void,
    out: *mut CSiftStrRef,
) {
    // SAFETY: caller guarantees `s_raw` and `ld_raw` point to valid structs.
    unsafe {
        fill_strs_impl(
            &*s_raw.cast::<CParSrc>(),
            &*ld_raw.cast::<CParLoad>(),
            out,
            false,
        );
    }
}

/// NULL-aware derived string fill (`par_fill_str_src`).
///
/// # Safety
/// `s_raw`, `ld_raw`, and `out` must be valid pointers.
pub unsafe extern "C" fn par_fill_str_src(
    s_raw: *const c_void,
    ld_raw: *const c_void,
    out: *mut CSiftStrRef,
) {
    // SAFETY: caller guarantees `s_raw` and `ld_raw` point to valid structs.
    unsafe {
        fill_strs_impl(
            &*s_raw.cast::<CParSrc>(),
            &*ld_raw.cast::<CParLoad>(),
            out,
            true,
        );
    }
}

/// NULL-aware derived integer fill (`par_fill_int_src`).
///
/// # Safety
/// All non-null pointers must cover active rows.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn par_fill_int_src(
    s_raw: *const c_void,
    ld_raw: *const c_void,
    xor_mask: u64,
    out: *mut u64,
    knulls: *mut u64,
    kbit: c_int,
    nonnull_cnt: *mut u64,
    saw_null: *mut bool,
) -> bool {
    // SAFETY: caller guarantees valid `s_raw`, `ld_raw`, and output arrays covering `nact`.
    let (s, ld, cv, active, isnull_s, out_s, mut kn_s, mut nc_s) = unsafe {
        let s = &*s_raw.cast::<CParSrc>();
        let ld = &*ld_raw.cast::<CParLoad>();
        let cv = &*ld.cv.add(s.at as usize);
        let n = ld.n as usize;
        let nact = ld.nact as usize;
        let active = slice::from_raw_parts(ld.active, n.div_ceil(64));
        let isnull_s = slice::from_raw_parts(cv.isnull, n);
        let out_s = slice::from_raw_parts_mut(out, nact);
        let kn_s = (!knulls.is_null()).then(|| slice::from_raw_parts_mut(knulls, nact));
        let nc_s = (!nonnull_cnt.is_null()).then(|| slice::from_raw_parts_mut(nonnull_cnt, nact));
        (s, ld, cv, active, isnull_s, out_s, kn_s, nc_s)
    };
    let n = ld.n as usize;
    let (all_ok, had_null) = if s.d.is_null() {
        // SAFETY: `cv.i` covers `n` elements.
        let src = unsafe { slice::from_raw_parts(cv.i, n) };
        (
            true,
            fill_active_int_plain(
                active,
                src,
                isnull_s,
                xor_mask,
                out_s,
                kn_s,
                kbit as u32,
                nc_s,
            ),
        )
    } else {
        // SAFETY: `s.d` is non-null and valid.
        let d = unsafe { &*s.d };
        if d.kind == SVD_STRLEN {
            let mut had_n = false;
            for_each_active_bit(active, |i, r| {
                if isnull_s[r] != 0 {
                    had_n = true;
                    if let Some(ref mut kn) = kn_s {
                        out_s[i] = u64::MAX;
                        kn[i] |= 1u64 << (kbit as u32);
                    } else {
                        out_s[i] = 0;
                    }
                    if let Some(ref mut nc) = nc_s {
                        nc[i] = 0;
                    }
                    return;
                }
                // SAFETY: reads string view at `r` and computes `vx_strlen`.
                out_s[i] = unsafe {
                    let v = par_str_at(ld, cv, r);
                    u64::from(vx_strlen(d, v.p, v.len)) ^ xor_mask
                };
                if let Some(ref mut nc) = nc_s {
                    nc[i] = 1;
                }
            });
            (true, had_n)
        } else {
            // SAFETY: `cv.i` covers `n` elements.
            let src = unsafe { slice::from_raw_parts(cv.i, n) };
            fill_active_int_extract(
                active,
                src,
                isnull_s,
                d.aux,
                xor_mask,
                out_s,
                kn_s,
                kbit as u32,
                nc_s,
            )
        }
    };
    if had_null && !saw_null.is_null() {
        // SAFETY: `saw_null` is writable.
        unsafe { *saw_null = true };
    }
    all_ok
}

const _: () = {
    assert!(size_of::<CParSrc>() == 32);
    assert!(offset_of!(CParSrc, d) == 0);
    assert!(offset_of!(CParSrc, at) == 8);
    assert!(offset_of!(CParSrc, cond) == 12);

    assert!(size_of::<CColView>() == 96);
    assert!(offset_of!(CColView, i) == 8);
    assert!(offset_of!(CColView, s) == 24);
    assert!(offset_of!(CColView, slen) == 32);
    assert!(offset_of!(CColView, isnull) == 40);
    assert!(offset_of!(CColView, tag) == 48);
    assert!(offset_of!(CColView, dcode) == 80);
    assert!(offset_of!(CColView, dict) == 88);

    assert!(size_of::<CParLoad>() == 32);
    assert!(offset_of!(CParLoad, n) == 0);
    assert!(offset_of!(CParLoad, nact) == 4);
    assert!(offset_of!(CParLoad, table) == 8);
    assert!(offset_of!(CParLoad, active) == 16);
    assert!(offset_of!(CParLoad, cv) == 24);
};
