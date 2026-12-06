/*
 * agg/star/leaves.c - the rows of a dimension of a star join read from the leaves of a sift_col index (or sift_table) of its table (agg/star/leaves.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/sysattr.h"
#include "access/table.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "utils/rls.h"

#include "agg/datum.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/star/leaves.h"
#include "agg/vexpr.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

struct SiftAggDimLeaves
{
	Oid			indexoid;
	Index		varno;
	EState	   *estate;
	PlanState  *ps;
	SiftAggInput base_in;
	SiftAggInput in;
	AttrNumber	att[SIFT_AGG_MAX_COLS];	/* the attribute of the table each column of the input holds */
	Relation	rel;			/* open while a read is: NULL between reads */
	SiftAggSource *src;
	SiftAggBatch b;
	int			row;			/* the next row of b */
	bool		done;
	List	   *pushed;			/* non-raising, non-volatile clauses compiled into SiftAggVexpr per open */
	List	   *all_quals;		/* fallback full qual list if runtime compilation ever fails */
	TupleTableSlot *scan;		/* the row of the table, of the columns the plan reads */
	TupleTableSlot *out;
	ExprContext *econtext;
	ExprState  *qual;			/* residual clauses evaluated after pushed quals */
	ExprState  *all_qual;		/* lazy fallback ExprState for all_quals */
	ExprState  *active_qual;
	ProjectionInfo *proj;
	MemoryContext cx;
	MemoryContext qualcx;
	MemoryContext rowcx;
	uint64		reads;
};

/*
 * What the plan of a dimension reads: the tuple of its table scan (the row of the table), its conditions (ordered as PostgreSQL evaluates them: index predicates / index quals before
 * residual quals), its targetlist, and an optional preferred sift_col index OID.
 */
typedef struct DimScan
{
	Index		varno;
	TupleDesc	desc;
	List	   *quals;
	List	   *tlist;
	Oid			prefer_index;
	bool		is_seq;
} DimScan;

typedef struct IosRewrite
{
	List	   *indextlist;
	Index		relid;
	bool		ok;
} IosRewrite;

/* Map INDEX_VAR references of an IndexOnlyScan back to plain table Vars of the heap relation */
static Node *
rewrite_ios_node(Node *n, IosRewrite *c)
{
	if (n == NULL || !c->ok)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == INDEX_VAR)
		{
			const TargetEntry *ite;
			const Var  *tv;
			Var		   *nv;

			if (v->varattno < 1 || v->varattno > list_length(c->indextlist))
			{
				c->ok = false;
				return NULL;
			}
			ite = (const TargetEntry *) list_nth(c->indextlist, v->varattno - 1);
			if (!IsA(ite->expr, Var))
			{
				c->ok = false;
				return NULL;
			}
			tv = (const Var *) ite->expr;
			if (tv->varno != c->relid || tv->varlevelsup != 0 || tv->varattno <= 0)
			{
				c->ok = false;
				return NULL;
			}
			nv = copyObject((Var *) tv);
			nv->varnullingrels = bms_copy(v->varnullingrels);
			return (Node *) nv;
		}
		if (v->varno != c->relid || v->varlevelsup != 0)
		{
			c->ok = false;
			return NULL;
		}
		return copyObject(n);
	}
	return expression_tree_mutator(n, rewrite_ios_node, c);
}

static List *
rewrite_ios_list(List *indextlist, Index relid, List *exprs, bool *ok)
{
	IosRewrite	ctx = {.indextlist = indextlist,.relid = relid,.ok = true};
	List	   *out;

	if (exprs == NIL)
		return NIL;
	out = (List *) rewrite_ios_node((Node *) exprs, &ctx);
	*ok &= ctx.ok;
	return out;
}

static List *
index_pred(Relation index, Index varno)
{
	List	   *pred = RelationGetIndexPredicate(index);

	if (pred == NIL)
		return NIL;
	pred = (List *) copyObject(pred);
	if (varno != 1)
		ChangeVarNodes((Node *) pred, 1, varno, 0);
	return pred;
}

/* Collect partial index predicates from a bitmap subtree; refuse BitmapOr branches with partial index predicates */
static bool
bitmap_preds(const PlanState *bm, Index varno, List **preds)
{
	if (bm == NULL || bm->initPlan != NIL || bm->subPlan != NIL)
		return false;
	if (IsA(bm, BitmapIndexScanState))
	{
		const BitmapIndexScanState *bis = (const BitmapIndexScanState *) bm;

		if (bis->biss_RelationDesc == NULL)
			return false;
		*preds = list_concat(*preds, index_pred(bis->biss_RelationDesc, varno));
		return true;
	}
	if (IsA(bm, BitmapAndState))
	{
		const BitmapAndState *ba = (const BitmapAndState *) bm;

		for (int i = 0; i < ba->nplans; i++)
			if (!bitmap_preds(ba->bitmapplans[i], varno, preds))
				return false;
		return true;
	}
	if (IsA(bm, BitmapOrState))
	{
		const BitmapOrState *bo = (const BitmapOrState *) bm;

		for (int i = 0; i < bo->nplans; i++)
		{
			List	   *sub = NIL;

			if (!bitmap_preds(bo->bitmapplans[i], varno, &sub) || sub != NIL)
				return false;
		}
		return true;
	}
	return false;
}

static bool
rls_safe(EState *estate, Index relid, Relation heap)
{
	const RangeTblEntry *rte = exec_rt_fetch(relid, estate);
	Oid			view_owner;

	if (rte->rtekind != RTE_RELATION || rte->security_barrier || rte->securityQuals != NIL)
		return false;
	view_owner = rte->perminfoindex > 0 ? getRTEPermissionInfo(estate->es_rteperminfos, (RangeTblEntry *) rte)->checkAsUser : InvalidOid;
	return check_enable_rls(RelationGetRelid(heap), view_owner, true) != RLS_ENABLED &&
		(!OidIsValid(view_owner) || check_enable_rls(RelationGetRelid(heap), InvalidOid, true) != RLS_ENABLED);
}

static bool
dim_scan(PlanState *ps, DimScan *ds)
{
	const Scan *scan;
	Relation	heap;

	if (ps == NULL || ps->initPlan != NIL || ps->subPlan != NIL || ps->plan->initPlan != NIL)
		return false;
	scan = (const Scan *) ps->plan;
	if (!IsA(ps, SeqScanState) && !IsA(ps, IndexScanState) && !IsA(ps, BitmapHeapScanState) && !IsA(ps, IndexOnlyScanState))
		return false;
	heap = ((ScanState *) ps)->ss_currentRelation;
	if (heap == NULL || !rls_safe(ps->state, scan->scanrelid, heap))
		return false;
	*ds = (DimScan) {.varno = scan->scanrelid,.desc = RelationGetDescr(heap),.tlist = scan->plan.targetlist};
	if (IsA(ps, SeqScanState))
	{
		ds->quals = list_copy(scan->plan.qual);
		ds->is_seq = true;
	}
	else if (IsA(ps, IndexScanState))
	{
		const IndexScan *is = (const IndexScan *) scan;
		const IndexScanState *iss = (const IndexScanState *) ps;

		if (iss->iss_RelationDesc == NULL || is->indexorderby != NIL)
			return false;
		ds->quals = list_concat(index_pred(iss->iss_RelationDesc, ds->varno),
								list_concat(list_copy(is->indexqualorig), list_copy(scan->plan.qual)));
		if (sift_store_ops_for_oid(is->indexid, false) != NULL)
			ds->prefer_index = is->indexid;
	}
	else if (IsA(ps, BitmapHeapScanState))
	{
		const BitmapHeapScan *bhs = (const BitmapHeapScan *) scan;
		List	   *preds = NIL;

		if (!bitmap_preds(ps->lefttree, ds->varno, &preds))
			return false;
		ds->quals = list_concat(preds, list_concat(list_copy(bhs->bitmapqualorig), list_copy(scan->plan.qual)));
	}
	else
	{
		const IndexOnlyScan *ios = (const IndexOnlyScan *) scan;
		const IndexOnlyScanState *ioss = (const IndexOnlyScanState *) ps;
		bool		ok = true;
		List	   *iq,
				   *rq,
				   *pq;

		if (ioss->ioss_RelationDesc == NULL || ios->indexorderby != NIL)
			return false;
		ds->tlist = rewrite_ios_list(ios->indextlist, ds->varno, scan->plan.targetlist, &ok);
		iq = rewrite_ios_list(ios->indextlist, ds->varno, ios->indexqual, &ok);
		rq = rewrite_ios_list(ios->indextlist, ds->varno, ios->recheckqual, &ok);
		pq = rewrite_ios_list(ios->indextlist, ds->varno, scan->plan.qual, &ok);
		if (!ok)
			return false;
		ds->quals = list_concat(index_pred(ioss->ioss_RelationDesc, ds->varno), list_concat(iq, list_concat(rq, pq)));
		if (sift_store_ops_for_oid(ios->indexid, false) != NULL)
			ds->prefer_index = ios->indexid;
	}
	return !contain_subplans((Node *) ds->tlist) && !contain_subplans((Node *) ds->quals);
}

/* the attributes of the tuple of the scan the plan reads; NULL when it reads a system column or the whole row */
static Bitmapset *
scan_atts(const DimScan *ds)
{
	Bitmapset  *atts = NULL;

	pull_varattnos((Node *) ds->tlist, ds->varno, &atts);
	pull_varattnos((Node *) ds->quals, ds->varno, &atts);
	return atts != NULL && bms_next_member(atts, -1) > -FirstLowInvalidHeapAttributeNumber ? atts : NULL;
}

/* the input of the index that holds every attribute of atts as its values, into l->base_in; false when it holds one of them not */
static bool
index_holds(SiftAggDimLeaves *l, const DimScan *ds, Relation index, const Bitmapset *atts)
{
	int			x = -1;

	if (!index->rd_index->indisvalid || RelationGetIndexPredicate(index) != NIL)
		return false;
	sift_agg_input_init_rel(&l->base_in, index);
	while ((x = bms_next_member(atts, x)) >= 0)
	{
		const AttrNumber at = (AttrNumber) (x + FirstLowInvalidHeapAttributeNumber);
		const Form_pg_attribute a = TupleDescAttr(ds->desc, at - 1);
		const int	slot = sift_agg_input_add_value(&l->base_in, makeVar(1, at, a->atttypid, a->atttypmod, a->attcollation, 0));

		if (slot < 0)
			return false;
		l->att[slot] = at;
	}
	return true;
}

static bool
table_holds(SiftAggDimLeaves *l, const DimScan *ds, Relation heap, const Bitmapset *atts)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(heap), true);
	const bool	is_f1 = ops != NULL && strcmp(ops->name, "f1") == 0;
	int			x = -1;

	if (!ds->is_seq || ops == NULL)
		return false;
	sift_agg_input_init_table(&l->base_in, heap);
	while ((x = bms_next_member(atts, x)) >= 0)
	{
		const AttrNumber at = (AttrNumber) (x + FirstLowInvalidHeapAttributeNumber);
		const Form_pg_attribute a = TupleDescAttr(ds->desc, at - 1);
		const int	slot = sift_agg_input_add_value(&l->base_in, makeVar(1, at, a->atttypid, a->atttypmod, a->attcollation, 0));

		if (slot < 0 || (!is_f1 && (l->base_in.col[slot].type == SVEC_BOOL || l->base_in.col[slot].type == SVEC_DATUM)))
			return false;
		l->att[slot] = at;
	}
	l->indexoid = RelationGetRelid(heap);
	return true;
}

/* the preferred index, or the first sift_col index of the table (or sift_table itself for SeqScan), whose batches hold every attribute of atts */
static bool
pick_index(SiftAggDimLeaves *l, const DimScan *ds, Relation heap, const Bitmapset *atts)
{
	List	   *candidates = RelationGetIndexList(heap);

	if (OidIsValid(ds->prefer_index))
		candidates = lcons_oid(ds->prefer_index, list_delete_oid(candidates, ds->prefer_index));
	foreach_oid(oid, candidates)
	{
		Relation	index;
		bool		holds;

		if (sift_store_ops_for_oid(oid, false) == NULL)
			continue;
		index = index_open(oid, AccessShareLock);
		holds = index_holds(l, ds, index, atts);
		index_close(index, AccessShareLock);
		if (holds)
		{
			l->indexoid = oid;
			return true;
		}
	}
	return table_holds(l, ds, heap, atts);
}

static bool
masks_supported(const SiftAggInput *in)
{
	for (int m = 0; m < in->nmasks; m++)
		if (in->mask[m].key != NULL)
			return false;
	return true;
}

/* Split ds->quals into pushed (compiled to SiftAggVexpr) and residual (ExecQual), preserving raising/volatile order */
static List *
split_quals(SiftAggDimLeaves *l, const DimScan *ds)
{
	List	   *residual = NIL;
	bool		stop_push = false;

	foreach_ptr(Node, clause, ds->quals)
	{
		if (!stop_push && (contain_volatile_functions(clause) || agg_node_may_raise(clause)))
			stop_push = true;
		if (!stop_push)
		{
			SiftAggInput probe_in = l->base_in;
			SiftAggVexpr probe_vx;
			List	   *try_list = lappend(list_copy(l->pushed), clause);
			MemoryContext old = MemoryContextSwitchTo(l->qualcx);
			bool		ok = sift_agg_vexpr_quals(l->qualcx, try_list, ds->varno, NULL, &probe_in, &probe_vx);

			MemoryContextSwitchTo(old);
			MemoryContextReset(l->qualcx);
			if (ok && masks_supported(&probe_in))
			{
				l->pushed = try_list;
				continue;
			}
			list_free(try_list);
		}
		residual = lappend(residual, clause);
	}
	return residual;
}

SiftAggDimLeaves *
sift_agg_dim_leaves(PlanState *ps, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggDimLeaves *l = palloc0(sizeof(SiftAggDimLeaves));
	DimScan		ds;
	Bitmapset  *atts;
	List	   *residual;

	if (!dim_scan(ps, &ds) || (atts = scan_atts(&ds)) == NULL || !pick_index(l, &ds, ((ScanState *) ps)->ss_currentRelation, atts))
	{
		pfree(l);
		MemoryContextSwitchTo(old);
		return NULL;
	}
	l->cx = cx;
	l->ps = ps;
	l->varno = ds.varno;
	l->estate = ps->state;
	l->qualcx = sift_mem_allocset_create(cx, "sift agg star leaf quals");
	l->rowcx = sift_mem_allocset_create(cx, "sift agg star leaf row");
	l->all_quals = ds.quals;
	residual = split_quals(l, &ds);
	l->in = l->base_in;
	sift_agg_input_bind(&l->in, l->estate);
	l->scan = MakeSingleTupleTableSlot(CreateTupleDescCopy(ds.desc), &TTSOpsVirtual);
	l->out = MakeSingleTupleTableSlot(ExecTypeFromTL(ds.tlist), &TTSOpsVirtual);
	l->econtext = CreateExprContext(l->estate);
	l->econtext->ecxt_scantuple = l->scan;
	l->qual = ExecInitQual(residual, ps);
	l->active_qual = l->qual;
	l->proj = ExecBuildProjectionInfo(ds.tlist, l->econtext, l->out, ps, l->scan->tts_tupleDescriptor);
	MemoryContextSwitchTo(old);
	return l;
}

/* the next batch of the source, opened on the first call; false at the end */
static bool
next_batch(SiftAggDimLeaves *l)
{
	if (l->done)
		return false;
	if (l->src == NULL)
	{
		SiftAggVexpr vquals;
		const SiftAggVexpr *q = NULL;

		MemoryContextReset(l->qualcx);
		l->in = l->base_in;
		sift_agg_input_bind(&l->in, l->estate);
		if (l->pushed != NIL)
		{
			MemoryContext old = MemoryContextSwitchTo(l->qualcx);
			bool		ok = sift_agg_vexpr_quals(l->qualcx, l->pushed, l->varno, l->estate->es_param_list_info, &l->in, &vquals);

			MemoryContextSwitchTo(old);
			if (ok)
			{
				q = &vquals;
				l->active_qual = l->qual;
			}
			else
			{
				l->in = l->base_in;
				sift_agg_input_bind(&l->in, l->estate);
				if (l->all_qual == NULL && l->all_quals != NIL)
				{
					MemoryContext qold = MemoryContextSwitchTo(l->cx);

					l->all_qual = ExecInitQual(l->all_quals, l->ps);
					MemoryContextSwitchTo(qold);
				}
				l->active_qual = l->all_qual;
			}
		}
		else
			l->active_qual = l->qual;
		if (l->in.is_table)
		{
			l->rel = table_open(l->indexoid, AccessShareLock);
			sift_agg_source_enter(l->rel, true, l->estate->es_snapshot);
		}
		else
		{
			l->rel = index_open(l->indexoid, AccessShareLock);
			sift_agg_source_enter(l->rel, false, l->estate->es_snapshot);
		}
		l->src = sift_agg_rel_open(l->estate, &l->in, q, false);
	}
	l->row = 0;
	l->done = !l->src->next(l->src, &l->b);
	l->reads += !l->done;
	return !l->done;
}

/* row r of the batch as the tuple of the table */
static void
fill_row(SiftAggDimLeaves *l, uint16 r)
{
	TupleTableSlot *s = l->scan;
	MemoryContext old = MemoryContextSwitchTo(l->rowcx);

	ExecClearTuple(s);
	memset(s->tts_isnull, true, s->tts_tupleDescriptor->natts * sizeof(bool));
	for (int c = 0; c < l->in.ncols; c++)
	{
		if (l->b.raises != NULL && l->b.raises[c] != NULL && ((l->b.raises[c][r >> 6] >> (r & 63)) & 1))
			l->src->raise(l->src, c, l->b.tag[r]);
		s->tts_values[l->att[c] - 1] = sift_agg_vec_datum(&l->b.col[c], r, l->in.col[c].typid, l->in.col[c].scale, &s->tts_isnull[l->att[c] - 1]);
	}
	ExecStoreVirtualTuple(s);
	MemoryContextSwitchTo(old);
}

TupleTableSlot *
sift_agg_dim_leaves_next(SiftAggDimLeaves *l)
{
	for (;;)
	{
		uint16		r;

		if (l->src == NULL || l->row >= l->b.n)
		{
			if (!next_batch(l))
				return NULL;
			continue;
		}
		r = (uint16) l->row++;
		if (l->b.mask != NULL && !((l->b.mask[r >> 6] >> (r & 63)) & 1))
			continue;
		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(l->rowcx);
		ResetExprContext(l->econtext);
		fill_row(l, r);
		if (l->active_qual == NULL || ExecQual(l->active_qual, l->econtext))
			return ExecProject(l->proj);
	}
}

void
sift_agg_dim_leaves_close(SiftAggDimLeaves *l)
{
	if (l->src != NULL)
	{
		l->src->close(l->src);
		if (l->in.is_table)
			table_close(l->rel, AccessShareLock);
		else
			index_close(l->rel, AccessShareLock);
	}
	l->src = NULL;
	l->rel = NULL;
	l->done = false;
	l->row = 0;
	l->b.n = 0;
}

uint64
sift_agg_dim_leaves_reads(const SiftAggDimLeaves *l)
{
	return l->reads;
}
