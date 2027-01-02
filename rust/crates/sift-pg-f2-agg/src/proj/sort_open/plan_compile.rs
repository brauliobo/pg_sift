use super::plan::{
    SAGG_P_MAX, SORT_RESIDUAL_MAX_ROWS, SORT_RESIDUAL_SEL_MIN, SortPlanCtx, build_sort_query, ps_collect_varattnos,
    ps_expr_type_check, ps_op_strategy, ps_pred_implied_by, store_fields,
};
use super::spec::{FilterKey, StoredColumn};
use crate::consts::{BT_EQUAL_STRATEGY, SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::preagg::core::abi::CPgNodeView;
use crate::preagg::core::host::{
    bms_iter, pg_bms_free, pg_lappend, pg_list_len, pg_list_nth, pp_expr_commutator, pp_expr_element_type,
    pp_relation_get_descr, sift_host_current_mcxt, sift_pg_pp_node_view,
};
use crate::proj::ctx_key::sift_r3_rs_proj_pred_of_key;
use crate::proj::sort_ios::SORT_IOS_MAX;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BOOLOID;
use sift_f2_agg::scan::plan::sort_plan_residual_read_rows;
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{CSiftProjPred, CSiftProjSpec, sift_agg_proj_pick_sort};
use sift_pg_agg_plan::plan::abi::unnest::{BOOLEAN_EQUAL_OPERATOR, PARAM_EXTERN};
use sift_pg_agg_plan::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_f2_storage::storage::leaf;
crate::scan::pg_safe_fns! {
    pub(super) rel_descr(rel: &HostRel) -> Result<*const c_void, SiftError> => {
    Ok(pp_relation_get_descr(rel)?.cast())
    };
}
crate::scan::pg_safe_fns! {
    ps_node(n: Option<&sift_abi::PgNode>, strip: bool) -> CPgNodeView => {
    let mut v = CPgNodeView::default();
    {
        sift_pg_pp_node_view(n.map_or(ptr::null(), ptr::from_ref).cast(), strip, &mut v);
    }
    v
    };
}
#[inline]
fn ps_rel_var(relid: c_int, n: Option<&sift_abi::PgNode>) -> Option<(i16, u32)> {
    let v = ps_node(n, true);
    (v.kind == 5 && v.varno == relid && v.varlevelsup == 0 && v.subkind > 0).then_some((v.subkind as i16, v.typid))
}
enum QualKey {
    Reject,
    Residual,
    Key(FilterKey),
}
fn qual_key_of(ctx: &SortPlanCtx<'_>, ri: &mut sift_abi::PgNode, att_first: &[c_int]) -> Result<QualKey, SiftError> {
    unsafe {
        let mut cvf = leaf::custom_scan::ContainVolatileFunctions::new(ptr::from_mut(ri).cast());
        sift_pg_base::pg::error::pg_try(|eb| cvf.call(eb))?;
        if !cvf.flag0 {
            return Ok(QualKey::Reject);
        }
        let clause = cvf.arg0;
        let cv = ps_node(clause.cast::<sift_abi::PgNode>().as_ref(), false);
        if cv.kind == 3 {
            if cv.flag {
                return Ok(QualKey::Residual);
            }
            let Some((ha, typid)) = ps_rel_var(ctx.sh.relid, cv.inner.cast::<sift_abi::PgNode>().as_ref()) else {
                return Ok(QualKey::Residual);
            };
            let att = ctx.store_att(ha);
            if att <= 0 || att_first.get(att as usize).copied().unwrap_or(-1) < 0 {
                return Ok(QualKey::Residual);
            }
            let nf = SK_ISNULL | if cv.subkind == 0 { SK_SEARCHNULL } else { SK_SEARCHNOTNULL };
            return Ok(QualKey::Key(FilterKey {
                att,
                strategy: BT_EQUAL_STRATEGY,
                subtype: typid,
                collation: 0,
                flags: nf,
                function: 0,
                value: ptr::null_mut(),
            }));
        }
        let (opno, collid, l, r, fl, synth_bool) = if cv.kind == 5 && cv.typid == BOOLOID {
            (BOOLEAN_EQUAL_OPERATOR, 0u32, clause.cast_const(), ptr::null(), 0, true)
        } else if cv.kind == 1 && pg_list_len(cv.args.cast::<sift_abi::PgList>().as_ref()) == 2 {
            let mut l0 = pg_list_nth(cv.args.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr().cast_const();
            let mut r0 = pg_list_nth(cv.args.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr().cast_const();
            let mut op = cv.opno;
            let lv = ps_node(l0.cast::<sift_abi::PgNode>().as_ref(), false);
            let rv = ps_node(r0.cast::<sift_abi::PgNode>().as_ref(), false);
            if lv.kind == 6 && rv.kind != 6 {
                core::mem::swap(&mut l0, &mut r0);
                op = pp_expr_commutator(op)?;
            }
            (op, cv.collid, l0, r0, 0, false)
        } else if cv.kind == 2 && cv.flag && pg_list_len(cv.args.cast::<sift_abi::PgList>().as_ref()) == 2 {
            (
                cv.opno,
                cv.collid,
                pg_list_nth(cv.args.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr().cast_const(),
                pg_list_nth(cv.args.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr().cast_const(),
                SK_SEARCHARRAY,
                false,
            )
        } else {
            return Ok(QualKey::Residual);
        };
        if opno == 0 {
            return Ok(QualKey::Residual);
        }
        let (is_const, r_ok) = if synth_bool {
            (true, true)
        } else {
            let rv = ps_node(r.cast::<sift_abi::PgNode>().as_ref(), false);
            if rv.kind == 6 {
                (true, !rv.flag)
            } else if rv.kind == 7 && rv.subkind == PARAM_EXTERN {
                (false, true)
            } else {
                (false, false)
            }
        };
        if !r_ok {
            return Ok(QualKey::Residual);
        }
        let Some((ha, _)) = ps_rel_var(ctx.sh.relid, l.cast::<sift_abi::PgNode>().as_ref()) else {
            return Ok(QualKey::Residual);
        };
        let r_typid = if synth_bool {
            BOOLOID
        } else {
            let Some(ty) = ps_expr_type_check(&*r.cast(), !is_const)? else {
                return Ok(QualKey::Residual);
            };
            ty
        };
        let att = ctx.store_att(ha);
        if att <= 0 || att_first.get(att as usize).copied().unwrap_or(-1) < 0 {
            return Ok(QualKey::Residual);
        }
        let Some((st, func)) = ps_op_strategy(opno)? else {
            return Ok(QualKey::Residual);
        };
        if st == 0 || (fl != 0 && st != BT_EQUAL_STRATEGY) {
            return Ok(QualKey::Residual);
        }
        let mut sub = r_typid;
        if fl != 0 {
            sub = pp_expr_element_type(r_typid)?;
        }
        let value = r.cast_mut().cast();
        Ok(QualKey::Key(FilterKey {
            att,
            strategy: st,
            subtype: sub,
            collation: collid,
            flags: fl,
            function: func as u32,
            value,
        }))
    }
}
impl SortPlanCtx<'_> {
    pub(super) fn compile_quals(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let (natts, att_first, _, _) = store_fields(&*self.store);
            let att_first = sift_pg_base::guard::opt_slice(att_first, (natts.max(0) as usize) + 1);
            let owner_td = rel_descr(&*self.owner.cast())?;
            let mut residual: *mut c_void = ptr::null_mut();
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(self.sh.baserestrictinfo.cast()) {
                let mut accepted = false;
                match qual_key_of(self, &mut *ri, att_first)? {
                    QualKey::Reject => return Ok(false),
                    QualKey::Residual => {}
                    QualKey::Key(key) => {
                        let leaf = att_first[key.att as usize] as usize;
                        if self.kept.is_empty() || self.kept[leaf] {
                            let (scan_key, _) = key.scan_key(None)?;
                            accepted = sift_r3_rs_proj_pred_of_key(
                                &*self.store,
                                owner_td.cast::<sift_abi::PgTupleDesc>().as_ref(),
                                &scan_key,
                                &mut CSiftProjPred::default(),
                                &*sift_host_current_mcxt(),
                            )?;
                            if accepted {
                                self.spec.keys.push(key);
                            }
                        }
                    }
                }
                if !accepted {
                    if !ps_pred_implied_by(
                        self.derived.cast::<sift_abi::HostRel>().as_ref(),
                        self.ix.cast::<sift_abi::HostIndexOptInfo>().as_ref(),
                        &*ri.cast(),
                    )? {
                        residual =
                            pg_lappend(residual.cast::<sift_abi::PgList>().as_mut(), ptr::NonNull::new(ri.cast()))?
                                .map_or(ptr::null_mut(), |p| p.as_ptr().cast());
                    }
                }
            }
            if self.spec.keys.len() > SAGG_P_MAX {
                return Ok(false);
            }
            self.spec.residual = !residual.is_null();
            let mut res_sel = 1.0f64;
            if self.spec.residual {
                let mut cs = leaf::custom_scan::ClauselistSelectivity::new(
                    self.root.as_ptr().cast(),
                    residual.cast(),
                    self.rel.cast(),
                );
                sift_pg_base::pg::error::pg_try(|eb| cs.call(eb))?;
                res_sel = cs.cost0;
            }
            let (rr, ok_rr) = sort_plan_residual_read_rows(
                self.limit,
                self.sh.rows,
                self.spec.residual,
                res_sel,
                SORT_RESIDUAL_SEL_MIN,
                SORT_RESIDUAL_MAX_ROWS,
            );
            if !ok_rr {
                return Ok(false);
            }
            self.read_rows = rr;
            Ok(true)
        }
    }
    /// The stored columns of the result, if the projection has all of them.
    pub(super) fn compile_ios(&self) -> Result<Option<Vec<StoredColumn>>, SiftError> {
        if self.spec.residual {
            return Ok(None);
        }
        unsafe {
            let (need, rid) = ps_collect_varattnos(&*self.root.as_ptr().cast(), &*self.rel)?;
            let (_, att_first, _, schema) = store_fields(&*self.store);
            let cols = (*schema).cols_ptr();
            let mut stored = Vec::new();
            let mut ok = true;
            for att in bms_iter(need.cast()) {
                let ha = (att + FIRST_LOW_INVALID_HEAP_ATT) as i16;
                let sa = if ha > 0 { self.store_att(ha) } else { 0 };
                let leaf =
                    if sa > 0 { sift_pg_base::guard::opt_slice(att_first, sa as usize + 1)[sa as usize] } else { -1 };
                let mut typid = 0u32;
                if ha > 0 {
                    let mut ga = leaf::primitives::GetAtttype::new(7, rid, c_int::from(ha));
                    if let Err(e) = sift_pg_base::pg::error::pg_try(|eb| ga.call(eb)) {
                        pg_bms_free(need);
                        return Err(e);
                    }
                    typid = ga.oid0;
                }
                if leaf < 0
                    || stored.len() == SORT_IOS_MAX
                    || !sift_f2_agg::proj::sort_ios_type_ok(typid)
                    || !sift_pg_base::guard::opt_slice(self.cols.col, leaf as usize + 1)[leaf as usize].usable
                {
                    ok = false;
                    break;
                }
                if !self.ix.is_null() {
                    let cd = &sift_pg_base::guard::opt_slice(cols, leaf as usize + 1)[leaf as usize];
                    let value_lanes = if cd.lanes > 1 { cd.lanes - 1 } else { 1 };
                    if value_lanes != 1 {
                        ok = false;
                        break;
                    }
                }
                stored.push(StoredColumn { att: ha, leaf: leaf as i16 });
            }
            pg_bms_free(need);
            let columns = self.spec.order.len() + self.spec.keys.len() + stored.len();
            Ok((ok && columns <= self.sh.proj_max_cols as usize * 2).then_some(stored))
        }
    }
    pub(super) fn pick_projection(&self, preds: &[CSiftProjPred]) -> bool {
        unsafe {
            let query = build_sort_query(&self.spec, self.limit, &*self.store, preds);
            if self.spec.stored_columns().iter().any(|column| !self.kept[column.leaf as usize]) {
                return false;
            }
            let sp_ptr: *const CSiftProjSpec = &self.derived_spec;
            sift_agg_proj_pick_sort(opt_slice(&sp_ptr, 1), 1, &self.cols, &query) == 0
        }
    }
}
