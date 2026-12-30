use crate::f2::preagg::common::host_alloc_array;
use crate::shared::{SiftProjColumn, SiftProjColumns, SiftProjSpec};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
const SPR_KEY: u8 = 0;
const SPR_INCLUDE: u8 = 1;
const STORE_OFF_HINTS: usize = 216;
const STORE_OFF_SCALES: usize = 224;
const PARTSPEC_OFF_NCOLS: usize = 0;
const PARTSPEC_OFF_KINDS: usize = 8;
const PARTSPEC_OFF_NSORT: usize = 16;
const PARTSPEC_OFF_SORT_COLS: usize = 24;
const PARTSPEC_OFF_SORT_FLAGS: usize = 32;
const PARTSPEC_OFF_HINTS: usize = 56;
const PARTSPEC_OFF_SCALES: usize = 64;
const PROJ_PARTSPEC_SIZE: usize = 2536;
const PROJ_PARTSPEC_OFF_NLAY: usize = 176;
const PROJ_PARTSPEC_OFF_LAY: usize = 180;
const PROJ_PARTSPEC_OFF_KINDS: usize = 1740;
const PROJ_PARTSPEC_OFF_HINTS: usize = 2260;
const PROJ_PARTSPEC_OFF_SCALES: usize = 2390;
const PROJ_PARTSPEC_OFF_SORT: usize = 2520;
/// C-ABI mirror of `SiftProjLayoutCol` in `src/col/f2/proj/proj.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}
const _: () = assert!(size_of::<SiftProjLayoutCol>() == 12);
fn sort_keeps(s: &SiftProjSpec, cols: &[SiftProjColumn], c: usize) -> bool {
    let mut keep = cols[c].usable && s.all_columns;
    for i in 0..(s.nkeys.max(0) as usize) {
        if i32::from(s.key[i].leaf) == c as i32 {
            keep = false;
        }
    }
    for i in 0..(s.ninclude.max(0) as usize) {
        if i32::from(s.include[i]) == c as i32 {
            keep = true;
        }
    }
    keep
}
pub unsafe fn sift_proj_layout_width(
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
) -> c_int {
    unsafe {
        let (spec, cdesc) = (&*s, &*cols);
        let cslice = if cdesc.n <= 0 || cdesc.col.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(cdesc.col, cdesc.n.max(0) as usize)
        };
        let mut n = spec.nkeys;
        for c in 0..cslice.len() {
            if sort_keeps(spec, cslice, c) {
                n += 1;
            }
        }
        n
    }
}
pub(crate) unsafe fn sift_proj_layout(
    spec: &SiftProjSpec,
    cdesc: &SiftProjColumns,
    out: *mut SiftProjLayoutCol,
) -> c_int {
    unsafe {
        let cslice = if cdesc.n <= 0 || cdesc.col.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(cdesc.col, cdesc.n.max(0) as usize)
        };
        let mut n = 0usize;
        for i in 0..(spec.nkeys.max(0) as usize) {
            let leaf = spec.key[i].leaf;
            *out.add(n) = SiftProjLayoutCol {
                role: SPR_KEY,
                kind: cslice[leaf as usize].kind,
                leaf,
            };
            n += 1;
        }
        for c in 0..cslice.len() {
            if sort_keeps(spec, cslice, c) {
                *out.add(n) = SiftProjLayoutCol {
                    role: SPR_INCLUDE,
                    kind: cslice[c].kind,
                    leaf: c as i16,
                };
                n += 1;
            }
        }
        n as i32
    }
}
pub unsafe extern "C" fn sift_proj_part_spec(
    store: *const sift_abi::handles::SiftF2Store,
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
    out: *mut sift_abi::handles::SiftProjPartSpec,
) {
    unsafe {
        let base = out.cast::<u8>();
        sift_pg_base::guard::opt_slice_mut(base, PROJ_PARTSPEC_SIZE).fill(0);
        let lay_ptr = base.add(PROJ_PARTSPEC_OFF_LAY).cast::<SiftProjLayoutCol>();
        let nlay = sift_proj_layout(&*s, &*cols, lay_ptr);
        base.add(PROJ_PARTSPEC_OFF_NLAY).cast::<c_int>().write(nlay);
        let (store_hints, store_scales) = (
            store.byte_add(STORE_OFF_HINTS).cast::<*const u8>().read(),
            store.byte_add(STORE_OFF_SCALES).cast::<*const u8>().read(),
        );
        let (kinds_ptr, hints_ptr, scales_ptr, sort_ptr) = (
            base.add(PROJ_PARTSPEC_OFF_KINDS).cast::<u32>(),
            base.add(PROJ_PARTSPEC_OFF_HINTS),
            base.add(PROJ_PARTSPEC_OFF_SCALES),
            base.add(PROJ_PARTSPEC_OFF_SORT).cast::<u16>(),
        );
        for (i, &lc) in sift_pg_base::guard::opt_slice(lay_ptr, nlay.max(0) as usize)
            .iter()
            .enumerate()
        {
            let leaf = lc.leaf as usize;
            *kinds_ptr.add(i) = lc.kind;
            *hints_ptr.add(i) = *store_hints.add(leaf);
            *scales_ptr.add(i) = *store_scales.add(leaf);
        }
        let spec = &*s;
        base.add(PARTSPEC_OFF_NCOLS).cast::<c_int>().write(nlay);
        base.add(PARTSPEC_OFF_KINDS)
            .cast::<*mut u32>()
            .write(kinds_ptr);
        base.add(PARTSPEC_OFF_HINTS)
            .cast::<*mut u8>()
            .write(hints_ptr);
        base.add(PARTSPEC_OFF_SCALES)
            .cast::<*mut u8>()
            .write(scales_ptr);
        base.add(PARTSPEC_OFF_NSORT)
            .cast::<c_int>()
            .write(spec.nkeys);
        base.add(PARTSPEC_OFF_SORT_COLS)
            .cast::<*mut u16>()
            .write(sort_ptr);
        let flags_arr = base.add(PARTSPEC_OFF_SORT_FLAGS);
        let sort_ptr_s = sift_pg_base::guard::opt_slice_mut(sort_ptr, spec.nkeys.max(0) as usize);
        let flags_arr_s = sift_pg_base::guard::opt_slice_mut(flags_arr, spec.nkeys.max(0) as usize);
        for i in 0..(spec.nkeys.max(0) as usize) {
            sort_ptr_s[i] = i as u16;
            let mut f = 0u8;
            if spec.key[i].desc {
                f |= SIFT_KEY_DESC as u8;
            }
            if spec.key[i].nulls_first {
                f |= SIFT_KEY_NULLS_FIRST as u8;
            }
            flags_arr_s[i] = f;
        }
    }
}
use crate::host::{sift_proj_host_fill_col, sift_proj_host_store_ncols};
pub use sift_pg_f2_storage::host::{SiftProjColumnC, SiftProjColumnsC};
pub unsafe extern "C" fn sift_proj_columns_of_store(
    rel: *mut sift_abi::HostRel,
    store: *const sift_abi::handles::SiftF2Store,
) -> SiftProjColumnsC {
    unsafe {
        let ncols = sift_proj_host_store_ncols(store.cast());
        let alloc_n = ncols.max(1) as usize;
        let cols = host_alloc_array::<SiftProjColumnC>(alloc_n, true);
        for l in 0..ncols {
            sift_proj_host_fill_col(rel, store.cast(), l, cols.add(l as usize));
        }
        SiftProjColumnsC {
            n: ncols,
            _pad0: 0,
            col: cols,
        }
    }
}
