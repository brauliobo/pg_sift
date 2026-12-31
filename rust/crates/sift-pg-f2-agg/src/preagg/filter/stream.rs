use super::*;
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DICT32, SIFT_TS_END_VALID, SIFT_TS_MIN_VALID,
    pag_floor_div,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostPreaggBlock;
use sift_abi::acc::Acc;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use sift_vec::{VEC_LEN, VEC_WORDS};
struct PbFcolsInfo {
    cd: *const CSiftPreaggCubeDesc,
    fcol_dim: *const c_int,
    dict: *const CSiftKeyDict,
    eval_mask: u64,
    _res_mask: u64,
    agg_mode: *const u8,
}
unsafe fn read_pb_fcols_info(pb: *const HostPreaggBlock) -> PbFcolsInfo {
    let mut info = PbFcolsInfo {
        cd: ptr::null(),
        fcol_dim: ptr::null(),
        dict: ptr::null(),
        eval_mask: 0,
        _res_mask: 0,
        agg_mode: ptr::null(),
    };
    unsafe {
        sift_f2e_pg_pb_fcols_info(
            pb,
            &mut info.cd,
            &mut info.fcol_dim,
            &mut info.dict,
            &mut info.eval_mask,
            &mut info._res_mask,
            &mut info.agg_mode,
        );
    }
    info
}
pub unsafe fn sift_agg_preagg_fcols_reset(fr: &mut SiftPreaggFcols, pb: *const HostPreaggBlock) {
    unsafe {
        let info = read_pb_fcols_info(pb);
        sift_pg_base::guard::opt_slice_mut(fr.valid, (fr.nfcols as usize) * VEC_WORDS).fill(0);
        let (cd, fcol_dim) = (&*info.cd, info.fcol_dim);
        for (c, &d) in sift_pg_base::guard::opt_slice(fcol_dim, fr.nfcols as usize).iter().enumerate() {
            if d == -1 {
                continue;
            }
            let mut fc = CFcolInfo::default();
            crate::abi_readers::fcol_at(fr.spec.cast(), c as c_int, &mut fc);
            let vtype = if d == -2 {
                if fc.agg_class == SAGG_C_TEXT { SVEC_STRVIEW } else { SVEC_I64 }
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
            );
        }
    }
}
pub unsafe fn sift_agg_preagg_fcols_put(
    fr: &mut SiftPreaggFcols,
    pb: *const HostPreaggBlock,
    gr: &CSiftPreaggGroupHdr,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let info = read_pb_fcols_info(pb);
        let cd = &*info.cd;
        let (fcol_dim, dict, ru) = (info.fcol_dim, info.dict, r as usize);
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
                    sift_agg_preagg_dict_str_vec(vp, dict.add(du), gr.keys[du], ru as u32)?;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_agg_preagg_fcols_gather_star(
    f: *mut SiftPreaggFcols,
    pb: *const HostPreaggBlock,
    dims: *const *const c_void,
    dim_rows: *const [u32; VEC_LEN],
    n: u16,
) {
    unsafe {
        if f.is_null() {
            return;
        }
        let fr = &mut *f;
        let fcol_dim = read_pb_fcols_info(pb).fcol_dim;
        for c in 0..(fr.nfcols as usize) {
            if *fcol_dim.add(c) != -2 {
                continue;
            }
            let mut fc = CFcolInfo::default();
            crate::abi_readers::fcol_at(fr.spec.cast(), c as c_int, &mut fc);
            let vp = fr.vec.add(c);
            sift_pg_base::guard::opt_slice_mut((*vp).valid_mut_ptr(), VEC_WORDS).fill(0);
            crate::abi_readers::star_gather_col(
                *dims.add(fc.dim as usize),
                fc.slot,
                (*vp).ty() == SVEC_STRVIEW,
                (*dim_rows.add(fc.dim as usize)).as_ptr(),
                n,
                (*vp).data_mut_ptr(),
                (*vp).valid_mut_ptr(),
            );
        }
    }
}
pub unsafe extern "C" fn sift_agg_preagg_cells_to(
    g: *mut sift_abi::handles::SiftAggGroup,
    f: *mut SiftPreaggFcols,
    pb: *const HostPreaggBlock,
    keys: *const *mut CSiftVec,
    acc: *const Acc,
    n: u16,
) {
    unsafe { crate::preagg::core::host::run_pg_res((), || cells_to(g, f, pb, keys, acc, n)) }
}
pub(crate) unsafe fn cells_to(
    g: *mut sift_abi::handles::SiftAggGroup,
    f: *mut SiftPreaggFcols,
    pb: *const HostPreaggBlock,
    keys: *const *mut CSiftVec,
    acc: *const Acc,
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        let (mut eval_mask, agg_mode) = if !pb.is_null() {
            let info = read_pb_fcols_info(pb);
            (info.eval_mask, info.agg_mode)
        } else {
            (0u64, ptr::null())
        };
        if f.is_null() {
            eval_mask = 0;
        }
        let argvec = if eval_mask != 0 {
            let fr = &mut *f;
            for c in 0..(fr.nfcols as usize) {
                let v = &mut *fr.vec.add(c);
                if let Ok(next) = CSiftVec::from_parts(CSiftVecParts { len: n, ..v.parts() }) {
                    *v = next;
                }
            }
            fr.argvec as *const *mut CSiftVec
        } else {
            ptr::null()
        };
        sift_f2e_pg_group_update_cells_prov(g.cast(), n, keys, argvec, acc, eval_mask, agg_mode)
    }
}
pub unsafe fn sift_agg_preagg_dist_to(
    g: *mut c_void,
    f: *mut SiftPreaggFcols,
    pb: *const HostPreaggBlock,
    agg: c_int,
    keys: *const *mut CSiftVec,
    v: *mut CSiftVec,
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        let mut eval_mask = 0u64;
        if !f.is_null() && !pb.is_null() {
            let (mut cd, mut fcol_dim, mut dict, mut res_mask) = (ptr::null(), ptr::null(), ptr::null(), 0u64);
            let mut agg_mode = ptr::null();
            sift_f2e_pg_pb_fcols_info(
                pb,
                &mut cd,
                &mut fcol_dim,
                &mut dict,
                &mut eval_mask,
                &mut res_mask,
                &mut agg_mode,
            );
        }
        let argvec = if eval_mask != 0 {
            let fr = &mut *f;
            for c in 0..(fr.nfcols as usize) {
                let v = &mut *fr.vec.add(c);
                if let Ok(next) = CSiftVec::from_parts(CSiftVecParts { len: n, ..v.parts() }) {
                    *v = next;
                }
            }
            fr.argvec
        } else {
            ptr::null_mut()
        };
        sift_f2e_pg_group_dist_cells_prov(g, agg, n, keys, v, argvec, eval_mask)
    }
}
