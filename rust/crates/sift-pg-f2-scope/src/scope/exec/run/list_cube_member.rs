use super::abi::SpecView;
use super::list_cube_dim::{
    DimValMapper, EmptyLcCtx, LcDimEmitCtx, LcDimFoldEnv, LcFoldEnv, build_lc_arm_set, emit_dim_tables,
    emit_empty_lc_if_needed, fold_dim_key, fold_plain_key, prepare_lc_dim_target, prepare_lc_run_and_dict,
};
use super::summary_read::ListScan;
use super::summary_read::{LcEmitDims, build_lc_filters, lc_check_month_buckets, lc_emit_group};
use crate::f2::scope::common::{Datum, check_interrupts_rs};
use crate::scope::exec::run::core::{bucket_ok, int_key_of};
use crate::scope::exec::run::pg::{
    child_next, child_rescan, css_meta, datum_copy, pg_mcxt_create, slot_column, type_ops,
};
use crate::scope::store::structs::ScopeHandle;
use sift_f2_agg::scope::exec::ListCubeExecTable;
use sift_f2_agg::scope::merge_lookup::{SCOPE_COL_LOOKUP, scope_col_decode};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::pg::executor::Slot;
use std::collections::HashMap;

const MAX_MEMBER_LC_MEMBERS: usize = 65_536;
const ERR_MLC_MISSING: &core::ffi::CStr = c"member list cube section is missing or incomplete";

struct DimGroup {
    vals: Vec<Datum>,
    nulls: Vec<bool>,
    members: Vec<i64>,
}

struct DimColOps {
    typlen: i16,
    typbyval: bool,
    ops: super::pg::GroupOps,
}

unsafe fn collect_member_groups(
    st: &mut ListScan<'_>,
    st_ref: &mut sift_abi::PgCustomScanState,
    sp: &crate::shared::CScopeSpec,
    ndim_cols: usize,
) -> Result<Option<Vec<DimGroup>>, SiftError> {
    unsafe {
        let mut cm = css_meta(st_ref);
        let layout = crate::scope::exec::run::abi::scope_input_layout(sp, cm.nps, -1);
        let Some(ps) = cm.child(layout.ps_member_rel) else {
            st.read.inexact = true;
            return Ok(None);
        };
        child_rescan(ps)?;

        let mut col_ops: Vec<Option<DimColOps>> = (0..ndim_cols).map(|_| None).collect();
        let mut member_groups: Vec<DimGroup> = if ndim_cols == 0 {
            vec![DimGroup { vals: Vec::new(), nulls: Vec::new(), members: Vec::new() }]
        } else {
            Vec::new()
        };
        let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut total_rows = 0usize;
        while let Some(sl) = {
            check_interrupts_rs()?;
            child_next(ps)?
        } {
            let Some(md) = sl.value(0)? else { continue };
            let mtypid = slot_column(sl, 0)?.type_id;
            total_rows += 1;
            if total_rows > MAX_MEMBER_LC_MEMBERS {
                st.read.reject(c"member list cube exceeded member bound");
                return Ok(None);
            }
            let mid = int_key_of(mtypid, md);
            if ndim_cols == 0 {
                member_groups[0].members.push(mid);
                continue;
            }
            let mut rvals = vec![0usize; ndim_cols];
            let mut rnulls = vec![false; ndim_cols];
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for j in 0..ndim_cols {
                let (value, column) = (sl.value(j + 1)?, slot_column(sl, j + 1)?);
                let (d, isnull) = (value.unwrap_or(0), value.is_none());
                let (typid, typlen, typbyval) = (column.type_id, column.size, column.by_value);
                if col_ops[j].is_none() && typid != 0 {
                    let (Some(ops), _, _) = type_ops(typid)? else {
                        st.read.inexact = true;
                        return Ok(None);
                    };
                    col_ops[j] = Some(DimColOps { typlen, typbyval, ops });
                }
                rnulls[j] = isnull;
                let part = if isnull {
                    0x9e37_79b9_7f4a_7c15u64
                } else {
                    let Some(info) = col_ops[j].as_ref() else {
                        st.read.inexact = true;
                        return Ok(None);
                    };
                    let (copied, _) = datum_copy(d, info.typbyval, info.typlen)?;
                    rvals[j] = copied;
                    u64::from(info.ops.hash(0, copied)?)
                };
                h = (h ^ part).wrapping_mul(0x100_0000_01b3);
            }
            let entry = buckets.entry(h).or_default();
            let mut matched = None;
            for &gidx in entry.iter() {
                let g = &member_groups[gidx];
                let mut eq_all = true;
                for j in 0..ndim_cols {
                    if g.nulls[j] != rnulls[j] {
                        eq_all = false;
                        break;
                    }
                    if !rnulls[j] {
                        let Some(info) = col_ops[j].as_ref() else {
                            st.read.inexact = true;
                            return Ok(None);
                        };
                        if !info.ops.equal(0, g.vals[j], rvals[j])? {
                            eq_all = false;
                            break;
                        }
                    }
                }
                if eq_all {
                    matched = Some(gidx);
                    break;
                }
            }
            if let Some(gidx) = matched {
                member_groups[gidx].members.push(mid);
            } else {
                let gidx = member_groups.len();
                member_groups.push(DimGroup { vals: rvals, nulls: rnulls, members: vec![mid] });
                entry.push(gidx);
            }
        }
        Ok(Some(member_groups))
    }
}

pub(super) fn list_cube_member_run(
    st: &mut ListScan<'_>,
    st_ref: &mut sift_abi::PgCustomScanState,
    sc: &ScopeHandle,
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = st.sp;
        if st.read.merging {
            st.read.reject(c"member list cube summary has unrefreshed overlay changes");
            return Ok(false);
        }
        if !crate::f2::scope::store::list::cube::list_cube_clean(sc) {
            st.read.reject(c"member list cube requires clean summary");
            return Ok(false);
        }
        let Some(reader) = crate::f2::scope::store::list::cube::open_list_cube(sc.meta(), true)? else {
            st.read.reject(ERR_MLC_MISSING);
            return Ok(false);
        };
        let dim_target = if sp.ngroup_dims > 0 {
            let Some(t) = prepare_lc_dim_target(st, sp, &reader)? else {
                return Ok(false);
            };
            Some(t)
        } else {
            None
        };
        let Some((setup, dict_owned)) = prepare_lc_run_and_dict(st, sp, &reader, w)? else {
            return Ok(false);
        };
        let dict: Vec<&[u8]> = dict_owned.iter().map(Vec::as_slice).collect();
        let dim_dict: Vec<&[u8]> =
            dim_target.as_ref().map_or_else(Vec::new, |t| t.dim_dict_owned.iter().map(Vec::as_slice).collect());

        let (cols, _) = SpecView::new(sp).output();
        let ndim_cols = cols
            .iter()
            .filter_map(|&c| match scope_col_decode(c) {
                Some((SCOPE_COL_LOOKUP, didx)) => Some(didx + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0);

        let work_cx = pg_mcxt_create(None, c"sift scope member list cube run")?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx.mcxt().as_ptr());
        let res = (|| -> Result<bool, SiftError> {
            let Some(member_groups) = collect_member_groups(st, st_ref, sp, ndim_cols)? else {
                return Ok(false);
            };
            let flts = build_lc_filters(sp, &dict);
            let arm_set = build_lc_arm_set(sp, &reader, &setup, &flts);
            let base_env = LcFoldEnv { sp, w, time_grain: st.read.time_grain, setup: &setup, arms: &arm_set };
            let stride = setup.aggs.len().max(1);
            let mut seen_buckets: Vec<i32> = Vec::new();
            if !w.empty {
                for dg in &member_groups {
                    if dg.members.is_empty() {
                        continue;
                    }
                    if let Some(ref target) = dim_target {
                        let env = LcDimFoldEnv {
                            base: LcFoldEnv { sp, w, time_grain: st.read.time_grain, setup: &setup, arms: &arm_set },
                            target_dim_idx: target.dim_idx,
                            dim_kind: target.dim_kind,
                            dim_dict: &dim_dict,
                        };
                        let mut mapper = DimValMapper::new(target, &dim_dict);
                        let mut tables: Vec<ListCubeExecTable> = Vec::new();
                        for &mid in &dg.members {
                            check_interrupts_rs()?;
                            st.read.keys_read += 1;
                            if !fold_dim_key(st, &reader, &env, &mut mapper, &mut tables, mid)? {
                                return Ok(false);
                            }
                        }
                        for tab in &tables {
                            if !lc_check_month_buckets(sp.by_month, &tab.keys, |b| {
                                bucket_ok(sp, st.read.time_grain, b)
                            })? {
                                st.read.inexact = true;
                                return Ok(false);
                            }
                        }
                        emit_dim_tables(
                            st_ref,
                            &tables,
                            &mapper,
                            &LcDimEmitCtx { dict: &dict, stride, lookup_vals: &dg.vals, lookup_nulls: &dg.nulls },
                            &mut seen_buckets,
                        )?;
                    } else {
                        let mut tab = ListCubeExecTable::new(stride);
                        for &mid in &dg.members {
                            check_interrupts_rs()?;
                            st.read.keys_read += 1;
                            if !fold_plain_key(st, &reader, &base_env, &mut tab, mid) {
                                return Ok(false);
                            }
                        }
                        if !lc_check_month_buckets(sp.by_month, &tab.keys, |b| bucket_ok(sp, st.read.time_grain, b))? {
                            st.read.inexact = true;
                            return Ok(false);
                        }
                        for (i, gk) in tab.keys.iter().enumerate() {
                            let dm = tab.distinct_members.get(i).map_or(0, |s| s.len() as u64);
                            lc_emit_group(
                                st_ref,
                                gk,
                                &tab.aggs[i * stride..(i + 1) * stride],
                                dm,
                                false,
                                &dict,
                                LcEmitDims { dim_out: None, lookup_vals: &dg.vals, lookup_nulls: &dg.nulls },
                            )?;
                            seen_buckets.push(gk.bucket);
                        }
                    }
                }
            }
            let dim_out = dim_target.is_some().then_some((0, true));
            let evals = vec![0usize; ndim_cols];
            let enulls = vec![true; ndim_cols];
            let ok = emit_empty_lc_if_needed(
                &EmptyLcCtx { sp, w, has_overall: arm_set.arms.iter().any(|&(_, m, _)| m == 0), stride },
                &seen_buckets,
                |b| bucket_ok(sp, st.read.time_grain, b),
                |gk, zeros| {
                    lc_emit_group(
                        st_ref,
                        gk,
                        zeros,
                        0,
                        true,
                        &dict,
                        LcEmitDims { dim_out, lookup_vals: &evals, lookup_nulls: &enulls },
                    )
                },
            )?;
            st.read.inexact |= !ok;
            Ok(ok)
        })();
        drop(_mcxt);
        drop(work_cx);
        res
    }
}
