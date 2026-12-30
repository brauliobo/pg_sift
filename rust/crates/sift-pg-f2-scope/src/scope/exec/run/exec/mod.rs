use crate::f2::scope::common::{Datum, ScopeAggAccC};
use crate::scope::exec::run::abi::{
    CSiftScopeDimExt, SCOPE_COL_KEYS, SIFT_SCOPE_DIM_JOIN_MAX_KEYS,
};
use crate::scope::exec::run::core::{bucket_datum, bucket_ok, int_key_datum, scope_key_datum};
use crate::scope::exec::run::dim_fetch::{
    dim_input_datum, scope_acc_datum, scope_agg_datum, scope_col_check,
};
use crate::scope::exec::run::pg::{
    list_const, list_nth, pg_mcxt_reset, pg_realloc, push_row_raw, scan_col_typid, scube_copy,
    state_tail,
};
pub use crate::scope::exec::run::summary_read::{list_cube_run, read_summary};
use crate::shared::{
    CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::ptr;
use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR};
use sift_f2_agg::scope::exec::{bin_band_agg_mask, bin_band_rows};
use sift_f2_agg::scope::merge_lookup::{
    SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_KEY_REL_GROUP, SCOPE_COL_LOOKUP, SCOPE_COL_MAP_KEY,
    SCOPE_COL_MEMBER, SCOPE_COL_MONTH, SCOPE_COL_PERIOD, scope_col_decode,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_SKIP};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::scope::{SCOPE_GSET_BAND_ROLLUP, SCOPE_GSET_GRAND_TOTAL};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

const SCOPE_COL_BIN_BAND: i32 = 6;

#[inline]
pub(crate) const fn mm_test(m: SiftMeasMaskC, slot: u32) -> bool {
    let w = (slot / 64) as usize;
    w < m.w.len() && ((m.w[w] >> (slot & 63)) & 1) != 0
}

#[inline]
unsafe fn period_col_val(sp: &CScopeSpec, period: i32, lidx: usize) -> (Datum, bool) {
    if period < 0 {
        (0, true)
    } else {
        let p_list = unsafe { list_nth(sp.period_labels.cast(), period) };
        unsafe { list_const(p_list, lidx as i32) }
    }
}

pub unsafe fn dim_push_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    v: &mut [Datum],
    n: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let ncols = sp.ncols.max(0) as usize;
        for (i, &ci) in sift_pg_base::guard::opt_slice(sp.col, ncols)
            .iter()
            .enumerate()
        {
            if let Some((SCOPE_COL_PERIOD, lidx)) = scope_col_decode(ci) {
                let (cv, cn) = period_col_val(sp, st.period, lidx);
                n[i] = cn;
                v[i] = cv;
            } else if ci == SCOPE_COL_MEMBER && !n[i] {
                let typid = scan_col_typid(st_ptr, i as i32);
                v[i] = int_key_datum(typid, v[i] as i64);
            } else if ci == SCOPE_COL_KEY && sp.by_member && !n[i] {
                v[i] = st.member_key_datum;
            }
        }
        push_row_raw(st_ptr, v, n)
    }
}

pub unsafe fn emit_zero_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    key: Datum,
    include_keys_col: bool,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in opt_slice(sp.col, ncols).iter().enumerate() {
            let is_cnt = c >= 0 && {
                let k = sp_aggs[c as usize].kind;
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
        dim_push_row(st_ptr, &mut v, &mut n)
    }
}

unsafe fn emit_dim_bucket_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    sc: *const sift_abi::HostScope,
    ext: Option<&CSiftScopeDimExt>,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    gkey: i64,
    grp_rep: Option<i32>,
    ov: &[Datum],
    on: &[bool],
    has_rows: bool,
    aggs: &[ScopeAggAccC],
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let sp_dgroups = opt_slice(sp.dim_groups, sp.ngroup_dims.max(0) as usize);
        let nkr = sp.nkey_rel_groups.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in opt_slice(sp.col, ncols).iter().enumerate() {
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
                v[i] = bucket_datum(sp, grain, bucket)?;
            } else if let Some((SCOPE_COL_DIM, didx)) = scope_col_decode(c) {
                if grp_rep.is_none() && ext.is_none() {
                    let dg = &sp_dgroups[didx];
                    let (dv, dn) = dim_input_datum(sc, dg.dim, dg.r#type, gkey)?;
                    v[i] = dv;
                    n[i] = dn;
                } else {
                    n[i] = on[didx];
                    v[i] = ov[didx];
                }
            } else if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = scope_col_decode(c) {
                if let Some(ex) = ext {
                    if !ex.cur_kr_vals.is_null() {
                        n[i] = opt_slice(ex.cur_kr_nulls, nkr)[kridx];
                        v[i] = opt_slice(ex.cur_kr_vals, nkr)[kridx];
                    }
                }
            } else if matches!(scope_col_decode(c), Some((SCOPE_COL_PERIOD, _))) {
                n[i] = false;
            } else if c >= 0 {
                let a = &sp_aggs[c as usize];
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
                let (dv, dn) = scope_acc_datum(a, &aggs[c as usize], sf, has_rows)?;
                v[i] = dv;
                n[i] = dn;
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n)
    }
}

pub unsafe fn emit_row_ext(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    sc: *const sift_abi::HostScope,
    ext: Option<&CSiftScopeDimExt>,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    gkey: i64,
    ov: &[Datum],
    on: &[bool],
    has_rows: bool,
    aggs: &[ScopeAggAccC],
) -> Result<(), SiftError> {
    unsafe {
        emit_dim_bucket_row(
            st_ptr, sp, sc, ext, shape, key, bucket, grain, gkey, None, ov, on, has_rows, aggs,
        )
    }
}

pub unsafe fn emit_map_dim_bucket(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    ext: Option<&CSiftScopeDimExt>,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    grp_rep: i32,
    ov: &[Datum],
    on: &[bool],
    aggs: &[ScopeAggAccC],
) -> Result<(), SiftError> {
    unsafe {
        emit_dim_bucket_row(
            st_ptr,
            sp,
            ptr::null(),
            ext,
            shape,
            key,
            bucket,
            grain,
            0,
            Some(grp_rep),
            ov,
            on,
            true,
            aggs,
        )
    }
}

pub unsafe fn emit_lookup_bucket(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    ext: Option<&CSiftScopeDimExt>,
    key: Datum,
    grain: u32,
    float_meas: SiftMeasMaskC,
    grp_rep: i32,
    bucket: i32,
    member_id: i64,
    dv: &[Datum],
    dn: &[bool],
    lv: &[Datum],
    ln: &[bool],
    aggs: &[ScopeAggAccC],
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let nkr = sp.nkey_rel_groups.max(0) as usize;
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &c) in opt_slice(sp.col, ncols).iter().enumerate() {
            if c >= 0 {
                let a = &sp_aggs[c as usize];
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
                    let (val, isnull) = scope_acc_datum(a, &aggs[c as usize], sf, true)?;
                    v[i] = val;
                    n[i] = isnull;
                }
                continue;
            }
            if c == SCOPE_COL_MONTH {
                v[i] = bucket_datum(sp, grain, bucket)?;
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
                                n[i] = opt_slice(ex.cur_kr_nulls, nkr)[idx];
                                v[i] = opt_slice(ex.cur_kr_vals, nkr)[idx];
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n)
    }
}

unsafe fn fill_common_col(
    sp: &CScopeSpec,
    grain: u32,
    key: Datum,
    month: i32,
    member_key_datum: Datum,
    ci: i32,
    v: &mut Datum,
) -> Result<bool, SiftError> {
    if ci == SCOPE_COL_KEY {
        *v = if sp.by_member { member_key_datum } else { key };
    } else if ci == SCOPE_COL_MEMBER {
        *v = key;
    } else if ci == SCOPE_COL_MONTH {
        *v = unsafe { bucket_datum(sp, grain, month)? };
    } else {
        return Ok(false);
    }
    Ok(true)
}

pub unsafe fn bin_band_emit_total_row(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    l_opt: Option<&SiftScopeLeafAggC>,
    total_dist: u64,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let total_bm = crate::scope::exec::run::gsets::bin_band_total_mask(sp, -1);
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &ci) in opt_slice(sp.col, ncols).iter().enumerate() {
            let dec = scope_col_decode(ci);
            if dec == Some((SCOPE_COL_BIN_BAND, 0)) {
                n[i] = true;
                v[i] = 0;
            } else if matches!(dec, Some((SCOPE_COL_PERIOD, _))) {
                n[i] = false;
            } else if ci >= 0 {
                let a = &sp_aggs[ci as usize];
                if a.kind == SAGG_COUNT_DISTINCT {
                    v[i] = if l_opt.is_some() {
                        total_dist as Datum
                    } else {
                        0
                    };
                } else if let Some(l) = l_opt {
                    let em = bin_band_agg_mask(total_bm, a.fclause, -1, a.kind == SAGG_COUNT);
                    v[i] = bin_band_rows(&l.bin_n, l.nnull, em) as Datum;
                } else {
                    v[i] = 0;
                }
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n)
    }
}

pub unsafe fn bin_band_emit_leaf(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    grain: u32,
    key: Datum,
    month: i32,
    l: &SiftScopeLeafAggC,
    map_slot_rep: i32,
    kr_vals: *const Datum,
    kr_nulls: *const bool,
    member_key_datum: Datum,
    band_dist: Option<(&[u64], u64)>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut emitted = false;
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let nkr = sp.nkey_rel_groups.max(0) as usize;
        let kr_nulls_s = opt_slice(kr_nulls, nkr);
        let kr_vals_s = opt_slice(kr_vals, nkr);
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
            for (i, &ci) in opt_slice(sp.col, ncols).iter().enumerate() {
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
                    if !kr_vals_s.is_empty() {
                        n[i] = kr_nulls_s[kridx];
                        v[i] = kr_vals_s[kridx];
                    }
                } else if fill_common_col(sp, grain, key, month, member_key_datum, ci, &mut v[i])? {
                } else if ci >= 0 {
                    let a = &sp_aggs[ci as usize];
                    if a.kind == SAGG_COUNT_DISTINCT {
                        v[i] = band_dist.map_or(0, |(bd, _)| bd[b]) as Datum;
                    } else {
                        let em =
                            bin_band_agg_mask(bm, a.fclause, map_slot_rep, a.kind == SAGG_COUNT);
                        v[i] = bin_band_rows(&l.bin_n, l.nnull, em) as Datum;
                    }
                }
            }
            dim_push_row(st_ptr, &mut v, &mut n)?;
            emitted = true;
        }
        if (sp.gset_flags & SCOPE_GSET_BAND_ROLLUP) != 0 {
            let total_bm = crate::scope::exec::run::gsets::bin_band_total_mask(sp, map_slot_rep);
            if bin_band_rows(&l.bin_n, l.nnull, total_bm) > 0 {
                let total_dist = band_dist.map_or(0, |(_, td)| td);
                bin_band_emit_total_row(st_ptr, sp, Some(l), total_dist)?;
                emitted = true;
            }
        }
        if emitted && sp.gset_flags != 0 {
            crate::scope::exec::run::gsets::grand_mark_emitted();
            if sp.nperiods > 0 && (sp.gset_flags & SCOPE_GSET_GRAND_TOTAL) != 0 {
                crate::scope::exec::run::gsets::grand_record_band_leaf(l);
            }
        }
        Ok(emitted)
    }
}

pub unsafe fn emit_map_each_group(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    w: *const ScopeMonthWindowC,
    grain: u32,
    d1m: i32,
    key: Datum,
    month: i32,
    c: &SiftScopeCubeAccC,
    use_c: &SiftScopeCubeAccC,
    ngroups: i32,
    grp_rep_g: i32,
    use_attno: i32,
    nslots_in_g: i32,
    grp_dist_g: u64,
    kr_vals: *const Datum,
    kr_nulls: *const bool,
    merged_keys: i64,
    member_key_datum: Datum,
    inexact: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        if sp.nbin_bands > 0 {
            let leaf_idx = if ngroups != sp.nmap_active {
                0
            } else {
                use_attno as usize
            };
            let l = &opt_slice(use_c.leaf, leaf_idx + 1)[leaf_idx];
            if (l.zflags & SIFT_SLA_BINS) == 0 {
                *inexact = true;
                return Ok(false);
            }
            return bin_band_emit_leaf(
                st_ptr,
                sp,
                grain,
                key,
                month,
                l,
                grp_rep_g,
                kr_vals,
                kr_nulls,
                member_key_datum,
                None,
            );
        }
        let ncols = sp.ncols.max(0) as usize;
        let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let nkr = sp.nkey_rel_groups.max(0) as usize;
        let kr_nulls_s = opt_slice(kr_nulls, nkr);
        let kr_vals_s = opt_slice(kr_vals, nkr);
        let c_leaf = opt_slice(c.leaf, use_attno as usize + 1);
        let mut v = vec![0usize; ncols.max(1)];
        let mut n = vec![false; ncols.max(1)];
        for (i, &ci) in opt_slice(sp.col, ncols).iter().enumerate() {
            let dec = scope_col_decode(ci);
            if let Some((SCOPE_COL_MAP_KEY, mkidx)) = dec {
                let mlist = list_nth(sp.map_slot_vals.cast(), grp_rep_g);
                let (mv, mn) = list_const(mlist, mkidx as i32);
                n[i] = mn;
                v[i] = mv;
            } else if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = dec {
                if !kr_vals_s.is_empty() {
                    n[i] = kr_nulls_s[kridx];
                    v[i] = kr_vals_s[kridx];
                }
            } else if matches!(dec, Some((SCOPE_COL_PERIOD, _))) {
                n[i] = false;
            } else if ci >= 0 {
                let mut call = sp_aggs[ci as usize];
                let is_map = ci < 32 && ((sp.map_agg_mask >> (ci as u32)) & 1) != 0;
                let agg_c = if is_map { use_c } else { c };
                if !is_map
                    && call.kind != SAGG_COUNT_STAR
                    && (nslots_in_g > 1 || c_leaf[use_attno as usize].nnull > 0)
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
                if !scope_col_check(
                    sc,
                    sp,
                    w,
                    grain,
                    month,
                    &call,
                    agg_c,
                    d1m,
                    &mut dval,
                    &mut is_dist,
                )? {
                    *inexact = true;
                    return Ok(false);
                }
                if is_dist {
                    v[i] = dval as Datum;
                } else {
                    let (dv, dn) = scope_agg_datum(&call, agg_c)?;
                    v[i] = dv;
                    n[i] = dn;
                }
            } else if fill_common_col(sp, grain, key, month, member_key_datum, ci, &mut v[i])? {
            } else if ci == SCOPE_COL_KEYS {
                if c_leaf[use_attno as usize].nnull > 0 || nslots_in_g > 1 {
                    *inexact = true;
                    return Ok(false);
                }
                v[i] = merged_keys as Datum;
            }
        }
        dim_push_row(st_ptr, &mut v, &mut n)?;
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
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let d1m = if !st.merge.is_null() {
            crate::f2::scope::exec::merge::sift_scope_merge_dset1_meas(st.merge.cast())
        } else if !st.sc.is_null() {
            crate::f2::scope::common::ScopeViewBorrowed::from_scope(st.sc).dset_filter_meas()
        } else {
            st.dset1_meas
        };
        if sp.map_each {
            return crate::f2::scope::exec::map_each::sift_rs_scope_map_each_emit(
                st.sc,
                st.spec.cast(),
                st.w_cur,
                st.time_grain,
                d1m,
                key,
                month,
                c,
                st.cur_kr_vals,
                st.cur_kr_nulls,
                row_keys(st, sp, c),
                st.member_key_datum,
                ptr::null(),
                st_ptr,
                &mut st.inexact,
            );
        }
        if sp.nbin_bands > 0 {
            if c.row_count == 0 {
                return Ok(());
            }
            if (sp.bin_band_meas as u32) >= u32::from(c.shape.nmeas) {
                st.inexact = true;
                return Ok(());
            }
            let l = &opt_slice(c.leaf, usize::from(c.shape.nmeas))[sp.bin_band_meas as usize];
            if (l.zflags & SIFT_SLA_SKIP) != 0
                || ((l.zflags & SIFT_SLA_BINS) == 0 && l.nnull < c.row_count)
            {
                st.inexact = true;
                return Ok(());
            }
            let _ = bin_band_emit_leaf(
                st_ptr,
                sp,
                st.time_grain,
                key,
                month,
                l,
                -1,
                st.cur_kr_vals,
                st.cur_kr_nulls,
                st.member_key_datum,
                None,
            )?;
            return Ok(());
        }
        if st.period >= 0
            && sp.nperiods > 0
            && (sp.gset_flags & SCOPE_GSET_GRAND_TOTAL) != 0
            && c.row_count > 0
        {
            crate::scope::exec::run::gsets::grand_record_cube(c)?;
        }
        let reset_row = sift_pg_base::pg::mcxt_current() != st.row_cx;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
        let res = (|| -> Result<(), SiftError> {
            let ncols = sp.ncols.max(0) as usize;
            let sp_aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
            let nkr = sp.nkey_rel_groups.max(0) as usize;
            let kr_nulls_s = opt_slice(st.cur_kr_nulls, nkr);
            let kr_vals_s = opt_slice(st.cur_kr_vals, nkr);
            let mut v = vec![0usize; ncols.max(1)];
            let mut n = vec![false; ncols.max(1)];
            for (i, &ci) in opt_slice(sp.col, ncols).iter().enumerate() {
                let dec = scope_col_decode(ci);
                let (mut dval, mut is_dist) = (0u64, false);
                if ci >= 0 {
                    let call = &sp_aggs[ci as usize];
                    if !scope_col_check(
                        st.sc,
                        sp,
                        st.w_cur,
                        st.time_grain,
                        month,
                        call,
                        c,
                        d1m,
                        &mut dval,
                        &mut is_dist,
                    )? {
                        st.inexact = true;
                        return Ok(());
                    }
                }
                if let Some((SCOPE_COL_KEY_REL_GROUP, kridx)) = dec {
                    if !kr_vals_s.is_empty() {
                        n[i] = kr_nulls_s[kridx];
                        v[i] = kr_vals_s[kridx];
                        continue;
                    }
                }
                if ci == SCOPE_COL_MEMBER {
                    n[i] = st.member_is_null;
                    if st.member_is_null {
                        v[i] = 0;
                    } else {
                        let typid = scan_col_typid(st_ptr, i as i32);
                        v[i] = int_key_datum(typid, key as i64);
                    }
                } else if let Some((SCOPE_COL_PERIOD, lidx)) = dec {
                    let (cv, cn) = period_col_val(sp, st.period, lidx);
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
                    v[i] = bucket_datum(sp, st.time_grain, month)?;
                } else if ci == SCOPE_COL_KEYS {
                    v[i] = row_keys(st, sp, c) as Datum;
                } else if ci >= 0 {
                    let call = &sp_aggs[ci as usize];
                    let (dv, dn) = scope_agg_datum(call, c)?;
                    v[i] = dv;
                    n[i] = dn;
                }
            }
            push_row_raw(st_ptr, &mut v, &mut n)
        })();
        drop(_mcxt);
        if reset_row {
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
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        if sp.by_month && !bucket_ok(sp, st.time_grain, month)? {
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
                    st.cap_pending.checked_mul(2).ok_or_else(|| {
                        SiftError::oom(
                            "pending scope cube buffer capacity overflow",
                            "Reduce scope join key cardinality.",
                        )
                    })?
                };
                let cubes_bytes = sift_pg_base::pg::mem::checked_array_bytes::<SiftScopeCubeAccC>(
                    new_cap.max(1) as usize,
                )?;
                let key_bytes =
                    sift_pg_base::pg::mem::checked_array_bytes::<i64>(new_cap.max(1) as usize)?;
                let month_bytes =
                    sift_pg_base::pg::mem::checked_array_bytes::<i32>(new_cap.max(1) as usize)?;
                st.pcubes = pg_realloc(st.pcubes.cast(), cubes_bytes)?.cast();
                st.pkey = pg_realloc(st.pkey.cast(), key_bytes)?.cast();
                st.pmonth = pg_realloc(st.pmonth.cast(), month_bytes)?.cast();
                st.cap_pending = new_cap;
            }
            let idx = st.npending as usize;
            let cap = st.cap_pending as usize;
            scube_copy(&mut opt_slice_mut(st.pcubes, cap)[idx], c);
            opt_slice_mut(st.pkey, cap)[idx] = key;
            opt_slice_mut(st.pmonth, cap)[idx] = month;
            st.npending += 1;
            return Ok(());
        }
        if !st.kr_mt.is_null() {
            if c.row_count > 0 {
                crate::f2::cube::cube::sift_rs_f2a_smonth_merge_cube(
                    st.kr_mt,
                    *&raw const c.shape,
                    month,
                    c as *const SiftScopeCubeAccC,
                    ptr::null_mut(),
                )?;
            }
            return Ok(());
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
        let res = (|| -> Result<(), SiftError> {
            let datum = if sp.by_member {
                key as Datum
            } else if st.emit_key {
                scope_key_datum(sp.key_type, st.km.cast(), key)?
            } else {
                0
            };
            if sp.nlookups > 0 {
                crate::f2::scope::exec::lookup_exec::sift_rs_scope_lookup_emit(
                    st.spec.cast(),
                    st.sc,
                    (&raw const st.dx).cast(),
                    &raw const st.dim_ext,
                    c,
                    datum,
                    month,
                    st.time_grain,
                    ptr::null(),
                    st_ptr,
                    &mut st.inexact,
                )
            } else if sp.has_dim_usage {
                let ext_p = if st.dim_ext.use_ext {
                    &raw const st.dim_ext
                } else {
                    ptr::null()
                };
                let g = if st.dim_ext.use_ext {
                    st.time_grain
                } else {
                    sift_f2_agg::scope::exec::GRAIN_MONTH
                };
                crate::f2::scope::exec::dimension_filter::sift_rs_scope_dim_emit_common(
                    st.spec.cast(),
                    st.sc,
                    (&raw const st.dx).cast(),
                    ext_p,
                    c,
                    datum,
                    month,
                    g,
                    ptr::null(),
                    st_ptr,
                    &mut st.inexact,
                )
            } else if !st.merge.is_null() {
                let d1m = if !st.sc.is_null() {
                    crate::f2::scope::common::ScopeViewBorrowed::from_scope(st.sc)
                        .dset_filter_meas()
                } else {
                    -1
                };
                crate::f2::scope::exec::merge::sift_rs_scope_merge_add(
                    st.merge.cast(),
                    datum,
                    month,
                    st.spec.cast(),
                    d1m,
                    c,
                )
            } else {
                emit_row(st_ptr, datum, month, c)
            }
        })();
        drop(_mcxt);
        pg_mcxt_reset(st.row_cx);
        res
    }
}
