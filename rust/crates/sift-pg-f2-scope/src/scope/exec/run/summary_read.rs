use super::abi::{SIFT_SMETA_DUAL_EXCL, SpecView, to_f2b_span};
use super::dim_fetch::read_cube;
use super::list_cube_dim::{
    EmptyLcCtx, LcFoldEnv, build_lc_arm_set, emit_empty_lc_if_needed, fold_plain_key, list_cube_dim_run,
    next_lc_scope_key, prepare_lc_run,
};
use super::time_member::read_member;
use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeMonthTableC};
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::merge::ScopeMerge;
use crate::scope::exec::read::{AllKeys, read_merged, read_months};
use crate::scope::exec::run::core::{KrRow, bucket_datum, bucket_ok, scope_group_kr, scope_key_datum};
use crate::scope::exec::run::exec::{add_row, dim_push_row};
use crate::scope::exec::run::pg::{
    cstring_to_text, f2s_pg_datum_op, list_str, pg_mcxt_create, pg_mcxt_reset, scope_l2_find, scube_free, scube_none,
    state_tail,
};
use crate::scope::leaf::call_host_init;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::SiftScopeCubeAccC;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_f2_agg::scope::exec::{
    LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER, LC_ATT_PF_FACT_COUNT, LcAggAccC, LcFilterDescC, LcGroupKeyC,
    ListCubeExecTable, SLC_FLT_EQ, SLC_FLT_NE, SLC_FLT_ROLLUP_ARM,
};
use sift_f2_agg::scope::exec_ext::window_to_span;
use sift_f2_agg::scope::merge_lookup::{
    SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_LOOKUP, SCOPE_COL_MONTH, scope_col_decode,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;
use sift_host::SiftError;

pub(super) const SCOPE_COL_LC_STR: i32 = 7;

pub(super) fn lc_check_month_buckets(
    by_month: bool,
    keys: &[LcGroupKeyC],
    mut check: impl FnMut(i32) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    if by_month {
        for gk in keys {
            if !check(gk.bucket)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn lc_float_to_datum(val: f64, restype: Oid) -> Result<Datum, SiftError> {
    match restype {
        FLOAT8OID => Ok(val.to_bits() as Datum),
        INT8OID => Ok((val.round_ties_even() as i64) as Datum),
        INT4OID => Ok(sift_abi::datum::from_i32(val.round_ties_even() as i32)),
        INT2OID => Ok(sift_abi::datum::from_i16(val.round_ties_even() as i16)),
        FLOAT4OID | NUMERICOID => {
            let op = if restype == FLOAT4OID { 1 } else { 2 };
            call_host_init(0usize, |out, err| unsafe { f2s_pg_datum_op(op, val, 0, 0, 0, 0, 0, ptr::null(), out, err) })
        }
        _ => Ok(val.to_bits() as Datum),
    }
}
#[derive(Copy, Clone, Default)]
pub(super) struct LcEmitDims<'a> {
    pub(super) dim_out: Option<(Datum, bool)>,
    pub(super) lookup_vals: &'a [Datum],
    pub(super) lookup_nulls: &'a [bool],
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn lc_emit_group(
    st_ref: &mut sift_abi::PgCustomScanState,
    gk: &LcGroupKeyC,
    aggs: &[LcAggAccC],
    dist_mem_cnt: u64,
    is_empty_scalar: bool,
    dict: &[&[u8]],
    dims: LcEmitDims<'_>,
) -> Result<(), SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let spec_v = SpecView::new(sp);
        let aggs_sl = spec_v.aggs();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
        let res = (|| -> Result<(), SiftError> {
            let ncols = sp.ncols.max(0) as usize;
            let mut v = vec![0usize; ncols.max(1)];
            let mut n = vec![false; ncols.max(1)];
            for (i, &c) in spec_v.cols().iter().enumerate() {
                if c == SCOPE_COL_KEY {
                    v[i] = scope_key_datum(
                        sp.key_type,
                        st.km.cast::<sift_pg_base::abi::engine::CSiftKeyMap>().as_mut(),
                        gk.scope_key,
                    )?;
                } else if c == SCOPE_COL_MONTH {
                    v[i] = bucket_datum(sp, st.time_grain, gk.bucket)?;
                } else if let Some((SCOPE_COL_DIM, _)) = scope_col_decode(c) {
                    if let Some((dv, dn)) = dims.dim_out {
                        v[i] = dv;
                        n[i] = dn;
                    } else {
                        n[i] = true;
                    }
                } else if let Some((SCOPE_COL_LOOKUP, didx)) = scope_col_decode(c) {
                    if didx < dims.lookup_vals.len() && !dims.lookup_nulls[didx] {
                        v[i] = dims.lookup_vals[didx];
                    } else {
                        n[i] = true;
                    }
                } else if let Some((SCOPE_COL_LC_STR, lcs)) = scope_col_decode(c) {
                    let sid = gk.str_id[lcs];
                    if sid < 0 || (sid as usize) >= dict.len() {
                        n[i] = true;
                    } else {
                        let s = dict[sid as usize];
                        v[i] = cstring_to_text(s)?;
                    }
                } else if let Ok(ci) = usize::try_from(c)
                    && let Some(a) = aggs_sl.get(ci)
                {
                    let acc = &aggs[ci];
                    let att = a.arg.attno;
                    let is_count_out =
                        att == LC_ATT_PF_FACT_COUNT || att == LC_ATT_PF_DISTINCT_MEMBER || att >= LC_ATT_PF_BIN_BASE;
                    if att == LC_ATT_PF_DISTINCT_MEMBER {
                        v[i] = dist_mem_cnt as Datum;
                    } else if is_count_out {
                        if is_empty_scalar && a.kind == SAGG_SUM {
                            n[i] = true;
                        } else if a.restype == INT8OID {
                            v[i] = acc.cnt as Datum;
                        } else {
                            v[i] = lc_float_to_datum(acc.cnt as f64, a.restype)?;
                        }
                    } else if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_COUNT {
                        v[i] = acc.cnt as Datum;
                    } else if acc.cnt == 0 {
                        n[i] = true;
                    } else {
                        let val = match a.kind {
                            SAGG_SUM => Some(acc.sum + acc.comp),
                            SAGG_AVG => Some((acc.sum + acc.comp) / (acc.cnt as f64)),
                            SAGG_MIN => Some(acc.mn),
                            SAGG_MAX => Some(acc.mx),
                            _ => None,
                        };
                        if let Some(fv) = val {
                            v[i] = lc_float_to_datum(fv, a.restype)?;
                        } else {
                            n[i] = true;
                        }
                    }
                } else {
                    n[i] = true;
                }
            }
            dim_push_row(st_ref, &mut v, &mut n)
        })();
        drop(_mcxt);
        pg_mcxt_reset(st.row_cx);
        res
    }
}
pub(super) unsafe fn build_lc_filters(sp: &crate::shared::CScopeSpec, dict: &[&[u8]]) -> Vec<LcFilterDescC> {
    let spec = SpecView::new(sp);
    let lc_filters = spec.lc_filters();
    let values = unsafe { spec.lists() }.filter_values;
    let mut flts: Vec<LcFilterDescC> = Vec::with_capacity(lc_filters.len());
    for &lf in lc_filters {
        if lf.op == SLC_FLT_ROLLUP_ARM {
            continue;
        }
        let tid = if lf.op == SLC_FLT_EQ || lf.op == SLC_FLT_NE {
            values
                .and_then(|list| {
                    let value = unsafe { list_str(list, i32::from(lf.val_idx)) };
                    dict.iter().position(|&entry| entry == value)
                })
                .map_or(-2, |idx| idx as i32)
        } else {
            -1
        };
        flts.push(LcFilterDescC { str_idx: lf.str_idx, op: lf.op, is_where: lf.is_where != 0, target_id: tid });
    }
    flts
}
pub(super) struct ListScan<'a> {
    pub sp: &'a crate::shared::CScopeSpec,
    pub derived: Option<(&'a super::abi::CSiftScopeDerivedDim, &'a super::abi::CSiftScopeDimGroupExec)>,
    pub merging: bool,
    pub time_grain: u32,
    pub keys_read: u64,
    pub inexact: bool,
    pub fallback: Option<&'static core::ffi::CStr>,
}

impl ListScan<'_> {
    pub fn reject(&mut self, reason: &'static core::ffi::CStr) {
        self.inexact = true;
        self.fallback = Some(reason);
    }
}

pub unsafe fn list_cube_run(
    st_ref: &mut sift_abi::PgCustomScanState,
    sp: &crate::shared::CScopeSpec,
    sc: &ScopeHandle,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    let tail = unsafe { state_tail(st_ref) };
    let derived = if matches!(SpecView::new(sp).dim_groups(), [dg] if dg.join == -2) {
        unsafe { tail.dim_ext.derived.as_ref().zip(tail.dim_ext.groups.as_ref()) }
    } else {
        None
    };
    let mut scan = ListScan {
        sp,
        derived,
        merging: !tail.merge.is_null(),
        time_grain: tail.time_grain,
        keys_read: 0,
        inexact: tail.inexact,
        fallback: None,
    };
    let result = scan_list_cube(&mut scan, st_ref, sc, w, keys);
    let tail = unsafe { state_tail(st_ref) };
    tail.inexact |= scan.inexact;
    tail.keys_read += scan.keys_read;
    if let Some(msg) = scan.fallback {
        tail.fallback = msg.as_ptr();
    }
    result
}

fn scan_list_cube(
    st: &mut ListScan<'_>,
    st_ref: &mut sift_abi::PgCustomScanState,
    sc: &ScopeHandle,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    unsafe {
        let sp = st.sp;
        if sp.has_member_rel {
            return super::list_cube_member::list_cube_member_run(st, st_ref, sc, w);
        }
        if st.merging {
            st.reject(c"list cube summary has unrefreshed overlay changes");
            return Ok(false);
        }
        let clean = crate::f2::scope::store::list::cube::list_cube_clean(sc);
        let Some(reader) = crate::f2::scope::store::list::cube::open_list_cube(sc, false) else {
            st.reject(c"list cube section is missing or incomplete");
            return Ok(false);
        };
        if sp.ngroup_dims > 0 {
            return list_cube_dim_run(st, st_ref, &reader, w, keys, clean);
        }

        let setup_opt = prepare_lc_run(sp, &reader, w, &mut st.inexact, &mut st.fallback);
        let Some(setup) = setup_opt else {
            return Ok(false);
        };
        let naggs = setup.aggs.len();
        let Ok(base_dict) = reader.read_dict() else {
            st.inexact = true;
            return Ok(false);
        };
        let bound = sp.key_given || sp.key_rel;
        if !clean && !w.empty {
            if !setup.rollup_arms.is_empty()
                || (reader.groups[setup.gi].complete & 2) != 0
                || (setup.val_nn_vidx.is_some()
                    && setup
                        .aggs
                        .iter()
                        .any(|a| a.attno == LC_ATT_PF_FACT_COUNT || a.attno == LC_ATT_PF_DISTINCT_MEMBER))
            {
                st.reject(c"list cube lookup group requires clean summary");
                return Ok(false);
            }
            return super::list_cube_overlay::run_list_cube_overlay(
                st,
                st_ref,
                sc,
                &reader,
                &base_dict,
                keys,
                bound,
                setup.need_elem,
                setup.need_pf,
                setup.pf_str_mask,
                w.ranged,
                setup.t_lo,
                setup.t_hi,
                setup.is_day,
                &setup.aggs,
            );
        }
        let dict: Vec<&[u8]> = base_dict.iter().map(Vec::as_slice).collect();
        let work_cx = pg_mcxt_create(None, c"sift scope list cube run")?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx.mcxt().as_ptr());
        let res = (|| -> Result<bool, SiftError> {
            let flts = build_lc_filters(sp, &dict);
            let arm_set = build_lc_arm_set(sp, &reader, &setup, &flts);
            let env = LcFoldEnv { sp, w, time_grain: st.time_grain, setup: &setup, arms: &arm_set };
            let mut tab = ListCubeExecTable::new(naggs.max(1));
            if !w.empty {
                let niter = if bound { keys.len() } else { reader.hdr.nkeys as usize };
                for ki in 0..niter {
                    check_interrupts_rs()?;
                    let Some(sk) = next_lc_scope_key(&reader, bound, keys, ki) else {
                        st.inexact = true;
                        return Ok(false);
                    };
                    st.keys_read += 1;
                    if !fold_plain_key(st, &reader, &env, &mut tab, sk) {
                        return Ok(false);
                    }
                }
            }
            if sp.by_month {
                for gk in &tab.keys {
                    if !bucket_ok(sp, st.time_grain, gk.bucket)? {
                        st.inexact = true;
                        return Ok(false);
                    }
                }
            }
            let stride = naggs.max(1);
            let mut seen_buckets = Vec::with_capacity(tab.keys.len());
            for (i, gk) in tab.keys.iter().enumerate() {
                let dm = tab.distinct_members.get(i).map_or(0, |s| s.len() as u64);
                lc_emit_group(
                    st_ref,
                    gk,
                    &tab.aggs[i * stride..(i + 1) * stride],
                    dm,
                    false,
                    &dict,
                    LcEmitDims::default(),
                )?;
                seen_buckets.push(gk.bucket);
            }
            let ok = emit_empty_lc_if_needed(
                &EmptyLcCtx { sp, w, has_overall: arm_set.arms.iter().any(|&(_, m, _)| m == 0), stride },
                &seen_buckets,
                |b| bucket_ok(sp, st.time_grain, b),
                |gk, zeros| lc_emit_group(st_ref, gk, zeros, 0, true, &dict, LcEmitDims::default()),
            )?;
            st.inexact |= !ok;
            Ok(ok)
        })();
        drop(_mcxt);
        drop(work_cx);
        res
    }
}

unsafe fn read_key(
    st_ref: &mut sift_abi::PgCustomScanState,
    sc: &ScopeHandle,
    root: Option<&SiftScopeL2RootC>,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<(), SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        st.keys_read += 1;
        if let Some(cube) = read_cube(sc, root, key, *q, w, &mut st.inexact)? {
            add_row(st_ref, &cube, key, 0)
        } else if st.spec.as_ref().map(SpecView::new).is_some_and(|v| v.is_scalar()) {
            add_row(st_ref, &*scube_none(), 0, 0)
        } else {
            Ok(())
        }
    }
}

pub unsafe fn read_summary(
    st_ref: &mut sift_abi::PgCustomScanState,
    sc: &ScopeHandle,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let spec_v = SpecView::new(sp);
        let meta = sc.meta();
        let meta_flags = sc.meta().hdr.flags;
        let need = sc.need();
        let q = CSiftScopeQueryNeeds {
            minmax: spec_v.has_agg_kind(false),
            distinct: spec_v.has_agg_kind(true),
            dim_bins: sp.has_dim_usage && need.dim_bins,
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need,
            unfiltered_excl: sp.excl_col == 0 && (meta_flags & SIFT_SMETA_DUAL_EXCL) != 0,
            ..CSiftScopeQueryNeeds::default()
        };
        let keys_bound = sp.key_given || sp.key_rel;
        let keys_listed = sp.key_array || sp.key_rel;
        if !w.empty && (!keys_bound || !keys.is_empty()) {
            if !sc.prepare_exclusions(to_f2b_span(window_to_span(w)))? {
                st.fallback = c"the exclusion overlay exceeds its row limit".as_ptr();
                return Ok(false);
            }
        }
        if sp.nbin_bands > 0 && spec_v.has_agg_kind(true) {
            return crate::scope::exec::run::gsets::read_bin_band_distinct(st_ref, sc, w, keys);
        }
        if sp.by_member || spec_v.has_member_lookup() {
            if sp.nlookups > 0 {
                let kd = if st.emit_key && !keys.is_empty() {
                    scope_key_datum(
                        sp.key_type,
                        st.km.cast::<sift_pg_base::abi::engine::CSiftKeyMap>().as_mut(),
                        keys[0],
                    )?
                } else {
                    0
                };
                let mut fb = None;
                let ok = crate::f2::scope::exec::lookup_exec::sift_rs_scope_lookup_read_member(
                    sc,
                    sp,
                    Some(&st.dx),
                    Some(&st.dim_ext),
                    st.time_grain,
                    w,
                    if keys.is_empty() { 0 } else { keys[0] },
                    kd,
                    keys.len() as u32,
                    st_ref,
                    &mut st.keys_read,
                    &mut st.inexact,
                    &mut fb,
                )?;
                if let Some(msg) = fb {
                    st.fallback = msg.as_ptr();
                }
                return Ok(ok);
            }
            let mut rollup = SiftScopeCubeAccC::default();
            let mut has_rollup = false;
            let ok = if keys.is_empty() {
                true
            } else {
                let mut cb = |c: &SiftScopeCubeAccC, k: i64, mo: i32| add_row(&mut *st_ptr, c, k, mo);
                let mut fb = None;
                let ok = read_member(
                    sc,
                    sp,
                    st.time_grain,
                    w,
                    keys[0],
                    None,
                    if sp.member_rollup { Some(&mut rollup) } else { None },
                    if sp.member_rollup { Some(&mut has_rollup) } else { None },
                    &mut st.keys_read,
                    &mut st.inexact,
                    &mut fb,
                    &mut cb,
                )?;
                if let Some(msg) = fb {
                    st.fallback = msg.as_ptr();
                }
                ok
            };
            if ok && sp.member_rollup {
                st.member_is_null = true;
                let res = if has_rollup {
                    let r = add_row(st_ref, &rollup, 0, 0);
                    scube_free(&mut rollup);
                    r
                } else if sp.nperiods == 0 {
                    add_row(st_ref, &*scube_none(), 0, 0)
                } else {
                    Ok(())
                };
                st.member_is_null = false;
                res?;
            } else if has_rollup {
                scube_free(&mut rollup);
            }
            return Ok(ok && !st.inexact);
        }
        if sp.nkey_rel_groups > 0 && !sp.by_key {
            let nkg = sp.nkey_rel_key_groups.max(0) as usize;
            let kv_sl = crate::guard::opt_slice(st.kr_vals, keys.len());
            let kn_sl = crate::guard::opt_slice(st.kr_nulls, keys.len());
            let kr_rows: Vec<KrRow<'_>> = kv_sl
                .iter()
                .zip(kn_sl)
                .map(|(&vp, &np)| KrRow {
                    vals: crate::guard::opt_slice(vp, nkg),
                    nulls: crate::guard::opt_slice(np, nkg),
                })
                .collect();
            let groups = scope_group_kr(sp, keys, &kr_rows)?;
            let read_grp_months =
                |st_ref: &mut sift_abi::PgCustomScanState, keys: &[i64], ok: &mut bool| -> Result<(), SiftError> {
                    for &k in keys {
                        if !*ok {
                            break;
                        }
                        let r = scope_l2_find(meta, k)?;
                        *ok = read_months(st_ref, sc, r.as_ref(), k, &q, w)?;
                    }
                    Ok(())
                };
            let mut ok = true;
            for grp in groups {
                if !ok || st.inexact {
                    break;
                }
                let gv = if grp.vals.is_empty() { ptr::null_mut() } else { grp.vals.as_ptr().cast_mut() };
                let gn = if grp.nulls.is_empty() { ptr::null_mut() } else { grp.nulls.as_ptr().cast_mut() };
                st.cur_kr_vals = gv;
                st.dim_ext.cur_kr_vals = gv;
                st.cur_kr_nulls = gn;
                st.dim_ext.cur_kr_nulls = gn;
                if !sp.by_month {
                    ok = read_merged(st_ref, sc, Some(&grp.keys), &q, w)?;
                } else if sp.has_dim_usage {
                    let mut mt = SiftScopeMonthTableC::default();
                    crate::f2::cube::cube::sift_smonth_init(&raw mut mt);
                    st.kr_mt = &mut mt;
                    let run_res = read_grp_months(st_ref, &grp.keys, &mut ok);
                    st.kr_mt = ptr::null_mut();
                    let emit_res = run_res.and_then(|()| {
                        if ok && !st.inexact {
                            crate::f2::cube::cube::sift_smonth_sort(&raw const mt);
                            for i in 0..(mt.n as usize) {
                                if st.inexact {
                                    break;
                                }
                                let e = &*mt.e.add(i);
                                if e.cube.row_count > 0 {
                                    add_row(st_ref, &e.cube, 0, e.month_id)?;
                                }
                            }
                        }
                        Ok(())
                    });
                    crate::f2::cube::cube::sift_smonth_free(&raw mut mt);
                    emit_res?;
                } else {
                    let saved = st.merge;
                    let mut merge = ScopeMerge::new(st.spec.as_ref())?;
                    st.merge = &mut merge;
                    let read = read_grp_months(st_ref, &grp.keys, &mut ok);
                    st.merge = saved;
                    read?;
                    if ok && !st.inexact {
                        merge.emit(|key, month, cube, nkeys| {
                            state_tail(st_ptr).merged_keys = nkeys;
                            add_row(&mut *st_ptr, cube, key as i64, month)
                        })?;
                    }
                }
            }
            return Ok(ok && !st.inexact);
        }
        if !keys_bound && !sp.by_key {
            return read_merged(st_ref, sc, None, &q, w);
        }
        if keys_listed && !sp.by_key {
            return read_merged(st_ref, sc, Some(keys), &q, w);
        }
        if keys_bound {
            if keys.is_empty() {
                if spec_v.is_scalar() {
                    add_row(st_ref, &*scube_none(), 0, 0)?;
                }
                return Ok(!st.inexact);
            }
            let mut ok = true;
            for (i, &k) in keys.iter().enumerate() {
                let root = scope_l2_find(meta, k)?;
                if !st.kr_vals.is_null() {
                    let (kv, kn) = (*st.kr_vals.add(i), *st.kr_nulls.add(i));
                    st.cur_kr_vals = kv;
                    st.dim_ext.cur_kr_vals = kv;
                    st.cur_kr_nulls = kn;
                    st.dim_ext.cur_kr_nulls = kn;
                }
                if sp.by_month {
                    ok = ok && read_months(st_ref, sc, root.as_ref(), k, &q, w)?;
                } else {
                    read_key(st_ref, sc, root.as_ref(), k, &q, w)?;
                }
            }
            return Ok(ok && !st.inexact);
        }
        let (mut every, mut ok) = (AllKeys::new(sc), true);
        let mut root = SiftScopeL2RootC::default();
        while let Some((key, has_root)) = every.next(&mut root)? {
            let root_ref = has_root.then_some(&root);
            if sp.by_month {
                ok &= read_months(st_ref, sc, root_ref, key, &q, w)?;
            } else {
                read_key(st_ref, sc, root_ref, key, &q, w)?;
            }
        }
        Ok(ok && !st.inexact)
    }
}
