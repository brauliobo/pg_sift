use crate::f2::consts::SIFT_GRANULE_STRIDES;
#[cfg(feature = "host-pg")]
use crate::f2::storage::cube::core::{SiftScopeCubeAccC, SiftScopeNeedMaskC};
#[cfg(feature = "host-pg")]
use crate::host::sift_scope_key_cube_mask_stored;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::host::sift_scope_key_dayrange_cube_stored;
use core::ffi::c_char;
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_f2_wire::tstride::encode_tstride_section;
use sift_f2_wire::tstride::{TimeStride, build_tstrides, decode_tstride_section};

/// C-ABI mirror of `SiftTimeStride` (16 bytes).
pub use crate::abi::sift_types::CTimeStride as SiftTimeStrideC;
/// C-ABI mirror of `StringInfoData`.
pub use crate::host::StringInfoDataC;

#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeMetaOpaque {
    _private: [u8; 0],
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeL2RootOpaque {
    _private: [u8; 0],
}
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    fn sift_scope_meta_fit(m: *const SiftScopeMetaOpaque, a: *mut SiftScopeCubeAccC);
}

#[cfg(feature = "host-pg")]
unsafe fn fitted(m: *const SiftScopeMetaOpaque, ok: bool, out: *mut SiftScopeCubeAccC) -> bool {
    if ok {
        unsafe { sift_scope_meta_fit(m, out) };
    }
    ok
}

#[cfg(feature = "host-pg")]
pub unsafe fn sift_scope_key_cube_mask(
    m: *const SiftScopeMetaOpaque,
    r: *const SiftScopeL2RootOpaque,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        fitted(
            m,
            sift_scope_key_cube_mask_stored(m.cast(), r.cast(), month, need, out),
            out,
        )
    }
}

#[cfg(all(feature = "host-pg", feature = "testing"))]
pub unsafe fn sift_scope_key_dayrange_cube(
    m: *const SiftScopeMetaOpaque,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        fitted(
            m,
            sift_scope_key_dayrange_cube_stored(m.cast(), key_ord, lo_day, hi_day, out),
            out,
        )
    }
}

pub unsafe fn sift_tstride_build(
    time: &[i64],
    time_null: *const u8,
    nrows: u32,
    out: *mut SiftTimeStrideC,
) -> u32 {
    unsafe {
        if nrows == 0 || out.is_null() {
            return 0;
        }
        let nulls = if time_null.is_null() {
            None
        } else {
            Some(sift_pg_base::guard::opt_slice(time_null, nrows as usize))
        };
        let mut buf = [TimeStride::default(); SIFT_GRANULE_STRIDES];
        let ns = build_tstrides(&time[..nrows as usize], nulls, &mut buf);
        for (s, t) in buf.iter().enumerate().take(ns as usize) {
            ptr::write(
                out.add(s),
                SiftTimeStrideC {
                    time_min: t.time_min,
                    time_max: t.time_max,
                },
            );
        }
        ns
    }
}

#[cfg(feature = "host-pg")]
pub unsafe extern "C" fn sift_tstride_write(
    out: *mut StringInfoDataC,
    ngranules: u32,
    nstrides: *const u32,
    strides: *const *const SiftTimeStrideC,
) {
    unsafe {
        if out.is_null() {
            return;
        }
        let ng = ngranules as usize;
        let mut owned: Vec<Vec<TimeStride>> = Vec::with_capacity(ng);
        for g in 0..ng {
            let ns = *nstrides.add(g) as usize;
            if ns > 0 {
                let st_slice = sift_pg_base::guard::opt_slice(*strides.add(g), ns);
                owned.push(
                    st_slice
                        .iter()
                        .map(|s| TimeStride {
                            time_min: s.time_min,
                            time_max: s.time_max,
                        })
                        .collect(),
                );
            } else {
                owned.push(Vec::new());
            }
        }
        let refs: Vec<&[TimeStride]> = owned.iter().map(Vec::as_slice).collect();
        let sec = encode_tstride_section(&refs);
        crate::pg::externs::appendBinaryStringInfo(
            out.cast(),
            sec.as_ptr().cast(),
            sec.len() as i32,
        );
    }
}

pub unsafe extern "C" fn sift_tstride_read(
    p: *const c_char,
    len: u64,
    gidx: u32,
    out: *mut SiftTimeStrideC,
    n: *mut u32,
) -> bool {
    unsafe {
        if p.is_null() || out.is_null() || n.is_null() || len < 8 {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize);
        let mut tmp = [TimeStride::default(); SIFT_GRANULE_STRIDES];
        let Some(got) = decode_tstride_section(bytes, gidx, &mut tmp) else {
            return false;
        };
        let out_slice = sift_pg_base::guard::opt_slice_mut(out, got as usize);
        for (dst, src) in out_slice.iter_mut().zip(tmp.iter().take(got as usize)) {
            *dst = SiftTimeStrideC {
                time_min: src.time_min,
                time_max: src.time_max,
            };
        }
        *n = got;
        true
    }
}
