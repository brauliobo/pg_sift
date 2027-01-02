use super::*;
use crate::preagg::cells::CellFold;
use crate::preagg::core::abi::CPartBind;
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DICT32, SIFT_TS_END_VALID, SIFT_TS_MIN_VALID,
    pag_floor_div,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostPreaggBlock;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_agg_exec::{SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use sift_vec::{VEC_LEN, VEC_WORDS};
impl CPartBind {
    fn filter_cube(&self) -> &CSiftPreaggCubeDesc {
        unsafe { &(*self.pp).cube[self.cube as usize] }
    }
}
pub fn sift_agg_preagg_fcols_reset(fr: &mut SiftPreaggFcols, pb: &HostPreaggBlock) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pb = &*pb.as_ptr().cast::<CPartBind>();
        sift_pg_base::guard::opt_slice_mut(fr.valid, (fr.nfcols as usize) * VEC_WORDS).fill(0);
        let (cd, fcol_dim) = (pb.filter_cube(), pb.fcol_dim);
        for (c, &d) in sift_pg_base::guard::opt_slice(fcol_dim, fr.nfcols as usize).iter().enumerate() {
            if d == -1 {
                continue;
            }
            let fc = &(*fr.spec.cast::<CSiftAggSpec>()).fcol[c as usize];
            let vtype = if d == -2 {
                if agg_class_of_oid(fc.typid) == SAGG_C_TEXT { SVEC_STRVIEW } else { SVEC_I64 }
            } else if cd.dim_kind[d as usize] == SIFT_PDIM_DICT32 {
                SVEC_STRVIEW
            } else if cd.dim_kind[d as usize] == SIFT_PDIM_IMAGE32 {
                if fc.typid == UUIDOID { SVEC_UUID } else { SVEC_STRVIEW }
            } else {
                SVEC_I64
            };
            let vp = fr.vec.add(c);
            *vp = crate::common::make_sift_vec(
                (*vp).data_mut_ptr().cast(),
                fr.valid.add(c * VEC_WORDS),
                0,
                false,
                true,
                vtype,
                ptr::null(),
            )?;
        }
    }
    Ok(())
}
pub fn sift_agg_preagg_fcols_put(
    fr: &mut SiftPreaggFcols,
    pb: &HostPreaggBlock,
    gr: &CSiftPreaggGroupHdr,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let pb = &*pb.as_ptr().cast::<CPartBind>();
        let cd = pb.filter_cube();
        let (fcol_dim, dict, ru) = (pb.fcol_dim, pb.dict.as_ptr(), r as usize);
        for (c, &d) in sift_pg_base::guard::opt_slice(fcol_dim, fr.nfcols as usize).iter().enumerate() {
            if d < 0 || ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                continue;
            }
            {
                let vp = fr.vec.add(c);
                *(*vp).valid_mut_ptr().add(ru >> 6) |= 1u64 << (ru & 63);
                let du = d as usize;
                if (*vp).ty() == SVEC_UUID {
                    let gd = &(*dict.add(du)).d;
                    let code = dict_code(gr.keys[du], gd)?;
                    let off = *gd.off.add(code as usize) as usize;
                    let src = gd.bytes.add(off).cast::<u8>();
                    let bytes = sift_pg_base::guard::opt_slice(src, 16);
                    let hi = u64::from_be_bytes([
                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                    ]);
                    let lo = u64::from_be_bytes([
                        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
                    ]);
                    *(*vp).data_mut_ptr().cast::<[u64; 2]>().add(ru) = [hi, lo];
                } else if cd.dim_kind[du] == SIFT_PDIM_DATE_DAY {
                    let key = gr.keys[du];
                    let day = if !(SIFT_TS_MIN_VALID..SIFT_TS_END_VALID).contains(&key) {
                        if key < 0 { i64::from(i32::MIN) } else { i64::from(i32::MAX) }
                    } else {
                        pag_floor_div(key, SIFT_DATEBIN_DAY)
                    };
                    *(*vp).data_mut_ptr().cast::<i64>().add(ru) = day;
                } else {
                    sift_agg_preagg_dict_str_vec(&*vp, dict.add(du).as_ref(), gr.keys[du], ru as u32)?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_agg_preagg_fcols_gather_star<'a>(
    fr: &mut SiftPreaggFcols,
    pb: &HostPreaggBlock,
    dim: impl Fn(usize) -> &'a sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    dim_rows: &[[u32; VEC_LEN]],
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        let fcol_dim = (*pb.as_ptr().cast::<CPartBind>()).fcol_dim;
        for c in 0..(fr.nfcols as usize) {
            if *fcol_dim.add(c) != -2 {
                continue;
            }
            let fc = &(*fr.spec.cast::<CSiftAggSpec>()).fcol[c as usize];
            let vp = fr.vec.add(c);
            let rows = &dim_rows[fc.dim as usize][..n as usize];
            let data = sift_pg_agg_abi::svec_typed::SvecMut::from_raw((*vp).ty(), (*vp).data_mut_ptr(), rows.len())?;
            crate::abi_readers::star_gather_col(
                dim(fc.dim as usize),
                fc.slot,
                rows,
                data,
                &mut *(*vp).valid_mut_ptr().cast(),
            )?;
        }
        Ok(())
    }
}
fn prepare_filters<'a>(
    v: &'a CellFold<'_>,
    n: u16,
) -> Result<(&'a [Option<&'a CSiftVec>], Option<&'a SiftPreaggFcols>), SiftError> {
    unsafe {
        let keys = sift_pg_base::guard::opt_slice(v.kb_vp.cast(), v.key_dim.len());
        if v.eval_fclause_mask == 0 {
            return Ok((keys, None));
        }
        let f = v.fc.as_ref().ok_or_else(|| SiftError::invariant("missing columns for aggregate filter"))?;
        for col in sift_pg_base::guard::opt_slice_mut(f.vec, f.nfcols as usize) {
            crate::common::set_batch_rows(col, u32::from(n))?;
        }
        Ok((keys, Some(f)))
    }
}
pub(crate) fn cells_to(v: &CellFold<'_>, pb: &HostPreaggBlock, acc: &[Acc], n: u16) -> Result<(), SiftError> {
    unsafe {
        let pb = &*pb.as_ptr().cast::<CPartBind>();
        let (_keys, f) = prepare_filters(v, n)?;
        let args = f.map_or(ptr::null_mut(), |fr| fr.argvec);
        sift_f2e_pg_group_update_cells_prov(
            v.group,
            n,
            v.kb_vp,
            args,
            acc.as_ptr(),
            v.eval_fclause_mask,
            pb.agg_cell_mode,
        )
    }
}
pub(crate) fn sift_agg_preagg_dist_to(v: &CellFold<'_>, agg: c_int, n: u16) -> Result<(), SiftError> {
    unsafe {
        let (_keys, f) = prepare_filters(v, n)?;
        let args = f.map_or(ptr::null_mut(), |fr| fr.argvec);
        sift_f2e_pg_group_dist_cells_prov(v.group, agg, n, v.kb_vp, v.dvec, args, v.eval_fclause_mask)
    }
}
