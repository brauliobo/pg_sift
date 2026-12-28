use super::*;
use crate::hooks::pg_fields;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::hybrid;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_pg_core::sys::crt::host_cb as native_ast;
impl HybPlanHost for S1HybPlanHost {
    fn shape_ok(&mut self, for_agg: bool) -> Result<(bool, i32, bool, bool), SiftError> {
        let out = hybrid::plan_shape(self.root, self.rel, self.out, self.rte, i64::from(for_agg))?;
        self.relid = out.2 & 0xffff_ffff;
        let mut ok = (out.0 & 1) != 0;
        if ok {
            let ses = out.1 as usize as *mut PgList;
            for i in 0..(pg_fields::length(ses.cast_const()) as i64) {
                let sc = hybrid::custom_scan::is_score_expr(
                    pg_fields::nth(ses.cast_const(), i),
                    self.relid,
                )?;
                ok &= (sc & 1) != 0 && (sc & 2) == 0;
            }
        }
        Ok((ok, (out.0 >> 32) as i32, (out.0 & 2) != 0, (out.0 & 4) != 0))
    }
    fn rel_indexes(&mut self) -> Result<Vec<HybIndexMeta>, SiftError> {
        let ixl = hybrid::plan_shape(self.root, self.rel, self.out, self.rte, 0)?.3 as usize
            as *mut PgList;
        let n = pg_fields::length(ixl.cast_const()) as usize;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let ix = pg_fields::nth(ixl.cast_const(), k as i64);
            let r = hybrid::store_ops_may_own(ix)?;
            out.push(HybIndexMeta {
                ix: HybPtr(u64_p(ix)),
                indexoid: (r.0 & 0xffff_ffff) as u32,
                ncols: (r.0 >> 32) as i32,
                is_text: (r.1 & 1) != 0,
                is_col_cand: (r.1 & 2) != 0,
            });
        }
        Ok(out)
    }
    fn rel_restrictions(&mut self) -> Result<Vec<HybRiInfo>, SiftError> {
        let brl = hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, 0)?.3;
        let n = pg_fields::length(brl.cast_const()) as usize;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let ri = pg_fields::nth(brl.cast_const(), k as i64);
            let r = hybrid::volatile(ri, self.relid)?;
            let cl = r.0;
            let (is_ks, ks_arg) = hybrid_key_set(cl as usize as *mut PgNode)?;
            let is_ex = is_exists_clause(cl)?;
            out.push(HybRiInfo {
                ri: HybPtr(u64_p(ri)),
                clause: HybPtr(cl),
                keyset_arg: HybPtr(u64_p(ks_arg)),
                or_len: r.2 as usize,
                pseudoconstant: (r.1 & 1) != 0,
                volatile: (r.1 & 2) != 0,
                is_or: (r.1 & 4) != 0,
                is_keyset: is_ks,
                has_score: (r.1 & 8) != 0,
                is_exists: is_ex,
            });
        }
        Ok(out)
    }
    fn match_clause(
        &mut self,
        clause: HybPtr,
        text_ix: HybPtr,
    ) -> Result<Option<(HybPtr, bool, bool, bool)>, SiftError> {
        let r = hybrid::match_clause(
            clause.0 as usize as *mut sift_abi::PgNode,
            text_ix.0 as usize as *mut sift_abi::PgNode,
        )?;
        if r.0.is_null() {
            return Ok(None);
        }
        let q = r.1.cast::<PgNode>();
        let rt = hybrid::const_isnull(q.cast())? != 0;
        let is_const_nn = pg_fields::tag(q.cast_const()) == 2
            && (pg_fields::const_info(q.cast_const()) >> 32) == 0;
        let hp = has_param_tree(u64_p(q))?;
        Ok(Some((HybPtr(u64_p(q)), rt, is_const_nn, hp)))
    }
    fn or_args(&mut self, clause: HybPtr) -> Result<Vec<HybPtr>, SiftError> {
        let args = native_ast::bool_args(clause.0 as *const _) as usize as *mut PgList;
        let n = pg_fields::length(args.cast_const()) as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(HybPtr(native_ast::nth(args.cast_const(), i as i64)));
        }
        Ok(out)
    }
    fn and_conjuncts(&mut self, expr: HybPtr) -> Result<(Vec<HybPtr>, bool), SiftError> {
        let ls = if pg_fields::tag(expr.0 as *const _) == 6
            && native_ast::bool_kind(expr.0 as *const _) == 0
        {
            native_ast::bool_args(expr.0 as *const _) as usize as *mut PgList
        } else {
            ast::single_item_list(expr.0)? as usize as *mut PgList
        };
        let n = pg_fields::length(ls.cast_const()) as usize;
        let mut out = Vec::with_capacity(n);
        let mut any_bad = false;
        for i in 0..n {
            let c = pg_fields::nth(ls.cast_const(), i as i64);
            out.push(HybPtr(u64_p(c)));
            any_bad |= hybrid::mutable(c, self.relid)? != 0;
        }
        Ok((out, any_bad))
    }
    fn open_table_store(&mut self) -> Result<(bool, u32), SiftError> {
        let r = hybrid::rte_relid(self.rte, self.scratch)?;
        self.is_table = (r.0 & 1) != 0;
        self.numeric_keys = (r.0 & 2) != 0;
        self.tbl_relid = r.1 as u32;
        Ok((self.is_table, self.tbl_relid))
    }
    fn open_col_index(&mut self, ix: HybPtr) -> Result<HybPtr, SiftError> {
        let oid =
            hybrid::store_ops_may_own(ix.0 as usize as *mut sift_abi::PgNode)?.0 & 0xffff_ffff;
        Ok(HybPtr(u64_p(star_leaves::index_open(oid)?.0)))
    }
    fn close_col_index(&mut self, rel: HybPtr) -> Result<(), SiftError> {
        let _ = star_leaves::index_close(rel.0 as usize as *mut sift_abi::PgNode)?;
        Ok(())
    }
    fn count_held_vars(
        &mut self,
        col_ix: HybPtr,
        colrel: HybPtr,
        match_ris: &[HybPtr],
        include_agg_tlist: bool,
    ) -> Result<(i32, i32), SiftError> {
        let info = hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, self.extra)?;
        let mut exprs = ast::copy_list(info.0.cast())?;
        let brl = info.3;
        for k in 0..(pg_fields::length(brl.cast_const()) as i64) {
            let ri = pg_fields::nth(brl.cast_const(), k);
            let cl = hybrid::custom_scan::restrictinfo_clause(ri)?;
            if !match_ris
                .iter()
                .any(|m| m.0 as usize as *mut sift_abi::PgNode == ri)
                && !hybrid_key_set(cl.cast())?.0
            {
                exprs = ast::append(exprs, cl)?;
            }
        }
        if include_agg_tlist {
            let extra_l = ast::concat(ast::copy_list(info.1.cast())?, info.2.cast())?;
            exprs = ast::concat(exprs, extra_l)?;
        }
        let vars = ast::var_clause(exprs, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)?
            .cast::<PgList>();
        let mut needed = ptr::null_mut::<PgList>();
        for i in 0..(pg_fields::length(vars.cast_const()) as i64) {
            let v = pg_fields::nth(vars.cast_const(), i).cast::<PgNode>();
            if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid {
                needed = hybrid::custom_scan::append_unique(needed.cast(), v.cast())?.cast();
            }
        }
        let n_need = pg_fields::length(needed.cast_const()) as i32;
        let mut held = 0i32;
        for i in 0..n_need {
            if self.col_holds_var(
                col_ix.0,
                colrel.0,
                pg_fields::nth(needed.cast_const(), i64::from(i)).cast(),
            )? {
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
                hybrid::store_table_qual(self.scratch, clause.0 as usize as *mut sift_abi::PgNode)?
                    .cast::<PgNode>();
            if q.is_null() {
                return Ok(HybPushRes::default());
            }
            if !self.numeric_keys {
                let tag = pg_fields::tag(q.cast_const());
                let args = if tag == TAG_OPEXPR {
                    pg_fields::op_args(q.cast_const())
                } else if tag == TAG_SAOP {
                    native_ast::scalar_args(q.cast_const()) as usize as *mut PgList
                } else {
                    ptr::null_mut::<PgList>()
                };
                if !args.is_null()
                    && (native_ast::expr_type((pg_fields::nth(args.cast_const(), 0)).cast())?
                        as u32)
                        == NUMERICOID
                {
                    return Ok(HybPushRes::default());
                }
            }
            return Ok(HybPushRes {
                ok: true,
                kind: 0,
                col: 0,
                fold: false,
                norm: HybPtr(u64_p(q)),
                has_param: false,
            });
        }
        let host = S1HybQualsHost {
            ix: col_ix.0,
            indexrel: colrel.0,
        };
        if let Some((kind, col, fold, norm)) = run_hybrid_qual_pushable(&host, clause.0)? {
            let hp = has_param_tree(norm)?;
            Ok(HybPushRes {
                ok: true,
                kind,
                col,
                fold,
                norm: HybPtr(norm),
                has_param: hp,
            })
        } else {
            Ok(HybPushRes::default())
        }
    }
    fn key_set_cap(&mut self, saop: HybPtr) -> Result<i32, SiftError> {
        let param = if saop.0 != 0 {
            pg_fields::nth((native_ast::scalar_args(saop.0 as *const _)) as *const _, 1)
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let (has_lim, lim, _) = initplan_info(self.root, param.cast())?;
        let wm = hybrid::planner_settings(&mut [0.0; 4])?.0 as i64;
        Ok(hyb_key_set_cap(has_lim, lim, wm))
    }
    fn has_score_exprs(&mut self) -> Result<bool, SiftError> {
        Ok((hybrid::hyb_plan_hyb_scratch_ptrs(self.root, self.rel, self.scratch)?.0 & 2) != 0)
    }
    fn scan_order_and_limit(
        &mut self,
        has_quals: bool,
        has_residual: bool,
    ) -> Result<(bool, bool, i64, bool), SiftError> {
        let r = hybrid::hyb_plan_hyb_scratch_ptrs(self.root, self.rel, self.scratch)?;
        let sbs = (r.0 & 1) != 0;
        let single = (hybrid::plan_shape(self.root, self.rel, self.out, self.rte, 0)?.0 & 4) != 0;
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
        let key_set_cap = if has_key_set {
            self.key_set_cap(first_keyset_saop)?
        } else {
            0
        };
        let mut cov = agg_mode;
        if !cov {
            cov = true;
            let rel_tlist = hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, 0)?
                .0
                .cast::<c_void>();
            let cls_l = ptrs_to_pg_list(clauses)? as usize as *mut sift_abi::PgNode;
            let combined = ast::concat(ast::copy_list(rel_tlist.cast())?, cls_l)?;
            let vars = ast::var_clause(combined, PVC_RECURSE_PLACEHOLDERS)?.cast::<PgList>();
            for i in 0..(pg_fields::length(vars.cast_const()) as i64) {
                let v = pg_fields::nth(vars.cast_const(), i).cast::<PgNode>();
                if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid
                    && !self.col_holds_var(col_ix.0, colrel.0, v)?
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
            let brl = hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, 0)?.3;
            for k in 0..(pg_fields::length(brl.cast_const()) as i64) {
                let ri = pg_fields::nth(brl.cast_const(), k);
                let cl = hybrid::custom_scan::restrictinfo_clause(ri)?;
                if !match_ris
                    .iter()
                    .any(|m| m.0 as usize as *mut sift_abi::PgNode == ri)
                    && !residuals
                        .iter()
                        .any(|rc| rc.0 as usize as *mut sift_abi::PgNode == cl)
                {
                    pushed_vec.push(HybPtr(u64_p(ri)));
                }
            }
        }
        let kinit = if first_keyset_saop.0 != 0 {
            let sp_arg = pg_fields::nth(
                (native_ast::scalar_args(first_keyset_saop.0 as *const _)) as *const _,
                1,
            );
            initplan_info(self.root, sp_arg.cast())?.2
        } else {
            0.0
        };
        let mut gio_f: [f64; 4] = [0.0; 4];
        let gio_out = hybrid::planner_settings(&mut gio_f)?;
        let nl_ix = (gio_out.2 & (1 << 32)) != 0;
        let mut prows = 0.0f64;
        if keyset_clause.0 != 0 && !params && !ranked && !self.has_score_exprs()? && nl_ix {
            let sa = ast::booleantest_arg_fields(keyset_clause.0 as usize as *mut sift_abi::PgNode)?
                .1 as usize as *mut PgNode;
            let sa_args = native_ast::scalar_args(sa.cast_const()) as usize as *mut PgList;
            let col =
                pg_fields::strip((pg_fields::nth(sa_args.cast_const(), 0)).cast()).cast::<PgNode>();
            let set = pg_fields::nth(sa_args.cast_const(), 1).cast::<PgNode>();
            if pg_fields::tag(col.cast_const()) == TAG_VAR
                && pg_fields::tag(set.cast_const()) == TAG_PARAM
            {
                let catt = ((pg_fields::var_info(col.cast_const()) >> 16) & 0xffff) as i32;
                let ixl = hybrid::plan_shape(self.root, self.rel, self.out, self.rte, 0)?.3 as usize
                    as *mut PgList;
                for k in 0..(pg_fields::length(ixl.cast_const()) as i64) {
                    let ir = hybrid::store_ops_may_own(pg_fields::nth(ixl.cast_const(), k))?;
                    if (ir.1 & 4) != 0
                        && (ir.1 >> 32) > 0
                        && unsafe { *(ir.2 as usize as *const c_int) } == catt
                    {
                        prows = initplan_info(self.root, set)?.2;
                        break;
                    }
                }
            }
        }
        let sh = hybrid::plan_shape(self.root, self.rel, self.out, self.rte, 0)?;
        let tx_meta = hybrid::store_ops_may_own(text_ix.0 as usize as *mut sift_abi::PgNode)?;
        let mut sel_bm25 = 1.0f64;
        for &me in match_exprs {
            let mut sio_f: [f64; 4] = [0.0; 4];
            hybrid::clause_selectivity(
                self.root,
                me.0 as usize as *mut sift_abi::PgNode,
                self.relid,
                &mut sio_f,
            )?;
            sel_bm25 *= sio_f[0];
        }
        let quals_sel = if !quals.is_empty() {
            let mut sio_f: [f64; 4] = [0.0; 4];
            hybrid::clause_list_selectivity(
                self.root,
                ptrs_to_pg_list(quals)? as usize as *mut sift_abi::PgNode,
                self.relid,
                &mut sio_f,
            )?;
            sio_f[0]
        } else {
            1.0
        };
        let mut qio_f: [f64; 4] = [sel_bm25, 0.0, 0.0, 0.0];
        let qio_out = hybrid::query_estimate(
            self.rel,
            text_ix.0 as usize as *mut sift_abi::PgNode,
            ptrs_to_pg_list(queries)? as usize as *mut sift_abi::PgNode,
            &mut qio_f,
        )?;
        let has_qest = qio_out.0 != 0;
        let rel_tuples = f64::from_bits(qio_out.2);
        let mut pio_f: [f64; 4] = [1.0, 0.0, 0.0, 0.0];
        if !disjunct {
            hybrid::pushdown_estimate(
                self.root,
                if is_table {
                    self.relid as usize as *mut sift_abi::PgNode
                } else {
                    self.rel
                },
                ptrs_to_pg_list(&pushed_vec)? as usize as *mut sift_abi::PgNode,
                if is_table {
                    u64::from(self.tbl_relid)
                } else {
                    col_ix.0
                },
                u64::from(is_table) as usize as *mut sift_abi::PgNode,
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
            is_partition: (sh.0 & 2) != 0,
            is_singleton_rel: (sh.0 & 4) != 0,
            has_query_est: has_qest,
            text_has_pred: (tx_meta.1 & 8) != 0,
            nqueries: queries.len() as i32,
            format_version: (sh.0 >> 32) as i32,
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
    fn eval_costs(
        &mut self,
        c: &HybEstCalc,
        agg_mode: bool,
        disjunct: bool,
    ) -> Result<HybCostEval, SiftError> {
        let est = HybridEst {
            host: if c.host == HYB_HOST_TABLE {
                HybridHost::Table
            } else {
                HybridHost::Col
            },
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
        let cost_or = if disjunct {
            if agg_mode {
                hybrid_or_agg_cost(&est)
            } else {
                hybrid_or_cost(&est)
            }
        } else {
            0.0
        };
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
        let args = pg_node_list(
            &[
                keyset_clause.0,
                ptrs_to_pg_list(queries)?,
                ptrs_to_pg_list(quals)?,
                ptrs_to_pg_list(clauses)?,
            ],
            false,
        )? as usize as *mut sift_abi::PgNode;
        let fl = u64::from(disjunct) | (u64::from(ranked) << 1);
        let ok = hybrid::hybrid_par_can_parallel(self.root, self.rel, args, fl, k)? != 0;
        let cheapest = min_path_cost(self.root, self.rel)?;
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
        let exprs = ast::concat(
            ptrs_to_pg_list(queries)? as usize as *mut sift_abi::PgNode,
            ptrs_to_pg_list(quals)? as usize as *mut sift_abi::PgNode,
        )?;
        let priv_l = pg_node_list(
            &[
                ints_to_pg_list(&ch.ints)?,
                ints_to_pg_list(qinfo)?,
                u64_p(exprs),
                ptrs_to_pg_list(clauses)?,
                f64s_to_pg_list(est_consts)?,
            ],
            false,
        )? as usize as *mut sift_abi::PgNode;
        let fl = i64::from(ranked) | (i64::from(par_safe) << 1) | (i64::from(ch.add_partial) << 2);
        let mut io_f: [f64; 4] = [ch.startup_cost, ch.total_cost, ch.path_rows, 0.0];
        hybrid::add_scan_path(
            self.root,
            self.rel,
            self.scratch,
            text_ix.0 as usize as *mut sift_abi::PgNode,
            priv_l,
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
        let args = pg_node_list(&[col_ix.0, colrel.0, self.extra], false)? as usize
            as *mut sift_abi::PgNode;
        let r = hybrid::compile_grouped_aggregate(
            self.root,
            self.rel,
            self.out,
            self.scratch,
            args,
            i64::from(is_table),
        )?;
        let ok = ((u64_p(r.0)) & 1) != 0;
        let reads_score = ((u64_p(r.0)) & 2) != 0;
        self.scan_tlist = r.2;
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
        let sp = unsafe { &*r.1.cast::<CSiftAggSpec>() };
        let info = hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, self.extra)?;
        let sc_out = score_outside(info.1.cast(), self.relid)?
            || (!disjunct && score_outside(info.2.cast(), self.relid)?);
        let mut or_ok = true;
        if disjunct && !reads_score {
            let vars = ast::var_clause(
                self.scan_tlist,
                PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS,
            )?
            .cast::<PgList>();
            let nv = pg_fields::length(vars.cast_const()) as usize;
            let (mut atts, mut tys) = (Vec::with_capacity(nv), Vec::with_capacity(nv));
            for i in 0..nv {
                let v = pg_fields::nth(vars.cast_const(), i as i64).cast::<PgNode>();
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
            nkeys: sp.nkeys,
            nsets: sp.nsets,
        })
    }
    fn agg_cost_inputs(
        &mut self,
        rows_bm25: f64,
        rows_both: f64,
        check_sk: bool,
        nkeys: i32,
    ) -> Result<(bool, f64, f64, f64, i32), SiftError> {
        let groups = hybrid::aggregate_groups(self.root, self.scratch, rows_both, nkeys)?;
        let sk_first = check_sk && hybrid::search_key_first(self.root, self.rel, rows_bm25)?;
        let mut gio_f: [f64; 4] = [0.0; 4];
        let gio_out = hybrid::planner_settings(&mut gio_f)?;
        let cheapest = min_path_cost(self.root, self.out)?;
        Ok((
            sk_first,
            groups,
            gio_f[3],
            cheapest,
            (gio_out.2 & 0xffff_ffff) as i32,
        ))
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
        let mut exprs = ast::concat(
            ptrs_to_pg_list(queries)? as usize as *mut sift_abi::PgNode,
            ptrs_to_pg_list(quals)? as usize as *mut sift_abi::PgNode,
        )?;
        for (&rc, &is_ex) in residuals.iter().zip(res_is_exists.iter()) {
            exprs = ast::append(exprs, rc.0 as usize as *mut sift_abi::PgNode)?;
            let kind = if is_ex { SHQ_EXISTS } else { SHQ_RESIDUAL };
            qi = ast::ast_append_int(qi, kind as u64)?;
            qi = ast::ast_append_int(qi, 0)?;
            qi = ast::ast_append_int(qi, 0)?;
        }
        let mut atlist = ast::copy_list(self.scan_tlist)?;
        let vars = ast::var_clause(exprs, PVC_RECURSE_PLACEHOLDERS)?.cast::<PgList>();
        for i in 0..(pg_fields::length(vars.cast_const()) as i64) {
            let v = pg_fields::nth(vars.cast_const(), i).cast::<PgNode>();
            if (pg_fields::var_info(v.cast_const()) & 0xffff) == self.relid
                && hybrid::custom_scan::target_member(atlist, v.cast())? == 0
            {
                atlist = hybrid::custom_scan::copy(atlist, v.cast())?;
            }
        }
        let hv =
            u64_p(hybrid::plannerinfo_processed_tlist_fields(self.root, self.rel, self.extra)?.2);
        let priv_base = pg_node_list(
            &[
                ints_to_pg_list(&ch.ints)?,
                qi,
                f64s_to_pg_list(&calc.est_consts)?,
            ],
            false,
        )?;
        let pack = pg_node_list(&[priv_base, u64_p(exprs), u64_p(atlist), hv], false)? as usize
            as *mut sift_abi::PgNode;
        let ngroup = hybrid::custom_scan::add_aggregate_path(
            self.out,
            self.scratch,
            pack,
            ch.emit_serial,
            ch.total_cost,
            ch.groups,
        )?;
        self.par_add_agg_path(crate::plan::hybrid::plan::ParAddAggPathArgs {
            e_rows: calc.rows,
            e_sel_bm25: calc.sel_bm25,
            e_reads_score: calc.reads_score,
            e_heap_blocks: calc.heap_blocks,
            dir: ch.par_dir,
            cost: ch.par_base_cost,
            groups: ch.groups,
            priv_base,
            exprs: u64_p(exprs),
            atlist: atlist.cast(),
            having: hv,
            ngroup,
        })
    }
}
