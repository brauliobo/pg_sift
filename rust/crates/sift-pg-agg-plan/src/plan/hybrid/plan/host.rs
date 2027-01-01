use super::*;
use crate::hooks::pg_fields;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::{ast, hybrid};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_bm25::planner_maintenance::plan_match::match_clause;
use sift_pg_core::sys::crt::host_cb as native_ast;
impl HybPlanHost for S1HybPlanHost<'_> {
    fn shape_ok(&mut self, for_agg: bool) -> Result<(bool, i32, bool, bool), SiftError> {
        let shape = !for_agg
            || crate::plan::pb::core::plan_shape_rs(
                crate::plan::pb::host_ref(Some(self.root)),
                crate::plan::pb::host_ref(Some(self.rel)),
                crate::plan::pb::host_ref(self.out),
            )?;
        let mut ok = match self.rte {
            Some(rte) if shape => {
                crate::plan::pb::exports::sift_hybrid_par_shape_ok(self.root, self.rel, rte, for_agg)?
            }
            _ => false,
        };
        if ok {
            for score in crate::plan::hybrid::semi::score_list(self.root, self.rel)?.iter() {
                // SAFETY: each expression belongs to the relation used to collect the list.
                let sc = unsafe { hybrid::custom_scan::is_score_expr(score, self.relid) }?;
                ok &= (sc & 1) != 0 && (sc & 2) == 0;
            }
        }
        let format = crate::plan::host::snapshot::store_settings().format_version;
        Ok((ok, format as i32, self.is_partition()?, self.single_relation()))
    }
    fn rel_indexes(&mut self) -> Result<Vec<HybIndexMeta>, SiftError> {
        self.rel
            .indexlist()
            .of::<sys::IndexOptInfo>()
            .map(|index| {
                let ix = index.as_ptr().cast::<PgNode>();
                let r = hybrid::store_ops_may_own(crate::pg::opt_abi(Some(index)))?;
                Ok(HybIndexMeta {
                    ix: HybPtr(u64_p(ix)),
                    indexoid: (r.0 & 0xffff_ffff) as u32,
                    ncols: (r.0 >> 32) as i32,
                    is_text: (r.1 & 1) != 0,
                    is_col_cand: (r.1 & 2) != 0,
                })
            })
            .collect()
    }
    fn rel_restrictions(&mut self) -> Result<Vec<HybRiInfo>, SiftError> {
        self.rel
            .baserestrictinfo()
            .of::<sys::RestrictInfo>()
            .map(|restriction| {
                let ri = restriction.as_ptr().cast::<PgNode>();
                let r = hybrid::volatile(crate::pg::opt_abi(Some(restriction)), self.relid)?;
                let cl = r.0;
                let ks_arg = hybrid_key_set(restriction.clause().map(|expr| expr.node()))?;
                let is_ex = is_exists_clause(cl)?;
                Ok(HybRiInfo {
                    ri: HybPtr(u64_p(ri)),
                    clause: HybPtr(cl),
                    keyset_arg: HybPtr(ks_arg.map_or(0, |arg| u64_p(arg.as_ptr()))),
                    or_len: r.2 as usize,
                    pseudoconstant: (r.1 & 1) != 0,
                    volatile: (r.1 & 2) != 0,
                    is_or: (r.1 & 4) != 0,
                    is_keyset: ks_arg.is_some(),
                    has_score: (r.1 & 8) != 0,
                    is_exists: is_ex,
                })
            })
            .collect()
    }
    fn match_clause(
        &mut self,
        clause: HybPtr,
        text_ix: HybPtr,
    ) -> Result<Option<(HybPtr, bool, bool, bool)>, SiftError> {
        let (Some(node), Some(index)) = (unsafe { PgRef::from_raw(crate::pg::node_ptr(clause.0).cast()) }, unsafe {
            PgRef::from_raw(crate::pg::node_ptr(text_ix.0).cast())
        }) else {
            return Ok(None);
        };
        let Some(q) = match_clause(node, index)? else { return Ok(None) };
        let q = q.as_ptr().cast::<sift_abi::PgNode>();
        let rt = hybrid::const_isnull(unsafe { PgRef::from_raw(q.cast()) })? != 0;
        let is_const_nn = pg_fields::tag(q.cast_const()) == 2 && (pg_fields::const_info(q.cast_const()) >> 32) == 0;
        let hp = has_param_tree(u64_p(q))?;
        Ok(Some((HybPtr(u64_p(q)), rt, is_const_nn, hp)))
    }
    fn or_args(&mut self, clause: HybPtr) -> Result<Vec<HybPtr>, SiftError> {
        let args = crate::pg::u64_const::<sift_pg_sys::List>(native_ast::bool_args(clause.0 as *const _));
        Ok(crate::plan::host::client::list_ptrs(args.cast()).map(|p| HybPtr(u64_p(p))).collect())
    }
    fn and_conjuncts(&mut self, expr: HybPtr) -> Result<(Vec<HybPtr>, bool), SiftError> {
        let ls = if pg_fields::tag(expr.0 as *const _) == 6 && native_ast::bool_kind(expr.0 as *const _) == 0 {
            crate::pg::u64_const::<sift_pg_sys::List>(native_ast::bool_args(expr.0 as *const _))
        } else {
            crate::pg::u64_const::<sift_pg_sys::List>(ast::single_item_list(expr.0)?)
        };
        let iter = crate::plan::host::client::list_ptrs(ls.cast());
        let mut out = Vec::with_capacity(iter.len());
        let mut any_bad = false;
        for c in iter {
            out.push(HybPtr(u64_p(c)));
            any_bad |= hybrid::mutable(unsafe { PgRef::from_raw(c) }, self.relid)? != 0;
        }
        Ok((out, any_bad))
    }
    fn open_table_store(&mut self) -> Result<(bool, u32), SiftError> {
        let r = hybrid::rte_relid(crate::pg::opt_abi(self.rte), Some(self.scratch))?;
        self.is_table = (r.0 & 1) != 0;
        self.numeric_keys = (r.0 & 2) != 0;
        self.tbl_relid = r.1 as u32;
        Ok((self.is_table, self.tbl_relid))
    }
    fn open_col_index(&mut self, ix: HybPtr) -> Result<HybPtr, SiftError> {
        let oid = hybrid::store_ops_may_own(unsafe { PgRef::from_raw(crate::pg::node_ptr(ix.0)) })?.0 & 0xffff_ffff;
        Ok(HybPtr(u64_p(star_leaves::index_open(oid)?.0.node().as_ptr())))
    }
    fn close_col_index(&mut self, rel: HybPtr) -> Result<(), SiftError> {
        let _ = star_leaves::index_close(unsafe { PgRef::from_raw(crate::pg::node_ptr(rel.0)) })?;
        Ok(())
    }
    fn count_held_vars(
        &mut self,
        col_ix: HybPtr,
        colrel: HybPtr,
        match_ris: &[HybPtr],
        include_agg_tlist: bool,
    ) -> Result<(i32, i32), SiftError> {
        let targets = self.rel.reltarget().map(|t| t.exprs()).unwrap_or_default();
        let mut exprs = ast::copy_list(targets.as_ptr().cast())?;
        for restriction in self.rel.baserestrictinfo().of::<sys::RestrictInfo>() {
            let cl = restriction.clause().map(|expr| expr.node());
            if !match_ris.iter().any(|m| crate::pg::node_ptr(m.0) == restriction.as_ptr().cast::<PgNode>())
                && hybrid_key_set(cl)?.is_none()
            {
                exprs = ast::append(exprs, sift_pg_base::pg::borrow::PgRefOpt::as_ptr(cl).cast::<PgNode>())?;
            }
        }
        if include_agg_tlist {
            let extra_l = ast::concat(
                ast::copy_list(self.root.processed_tlist().as_ptr().cast())?,
                sift_pg_base::pg::borrow::PgRefOpt::as_ptr(self.having()).cast::<PgNode>(),
            )?;
            exprs = ast::concat(exprs, extra_l)?;
        }
        let vars = ast::var_clause(exprs, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?;
        let mut needed = ptr::null_mut::<PgList>();
        for v in crate::plan::host::client::list_ptrs(vars.cast()) {
            if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid {
                needed = hybrid::custom_scan::append_unique(needed.cast(), v.cast())?.cast();
            }
        }
        let iter = crate::plan::host::client::list_ptrs(needed.cast());
        let n_need = iter.len() as i32;
        let mut held = 0i32;
        for v in iter {
            if self.col_holds_var(col_ix.0, colrel.0, unsafe { sift_pg_base::pg::planner::live(v)? })? {
                held += 1;
            }
        }
        Ok((held, n_need))
    }
    fn push_qual(
        &mut self,
        is_table: bool,
        col_ix: HybPtr,
        colrel: HybPtr,
        clause: HybPtr,
    ) -> Result<HybPushRes, SiftError> {
        if is_table {
            let q =
                unsafe { crate::hooks::store_table_qual(self.scratch.as_ptr().cast(), crate::pg::node_ptr(clause.0)) }?
                    .cast::<PgNode>();
            if q.is_null() {
                return Ok(HybPushRes::default());
            }
            if !self.numeric_keys {
                let tag = pg_fields::tag(q.cast_const());
                let args = if tag == TAG_OPEXPR {
                    pg_fields::op_args(q.cast_const())
                } else if tag == TAG_SAOP {
                    crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(q.cast_const()))
                } else {
                    ptr::null_mut::<PgList>()
                };
                if !args.is_null()
                    && (native_ast::expr_type((pg_fields::nth(args.cast_const(), 0)).cast())? as u32) == NUMERICOID
                {
                    return Ok(HybPushRes::default());
                }
            }
            return Ok(HybPushRes { ok: true, kind: 0, col: 0, fold: false, norm: HybPtr(u64_p(q)), has_param: false });
        }
        let host = S1HybQualsHost { ix: col_ix.0, indexrel: colrel.0 };
        if let Some((kind, col, fold, norm)) = run_hybrid_qual_pushable(&host, clause.0)? {
            let hp = has_param_tree(norm)?;
            Ok(HybPushRes { ok: true, kind, col, fold, norm: HybPtr(norm), has_param: hp })
        } else {
            Ok(HybPushRes::default())
        }
    }
    fn key_set_cap(&mut self, saop: HybPtr) -> Result<i32, SiftError> {
        let param = if saop.0 != 0 {
            pg_fields::nth((native_ast::scalar_args(saop.0 as *const _)) as *const _, 1)
        } else {
            ptr::null_mut()
        };
        // SAFETY: the scalar array expression holds the parameter throughout planning.
        let limit = initplan_info(self.root, unsafe { PgRef::from_raw(param.cast()) }).and_then(|info| info.0);
        let wm = hybrid::planner_settings(&mut [0.0; 4])?.0 as i64;
        Ok(hyb_key_set_cap(limit.is_some(), limit.unwrap_or_default(), wm))
    }
    fn has_score_exprs(&mut self) -> Result<bool, SiftError> {
        Ok((unsafe {
            hybrid::hyb_plan_hyb_scratch_ptrs(
                crate::pg::opt_abi(Some(self.root)),
                crate::pg::opt_abi(Some(self.rel)),
                PgRef::from_raw(self.scratch.as_ptr()),
            )
        }?
        .0 & 2)
            != 0)
    }
    fn scan_order_and_limit(
        &mut self,
        has_quals: bool,
        has_residual: bool,
    ) -> Result<(bool, bool, i64, bool), SiftError> {
        let r = unsafe {
            hybrid::hyb_plan_hyb_scratch_ptrs(
                crate::pg::opt_abi(Some(self.root)),
                crate::pg::opt_abi(Some(self.rel)),
                PgRef::from_raw(self.scratch.as_ptr()),
            )
        }?;
        let sbs = (r.0 & 1) != 0;
        let single = self.single_relation();
        let rk = single && sbs;
        let lim = r.1 as i64;
        let k = if rk && !has_residual { lim } else { 0 };
        let skip = !has_quals && !rk && sbs && lim > 0;
        Ok((rk, sbs, k, skip))
    }
    fn build_est_input(
        &mut self,
        is_table: bool,
        disjunct: bool,
        agg_mode: bool,
        ranked: bool,
        limit_k: i64,
        params: bool,
        reads_score: bool,
        text_ix: HybPtr,
        col_ix: HybPtr,
        colrel: HybPtr,
        keyset_clause: HybPtr,
        first_keyset_saop: HybPtr,
        match_ris: &[HybPtr],
        match_exprs: &[HybPtr],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
        residuals: &[HybPtr],
    ) -> Result<HybEstInput, SiftError> {
        let has_quals = !quals.is_empty();
        let has_key_set = first_keyset_saop.0 != 0;
        let key_set_cap = if has_key_set { self.key_set_cap(first_keyset_saop)? } else { 0 };
        let mut cov = agg_mode;
        if !cov {
            cov = true;
            let rel_tlist = self.rel.reltarget().map(|t| t.exprs()).unwrap_or_default().as_ptr().cast::<c_void>();
            let cls_l = crate::pg::node_ptr(ptrs_to_pg_list(clauses)?);
            let combined = ast::concat(ast::copy_list(rel_tlist.cast())?, cls_l)?;
            let vars = ast::var_clause(combined, PVC_RECURSE_PLACEHOLDERS)?;
            for v in crate::plan::host::client::list_ptrs(vars.cast()) {
                if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid
                    && !self.col_holds_var(col_ix.0, colrel.0, unsafe { sift_pg_base::pg::planner::live(v)? })?
                {
                    cov = false;
                    break;
                }
            }
        }
        let (mut r_ex, mut r_non) = (false, false);
        for &rc in residuals {
            let ex = is_exists_clause(rc.0)?;
            r_ex |= ex;
            r_non |= !ex;
        }
        let mut pushed_vec = Vec::new();
        if !disjunct {
            for restriction in self.rel.baserestrictinfo().of::<sys::RestrictInfo>() {
                let ri = restriction.as_ptr().cast::<PgNode>();
                let cl = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(restriction.clause()).cast::<PgNode>();
                if !match_ris.iter().any(|m| crate::pg::node_ptr(m.0) == ri)
                    && !residuals.iter().any(|rc| crate::pg::node_ptr(rc.0) == cl)
                {
                    pushed_vec.push(HybPtr(u64_p(ri)));
                }
            }
        }
        let kinit = if first_keyset_saop.0 != 0 {
            let sp_arg = pg_fields::nth((native_ast::scalar_args(first_keyset_saop.0 as *const _)) as *const _, 1);
            // SAFETY: the argument belongs to the scalar array expression.
            initplan_info(self.root, unsafe { PgRef::from_raw(sp_arg.cast()) }).map_or(0.0, |info| info.1)
        } else {
            0.0
        };
        let mut gio_f: [f64; 4] = [0.0; 4];
        let gio_out = hybrid::planner_settings(&mut gio_f)?;
        let nl_ix = (gio_out.2 & (1 << 32)) != 0;
        let mut prows = 0.0f64;
        if keyset_clause.0 != 0 && !params && !ranked && !self.has_score_exprs()? && nl_ix {
            let sa = crate::pg::node_ptr(
                ast::booleantest_arg_fields(unsafe { PgRef::from_raw(crate::pg::node_ptr(keyset_clause.0)) })?.1,
            );
            let sa_args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(sa.cast_const()));
            let col = pg_fields::strip((pg_fields::nth(sa_args.cast_const(), 0)).cast()).cast::<PgNode>();
            let set = pg_fields::nth(sa_args.cast_const(), 1).cast::<PgNode>();
            if pg_fields::tag(col.cast_const()) == TAG_VAR && pg_fields::tag(set.cast_const()) == TAG_PARAM {
                let catt = ((pg_fields::var_info(col.cast_const()) >> 16) & 0xffff) as i32;
                for ix in self.rel.indexlist().of::<sys::IndexOptInfo>() {
                    let ir = hybrid::store_ops_may_own(crate::pg::opt_abi(Some(ix)))?;
                    if (ir.1 & 4) != 0 && (ir.1 >> 32) > 0 && unsafe { *crate::pg::u64_const::<c_int>(ir.2) } == catt {
                        // SAFETY: the key set is a parameter of the current clause.
                        prows =
                            initplan_info(self.root, unsafe { PgRef::from_raw(set.cast()) }).map_or(0.0, |info| info.1);
                        break;
                    }
                }
            }
        }
        let tx_meta = hybrid::store_ops_may_own(unsafe { PgRef::from_raw(crate::pg::node_ptr(text_ix.0)) })?;
        let mut sel_bm25 = 1.0f64;
        for &me in match_exprs {
            let mut sio_f: [f64; 4] = [0.0; 4];
            hybrid::clause_selectivity(
                crate::pg::opt_abi(Some(self.root)),
                unsafe { PgRef::from_raw(crate::pg::node_ptr(me.0)) },
                self.relid,
                &mut sio_f,
            )?;
            sel_bm25 *= sio_f[0];
        }
        let quals_sel = if !quals.is_empty() {
            let mut sio_f: [f64; 4] = [0.0; 4];
            hybrid::clause_list_selectivity(
                crate::pg::opt_abi(Some(self.root)),
                unsafe { PgRef::from_raw(crate::pg::node_ptr(ptrs_to_pg_list(quals)?)) },
                self.relid,
                &mut sio_f,
            )?;
            sio_f[0]
        } else {
            1.0
        };
        let mut qio_f: [f64; 4] = [sel_bm25, 0.0, 0.0, 0.0];
        let qio_out = unsafe {
            hybrid::query_estimate(
                crate::pg::opt_abi(Some(self.rel)),
                PgRef::from_raw(crate::pg::node_ptr(text_ix.0)),
                PgRef::from_raw(crate::pg::node_ptr(ptrs_to_pg_list(queries)?)),
                &mut qio_f,
            )
        }?;
        let has_qest = qio_out.0 != 0;
        let rel_tuples = f64::from_bits(qio_out.2);
        let mut pio_f: [f64; 4] = [1.0, 0.0, 0.0, 0.0];
        if !disjunct {
            hybrid::pushdown_estimate(
                crate::pg::opt_abi(Some(self.root)),
                crate::pg::opt_abi(Some(self.rel)),
                unsafe { PgRef::from_raw(crate::pg::node_ptr(ptrs_to_pg_list(&pushed_vec)?)) },
                if is_table { u64::from(self.tbl_relid) } else { col_ix.0 },
                is_table.then_some(self.relid as u32),
                &mut pio_f,
            )?;
        }
        Ok(HybEstInput {
            is_table,
            disjunct,
            ranked,
            has_quals,
            covered: cov,
            has_key_set,
            params,
            has_residual_non_exists: r_non,
            has_residual_exists: r_ex,
            reads_score,
            is_partition: self.is_partition()?,
            is_singleton_rel: self.single_relation(),
            has_query_est: has_qest,
            text_has_pred: (tx_meta.1 & 8) != 0,
            nqueries: queries.len() as i32,
            format_version: crate::plan::host::snapshot::store_settings().format_version as i32,
            key_set_cap,
            blk_pages: ((gio_out.2 >> 40) & 0xffff) as i32,
            limit_k,
            work_mem_kb: gio_out.0 as i64,
            effective_cache_pages: gio_out.1 as i64,
            granule_rows: gio_f[0],
            rel_tuples,
            rel_pages: qio_out.1 as f64,
            rel_allvisfrac: qio_f[3],
            quals_sel,
            sel_bm25_raw: sel_bm25,
            est_docs: qio_f[0],
            est_postings: qio_f[1],
            bm25_dict_cost: qio_f[2],
            store_prune: pio_f[0],
            granule_hit: hybrid_granule_hit(quals_sel, gio_f[0]),
            key_init_rows: kinit,
            probe_rows: prows,
            cpu_operator_cost: gio_f[1],
            random_page_cost: gio_f[2],
        })
    }
    fn eval_costs(&mut self, c: &HybEstCalc, agg_mode: bool, disjunct: bool) -> Result<HybCostEval, SiftError> {
        let est = HybridEst {
            host: if c.host == HYB_HOST_TABLE { HybridHost::Table } else { HybridHost::Col },
            rows: c.rows,
            granules: c.granules,
            col_granules: c.col_granules,
            heap_fetch: c.heap_fetch,
            row_fetch: c.row_fetch,
            sel_col: c.sel_col,
            sel_bm25: c.sel_bm25,
            postings: c.postings,
            limit: c.limit,
            hit_budget: c.hit_budget,
            ranked: c.ranked,
            has_col_quals: c.has_col_quals,
            covered: c.covered,
            sel_acl: c.sel_acl,
            has_residual: c.has_residual,
            agg_mode,
            reads_score: c.reads_score,
            probeable: c.probeable,
            probe_rows: c.probe_rows,
            bm25_dict_cost: c.bm25_dict_cost,
            allvisfrac: c.allvisfrac,
            heap_blocks: c.heap_blocks,
            wide_scan: c.wide_scan,
        };
        let dec = hybrid_choose(&est);
        let cost_or =
            if disjunct { if agg_mode { hybrid_or_agg_cost(&est) } else { hybrid_or_cost(&est) } } else { 0.0 };
        Ok(HybCostEval {
            dir: dir_to_i32(dec.dir),
            cost_col_to_bm25: dec.costs.col_to_bm25,
            cost_bm25_to_col: dec.costs.bm25_to_col,
            cost_or,
            both_apply: hybrid_both_apply(&est),
        })
    }
    fn can_parallel_scan(
        &mut self,
        disjunct: bool,
        ranked: bool,
        k: i64,
        keyset_clause: HybPtr,
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(bool, f64), SiftError> {
        let args = crate::pg::node_ptr(pg_node_list(
            &[keyset_clause.0, ptrs_to_pg_list(queries)?, ptrs_to_pg_list(quals)?, ptrs_to_pg_list(clauses)?],
            false,
        )?);
        let fl = u64::from(disjunct) | (u64::from(ranked) << 1);
        let ok = hybrid::hybrid_par_can_parallel(
            crate::pg::opt_abi(Some(self.root)),
            crate::pg::opt_abi(Some(self.rel)),
            unsafe { PgRef::from_raw(args) },
            fl,
            k,
        )? != 0;
        let cheapest = min_path_cost(Some(self.rel));
        Ok((ok, cheapest))
    }
    fn emit_scan_path(
        &mut self,
        ch: &HybScanChoiceOut,
        est_consts: &[f64; 8],
        text_ix: HybPtr,
        ranked: bool,
        par_safe: bool,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        clauses: &[HybPtr],
    ) -> Result<(), SiftError> {
        let exprs =
            ast::concat(crate::pg::node_ptr(ptrs_to_pg_list(queries)?), crate::pg::node_ptr(ptrs_to_pg_list(quals)?))?;
        let priv_l = crate::pg::node_ptr(pg_node_list(
            &[
                ints_to_pg_list(&ch.ints)?,
                ints_to_pg_list(qinfo)?,
                u64_p(exprs),
                ptrs_to_pg_list(clauses)?,
                f64s_to_pg_list(est_consts)?,
            ],
            false,
        )?);
        let fl = i64::from(ranked) | (i64::from(par_safe) << 1) | (i64::from(ch.add_partial) << 2);
        let mut io_f: [f64; 4] = [ch.startup_cost, ch.total_cost, ch.path_rows, 0.0];
        hybrid::add_scan_path(
            crate::pg::opt_abi(Some(self.rel)),
            Some(self.scratch),
            unsafe { PgRef::from_raw(crate::pg::node_ptr(text_ix.0)) },
            unsafe { PgRef::from_raw(priv_l) },
            fl,
            &mut io_f,
        )?;
        Ok(())
    }
    fn compile_agg(
        &mut self,
        is_table: bool,
        col_ix: HybPtr,
        colrel: HybPtr,
        disjunct: bool,
    ) -> Result<HybAggCompiled, SiftError> {
        let args = crate::pg::node_ptr(pg_node_list(
            &[col_ix.0, colrel.0, u64_p(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(self.extra))],
            false,
        )?);
        let r = hybrid::compile_grouped_aggregate(
            crate::pg::opt_abi(Some(self.root)),
            crate::pg::opt_abi(Some(self.rel)),
            crate::pg::opt_abi(self.out),
            Some(self.scratch),
            unsafe { PgRef::from_raw(args) },
            i64::from(is_table),
        )?;
        let ok = (r.0 & 1) != 0;
        let reads_score = (r.0 & 2) != 0;
        if !ok {
            return Ok(HybAggCompiled {
                ok: false,
                reads_score: false,
                score_outside: false,
                or_cols_ok: true,
                nkeys: 0,
                nsets: 0,
            });
        }
        // SAFETY: successful compilation returns the spec and target list in the planner context.
        let sp = unsafe {
            self.scan_tlist = PgListRef::from_raw(r.2.as_ptr().cast());
            &*r.1.as_ptr().cast::<CSiftAggSpec>()
        };
        let targets = unsafe { PgRef::from_raw(self.root.processed_tlist().as_ptr().cast()) };
        let sc_out = score_outside(targets, self.relid)? || (!disjunct && score_outside(self.having(), self.relid)?);
        let mut or_ok = true;
        if disjunct && !reads_score {
            let vars =
                ast::var_clause(self.scan_tlist.as_ptr().cast(), PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?;
            let iter = crate::plan::host::client::list_ptrs(vars.cast());
            let (mut atts, mut tys) = (Vec::with_capacity(iter.len()), Vec::with_capacity(iter.len()));
            for v in iter {
                let vp = pg_fields::var_info(v.cast_const());
                if (vp & 0xffff) == self.relid {
                    atts.push(((vp >> 16) & 0xffff) as i16);
                    tys.push(pg_fields::var_type(v.cast_const()) as u32);
                }
            }
            or_ok = hyb_or_cols_readable(&atts, &tys);
        }
        Ok(HybAggCompiled {
            ok: true,
            reads_score,
            score_outside: sc_out,
            or_cols_ok: or_ok,
            nkeys: sp.keys.count(),
            nsets: sp.sets.count(),
        })
    }
    fn agg_cost_inputs(
        &mut self,
        rows_bm25: f64,
        rows_both: f64,
        check_sk: bool,
        nkeys: i32,
    ) -> Result<(bool, f64, f64, f64, i32), SiftError> {
        let groups =
            hybrid::aggregate_groups(crate::pg::opt_abi(Some(self.root)), Some(self.scratch), rows_both, nkeys)?;
        let sk_first = check_sk
            && hybrid::search_key_first(
                crate::pg::opt_abi(Some(self.root)),
                crate::pg::opt_abi(Some(self.rel)),
                rows_bm25,
            )?;
        let mut gio_f: [f64; 4] = [0.0; 4];
        let gio_out = hybrid::planner_settings(&mut gio_f)?;
        let cheapest = min_path_cost(self.out);
        Ok((sk_first, groups, gio_f[3], cheapest, (gio_out.2 & 0xffff_ffff) as i32))
    }
    fn refuse_search(&mut self) -> Result<(), SiftError> {
        let _ = hybrid::refuse()?;
        Ok(())
    }
    fn emit_agg_path(
        &mut self,
        ch: &HybAggChoiceOut,
        calc: &HybEstCalc,
        qinfo: &[i32],
        queries: &[HybPtr],
        quals: &[HybPtr],
        residuals: &[HybPtr],
        res_is_exists: &[bool],
    ) -> Result<(), SiftError> {
        let mut qi = ints_to_pg_list(qinfo)?;
        let mut exprs =
            ast::concat(crate::pg::node_ptr(ptrs_to_pg_list(queries)?), crate::pg::node_ptr(ptrs_to_pg_list(quals)?))?;
        for (&rc, &is_ex) in residuals.iter().zip(res_is_exists.iter()) {
            exprs = ast::append(exprs, crate::pg::node_ptr(rc.0))?;
            let kind = if is_ex { SHQ_EXISTS } else { SHQ_RESIDUAL };
            qi = ast::ast_append_int(qi, kind as u64)?;
            qi = ast::ast_append_int(qi, 0)?;
            qi = ast::ast_append_int(qi, 0)?;
        }
        let mut atlist = ast::copy_list(self.scan_tlist.as_ptr().cast())?;
        let vars = ast::var_clause(exprs, PVC_RECURSE_PLACEHOLDERS)?;
        for v in crate::plan::host::client::list_ptrs(vars.cast()) {
            if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid
                && hybrid::custom_scan::target_member(unsafe { PgRef::from_raw(atlist) }, unsafe {
                    PgRef::from_raw(v.cast())
                })? == 0
            {
                atlist = with_current(|memory| {
                    hybrid::custom_scan::copy(memory, unsafe { PgRef::from_raw(atlist) }, unsafe {
                        PgRef::from_raw(v.cast())
                    })
                    .map(|node| node.as_ptr())
                })?;
            }
        }
        let hv = self.having();
        let priv_base = pg_node_list(&[ints_to_pg_list(&ch.ints)?, qi, f64s_to_pg_list(&calc.est_consts)?], false)?;
        let pack = crate::pg::node_ptr(pg_node_list(
            &[priv_base, u64_p(exprs), u64_p(atlist), u64_p(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(hv))],
            false,
        )?);
        let ngroup = hybrid::custom_scan::add_aggregate_path(
            crate::pg::opt_abi(self.out),
            Some(self.scratch),
            unsafe { PgRef::from_raw(pack) },
            ch.emit_serial,
            ch.total_cost,
            ch.groups,
        )?;
        if ch.par_dir == HYB_DIR_OR || calc.reads_score {
            return Ok(());
        }
        let mut io_f: [f64; 4] = [0.0; 4];
        let io_out = custom_scan::planner_settings(
            self.root,
            self.rel,
            self.out,
            self.rte,
            Some(self.scratch),
            unsafe { PgRef::from_raw(exprs.cast()) },
            hv,
            &mut io_f,
        )?;
        if (io_out.0 & 1) == 0 {
            return Ok(());
        }
        let force = (io_out.0 & 2) != 0;
        let max_par = (io_out.0 >> 32) as i32;
        let min_rows = io_out.1 as i64 as f64;
        if !force && calc.rows * calc.sel_bm25 < min_rows.max(SIFT_HYB_PAR_MIN_ROWS) {
            return Ok(());
        }
        let cand_nw = hybrid_par_nworkers(force, max_par, calc.heap_blocks);
        let mut fio_f: [f64; 4] = [0.0; 4];
        let fio_out = unsafe {
            custom_scan::hyb_plan_hyb_scratch_ptrs(
                PgRef::from_raw(self.scratch.as_ptr()),
                cand_nw as u32 as u64,
                &mut fio_f,
            )
        }?;
        let nworkers = fio_out.0 as i32;
        if nworkers == 0 {
            return Ok(());
        }
        let count_distinct = (io_out.2 & 0xffff) as i32;
        let nkeys = ((io_out.2 >> 16) & 0xffff) as i32;
        let nsets = (io_out.2 >> 32) as i32;
        let strategy = hybrid_par_choose_strategy(count_distinct, nkeys, nsets, ch.groups, fio_out.1);
        let par_cost = hybrid_par_total_cost(io_f[0], ch.par_base_cost, fio_f[0], io_f[1], io_f[2], ch.groups);
        let packed = (nworkers as u16 as u64) | ((strategy as u64) << 16) | ((ngroup as u64) << 32);
        let mut eio_f: [f64; 4] = [par_cost, ch.groups, fio_f[0], 0.0];
        unsafe {
            custom_scan::add_parallel_path(
                crate::pg::opt_abi(Some(self.root)),
                PgRef::from_raw(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(self.out).cast::<PgNode>()),
                PgRef::from_raw(self.scratch.as_ptr()),
                PgRef::from_raw(pack),
                packed,
                &mut eio_f,
            )
        }?;
        Ok(())
    }
}
