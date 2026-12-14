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
#include "agg/star/row.h"
#include "agg/vexpr/str.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/int_key.h"
#include "core/memtrack.h"

#define LAZY_MEMO_INIT 64
#define LAZY_MIN_TUPLES 1000.0
#define LAZY_MIN_PAGES 16

typedef struct LazyMemoKey
{
	int64		ival[SIFT_STAR_MAX_KEYS];
	uint32		soff[SIFT_STAR_MAX_KEYS];
	uint32		slen[SIFT_STAR_MAX_KEYS];
} LazyMemoKey;

typedef struct LazyMemoEntry
{
	uint64		hash;
	uint32		row;			/* 0 = cached miss, >= 1 = 1-based row in SiftStarDim */
	bool		used;
	LazyMemoKey key;
} LazyMemoEntry;

struct SiftStarLazy
{
	MemoryContext cx, dim_cx, probe_cx;
	Relation	heap, index;
	bool		close_index;
	Oid			heap_relid, index_relid;
	PlanState  *limit_ps, *iss_ps;
	Snapshot	snapshot;
	ScanDirection dir;
	IndexScanDesc iscan;
	TupleTableSlot *slot, *best_slot;
	ExprContext *econtext;
	ExprState  *qual;
	List	   *qual_nodes;
	StarRead	rd;
	int			nkeys, npay;
	AttrNumber	key_attnum[SIFT_STAR_MAX_KEYS], idx_col[SIFT_STAR_MAX_KEYS];
	Oid			key_typid[SIFT_STAR_MAX_KEYS], key_coll[SIFT_STAR_MAX_KEYS];
	RegProcedure key_eq_proc[SIFT_STAR_MAX_KEYS];
	AttrNumber	pay_attnum[SIFT_STAR_MAX_PAY];
	int			ntb;
	AttrNumber	tb_attnum[SIFT_STAR_MAX_KEYS];
	Oid			tb_op[SIFT_STAR_MAX_KEYS], tb_coll[SIFT_STAR_MAX_KEYS];
	bool		tb_nulls_first[SIFT_STAR_MAX_KEYS];
	SortSupportData tb_ssup[SIFT_STAR_MAX_KEYS];
	LazyMemoEntry *memo;
	uint32		memo_cap;
	uint32		memo_used;
	char	   *memo_arena;
	uint64		memo_arena_used, memo_arena_cap, orig_budget;
};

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
					 AttrNumber *idx_col, RegProcedure *eq_proc)
{
	const int	indnkeyatts = ix->rd_index->indnkeyatts;
	uint32		used = 0;

	if (ix->rd_rel->relam != BTREE_AM_OID || !ix->rd_index->indisvalid || !ix->rd_index->indisready ||
		indnkeyatts < nkeys)
		return false;
	for (int k = 0; k < nkeys; k++)
	{
		bool		found = false;

		for (int c = 0; c < nkeys; c++)
		{
			Oid			opcintype;
			Oid			eq_opr;
			RegProcedure proc;

			if ((used & (UINT32_C(1) << c)) || ix->rd_index->indkey.values[c] != key_attnum[k])
				continue;
			if ((key_typid[k] == TEXTOID || key_typid[k] == VARCHAROID || key_typid[k] == BPCHAROID) &&
				ix->rd_indcollation[c] != key_coll[k])
				continue;
			opcintype = ix->rd_opcintype[c];
			eq_opr = get_opfamily_member(ix->rd_opfamily[c], opcintype, key_typid[k], BTEqualStrategyNumber);
			if (!OidIsValid(eq_opr))
				eq_opr = get_opfamily_member(ix->rd_opfamily[c], key_typid[k], key_typid[k], BTEqualStrategyNumber);
			if (!OidIsValid(eq_opr))
				continue;
			proc = get_opcode(eq_opr);
			if (!RegProcedureIsValid(proc))
				continue;
			idx_col[k] = (AttrNumber) (c + 1);
			eq_proc[k] = proc;
			used |= UINT32_C(1) << c;
			found = true;
			break;
		}
		if (!found)
			return false;
	}
	return true;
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
	if (IsA(scan_ps, BitmapHeapScanState))
	{
		PlanState  *outer = outerPlanState(scan_ps);

		if (outer != NULL && IsA(outer, BitmapIndexScanState))
			return RelationGetRelid(((BitmapIndexScanState *) outer)->biss_RelationDesc);
	}
	return InvalidOid;
}

static bool
init_probed_lazy(SiftStarLazy *lz, PlanState *ps, const SiftAggXDim *xd)
{
	PlanState  *join = NULL;
	PlanState  *inner = ps;
	bool		has_limit_one = false;
	IndexScanState *iss;
	IndexScan  *iscan;
	List	   *quals = NIL;
	uint32		matched_keys = 0;

	while (!IsA(inner->plan, IndexScan))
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
			case T_Result:
				if (((const Result *) plan)->resconstantqual != NULL)
					return false;
				inner = single_child(inner);
				break;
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
	iss = (IndexScanState *) inner;
	lz->iss_ps = inner;
	iscan = (IndexScan *) inner->plan;
	lz->heap = iss->ss.ss_currentRelation;
	lz->index = iss->iss_RelationDesc;
	lz->close_index = false;
	lz->dir = iscan->indexorderdir;

	foreach_ptr(Node, q, iscan->indexqualorig)
	{
		const OpExpr *op = (const OpExpr *) q;
		bool		is_key = false;

		if (IsA(op, OpExpr) && list_length(op->args) == 2)
		{
			for (int side = 0; side < 2 && !is_key; side++)
			{
				const Var  *v = (const Var *) strip_relabel(list_nth(op->args, side));
				const NestLoopParam *nlp = find_nl_param((const NestLoop *) join->plan, list_nth(op->args, 1 - side));

				if (nlp == NULL || v == NULL || !IsA(v, Var) || v->varno != iscan->scan.scanrelid ||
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
	if (!match_index_for_keys(lz->index, xd->nkeys, lz->key_attnum, lz->key_typid, lz->key_coll,
							  lz->idx_col, lz->key_eq_proc))
		return false;
	for (int p = 0; p < xd->npay; p++)
	{
		const Var  *v = trace_var(ps, join, xd->pcol[p]);

		if (v == NULL || v->varno != INNER_VAR)
			return false;
		v = trace_var(innerPlanState(join), inner, v->varattno);
		if (v == NULL || v->varno != iscan->scan.scanrelid || v->varattno <= 0)
			return false;
		lz->pay_attnum[p] = v->varattno;
	}
	quals = list_concat(quals, list_copy(iscan->scan.plan.qual));
	lz->qual_nodes = copyObject(quals);
	if (iscan->scan.scanrelid != 1)
		ChangeVarNodes((Node *) lz->qual_nodes, iscan->scan.scanrelid, 1, 0);
	lz->qual = quals != NIL ? ExecInitQual(quals, inner) : NULL;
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

	while (!IsA(cur->plan, SeqScan) && !IsA(cur->plan, IndexScan) && !IsA(cur->plan, BitmapHeapScan))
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
		else if (IsA(plan, Sort))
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

		if (s->numCols < xd->nkeys || s->numCols - xd->nkeys > SIFT_STAR_MAX_KEYS ||
			!cols_match_keys(lz, sort_ps, cur, scan->scanrelid, s->sortColIdx, xd->nkeys))
			return false;
		lz->ntb = s->numCols - xd->nkeys;
		for (int i = 0; i < lz->ntb; i++)
		{
			const int	si = xd->nkeys + i;
			const Var  *v = trace_var(sort_ps, cur, s->sortColIdx[si]);

			if (v == NULL || v->varno != scan->scanrelid || v->varattno <= 0)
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
	}
	quals = list_copy(scan->plan.qual);
	if (IsA(cur->plan, IndexScan))
		quals = list_concat(quals, list_copy(((const IndexScan *) cur->plan)->indexqualorig));
	else if (IsA(cur->plan, BitmapHeapScan))
		quals = list_concat(quals, list_copy(((const BitmapHeapScan *) cur->plan)->bitmapqualorig));
	scan_ix = scan_index_oid(cur);

	if (uniq_ps != NULL && sort_ps == NULL)
	{
		IndexScanState *iss;

		if (!IsA(cur, IndexScanState))
			return false;
		iss = (IndexScanState *) cur;
		if (!match_index_for_keys(iss->iss_RelationDesc, xd->nkeys, lz->key_attnum, lz->key_typid,
								  lz->key_coll, lz->idx_col, lz->key_eq_proc))
			return false;
		lz->index = iss->iss_RelationDesc;
		lz->close_index = false;
		lz->dir = ((const IndexScan *) cur->plan)->indexorderdir;
	}
	else
	{
		List	   *ixlist = RelationGetIndexList(heap);

		lz->dir = ForwardScanDirection;
		foreach_oid(ix_oid, ixlist)
		{
			Relation	ix = index_open(ix_oid, AccessShareLock);

			if (match_index_for_keys(ix, xd->nkeys, lz->key_attnum, lz->key_typid,
									 lz->key_coll, lz->idx_col, lz->key_eq_proc) &&
				index_pred_ok(ix, scan->scanrelid, scan_ix, quals))
			{
				lz->index = ix;
				lz->close_index = true;
				break;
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
	lz->qual = quals != NIL ? ExecInitQual(quals, cur) : NULL;
	return true;
}

bool
sift_star_lazy_try(PlanState *ps, const SiftAggExt *x, int d,
				   uint64 budget, double unfiltered_fact_rows, MemoryContext cx, SiftStarDim *dim)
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
	if (agg_lookup_skip_unsafe(ps, xd->probed, NULL))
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
	lz->slot = table_slot_create(lz->heap, NULL);
	if (lz->ntb > 0)
		lz->best_slot = table_slot_create(lz->heap, NULL);
	if (lz->qual != NULL)
	{
		lz->econtext = CreateStandaloneExprContext();
		lz->econtext->ecxt_scantuple = lz->slot;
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
	MemoryContextSwitchTo(old);
	return true;
}

static uint32
memo_arena_put(SiftStarLazy *lz, const char *s, uint32 len)
{
	uint32		off;

	if (len == 0)
		return 0;
	if (lz->memo_arena_used + len > lz->memo_arena_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(lz->cx);
		uint64		ncap = Max(lz->memo_arena_cap * 2, lz->memo_arena_used + len);

		lz->memo_arena = repalloc(lz->memo_arena, ncap);
		lz->memo_arena_cap = ncap;
		MemoryContextSwitchTo(old);
	}
	off = (uint32) lz->memo_arena_used;
	memcpy(lz->memo_arena + off, s, len);
	lz->memo_arena_used += len;
	return off;
}

static void
memo_grow(SiftStarLazy *lz)
{
	MemoryContext old = MemoryContextSwitchTo(lz->cx);
	const uint32 ncap = lz->memo_cap * 2;
	LazyMemoEntry *n = palloc0(ncap * sizeof(LazyMemoEntry));

	for (uint32 i = 0; i < lz->memo_cap; i++)
		if (lz->memo[i].used)
		{
			uint32		at = (uint32) (lz->memo[i].hash & (ncap - 1));

			while (n[at].used)
				at = (at + 1) & (ncap - 1);
			n[at] = lz->memo[i];
		}
	pfree(lz->memo);
	lz->memo = n;
	lz->memo_cap = ncap;
	MemoryContextSwitchTo(old);
}

static void
memo_reset(SiftStarLazy *lz, SiftStarDim *d)
{
	MemoryContext old = MemoryContextSwitchTo(lz->dim_cx);
	SiftStarShape sh = d->shape;

	sh.budget = lz->orig_budget;
	d->lazy = NULL;
	sift_star_dim_free(d);
	sift_star_dim_init(d, &sh);
	d->dense = false; d->unique_keys = d->finished = true; d->lazy = lz;
	MemoryContextSwitchTo(old);
	memset(lz->memo, 0, lz->memo_cap * sizeof(LazyMemoEntry));
	lz->memo_used = 0; lz->memo_arena_used = 0;
}

static bool
memo_key_eq(const SiftStarLazy *lz, const LazyMemoKey *mk,
			const int64 *ivals, const SiftStrView *svals)
{
	for (int k = 0; k < lz->nkeys; k++)
	{
		if (lz->rd.key[k].cls == SSC_STR)
		{
			if (mk->slen[k] != svals[k].len ||
				(mk->slen[k] > 0 && memcmp(lz->memo_arena + mk->soff[k], sift_vstr_bytes(&svals[k]), mk->slen[k]) != 0))
				return false;
		}
		else if (mk->ival[k] != ivals[k])
			return false;
	}
	return true;
}

static Datum
probe_key_datum(Oid typid, int64 ival, SiftStrView sv)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) ival);
		case INT4OID:
			return Int32GetDatum((int32) ival);
		case INT8OID:
			return Int64GetDatum(ival);
		case TEXTOID:
		case VARCHAROID:
		case BPCHAROID:
			return PointerGetDatum(cstring_to_text_with_len(sift_vstr_bytes(&sv), sv.len));
		default:
			return Int64GetDatum(ival);
	}
}

static bool
slot_better(SiftStarLazy *lz, TupleTableSlot *cand, TupleTableSlot *best)
{
	for (int i = 0; i < lz->ntb; i++)
	{
		bool		na, nb;
		Datum		da = slot_getattr(cand, lz->tb_attnum[i], &na);
		Datum		db = slot_getattr(best, lz->tb_attnum[i], &nb);
		int			cmp = ApplySortComparator(da, na, db, nb, &lz->tb_ssup[i]);

		if (cmp != 0)
			return cmp < 0;
	}
	return false;
}

static void
fill_star_cell(const StarCell *c, Datum v, bool isnull, int64 *ival, const char **p, uint32 *len, bool *null)
{
	*null = isnull;
	if (isnull)
		return;
	switch (c->cls)
	{
		case SSC_STR:
			if (!c->native && c->typlen != -1)
			{
				*p = DatumGetPointer(v);
				*len = (uint32) c->typlen;
			}
			else if (!c->native)
			{
				struct varlena *raw = pg_detoast_datum((struct varlena *) DatumGetPointer(v));

				*p = (const char *) raw;
				*len = VARSIZE(raw);
			}
			else
			{
				struct varlena *packed = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));

				*p = VARDATA_ANY(packed);
				*len = VARSIZE_ANY_EXHDR(packed);
			}
			break;
		case SSC_F64:
			{
				const double dbl = c->typid == FLOAT4OID ? sift_f4_datum_wide(v) : DatumGetFloat8(v);

				memcpy(ival, &dbl, sizeof(dbl));
			}
			break;
		default:
			*ival = sift_int_key(c->typid, v);
			break;
	}
}

static uint32
probe_btree_one(SiftStarLazy *lz, SiftStarDim *d, const int64 *ivals, const SiftStrView *svals)
{
	ScanKeyData skeys[SIFT_STAR_MAX_KEYS];
	MemoryContext old;
	TupleTableSlot *winner = NULL;
	uint32		row_id = 0;

	MemoryContextReset(lz->probe_cx);
	old = MemoryContextSwitchTo(lz->probe_cx);
	for (int k = 0; k < lz->nkeys; k++)
	{
		Datum		val = probe_key_datum(lz->key_typid[k], ivals[k], svals[k]);
		int			pos = lz->idx_col[k] - 1;

		Assert(pos >= 0 && pos < lz->nkeys);
		ScanKeyInit(&skeys[pos], lz->idx_col[k], BTEqualStrategyNumber, lz->key_eq_proc[k], val);
		skeys[pos].sk_collation = lz->key_coll[k];
	}
	if (lz->iscan == NULL)
	{
		MemoryContext scan_old = MemoryContextSwitchTo(lz->cx);

		lz->iscan = sift_index_beginscan(lz->heap, lz->index, lz->snapshot, lz->nkeys);
		MemoryContextSwitchTo(scan_old);
	}
	index_rescan(lz->iscan, skeys, lz->nkeys, NULL, 0);
	if (lz->iss_ps != NULL && lz->iss_ps->instrument != NULL)
		lz->iss_ps->instrument->nloops += 1.0;
	if (lz->limit_ps != NULL && lz->limit_ps->instrument != NULL)
		lz->limit_ps->instrument->nloops += 1.0;
	if (lz->best_slot != NULL)
		ExecClearTuple(lz->best_slot);
	while (index_getnext_slot(lz->iscan, lz->dir, lz->slot))
	{
		if (lz->qual != NULL)
		{
			ResetExprContext(lz->econtext);
			if (!ExecQual(lz->qual, lz->econtext))
				continue;
		}
		if (lz->ntb == 0)
		{
			winner = lz->slot;
			break;
		}
		if (winner == NULL || slot_better(lz, lz->slot, lz->best_slot))
		{
			ExecCopySlot(lz->best_slot, lz->slot);
			winner = lz->best_slot;
		}
	}
	if (winner != NULL)
	{
		SiftStarRow row = {0};

		for (int k = 0; k < lz->nkeys; k++)
		{
			row.key_null[k] = false;
			if (lz->rd.key[k].cls == SSC_STR)
			{
				row.key_p[k] = sift_vstr_bytes(&svals[k]);
				row.key_len[k] = svals[k].len;
			}
			else
				row.key_i[k] = ivals[k];
		}
		for (int p = 0; p < lz->npay; p++)
		{
			bool		isnull;
			Datum		v = slot_getattr(winner, lz->pay_attnum[p], &isnull);

			fill_star_cell(&lz->rd.pay[p], v, isnull, &row.pay_i[p], &row.pay_p[p], &row.pay_len[p], &row.pay_null[p]);
		}
		MemoryContextSwitchTo(lz->dim_cx);
		if (!sift_star_dim_add(d, &row))
		{
			d->shape.budget = Max(d->shape.budget * 2, d->bytes + 65536);
			if (!sift_star_dim_add(d, &row))
				ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("sift lazy lookup row exceeds memory limit")));
		}
		row_id = d->nrows;
	}
	MemoryContextSwitchTo(old);
	return row_id;
}

static inline bool
vec_valid_at(const SiftVec *v, uint32 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

static inline int64
vec_int_at(const SiftVec *v, uint32 r)
{
	switch (v->type)
	{
		case SVEC_I32:
			return ((const int32 *) v->data)[r];
		case SVEC_I64:
			return ((const int64 *) v->data)[r];
		default:
			return 0;
	}
}

static inline SiftStrView
vec_str_at(const SiftVec *v, uint32 r)
{
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *gd = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		return sift_vstr_make(gd->bytes + gd->off[code], gd->off[code + 1] - gd->off[code]);
	}
	return ((const SiftStrView *) v->data)[r];
}

uint32
sift_star_lazy_probe(SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	SiftStarLazy *lz = d->lazy;
	uint32		hits = 0;

	if (d->bytes >= lz->orig_budget / 2)
		memo_reset(lz, d);
	for (uint32 r = 0; r < p->n; r++)
	{
		int64		ivals[SIFT_STAR_MAX_KEYS] = {0};
		SiftStrView svals[SIFT_STAR_MAX_KEYS] = {0};
		uint64		hash = 0;
		bool		any_null = false;
		uint32		at, row_id;

		match[r] = 0;
		if (!sift_star_bit_at(p->active, r))
			continue;
		for (int k = 0; k < lz->nkeys; k++)
		{
			const SiftVec *v = p->key[k];

			if (!vec_valid_at(v, r))
			{
				any_null = true;
				break;
			}
			if (lz->rd.key[k].cls == SSC_STR)
			{
				svals[k] = vec_str_at(v, r);
				hash = sift_star_mix64(hash * 31 + sift_star_hash_bytes64(sift_vstr_bytes(&svals[k]), svals[k].len));
			}
			else
			{
				ivals[k] = vec_int_at(v, r);
				hash = sift_star_mix64(hash * 31 + sift_star_mix64((uint64) ivals[k]));
			}
		}
		if (any_null)
			continue;
		at = (uint32) (hash & (lz->memo_cap - 1));
		while (lz->memo[at].used &&
			   (lz->memo[at].hash != hash || !memo_key_eq(lz, &lz->memo[at].key, ivals, svals)))
			at = (at + 1) & (lz->memo_cap - 1);
		if (lz->memo[at].used)
		{
			match[r] = lz->memo[at].row;
			hits += match[r] != 0;
			continue;
		}
		row_id = probe_btree_one(lz, d, ivals, svals);
		if (lz->memo_used * 10 >= lz->memo_cap * 7)
		{
			memo_grow(lz);
			at = (uint32) (hash & (lz->memo_cap - 1));
			while (lz->memo[at].used)
				at = (at + 1) & (lz->memo_cap - 1);
		}
		lz->memo[at].used = true;
		lz->memo[at].hash = hash;
		lz->memo[at].row = row_id;
		for (int k = 0; k < lz->nkeys; k++)
		{
			if (lz->rd.key[k].cls == SSC_STR)
			{
				lz->memo[at].key.soff[k] = memo_arena_put(lz, sift_vstr_bytes(&svals[k]), svals[k].len);
				lz->memo[at].key.slen[k] = svals[k].len;
			}
			else
				lz->memo[at].key.ival[k] = ivals[k];
		}
		lz->memo_used++;
		match[r] = row_id;
		hits += row_id != 0;
	}
	return hits;
}

void
sift_star_lazy_close(SiftStarLazy *lz)
{
	if (lz == NULL)
		return;
	if (lz->iscan != NULL)
		index_endscan(lz->iscan);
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
sift_star_lazy_same(const SiftStarLazy *a, const SiftStarLazy *b)
{
	if (a == NULL || b == NULL)
		return a == b;
	if (a->heap_relid != b->heap_relid || a->index_relid != b->index_relid ||
		a->dir != b->dir || a->nkeys != b->nkeys || a->ntb != b->ntb)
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
