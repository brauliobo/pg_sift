//! C-ABI FFI cutover for `src/col/f2/agg/preagg_map.c` (`col/f2/agg/preagg_internal.h`):
//! - `sift_agg_preagg_bind_map`
//! - `sift_agg_preagg_fold_map`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bind_map_aggs, sift_f2e_pg_map_match_cell, sift_f2e_pg_pb_map_fold_view,
    sift_f2e_pg_pb_set_map_dim, sift_f2e_pg_preagg_merge_cells,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem::CSiftPreaggGranPrefix;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32,
};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use sift_abi::SiftErrBuf;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT,
};

use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_cell_passes;

#[inline]
const fn pag_cell_size(c: &CSiftPreaggCubeDesc) -> usize {
    let bins = if c.bin_meas != 0 { 24 } else { 0 };
    let enum_sz = if (c.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        48
    } else {
        0
    } + if (c.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        16
    } else {
        0
    };
    let fact = if (c.flags & SIFT_PCUBE_PER_FACT) != 0 {
        8 + (c.nmeasures as usize) * 48 + bins + enum_sz
    } else {
        0
    };
    let ndist = (c.ndistinct as usize) * if c.bin_meas != 0 { 6 } else { 1 };
    144 + (c.nmeasures as usize) * 48 + bins + fact + ndist * 8 + (c.nsketches as usize) * 8
}

unsafe fn map_key_matches(o: &CSiftF2GranOffer, leaf: c_int, parent: c_int) -> bool {
    if o.schema.is_null() {
        return false;
    }
    // SAFETY: `o.schema` is valid.
    let ncols = unsafe { (*o.schema).ncols };
    // SAFETY: `o.schema.cols` holds `ncols` entries.
    let cols = unsafe { (*o.schema).cols }.cast::<SiftColDef>();
    for c in 0..ncols.max(0) as usize {
        // SAFETY: `c < ncols`.
        let d = unsafe { &*cols.add(c) };
        if i32::from(d.parent) == parent {
            // SAFETY: `c < ncols` indexes `o.phys`.
            if unsafe { o.offer_leaf(c as c_int) } == leaf {
                if d.path.is_null() {
                    return false;
                }
                // SAFETY: `d.path` is NUL-terminated.
                let bytes = unsafe { core::ffi::CStr::from_ptr(d.path) }.to_bytes();
                return bytes.len() > 4 && bytes.ends_with(b"#key");
            }
        }
    }
    false
}

/// Binds a map element cube for row-level named-member aggregates (`sift_agg_preagg_bind_map`).
///
/// # Safety
/// `spec`, `agg_leaf`, `o`, `cd`, and `pb` must be valid pointers.
pub unsafe fn sift_agg_preagg_bind_map(
    spec: *const c_void,
    agg_leaf: *const c_int,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut c_void,
) -> bool {
    if spec.is_null() || agg_leaf.is_null() || o.is_null() || cd.is_null() || pb.is_null() {
        return false;
    }
    // SAFETY: `cd` and `o` are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    if (cdr.flags & SIFT_PCUBE_LIST) != 0 || cdr.ndims < 1 || cdr.ndims > 2 {
        return false;
    }
    let dim = (cdr.ndims - 1) as usize;
    if cdr.dim_kind[dim] != SIFT_PDIM_DICT32 {
        return false;
    }
    let mut parent = -1i32;
    // SAFETY: PG_TRY-guarded C helper validates aggregates and records member names.
    if !unsafe { sift_f2e_pg_bind_map_aggs(spec, agg_leaf, o, pb, &mut parent) } {
        return false;
    }
    if parent < 0 {
        return false;
    }
    // SAFETY: `or` is valid.
    if !unsafe { map_key_matches(or, c_int::from(cdr.dim_leaf[dim]), parent) } {
        return false;
    }
    // SAFETY: sets `pb->map_dim = dim`.
    unsafe { sift_f2e_pg_pb_set_map_dim(pb, dim as c_int) };
    true
}

/// Folds cells of a map element cube into row aggregates (`sift_agg_preagg_fold_map`).
///
/// # Safety
/// `pa`, `spec`, `pb`, `o`, and `gran` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_fold_map(
    pa: *mut c_void,
    spec: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    gran: *const CSiftPreaggGranPrefix,
) -> bool {
    if pa.is_null() || spec.is_null() || pb.is_null() || o.is_null() || gran.is_null() {
        return false;
    }
    let mut cd: *const CSiftPreaggCubeDesc = ptr::null();
    let mut dict_ptr: *const CSiftKeyDict = ptr::null();
    let mut dim = -1i32;
    let mut naggs = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe {
        sift_f2e_pg_pb_map_fold_view(pb, spec, &mut cd, &mut dict_ptr, &mut dim, &mut naggs);
    }
    if cd.is_null() || dict_ptr.is_null() || dim < 0 || naggs <= 0 {
        return false;
    }
    // SAFETY: `cd`, `dict_ptr`, `gran`, `o` are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `dict_ptr` is valid.
    let dict = unsafe { &(*dict_ptr).d };
    // SAFETY: `gran` is valid.
    let gr = unsafe { &*gran };
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    let na = naggs as usize;
    let cap = (gr.ncells as usize) + 1;

    // SAFETY: allocates cell-index and accumulator scratch buffers in `CurrentMemoryContext`.
    let cells = unsafe { host_alloc_in(ptr::null_mut(), cap * size_of::<c_int>(), 4, false) }
        .cast::<c_int>();
    // SAFETY: allocates zeroed accumulator buffer.
    let acc = unsafe { host_alloc_in(ptr::null_mut(), cap * na * size_of::<CAggAcc>(), 8, true) }
        .cast::<CAggAcc>();
    if cells.is_null() || acc.is_null() {
        return false;
    }

    let csize = pag_cell_size(cdr);
    let base = gr.cells.cast::<u8>();
    let mut ncells = 0usize;

    for i in 0..gr.ncells as usize {
        // SAFETY: cell `i` lies within `gr.cells`.
        let grp = unsafe { base.add(i * csize) }.cast::<CSiftPreaggGroupHdr>();
        // SAFETY: `grp` is valid.
        let grph = unsafe { &*grp };
        if grph.row_count == 0 {
            continue;
        }
        // SAFETY: checks cell predicates.
        if !unsafe { sift_agg_preagg_cell_passes(pb, cd, o, grp) } {
            continue;
        }
        let is_rows = ((grph.dim_null_mask >> (dim as u32)) & 1) != 0;
        // SAFETY: `ncells < cap`.
        let out = unsafe { acc.add(ncells * na) };
        if is_rows {
            if dim == 0 {
                return false;
            }
            // SAFETY: populates COUNT(*) accumulators.
            unsafe { crate::f2e_f2agg_ffi::map_counts(spec, grph.row_count, out) };
        } else {
            // SAFETY: `dict` is valid for `dict.n` entries.
            let Some((sptr, slen)) = (unsafe {
                crate::f2::agg::compat::f2e_f2agg_ffi::dict_lookup_str(
                    dict,
                    grph.keys[dim as usize],
                )
            }) else {
                return false;
            };
            // SAFETY: `sptr` holds `slen` readable bytes.
            let matched = unsafe {
                sift_f2e_pg_map_match_cell(
                    spec,
                    pb,
                    cd,
                    grp,
                    sptr,
                    slen,
                    out,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
            if !matched {
                continue;
            }
        }
        // SAFETY: `ncells < cap`.
        unsafe { *cells.add(ncells) = i as c_int };
        ncells += 1;
    }

    if dim == 0 {
        // SAFETY: non-throwing accessor.
        let nrows = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) };
        // SAFETY: `ncells < cap`.
        unsafe {
            crate::f2e_f2agg_ffi::map_counts(spec, u64::from(nrows), acc.add(ncells * na));
            *cells.add(ncells) = -1;
        }
        ncells += 1;
    }

    let _ = slice::from_raw_parts::<u8>;
    // SAFETY: PG_TRY-guarded C hook merges cells into `pa`.
    unsafe {
        sift_f2e_pg_preagg_merge_cells(
            pa,
            pb,
            gran,
            cells,
            ncells as c_int,
            acc,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    true
}
