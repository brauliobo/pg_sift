use crate::engine::preagg_orch::{AggAccC, SiftSrcRollupC, extreme_acc};
use crate::engine::unnest::sift_rs_eng_unnest_apply_need;
use core::ffi::{c_int, c_void};
use sift_abi::agg::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SVEC_I64, SVEC_STRVIEW,
};
use sift_pg_base::abi::consts_shared::SAGG_SRC_ELEM;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const UN_ROWS_ONLY: c_int = -1;
pub use crate::abi::src::SiftAggInColC;
pub use crate::abi::ws::SiftF1ElemSpecC;
use crate::consts::SIFT_F1_MAX_ELEM_COLS;
use crate::engine::pg::preagg_pred::sift_f1_sum_acc;
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_unnest_prep_mask(
    n: c_int,
    src_mask: *const u64,
    dst_mask: *mut u64,
    poison_out: *mut u64,
    has_eb: bool,
    stream_poisons: *const *const u64,
    nst: c_int,
    raises: *const *const u64,
    bqcol: *const c_int,
    nbq: c_int,
) {
    unsafe {
        let nu = n.max(0) as usize;
        let words = nu.div_ceil(64);
        let src = opt_slice(src_mask, words);
        let dst = opt_slice_mut(dst_mask, words);
        for (w, slot) in dst.iter_mut().enumerate() {
            let mut m = if src.is_empty() { u64::MAX } else { src[w] };
            if w + 1 == words && (nu & 63) != 0 {
                m &= (1u64 << (nu & 63)) - 1;
            }
            *slot = m;
        }
        if has_eb {
            let poisons = opt_slice(stream_poisons, nst.max(0) as usize);
            let bqcols = opt_slice(bqcol, nbq.max(0) as usize);
            let pout = opt_slice_mut(poison_out, words);
            for (w, dst_p) in pout.iter_mut().enumerate() {
                let mut p = 0u64;
                for &sp in poisons {
                    p |= opt_slice(sp, words)[w];
                }
                if !raises.is_null() {
                    for &col in bqcols {
                        if col >= 0 {
                            let rp = opt_slice(raises, col as usize + 1)[col as usize];
                            if !rp.is_null() {
                                p |= opt_slice(rp, words)[w];
                            }
                        }
                    }
                }
                *dst_p = p;
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_unnest_apply_tests(
    n: u32,
    ntests: c_int,
    needs: *const c_int,
    nullables: *const bool,
    flag_needed: *const bool,
    held: *const u64,
    yes_arr: *const *const u64,
    known_arr: *const *const u64,
    mask: *mut u64,
    flag_data: *const *mut i64,
    flag_valid: *const *mut u64,
) {
    unsafe {
        let words = n.div_ceil(64);
        let count = ntests.max(0) as usize;
        let (needs, nullables, yes_arr, known_arr, flag_needed) = (
            opt_slice(needs, count),
            opt_slice(nullables, count),
            opt_slice(yes_arr, count),
            opt_slice(known_arr, count),
            opt_slice(flag_needed, count),
        );
        for (k, &need) in needs.iter().enumerate() {
            let nullable = nullables[k];
            let yes = yes_arr[k];
            let known = known_arr[k];
            sift_rs_eng_unnest_apply_need(
                need,
                nullable,
                words,
                opt_slice(held, words as usize),
                opt_slice(yes, words as usize),
                opt_slice(known, words as usize),
                opt_slice_mut(mask, words as usize),
            );
            if !flag_needed[k] {
                continue;
            }
            let (fd, fv) = (
                opt_slice(flag_data, count)[k],
                opt_slice(flag_valid, count)[k],
            );
            let (data, valid, yes, held) = (
                opt_slice_mut(fd, n as usize),
                opt_slice_mut(fv, words as usize),
                opt_slice(yes, words as usize),
                opt_slice(held, words as usize),
            );
            for (chunk, &bits) in data.chunks_mut(64).zip(yes) {
                for (bit, value) in chunk.iter_mut().enumerate() {
                    *value = ((bits >> bit) & 1) as i64;
                }
            }
            if nullable {
                let known = opt_slice(known, words as usize);
                for ((dst, &h), &k) in valid.iter_mut().zip(held).zip(known) {
                    *dst = h & k;
                }
            } else {
                valid.copy_from_slice(held);
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_unnest_emit_tested(
    n: u32,
    batch_max: u32,
    gather_none: u32,
    mask: *const u64,
    held: *const u64,
    pidx: *mut u32,
    eidx: *mut u32,
    emit_cb: unsafe extern "C" fn(ctx: *mut c_void, m: u32),
    heap_cb: unsafe extern "C" fn(ctx: *mut c_void, row: u32),
    ctx: *mut c_void,
) {
    unsafe {
        let words = n.div_ceil(64) as usize;
        let mask_sl = opt_slice(mask, words);
        let held_sl = opt_slice(held, words);
        let pidx_sl = opt_slice_mut(pidx, batch_max as usize);
        let eidx_sl = opt_slice_mut(eidx, batch_max as usize);
        let mut m = 0u32;
        for (w, (&mw, &hw)) in mask_sl.iter().zip(held_sl).enumerate() {
            let mut bits = mw & hw;
            while bits != 0 {
                let b = bits.trailing_zeros();
                bits &= bits - 1;
                pidx_sl[m as usize] = (w as u32) * 64 + b;
                eidx_sl[m as usize] = gather_none;
                m += 1;
                if m == batch_max {
                    emit_cb(ctx, m);
                    m = 0;
                }
            }
        }
        if m > 0 {
            emit_cb(ctx, m);
        }
        for (w, (&mw, &hw)) in mask_sl.iter().zip(held_sl).enumerate() {
            let mut bits = mw & !hw;
            while bits != 0 {
                let b = bits.trailing_zeros();
                bits &= bits - 1;
                heap_cb(ctx, (w as u32) * 64 + b);
            }
        }
    }
}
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
        let (eleaf, evtype, cdim) = (
            opt_slice(elem_leaf, nel_u),
            opt_slice(elem_vtype, nel_u),
            opt_slice_mut(cdim_out, nel_u),
        );
        for e in 0..nel_u {
            if ((dims_mask >> e) & 1) == 0 {
                continue;
            }
            let t = evtype[e] as u32;
            let d = find_dim(eleaf[e]);
            cdim[e] = d;
            if d < 0
                || (t != SVEC_STRVIEW && t != SVEC_I64)
                || (!rr.dict[d as usize].is_null()) != (t == SVEC_STRVIEW)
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
            if kind == SAGG_COUNT_DISTINCT
                || (kind != SAGG_COUNT_STAR && src != SAGG_SRC_ELEM as i32)
            {
                return false;
            }
            let leaf = if kind == SAGG_COUNT_STAR {
                -1
            } else {
                eleaf[aslot[j] as usize]
            };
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
                    let ok = if flt {
                        !rr.sumf[mu].is_null()
                    } else {
                        !rr.sum[mu].is_null()
                    };
                    if !ok {
                        return false;
                    }
                }
            }
        }
        true
    }
}
pub unsafe fn sift_rs_eng_unnest_bq_split(
    n: u32,
    mask: *mut u64,
    poison: *const u64,
    heap_out: *mut u64,
) -> u32 {
    let words = n.div_ceil(64) as usize;
    let (mask, poison, heap) = unsafe {
        (
            opt_slice_mut(mask, words),
            opt_slice(poison, words),
            opt_slice_mut(heap_out, words),
        )
    };
    let mut active = 0;
    for ((m, &p), h) in mask.iter_mut().zip(poison).zip(heap) {
        *h = *m & p;
        *m &= !p;
        active += m.count_ones();
    }
    active
}
pub unsafe fn sift_rs_eng_unnest_walk_bits(
    n: u32,
    bits: *const u64,
    cb: unsafe extern "C" fn(ctx: *mut c_void, row: u32),
    ctx: *mut c_void,
) {
    unsafe {
        for (w, &word) in opt_slice(bits, n.div_ceil(64) as usize).iter().enumerate() {
            let mut b = word;
            while b != 0 {
                let bit = b.trailing_zeros();
                b &= b - 1;
                cb(ctx, (w as u32) * 64 + bit);
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_unnest_union_arm(
    in_cols: *mut SiftAggInColC,
    in_ncols: *mut c_int,
    max_cols: c_int,
    arm_cols: *const SiftAggInColC,
    arm_ncols: c_int,
    col_map: *mut c_int,
    has_elems: bool,
    elems_io: &mut bool,
    es_io: *mut SiftF1ElemSpecC,
    arm_es: *const SiftF1ElemSpecC,
    child_map: *mut c_int,
    path_eq: unsafe fn(*const c_void, *const c_void) -> bool,
) -> bool {
    unsafe {
        let mut nc = *in_ncols;
        let max_u = max_cols.max(0) as usize;
        let mut cols_tmp = Vec::with_capacity(max_u);
        cols_tmp.extend_from_slice(opt_slice(in_cols, nc.max(0) as usize));
        let arm_u = arm_ncols.max(0) as usize;
        let col_map_sl = opt_slice_mut(col_map, arm_u);
        for (i, &c) in opt_slice(arm_cols, arm_u).iter().enumerate() {
            let mut idx = -1;
            for (j, a) in cols_tmp.iter().enumerate() {
                if a.attno == c.attno
                    && a.typid == c.typid
                    && a.r#type == c.r#type
                    && a.scale == c.scale
                    && a.prec == c.prec
                    && a.jsonb_cast == c.jsonb_cast
                    && path_eq(a.path.cast(), c.path.cast())
                {
                    idx = j as i32;
                    break;
                }
            }
            if idx < 0 {
                if nc >= max_cols {
                    return false;
                }
                idx = nc;
                nc += 1;
                cols_tmp.push(c);
            }
            col_map_sl[i] = idx;
        }
        let (mut enext, mut elems) = (*es_io, *elems_io);
        if has_elems {
            let ae = &*arm_es;
            if elems
                && (enext.group_leaf != ae.group_leaf
                    || enext.objects != ae.objects
                    || enext.image != ae.image
                    || enext.null_arrays != ae.null_arrays
                    || enext.none_is_null != ae.none_is_null)
            {
                return false;
            }
            if !elems {
                enext = SiftF1ElemSpecC {
                    objects: ae.objects,
                    image: ae.image,
                    null_arrays: ae.null_arrays,
                    none_is_null: ae.none_is_null,
                    group_leaf: ae.group_leaf,
                    nchild: 0,
                    child_leaf: [0; SIFT_F1_MAX_ELEM_COLS],
                    child_type: [0; SIFT_F1_MAX_ELEM_COLS],
                    child_kind: [false; SIFT_F1_MAX_ELEM_COLS],
                    child_null_raises: [false; SIFT_F1_MAX_ELEM_COLS],
                    child_int_bits: [0; SIFT_F1_MAX_ELEM_COLS],
                };
            }
            let nch = ae.nchild.max(0) as usize;
            let cmap = opt_slice_mut(child_map, nch);
            for c in 0..nch {
                let mut idx = -1;
                for j in 0..(enext.nchild.max(0) as usize) {
                    if enext.child_leaf[j] == ae.child_leaf[c]
                        && enext.child_type[j] == ae.child_type[c]
                        && enext.child_kind[j] == ae.child_kind[c]
                        && enext.child_int_bits[j] == ae.child_int_bits[c]
                        && enext.child_null_raises[j] == ae.child_null_raises[c]
                    {
                        idx = j as i32;
                        break;
                    }
                }
                if idx < 0 {
                    if enext.nchild >= SIFT_F1_MAX_ELEM_COLS as i32 {
                        return false;
                    }
                    idx = enext.nchild;
                    let u = idx as usize;
                    enext.nchild += 1;
                    enext.child_leaf[u] = ae.child_leaf[c];
                    enext.child_type[u] = ae.child_type[c];
                    enext.child_kind[u] = ae.child_kind[c];
                    enext.child_int_bits[u] = ae.child_int_bits[c];
                    enext.child_null_raises[u] = ae.child_null_raises[c];
                }
                cmap[c] = idx;
            }
            elems = true;
        }
        opt_slice_mut(in_cols, cols_tmp.len()).copy_from_slice(&cols_tmp);
        *in_ncols = nc;
        *es_io = enext;
        *elems_io = elems;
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
    acc: *mut AggAccC,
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
                *out = AggAccC::default();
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
                        let isum = if flt {
                            0
                        } else {
                            rr.sum[mu].cast::<i128>().add(tu).read_unaligned()
                        };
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
