/*
 * agg/two/exec.c - the executor node of Sift Two-Level Aggregate (agg/two/two.h): when the first tuple is asked, every cell of every arm folds into the outer groups (agg/two/fold.h), then one
 * tuple leaves for each group. The arms are nodes of the plan the node runs itself: the first one asked leads the one pass of the index the arms share (agg/fuse/fuse.h), and
 * EXPLAIN shows the node alone, with the arms, the keys of the cells and what the outer aggregates read of a cell.
 */
#include "postgres.h"

#include "commands/explain.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "agg/engine.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/qual/qual.h"
#include "agg/star/run.h"
#include "agg/two/fold.h"
#include "agg/unnest/cells.h"
#include "core/memtrack.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "agg/two/two.h"
#include "core/compat.h"

typedef struct TwoState
{
	CustomScanState css;
	SiftAggSpec *spec;
	List	   *inputs;
	List	   *labels;
	List	   *sort;
	List	   *spine;			/* the equalities of the join to the spine (agg/two/int.h), NIL for none */
	ExprState  *post;			/* the WHERE above a LEFT JOIN to the spine, tested on each joined row (NULL: none) */
	ExprContext *post_cx;
	ExprContext *fold_cx;		/* the inputs of the fold, and the keys of the spine's hash: made once, every run of a rescan uses them */
	ExprContext *hash_cx;
	List	   *arms;			/* the PlanState of each arm, which are not the node's custom_ps: EXPLAIN shows no node of them; the spine's is */
	MemoryContext gcx;
	SiftAggGroup *group;
	Tuplesortstate *sorted;		/* the groups in the order of the GROUP BY, when the plan asks for it */
	TupleTableSlot *sorted_slot;
	int			id_attno;
	uint64		cells;
	uint64		preagg_grans;
	bool		ran;
} TwoState;

static void
two_begin(CustomScanState *node, EState *estate, int eflags)
{
	TwoState   *st = (TwoState *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;

	st->spec = sift_agg_spec_unpack(linitial(cs->custom_private), estate->es_param_list_info);
	st->inputs = copyObject(lsecond(cs->custom_private));
	st->labels = lthird(cs->custom_private);
	st->sort = lfourth(cs->custom_private);
	st->spine = copyObject((List *) list_nth(cs->custom_private, 4));
	st->id_attno = list_length(cs->custom_private) >= 6 ? intVal(list_nth(cs->custom_private, 5)) : 0;
	fix_opfuncids((Node *) st->inputs);
	if (st->spine != NIL)
	{
		fix_opfuncids(lsecond(st->spine));
		fix_opfuncids(lthird(st->spine));
		fix_opfuncids(list_nth(st->spine, 4));
		st->post = ExecInitQual(lsecond(list_nth(st->spine, 4)), NULL);
		st->post_cx = CreateExprContext(estate);
		st->hash_cx = CreateExprContext(estate);
	}
	st->fold_cx = CreateExprContext(estate);
	if (st->sort != NIL)
		st->sorted_slot = ExecInitExtraTupleSlot(estate, node->ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
	foreach_ptr(Plan, arm, cs->custom_plans)
		if (st->spine != NIL && arm == llast(cs->custom_plans))
			node->custom_ps = list_make1(ExecInitNode(arm, estate, eflags));
		else
			st->arms = lappend(st->arms, ExecInitNode(arm, estate, eflags));
}

/* a pair of a cell and a spine row (NULL: no spine) the WHERE above the join holds for, into the groups */
static void
fold_pair(TwoState *st, TwoFold *fold, TupleTableSlot *cell, TupleTableSlot *sp)
{
	if (st->post != NULL)
	{
		ResetExprContext(st->post_cx);
		st->post_cx->ecxt_scantuple = cell;
		st->post_cx->ecxt_outertuple = sp;
		if (!ExecQual(st->post, st->post_cx))
			return;
	}
	sift_two_fold_cell(fold, cell, sp);
}

typedef struct TwoSpillEmit
{
	TwoState   *st;
	TwoFold    *fold;
} TwoSpillEmit;

static void
fold_spilled_pair(void *arg, TupleTableSlot *cell, TupleTableSlot *sp)
{
	const TwoSpillEmit *se = arg;

	fold_pair(se->st, se->fold, cell, sp);
}

/* the spine rows of a LEFT JOIN no cell matched, each with a cell of nulls */
static void
fold_unmatched(TwoState *st, TwoFold *fold, TwoHash *hash)
{
	TupleTableSlot *none = ExecStoreAllNullTuple(MakeSingleTupleTableSlot(ExecGetResultType(linitial(st->arms)), &TTSOpsVirtual));
	TupleTableSlot *sp;

	PG_TRY();
	{
		while ((sp = sift_two_hash_unmatched(hash)) != NULL)
			fold_pair(st, fold, none, sp);
	}
	PG_FINALLY();
	{
		ExecDropSingleTupleTableSlot(none);
	}
	PG_END_TRY();
}

/* every pair of a cell of the arms and a spine row it matches, then the spine rows of a LEFT JOIN no cell matched */
static void
fold_hashed(TwoState *st, TwoFold *fold, TwoHash *hash)
{
	TupleTableSlot *sp;

	if (sift_two_hash_spilled(hash))
	{
		TwoSpillEmit se = {st, fold};
		TupleDesc	cell_desc = st->arms != NIL ? ExecGetResultType(linitial(st->arms)) : NULL;

		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
				sift_two_hash_put_cell(hash, cell);
		sift_two_hash_join_spilled(hash, cell_desc, fold_spilled_pair, &se);
		return;
	}
	foreach_ptr(PlanState, arm, st->arms)
		for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
		{
			sift_two_hash_probe(hash, cell);
			while ((sp = sift_two_hash_next(hash)) != NULL)
				fold_pair(st, fold, cell, sp);
		}
	if (sift_two_hash_left(hash))
		fold_unmatched(st, fold, hash);
}

/* every cell of the arms, and with a spine every pair of a cell and a spine row it matches; the hash of the spine and its spill files go whichever way the fold ends */
static void
fold_arms(TwoState *st, TwoFold *fold)
{
	TwoHash    *hash;

	if (st->spine == NIL)
	{
		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
				fold_pair(st, fold, cell, NULL);
		return;
	}
	hash = sift_two_hash_new(st->spine, linitial(st->css.custom_ps), st->hash_cx, st->gcx);
	PG_TRY();
	{
		fold_hashed(st, fold, hash);
	}
	PG_FINALLY();
	{
		sift_two_hash_close(hash);
	}
	PG_END_TRY();
}

/* every group into a sort by the keys of the GROUP BY, read back in order */
static void
sort_groups(TwoState *st)
{
	TupleTableSlot *slot = st->css.ss.ss_ScanTupleSlot;
	const int	n = list_length(st->sort);
	AttrNumber *att = palloc(n * sizeof(AttrNumber));
	Oid		   *op = palloc(n * sizeof(Oid));
	Oid		   *coll = palloc(n * sizeof(Oid));
	bool	   *nulls_first = palloc(n * sizeof(bool));

	foreach_ptr(List, k, st->sort)
	{
		const int	i = foreach_current_index(k);

		att[i] = (AttrNumber) linitial_int(k);
		op[i] = (Oid) lsecond_int(k);
		coll[i] = (Oid) lthird_int(k);
		nulls_first[i] = lfourth_int(k) != 0;
	}
	st->sorted = tuplesort_begin_heap(slot->tts_tupleDescriptor, n, att, op, coll, nulls_first, work_mem, NULL, TUPLESORT_NONE);
	for (ExecClearTuple(slot); sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull); ExecClearTuple(slot))
		tuplesort_puttupleslot(st->sorted, ExecStoreVirtualTuple(slot));
	tuplesort_performsort(st->sorted);
}

/* The dimensions of the star join of the arm, read for the one pass every source of it shares: false when they need more (the arm then runs as its node does) */
static bool
arm_star_open(SiftAggState *ist)
{
	if (ist->star == NULL)
		return true;
	if (sift_agg_star_open(ist->star, 0, ist->nsources) == SSO_SCAN && sift_agg_star_one_pass(ist->star))
		return true;
	sift_agg_star_close(ist->star);
	return false;
}

static void
arm_star_close(SiftAggState *ist)
{
	if (ist->star != NULL)
		sift_agg_star_close(ist->star);
}

static bool
two_run_preagg(TwoState *st, EState *estate, TwoFold **fold_out)
{
	PlanState  *arm;
	SubqueryScanState *sub = NULL;
	List	   *sub_tlist = NIL;
	CustomScanState *css;
	SiftAggState *ist;
	SiftTwoCellsPlan plan;
	SiftAggSpec *outer_spec;
	SiftAggCall *outer_aggs;
	TwoFold    *fold;
	uint64		grans0;

	if (st->spine != NIL || list_length(st->arms) != 1)
		return false;
	arm = linitial(st->arms);
	if (IsA(arm, SubqueryScanState))
	{
		sub = (SubqueryScanState *) arm;
		if (sub->subplan == NULL || !IsA(sub->subplan, CustomScanState) || sub->ss.ps.qual != NULL)
			return false;
		sub_tlist = arm->plan->targetlist;
		css = (CustomScanState *) sub->subplan;
	}
	else if (IsA(arm, CustomScanState))
		css = (CustomScanState *) arm;
	else
		return false;
	if (css->methods == NULL || css->methods->CustomName == NULL || strcmp(css->methods->CustomName, "Sift Aggregate") != 0 || css->ss.ps.qual != NULL)
		return false;
	ist = (SiftAggState *) css;
	if (ist->spec == NULL || ist->spec->ext == NULL || !ist->spec->ext->unnest || ist->spec->par_strategy != 0 ||
		OidIsValid(ist->spec->text_indexoid) || ist->spec->rows || ist->spec->topk != 0 || ist->nsources < 1)
		return false;
	for (int k = 0; k < ist->nsources; k++)
		if (ist->sources[k].ops == NULL || ist->sources[k].ops->jsonb == NULL || ist->sources[k].ops->jsonb->unnest_two_level == NULL)
			return false;
	if (!sift_agg_two_cells_plan(st->spec, st->inputs, ist->spec, sub_tlist, css->ss.ps.plan->targetlist, st->id_attno, &plan))
		return false;
	for (int j = 0; j < plan.naggs; j++)
		if (plan.agg[j].src == STWO_AGG_DIST_ATTR && st->spec->agg[j].arg.typid == NUMERICOID)
			return false;
	if (!arm_star_open(ist))
		return false;
	outer_spec = MemoryContextAlloc(st->gcx, sizeof(SiftAggSpec));
	*outer_spec = *st->spec;
	outer_aggs = MemoryContextAlloc(st->gcx, Max(outer_spec->naggs, 1) * sizeof(SiftAggCall));
	memcpy(outer_aggs, st->spec->agg, Max(outer_spec->naggs, 1) * sizeof(SiftAggCall));
	for (int j = 0; j < outer_spec->naggs; j++)
		if ((plan.rewrite_dist_id >> j) & 1)
			outer_aggs[j].kind = plan.agg[j].src == STWO_AGG_FACT_COUNT ? SAGG_COUNT_STAR : SAGG_COUNT;
	outer_spec->agg = outer_aggs;
	fold = sift_two_fold_new(outer_spec, st->inputs, st->fold_cx, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	st->group = sift_two_fold_group(fold);
	grans0 = ist->stats.grans_preagg;
	for (int k = 0; k < ist->nsources; k++)
	{
		SiftAggScanSrc *src = &ist->sources[k];
		MemoryContext icx = sift_mem_allocset_create(st->gcx, "sift agg two inner fallback");
		TupleTableSlot *iscan = css->ss.ss_ScanTupleSlot;
		SiftAggGroup *igroup = sift_agg_group_new(src->spec, icx, iscan->tts_tupleDescriptor);
		bool		used_fallback = false;
		ScanKey		keys = src->keys;
		int			nkeys = src->nkeys;
		bool		ok;

		if (src->nrt > 0)
			ExecIndexEvalRuntimeKeys(css->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
		if (ist->star != NULL && src->index != NULL)
			keys = sift_agg_star_scan_keys(ist->star, src->index, src->keys, 0, src->ops->zone->in_keys_max, &nkeys);
		ok = src->ops->jsonb->unnest_two_level(outer_spec, sift_two_fold_group(fold), &plan, src->spec, igroup,
											   src->heap, src->index, keys, nkeys, estate->es_snapshot,
											   src->router, &ist->stats, ist->star, &used_fallback);
		if (!ok)
		{
			if (k == 0 && ist->stats.grans_preagg == grans0)
			{
				sift_agg_group_free(igroup);
				MemoryContextDelete(icx);
				st->group = NULL;
				sift_agg_group_free(sift_two_fold_group(fold));
				MemoryContextReset(st->gcx);
				arm_star_close(ist);
				return false;
			}
			src->ops->jsonb->unnest_run(src->spec, igroup, src->heap, src->index, keys, nkeys, estate->es_snapshot,
										src->router, &ist->stats, ist->star);
			used_fallback = true;
		}
		if (used_fallback)
		{
			ExprContext *icontext = css->ss.ps.ps_ExprContext;
			ExprContext *scontext = sub != NULL ? sub->ss.ps.ps_ExprContext : NULL;

			sift_agg_group_finish(igroup);
			for (ExecClearTuple(iscan); sift_agg_group_next(igroup, iscan->tts_values, iscan->tts_isnull); ExecClearTuple(iscan))
			{
				TupleTableSlot *mid = ExecStoreVirtualTuple(iscan);
				TupleTableSlot *out_slot;

				if (css->ss.ps.ps_ProjInfo != NULL)
				{
					ResetExprContext(icontext);
					icontext->ecxt_scantuple = mid;
					mid = ExecProject(css->ss.ps.ps_ProjInfo);
				}
				if (sub != NULL && sub->ss.ps.ps_ProjInfo != NULL)
				{
					ResetExprContext(scontext);
					scontext->ecxt_scantuple = mid;
					out_slot = ExecProject(sub->ss.ps.ps_ProjInfo);
				}
				else
					out_slot = mid;
				sift_two_fold_cell(fold, out_slot, NULL);
			}
		}
		sift_agg_group_free(igroup);
		MemoryContextDelete(icx);
	}
	arm_star_close(ist);
	st->preagg_grans = ist->stats.grans_preagg - grans0;
	*fold_out = fold;
	return true;
}

static void
two_run(TwoState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	TwoFold    *fold;

	st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg two groups");
	st->preagg_grans = 0;
	if (!two_run_preagg(st, estate, &fold))
	{
		fold = sift_two_fold_new(st->spec, st->inputs, st->fold_cx, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
		st->group = sift_two_fold_group(fold);
		fold_arms(st, fold);
	}
	st->group = sift_two_fold_finish(fold);
	st->cells = sift_two_fold_cells(fold);
	st->ran = true;
	if (st->sort != NIL)
		sort_groups(st);
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
two_next(ScanState *ss)
{
	TwoState   *st = (TwoState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		two_run(st, ss->ps.state);
	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (st->sorted != NULL)
		return tuplesort_gettupleslot(st->sorted, true, false, st->sorted_slot, NULL) ? ExecCopySlot(slot, st->sorted_slot) : NULL;
	if (!sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull))
		return NULL;
	return ExecStoreVirtualTuple(slot);
}

static bool
two_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
two_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&node->ss, two_next, two_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
two_reset(TwoState *st)
{
	if (st->sorted != NULL)
		tuplesort_end(st->sorted);
	st->sorted = NULL;
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	st->gcx = NULL;
	st->group = NULL;
	st->ran = false;
	ResetExprContext(st->fold_cx);
}

static void
two_end(CustomScanState *node)
{
	TwoState   *st = (TwoState *) node;

	foreach_ptr(PlanState, arm, list_concat_copy(st->arms, node->custom_ps))
		ExecEndNode(arm);
	two_reset(st);
}

/* The arms are not the node's custom_ps, so ExecShutdownNode reaches their nodes (a Gather and the parallel nodes under it) only through the node */
static void
two_shutdown(CustomScanState *node)
{
	foreach_ptr(PlanState, arm, ((TwoState *) node)->arms)
		ExecShutdownNode(arm);
}

static void
two_rescan(CustomScanState *node)
{
	TwoState   *st = (TwoState *) node;

	two_reset(st);
	foreach_ptr(PlanState, arm, list_concat_copy(st->arms, node->custom_ps))
		sift_agg_rescan_child(&node->ss.ps, arm);
}

static void
two_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	TwoState   *st = (TwoState *) node;
	List	   *keys = NIL;
	const char *cells = strVal(list_nth(st->labels, TWOL_CELLS));
	List	   *aggs = NIL;

	ExplainPropertyInteger("Input Aggregate Count", NULL, list_length(st->arms), es);
	foreach_node(String, key, (List *) list_nth(st->labels, TWOL_KEYS))
		keys = lappend(keys, strVal(key));
	sift_agg_explain_grouping(st->spec, keys, es);
	if (*cells)
		ExplainPropertyText("Intermediate Group Key", cells, es);
	foreach_node(String, agg, (List *) list_nth(st->labels, TWOL_AGGS))
		aggs = lappend(aggs, strVal(agg));
	if (aggs != NIL)
		ExplainPropertyList("Aggregates", aggs, es);
	if (es->analyze)
	{
		ExplainPropertyUInteger("Intermediate Groups", NULL, st->cells, es);
		if (st->preagg_grans > 0)
			ExplainPropertyUInteger("Pre-Aggregated Granules", NULL, st->preagg_grans, es);
	}
}

static const CustomExecMethods two_exec_methods = {
	.CustomName = "Sift Two-Level Aggregate",
	.BeginCustomScan = two_begin,
	.ExecCustomScan = two_exec,
	.EndCustomScan = two_end,
	.ReScanCustomScan = two_rescan,
	.ExplainCustomScan = two_explain,
	.ShutdownCustomScan = two_shutdown,
};

static Node *
two_create_state(CustomScan *cs)
{
	TwoState   *st = (TwoState *) newNode(sizeof(TwoState), T_CustomScanState);

	st->css.methods = &two_exec_methods;
	return (Node *) st;
}

const CustomScanMethods sift_agg_two_plan_methods = {"Sift Two-Level Aggregate", two_create_state};
