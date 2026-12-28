use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_KEY_REL_GROUP, SCOPE_COL_MEMBER,
    SCOPE_COL_MONTH, SCOPE_COL_PERIOD, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL,
    SIFT_SDIM_DICT, ScopeAggAccState, ScopeAggregate, ScopeDimMeasure, eval_dim_fclause_cell,
    eval_dim_filter_cell, fmix64, scope_col_decode,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
struct MatchDimCellCheckInexArgs<'a0, 'a1, 'a2> {
    sp: *const c_void,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    keys: *const i64,
    dim_slot: &'a0 [i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &'a1 mut bool,
    err: &'a2 mut SiftErrBuf,
}
fn match_dim_cell_check_inex(
    MatchDimCellCheckInexArgs {
        sp,
        sc,
        dx,
        ext,
        keys,
        dim_slot,
        inexact,
        err,
    }: MatchDimCellCheckInexArgs<'_, '_, '_>,
) -> Result<Option<bool>, SiftStatus> {
    let mut inex = false;
    let matched = crate::f2::scope::exec::map_dim::match_and_resolve_dim_cell(
        crate::f2::scope::exec::map_dim::MatchAndResolveDimCellArgs {
            sp,
            sc,
            dx,
            ext,
            keys,
            dim_slot,
            resolve_out: false,
            rvals: &mut [],
            rnulls: &mut [],
            inexact: &mut inex,
            err,
        },
    )?;
    if inex {
        *inexact = true;
        return Ok(None);
    }
    Ok(Some(matched))
}
use crate::f2::scope::common::{
    Datum, ScopeAggAccC, ScopeAggDesc, ScopeDimFilterDesc, ScopeSpecInfo, check_interrupts,
    pg_scope_fclause_info, pg_scope_join_filter_match, read_dim_filter_desc, read_spec_info,
    scope_rec_size, scope_rec_view,
};
use crate::f2::scope::exec::core::sift_f2_scope_dim_set_match;
use crate::shared::{
    SiftScopeCubeAccC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeShapeC,
};
#[derive(Copy, Clone, Debug, Default)]
pub struct PkTableView {
    pub n_out: i32,
    pub pk_mask: u32,
    pub pk_used: *const u8,
    pub pk_keys: *const i64,
    pub pk_vals: *const Datum,
    pub pk_nulls: *const bool,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct DimGroupMeta {
    pub dim: i32,
    pub join: i32,
    pub attr: i32,
    pub left_join: bool,
    pub is_dict: bool,
    pub null_val: Datum,
    pub null_isnull: bool,
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::host::fmix64 as c_sift_fmix64;
pub unsafe fn sift_f2_scope_ext_pk_lookup(
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    join_idx: i32,
    pk: i64,
    attr_idx: i32,
    val_out: &mut Datum,
    null_out: &mut bool,
) -> bool {
    unsafe {
        if ext.is_null() {
            return false;
        }
        let mut v = PkTableView::default();
        pg_scope_pk_table_view(ext, join_idx, &mut v);
        if v.pk_used.is_null() || v.pk_keys.is_null() {
            return false;
        }
        let cap = (v.pk_mask as usize) + 1;
        let (used, keys) = (
            slice::from_raw_parts(v.pk_used, cap),
            slice::from_raw_parts(v.pk_keys, cap),
        );
        let mut h = (c_sift_fmix64(pk as u64) as u32) & v.pk_mask;
        while used[h as usize] != 0 {
            if keys[h as usize] == pk {
                let idx = (h as usize) * (v.n_out as usize) + (attr_idx as usize);
                *val_out = *v.pk_vals.add(idx);
                *null_out = *v.pk_nulls.add(idx);
                return true;
            }
            h = (h + 1) & v.pk_mask;
        }
        false
    }
}
pub unsafe fn sift_f2_scope_ext_cell_matches(
    sp: *const c_void,
    sc: *const HostScope,
    dx: *const c_void,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: &mut bool,
) -> bool {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp, sc, &mut info);
        for f in 0..info.ndim_filters {
            let mut flt = ScopeDimFilterDesc {
                dim: 0,
                op: 0,
                neg: false,
                ival: 0,
                kind: 0,
                str_code: 0,
                str_missing: false,
                join_keys: ptr::null(),
                join_nkeys: 0,
                set_ptr: ptr::null(),
            };
            read_dim_filter_desc(sp.cast(), sc, dx.cast(), f, &mut flt);
            let slot = (*dim_slot.add(flt.dim as usize)) as usize;
            let v = *keys.add(slot);
            let jkeys = if !flt.join_keys.is_null() && flt.join_nkeys > 0 {
                slice::from_raw_parts(flt.join_keys, flt.join_nkeys as usize)
            } else {
                &[]
            };
            let res = eval_dim_filter_cell(
                flt.op,
                flt.neg,
                flt.ival,
                flt.kind,
                v,
                flt.str_code,
                flt.str_missing,
                jkeys,
                |inex| sift_f2_scope_dim_set_match(flt.set_ptr, flt.neg, flt.kind, v, inex),
            );
            match res {
                None => {
                    *inexact = true;
                    return false;
                }
                Some(false) => return false,
                Some(true) => {}
            }
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftF2ScopeExtFilterMatchesArgs<'a0> {
    pub sp: *const c_void,
    pub sc: *const HostScope,
    pub dx: *const c_void,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub j: i32,
    pub fc: i32,
    pub keys: *const i64,
    pub dim_slot: *const i32,
    pub inexact: &'a0 mut bool,
}
pub unsafe fn sift_f2_scope_ext_filter_matches(
    SiftF2ScopeExtFilterMatchesArgs {
        sp,
        sc,
        dx,
        ext,
        j,
        fc,
        keys,
        dim_slot,
        inexact,
    }: SiftF2ScopeExtFilterMatchesArgs<'_>,
) -> bool {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp, sc, &mut info);
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        ptr::copy_nonoverlapping(dim_slot, ds.as_mut_ptr(), SIFT_SCOPE_DIMS_CAP);
        let max_slot = ds.iter().copied().filter(|&s| s >= 0).max().unwrap_or(0) as usize;
        let key_sl = slice::from_raw_parts(keys, max_slot + 1);
        let (mut fc_code, mut fc_missing) = (0i64, false);
        if !ext.is_null() {
            pg_scope_fclause_info(ext, j, &mut fc_code, &mut fc_missing);
        }
        match eval_dim_fclause_cell(
            fc,
            !ext.is_null(),
            key_sl,
            &ds,
            &info.dim_kinds,
            fc_code,
            fc_missing,
            |idx, v| pg_scope_join_filter_match(sp.cast(), dx.cast(), ext, idx as i32, v),
        ) {
            None => {
                *inexact = true;
                false
            }
            Some(b) => b,
        }
    }
}
#[derive(Debug)]
pub struct SiftRsScopeResolveDimOutArgs<'a0, 'a1> {
    pub sp: *const c_void,
    pub sc: *const HostScope,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub keys: *const i64,
    pub dim_slot: *const i32,
    pub rvals: *mut Datum,
    pub rnulls: *mut bool,
    pub inexact: &'a0 mut bool,
    pub ok_out: &'a1 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_resolve_dim_out(
    SiftRsScopeResolveDimOutArgs {
        sp,
        sc,
        ext,
        keys,
        dim_slot,
        rvals,
        rnulls,
        inexact,
        ok_out,
        err,
    }: SiftRsScopeResolveDimOutArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp, sc, &mut info);
        for s in 0..info.ngroup_dims {
            let mut gm = DimGroupMeta::default();
            pg_scope_dim_group_meta(sp.cast(), sc, ext, s, &mut gm);
            let slot = (*dim_slot.add(gm.dim as usize)) as usize;
            let dv = *keys.add(slot);
            let mut val: Datum = 0;
            let mut isnull = false;
            if gm.join == -2 {
                crate::try_status!(pg_scope_eval_derived_dim(PgScopeEvalDerivedDimArgs {
                    sc,
                    ext: &*ext,
                    slot: s,
                    keys,
                    dim_slot,
                    val_out: &mut val,
                    null_out: &mut isnull,
                    inexact,
                    err
                }));
                if *inexact {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
            } else if gm.join < 0 {
                if gm.is_dict && dv == SIFT_SCOPE_DIM_DICT_UNSEEN {
                    *inexact = true;
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                crate::try_status!(pg_scope_dim_group_datum(
                    sp.cast(),
                    sc,
                    s,
                    dv,
                    &mut val,
                    &mut isnull,
                    err
                ));
            } else {
                let attr_idx = gm.attr - 2;
                let found = dv != SIFT_SCOPE_DIM_NULL
                    && sift_f2_scope_ext_pk_lookup(
                        ext,
                        gm.join,
                        dv,
                        attr_idx,
                        &mut val,
                        &mut isnull,
                    );
                if !found {
                    if !gm.left_join {
                        *ok_out = false;
                        return SiftStatus::Ok;
                    }
                    val = gm.null_val;
                    isnull = gm.null_isnull;
                }
            }
            *rvals.add(s as usize) = val;
            *rnulls.add(s as usize) = isnull;
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub(crate) struct ExtAccumulateAggsArgs<'a1, 'a2, 'a3> {
    pub(crate) keys: *const i64,
    pub(crate) dim_slot: *const i32,
    pub(crate) cnt: u64,
    pub(crate) gm: *const SiftScopeGroupMC,
    pub(crate) ge: *const SiftScopeGroupExtC,
    pub(crate) gb: *const SiftScopeGroupBinsC,
    pub(crate) aggs_out: &'a1 mut [ScopeAggAccC],
    pub(crate) has_rows: &'a2 mut bool,
    pub(crate) inexact: &'a3 mut bool,
}
pub(crate) fn ext_accumulate_aggs(
    sp: *const c_void,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    aggs_desc: &[ScopeAggDesc],
    shape: SiftScopeShapeC,
    ExtAccumulateAggsArgs {
        keys,
        dim_slot,
        cnt,
        gm,
        ge,
        gb,
        aggs_out,
        has_rows,
        inexact,
    }: ExtAccumulateAggsArgs<'_, '_, '_>,
) {
    *has_rows = true;
    for (j, a) in aggs_desc.iter().enumerate() {
        if a.fclause != 0 {
            let matched = unsafe {
                sift_f2_scope_ext_filter_matches(SiftF2ScopeExtFilterMatchesArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    j: j as i32,
                    fc: a.fclause,
                    keys,
                    dim_slot,
                    inexact,
                })
            };
            if *inexact {
                return;
            }
            if !matched {
                continue;
            }
        }
        let (m_nn, m_sum, m_sum_f, is_float, ext_mm, bin_cnt) =
            crate::f2::scope::exec::map_dim::extract_dim_group_meas(
                crate::f2::scope::exec::map_dim::ExtractDimGroupMeasArgs {
                    shape,
                    gm,
                    ge,
                    gb,
                    use_att: a.attno,
                    cnt,
                    kind: a.kind,
                    fclause: a.fclause,
                    incl_nulls_for_bins: true,
                },
            );
        let mut st: ScopeAggAccState = aggs_out[j].to_state();
        let agg = ScopeAggregate {
            kind: a.kind,
            fclause: a.fclause,
            is_map: false,
            map_each: false,
        };
        let measure = ScopeDimMeasure {
            non_null: m_nn,
            sum: m_sum,
            sum_f: m_sum_f,
            is_float,
            minmax: ext_mm,
            bin_count: bin_cnt,
        };
        if !st.accumulate_dim_group_exact(&agg, &measure, cnt, 0) {
            *inexact = true;
            return;
        }
        aggs_out[j] = ScopeAggAccC::from_state(st);
    }
}
struct ExtBucket {
    gkey: i64,
    out_vals: Vec<Datum>,
    out_nulls: Vec<bool>,
    has_rows: bool,
    aggs: Vec<ScopeAggAccC>,
}
fn find_or_insert_i64(
    buckets: &mut Vec<ExtBucket>,
    ht: &mut [u32],
    gkey: i64,
    naggs: usize,
) -> usize {
    let mask = (ht.len() - 1) as u32;
    let mut h = (fmix64(gkey as u64) as u32) & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        if buckets[idx].gkey == gkey {
            return idx;
        }
        h = (h + 1) & mask;
    }
    let idx = buckets.len();
    buckets.push(ExtBucket {
        gkey,
        out_vals: Vec::new(),
        out_nulls: Vec::new(),
        has_rows: false,
        aggs: vec![ScopeAggAccC::default(); naggs.max(1)],
    });
    ht[h as usize] = (idx + 1) as u32;
    idx
}
struct FindOrInsertExtArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ngroup_key_dims: usize,
    buckets: &'a0 mut Vec<ExtBucket>,
    ht: &'a1 mut [u32],
    vals: &'a2 [Datum],
    nulls: &'a3 [bool],
    naggs: usize,
    err: &'a4 mut SiftErrBuf,
}
fn find_or_insert_ext(
    FindOrInsertExtArgs {
        ext,
        ngroup_key_dims,
        buckets,
        ht,
        vals,
        nulls,
        naggs,
        err,
    }: FindOrInsertExtArgs<'_, '_, '_, '_, '_>,
) -> Result<usize, SiftStatus> {
    let hash = crate::f2::scope::exec::map_dim::hash_group_datums(
        ext,
        ngroup_key_dims,
        vals,
        nulls,
        0,
        err,
    )?;
    let mask = (ht.len() - 1) as u32;
    let mut h = hash & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        let b = &buckets[idx];
        if crate::f2::scope::exec::map_dim::group_datums_eq(
            ext,
            ngroup_key_dims,
            &b.out_vals,
            &b.out_nulls,
            vals,
            nulls,
            err,
        )? {
            return Ok(idx);
        }
        h = (h + 1) & mask;
    }
    let idx = buckets.len();
    buckets.push(ExtBucket {
        gkey: 0,
        out_vals: vals.to_vec(),
        out_nulls: nulls.to_vec(),
        has_rows: false,
        aggs: vec![ScopeAggAccC::default(); naggs.max(1)],
    });
    ht[h as usize] = (idx + 1) as u32;
    Ok(idx)
}
#[derive(Debug)]
pub struct SiftRsScopeDimEmitCommonArgs<'a0, 'a1> {
    pub sp: *const c_void,
    pub sc: *mut HostScope,
    pub dx: *const c_void,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub cube: *const SiftScopeCubeAccC,
    pub key: Datum,
    pub bucket: i32,
    pub grain: u32,
    pub emit_fn: *const c_void,
    pub arg: *mut sift_abi::PgCustomScanState,
    pub inexact: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_dim_emit_common(
    SiftRsScopeDimEmitCommonArgs {
        sp,
        sc,
        dx,
        ext,
        cube,
        key,
        bucket,
        grain,
        emit_fn,
        arg,
        inexact,
        err,
    }: SiftRsScopeDimEmitCommonArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp, sc, &mut info);
        if info.map_each {
            return crate::f2::scope::exec::map_dim::sift_rs_scope_map_dim_emit(
                crate::f2::scope::exec::map_dim::SiftRsScopeMapDimEmitArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    cube,
                    key,
                    bucket,
                    grain,
                    emit_fn,
                    arg,
                    inexact,
                    err,
                },
            );
        }
        let c = &*cube;
        let naggs = info.naggs.max(0) as usize;
        let is_scalar_no_dim = !info.by_key
            && !info.by_month
            && info.ngroup_dims == 0
            && !info.grouped_const
            && info.nkey_rel_groups == 0;
        if c.row_count == 0 {
            if is_scalar_no_dim {
                let zero_aggs = vec![ScopeAggAccC::default(); naggs.max(1)];
                return pg_scope_emit_row_ext(PgScopeEmitRowExtArgs {
                    sp_p: sp.cast(),
                    sc,
                    ext_p: ext,
                    shape: c.shape,
                    key,
                    bucket,
                    grain,
                    gkey: 0,
                    ov: ptr::null(),
                    on: ptr::null(),
                    has_rows: false,
                    aggs: zero_aggs.as_ptr(),
                    _emit_fn: emit_fn,
                    arg,
                    err,
                });
            }
            return SiftStatus::Ok;
        }
        let Some((sd_ptr, nk, dim_slot, _has_dist)) =
            crate::f2::scope::exec::map_dim::setup_dim_view(sp, ext, cube)
        else {
            *inexact = true;
            return SiftStatus::Ok;
        };
        let aggs_desc = crate::f2::scope::exec::map_dim::read_aggs_desc(sp, naggs);
        let sd = &*sd_ptr;
        let rsz = scope_rec_size(&c.shape, nk);
        let mut inex = false;
        if info.ngroup_dims == 0 {
            let mut single_aggs = vec![ScopeAggAccC::default(); naggs.max(1)];
            let mut single_has_rows = false;
            for i in 0..sd.ngroups {
                if let Err(st) = check_interrupts(err) {
                    return st;
                }
                let rv = scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(i as usize * rsz), nk);
                if rv.cnt == 0 {
                    continue;
                }
                let matched = match match_dim_cell_check_inex(MatchDimCellCheckInexArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    keys: rv.keys,
                    dim_slot: &dim_slot,
                    inexact: &mut *inexact,
                    err,
                }) {
                    Ok(Some(v)) => v,
                    Ok(None) => return SiftStatus::Ok,
                    Err(st) => return st,
                };
                if !matched {
                    continue;
                }
                accum_rv_aggs(
                    sp,
                    sc,
                    dx,
                    ext,
                    (&aggs_desc, c.shape, &rv, dim_slot.as_ptr()),
                    (&mut single_aggs, &mut single_has_rows, &mut inex),
                );
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
            }
            if single_has_rows || is_scalar_no_dim {
                return pg_scope_emit_row_ext(PgScopeEmitRowExtArgs {
                    sp_p: sp.cast(),
                    sc,
                    ext_p: ext,
                    shape: c.shape,
                    key,
                    bucket,
                    grain,
                    gkey: 0,
                    ov: ptr::null(),
                    on: ptr::null(),
                    has_rows: single_has_rows,
                    aggs: single_aggs.as_ptr(),
                    _emit_fn: emit_fn,
                    arg,
                    err,
                });
            }
            return SiftStatus::Ok;
        }
        let ngd = info.ngroup_dims as usize;
        let mut gmetas = Vec::with_capacity(ngd);
        for s in 0..ngd {
            let mut gm = DimGroupMeta::default();
            pg_scope_dim_group_meta(sp.cast(), sc, ext, s as i32, &mut gm);
            gmetas.push(gm);
        }
        let mut ht_cap = 16usize;
        while ht_cap < (sd.ngroups as usize) * 2 {
            ht_cap *= 2;
        }
        let mut ht = vec![0u32; ht_cap];
        let mut buckets: Vec<ExtBucket> = Vec::with_capacity((sd.ngroups as usize).min(256));
        let mut rvals = vec![0usize; ngd];
        let mut rnulls = vec![false; ngd];
        for i in 0..sd.ngroups {
            if let Err(st) = check_interrupts(err) {
                return st;
            }
            let rv = scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(i as usize * rsz), nk);
            if rv.cnt == 0 {
                continue;
            }
            for gm in &gmetas {
                if gm.join < 0 && gm.is_dict {
                    let dslot = dim_slot[gm.dim as usize] as usize;
                    if *rv.keys.add(dslot) == SIFT_SCOPE_DIM_DICT_UNSEEN {
                        *inexact = true;
                        return SiftStatus::Ok;
                    }
                }
            }
            let b_idx = if ext.is_null() {
                match match_dim_cell_check_inex(MatchDimCellCheckInexArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    keys: rv.keys,
                    dim_slot: &dim_slot,
                    inexact: &mut *inexact,
                    err,
                }) {
                    Ok(Some(true)) => {}
                    Ok(Some(false)) => continue,
                    Ok(None) => return SiftStatus::Ok,
                    Err(st) => return st,
                }
                let dslot = dim_slot[gmetas[0].dim as usize] as usize;
                let gkey = *rv.keys.add(dslot);
                find_or_insert_i64(&mut buckets, &mut ht, gkey, naggs)
            } else {
                let ok = match crate::f2::scope::exec::map_dim::match_and_resolve_dim_cell(
                    crate::f2::scope::exec::map_dim::MatchAndResolveDimCellArgs {
                        sp,
                        sc,
                        dx,
                        ext,
                        keys: rv.keys,
                        dim_slot: &dim_slot,
                        resolve_out: true,
                        rvals: &mut rvals,
                        rnulls: &mut rnulls,
                        inexact: &mut inex,
                        err,
                    },
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                if !ok {
                    continue;
                }
                match find_or_insert_ext(FindOrInsertExtArgs {
                    ext,
                    ngroup_key_dims: info.ngroup_key_dims as usize,
                    buckets: &mut buckets,
                    ht: &mut ht,
                    vals: &rvals,
                    nulls: &rnulls,
                    naggs,
                    err,
                }) {
                    Ok(idx) => idx,
                    Err(st) => return st,
                }
            };
            let b = &mut buckets[b_idx];
            accum_rv_aggs(
                sp,
                sc,
                dx,
                ext,
                (&aggs_desc, c.shape, &rv, dim_slot.as_ptr()),
                (&mut b.aggs, &mut b.has_rows, &mut inex),
            );
            if inex {
                *inexact = true;
                return SiftStatus::Ok;
            }
        }
        for b in &buckets {
            if !b.has_rows {
                continue;
            }
            let ov_ptr = if ext.is_null() {
                ptr::null()
            } else {
                b.out_vals.as_ptr()
            };
            let on_ptr = if ext.is_null() {
                ptr::null()
            } else {
                b.out_nulls.as_ptr()
            };
            crate::try_status!(pg_scope_emit_row_ext(PgScopeEmitRowExtArgs {
                sp_p: sp.cast(),
                sc,
                ext_p: ext,
                shape: c.shape,
                key,
                bucket,
                grain,
                gkey: b.gkey,
                ov: ov_ptr,
                on: on_ptr,
                has_rows: b.has_rows,
                aggs: b.aggs.as_ptr(),
                _emit_fn: emit_fn,
                arg,
                err
            }));
        }
        let _ = (
            SCOPE_COL_KEY,
            SCOPE_COL_MONTH,
            SCOPE_COL_MEMBER,
            SCOPE_COL_DIM,
            SCOPE_COL_KEY_REL_GROUP,
            SCOPE_COL_PERIOD,
            scope_col_decode,
            SIFT_SDIM_DICT,
            SAGG_COUNT_DISTINCT,
        );
        SiftStatus::Ok
    }
}

#[inline]
unsafe fn accum_rv_aggs(
    sp: *const c_void,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    src: (
        &[ScopeAggDesc],
        SiftScopeShapeC,
        &crate::scope::common::ScopeRecView,
        *const i32,
    ),
    out: (&mut [ScopeAggAccC], &mut bool, &mut bool),
) {
    let (aggs_desc, shape, rv, dim_slot) = src;
    let (aggs_out, has_rows, inexact) = out;
    ext_accumulate_aggs(
        sp,
        sc,
        dx,
        ext,
        aggs_desc,
        shape,
        ExtAccumulateAggsArgs {
            keys: rv.keys,
            dim_slot,
            cnt: rv.cnt,
            gm: rv.gm,
            ge: rv.ge,
            gb: rv.gb,
            aggs_out,
            has_rows,
            inexact,
        },
    );
}
