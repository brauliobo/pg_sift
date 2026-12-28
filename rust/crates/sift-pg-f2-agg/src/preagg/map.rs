use crate::common::host_alloc_in;
pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_bind_map_aggs, sift_f2e_pg_map_match_cell, sift_f2e_pg_pb_map_fold_view,
    sift_f2e_pg_pb_set_map_dim, sift_f2e_pg_preagg_merge_cells,
};
use crate::preagg::core::pred::sift_agg_preagg_cell_passes;
use crate::preagg::elem::CSiftPreaggGranPrefix;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::source::totals::CAggAcc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PCUBE_LIST;
fn map_key_matches(o: &CSiftF2GranOffer, leaf: c_int, parent: c_int) -> bool {
    unsafe {
        if o.schema.is_null() {
            return false;
        }
        let (ncols, cols) = ((*o.schema).ncols, (*o.schema).cols);
        for (c, d) in sift_pg_base::guard::opt_slice(cols, ncols.max(0) as usize)
            .iter()
            .enumerate()
        {
            if i32::from(d.parent) == parent {
                if o.offer_leaf(c as i32) == leaf {
                    if d.path.is_null() {
                        return false;
                    }
                    let bytes = core::ffi::CStr::from_ptr(d.path).to_bytes();
                    return bytes.len() > 4 && bytes.ends_with(b"#key");
                }
            }
        }
        false
    }
}
pub unsafe fn sift_agg_preagg_bind_map(
    spec: *const sift_abi::handles::SiftAggSpec,
    agg_leaf: *const c_int,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut c_void,
) -> bool {
    unsafe {
        if spec.is_null() || agg_leaf.is_null() || o.is_null() || cd.is_null() || pb.is_null() {
            return false;
        }
        let (cdr, or) = (&*cd, &*o);
        if (cdr.flags & SIFT_PCUBE_LIST) != 0 || cdr.ndims < 1 || cdr.ndims > 2 {
            return false;
        }
        let dim = (cdr.ndims - 1) as usize;
        if cdr.dim_kind[dim] != SIFT_PDIM_DICT32 {
            return false;
        }
        let mut parent = -1i32;
        if !sift_f2e_pg_bind_map_aggs(spec.cast(), agg_leaf, o, pb, &mut parent) || parent < 0 {
            return false;
        }
        if !map_key_matches(or, c_int::from(cdr.dim_leaf[dim]), parent) {
            return false;
        }
        sift_f2e_pg_pb_set_map_dim(pb, dim as i32);
        true
    }
}
pub(crate) unsafe fn sift_agg_preagg_fold_map(
    pa: *mut c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
    pb: *const sift_abi::HostPreaggBlock,
    o: *const CSiftF2GranOffer,
    gran: *const CSiftPreaggGranPrefix,
) -> bool {
    unsafe {
        if pa.is_null() || spec.is_null() || pb.is_null() || o.is_null() || gran.is_null() {
            return false;
        }
        let mut cd = ptr::null();
        let mut dict_ptr = ptr::null();
        let mut dim = -1i32;
        let mut naggs = 0i32;
        sift_f2e_pg_pb_map_fold_view(
            pb,
            spec.cast(),
            &mut cd,
            &mut dict_ptr,
            &mut dim,
            &mut naggs,
        );
        if cd.is_null() || dict_ptr.is_null() || dim < 0 || naggs <= 0 {
            return false;
        }
        let cdr = &*cd;
        let dict = &(*dict_ptr).d;
        let (gr, or) = (&*gran, &*o);
        let na = naggs as usize;
        let cap = (gr.ncells as usize) + 1;
        let cells =
            host_alloc_in(ptr::null_mut(), cap * size_of::<c_int>(), 4, false).cast::<c_int>();
        let acc = host_alloc_in(ptr::null_mut(), cap * na * size_of::<CAggAcc>(), 8, true)
            .cast::<CAggAcc>();
        if cells.is_null() || acc.is_null() {
            return false;
        }
        let csize = cdr.cell_size();
        let base = gr.cells.cast::<u8>();
        let mut ncells = 0usize;
        for i in 0..gr.ncells as usize {
            let grp = base.add(i * csize).cast::<CSiftPreaggGroupHdr>();
            let grph = &*grp;
            if grph.row_count == 0 || !sift_agg_preagg_cell_passes(pb, cd, &*o, grp) {
                continue;
            }
            let is_rows = ((grph.dim_null_mask >> (dim as u32)) & 1) != 0;
            let out = acc.add(ncells * na);
            if is_rows {
                if dim == 0 {
                    return false;
                }
                crate::abi_readers::map_counts(spec.cast(), grph.row_count, out);
            } else {
                let Some((sptr, slen)) =
                    crate::common::dict_lookup_str(dict, grph.keys[dim as usize])
                else {
                    return false;
                };
                let matched = sift_f2e_pg_map_match_cell(
                    spec.cast(),
                    pb,
                    cd,
                    grp,
                    sptr,
                    slen,
                    out,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                );
                if !matched {
                    continue;
                }
            }
            *cells.add(ncells) = i as i32;
            ncells += 1;
        }
        if dim == 0 {
            let nrows = crate::abi_readers::gd_nrows(or.gd.cast());
            crate::abi_readers::map_counts(spec.cast(), u64::from(nrows), acc.add(ncells * na));
            *cells.add(ncells) = -1;
            ncells += 1;
        }
        let _ = slice::from_raw_parts::<u8>;
        sift_f2e_pg_preagg_merge_cells(
            pa,
            pb,
            gran,
            cells,
            ncells as i32,
            acc,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
        true
    }
}
