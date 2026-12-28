pub(crate) mod args;
use crate::f2::scope::common::{Datum, ScopeAggAccC};
use crate::scope::exec::run::abi::{
    CSiftScopeDimExt, SCOPE_COL_KEYS, SIFT_SCOPE_DIM_JOIN_MAX_KEYS,
};
use crate::scope::exec::run::core::{
    bucket_datum, bucket_ok, int_key_datum, scope_key_datum, switch_cx,
};
use crate::scope::exec::run::dim_fetch::{
    ScopeColCheckArgs, dim_input_datum, scope_acc_datum, scope_agg_datum, scope_col_check,
};
use crate::scope::exec::run::pg::{
    list_const, list_nth, pg_mcxt_reset, pg_realloc, push_row_raw, scan_col_typid, scope_view,
    scube_copy, state_tail,
};
pub use crate::scope::exec::run::summary_read::{list_cube_run, read_summary};
use crate::shared::{
    CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC,
};
pub use args::{
    BinBandEmitLeafArgs, EmitLookupBucketArgs, EmitMapDimBucketArgs, EmitMapEachGroupArgs,
    EmitRowExtArgs,
};
use args::{EmitDimBucketRowArgs, FillCommonColArgs};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{bin_band_agg_mask, bin_band_rows};
use sift_f2_agg::scope::merge_lookup::{
    SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_KEY_REL_GROUP, SCOPE_COL_LOOKUP, SCOPE_COL_MAP_KEY,
    SCOPE_COL_MEMBER, SCOPE_COL_MONTH, SCOPE_COL_PERIOD, scope_col_decode,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_SKIP};
const SCOPE_COL_BIN_BAND: i32 = 6;
#[inline]
pub(crate) const fn mm_test(m: SiftMeasMaskC, slot: u32) -> bool {
    let w = (slot / 64) as usize;
    w < m.w.len() && ((m.w[w] >> (slot & 63)) & 1) != 0
}
pub unsafe fn dim_push_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    v: &mut [Datum],
    n: &mut [bool],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let ncols = sp.ncols.max(0) as usize;
        for (i, &ci) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            if let Some((SCOPE_COL_PERIOD, lidx)) = scope_col_decode(ci) {
                let p_list = list_nth(sp.period_labels.cast(), st.period);
                let (cv, cn) = list_const(p_list, lidx as i32);
                n[i] = cn;
                v[i] = cv;
            } else if ci == SCOPE_COL_MEMBER && !n[i] {
                let typid = scan_col_typid(st_ptr, i as i32, err);
                v[i] = int_key_datum(typid, v[i] as i64);
            } else if ci == SCOPE_COL_KEY && sp.by_member && !n[i] {
                v[i] = st.member_key_datum;
            }
        }
        push_row_raw(st_ptr, v, n, err)
    }
}
pub unsafe fn emit_zero_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    key: Datum,
    include_keys_col: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            let is_cnt = c >= 0 && {
                let k = (*sp.agg.add(c as usize)).kind;
                k == SAGG_COUNT_STAR || k == SAGG_COUNT || k == SAGG_COUNT_DISTINCT
            };
            if is_cnt || (include_keys_col && c == SCOPE_COL_KEYS) {
                v[i] = 0;
            } else if c == SCOPE_COL_KEY {
                v[i] = key;
            } else {
                n[i] = true;
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n, err)
    }
}
unsafe fn emit_dim_bucket_row(
    EmitDimBucketRowArgs {
        st_ptr,
        sp,
        sc,
        ext,
        shape,
        key,
        bucket,
        grain,
        gkey,
        grp_rep,
        ov,
        on,
        has_rows,
        aggs,
        err,
    }: EmitDimBucketRowArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            if let Some(gr) = grp_rep {
                if let Some((SCOPE_COL_MAP_KEY, mkidx)) = scope_col_decode(c) {
                    let mlist = list_nth(sp.map_slot_vals.cast(), gr);
                    let (mv, mn) = list_const(mlist, mkidx as i32);
                    n[i] = mn;
                    v[i] = mv;
                    continue;
                }
            }
            if c == SCOPE_COL_KEY || c == SCOPE_COL_MEMBER {
                v[i] = key;
            } else if c == SCOPE_COL_MONTH {
                v[i] = bucket_datum(sp, grain, bucket, err)?;
            } else if let Some((SCOPE_COL_DIM, didx)) = scope_col_decode(c) {
                if grp_rep.is_none() && ext.is_none() {
                    let dg = &*sp.dim_groups.add(didx);
                    let (dv, dn) = dim_input_datum(sc, dg.dim, dg.r#type, gkey, err)?;
                    v[i] = dv;
                    n[i] = dn;
                } else {
                    n[i] = on[didx];
                    v[i] = ov[didx];
                }
            } else if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = scope_col_decode(c) {
                if let Some(ex) = ext {
                    if !ex.cur_kr_vals.is_null() {
                        n[i] = *ex.cur_kr_nulls.add(kridx);
                        v[i] = *ex.cur_kr_vals.add(kridx);
                    }
                }
            } else if matches!(scope_col_decode(c), Some((SCOPE_COL_PERIOD, _))) {
                n[i] = false;
            } else if c >= 0 {
                let a = &*sp.agg.add(c as usize);
                let sf = if let Some(gr) = grp_rep {
                    let is_map = c < 32 && ((sp.map_agg_mask >> (c as u32)) & 1) != 0;
                    let use_att = if is_map {
                        u32::from(sp.map_slots[gr as usize])
                    } else {
                        a.arg.attno as u32
                    };
                    a.kind != SAGG_COUNT_STAR
                        && a.kind != SAGG_COUNT_DISTINCT
                        && mm_test(shape.float_meas, use_att)
                } else {
                    a.kind != SAGG_COUNT_STAR && mm_test(shape.float_meas, a.arg.attno as u32)
                };
                let (dv, dn) = scope_acc_datum(a, &aggs[c as usize], sf, has_rows, err)?;
                v[i] = dv;
                n[i] = dn;
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n, err)
    }
}
pub unsafe fn emit_row_ext(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    sc: *const sift_abi::HostScope,
    ext: Option<&CSiftScopeDimExt>,
    shape: SiftScopeShapeC,
    key: Datum,
    EmitRowExtArgs {
        bucket,
        grain,
        gkey,
        ov,
        on,
        has_rows,
        aggs,
        err,
    }: EmitRowExtArgs<'_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        emit_dim_bucket_row(EmitDimBucketRowArgs {
            st_ptr,
            sp,
            sc,
            ext,
            shape,
            key,
            bucket,
            grain,
            gkey,
            grp_rep: None,
            ov,
            on,
            has_rows,
            aggs,
            err,
        })
    }
}
pub unsafe fn emit_map_dim_bucket(
    EmitMapDimBucketArgs {
        st_ptr,
        sp,
        ext,
        shape,
        key,
        bucket,
        grain,
        grp_rep,
        ov,
        on,
        aggs,
        err,
    }: EmitMapDimBucketArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        emit_dim_bucket_row(EmitDimBucketRowArgs {
            st_ptr,
            sp,
            sc: ptr::null(),
            ext,
            shape,
            key,
            bucket,
            grain,
            gkey: 0,
            grp_rep: Some(grp_rep),
            ov,
            on,
            has_rows: true,
            aggs,
            err,
        })
    }
}
pub unsafe fn emit_lookup_bucket(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    ext: Option<&CSiftScopeDimExt>,
    key: Datum,
    grain: u32,
    float_meas: SiftMeasMaskC,
    EmitLookupBucketArgs {
        grp_rep,
        bucket,
        member_id,
        dv,
        dn,
        lv,
        ln,
        aggs,
        err,
    }: EmitLookupBucketArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            if c >= 0 {
                let a = &*sp.agg.add(c as usize);
                if a.kind == SAGG_COUNT_DISTINCT {
                    v[i] = aggs[c as usize].cnt as Datum;
                    n[i] = false;
                } else {
                    let is_map =
                        sp.map_each && c < 32 && ((sp.map_agg_mask >> (c as u32)) & 1) != 0;
                    let use_att = if is_map {
                        u32::from(sp.map_slots[grp_rep as usize])
                    } else {
                        a.arg.attno as u32
                    };
                    let sf = a.kind != SAGG_COUNT_STAR && mm_test(float_meas, use_att);
                    let (val, isnull) = scope_acc_datum(a, &aggs[c as usize], sf, true, err)?;
                    v[i] = val;
                    n[i] = isnull;
                }
                continue;
            }
            if c == SCOPE_COL_MONTH {
                v[i] = bucket_datum(sp, grain, bucket, err)?;
            } else if c == SCOPE_COL_MEMBER {
                v[i] = member_id as Datum;
            } else if c == SCOPE_COL_KEY {
                v[i] = key;
            } else if let Some((kind, idx)) = scope_col_decode(c) {
                match kind {
                    SCOPE_COL_LOOKUP => {
                        n[i] = ln[idx];
                        v[i] = lv[idx];
                    }
                    SCOPE_COL_DIM => {
                        n[i] = dn[idx];
                        v[i] = dv[idx];
                    }
                    SCOPE_COL_MAP_KEY => {
                        let mlist = list_nth(sp.map_slot_vals.cast(), grp_rep);
                        let (mv, mn) = list_const(mlist, idx as i32);
                        n[i] = mn;
                        v[i] = mv;
                    }
                    SCOPE_COL_KEY_REL_GROUP => {
                        if let Some(ex) = ext {
                            if !ex.cur_kr_vals.is_null() {
                                n[i] = *ex.cur_kr_nulls.add(idx);
                                v[i] = *ex.cur_kr_vals.add(idx);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n, err)
    }
}
unsafe fn fill_common_col(
    FillCommonColArgs {
        sp,
        grain,
        key,
        month,
        member_key_datum,
        ci,
        v,
        err,
    }: FillCommonColArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    if ci == SCOPE_COL_KEY {
        *v = if sp.by_member { member_key_datum } else { key };
    } else if ci == SCOPE_COL_MEMBER {
        *v = key;
    } else if ci == SCOPE_COL_MONTH {
        *v = unsafe { bucket_datum(sp, grain, month, err)? };
    } else {
        return Ok(false);
    }
    Ok(true)
}
pub unsafe fn bin_band_emit_leaf(
    BinBandEmitLeafArgs {
        st_ptr,
        sp,
        grain,
        key,
        month,
        l,
        map_slot_rep,
        kr_vals,
        kr_nulls,
        member_key_datum,
        err,
    }: BinBandEmitLeafArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut emitted = false;
        let ncols = sp.ncols.max(0) as usize;
        for b in 0..(sp.nbin_bands.max(0) as usize) {
            let bm = if map_slot_rep >= 0 {
                sp.bin_band_masks[b] & 31
            } else {
                sp.bin_band_masks[b]
            };
            if bin_band_rows(&l.bin_n, l.nnull, bm) == 0 {
                continue;
            }
            let mut v = vec![0usize; ncols.max(1)];
            let mut n = vec![false; ncols.max(1)];
            for (i, &ci) in sift_pg_base::guard::opt_slice(sp.col, ncols)
                .iter()
                .enumerate()
            {
                let dec = scope_col_decode(ci);
                if dec == Some((SCOPE_COL_BIN_BAND, 0)) {
                    let (bv, bn) = list_const(sp.bin_band_vals.cast(), b as i32);
                    n[i] = bn;
                    v[i] = bv;
                } else if map_slot_rep >= 0 && matches!(dec, Some((SCOPE_COL_MAP_KEY, _))) {
                    let mkidx = dec.map_or(0, |(_, idx)| idx as i32);
                    let mlist = list_nth(sp.map_slot_vals.cast(), map_slot_rep);
                    let (mv, mn) = list_const(mlist, mkidx);
                    n[i] = mn;
                    v[i] = mv;
                } else if matches!(dec, Some((SCOPE_COL_PERIOD, _))) {
                    n[i] = false;
                } else if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = dec {
                    if !kr_vals.is_null() {
                        n[i] = *kr_nulls.add(kridx);
                        v[i] = *kr_vals.add(kridx);
                    }
                } else if fill_common_col(FillCommonColArgs {
                    sp,
                    grain,
                    key,
                    month,
                    member_key_datum,
                    ci,
                    v: &mut v[i],
                    err,
                })? {
                } else if ci >= 0 {
                    let a = &*sp.agg.add(ci as usize);
                    let em = bin_band_agg_mask(bm, a.fclause, map_slot_rep, a.kind == SAGG_COUNT);
                    v[i] = bin_band_rows(&l.bin_n, l.nnull, em) as Datum;
                }
            }
            dim_push_row(st_ptr, &mut v, &mut n, err)?;
            emitted = true;
        }
        Ok(emitted)
    }
}
pub unsafe fn emit_map_each_group(
    EmitMapEachGroupArgs {
        st_ptr,
        sc,
        sp,
        w,
        grain,
        d1m,
        key,
        month,
        c,
        use_c,
        ngroups,
        grp_rep_g,
        use_attno,
        nslots_in_g,
        grp_dist_g,
        kr_vals,
        kr_nulls,
        merged_keys,
        member_key_datum,
        inexact,
        err,
    }: EmitMapEachGroupArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        if sp.nbin_bands > 0 {
            let leaf_idx = if ngroups != sp.nmap_active {
                0
            } else {
                use_attno as usize
            };
            let l = &*use_c.leaf.add(leaf_idx);
            if (l.zflags & SIFT_SLA_BINS) == 0 {
                *inexact = true;
                return Ok(false);
            }
            return bin_band_emit_leaf(BinBandEmitLeafArgs {
                st_ptr,
                sp,
                grain,
                key,
                month,
                l,
                map_slot_rep: grp_rep_g,
                kr_vals,
                kr_nulls,
                member_key_datum,
                err,
            });
        }
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &ci) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            let dec = scope_col_decode(ci);
            if let Some((SCOPE_COL_MAP_KEY, mkidx)) = dec {
                let mlist = list_nth(sp.map_slot_vals.cast(), grp_rep_g);
                let (mv, mn) = list_const(mlist, mkidx as i32);
                n[i] = mn;
                v[i] = mv;
            } else if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = dec {
                if !kr_vals.is_null() {
                    n[i] = *kr_nulls.add(kridx);
                    v[i] = *kr_vals.add(kridx);
                }
            } else if matches!(dec, Some((SCOPE_COL_PERIOD, _))) {
                n[i] = false;
            } else if ci >= 0 {
                let mut call = *sp.agg.add(ci as usize);
                let is_map = ci < 32 && ((sp.map_agg_mask >> (ci as u32)) & 1) != 0;
                let agg_c = if is_map { use_c } else { c };
                if !is_map
                    && call.kind != SAGG_COUNT_STAR
                    && (nslots_in_g > 1 || (*c.leaf.add(use_attno as usize)).nnull > 0)
                {
                    *inexact = true;
                    return Ok(false);
                }
                if is_map && call.kind == SAGG_COUNT_DISTINCT {
                    v[i] = grp_dist_g as Datum;
                    continue;
                }
                if is_map {
                    if call.kind == SAGG_COUNT_STAR {
                        call.kind = SAGG_COUNT;
                    }
                    call.arg.attno = if ngroups != sp.nmap_active {
                        0
                    } else {
                        use_attno
                    };
                }
                let (mut dval, mut is_dist) = (0u64, false);
                if !scope_col_check(ScopeColCheckArgs {
                    sc,
                    sp,
                    w,
                    grain,
                    month,
                    a: &call,
                    c: agg_c,
                    dset1_meas: d1m,
                    dval_out: &mut dval,
                    is_dist: &mut is_dist,
                    err,
                })? {
                    *inexact = true;
                    return Ok(false);
                }
                if is_dist {
                    v[i] = dval as Datum;
                } else {
                    let (dv, dn) = scope_agg_datum(&call, agg_c, err)?;
                    v[i] = dv;
                    n[i] = dn;
                }
            } else if fill_common_col(FillCommonColArgs {
                sp,
                grain,
                key,
                month,
                member_key_datum,
                ci,
                v: &mut v[i],
                err,
            })? {
            } else if ci == SCOPE_COL_KEYS {
                if (*c.leaf.add(use_attno as usize)).nnull > 0 || nslots_in_g > 1 {
                    *inexact = true;
                    return Ok(false);
                }
                v[i] = merged_keys as Datum;
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n, err)?;
        Ok(true)
    }
}
fn row_keys(
    st: &crate::scope::exec::run::abi::CScopeStateTail,
    sp: &CScopeSpec,
    c: &SiftScopeCubeAccC,
) -> i64 {
    let keys_bound = sp.key_given || sp.key_rel;
    let keys_listed = sp.key_array || sp.key_rel;
    if !sp.by_key && sp.ngroup_dims == 0 && (!keys_bound || keys_listed) {
        st.merged_keys
    } else {
        i64::from(c.row_count > 0)
    }
}
pub unsafe fn emit_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    key: Datum,
    month: i32,
    c: &SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let d1m = if !st.merge.is_null() {
            crate::f2::scope::exec::merge::sift_scope_merge_dset1_meas(st.merge.cast())
        } else if !st.sc.is_null() {
            scope_view(st.sc).dset_filter_meas
        } else {
            st.dset1_meas
        };
        if sp.map_each {
            let status = crate::f2::scope::exec::map_each::sift_rs_scope_map_each_emit(
                crate::f2::scope::exec::map_each::SiftRsScopeMapEachEmitArgs {
                    sc: st.sc,
                    sp: st.spec.cast(),
                    w: st.w_cur,
                    grain: st.time_grain,
                    d1m,
                    key,
                    month,
                    cube: c,
                    kr_vals: st.cur_kr_vals,
                    kr_nulls: st.cur_kr_nulls,
                    merged_keys: row_keys(st, sp, c),
                    member_key_datum: st.member_key_datum,
                    emit_fn: ptr::null(),
                    arg: st_ptr,
                    inexact: &mut st.inexact,
                    err: &mut *err,
                },
            );
            return if status != SiftStatus::Ok {
                Err(status)
            } else {
                Ok(())
            };
        }
        if sp.nbin_bands > 0 {
            if c.row_count == 0 {
                return Ok(());
            }
            if (sp.bin_band_meas as u32) >= u32::from(c.shape.nmeas) {
                st.inexact = true;
                return Ok(());
            }
            let l = &*c.leaf.add(sp.bin_band_meas as usize);
            if (l.zflags & SIFT_SLA_SKIP) != 0
                || ((l.zflags & SIFT_SLA_BINS) == 0 && l.nnull < c.row_count)
            {
                st.inexact = true;
                return Ok(());
            }
            let _ = bin_band_emit_leaf(BinBandEmitLeafArgs {
                st_ptr,
                sp,
                grain: st.time_grain,
                key,
                month,
                l,
                map_slot_rep: -1,
                kr_vals: st.cur_kr_vals,
                kr_nulls: st.cur_kr_nulls,
                member_key_datum: st.member_key_datum,
                err: &mut *err,
            })?;
            return Ok(());
        }
        let old = switch_cx(st.row_cx);
        let ncols = sp.ncols.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        let mut res = Ok(());
        for (i, &ci) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            let dec = scope_col_decode(ci);
            let (mut dval, mut is_dist) = (0u64, false);
            if ci >= 0 {
                let call = &*sp.agg.add(ci as usize);
                match scope_col_check(ScopeColCheckArgs {
                    sc: st.sc,
                    sp,
                    w: st.w_cur,
                    grain: st.time_grain,
                    month,
                    a: call,
                    c,
                    dset1_meas: d1m,
                    dval_out: &mut dval,
                    is_dist: &mut is_dist,
                    err: &mut *err,
                }) {
                    Ok(true) => {}
                    Ok(false) => {
                        st.inexact = true;
                        break;
                    }
                    Err(s) => {
                        res = Err(s);
                        break;
                    }
                }
            }
            if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = dec {
                if !st.cur_kr_vals.is_null() {
                    n[i] = *st.cur_kr_nulls.add(kridx);
                    v[i] = *st.cur_kr_vals.add(kridx);
                    continue;
                }
            }
            if ci == SCOPE_COL_MEMBER {
                n[i] = st.member_is_null;
                if st.member_is_null {
                    v[i] = 0;
                } else {
                    let typid = scan_col_typid(st_ptr, i as i32, err);
                    v[i] = int_key_datum(typid, key as i64);
                }
            } else if let Some((SCOPE_COL_PERIOD, lidx)) = dec {
                let p_list = list_nth(sp.period_labels.cast(), st.period);
                let (cv, cn) = list_const(p_list, lidx as i32);
                n[i] = cn;
                v[i] = cv;
            } else if is_dist {
                v[i] = dval as Datum;
            } else if ci == SCOPE_COL_KEY {
                v[i] = if sp.by_member {
                    st.member_key_datum
                } else {
                    key
                };
            } else if ci == SCOPE_COL_MONTH {
                match bucket_datum(sp, st.time_grain, month, err) {
                    Ok(bd) => v[i] = bd,
                    Err(s) => {
                        res = Err(s);
                        break;
                    }
                }
            } else if ci == SCOPE_COL_KEYS {
                v[i] = row_keys(st, sp, c) as Datum;
            } else if ci >= 0 {
                let call = &*sp.agg.add(ci as usize);
                match scope_agg_datum(call, c, &mut *err) {
                    Ok((dv, dn)) => {
                        v[i] = dv;
                        n[i] = dn;
                    }
                    Err(s) => {
                        res = Err(s);
                        break;
                    }
                }
            }
        }
        if res.is_ok() && !st.inexact {
            res = push_row_raw(st_ptr, &mut v, &mut n, err);
        }
        switch_cx(old.cast());
        if old != st.row_cx.cast() {
            pg_mcxt_reset(st.row_cx);
        }
        res
    }
}
pub unsafe fn add_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    c: &SiftScopeCubeAccC,
    key: i64,
    month: i32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        if sp.by_month && !bucket_ok(sp, st.time_grain, month, err)? {
            st.fallback =
                c"a bucket of the dates from 294277-01-01 on, which date_trunc raises on".as_ptr();
            st.inexact = true;
            return Ok(());
        }
        if st.buf_cubes {
            if (st.npending as usize) >= SIFT_SCOPE_DIM_JOIN_MAX_KEYS {
                st.inexact = true;
                return Ok(());
            }
            if st.npending == st.cap_pending {
                let new_cap = if st.cap_pending == 0 {
                    16
                } else {
                    st.cap_pending * 2
                };
                st.pcubes = pg_realloc(
                    st.pcubes.cast(),
                    new_cap as usize * size_of::<SiftScopeCubeAccC>(),
                    err,
                )?
                .cast();
                st.pkey =
                    pg_realloc(st.pkey.cast(), new_cap as usize * size_of::<i64>(), err)?.cast();
                st.pmonth =
                    pg_realloc(st.pmonth.cast(), new_cap as usize * size_of::<i32>(), err)?.cast();
                st.cap_pending = new_cap;
            }
            let idx = st.npending as usize;
            scube_copy(st.pcubes.add(idx), c);
            *st.pkey.add(idx) = key;
            *st.pmonth.add(idx) = month;
            st.npending += 1;
            return Ok(());
        }
        if !st.kr_mt.is_null() {
            if c.row_count > 0 {
                crate::check_status(crate::f2::cube::cube::sift_rs_f2a_smonth_merge_cube(
                    st.kr_mt,
                    *&raw const c.shape,
                    month,
                    c as *const SiftScopeCubeAccC,
                    ptr::null_mut(),
                    err,
                ))?;
            }
            return Ok(());
        }
        let old = switch_cx(st.row_cx);
        let res = (|| -> Result<(), SiftStatus> {
            let datum = if sp.by_member {
                key as Datum
            } else if st.emit_key {
                scope_key_datum(sp.key_type, st.km.cast(), key, err)?
            } else {
                0
            };
            if sp.nlookups > 0 {
                crate::check_status(
                    crate::f2::scope::exec::lookup_exec::sift_rs_scope_lookup_emit(
                        crate::f2::scope::exec::lookup_exec::SiftRsScopeLookupEmitArgs {
                            sp: st.spec.cast(),
                            sc: st.sc,
                            dx: (&raw const st.dx).cast(),
                            ext: (&raw const st.dim_ext),
                            cube: c,
                            key: datum,
                            bucket: month,
                            grain: st.time_grain,
                            emit_fn: ptr::null(),
                            arg: st_ptr,
                            inexact: &mut st.inexact,
                            err,
                        },
                    ),
                )?;
            } else if sp.has_dim_usage {
                let ext_p = if st.dim_ext.use_ext {
                    (&raw const st.dim_ext)
                } else {
                    ptr::null()
                };
                let g = if st.dim_ext.use_ext {
                    st.time_grain
                } else {
                    sift_f2_agg::scope::exec::GRAIN_MONTH
                };
                crate::check_status(
                    crate::f2::scope::exec::dimension_filter::sift_rs_scope_dim_emit_common(
                        crate::f2::scope::exec::dimension_filter::SiftRsScopeDimEmitCommonArgs {
                            sp: st.spec.cast(),
                            sc: st.sc,
                            dx: (&raw const st.dx).cast(),
                            ext: ext_p,
                            cube: c,
                            key: datum,
                            bucket: month,
                            grain: g,
                            emit_fn: ptr::null(),
                            arg: st_ptr,
                            inexact: &mut st.inexact,
                            err,
                        },
                    ),
                )?;
            } else if !st.merge.is_null() {
                let d1m = if !st.sc.is_null() {
                    scope_view(st.sc).dset_filter_meas
                } else {
                    -1
                };
                crate::check_status(crate::f2::scope::exec::merge::sift_rs_scope_merge_add(
                    st.merge.cast(),
                    datum,
                    month,
                    st.spec.cast(),
                    d1m,
                    c,
                    err,
                ))?;
            } else {
                emit_row(st_ptr, datum, month, c, err)?;
            }
            Ok(())
        })();
        switch_cx(old.cast());
        pg_mcxt_reset(st.row_cx);
        res
    }
}
