use crate::engine::preagg_orch::{AggAccC, ExtremeAccArgs, SiftSrcRollupC, extreme_acc};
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
#[derive(Debug)]
pub struct SiftRsEngUnnestPrepMaskArgs {
    pub n: c_int,
    pub src_mask: *const u64,
    pub dst_mask: *mut u64,
    pub poison_out: *mut u64,
    pub has_eb: bool,
    pub stream_poisons: *const *const u64,
    pub nst: c_int,
    pub raises: *const *const u64,
    pub bqcol: *const c_int,
    pub nbq: c_int,
}
pub unsafe fn sift_rs_eng_unnest_prep_mask(
    SiftRsEngUnnestPrepMaskArgs {
        n,
        src_mask,
        dst_mask,
        poison_out,
        has_eb,
        stream_poisons,
        nst,
        raises,
        bqcol,
        nbq,
    }: SiftRsEngUnnestPrepMaskArgs,
) {
    unsafe {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        for w in 0..words {
            let mut m = if !src_mask.is_null() {
                *src_mask.add(w)
            } else {
                u64::MAX
            };
            if w + 1 == words && (nu & 63) != 0 {
                m &= (1u64 << (nu & 63)) - 1;
            }
            *dst_mask.add(w) = m;
        }
        if has_eb {
            for w in 0..words {
                let mut p = 0u64;
                for s in 0..(nst.max(0) as usize) {
                    p |= *(*stream_poisons.add(s)).add(w);
                }
                if !raises.is_null() {
                    for c in 0..(nbq.max(0) as usize) {
                        let col = *bqcol.add(c);
                        if col >= 0 {
                            let rp = *raises.add(col as usize);
                            if !rp.is_null() {
                                p |= *rp.add(w);
                            }
                        }
                    }
                }
                *poison_out.add(w) = p;
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsEngUnnestApplyTestsArgs {
    pub n: u32,
    pub ntests: c_int,
    pub needs: *const c_int,
    pub nullables: *const bool,
    pub flag_needed: *const bool,
    pub held: *const u64,
    pub yes_arr: *const *const u64,
    pub known_arr: *const *const u64,
    pub mask: *mut u64,
    pub flag_data: *const *mut i64,
    pub flag_valid: *const *mut u64,
}
pub unsafe fn sift_rs_eng_unnest_apply_tests(
    SiftRsEngUnnestApplyTestsArgs {
        n,
        ntests,
        needs,
        nullables,
        flag_needed,
        held,
        yes_arr,
        known_arr,
        mask,
        flag_data,
        flag_valid,
    }: SiftRsEngUnnestApplyTestsArgs,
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
            let (fd, fv) = (*flag_data.add(k), *flag_valid.add(k));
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
pub struct SiftRsEngUnnestEmitTestedArgs {
    pub n: u32,
    pub batch_max: u32,
    pub gather_none: u32,
    pub mask: *const u64,
    pub held: *const u64,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub emit_cb: unsafe extern "C" fn(ctx: *mut c_void, m: u32),
    pub heap_cb: unsafe extern "C" fn(ctx: *mut c_void, row: u32),
    pub ctx: *mut c_void,
}
impl core::fmt::Debug for SiftRsEngUnnestEmitTestedArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsEngUnnestEmitTestedArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_eng_unnest_emit_tested(
    SiftRsEngUnnestEmitTestedArgs {
        n,
        batch_max,
        gather_none,
        mask,
        held,
        pidx,
        eidx,
        emit_cb,
        heap_cb,
        ctx,
    }: SiftRsEngUnnestEmitTestedArgs,
) {
    unsafe {
        let words = ((n + 63) / 64) as usize;
        let mut m = 0u32;
        for w in 0..words {
            let mut bits = *mask.add(w) & *held.add(w);
            while bits != 0 {
                let b = bits.trailing_zeros();
                bits &= bits - 1;
                *pidx.add(m as usize) = (w as u32) * 64 + b;
                *eidx.add(m as usize) = gather_none;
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
        for w in 0..words {
            let mut bits = *mask.add(w) & !*held.add(w);
            while bits != 0 {
                let b = bits.trailing_zeros();
                bits &= bits - 1;
                heap_cb(ctx, (w as u32) * 64 + b);
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsEngUnCubeBindArgs<'a0> {
    pub rr: &'a0 SiftSrcRollupC,
    pub nel: c_int,
    pub dims_mask: u64,
    pub elem_leaf: *const c_int,
    pub elem_vtype: *const c_int,
    pub cdim_out: *mut c_int,
    pub naggs: c_int,
    pub agg_kind: *const c_int,
    pub agg_src: *const c_int,
    pub agg_slot: *const c_int,
    pub agg_is_f64: *const bool,
    pub meas_out: *mut c_int,
}
pub unsafe fn sift_rs_eng_un_cube_bind(
    SiftRsEngUnCubeBindArgs {
        rr,
        nel,
        dims_mask,
        elem_leaf,
        elem_vtype,
        cdim_out,
        naggs,
        agg_kind,
        agg_src,
        agg_slot,
        agg_is_f64,
        meas_out,
    }: SiftRsEngUnCubeBindArgs<'_>,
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
        for e in 0..(nel.max(0) as usize) {
            if ((dims_mask >> e) & 1) == 0 {
                continue;
            }
            let t = (*elem_vtype.add(e)) as u32;
            let d = find_dim(*elem_leaf.add(e));
            *cdim_out.add(e) = d;
            if d < 0
                || (t != SVEC_STRVIEW && t != SVEC_I64)
                || (!rr.dict[d as usize].is_null()) != (t == SVEC_STRVIEW)
            {
                return false;
            }
        }
        for j in 0..(naggs.max(0) as usize) {
            let kind = (*agg_kind.add(j)) as u32;
            let src = *agg_src.add(j);
            if kind == SAGG_COUNT_DISTINCT
                || (kind != SAGG_COUNT_STAR && src != SAGG_SRC_ELEM as i32)
            {
                return false;
            }
            let leaf = if kind == SAGG_COUNT_STAR {
                -1
            } else {
                *elem_leaf.add(*agg_slot.add(j) as usize)
            };
            let flt = *agg_is_f64.add(j);
            let d = if leaf >= 0 { find_dim(leaf) } else { -1 };
            let m = if leaf >= 0 { find_meas(leaf) } else { -1 };
            let slot = if kind == SAGG_COUNT_STAR {
                UN_ROWS_ONLY
            } else if kind == SAGG_COUNT && d >= 0 {
                -2 - d
            } else {
                m
            };
            *meas_out.add(j) = slot;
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
        let words = ((n + 63) / 64) as usize;
        for w in 0..words {
            let mut b = *bits.add(w);
            while b != 0 {
                let bit = b.trailing_zeros();
                b &= b - 1;
                cb(ctx, (w as u32) * 64 + bit);
            }
        }
    }
}
pub struct SiftRsEngUnnestUnionArmArgs<'a0> {
    pub in_cols: *mut SiftAggInColC,
    pub in_ncols: *mut c_int,
    pub max_cols: c_int,
    pub arm_cols: *const SiftAggInColC,
    pub arm_ncols: c_int,
    pub col_map: *mut c_int,
    pub has_elems: bool,
    pub elems_io: &'a0 mut bool,
    pub es_io: *mut SiftF1ElemSpecC,
    pub arm_es: *const SiftF1ElemSpecC,
    pub child_map: *mut c_int,
    pub path_eq: unsafe fn(*const c_void, *const c_void) -> bool,
}
impl core::fmt::Debug for SiftRsEngUnnestUnionArmArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsEngUnnestUnionArmArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_eng_unnest_union_arm(
    SiftRsEngUnnestUnionArmArgs {
        in_cols,
        in_ncols,
        max_cols,
        arm_cols,
        arm_ncols,
        col_map,
        has_elems,
        elems_io,
        es_io,
        arm_es,
        child_map,
        path_eq,
    }: SiftRsEngUnnestUnionArmArgs<'_>,
) -> bool {
    unsafe {
        let mut nc = *in_ncols;
        let mut cols_tmp = Vec::with_capacity(max_cols.max(0) as usize);
        for j in 0..(nc.max(0) as usize) {
            cols_tmp.push(*in_cols.add(j));
        }
        for (i, &c) in (opt_slice(arm_cols, arm_ncols.max(0) as usize))
            .iter()
            .enumerate()
        {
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
            *col_map.add(i) = idx;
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
            for c in 0..(ae.nchild.max(0) as usize) {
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
                *child_map.add(c) = idx;
            }
            elems = true;
        }
        for (j, col) in cols_tmp.iter().enumerate() {
            *in_cols.add(j) = *col;
        }
        *in_ncols = nc;
        *es_io = enext;
        *elems_io = elems;
        true
    }
}
pub struct SiftRsEngUnCubeRunTuplesArgs {
    pub r: *const SiftSrcRollupC,
    pub nel: c_int,
    pub dims_mask: u64,
    pub cdim: *const c_int,
    pub ev_data: *const *mut c_void,
    pub ev_valid: *const *mut u64,
    pub vec_len: u32,
    pub vec_words: usize,
    pub naggs: c_int,
    pub agg_kind: *const c_int,
    pub agg_is_f64: *const bool,
    pub meas: *const c_int,
    pub acc: *mut AggAccC,
    pub strview_cb: unsafe fn(ctx: *mut c_void, e: c_int, row: u32, dict: *const c_void, code: u32),
    pub emit_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u32),
    pub ctx: *mut c_void,
}
impl core::fmt::Debug for SiftRsEngUnCubeRunTuplesArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsEngUnCubeRunTuplesArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_eng_un_cube_run_tuples(
    SiftRsEngUnCubeRunTuplesArgs {
        r,
        nel,
        dims_mask,
        cdim,
        ev_data,
        ev_valid,
        vec_len,
        vec_words,
        naggs,
        agg_kind,
        agg_is_f64,
        meas,
        acc,
        strview_cb,
        emit_cb,
        ctx,
    }: SiftRsEngUnCubeRunTuplesArgs,
) {
    unsafe {
        let rr = &*r;
        let nel_u = nel.max(0) as usize;
        let naggs_u = naggs.max(0) as usize;
        let zero_valid = || {
            for &vp in opt_slice(ev_valid, nel_u) {
                opt_slice_mut(vp, vec_words).fill(0);
            }
        };
        zero_valid();
        let mut n = 0u32;
        for t in 0..rr.ntuples {
            let tu = t as usize;
            let cnt = *rr.count.add(tu);
            if cnt == 0 {
                continue;
            }
            for e in 0..nel_u {
                if ((dims_mask >> e) & 1) == 0 {
                    continue;
                }
                let d = (*cdim.add(e)) as usize;
                if !rr.isnull[d].is_null() && *rr.isnull[d].add(tu) != 0 {
                    continue;
                }
                let k = *rr.key[d].add(tu);
                if !rr.dict[d].is_null() {
                    strview_cb(ctx, e as i32, n, rr.dict[d].cast(), k as u32);
                } else {
                    let dp = (*ev_data.add(e)).cast::<i64>();
                    *dp.add(n as usize) = k;
                }
                let vp = *ev_valid.add(e);
                *vp.add((n >> 6) as usize) |= 1u64 << (n & 63);
            }
            for j in 0..naggs_u {
                let kind = (*agg_kind.add(j)) as u32;
                let (m, flt) = (*meas.add(j), *agg_is_f64.add(j));
                let out = acc.add((n as usize) * naggs_u + j);
                *out = AggAccC::default();
                if m == UN_ROWS_ONLY {
                    (*out).n = i64::from(cnt);
                } else if m < UN_ROWS_ONLY {
                    let dd = (-2 - m) as usize;
                    let is_n = !rr.isnull[dd].is_null() && *rr.isnull[dd].add(tu) != 0;
                    (*out).n = if is_n { 0 } else { i64::from(cnt) };
                } else {
                    let mu = m as usize;
                    let nn = i64::from(*rr.nn[mu].add(tu));
                    if kind == SAGG_COUNT {
                        (*out).n = nn;
                    } else if kind == SAGG_MIN || kind == SAGG_MAX {
                        let imin = if flt { 0 } else { *rr.min[mu].add(tu) };
                        let imax = if flt { 0 } else { *rr.max[mu].add(tu) };
                        let fmin = if flt { *rr.minf[mu].add(tu) } else { 0.0 };
                        let fmax = if flt { *rr.maxf[mu].add(tu) } else { 0.0 };
                        extreme_acc(ExtremeAccArgs {
                            is_float: flt,
                            min: kind == SAGG_MIN,
                            n: nn,
                            imin,
                            imax,
                            fmin,
                            fmax,
                            out: &mut *out,
                        });
                    } else {
                        let isum = if flt {
                            0
                        } else {
                            rr.sum[mu].cast::<i128>().add(tu).read_unaligned()
                        };
                        let fsum = if flt { *rr.sumf[mu].add(tu) } else { 0.0 };
                        sift_f1_sum_acc(flt, nn, isum, fsum, &mut *out);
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
