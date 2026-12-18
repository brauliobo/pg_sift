/*
 * agg/star/lazy.c - on-demand B-tree point probing with per-query memoization
 * for selective LEFT JOIN LATERAL and DISTINCT ON lookup dimensions (agg/star/lazy.h).
 */
/* check-memory: allow-allocs memo and cached rows are bounded by the star dimension budget */
#include "postgres.h"

#include "access/genam.h"
#include "access/nbtree.h"
#include "access/relscan.h"
#include "access/skey.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/instrument.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/bufmgr.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/datum.h"
#include "agg/safety.h"
#include "agg/star/int.h"
#include "agg/star/lazy.h"
#include "agg/plan_id.h"
#include "agg/exec/int.h"
#include "agg/star/lazy_int.h"
#include "agg/star/row.h"
#include "core/compat.h"
#include "core/memtrack.h"

#define LAZY_MIN_TUPLES 1000.0
#define LAZY_MIN_PAGES 16

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static PlanState *
single_child(PlanState *ps)
{
	if (IsA(ps, SubqueryScanState))
		return ((SubqueryScanState *) ps)->subplan;
	return outerPlanState(ps);
}

static const Var *
trace_var(PlanState *ps, PlanState *stop, AttrNumber resno)
{
	for (;;)
	{
		const TargetEntry *te = get_tle_by_resno(ps->plan->targetlist, resno);
		const Node *e = te != NULL ? strip_relabel((const Node *) te->expr) : NULL;
		const Var  *v;

		if (e == NULL || !IsA(e, Var))
			return NULL;
		v = (const Var *) e;
		if (v->varlevelsup != 0 || !bms_is_empty(v->varnullingrels))
			return NULL;
		if (ps == stop)
			return v;
		if (IsA(ps, SubqueryScanState))
		{
			if (v->varno != ((const SubqueryScan *) ps->plan)->scan.scanrelid)
				return NULL;
			ps = ((SubqueryScanState *) ps)->subplan;
		}
		else if (v->varno == OUTER_VAR && outerPlanState(ps) != NULL)
			ps = outerPlanState(ps);
		else if (v->varno == INNER_VAR && innerPlanState(ps) != NULL)
			ps = innerPlanState(ps);
		else
			return NULL;
		resno = v->varattno;
	}
}

static bool
lazy_key_type_ok(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID ||
		typid == TEXTOID || typid == VARCHAROID || typid == BPCHAROID;
}

static const NestLoopParam *
find_nl_param(const NestLoop *loop, const Node *expr)
{
	const Param *p = (const Param *) strip_relabel(expr);

	if (loop == NULL || p == NULL || !IsA(p, Param) || p->paramkind != PARAM_EXEC)
		return NULL;
	foreach_node(NestLoopParam, nlp, loop->nestParams)
		if (nlp->paramno == p->paramid)
			return nlp;
	return NULL;
}

static bool
match_index_for_keys(Relation ix, int nkeys, const AttrNumber *key_attnum,
					 const Oid *key_typid, const Oid *key_coll,
					 Index scanrelid, List *static_quals,
					 AttrNumber *idx_col, RegProcedure *eq_proc,
					 int *nconst_out, ScanKeyData *const_skey)
{
	const int	indnkeyatts = ix->rd_index->indnkeyatts;
	List	   *ix_exprs = NIL;
	ListCell   *ecell = NULL;
	bool		loaded_exprs = false;

	if (ix->rd_rel->relam != BTREE_AM_OID || !ix->rd_index->indisvalid || !ix->rd_index->indisready ||
		indnkeyatts < nkeys)
		return false;
	if (sift_star_lazy_match_index_keys_at(ix, 0, nkeys, key_attnum, key_typid, key_coll, idx_col, eq_proc))
	{
		if (nconst_out != NULL)
			*nconst_out = 0;
		return true;
	}
	if (nconst_out == NULL || static_quals == NIL)
		return false;
	for (int c = 0; c < SIFT_STAR_MAX_KEYS && c + 1 + nkeys <= indnkeyatts; c++)
	{
		Node	   *ix_expr = NULL;

		if (ix->rd_index->indkey.values[c] == 0)
		{
			if (!loaded_exprs)
			{
				ix_exprs = RelationGetIndexExpressions(ix);
				ecell = list_head(ix_exprs);
				loaded_exprs = true;
			}
			if (ecell == NULL)
				break;
			ix_expr = copyObject(lfirst(ecell));
			ecell = lnext(ix_exprs, ecell);
			if (scanrelid != 1)
				ChangeVarNodes(ix_expr, 1, scanrelid, 0);
		}
		if (!sift_star_lazy_match_const_col(ix, c, ix_expr, scanrelid, static_quals,
											const_skey != NULL ? &const_skey[c] : NULL))
			break;
		if (sift_star_lazy_match_index_keys_at(ix, c + 1, nkeys, key_attnum, key_typid, key_coll, idx_col, eq_proc))
		{
			*nconst_out = c + 1;
			return true;
		}
	}
	return false;
}

static bool
index_matches_tiebreak(Relation ix, int nconst, const SiftStarLazy *lz, ScanDirection *dir_out)
{
	bool		fwd_ok = true,
				bwd_ok = true;

	if (lz->ntb <= 0 || ix->rd_index->indnkeyatts < nconst + lz->nkeys + lz->ntb)
		return false;
	for (int i = 0; i < lz->ntb; i++)
	{
		const int	c = nconst + lz->nkeys + i;
		const int16 opt = ix->rd_indoption[c];
		const bool	ind_desc = (opt & INDOPTION_DESC) != 0;
		const bool	ind_nfirst = (opt & INDOPTION_NULLS_FIRST) != 0;
		const int	strat = get_op_opfamily_strategy(lz->tb_op[i], ix->rd_opfamily[c]);
		bool		want_desc;

		if (ix->rd_index->indkey.values[c] != lz->tb_attnum[i] ||
			(OidIsValid(lz->tb_coll[i]) && ix->rd_indcollation[c] != lz->tb_coll[i]) ||
			(strat != BTLessStrategyNumber && strat != BTGreaterStrategyNumber))
			return false;
		want_desc = (strat == BTGreaterStrategyNumber);
		fwd_ok &= (ind_desc == want_desc && ind_nfirst == lz->tb_nulls_first[i]);
		bwd_ok &= ((!ind_desc) == want_desc && (!ind_nfirst) == lz->tb_nulls_first[i]);
	}
	if (fwd_ok)
	{
		*dir_out = ForwardScanDirection;
		return true;
	}
	if (bwd_ok)
	{
		*dir_out = BackwardScanDirection;
		return true;
	}
	return false;
}

static void
setup_range_scan(SiftStarLazy *lz)
{
	const int	last_key_pos = lz->nkeys - 1;
	const int	last_col = lz->nconst + last_key_pos;
	const int	last_k = lz->col_to_key[last_key_pos];
	Oid			opcintype,
				ge_opr,
				le_opr;
	RegProcedure ge_proc,
				le_proc;

	if (lz->dir != ForwardScanDirection || lz->nkeys < 1 || lz->rd.key[last_k].cls != SSC_INT ||
		(lz->index->rd_indoption[last_col] & INDOPTION_DESC) != 0)
		return;
	opcintype = lz->index->rd_opcintype[last_col];
	ge_opr = get_opfamily_member(lz->index->rd_opfamily[last_col], opcintype, lz->key_typid[last_k], BTGreaterEqualStrategyNumber);
	if (!OidIsValid(ge_opr))
		ge_opr = get_opfamily_member(lz->index->rd_opfamily[last_col], lz->key_typid[last_k], lz->key_typid[last_k], BTGreaterEqualStrategyNumber);
	le_opr = get_opfamily_member(lz->index->rd_opfamily[last_col], opcintype, lz->key_typid[last_k], BTLessEqualStrategyNumber);
	if (!OidIsValid(le_opr))
		le_opr = get_opfamily_member(lz->index->rd_opfamily[last_col], lz->key_typid[last_k], lz->key_typid[last_k], BTLessEqualStrategyNumber);
	if (!OidIsValid(ge_opr) || !OidIsValid(le_opr))
		return;
	ge_proc = get_opcode(ge_opr);
	le_proc = get_opcode(le_opr);
	if (!RegProcedureIsValid(ge_proc) || !RegProcedureIsValid(le_proc))
		return;
	lz->can_range = true;
	lz->range_ge_proc = ge_proc;
	lz->range_le_proc = le_proc;
}

static bool
index_pred_ok(Relation ix, Index scanrelid, Oid scan_ix_oid, List *static_quals)
{
	List	   *pred = RelationGetIndexPredicate(ix);

	if (pred == NIL)
		return true;
	if (OidIsValid(scan_ix_oid) && RelationGetRelid(ix) == scan_ix_oid)
		return true;
	if (static_quals == NIL)
		return false;
	pred = copyObject(pred);
	if (scanrelid != 1)
		ChangeVarNodes((Node *) pred, 1, scanrelid, 0);
	return predicate_implied_by(pred, static_quals, false);
}

static Oid
scan_index_oid(PlanState *scan_ps)
{
	if (IsA(scan_ps, IndexScanState))
		return RelationGetRelid(((IndexScanState *) scan_ps)->iss_RelationDesc);
	if (IsA(scan_ps, IndexOnlyScanState))
		return RelationGetRelid(((IndexOnlyScanState *) scan_ps)->ioss_RelationDesc);
	if (IsA(scan_ps, BitmapHeapScanState))
	{
		PlanState  *outer = outerPlanState(scan_ps);

		if (outer != NULL && IsA(outer, BitmapIndexScanState))
			return RelationGetRelid(((BitmapIndexScanState *) outer)->biss_RelationDesc);
	}
	return InvalidOid;
}

static bool
extract_tiebreak_cols(SiftStarLazy *lz, PlanState *sort_ps, PlanState *scan_ps, Index scanrelid,
					  const Sort *s, int start_col)
{
	const int	ntb = s->numCols - start_col;

	if (ntb < 0 || ntb > SIFT_STAR_MAX_KEYS)
		return false;
	lz->ntb = ntb;
	for (int i = 0; i < ntb; i++)
	{
		const int	si = start_col + i;
		const Var  *v = sift_star_lazy_resolve_ios_var(scan_ps, trace_var(sort_ps, scan_ps, s->sortColIdx[si]));

		if (v == NULL || v->varno != scanrelid || v->varattno <= 0)
			return false;
		lz->tb_attnum[i] = v->varattno;
		lz->tb_op[i] = s->sortOperators[si];
		lz->tb_coll[i] = s->collations[si];
		lz->tb_nulls_first[i] = s->nullsFirst[si];
		memset(&lz->tb_ssup[i], 0, sizeof(SortSupportData));
		lz->tb_ssup[i].ssup_cxt = lz->cx;
		lz->tb_ssup[i].ssup_collation = s->collations[si];
		lz->tb_ssup[i].ssup_nulls_first = s->nullsFirst[si];
		PrepareSortSupportFromOrderingOp(s->sortOperators[si], &lz->tb_ssup[i]);
	}
	return true;
}

static bool
init_probed_lazy(SiftStarLazy *lz, PlanState *ps, const SiftAggXDim *xd)
{
	PlanState  *join = NULL;
	PlanState  *inner = ps;
	PlanState  *sort_ps = NULL;
	bool		has_limit_one = false;
	bool		is_ios = false;
	Index		scanrelid;
	List	   *indexqualorig;
	List	   *plan_qual;
	List	   *quals = NIL;
	uint32		matched_keys = 0;

	while (!IsA(inner->plan, IndexScan) && !IsA(inner->plan, IndexOnlyScan))
	{
		const Plan *plan = inner->plan;

		if (plan->qual != NIL)
			return false;
		switch (nodeTag(plan))
		{
			case T_NestLoop:
				{
					const NestLoop *loop = (const NestLoop *) plan;

					if (join != NULL || loop->join.jointype != JOIN_INNER || loop->join.joinqual != NIL)
						return false;
					join = inner;
					inner = innerPlanState(inner);
					break;
				}
			case T_Limit:
				{
					const Limit *lim = (const Limit *) plan;
					const Const *cnt = (const Const *) lim->limitCount;

					if (join == NULL || has_limit_one || lim->limitOffset != NULL ||
						lim->limitOption != LIMIT_OPTION_COUNT || cnt == NULL || !IsA(cnt, Const) ||
						cnt->consttype != INT8OID || cnt->constisnull || DatumGetInt64(cnt->constvalue) != 1)
						return false;
					has_limit_one = true;
					lz->limit_ps = inner;
					inner = single_child(inner);
					break;
				}
			case T_Sort:
			case T_IncrementalSort:
				if (join == NULL || !has_limit_one || sort_ps != NULL)
					return false;
				sort_ps = inner;
				inner = single_child(inner);
				break;
			case T_Result:
				if (((const Result *) plan)->resconstantqual != NULL)
					return false;
				inner = single_child(inner);
				break;
			case T_Memoize:
			case T_SubqueryScan:
				inner = single_child(inner);
				break;
			default:
				return false;
		}
		if (inner == NULL)
			return false;
	}
	if (join == NULL || !has_limit_one)
		return false;
	if (outerPlanState(join) != NULL && IsA(outerPlanState(join), CustomScanState) &&
		sift_has_agg_spec((const CustomScan *) outerPlanState(join)->plan))
	{
		const SiftAggState *kst = (const SiftAggState *) outerPlanState(join);

		if (kst->spec->nord > 0 && kst->nsources == 1 && kst->sources[0].ops != NULL &&
			kst->sources[0].ops->preagg != NULL && kst->sources[0].ops->preagg->keeps_cubes != NULL &&
			kst->sources[0].ops->preagg->keeps_cubes(kst->spec->relid, kst->spec->is_table))
			return false;
	}
	is_ios = IsA(inner->plan, IndexOnlyScan);
	lz->iss_ps = inner;
	lz->heap = ((ScanState *) inner)->ss_currentRelation;
	scanrelid = ((Scan *) inner->plan)->scanrelid;
	plan_qual = inner->plan->qual;
	if (is_ios)
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) inner->plan;

		lz->index = ((IndexOnlyScanState *) inner)->ioss_RelationDesc;
		lz->dir = ios->indexorderdir;
		indexqualorig = (List *) sift_star_lazy_rewrite_ios_expr((Node *) ios->indexqual, ios->indextlist);
		plan_qual = (List *) sift_star_lazy_rewrite_ios_expr((Node *) plan_qual, ios->indextlist);
	}
	else
	{
		lz->index = ((IndexScanState *) inner)->iss_RelationDesc;
		lz->dir = ((IndexScan *) inner->plan)->indexorderdir;
		indexqualorig = ((IndexScan *) inner->plan)->indexqualorig;
	}
	lz->close_index = false;

	foreach_ptr(Node, q, indexqualorig)
	{
		const OpExpr *op = (const OpExpr *) q;
		bool		is_key = false;

		if (IsA(op, OpExpr) && list_length(op->args) == 2)
		{
			for (int side = 0; side < 2 && !is_key; side++)
			{
				const Var  *v = (const Var *) strip_relabel(list_nth(op->args, side));
				const NestLoopParam *nlp = find_nl_param((const NestLoop *) join->plan, list_nth(op->args, 1 - side));

				if (nlp == NULL || v == NULL || !IsA(v, Var) || v->varno != scanrelid ||
					v->varattno <= 0 || op->opno != lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr)
					continue;
				for (int k = 0; k < xd->nkeys; k++)
				{
					const Var  *kv = trace_var(ps, join, xd->kcol[k]);

					if (kv != NULL && kv->varno == OUTER_VAR && kv->varattno == nlp->paramval->varattno)
					{
						lz->key_attnum[k] = v->varattno;
						lz->key_typid[k] = getBaseType(v->vartype);
						lz->key_coll[k] = v->varcollid;
						matched_keys |= UINT32_C(1) << k;
						is_key = true;
						break;
					}
				}
			}
		}
		if (!is_key)
			quals = lappend(quals, q);
	}
	if (matched_keys != (UINT32_C(1) << xd->nkeys) - 1)
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if (!lazy_key_type_ok(lz->key_typid[k]))
			return false;
	for (int p = 0; p < xd->npay; p++)
	{
		const Var  *v = trace_var(ps, join, xd->pcol[p]);

		if (v == NULL || v->varno != INNER_VAR)
			return false;
		v = sift_star_lazy_resolve_ios_var(inner, trace_var(innerPlanState(join), inner, v->varattno));
		if (v == NULL || v->varno != scanrelid || v->varattno <= 0)
			return false;
		lz->pay_attnum[p] = v->varattno;
	}
	quals = list_concat(quals, list_copy(plan_qual));
	if (sort_ps != NULL && !extract_tiebreak_cols(lz, sort_ps, inner, scanrelid, (const Sort *) sort_ps->plan, 0))
		return false;
	{
		Relation	plan_ix = lz->index;
		Oid			scan_ix = RelationGetRelid(plan_ix);
		ScanDirection mdir;
		bool		have_ix = match_index_for_keys(plan_ix, xd->nkeys, lz->key_attnum, lz->key_typid, lz->key_coll,
												   scanrelid, quals, lz->idx_col, lz->key_eq_proc,
												   &lz->nconst, lz->const_skey);
		bool		tb_matched = false;

		if (have_ix && sort_ps != NULL && index_matches_tiebreak(plan_ix, lz->nconst, lz, &mdir))
		{
			lz->dir = mdir;
			lz->ntb = 0;
			tb_matched = true;
		}
		if (!have_ix || (sort_ps != NULL && !tb_matched))
		{
			List	   *ixlist = RelationGetIndexList(lz->heap);

			if (!have_ix)
				lz->index = NULL;
			foreach_oid(ix_oid, ixlist)
			{
				Relation	ix;
				AttrNumber	cand_col[SIFT_STAR_MAX_KEYS];
				RegProcedure cand_eq[SIFT_STAR_MAX_KEYS];
				ScanKeyData cand_const[SIFT_STAR_MAX_KEYS];
				int			cand_nconst = 0;

				if (ix_oid == scan_ix)
					continue;
				ix = index_open(ix_oid, AccessShareLock);
				if (match_index_for_keys(ix, xd->nkeys, lz->key_attnum, lz->key_typid, lz->key_coll,
										 scanrelid, quals, cand_col, cand_eq, &cand_nconst, cand_const) &&
					index_pred_ok(ix, scanrelid, scan_ix, quals))
				{
					const bool	ordered = sort_ps != NULL && index_matches_tiebreak(ix, cand_nconst, lz, &mdir);

					if (!have_ix || ordered)
					{
						sift_star_lazy_set_index(lz, ix, cand_col, cand_eq, cand_nconst, cand_const,
												 ordered ? mdir : ForwardScanDirection);
						have_ix = true;
						if (ordered)
						{
							lz->ntb = 0;
							break;
						}
						if (sort_ps == NULL)
							break;
						continue;
					}
				}
				index_close(ix, AccessShareLock);
			}
			list_free(ixlist);
			if (!have_ix)
				return false;
		}
	}
	lz->qual_nodes = copyObject(quals);
	if (scanrelid != 1)
		ChangeVarNodes((Node *) lz->qual_nodes, scanrelid, 1, 0);
	lz->qual = quals != NIL ? ExecInitQual(quals, NULL) : NULL;
	return true;
}

static bool
cols_match_keys(const SiftStarLazy *lz, PlanState *top, PlanState *scan_ps, Index scanrelid, const AttrNumber *cols, int nkeys)
{
	uint32		seen = 0;

	for (int i = 0; i < nkeys; i++)
	{
		const Var  *v = trace_var(top, scan_ps, cols[i]);
		int			k;

		if (v == NULL || v->varno != scanrelid)
			return false;
		for (k = 0; k < nkeys; k++)
			if (lz->key_attnum[k] == v->varattno)
				break;
		if (k == nkeys || (seen & (UINT32_C(1) << k)))
			return false;
		seen |= UINT32_C(1) << k;
	}
	return true;
}

static bool
init_unprobed_lazy(SiftStarLazy *lz, PlanState *ps, const SiftAggXDim *xd)
{
	PlanState  *cur = ps;
	PlanState  *uniq_ps = NULL;
	PlanState  *sort_ps = NULL;
	const Scan *scan;
	Relation	heap;
	List	   *quals = NIL;
	Oid			scan_ix;

	while (!IsA(cur->plan, SeqScan) && !IsA(cur->plan, IndexScan) &&
		   !IsA(cur->plan, IndexOnlyScan) && !IsA(cur->plan, BitmapHeapScan))
	{
		const Plan *plan = cur->plan;

		if (plan->qual != NIL)
			return false;
		if (IsA(plan, Unique))
		{
			if (uniq_ps != NULL)
				return false;
			uniq_ps = cur;
		}
		else if (IsA(plan, Sort) || IsA(plan, IncrementalSort))
		{
			if (sort_ps != NULL)
				return false;
			sort_ps = cur;
		}
		else if (!IsA(plan, SubqueryScan) &&
				 !(IsA(plan, Result) && ((const Result *) plan)->resconstantqual == NULL))
			return false;
		cur = single_child(cur);
		if (cur == NULL)
			return false;
	}
	if (uniq_ps == NULL && !xd->first_row)
		return false;
	scan = (const Scan *) cur->plan;
	heap = ((ScanState *) cur)->ss_currentRelation;
	if (heap == NULL || (heap->rd_rel->reltuples < LAZY_MIN_TUPLES &&
						 RelationGetNumberOfBlocks(heap) < LAZY_MIN_PAGES))
		return false;
	lz->heap = heap;
	for (int k = 0; k < xd->nkeys; k++)
	{
		const Var  *v = trace_var(ps, cur, xd->kcol[k]);

		if (v == NULL || v->varno != scan->scanrelid || v->varattno <= 0 ||
			!lazy_key_type_ok(getBaseType(v->vartype)))
			return false;
		lz->key_attnum[k] = v->varattno;
		lz->key_typid[k] = getBaseType(v->vartype);
		lz->key_coll[k] = v->varcollid;
	}
	for (int p = 0; p < xd->npay; p++)
	{
		const Var  *v = trace_var(ps, cur, xd->pcol[p]);

		if (v == NULL || v->varno != scan->scanrelid || v->varattno <= 0)
			return false;
		lz->pay_attnum[p] = v->varattno;
	}
	if (uniq_ps != NULL)
	{
		const Unique *u = (const Unique *) uniq_ps->plan;

		if (u->numCols != xd->nkeys || !cols_match_keys(lz, uniq_ps, cur, scan->scanrelid, u->uniqColIdx, xd->nkeys))
			return false;
	}
	if (sort_ps != NULL)
	{
		const Sort *s = (const Sort *) sort_ps->plan;

		if (s->numCols < xd->nkeys || !cols_match_keys(lz, sort_ps, cur, scan->scanrelid, s->sortColIdx, xd->nkeys) ||
			!extract_tiebreak_cols(lz, sort_ps, cur, scan->scanrelid, s, xd->nkeys))
			return false;
	}
	quals = list_copy(scan->plan.qual);
	if (IsA(cur->plan, IndexScan))
		quals = list_concat(quals, list_copy(((const IndexScan *) cur->plan)->indexqualorig));
	else if (IsA(cur->plan, IndexOnlyScan))
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) cur->plan;

		quals = (List *) sift_star_lazy_rewrite_ios_expr((Node *) quals, ios->indextlist);
		quals = list_concat(quals, (List *) sift_star_lazy_rewrite_ios_expr((Node *) ios->indexqual, ios->indextlist));
	}
	else if (IsA(cur->plan, BitmapHeapScan))
		quals = list_concat(quals, list_copy(((const BitmapHeapScan *) cur->plan)->bitmapqualorig));
	scan_ix = scan_index_oid(cur);

	if (uniq_ps != NULL && sort_ps == NULL)
	{
		Relation	ix_rel;
		ScanDirection dir;

		if (IsA(cur, IndexScanState))
		{
			ix_rel = ((IndexScanState *) cur)->iss_RelationDesc;
			dir = ((const IndexScan *) cur->plan)->indexorderdir;
		}
		else if (IsA(cur, IndexOnlyScanState))
		{
			ix_rel = ((IndexOnlyScanState *) cur)->ioss_RelationDesc;
			dir = ((const IndexOnlyScan *) cur->plan)->indexorderdir;
		}
		else
			return false;
		if (!match_index_for_keys(ix_rel, xd->nkeys, lz->key_attnum, lz->key_typid,
								  lz->key_coll, scan->scanrelid, quals,
								  lz->idx_col, lz->key_eq_proc, &lz->nconst, lz->const_skey))
			return false;
		lz->index = ix_rel;
		lz->close_index = false;
		lz->dir = dir;
	}
	else
	{
		List	   *ixlist = RelationGetIndexList(heap);

		lz->dir = ForwardScanDirection;
		foreach_oid(ix_oid, ixlist)
		{
			Relation	ix = index_open(ix_oid, AccessShareLock);
			AttrNumber	cand_col[SIFT_STAR_MAX_KEYS];
			RegProcedure cand_eq[SIFT_STAR_MAX_KEYS];
			ScanKeyData cand_const[SIFT_STAR_MAX_KEYS];
			int			cand_nconst = 0;
			ScanDirection mdir;

			if (match_index_for_keys(ix, xd->nkeys, lz->key_attnum, lz->key_typid,
									 lz->key_coll, scan->scanrelid, quals,
									 cand_col, cand_eq, &cand_nconst, cand_const) &&
				index_pred_ok(ix, scan->scanrelid, scan_ix, quals))
			{
				const bool	ordered = lz->ntb > 0 && index_matches_tiebreak(ix, cand_nconst, lz, &mdir);

				if (lz->index == NULL || ordered)
				{
					sift_star_lazy_set_index(lz, ix, cand_col, cand_eq, cand_nconst, cand_const,
											 ordered ? mdir : ForwardScanDirection);
					if (ordered)
					{
						lz->ntb = 0;
						break;
					}
					if (lz->ntb == 0)
						break;
					continue;
				}
			}
			index_close(ix, AccessShareLock);
		}
		list_free(ixlist);
		if (lz->index == NULL)
			return false;
	}
	lz->qual_nodes = copyObject(quals);
	if (scan->scanrelid != 1)
		ChangeVarNodes((Node *) lz->qual_nodes, scan->scanrelid, 1, 0);
	lz->qual = quals != NIL ? ExecInitQual(quals, NULL) : NULL;
	return true;
}

bool
sift_star_lazy_try(PlanState *ps, const SiftAggExt *x, int d,
				   uint64 budget, double unfiltered_fact_rows,
				   const struct SiftAggScanSrc *fact, MemoryContext cx, SiftStarDim *dim)
{
	const SiftAggXDim *xd = &x->dim[d];
	MemoryContext lzcx, old;
	SiftStarLazy *lz;
	StarRead	rd;
	bool		ok;

	if (ps == NULL || xd->mode != SAGG_J_LEFT_EQUI || xd->null_safe != 0 ||
		xd->nkeys < 1 || xd->nkeys > SIFT_STAR_MAX_KEYS || x->on[d] != NIL || xd->guard_dims != 0)
		return false;
	sift_star_read_of(x, d, budget, &rd);
	if (rd.shape.date_to_ts_mask != 0 || rd.shape.dim_date_to_ts_mask != 0)
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if ((rd.key[k].cls != SSC_INT && rd.key[k].cls != SSC_STR) || !rd.key[k].native)
			return false;
	if (agg_lookup_skip_unsafe(ps, xd->probed, fact))
		return false;
	lzcx = sift_mem_allocset_create(cx, "sift star lazy lookup");
	old = MemoryContextSwitchTo(lzcx);
	lz = palloc0(sizeof(*lz));
	lz->cx = lzcx; lz->dim_cx = cx; lz->probe_cx = sift_mem_allocset_create(lzcx, "sift star lazy probe");
	lz->snapshot = ps->state->es_snapshot; lz->rd = rd;
	lz->nkeys = xd->nkeys; lz->npay = xd->npay; lz->orig_budget = budget;
	ok = xd->probed ? init_probed_lazy(lz, ps, xd) : init_unprobed_lazy(lz, ps, xd);
	if (ok && unfiltered_fact_rows > 0 && unfiltered_fact_rows * 4.0 >= lz->heap->rd_rel->reltuples)
		ok = false;
	if (!ok)
	{
		if (lz->close_index && lz->index != NULL)
			index_close(lz->index, AccessShareLock);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(lzcx);
		return false;
	}
	lz->heap_relid = RelationGetRelid(lz->heap);
	lz->index_relid = RelationGetRelid(lz->index);
	for (int k = 0; k < lz->nkeys; k++)
		lz->col_to_key[lz->idx_col[k] - 1 - lz->nconst] = (uint8) k;
	setup_range_scan(lz);
	sift_star_lazy_shared_bind(lz, ps->state, budget);
	lz->slot = table_slot_create(lz->heap, NULL);
	if (lz->ntb > 0)
		lz->best_slot = table_slot_create(lz->heap, NULL);
	if (lz->qual != NULL)
	{
		lz->econtext = CreateStandaloneExprContext();
		lz->econtext->ecxt_scantuple = lz->slot;
		lz->econtext->ecxt_param_list_info = ps->state->es_param_list_info;
	}
	lz->memo_cap = LAZY_MEMO_INIT;
	lz->memo = palloc0(lz->memo_cap * sizeof(LazyMemoEntry));
	lz->memo_arena_cap = 1024;
	lz->memo_arena = palloc(lz->memo_arena_cap);

	MemoryContextSwitchTo(cx);
	sift_star_dim_init(dim, &rd.shape);
	dim->dense = false;
	dim->unique_keys = true;
	dim->finished = true;
	dim->lazy = lz;
	if (xd->probed)
		sift_agg_exec_detach_bypassed(ps);
	MemoryContextSwitchTo(old);
	return true;
}

void
sift_star_lazy_close(SiftStarLazy *lz)
{
	if (lz == NULL)
		return;
	if (lz->iscan != NULL)
		index_endscan(lz->iscan);
	if (lz->range_iscan != NULL)
		index_endscan(lz->range_iscan);
	if (lz->slot != NULL)
		ExecDropSingleTupleTableSlot(lz->slot);
	if (lz->best_slot != NULL)
		ExecDropSingleTupleTableSlot(lz->best_slot);
	if (lz->econtext != NULL)
		FreeExprContext(lz->econtext, true);
	if (lz->close_index && lz->index != NULL)
		index_close(lz->index, AccessShareLock);
	MemoryContextDelete(lz->cx);
}

bool
sift_star_lazy_shared_hit(const SiftStarLazy *lz)
{
	return lz != NULL && lz->shared_hit;
}

bool
sift_star_lazy_same(const SiftStarLazy *a, const SiftStarLazy *b)
{
	if (a == NULL || b == NULL)
		return a == b;
	if (a->heap_relid != b->heap_relid || a->index_relid != b->index_relid ||
		a->dir != b->dir || a->nkeys != b->nkeys || a->ntb != b->ntb || a->nconst != b->nconst)
		return false;
	for (int k = 0; k < a->nkeys; k++)
		if (a->key_attnum[k] != b->key_attnum[k] || a->key_typid[k] != b->key_typid[k] ||
			a->key_coll[k] != b->key_coll[k])
			return false;
	for (int i = 0; i < a->ntb; i++)
		if (a->tb_attnum[i] != b->tb_attnum[i] || a->tb_op[i] != b->tb_op[i] ||
			a->tb_coll[i] != b->tb_coll[i] || a->tb_nulls_first[i] != b->tb_nulls_first[i])
			return false;
	return equal(a->qual_nodes, b->qual_nodes);
}

bool
sift_star_lazy_same_pay(const SiftStarLazy *a, int pa, const SiftStarLazy *b, int pb)
{
	return a != NULL && b != NULL && pa >= 0 && pa < a->npay && pb >= 0 && pb < b->npay &&
		a->pay_attnum[pa] == b->pay_attnum[pb];
}

typedef struct LazySharedReg
{
	struct LazySharedReg *next;
	const EState *estate;
	MemoryContext cx;
	LazyShared *caches;
	MemoryContextCallback cb;
} LazySharedReg;

static LazySharedReg *lazy_shared_regs;

static void
lazy_shared_reg_gone(void *arg)
{
	LazySharedReg **pp = &lazy_shared_regs;

	for (; *pp != NULL; pp = &(*pp)->next)
		if (*pp == (LazySharedReg *) arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

void
sift_star_lazy_shared_bind(SiftStarLazy *lz, const EState *estate, uint64 budget)
{
	LazySharedReg *reg = NULL;
	LazyShared *sh = NULL;

	if (estate == NULL || estate->es_query_cxt == NULL)
		return;
	for (LazySharedReg *r = lazy_shared_regs; r != NULL; r = r->next)
		if (r->estate == estate)
		{
			reg = r;
			break;
		}
	if (reg == NULL)
	{
		reg = MemoryContextAllocZero(estate->es_query_cxt, sizeof(LazySharedReg));
		reg->estate = estate;
		reg->cx = estate->es_query_cxt;
		reg->cb = (MemoryContextCallback) {.func = lazy_shared_reg_gone, .arg = reg};
		reg->next = lazy_shared_regs;
		lazy_shared_regs = reg;
		MemoryContextRegisterResetCallback(estate->es_query_cxt, &reg->cb);
	}
	for (LazyShared *c = reg->caches; c != NULL; c = c->next)
	{
		bool		same = c->heap_relid == lz->heap_relid && c->index_relid == lz->index_relid &&
			c->snapshot == lz->snapshot && c->dir == lz->dir &&
			c->nkeys == lz->nkeys && c->ntb == lz->ntb && c->nconst == lz->nconst;
		int8		pay_map[SIFT_STAR_MAX_PAY];
		AttrNumber	add_att[SIFT_STAR_MAX_PAY];
		uint8		add_cls[SIFT_STAR_MAX_PAY];
		int			new_npay = c->npay;
		int			nadd = 0;

		for (int k = 0; same && k < lz->nkeys; k++)
			same &= c->key_attnum[k] == lz->key_attnum[k] && c->key_typid[k] == lz->key_typid[k] &&
				c->key_coll[k] == lz->key_coll[k] && c->key_cls[k] == lz->rd.key[k].cls;
		for (int p = 0; same && p < lz->npay; p++)
		{
			int			sp = -1;

			for (int q = 0; q < c->npay; q++)
				if (c->pay_attnum[q] == lz->pay_attnum[p] && c->pay_cls[q] == lz->rd.pay[p].cls)
				{
					sp = q;
					break;
				}
			for (int q = 0; sp < 0 && q < nadd; q++)
				if (add_att[q] == lz->pay_attnum[p] && add_cls[q] == lz->rd.pay[p].cls)
				{
					sp = c->npay + q;
					break;
				}
			if (sp < 0)
			{
				if (new_npay >= SIFT_STAR_MAX_PAY)
					same = false;
				else
				{
					sp = new_npay++;
					add_att[nadd] = lz->pay_attnum[p];
					add_cls[nadd] = lz->rd.pay[p].cls;
					nadd++;
				}
			}
			pay_map[p] = (int8) sp;
		}
		for (int i = 0; same && i < lz->ntb; i++)
			same &= c->tb_attnum[i] == lz->tb_attnum[i] && c->tb_op[i] == lz->tb_op[i] &&
				c->tb_coll[i] == lz->tb_coll[i] && c->tb_nulls_first[i] == lz->tb_nulls_first[i];
		if (same && equal(c->qual_nodes, lz->qual_nodes))
		{
			uint32		mask = 0;

			for (int q = 0; q < nadd; q++)
			{
				c->pay_attnum[c->npay] = add_att[q];
				c->pay_cls[c->npay] = add_cls[q];
				c->npay++;
			}
			sh = c;
			for (int p = 0; p < lz->npay; p++)
			{
				lz->shared_pay_map[p] = pay_map[p];
				mask |= UINT32_C(1) << pay_map[p];
			}
			lz->shared_pay_mask = mask;
			lz->shared_hit = true;
			break;
		}
	}
	if (sh == NULL)
	{
		MemoryContext sh_old = MemoryContextSwitchTo(reg->cx);
		uint32		mask = 0;

		sh = palloc0(sizeof(LazyShared));
		sh->cx = reg->cx;
		sh->heap_relid = lz->heap_relid;
		sh->index_relid = lz->index_relid;
		sh->snapshot = lz->snapshot;
		sh->dir = lz->dir;
		sh->nkeys = lz->nkeys;
		sh->npay = lz->npay;
		sh->ntb = lz->ntb;
		sh->nconst = lz->nconst;
		memcpy(sh->key_attnum, lz->key_attnum, lz->nkeys * sizeof(*sh->key_attnum));
		memcpy(sh->key_typid, lz->key_typid, lz->nkeys * sizeof(*sh->key_typid));
		memcpy(sh->key_coll, lz->key_coll, lz->nkeys * sizeof(*sh->key_coll));
		for (int k = 0; k < lz->nkeys; k++)
			sh->key_cls[k] = lz->rd.key[k].cls;
		memcpy(sh->pay_attnum, lz->pay_attnum, lz->npay * sizeof(*sh->pay_attnum));
		for (int p = 0; p < lz->npay; p++)
		{
			sh->pay_cls[p] = lz->rd.pay[p].cls;
			lz->shared_pay_map[p] = (int8) p;
			mask |= UINT32_C(1) << p;
		}
		lz->shared_pay_mask = mask;
		memcpy(sh->tb_attnum, lz->tb_attnum, lz->ntb * sizeof(*sh->tb_attnum));
		memcpy(sh->tb_op, lz->tb_op, lz->ntb * sizeof(*sh->tb_op));
		memcpy(sh->tb_coll, lz->tb_coll, lz->ntb * sizeof(*sh->tb_coll));
		memcpy(sh->tb_nulls_first, lz->tb_nulls_first, lz->ntb * sizeof(*sh->tb_nulls_first));
		sh->qual_nodes = copyObject(lz->qual_nodes);
		sh->cap = LAZY_MEMO_INIT;
		sh->ht = palloc0(sh->cap * sizeof(LazySharedEnt));
		sh->arena_cap = 1024;
		sh->arena = palloc(sh->arena_cap);
		sh->budget = Max(budget, (uint64) 65536);
		sh->next = reg->caches;
		reg->caches = sh;
		MemoryContextSwitchTo(sh_old);
	}
	lz->shared = sh;
}
