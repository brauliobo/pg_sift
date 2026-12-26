use core::ffi::{c_int, c_void};
use core::ptr;

use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_core::exec::{CSiftVec, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use crate::f2::agg::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DICT32, SIFT_TS_END_VALID,
    SIFT_TS_MIN_VALID, pag_floor_div,
};
use crate::f2::agg::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::f2::agg::source::totals::CAggAcc;

use super::*;
use sift_abi::SiftErrBuf;

struct PbFcolsInfo {
    cd: *const CSiftPreaggCubeDesc,
    fcol_dim: *const c_int,
    dict: *const CSiftKeyDict,
    eval_mask: u64,
    _res_mask: u64,
    agg_mode: *const u8,
}

unsafe fn read_pb_fcols_info(pb: *const c_void) -> PbFcolsInfo {
    let mut info = PbFcolsInfo {
        cd: ptr::null(),
        fcol_dim: ptr::null(),
        dict: ptr::null(),
        eval_mask: 0,
        _res_mask: 0,
        agg_mode: ptr::null(),
    };
    // SAFETY: extracts `pb` fields.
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

/// Reset FILTER column vectors for a new batch of cells.
///
/// # Safety
/// `f` and `pb` must be valid pointers.
pub unsafe extern "C" fn sift_agg_preagg_fcols_reset(f: *mut SiftPreaggFcols, pb: *const c_void) {
    // SAFETY: `f` is valid.
    let fr = unsafe { &mut *f };
    // SAFETY: extracts `pb` fields.
    let info = unsafe { read_pb_fcols_info(pb) };
    // SAFETY: zeroes `fr.valid`.
    unsafe { ptr::write_bytes(fr.valid, 0, (fr.nfcols as usize) * VEC_WORDS) };
    // SAFETY: `info.cd` is valid.
    let cd = unsafe { &*info.cd };
    let fcol_dim = info.fcol_dim;
    for c in 0..(fr.nfcols as usize) {
        // SAFETY: `c < fr.nfcols`.
        let d = unsafe { *fcol_dim.add(c) };
        if d == -1 {
            continue;
        }
        let mut fc = CFcolInfo::default();
        // SAFETY: `c < fr.nfcols`.
        unsafe { crate::f2::agg::abi_readers::fcol_at(fr.spec, c as c_int, &mut fc) };
        let vtype = if d == -2 {
            if fc.agg_class == SAGG_C_TEXT {
                SVEC_STRVIEW
            } else {
                SVEC_I64
            }
        } else if cd.dim_kind[d as usize] == SIFT_PDIM_DICT32 {
            SVEC_STRVIEW
        } else if cd.dim_kind[d as usize] == SIFT_PDIM_IMAGE32 {
            if fc.typid == UUIDOID {
                SVEC_UUID
            } else {
                SVEC_STRVIEW
            }
        } else {
            SVEC_I64
        };
        // SAFETY: `c < fr.nfcols`.
        unsafe {
            let vp = fr.vec.add(c);
            *vp = crate::f2::agg::common::make_sift_vec(
                (*vp).data,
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

/// Populate row `r` of FILTER column vectors from cell group header `grp`.
///
/// # Safety
/// `f`, `pb`, and `grp` must be valid pointers; `r < VEC_LEN`.
pub unsafe extern "C" fn sift_agg_preagg_fcols_put(
    f: *mut SiftPreaggFcols,
    pb: *const c_void,
    grp: *const CSiftPreaggGroupHdr,
    r: c_int,
) {
    // SAFETY: `f` and `grp` are valid.
    let fr = unsafe { &mut *f };
    // SAFETY: `grp` is valid.
    let gr = unsafe { &*grp };
    // SAFETY: extracts `pb` fields.
    let info = unsafe { read_pb_fcols_info(pb) };
    // SAFETY: `info.cd` is valid.
    let cd = unsafe { &*info.cd };
    let fcol_dim = info.fcol_dim;
    let dict = info.dict;
    let ru = r as usize;

    for c in 0..(fr.nfcols as usize) {
        // SAFETY: `c < fr.nfcols`.
        let d = unsafe { *fcol_dim.add(c) };
        if d < 0 || ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
            continue;
        }
        // SAFETY: `c < fr.nfcols` and `ru < VEC_LEN`.
        unsafe {
            let vp = fr.vec.add(c);
            *(*vp).valid.add(ru >> 6) |= 1u64 << (ru & 63);
            let du = d as usize;
            if (*vp).r#type == SVEC_UUID {
                let gd = &(*dict.add(du)).d;
                let code = dict_code(gr.keys[du], gd);
                let off = *gd.off.add(code as usize) as usize;
                let src = gd.bytes.add(off).cast::<u8>();
                let bytes = core::slice::from_raw_parts(src, 16);
                let hi = u64::from_be_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                let lo = u64::from_be_bytes([
                    bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                    bytes[15],
                ]);
                *(*vp).data.cast::<[u64; 2]>().add(ru) = [hi, lo];
            } else if cd.dim_kind[du] == SIFT_PDIM_DATE_DAY {
                let key = gr.keys[du];
                let day = if !(SIFT_TS_MIN_VALID..SIFT_TS_END_VALID).contains(&key) {
                    if key < 0 {
                        i64::from(i32::MIN)
                    } else {
                        i64::from(i32::MAX)
                    }
                } else {
                    pag_floor_div(key, SIFT_DATEBIN_DAY)
                };
                *(*vp).data.cast::<i64>().add(ru) = day;
            } else {
                sift_agg_preagg_dict_str_vec(vp, dict.add(du), gr.keys[du], ru as u32);
            }
        }
    }
}

/// Gather star-dimension FILTER columns for `n` expanded cell rows.
///
/// # Safety
/// `f` (may be null), `pb`, `dims`, and `dim_rows` must be valid pointers.
pub unsafe fn sift_agg_preagg_fcols_gather_star(
    f: *mut SiftPreaggFcols,
    pb: *const c_void,
    dims: *const *const c_void,
    dim_rows: *const [u32; VEC_LEN],
    n: u16,
) {
    if f.is_null() {
        return;
    }
    // SAFETY: `f` is valid.
    let fr = unsafe { &mut *f };
    // SAFETY: extracts `pb` fields.
    let fcol_dim = unsafe { read_pb_fcols_info(pb) }.fcol_dim;
    for c in 0..(fr.nfcols as usize) {
        // SAFETY: `c < fr.nfcols`.
        if unsafe { *fcol_dim.add(c) } != -2 {
            continue;
        }
        let mut fc = CFcolInfo::default();
        // SAFETY: `c < fr.nfcols`.
        unsafe {
            crate::f2::agg::abi_readers::fcol_at(fr.spec, c as c_int, &mut fc);
            let vp = fr.vec.add(c);
            ptr::write_bytes((*vp).valid, 0, VEC_WORDS);
            crate::f2::agg::abi_readers::star_gather_col(
                *dims.add(fc.dim as usize),
                fc.slot,
                (*vp).r#type == SVEC_STRVIEW,
                (*dim_rows.add(fc.dim as usize)).as_ptr(),
                n,
                (*vp).data,
                (*vp).valid,
            );
        }
    }
}

/// Deliver `n` cells into `g` with per-measure FILTER provenance from `pb`.
///
/// # Safety
/// `g`, `keys`, and `acc` must be valid; `f` and `pb` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cells_to(
    g: *mut c_void,
    f: *mut SiftPreaggFcols,
    pb: *const c_void,
    keys: *const *mut CSiftVec,
    acc: *const CAggAcc,
    n: u16,
) {
    let (mut eval_mask, agg_mode) = if !pb.is_null() {
        // SAFETY: `pb` is non-null.
        let info = unsafe { read_pb_fcols_info(pb) };
        (info.eval_mask, info.agg_mode)
    } else {
        (0u64, ptr::null())
    };
    if f.is_null() {
        eval_mask = 0;
    }
    let argvec = if eval_mask != 0 {
        // SAFETY: `f` is non-null.
        let fr = unsafe { &mut *f };
        for c in 0..(fr.nfcols as usize) {
            // SAFETY: `c < fr.nfcols`.
            unsafe { (*fr.vec.add(c)).len = n };
        }
        fr.argvec as *const *mut CSiftVec
    } else {
        ptr::null()
    };
    // SAFETY: calls PG_TRY-guarded `sift_agg_group_update_cells_prov`.
    unsafe {
        sift_f2e_pg_group_update_cells_prov(
            g,
            n,
            keys,
            argvec,
            acc,
            eval_mask,
            agg_mode,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
}

/// Deliver `n` distinct values of aggregate `agg` into `g`.
///
/// # Safety
/// `g`, `keys`, and `v` must be valid; `f` and `pb` may be null.
pub unsafe extern "C" fn sift_agg_preagg_dist_to(
    g: *mut c_void,
    f: *mut SiftPreaggFcols,
    pb: *const c_void,
    agg: c_int,
    keys: *const *mut CSiftVec,
    v: *mut CSiftVec,
    n: u16,
) {
    let mut eval_mask = 0u64;
    if !f.is_null() && !pb.is_null() {
        let mut cd: *const CSiftPreaggCubeDesc = ptr::null();
        let mut fcol_dim: *const c_int = ptr::null();
        let mut dict: *const CSiftKeyDict = ptr::null();
        let mut res_mask = 0u64;
        let mut agg_mode: *const u8 = ptr::null();
        // SAFETY: `pb` is non-null.
        unsafe {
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
    }
    let argvec = if eval_mask != 0 {
        // SAFETY: `f` is non-null.
        let fr = unsafe { &mut *f };
        for c in 0..(fr.nfcols as usize) {
            // SAFETY: `c < fr.nfcols`.
            unsafe { (*fr.vec.add(c)).len = n };
        }
        fr.argvec
    } else {
        ptr::null_mut()
    };
    // SAFETY: calls PG_TRY-guarded dist merge helper.
    unsafe {
        sift_f2e_pg_group_dist_cells_prov(
            g,
            agg,
            n,
            keys,
            v,
            argvec,
            eval_mask,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
}
