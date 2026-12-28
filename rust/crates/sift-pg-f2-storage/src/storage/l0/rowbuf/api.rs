use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::l0::rowbuf::buf_granule::{
    SiftR3RowbufAddArgs, SiftR3RowbufAddGranuleExArgs, sift_r3_row_key, sift_r3_rowbuf_add,
    sift_r3_rowbuf_add_granule_ex, sift_r3_rowbuf_copy_row, sift_r3_rowbuf_new_named,
};
use crate::f2::storage::l0::rowbuf::cluster_run::{
    SiftR3RowbufClusterExArgs, sift_r3_granule_key_range, sift_r3_rowbuf_cluster_ex,
};
use crate::f2::storage::l0::rowbuf::{
    CCell, CCodeMap, CColRemap, CGranuleKeyRange, CPartSpec, CRowBuf, CRowVer,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe fn sift_rowbuf_new_named(spec: *const CPartSpec, name: *const c_char) -> *mut CRowBuf {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |rb, eb| {
            sift_r3_rowbuf_new_named(spec, name, rb, eb)
        })
    }
}
pub unsafe extern "C" fn sift_rowbuf_new(spec: *const CPartSpec) -> *mut CRowBuf {
    unsafe { sift_rowbuf_new_named(spec, c"sift row buffer".as_ptr()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add(
    rb: *mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CCell,
    elem: *const *const CCell,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rowbuf_add(SiftR3RowbufAddArgs {
                rb,
                tid,
                xmin,
                cmin,
                subxid,
                key,
                cells,
                elem,
            })
        });
    }
}
pub unsafe fn sift_rowbuf_copy_row(
    dst: *mut CRowBuf,
    src: *const CRowBuf,
    r: c_int,
    xmin: u32,
    cmin: u32,
    subxid: u32,
) {
    unsafe {
        pg_global::result(|| sift_r3_rowbuf_copy_row(dst, src, r, xmin, cmin, subxid));
    }
}
pub unsafe fn sift_row_key(spec: *const CPartSpec, cells: *const CCell, tid: u64, key: *mut u8) {
    unsafe {
        pg_global::call(|eb| sift_r3_row_key(spec, cells, tid, true, key, eb));
    }
}
/// Caller upholds C-ABI invariants for `sift_row_key_prefix`.
pub unsafe fn sift_row_key_prefix(spec: *const CPartSpec, cells: *const CCell, key: *mut u8) {
    unsafe {
        pg_global::call(|eb| sift_r3_row_key(spec, cells, 0, false, key, eb));
    }
}
pub unsafe fn sift_rowbuf_add_granule(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    vers: *const CRowVer,
    spec: *const CPartSpec,
    code_map: *const CCodeMap,
) {
    unsafe {
        let nrows = i32::from((*(*v).hdr).nrows);
        pg_global::result(|| {
            sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                rb,
                v,
                vers,
                spec,
                code_map,
                remap: ptr::null(),
                r0: 0,
                r1: nrows,
                want: ptr::null(),
            })
        });
    }
}
#[derive(Debug)]
pub struct SiftRowbufAddGranuleMappedArgs {
    pub rb: *mut CRowBuf,
    pub v: *const CGranuleView,
    pub vers: *const CRowVer,
    pub spec: *const CPartSpec,
    pub code_map: *const CCodeMap,
    pub remap: *const CColRemap,
    pub r0: c_int,
    pub r1: c_int,
}
pub unsafe fn sift_rowbuf_add_granule_mapped(
    SiftRowbufAddGranuleMappedArgs {
        rb,
        v,
        vers,
        spec,
        code_map,
        remap,
        r0,
        r1,
    }: SiftRowbufAddGranuleMappedArgs,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                rb,
                v,
                vers,
                spec,
                code_map,
                remap,
                r0,
                r1,
                want: ptr::null(),
            })
        });
    }
}
pub unsafe fn sift_rowbuf_add_granule_rows(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    spec: *const CPartSpec,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                rb,
                v,
                vers: ptr::null(),
                spec,
                code_map: ptr::null(),
                remap: ptr::null(),
                r0,
                r1,
                want,
            })
        });
    }
}
pub unsafe fn sift_rowbuf_add_granule_cols(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    spec: *const CPartSpec,
    remap: *const CColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) {
    unsafe {
        pg_global::result(|| {
            sift_r3_rowbuf_add_granule_ex(SiftR3RowbufAddGranuleExArgs {
                rb,
                v,
                vers: ptr::null(),
                spec,
                code_map: ptr::null(),
                remap,
                r0,
                r1,
                want,
            })
        });
    }
}
pub unsafe fn sift_rowbuf_cluster_compact(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    orig_kinds: *const c_int,
    cross_granule_out: *mut bool,
) -> bool {
    unsafe {
        pg_global::result_out(false, |m| {
            sift_r3_rowbuf_cluster_ex(SiftR3RowbufClusterExArgs {
                rb,
                spec,
                tier,
                gate: ptr::null_mut(),
                orig_kinds,
                allow_morton: true,
                cross_out: cross_granule_out,
                moved_out: m,
            })
        })
    }
}
pub unsafe fn sift_granule_key_range(
    spec: *const CPartSpec,
    v: *const CGranuleView,
    out: *mut CGranuleKeyRange,
) {
    unsafe { pg_global::result(|| sift_r3_granule_key_range(&*spec, &*v, &mut *out)) };
}
