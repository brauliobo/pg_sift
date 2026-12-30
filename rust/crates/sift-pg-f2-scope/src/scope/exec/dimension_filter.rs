use crate::f2::scope::common::{
    Datum, ScopeAggAccC, ScopeAggDesc, ScopeDimFilterDesc, ScopeSpecInfo, ScopeViewBorrowed,
    SpecView, check_interrupts, pg_scope_fclause_info, pg_scope_join_filter_match, read_spec_info,
    scope_rec_size, scope_rec_view,
};
use crate::f2::scope::exec::core::sift_f2_scope_dim_set_match;
use crate::shared::{
    SiftScopeCubeAccC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeShapeC,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_KEY_REL_GROUP, SCOPE_COL_MEMBER,
    SCOPE_COL_MONTH, SCOPE_COL_PERIOD, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL,
    SIFT_SDIM_DICT, ScopeAggAccState, ScopeAggregate, ScopeDimMeasure, eval_dim_fclause_cell,
    eval_dim_filter_cell, fmix64, scope_col_decode,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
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
/// Borrowed safe view over a `PkTableView` open-addressed hash table.
struct PkTableBorrowed<'a> {
    n_out: usize,
    pk_mask: u32,
    used: &'a [u8],
    keys: &'a [i64],
    vals: &'a [Datum],
    nulls: &'a [bool],
}

impl<'a> PkTableBorrowed<'a> {
    /// Borrows slices from a raw `PkTableView` if all pointers and dimensions are valid.
    ///
    /// # Safety
    /// Non-null pointers in `v` must be valid for `(pk_mask + 1)` (or `* n_out`) entries for `'a`.
    unsafe fn from_raw(v: &'a PkTableView) -> Option<Self> {
        if v.pk_used.is_null()
            || v.pk_keys.is_null()
            || v.pk_vals.is_null()
            || v.pk_nulls.is_null()
            || v.n_out <= 0
        {
            return None;
        }
        let n_out = v.n_out as usize;
        let cap = (v.pk_mask as usize) + 1;
        let val_len = cap.checked_mul(n_out)?;
        // SAFETY: Caller guarantees arrays are sized for `cap` and `cap * n_out`.
        unsafe {
            Some(Self {
                n_out,
                pk_mask: v.pk_mask,
                used: crate::guard::opt_slice(v.pk_used, cap),
                keys: crate::guard::opt_slice(v.pk_keys, cap),
                vals: crate::guard::opt_slice(v.pk_vals, val_len),
                nulls: crate::guard::opt_slice(v.pk_nulls, val_len),
            })
        }
    }

    fn lookup(&self, pk: i64, attr_idx: i32, val_out: &mut Datum, null_out: &mut bool) -> bool {
        let Ok(attr_u) = usize::try_from(attr_idx) else {
            return false;
        };
        if attr_u >= self.n_out {
            return false;
        }
        let mut h = (c_sift_fmix64(pk as u64) as u32) & self.pk_mask;
        while self.used[h as usize] != 0 {
            if self.keys[h as usize] == pk {
                let idx = (h as usize) * self.n_out + attr_u;
                *val_out = self.vals[idx];
                *null_out = self.nulls[idx];
                return true;
            }
            h = (h + 1) & self.pk_mask;
        }
        false
    }
}

fn load_dim_filter_desc(
    spec: Option<SpecView<'_>>,
    sv: Option<&ScopeViewBorrowed<'_>>,
    dx: Option<&crate::scope::exec::run::abi::CSiftScopeDimExec>,
    f: usize,
) -> ScopeDimFilterDesc {
    spec.zip(sv)
        .and_then(|(s, v)| s.dim_filter_desc(v, dx, f))
        .unwrap_or(ScopeDimFilterDesc {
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
        })
}
struct PreparedDimEmit<'a> {
    info: &'a ScopeSpecInfo,
    dim_slot: [i32; SIFT_SCOPE_DIMS_CAP],
    max_slot: usize,
    filters: Vec<ScopeDimFilterDesc>,
    fclause_info: Vec<(i64, bool)>,
    gmetas: Vec<DimGroupMeta>,
    pk_views: Vec<Option<PkTableView>>,
}
impl<'a> PreparedDimEmit<'a> {
    unsafe fn new(
        sp: *const sift_abi::handles::SiftAggSpec,
        sc: *const HostScope,
        dx: *const u8,
        ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
        info: &'a ScopeSpecInfo,
        aggs_desc: &[ScopeAggDesc],
        dim_slot: [i32; SIFT_SCOPE_DIMS_CAP],
    ) -> Self {
        unsafe {
            let max_slot = dim_slot
                .iter()
                .copied()
                .filter(|&s| s >= 0)
                .max()
                .unwrap_or(0) as usize;
            let spec_v = SpecView::from_opaque(sp);
            let sv = (!sc.is_null()).then(|| ScopeViewBorrowed::from_scope(sc));
            let dx_ref = dx
                .cast::<crate::scope::exec::run::abi::CSiftScopeDimExec>()
                .as_ref();
            let nf = info.ndim_filters.max(0) as usize;
            let mut filters = Vec::with_capacity(nf);
            for f in 0..nf {
                filters.push(load_dim_filter_desc(spec_v, sv.as_ref(), dx_ref, f));
            }
            let mut fclause_info = Vec::with_capacity(aggs_desc.len());
            for (j, a) in aggs_desc.iter().enumerate() {
                let (mut fc_code, mut fc_missing) = (0i64, false);
                if a.fclause != 0 && !ext.is_null() {
                    pg_scope_fclause_info(ext, j as i32, &mut fc_code, &mut fc_missing);
                }
                fclause_info.push((fc_code, fc_missing));
            }
            let ngd = info.ngroup_dims.max(0) as usize;
            let mut gmetas = Vec::with_capacity(ngd);
            let mut pk_views = Vec::with_capacity(ngd);
            for s in 0..ngd {
                let mut gm = DimGroupMeta::default();
                pg_scope_dim_group_meta(sp.cast(), sc, ext, s as i32, &mut gm);
                let pkv = if gm.join >= 0 && !ext.is_null() {
                    let mut v = PkTableView::default();
                    pg_scope_pk_table_view(ext, gm.join, &mut v);
                    (!v.pk_used.is_null() && !v.pk_keys.is_null()).then_some(v)
                } else {
                    None
                };
                gmetas.push(gm);
                pk_views.push(pkv);
            }
            Self {
                info,
                dim_slot,
                max_slot,
                filters,
                fclause_info,
                gmetas,
                pk_views,
            }
        }
    }
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::host::fmix64 as c_sift_fmix64;
unsafe fn pk_lookup_view(
    v: &PkTableView,
    pk: i64,
    attr_idx: i32,
    val_out: &mut Datum,
    null_out: &mut bool,
) -> bool {
    // SAFETY: Caller guarantees `v` pointers are valid for its declared capacity.
    unsafe { PkTableBorrowed::from_raw(v) }
        .is_some_and(|tbl| tbl.lookup(pk, attr_idx, val_out, null_out))
}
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
        pk_lookup_view(&v, pk, attr_idx, val_out, null_out)
    }
}
fn eval_one_dim_filter(
    flt: &ScopeDimFilterDesc,
    keys: &[i64],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: &mut bool,
) -> bool {
    let Ok(dim_u) = usize::try_from(flt.dim) else {
        return false;
    };
    let Some(&slot_i) = dim_slot.get(dim_u) else {
        return false;
    };
    let Ok(slot) = usize::try_from(slot_i) else {
        return false;
    };
    let Some(&v) = keys.get(slot) else {
        return false;
    };
    // SAFETY: `flt.join_keys` has `join_nkeys` valid entries when non-null.
    let jkeys = unsafe { crate::guard::opt_slice(flt.join_keys, flt.join_nkeys.max(0) as usize) };
    match eval_dim_filter_cell(
        flt.op,
        flt.neg,
        flt.ival,
        flt.kind,
        v,
        flt.str_code,
        flt.str_missing,
        jkeys,
        |inex| {
            // SAFETY: `flt.set_ptr` points to a valid `SiftScopeDimSetC` for `SDFLT_IN_SET`.
            unsafe { sift_f2_scope_dim_set_match(flt.set_ptr, flt.neg, flt.kind, v, inex) }
        },
    ) {
        None => {
            *inexact = true;
            false
        }
        Some(b) => b,
    }
}
fn cell_matches_prepared(prep: &PreparedDimEmit<'_>, keys: &[i64], inexact: &mut bool) -> bool {
    for flt in &prep.filters {
        if !eval_one_dim_filter(flt, keys, &prep.dim_slot, inexact) {
            return false;
        }
    }
    true
}
pub unsafe fn sift_f2_scope_ext_cell_matches(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    dx: *const c_void,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: &mut bool,
) -> bool {
    unsafe {
        if dim_slot.is_null() || keys.is_null() {
            return false;
        }
        let spec_v = SpecView::from_opaque(sp);
        let sv = (!sc.is_null()).then(|| ScopeViewBorrowed::from_scope(sc));
        let dx_ref = dx
            .cast::<crate::scope::exec::run::abi::CSiftScopeDimExec>()
            .as_ref();
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        ds.copy_from_slice(crate::guard::opt_slice(dim_slot, SIFT_SCOPE_DIMS_CAP));
        let max_slot = ds.iter().copied().filter(|&s| s >= 0).max().unwrap_or(0) as usize;
        let key_sl = crate::guard::opt_slice(keys, max_slot + 1);
        let nf = spec_v.map_or(0, |v| v.dim_filters().len());
        for f in 0..nf {
            let flt = load_dim_filter_desc(spec_v, sv.as_ref(), dx_ref, f);
            if !eval_one_dim_filter(&flt, key_sl, &ds, inexact) {
                return false;
            }
        }
        true
    }
}
unsafe fn eval_fclause_with_info(
    sp: *const sift_abi::handles::SiftAggSpec,
    dx: *const u8,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    fc: i32,
    key_sl: &[i64],
    ds: &[i32; SIFT_SCOPE_DIMS_CAP],
    dim_kinds: &[u32; SIFT_SCOPE_DIMS_CAP],
    fc_code: i64,
    fc_missing: bool,
    inexact: &mut bool,
) -> bool {
    unsafe {
        match eval_dim_fclause_cell(
            fc,
            !ext.is_null(),
            key_sl,
            ds,
            dim_kinds,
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
unsafe fn filter_matches_prepared(
    sp: *const sift_abi::handles::SiftAggSpec,
    dx: *const u8,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    prep: &PreparedDimEmit<'_>,
    j: usize,
    fc: i32,
    keys: &[i64],
    inexact: &mut bool,
) -> bool {
    let (fc_code, fc_missing) = prep.fclause_info.get(j).copied().unwrap_or((0, false));
    unsafe {
        eval_fclause_with_info(
            sp,
            dx,
            ext,
            fc,
            keys,
            &prep.dim_slot,
            &prep.info.dim_kinds,
            fc_code,
            fc_missing,
            inexact,
        )
    }
}
pub unsafe fn sift_f2_scope_ext_filter_matches(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    j: i32,
    fc: i32,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: &mut bool,
) -> bool {
    unsafe {
        if dim_slot.is_null() {
            return false;
        }
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        ds.copy_from_slice(crate::guard::opt_slice(dim_slot, SIFT_SCOPE_DIMS_CAP));
        let max_slot = ds.iter().copied().filter(|&s| s >= 0).max().unwrap_or(0) as usize;
        let key_sl = sift_pg_base::guard::opt_slice(keys, max_slot + 1);
        let (mut fc_code, mut fc_missing) = (0i64, false);
        if !ext.is_null() {
            pg_scope_fclause_info(ext, j, &mut fc_code, &mut fc_missing);
        }
        eval_fclause_with_info(
            sp,
            dx.cast(),
            ext,
            fc,
            key_sl,
            &ds,
            &info.dim_kinds,
            fc_code,
            fc_missing,
            inexact,
        )
    }
}
unsafe fn resolve_one_dim_group(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    s: i32,
    gm: &DimGroupMeta,
    pk_view: Option<&PkTableView>,
    keys: *const i64,
    dim_slot: *const i32,
    rvals: *mut Datum,
    rnulls: *mut bool,
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if dim_slot.is_null()
            || keys.is_null()
            || rvals.is_null()
            || rnulls.is_null()
            || s < 0
            || gm.dim < 0
            || (gm.dim as usize) >= SIFT_SCOPE_DIMS_CAP
        {
            return Ok(false);
        }
        let slot_i = *dim_slot.add(gm.dim as usize);
        if slot_i < 0 {
            return Ok(false);
        }
        let slot = slot_i as usize;
        let dv = *keys.add(slot);
        let mut val: Datum = 0;
        let mut isnull = false;
        if gm.join == -2 {
            if ext.is_null() {
                return Ok(false);
            }
            pg_scope_eval_derived_dim(
                sc,
                &*ext,
                s,
                keys,
                dim_slot,
                &mut val,
                &mut isnull,
                inexact,
            )?;
            if *inexact {
                return Ok(false);
            }
        } else if gm.join < 0 {
            if gm.is_dict && dv == SIFT_SCOPE_DIM_DICT_UNSEEN {
                *inexact = true;
                return Ok(false);
            }
            pg_scope_dim_group_datum(sp.cast(), sc, s, dv, &mut val, &mut isnull)?;
        } else {
            let attr_idx = gm.attr - 2;
            let found = dv != SIFT_SCOPE_DIM_NULL
                && match pk_view {
                    Some(v) => pk_lookup_view(v, dv, attr_idx, &mut val, &mut isnull),
                    None => sift_f2_scope_ext_pk_lookup(
                        ext,
                        gm.join,
                        dv,
                        attr_idx,
                        &mut val,
                        &mut isnull,
                    ),
                };
            if !found {
                if !gm.left_join {
                    return Ok(false);
                }
                val = gm.null_val;
                isnull = gm.null_isnull;
            }
        }
        *rvals.add(s as usize) = val;
        *rnulls.add(s as usize) = isnull;
        Ok(true)
    }
}
unsafe fn resolve_dim_out_prepared(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    prep: &PreparedDimEmit<'_>,
    keys: *const i64,
    rvals: *mut Datum,
    rnulls: *mut bool,
    inexact: &mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for (s, gm) in prep.gmetas.iter().enumerate() {
            let pk_view = prep.pk_views.get(s).and_then(|v| v.as_ref());
            if !resolve_one_dim_group(
                sp,
                sc,
                ext,
                s as i32,
                gm,
                pk_view,
                keys,
                prep.dim_slot.as_ptr(),
                rvals,
                rnulls,
                inexact,
            )? {
                *ok_out = false;
                return Ok(());
            }
        }
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_resolve_dim_out(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    keys: *const i64,
    dim_slot: *const i32,
    rvals: *mut Datum,
    rnulls: *mut bool,
    inexact: &mut bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        for s in 0..info.ngroup_dims {
            let mut gm = DimGroupMeta::default();
            pg_scope_dim_group_meta(sp.cast(), sc, ext, s, &mut gm);
            if !resolve_one_dim_group(
                sp, sc, ext, s, &gm, None, keys, dim_slot, rvals, rnulls, inexact,
            )? {
                *ok_out = false;
                return Ok(());
            }
        }
        *ok_out = true;
        Ok(())
    }
}
fn ext_accumulate_aggs_prepared(
    sp: *const sift_abi::handles::SiftAggSpec,
    dx: *const u8,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    prep: &PreparedDimEmit<'_>,
    aggs_desc: &[ScopeAggDesc],
    shape: SiftScopeShapeC,
    keys: &[i64],
    cnt: u64,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    aggs_out: &mut [ScopeAggAccC],
    has_rows: &mut bool,
    inexact: &mut bool,
) {
    *has_rows = true;
    for (j, a) in aggs_desc.iter().enumerate() {
        if a.fclause != 0 {
            // SAFETY: `sp`, `dx`, `ext` are valid for this dimension-emit pass.
            let matched =
                unsafe { filter_matches_prepared(sp, dx, ext, prep, j, a.fclause, keys, inexact) };
            if *inexact {
                return;
            }
            if !matched {
                continue;
            }
        }
        let (m_nn, m_sum, m_sum_f, is_float, ext_mm, bin_cnt) =
            crate::f2::scope::exec::map_dim::extract_dim_group_meas(
                shape, gm, ge, gb, a.attno, cnt, a.kind, a.fclause, true,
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
fn find_or_insert_ext(
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ngroup_key_dims: usize,
    buckets: &mut Vec<ExtBucket>,
    ht: &mut [u32],
    vals: &[Datum],
    nulls: &[bool],
    naggs: usize,
    err: &mut SiftErrBuf,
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
        )
        .map_err(|e| crate::status_of(err, Err(e)))?
        {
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
pub unsafe fn sift_rs_scope_dim_emit_common(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        if info.map_each {
            return crate::status_of(
                err,
                crate::f2::scope::exec::map_dim::sift_rs_scope_map_dim_emit(
                    sp, sc, dx, ext, cube, key, bucket, grain, emit_fn, arg, inexact,
                ),
            );
        }
        if cube.is_null() {
            return SiftStatus::Ok;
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
                return crate::status_of(
                    err,
                    pg_scope_emit_row_ext(
                        sp.cast(),
                        sc,
                        ext,
                        c.shape,
                        key,
                        bucket,
                        grain,
                        0,
                        ptr::null(),
                        ptr::null(),
                        false,
                        zero_aggs.as_ptr(),
                        emit_fn.cast(),
                        arg,
                    ),
                );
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
        let prep = PreparedDimEmit::new(sp, sc, dx.cast(), ext, &info, &aggs_desc, dim_slot);
        let sd = &*sd_ptr;
        if sd.ngroups > 0 && sd.groups.is_null() {
            *inexact = true;
            return SiftStatus::Ok;
        }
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
                let rv_keys =
                    crate::guard::opt_slice(rv.keys, (prep.max_slot + 1).max(nk as usize));
                let matched = cell_matches_prepared(&prep, rv_keys, &mut inex);
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                if !matched {
                    continue;
                }

                ext_accumulate_aggs_prepared(
                    sp,
                    dx.cast(),
                    ext,
                    &prep,
                    &aggs_desc,
                    c.shape,
                    rv_keys,
                    rv.cnt,
                    rv.gm,
                    rv.ge,
                    rv.gb,
                    &mut single_aggs,
                    &mut single_has_rows,
                    &mut inex,
                );
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
            }
            if single_has_rows || is_scalar_no_dim {
                return crate::status_of(
                    err,
                    pg_scope_emit_row_ext(
                        sp.cast(),
                        sc,
                        ext,
                        c.shape,
                        key,
                        bucket,
                        grain,
                        0,
                        ptr::null(),
                        ptr::null(),
                        single_has_rows,
                        single_aggs.as_ptr(),
                        emit_fn.cast(),
                        arg,
                    ),
                );
            }
            return SiftStatus::Ok;
        }
        let ngd = info.ngroup_dims as usize;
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
            for gm in &prep.gmetas {
                if gm.join < 0 && gm.is_dict {
                    let Some(&dslot_i) = dim_slot.get(gm.dim as usize) else {
                        *inexact = true;
                        return SiftStatus::Ok;
                    };
                    if dslot_i < 0 {
                        *inexact = true;
                        return SiftStatus::Ok;
                    }
                    if *rv.keys.add(dslot_i as usize) == SIFT_SCOPE_DIM_DICT_UNSEEN {
                        *inexact = true;
                        return SiftStatus::Ok;
                    }
                }
            }
            let rv_keys = crate::guard::opt_slice(rv.keys, (prep.max_slot + 1).max(nk as usize));
            let b_idx = if ext.is_null() {
                let matched = cell_matches_prepared(&prep, rv_keys, &mut inex);
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                if !matched {
                    continue;
                }
                let Some(g0) = prep.gmetas.first() else {
                    *inexact = true;
                    return SiftStatus::Ok;
                };
                let Some(&dslot_i) = dim_slot.get(g0.dim as usize) else {
                    *inexact = true;
                    return SiftStatus::Ok;
                };
                if dslot_i < 0 {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                let gkey = rv_keys[dslot_i as usize];
                find_or_insert_i64(&mut buckets, &mut ht, gkey, naggs)
            } else {
                let matched = cell_matches_prepared(&prep, rv_keys, &mut inex);
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                if !matched {
                    continue;
                }
                let mut ok = false;
                if let Err(e) = resolve_dim_out_prepared(
                    sp,
                    sc,
                    ext,
                    &prep,
                    rv.keys,
                    rvals.as_mut_ptr(),
                    rnulls.as_mut_ptr(),
                    &mut inex,
                    &mut ok,
                ) {
                    return crate::status_of(err, Err(e));
                }
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
                if !ok {
                    continue;
                }
                match find_or_insert_ext(
                    ext,
                    info.ngroup_key_dims as usize,
                    &mut buckets,
                    &mut ht,
                    &rvals,
                    &rnulls,
                    naggs,
                    err,
                ) {
                    Ok(idx) => idx,
                    Err(st) => return st,
                }
            };
            let b = &mut buckets[b_idx];
            ext_accumulate_aggs_prepared(
                sp,
                dx.cast(),
                ext,
                &prep,
                &aggs_desc,
                c.shape,
                rv_keys,
                rv.cnt,
                rv.gm,
                rv.ge,
                rv.gb,
                &mut b.aggs,
                &mut b.has_rows,
                &mut inex,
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
            crate::try_status!(crate::status_of(
                err,
                pg_scope_emit_row_ext(
                    sp.cast(),
                    sc,
                    ext,
                    c.shape,
                    key,
                    bucket,
                    grain,
                    b.gkey,
                    ov_ptr,
                    on_ptr,
                    b.has_rows,
                    b.aggs.as_ptr(),
                    emit_fn.cast(),
                    arg
                )
            ));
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
    })
}
