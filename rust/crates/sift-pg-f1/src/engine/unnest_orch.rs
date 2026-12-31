use crate::engine::pg::preagg_pred::sift_f1_sum_acc;
use crate::engine::preagg_orch::{SiftSrcRollupC, extreme_acc};
use core::ffi::{c_int, c_void};
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::abi::consts_shared::SAGG_SRC_ELEM;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const UN_ROWS_ONLY: c_int = -1;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_un_cube_bind(
    rr: &SiftSrcRollupC,
    nel: c_int,
    dims_mask: u64,
    elem_leaf: *const c_int,
    elem_vtype: *const c_int,
    cdim_out: *mut c_int,
    naggs: c_int,
    agg_kind: *const c_int,
    agg_src: *const c_int,
    agg_slot: *const c_int,
    agg_is_f64: *const bool,
    meas_out: *mut c_int,
) -> bool {
    unsafe {
        let ndims = rr.ndims.max(0) as usize;
        let nmeas = rr.nmeas.max(0) as usize;
        let find_dim = |leaf: c_int| -> c_int {
            for d in 0..ndims {
                if rr.dim[d] == leaf {
                    return d as i32;
                }
            }
            -1
        };
        let find_meas = |leaf: c_int| -> c_int {
            for m in 0..nmeas {
                if rr.meas[m] == leaf {
                    return m as i32;
                }
            }
            -1
        };
        let nel_u = nel.max(0) as usize;
        let naggs_u = naggs.max(0) as usize;
        let (eleaf, evtype, cdim) =
            (opt_slice(elem_leaf, nel_u), opt_slice(elem_vtype, nel_u), opt_slice_mut(cdim_out, nel_u));
        for e in 0..nel_u {
            if ((dims_mask >> e) & 1) == 0 {
                continue;
            }
            let t = evtype[e] as u32;
            let d = find_dim(eleaf[e]);
            cdim[e] = d;
            if d < 0 || (t != SVEC_STRVIEW && t != SVEC_I64) || (!rr.dict[d as usize].is_null()) != (t == SVEC_STRVIEW)
            {
                return false;
            }
        }
        let (akind, asrc, aslot, af64, meas) = (
            opt_slice(agg_kind, naggs_u),
            opt_slice(agg_src, naggs_u),
            opt_slice(agg_slot, naggs_u),
            opt_slice(agg_is_f64, naggs_u),
            opt_slice_mut(meas_out, naggs_u),
        );
        for j in 0..naggs_u {
            let kind = akind[j] as u32;
            let src = asrc[j];
            if kind == SAGG_COUNT_DISTINCT || (kind != SAGG_COUNT_STAR && src != SAGG_SRC_ELEM as i32) {
                return false;
            }
            let leaf = if kind == SAGG_COUNT_STAR { -1 } else { eleaf[aslot[j] as usize] };
            let flt = af64[j];
            let d = if leaf >= 0 { find_dim(leaf) } else { -1 };
            let m = if leaf >= 0 { find_meas(leaf) } else { -1 };
            let slot = if kind == SAGG_COUNT_STAR {
                UN_ROWS_ONLY
            } else if kind == SAGG_COUNT && d >= 0 {
                -2 - d
            } else {
                m
            };
            meas[j] = slot;
            if slot < 0 || kind == SAGG_COUNT {
                if slot == -1 && kind != SAGG_COUNT_STAR {
                    return false;
                }
            } else {
                let mu = m as usize;
                if kind == SAGG_MIN || kind == SAGG_MAX {
                    let ok = if flt {
                        !rr.minf[mu].is_null() && !rr.maxf[mu].is_null()
                    } else {
                        !rr.min[mu].is_null() && !rr.max[mu].is_null()
                    };
                    if !ok {
                        return false;
                    }
                } else {
                    let ok = if flt { !rr.sumf[mu].is_null() } else { !rr.sum[mu].is_null() };
                    if !ok {
                        return false;
                    }
                }
            }
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_un_cube_run_tuples(
    r: *const SiftSrcRollupC,
    nel: c_int,
    dims_mask: u64,
    cdim: *const c_int,
    ev_data: *const *mut c_void,
    ev_valid: *const *mut u64,
    vec_len: u32,
    vec_words: usize,
    naggs: c_int,
    agg_kind: *const c_int,
    agg_is_f64: *const bool,
    meas: *const c_int,
    acc: *mut Acc,
    strview_cb: unsafe fn(ctx: *mut c_void, e: c_int, row: u32, dict: *const c_void, code: u32),
    emit_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u32),
    ctx: *mut c_void,
) {
    unsafe {
        let rr = &*r;
        let nel_u = nel.max(0) as usize;
        let naggs_u = naggs.max(0) as usize;
        let nt = rr.ntuples as usize;
        let (cdim_sl, ev_data_sl, ev_valid_sl, akind, af64, meas_sl, counts) = (
            opt_slice(cdim, nel_u),
            opt_slice(ev_data, nel_u),
            opt_slice(ev_valid, nel_u),
            opt_slice(agg_kind, naggs_u),
            opt_slice(agg_is_f64, naggs_u),
            opt_slice(meas, naggs_u),
            opt_slice(rr.count, nt),
        );
        let acc_sl = opt_slice_mut(acc, (vec_len as usize) * naggs_u);
        let zero_valid = || {
            for &vp in ev_valid_sl {
                opt_slice_mut(vp, vec_words).fill(0);
            }
        };
        zero_valid();
        let mut n = 0u32;
        for (tu, &cnt) in counts.iter().enumerate() {
            if cnt == 0 {
                continue;
            }
            for e in 0..nel_u {
                if ((dims_mask >> e) & 1) == 0 {
                    continue;
                }
                let d = cdim_sl[e] as usize;
                if !rr.isnull[d].is_null() && opt_slice(rr.isnull[d], nt)[tu] != 0 {
                    continue;
                }
                let k = opt_slice(rr.key[d], nt)[tu];
                if !rr.dict[d].is_null() {
                    strview_cb(ctx, e as i32, n, rr.dict[d].cast(), k as u32);
                } else {
                    core::ptr::write_unaligned(ev_data_sl[e].cast::<i64>().add(n as usize), k);
                }
                opt_slice_mut(ev_valid_sl[e], vec_words)[(n >> 6) as usize] |= 1u64 << (n & 63);
            }
            for j in 0..naggs_u {
                let kind = akind[j] as u32;
                let (m, flt) = (meas_sl[j], af64[j]);
                let out = &mut acc_sl[(n as usize) * naggs_u + j];
                *out = Acc::default();
                if m == UN_ROWS_ONLY {
                    out.n = i64::from(cnt);
                } else if m < UN_ROWS_ONLY {
                    let dd = (-2 - m) as usize;
                    let is_n = !rr.isnull[dd].is_null() && opt_slice(rr.isnull[dd], nt)[tu] != 0;
                    out.n = if is_n { 0 } else { i64::from(cnt) };
                } else {
                    let mu = m as usize;
                    let nn = i64::from(opt_slice(rr.nn[mu], nt)[tu]);
                    if kind == SAGG_COUNT {
                        out.n = nn;
                    } else if kind == SAGG_MIN || kind == SAGG_MAX {
                        let imin = if flt { 0 } else { opt_slice(rr.min[mu], nt)[tu] };
                        let imax = if flt { 0 } else { opt_slice(rr.max[mu], nt)[tu] };
                        let fmin = if flt { opt_slice(rr.minf[mu], nt)[tu] } else { 0.0 };
                        let fmax = if flt { opt_slice(rr.maxf[mu], nt)[tu] } else { 0.0 };
                        extreme_acc(flt, kind == SAGG_MIN, nn, imin, imax, fmin, fmax, out);
                    } else {
                        let isum = if flt { 0 } else { rr.sum[mu].cast::<i128>().add(tu).read_unaligned() };
                        let fsum = if flt { opt_slice(rr.sumf[mu], nt)[tu] } else { 0.0 };
                        sift_f1_sum_acc(flt, nn, isum, fsum, out);
                    }
                }
            }
            n += 1;
            if n == vec_len {
                emit_cb(ctx, n);
                zero_valid();
                n = 0;
            }
        }
        if n > 0 {
            emit_cb(ctx, n);
        }
    }
}
