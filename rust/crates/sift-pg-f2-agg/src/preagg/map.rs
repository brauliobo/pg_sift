pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_bind_map_aggs, sift_f2e_pg_map_match_cell, sift_f2e_pg_pb_map_fold_view, sift_f2e_pg_pb_set_map_dim,
    sift_f2e_pg_preagg_merge_cells,
};
use crate::preagg::core::pred::sift_agg_preagg_cell_passes;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::format::SIFT_PCUBE_LIST;
use sift_host::SiftError;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
fn map_key_matches(o: &GranuleOffer<'_>, leaf: c_int, parent: c_int) -> bool {
    unsafe {
        if o.schema().is_none() {
            return false;
        }
        for (c, d) in o.columns().iter().enumerate() {
            if i32::from(d.parent) == parent {
                if o.leaf(c as i32) == leaf {
                    let bytes = d.path_bytes();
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
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: *mut c_void,
) -> bool {
    unsafe {
        if spec.is_null() || agg_leaf.is_null() || pb.is_null() {
            return false;
        }
        let or = o;
        if (cd.flags & SIFT_PCUBE_LIST) != 0 || cd.ndims < 1 || cd.ndims > 2 {
            return false;
        }
        let dim = (cd.ndims - 1) as usize;
        if cd.dim_kind[dim] != SIFT_PDIM_DICT32 {
            return false;
        }
        let mut parent = -1i32;
        if !sift_f2e_pg_bind_map_aggs(spec.cast(), agg_leaf, o, pb, &mut parent) || parent < 0 {
            return false;
        }
        if !map_key_matches(or, c_int::from(cd.dim_leaf[dim]), parent) {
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
    o: &GranuleOffer<'_>,
    gran: *const CPreaggGran,
) -> Result<bool, SiftError> {
    unsafe {
        if pa.is_null() || spec.is_null() || pb.is_null() || gran.is_null() {
            return Ok(false);
        }
        let mut cd = ptr::null();
        let mut dict_ptr = ptr::null();
        let mut dim = -1i32;
        let mut naggs = 0i32;
        sift_f2e_pg_pb_map_fold_view(pb, spec.cast(), &mut cd, &mut dict_ptr, &mut dim, &mut naggs);
        if cd.is_null() || dict_ptr.is_null() || dim < 0 || naggs <= 0 {
            return Ok(false);
        }
        let cdr = &*cd;
        let dict = &(*dict_ptr).d;
        let (gr, or) = (&*gran, o);
        let plan = &*spec.cast::<sift_pg_base::abi::agg_types::CSiftAggSpec>();
        let na = plan.calls.len();
        let cap = (gr.ncells as usize) + 1;
        let cells = alloc_typed::<c_int>(cap, false)?;
        let acc = alloc_typed::<Acc>(cap * na, true)?;

        let csize = cdr.cell_size();
        let base = gr.cells.cast::<u8>();
        let mut ncells = 0usize;
        for i in 0..gr.ncells as usize {
            let grp = base.add(i * csize).cast::<CSiftPreaggGroupHdr>();
            let grph = &*grp;
            if grph.row_count == 0 || !sift_agg_preagg_cell_passes(&*pb, cdr, o, grp)? {
                continue;
            }
            let is_rows = ((grph.dim_null_mask >> (dim as u32)) & 1) != 0;
            let out = acc.add(ncells * na);
            if is_rows {
                if dim == 0 {
                    return Ok(false);
                }
                crate::abi_readers::map_counts(plan, grph.row_count, sift_pg_base::guard::opt_slice_mut(out, na));
            } else {
                let Some((sptr, slen)) = crate::common::dict_lookup_str(dict, grph.keys[dim as usize]) else {
                    return Ok(false);
                };
                let matched = sift_f2e_pg_map_match_cell(spec.cast(), pb, cd, grp, sptr, slen, out)?;
                if !matched {
                    continue;
                }
            }
            *cells.add(ncells) = i as i32;
            ncells += 1;
        }
        if dim == 0 {
            let nrows = or.granule_rows();
            crate::abi_readers::map_counts(
                plan,
                u64::from(nrows),
                sift_pg_base::guard::opt_slice_mut(acc.add(ncells * na), na),
            );
            *cells.add(ncells) = -1;
            ncells += 1;
        }
        sift_f2e_pg_preagg_merge_cells(pa, pb, gran, cells, ncells as i32, acc)?;
        Ok(true)
    }
}
