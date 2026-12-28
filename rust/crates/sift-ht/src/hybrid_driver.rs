//! Safe Rust hybrid scan & aggregate planner orchestration (`src/agg/hybrid/plan.c`).

use sift_host::SiftError;

use crate::hybrid_plan::{
    HYB_FMT_2_1, HYB_SHQ_KEYSET, HYB_SHQ_STD, HybAggChoiceIn, HybEstCalc, HybIndexCand,
    HybIndexMeta, HybPlanHost, HybPtr, HybRiInfo, HybScanChoiceIn, hyb_build_est,
    hyb_decide_agg_path, hyb_decide_scan_path, hyb_pick_best_col_index, hyb_wide_scan_ok,
};

struct PlanState {
    text_ix: HybPtr,
    text_oid: u32,
    is_table: bool,
    col_ix: HybPtr,
    store_oid: u32,
    colrel: HybPtr,
    disjunct: bool,
    matches: Vec<HybPtr>,
    match_exprs: Vec<HybPtr>,
    queries: Vec<HybPtr>,
    query_has_param: bool,
    quals: Vec<HybPtr>,
    qinfo: Vec<i32>,
    clauses: Vec<HybPtr>,
    residuals: Vec<HybPtr>,
    res_is_exists: Vec<bool>,
    params: bool,
    keyset: HybPtr,
    key_set: HybPtr,
}

struct NewArgs {
    text_ix: HybPtr,
    text_oid: u32,
    is_table: bool,
    col_ix: HybPtr,
    store_oid: u32,
    colrel: HybPtr,
    disjunct: bool,
    matches: Vec<HybPtr>,
    match_exprs: Vec<HybPtr>,
    queries: Vec<HybPtr>,
    query_has_param: bool,
    quals: Vec<HybPtr>,
    qinfo: Vec<i32>,
}
impl PlanState {
    fn new(
        NewArgs {
            text_ix,
            text_oid,
            is_table,
            col_ix,
            store_oid,
            colrel,
            disjunct,
            matches,
            match_exprs,
            queries,
            query_has_param,
            quals,
            qinfo,
        }: NewArgs,
    ) -> Self {
        Self {
            text_ix,
            text_oid,
            is_table,
            col_ix,
            store_oid,
            colrel,
            disjunct,
            matches,
            match_exprs,
            queries,
            query_has_param,
            quals,
            qinfo,
            clauses: Vec::new(),
            residuals: Vec::new(),
            res_is_exists: Vec::new(),
            params: false,
            keyset: HybPtr(0),
            key_set: HybPtr(0),
        }
    }

    fn build_est<H: HybPlanHost>(
        &self,
        h: &mut H,
        agg_mode: bool,
        ranked: bool,
        limit_k: i64,
        reads_score: bool,
    ) -> Result<HybEstCalc, SiftError> {
        let est_in = h.build_est_input(
            self.is_table,
            self.disjunct,
            agg_mode,
            ranked,
            limit_k,
            self.params,
            reads_score,
            self.text_ix,
            self.col_ix,
            self.colrel,
            self.keyset,
            self.key_set,
            &self.matches,
            &self.match_exprs,
            &self.queries,
            &self.quals,
            &self.clauses,
            &self.residuals,
        )?;
        Ok(hyb_build_est(&est_in))
    }
}

fn find_anded_match<H: HybPlanHost>(
    h: &mut H,
    indexes: &[HybIndexMeta],
    ris: &[HybRiInfo],
    allow_multi: bool,
) -> Result<Option<(HybPtr, u32, Vec<HybPtr>, Vec<HybPtr>, Vec<HybPtr>, bool)>, SiftError> {
    for ix in indexes {
        if !ix.is_text {
            continue;
        }
        let mut matches = Vec::new();
        let mut mexprs = Vec::new();
        let mut queries = Vec::new();
        let mut qparam = false;
        for ri in ris {
            if let Some((q, runtime_ok, _, has_p)) = h.match_clause(ri.clause, ix.ix)? {
                if (!matches.is_empty() && !allow_multi) || !runtime_ok {
                    return Ok(None);
                }
                matches.push(ri.ri);
                mexprs.push(ri.clause);
                queries.push(q);
                qparam |= has_p;
            }
        }
        if !matches.is_empty() {
            return Ok(Some((ix.ix, ix.indexoid, matches, mexprs, queries, qparam)));
        }
    }
    Ok(None)
}

fn pick_store<H: HybPlanHost>(
    h: &mut H,
    indexes: &[HybIndexMeta],
    ris: &[HybRiInfo],
    matches: &[HybPtr],
    for_agg: bool,
) -> Result<Option<(bool, HybPtr, u32, HybPtr)>, SiftError> {
    let (is_tbl, tbl_oid) = h.open_table_store()?;
    if is_tbl {
        return Ok(Some((true, HybPtr(0), tbl_oid, HybPtr(0))));
    }
    let col_cands: Vec<&HybIndexMeta> = indexes.iter().filter(|ix| ix.is_col_cand).collect();
    if col_cands.is_empty() {
        return Ok(None);
    }
    let chosen = if col_cands.len() == 1 {
        col_cands[0]
    } else {
        let mut irs = Vec::with_capacity(col_cands.len());
        let allow_or = matches.is_empty();
        for &ix in &col_cands {
            let cr = h.open_col_index(ix.ix)?;
            let mut pushed = 0i32;
            let mut lead = false;
            for ri in ris {
                if matches.contains(&ri.ri) || ri.pseudoconstant || ri.volatile {
                    continue;
                }
                if ri.is_keyset {
                    let r = h.push_qual(false, ix.ix, cr, ri.keyset_arg)?;
                    if r.ok && r.kind == HYB_SHQ_STD {
                        lead |= r.col == 0;
                        pushed += 1;
                    }
                } else if allow_or && ri.is_or {
                    let mut best = 0i32;
                    for arm in h.or_args(ri.clause)? {
                        let (conjs, _) = h.and_conjuncts(arm)?;
                        let mut n = 0i32;
                        let mut ok = true;
                        for c in conjs {
                            let r = h.push_qual(false, ix.ix, cr, c)?;
                            if r.ok {
                                lead |= r.col == 0;
                                n += 1;
                            } else {
                                ok = false;
                            }
                        }
                        if ok && n > best {
                            best = n;
                        }
                    }
                    pushed += best;
                } else {
                    let r = h.push_qual(false, ix.ix, cr, ri.clause)?;
                    if r.ok {
                        lead |= r.col == 0;
                        pushed += 1;
                    }
                }
            }
            let (held, total_needed) = h.count_held_vars(ix.ix, cr, matches, for_agg)?;
            h.close_col_index(cr)?;
            irs.push(HybIndexCand {
                pushed,
                held,
                ncols: ix.ncols,
                covers: held == total_needed,
                lead,
            });
        }
        let Some(bi) = hyb_pick_best_col_index(for_agg, &irs) else {
            return Ok(None);
        };
        col_cands[bi]
    };
    let cr = h.open_col_index(chosen.ix)?;
    Ok(Some((false, chosen.ix, chosen.indexoid, cr)))
}

fn find_or_match<H: HybPlanHost>(
    h: &mut H,
    indexes: &[HybIndexMeta],
    ris: &[HybRiInfo],
    is_table: bool,
    col_ix: HybPtr,
    colrel: HybPtr,
) -> Result<Option<(HybPtr, u32, HybPtr, HybPtr, HybPtr, Vec<HybPtr>, Vec<i32>)>, SiftError> {
    for ix in indexes {
        if !ix.is_text {
            continue;
        }
        for ri in ris {
            if !ri.is_or || ri.or_len != 2 || ri.pseudoconstant || ri.volatile {
                continue;
            }
            let args = h.or_args(ri.clause)?;
            if args.len() != 2 {
                continue;
            }
            for side in 0..2 {
                let m = args[side];
                let Some((q, _, is_nonnull_const, _)) = h.match_clause(m, ix.ix)? else {
                    continue;
                };
                if !is_nonnull_const {
                    continue;
                }
                let (conjs, any_bad) = h.and_conjuncts(args[1 - side])?;
                if any_bad {
                    continue;
                }
                let mut quals = Vec::new();
                let mut qinfo = Vec::new();
                let mut ok = true;
                for c in conjs {
                    let r = h.push_qual(is_table, col_ix, colrel, c)?;
                    if !r.ok {
                        ok = false;
                        break;
                    }
                    quals.push(r.norm);
                    qinfo.extend_from_slice(&[r.kind, r.col, i32::from(r.fold)]);
                }
                if ok {
                    return Ok(Some((ix.ix, ix.indexoid, ri.ri, m, q, quals, qinfo)));
                }
            }
        }
    }
    Ok(None)
}

fn classify_quals<H: HybPlanHost>(
    h: &mut H,
    st: &mut PlanState,
    ris: &[HybRiInfo],
) -> Result<bool, SiftError> {
    st.params = st.query_has_param;
    if st.is_table && st.params {
        return Ok(false);
    }
    for ri in ris {
        if st.matches.contains(&ri.ri) {
            continue;
        }
        if ri.pseudoconstant || ri.volatile || ri.has_score {
            return Ok(false);
        }
        if st.is_table {
            let r = h.push_qual(true, HybPtr(0), HybPtr(0), ri.clause)?;
            if !r.ok {
                return Ok(false);
            }
            st.quals.push(r.norm);
            st.qinfo.extend_from_slice(&[HYB_SHQ_STD, 0, 0]);
            st.clauses.push(ri.clause);
            continue;
        }
        if ri.is_keyset {
            st.keyset = ri.clause;
            let r = h.push_qual(false, st.col_ix, st.colrel, ri.keyset_arg)?;
            if r.ok && r.kind == HYB_SHQ_STD {
                st.quals.push(r.norm);
                st.key_set = ri.keyset_arg;
                let cap = h.key_set_cap(ri.keyset_arg)?;
                st.qinfo.extend_from_slice(&[HYB_SHQ_KEYSET, r.col, cap]);
            }
            continue;
        }
        st.clauses.push(ri.clause);
        let r = h.push_qual(false, st.col_ix, st.colrel, ri.clause)?;
        if r.ok {
            st.quals.push(r.norm);
            st.qinfo
                .extend_from_slice(&[r.kind, r.col, i32::from(r.fold)]);
            st.params |= r.has_param;
        } else {
            st.residuals.push(ri.clause);
            st.res_is_exists.push(ri.is_exists);
        }
    }
    Ok(true)
}

fn setup_plan<H: HybPlanHost>(
    h: &mut H,
    for_agg: bool,
) -> Result<Option<(PlanState, Vec<HybRiInfo>, i32, bool, bool)>, SiftError> {
    let (ok, fmt_ver, is_part, is_sing) = h.shape_ok(for_agg)?;
    if !ok {
        return Ok(None);
    }
    let indexes = h.rel_indexes()?;
    let ris = h.rel_restrictions()?;
    if let Some((tix, toid, ms, mexprs, qs, qp)) =
        find_anded_match(h, &indexes, &ris, fmt_ver >= HYB_FMT_2_1)?
    {
        let Some((is_tbl, cix, soid, cr)) = pick_store(h, &indexes, &ris, &ms, for_agg)? else {
            return Ok(None);
        };
        return Ok(Some((
            PlanState::new(NewArgs {
                text_ix: tix,
                text_oid: toid,
                is_table: is_tbl,
                col_ix: cix,
                store_oid: soid,
                colrel: cr,
                disjunct: false,
                matches: ms,
                match_exprs: mexprs,
                queries: qs,
                query_has_param: qp,
                quals: Vec::new(),
                qinfo: Vec::new(),
            }),
            ris,
            fmt_ver,
            is_part,
            is_sing,
        )));
    }
    if !ris.iter().any(|r| r.is_or) {
        return Ok(None);
    }
    let Some((is_tbl, cix, soid, cr)) = pick_store(h, &indexes, &ris, &[], for_agg)? else {
        return Ok(None);
    };
    let Some((tix, toid, mri, mexpr, q, quals, qinfo)) =
        find_or_match(h, &indexes, &ris, is_tbl, cix, cr)?
    else {
        if cr.0 != 0 {
            h.close_col_index(cr)?;
        }
        return Ok(None);
    };
    Ok(Some((
        PlanState::new(NewArgs {
            text_ix: tix,
            text_oid: toid,
            is_table: is_tbl,
            col_ix: cix,
            store_oid: soid,
            colrel: cr,
            disjunct: true,
            matches: vec![mri],
            match_exprs: vec![mexpr],
            queries: vec![q],
            query_has_param: false,
            quals,
            qinfo,
        }),
        ris,
        fmt_ver,
        is_part,
        is_sing,
    )))
}

fn or_ok<H: HybPlanHost>(
    h: &mut H,
    st: &mut PlanState,
    ris: &[HybRiInfo],
) -> Result<bool, SiftError> {
    if ris.iter().any(|r| !st.matches.contains(&r.ri) && r.is_or) {
        return Ok(false);
    }
    Ok(classify_quals(h, st, ris)? && st.keyset.0 == 0 && !h.has_score_exprs()?)
}

fn with_colrel_cleanup<H: HybPlanHost>(
    h: &mut H,
    colrel: HybPtr,
    f: impl FnOnce(&mut H) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let res = f(h);
    if colrel.0 != 0 {
        h.close_col_index(colrel)?;
    }
    res
}

/// Full safe Rust driver for `sift_hybrid_pathlist`.
pub fn hyb_run_scan_pathlist<H: HybPlanHost>(h: &mut H) -> Result<(), SiftError> {
    let Some((mut st, ris, fmt_ver, is_part, is_sing)) = setup_plan(h, false)? else {
        return Ok(());
    };
    let colrel = st.colrel;
    with_colrel_cleanup(h, colrel, |h| {
        let proceed = if st.disjunct {
            or_ok(h, &mut st, &ris)?
        } else {
            classify_quals(h, &mut st, &ris)?
                && (!st.quals.is_empty()
                    || hyb_wide_scan_ok(fmt_ver, is_part, is_sing, st.queries.len() as i32))
        };
        if !proceed {
            return Ok(());
        }
        let residual = !st.residuals.is_empty();
        let (ranked, limit_k, skip) = if st.disjunct {
            (false, 0, false)
        } else {
            let (rk, _, lk, skip_ranked) =
                h.scan_order_and_limit(!st.quals.is_empty(), residual)?;
            (rk, lk, skip_ranked)
        };
        if skip {
            return Ok(());
        }
        let reads_score = h.has_score_exprs()?;
        let calc = st.build_est(h, false, ranked, limit_k, reads_score)?;
        let ce = h.eval_costs(&calc, false, st.disjunct)?;
        let (par_safe, cheapest) = h.can_parallel_scan(
            st.disjunct,
            ranked,
            limit_k,
            st.keyset,
            &st.queries,
            &st.quals,
            &st.clauses,
        )?;
        let ch = hyb_decide_scan_path(&HybScanChoiceIn {
            is_table: st.is_table,
            disjunct: st.disjunct,
            params: st.params,
            ranked,
            covered: calc.covered,
            residual,
            par_safe,
            both_apply: ce.both_apply,
            dir: ce.dir,
            nqueries: st.queries.len() as i32,
            text_oid: st.text_oid,
            store_oid: st.store_oid,
            limit_k,
            rows: calc.rows,
            sel_bm25: calc.sel_bm25,
            sel_col: calc.sel_col,
            cost_col_to_bm25: ce.cost_col_to_bm25,
            cost_bm25_to_col: ce.cost_bm25_to_col,
            cost_or: ce.cost_or,
            cheapest_total: cheapest,
        });
        if ch.emit {
            h.emit_scan_path(
                &ch,
                &calc.est_consts,
                st.text_ix,
                ranked,
                par_safe,
                &st.qinfo,
                &st.queries,
                &st.quals,
                &st.clauses,
            )?;
        }
        Ok(())
    })
}

/// Full safe Rust driver for `sift_hybrid_agg_paths`.
pub fn hyb_run_agg_paths<H: HybPlanHost>(h: &mut H) -> Result<(), SiftError> {
    let Some((mut st, ris, _, _, _)) = setup_plan(h, true)? else {
        return Ok(());
    };
    let colrel = st.colrel;
    with_colrel_cleanup(h, colrel, |h| {
        let ok = if st.disjunct {
            ris.len() == 1 && or_ok(h, &mut st, &ris)?
        } else {
            classify_quals(h, &mut st, &ris)?
        };
        if !ok {
            return Ok(());
        }
        let comp = h.compile_agg(st.is_table, st.col_ix, st.colrel, st.disjunct)?;
        if !comp.ok || comp.score_outside || (st.disjunct && (comp.reads_score || !comp.or_cols_ok))
        {
            return Ok(());
        }
        let reads_score = !st.disjunct && comp.reads_score;
        let calc = st.build_est(h, true, false, 0, reads_score)?;
        let (sk_first, est_groups, cpu_tuple, cheapest_out, max_par) = h.agg_cost_inputs(
            calc.rows * calc.sel_bm25,
            calc.rows * calc.sel_bm25 * calc.sel_col,
            !st.disjunct && !st.params,
            comp.nkeys,
        )?;
        let ce = h.eval_costs(&calc, true, st.disjunct)?;
        let ch = hyb_decide_agg_path(&HybAggChoiceIn {
            is_table: st.is_table,
            disjunct: st.disjunct,
            params: st.params,
            residual: !st.residuals.is_empty(),
            both_apply: ce.both_apply,
            search_key_first: sk_first,
            dir: ce.dir,
            max_par_workers: max_par,
            nqueries: st.queries.len() as i32,
            nkeys: comp.nkeys,
            nsets: comp.nsets,
            text_oid: st.text_oid,
            store_oid: st.store_oid,
            est_groups,
            cpu_tuple_cost: cpu_tuple,
            cost_col_to_bm25: ce.cost_col_to_bm25,
            cost_bm25_to_col: ce.cost_bm25_to_col,
            cost_or_agg: ce.cost_or,
            cheapest_out,
        });
        if ch.refuse_search {
            h.refuse_search()?;
        } else if ch.emit_serial || ch.emit_par {
            h.emit_agg_path(
                &ch,
                &calc,
                &st.qinfo,
                &st.queries,
                &st.quals,
                &st.residuals,
                &st.res_is_exists,
            )?;
        }
        Ok(())
    })
}
