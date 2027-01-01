use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::l0::rowbuf::buf_granule::{sift_r3_row_key, sift_r3_rowbuf_add, sift_r3_rowbuf_add_granule_ex};
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::f2::storage::l0::rowbuf::{CRowBuf, CRowVer, CRows};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::dict::CodeMap;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::CSiftColRemap;
pub unsafe extern "C" fn sift_rowbuf_new(spec: *const CSiftPartSpec) -> *mut CRowBuf {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |rb| {
            *rb = CRowBuf::create(&*spec, c"sift row buffer")?.as_ptr();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add(
    rb: *mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CSiftCell,
    elem: *const *const CSiftCell,
) {
    unsafe {
        pg_global::result(|| sift_r3_rowbuf_add(&mut *rb, tid, xmin, cmin, subxid, key, cells, elem));
    }
}
pub unsafe fn sift_rowbuf_copy_row(dst: &mut CRowBuf, src: &CRowBuf, r: c_int, xmin: u32, cmin: u32, subxid: u32) {
    unsafe {
        pg_global::result(|| dst.copy_row(src, r as usize, [xmin, cmin, subxid]));
    }
}
pub unsafe fn sift_row_key(spec: *const CSiftPartSpec, cells: *const CSiftCell, tid: u64, key: *mut u8) {
    unsafe {
        pg_global::call(|eb| sift_r3_row_key(spec, cells, tid, true, key, eb));
    }
}
pub unsafe fn sift_rowbuf_add_granule_mapped(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    vers: *const CRowVer,
    spec: *const CSiftPartSpec,
    code_maps: &[Option<CodeMap>],
    remap: *const CSiftColRemap,
    r0: c_int,
    r1: c_int,
) {
    unsafe {
        pg_global::result(|| sift_r3_rowbuf_add_granule_ex(rb, v, vers, spec, code_maps, remap, r0, r1, ptr::null()));
    }
}
pub unsafe fn sift_rowbuf_add_granule_cols(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    spec: *const CSiftPartSpec,
    remap: *const CSiftColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) {
    unsafe {
        pg_global::result(|| sift_r3_rowbuf_add_granule_ex(rb, v, ptr::null(), spec, &[], remap, r0, r1, want));
    }
}
pub unsafe fn sift_rowbuf_cluster_compact(
    rb: &mut CRowBuf,
    spec: *const CSiftPartSpec,
    tier: c_int,
    orig_kinds: *const c_int,
    cross_granule_out: *mut bool,
) -> bool {
    unsafe {
        pg_global::result_out(false, |m| {
            sift_r3_rowbuf_cluster_ex(rb, &*spec, tier, None, orig_kinds, true, cross_granule_out.as_mut(), m)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_rows(rb: *mut CRowBuf, cols: *mut CColIn, spec: *const CSiftPartSpec) -> CRows {
    unsafe {
        if rb.is_null() || spec.is_null() {
            return FromZeros::new_zeroed();
        }
        let spec = &*spec;
        let n = spec.ncols.max(0) as usize;
        let mut owned = vec![CColIn::default(); n];
        match crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(&*rb, &mut owned, spec) {
            Ok(mut rows) => {
                if !cols.is_null() && n > 0 {
                    copy_opt(owned.as_ptr().cast::<u8>(), cols.cast::<u8>(), n * size_of::<CColIn>());
                }
                rows.cols = cols.cast_const();
                rows
            }
            Err(_) => FromZeros::new_zeroed(),
        }
    }
}
