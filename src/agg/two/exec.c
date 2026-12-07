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
#include "port/pg_bitutils.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "agg/engine.h"
#include "agg/cscan.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/qual/qual.h"
#include "agg/star/run.h"
#include "agg/two/fold.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_two.h"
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
	List	   *dims;			/* packed dims list (dims_list, post_quals), NIL for none */
	int			ndims;
	int			dim_kind[SIFT_STAR_MAX_DIMS];
	int			dim_off[SIFT_STAR_MAX_DIMS];
	int			dim_ncols[SIFT_STAR_MAX_DIMS];
	TupleTableSlot *dim_slot;	/* combined virtual slot for all dims when ndims >= 2 || dim_kind[0] == TWO_DIM_LEFT */
	ExprState  *post;			/* the WHERE above a LEFT JOIN to the dims, tested on each joined row (NULL: none) */
	ExprContext *post_cx;
	ExprContext *fold_cx;		/* the inputs of the fold, and the keys of the dim hashes: made once, every run of a rescan uses them */
	ExprContext *hash_cx;
	List	   *arms;			/* the PlanState of each arm, which are not the node's custom_ps: EXPLAIN shows no node of them; the dims' are */
	MemoryContext gcx;
	SiftAggGroup *group;
	SiftAggGroup *preagg_groups[SIFT_AGG_FUSE_MAX_ARMS];
	int			n_preagg_groups;
	int			preagg_at;
	struct TwoIdMap *id_map;
	struct SiftAggPgExpr *jexpr_cache[SIFT_AGG_FUSE_MAX_ARMS][SIFT_TWO_MAX_JEXPR];
	Tuplesortstate *sorted;		/* the groups in the order of the GROUP BY, when the plan asks for it */
	TupleTableSlot *sorted_slot;
	int			id_attno;
	uint32		disjoint_arm_mask;
	List	   *arm_id_attnos;
	uint64		cells;
	uint64		preagg_grans;
	int			streamed;
	uint64		stream_parallel_batches;
	bool		scope_served;
	bool		scope_dirty;
	bool		ran;
} TwoState;

List *
sift_agg_two_input_states(const CustomScanState *node)
{
	return ((const TwoState *) node)->arms;
}

static void
two_begin(CustomScanState *node, EState *estate, int eflags)
{
	TwoState   *st = (TwoState *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;

	List	   *dims_priv = (List *) list_nth(cs->custom_private, 4);
	int			narms,
				tot_cols = 0;

	st->spec = sift_agg_spec_unpack(linitial(cs->custom_private), estate->es_param_list_info);
	st->inputs = copyObject(lsecond(cs->custom_private));
	st->labels = lthird(cs->custom_private);
	st->sort = lfourth(cs->custom_private);
	st->dims = dims_priv != NIL ? copyObject(linitial(dims_priv)) : NIL;
	st->ndims = list_length(st->dims);
	st->id_attno = list_length(cs->custom_private) >= 6 ? intVal(list_nth(cs->custom_private, 5)) : 0;
	st->disjoint_arm_mask = list_length(cs->custom_private) >= 7 ? (uint32) intVal(list_nth(cs->custom_private, 6)) : 0;
	st->arm_id_attnos = list_length(cs->custom_private) >= 8 ? (List *) list_nth(cs->custom_private, 7) : NIL;
	fix_opfuncids((Node *) st->inputs);
	if (dims_priv != NIL)
	{
		Node	   *post = copyObject(lsecond(dims_priv));

		foreach_node(List, dm, st->dims)
		{
			List	   *ops = lfourth(dm);

			fix_opfuncids(lsecond(dm));
			fix_opfuncids(lthird(dm));
			fix_opfuncids(lfourth(ops));
			st->dim_kind[foreach_current_index(dm)] = intVal(linitial(dm));
		}
		fix_opfuncids(post);
		st->post = ExecInitQual((List *) post, NULL);
		st->post_cx = CreateExprContext(estate);
		st->hash_cx = CreateExprContext(estate);
	}
	st->fold_cx = CreateExprContext(estate);
	if (st->sort != NIL)
		st->sorted_slot = ExecInitExtraTupleSlot(estate, node->ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
	narms = list_length(cs->custom_plans) - st->ndims;
	foreach_ptr(Plan, arm, cs->custom_plans)
		if (foreach_current_index(arm) >= narms)
			node->custom_ps = lappend(node->custom_ps, ExecInitNode(arm, estate, eflags));
		else
			st->arms = lappend(st->arms, ExecInitNode(arm, estate, eflags));
	if (st->ndims >= 2 || (st->ndims == 1 && st->dim_kind[0] == 2))
	{
		TupleDesc	td;
		AttrNumber	attno = 1;

		for (int d = 0; d < st->ndims; d++)
		{
			TupleDesc	dt = ExecGetResultType((PlanState *) list_nth(node->custom_ps, d));

			st->dim_off[d] = tot_cols;
			st->dim_ncols[d] = dt->natts;
			tot_cols += dt->natts;
		}
		td = CreateTemplateTupleDesc(Max(tot_cols, 1));
		for (int d = 0; d < st->ndims; d++)
		{
			TupleDesc	dt = ExecGetResultType((PlanState *) list_nth(node->custom_ps, d));

			for (int c = 0; c < dt->natts; c++)
				TupleDescCopyEntry(td, attno++, dt, c + 1);
		}
		sift_tupdesc_finalize(td);
		st->dim_slot = ExecInitExtraTupleSlot(estate, td, &TTSOpsVirtual);
	}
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

static void
probe_dims(TwoState *st, TwoFold *fold, TwoHash **hashes, TupleTableSlot *cell, int d)
{
	TupleTableSlot *sp;
	const int	off = st->dim_off[d];
	const int	nc = st->dim_ncols[d];
	bool		matched = false;

	if (d == st->ndims)
	{
		ExecStoreVirtualTuple(st->dim_slot);
		fold_pair(st, fold, cell, st->dim_slot);
		return;
	}
	st->hash_cx->ecxt_outertuple = st->dim_slot;
	st->hash_cx->ecxt_innertuple = st->dim_slot;
	sift_two_hash_probe(hashes[d], cell);
	while ((sp = sift_two_hash_next(hashes[d])) != NULL)
	{
		matched = true;
		slot_getallattrs(sp);
		for (int c = 0; c < nc; c++)
		{
			st->dim_slot->tts_values[off + c] = sp->tts_values[c];
			st->dim_slot->tts_isnull[off + c] = sp->tts_isnull[c];
		}
		ExecStoreVirtualTuple(st->dim_slot);
		probe_dims(st, fold, hashes, cell, d + 1);
	}
	if (!matched && st->dim_kind[d] == 2)
	{
		for (int c = 0; c < nc; c++)
		{
			st->dim_slot->tts_values[off + c] = (Datum) 0;
			st->dim_slot->tts_isnull[off + c] = true;
		}
		ExecStoreVirtualTuple(st->dim_slot);
		probe_dims(st, fold, hashes, cell, d + 1);
	}
}

/* every cell of the arms, and with outer dims every pair of a cell and matched dim rows; the hashes and their spill files go whichever way the fold ends */
static void
fold_arms(TwoState *st, TwoFold *fold)
{
	TwoHash    *hashes[SIFT_STAR_MAX_DIMS] = {0};

	if (st->ndims == 0)
	{
		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
				fold_pair(st, fold, cell, NULL);
		return;
	}
	if (st->ndims == 1 && st->dim_kind[0] != 2)
	{
		TwoHash    *hash = sift_two_hash_new(linitial(st->dims), linitial(st->css.custom_ps), st->hash_cx, st->gcx, true);

		PG_TRY();
		{
			fold_hashed(st, fold, hash);
		}
		PG_FINALLY();
		{
			sift_two_hash_close(hash);
		}
		PG_END_TRY();
		return;
	}
	PG_TRY();
	{
		for (int d = 0; d < st->ndims; d++)
			hashes[d] = sift_two_hash_new(list_nth(st->dims, d), list_nth(st->css.custom_ps, d), st->hash_cx, st->gcx, false);
		foreach_ptr(PlanState, arm, st->arms)
			for (TupleTableSlot *cell = ExecProcNode(arm); !TupIsNull(cell); cell = ExecProcNode(arm))
			{
				ExecClearTuple(st->dim_slot);
				probe_dims(st, fold, hashes, cell, 0);
			}
	}
	PG_FINALLY();
	{
		for (int d = 0; d < st->ndims; d++)
			if (hashes[d] != NULL)
				sift_two_hash_close(hashes[d]);
	}
	PG_END_TRY();
}

static bool
two_next_group_tuple(TwoState *st, TupleTableSlot *slot)
{
	ExecClearTuple(slot);
	if (!sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull))
		return false;
	if (st->id_map != NULL)
		sift_two_id_map_apply(st->id_map, slot->tts_values, slot->tts_isnull);
	return true;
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
	for (int i = 0; i < st->n_preagg_groups; i++)
		for (ExecClearTuple(slot); sift_agg_group_next(st->preagg_groups[i], slot->tts_values, slot->tts_isnull); ExecClearTuple(slot))
			tuplesort_puttupleslot(st->sorted, ExecStoreVirtualTuple(slot));
	while (two_next_group_tuple(st, slot))
		tuplesort_puttupleslot(st->sorted, ExecStoreVirtualTuple(slot));
	tuplesort_performsort(st->sorted);
}

static bool
arm_star_open(SiftAggState *ist, const SiftTwoExtPlan *plan, const SiftAggSpec *outer)
{
	const SiftAggExt *x = ist->spec->ext;
	int d = plan->dead_left_dim;

	if (ist->star == NULL)
		return true;
	for (int g = 0; d >= 0 && g < x->ndims; g++)
		if ((x->dim[g].guard_dims >> d) & 1)
			d = -1;
	return sift_agg_star_open_deferred(ist->star, ist->nsources, d) == SSO_SCAN &&
		sift_agg_star_one_pass(ist->star) &&
		(plan->base.rewrite_dist_id == 0 || plan->lookup_dim < 0 ||
		 ist->sources[0].ops->jsonb->two_lookup_distinct_ok(ist->star, outer, plan));
}

static void
arm_star_close(SiftAggState *ist)
{
	if (ist->star != NULL)
		sift_agg_star_close(ist->star);
}

static bool
preagg_arm_plan(const TwoState *st, PlanState *arm, int id_attno, List *spine_cell_keys, List *spine_join_keys,
				SubqueryScanState **sub_out, CustomScanState **css_out, SiftAggState **ist_out, SiftTwoExtPlan *plan_out)
{
	SubqueryScanState *sub = NULL;
	List	   *sub_tlist = NIL;
	CustomScanState *css;
	SiftAggState *ist;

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
	if (css->methods == NULL || css->methods->CustomName == NULL ||
		strcmp(css->methods->CustomName, "Sift Aggregate") != 0 || css->ss.ps.qual != NULL)
		return false;
	ist = (SiftAggState *) css;
	if (ist->ran || ist->arm.started || ist->fallback != NULL || ist->spec == NULL || ist->spec->ext == NULL ||
		!ist->spec->ext->unnest || ist->spec->par_strategy != 0 ||
		OidIsValid(ist->spec->text_indexoid) || ist->spec->rows || ist->spec->topk != 0 || ist->nsources < 1)
		return false;
	for (int k = 0; k < ist->nsources; k++)
		if (ist->sources[k].ops == NULL || ist->sources[k].ops->jsonb == NULL ||
			ist->sources[k].ops->jsonb->unnest_two_level == NULL ||
			ist->sources[k].ops->jsonb->two_lookup_distinct_ok == NULL ||
			ist->sources[k].ops->jsonb->two_gran_set_new == NULL)
			return false;
	if (!sift_agg_two_ext_plan_f2(st->spec, st->inputs, ist->spec, sub_tlist, css->ss.ps.plan->targetlist, id_attno,
								  sift_two_unused_left_dim(ist->spec->ext, css->custom_ps), true, true,
								  spine_cell_keys, spine_join_keys, plan_out))
		return false;
	for (int j = 0; j < plan_out->base.naggs; j++)
		if (plan_out->base.agg[j].src == STWO_AGG_DIST_ATTR && st->spec->agg[j].arg.typid == NUMERICOID)
			return false;
	plan_out->dead_lookup.dim_states = css->custom_ps;
	if (plan_out->mapped_raw_leaf >= 0)
		sift_two_bind_dead_lookup_plan(&ist->spec->ext->dim[plan_out->dead_left_dim],
									  list_nth(css->custom_ps, plan_out->dead_left_dim), &plan_out->dead_lookup, st->gcx);
	*sub_out = sub;
	*css_out = css;
	*ist_out = ist;
	return true;
}
static bool
run_preagg_arm(TwoState *st, EState *estate, SubqueryScanState *sub, CustomScanState *css, SiftAggState *ist,
			   const SiftAggSpec *outer_spec, const SiftTwoExtPlan *plan, TwoHash *hash, TwoFold *fold, bool allow_bail)
{
	const uint64 grans0 = ist->stats.grans_preagg;

	for (int k = 0; k < ist->nsources; k++)
	{
		SiftAggScanSrc *src = &ist->sources[k];
		MemoryContext icx = sift_mem_allocset_create(st->gcx, "sift agg two inner fallback");
		MemoryContext old_cx = MemoryContextSwitchTo(icx);
		TupleTableSlot *iscan = css->ss.ss_ScanTupleSlot;
		SiftAggGroup *volatile igroup = sift_agg_group_new(src->spec, icx, iscan->tts_tupleDescriptor);
		bool		used_fallback = false;
		ScanKey		keys = src->keys;
		int			nkeys = src->nkeys;
		bool		ok;
		volatile bool bailed_inner = false;

		PG_TRY();
		{
			if (src->nrt > 0)
				ExecIndexEvalRuntimeKeys(css->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
			if (ist->star != NULL && src->index != NULL)
				keys = sift_agg_star_scan_keys(ist->star, src->index, src->keys, 0, src->ops->zone->in_keys_max, &nkeys);
			ok = src->ops->jsonb->unnest_two_level(outer_spec, sift_two_fold_group(fold), &plan->base, src->spec, igroup,
												   src->heap, src->index, keys, nkeys, estate->es_snapshot,
												   src->router, &ist->stats, ist->star, &used_fallback);
			if (!ok)
			{
				if (allow_bail && k == 0 && ist->stats.grans_preagg == grans0 && !used_fallback)
					bailed_inner = true;
				else
				{
					SIFT_INVARIANT(outer_spec == st->spec || plan->base.rewrite_dist_id == 0 ||
								   plan->lookup_dim < 0 ||
								   src->ops->jsonb->two_lookup_distinct_ok(ist->star, st->spec, plan),
								   "two_preagg: fallback with rewritten count(distinct id) requires distinct lookup");
					sift_two_run_raw(ist, src, igroup, keys, nkeys, estate->es_snapshot);
					used_fallback = true;
				}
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
					if (hash != NULL)
					{
						TupleTableSlot *sp;

						sift_two_hash_probe(hash, out_slot);
						while ((sp = sift_two_hash_next(hash)) != NULL)
							fold_pair(st, fold, out_slot, sp);
					}
					else
						sift_two_fold_cell(fold, out_slot, NULL);
				}
			}
		}
		PG_FINALLY();
		{
			MemoryContextSwitchTo(old_cx);
			sift_agg_group_free(igroup);
			MemoryContextDelete(icx);
		}
		PG_END_TRY();
		if (bailed_inner)
			return false;
	}
	sift_agg_fuse_detach(&ist->arm);
	st->preagg_grans += ist->stats.grans_preagg - grans0;
	return true;
}

static TwoFold *
two_open_fold(TwoState *st)
{
	TwoFold    *fold = sift_two_fold_new(st->spec, st->inputs, st->fold_cx, st->gcx,
										 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);

	st->group = sift_two_fold_group(fold);
	return fold;
}

static bool
two_try_scope(TwoState *st, EState *estate, SiftAggState *ist, CustomScanState *css,
			  const SiftAggSpec *outer_spec, SiftAggGroup *active_grp, const SiftTwoExtPlan *plan,
			  TwoHash *hash, TupleDesc arm_desc)
{
	SiftAggScanSrc *src = ist->nsources == 1 ? &ist->sources[0] : NULL;
	bool		scope_delta = false;

	if (src == NULL || ist->spec->route == NULL || src->ops->jsonb->two_scope_level == NULL)
		return false;
	if (src->nrt > 0)
		ExecIndexEvalRuntimeKeys(css->ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
	if (!src->ops->jsonb->two_scope_level(outer_spec, active_grp, plan, src->spec, &css->ss.ps,
										   src->heap, src->index, src->keys, src->nkeys,
										   estate->es_snapshot, ist->star, hash, arm_desc, &scope_delta))
		return false;
	sift_agg_fuse_detach(&ist->arm);
	st->scope_served = true;
	st->scope_dirty |= scope_delta;
	return true;
}

static bool
two_run_preagg(TwoState *st, EState *estate, TwoFold **fold_out)
{
	const int	narms = list_length(st->arms);
	const bool	multi = narms > 1;
	uint32		eligible_mask = 0;
	volatile uint32 opened_mask = 0;
	SubqueryScanState *subs[SIFT_AGG_FUSE_MAX_ARMS] = {0};
	CustomScanState *csss[SIFT_AGG_FUSE_MAX_ARMS] = {0};
	SiftAggState *ists[SIFT_AGG_FUSE_MAX_ARMS] = {0};
	SiftTwoExtPlan *plans;
	List	   *spine_cell_keys = NIL;
	List	   *spine_join_keys = NIL;
	TwoFold *volatile fold = NULL;
	TwoHash *volatile hash = NULL;
	SiftAggGroup *volatile active_grp = NULL;
	SiftAggGroup *volatile id_group = NULL;
	volatile bool bailed = false;
	List *volatile rem_arms = NIL, *volatile rem_ids = NIL;
	bool		has_pair = false;
	int			pair_a0 = -1,
				pair_a1 = -1,
				pair_sub_ecol = -1;
	int			order[SIFT_AGG_FUSE_MAX_ARMS];
	int			nord = 0;

	const uint32 all_mask = narms == 32 ? ~UINT32_C(0) : (UINT32_C(1) << narms) - 1;
	const uint32 non_disj = all_mask & ~st->disjoint_arm_mask;

	if (narms < 1 || narms > SIFT_AGG_FUSE_MAX_ARMS)
		return false;
	if (multi && st->disjoint_arm_mask == 0 && pg_popcount32(non_disj) != 2)
		return false;
	if (st->ndims != 0 && !(st->ndims == 1 && st->dim_kind[0] != 2 && st->post == NULL))
		return false;
	if (st->ndims == 1)
	{
		const List *dm = linitial(st->dims);
		const List *ops_list = lfourth(dm);

		if (lfourth(ops_list) != NIL)
			return false;
		spine_cell_keys = (List *) lsecond(dm);
		spine_join_keys = (List *) lthird(dm);
	}
	plans = MemoryContextAllocZero(st->gcx, narms * sizeof(SiftTwoExtPlan));
	for (int a = 0; a < narms; a++)
	{
		const int	id_att = !multi ? st->id_attno
			: (a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0);

		if (multi && !((st->disjoint_arm_mask >> a) & 1) && pg_popcount32(non_disj) != 2)
			continue;
		if (preagg_arm_plan(st, (PlanState *) list_nth(st->arms, a), id_att,
							spine_cell_keys, spine_join_keys,
							&subs[a], &csss[a], &ists[a], &plans[a]))
		{
			plans[a].jexpr_cache = st->jexpr_cache[a];
			eligible_mask |= UINT32_C(1) << a;
		}
	}
	if (multi)
	{
		has_pair = sift_two_find_per_gran_pair(st->spec, st->inputs, st->dims, st->ndims, st->dim_kind,
											   narms, st->disjoint_arm_mask, eligible_mask, plans,
											   &pair_a0, &pair_a1, &pair_sub_ecol);
		if (!has_pair)
			eligible_mask &= st->disjoint_arm_mask;
	}
	if (eligible_mask == 0)
		return false;
	for (int a = 0; a < narms; a++)
		if ((!has_pair || (a != pair_a0 && a != pair_a1)) && nord < lengthof(order))
			order[nord++] = a;
	if (has_pair && nord + 2 <= lengthof(order))
	{
		order[nord++] = pair_a0;
		order[nord++] = pair_a1;
	}
	PG_TRY();
	{
		if (st->ndims == 1)
		{
			hash = sift_two_hash_new(linitial(st->dims), linitial(st->css.custom_ps), st->hash_cx, st->gcx, true);
			if (sift_two_hash_spilled(hash))
			{
				eligible_mask = 0;
				has_pair = false;
			}
			else
			{
				const bool	unique_spine = sift_two_hash_unique_keys(hash);

				for (int a = 0; a < narms; a++)
					if (((eligible_mask >> a) & 1) && plans[a].base.rewrite_dist_id != 0 && !unique_spine)
						eligible_mask &= ~(UINT32_C(1) << a);
				if (has_pair && (!((eligible_mask >> pair_a0) & 1) || !((eligible_mask >> pair_a1) & 1)))
				{
					eligible_mask &= ~(UINT32_C(1) << pair_a0) & ~(UINT32_C(1) << pair_a1);
					has_pair = false;
				}
			}
			if (eligible_mask == 0)
			{
				fold = two_open_fold(st);
				fold_hashed(st, fold, hash);
			}
		}
		if (eligible_mask != 0)
		{
			for (int oi = 0; oi < nord; oi++)
			{
				const int	a = order[oi];
				const bool	is_pair = has_pair && (a == pair_a0 || a == pair_a1);
				const bool	defer = multi && fold == NULL;
				bool		run_preagg = ((eligible_mask >> a) & 1) != 0;

				if (run_preagg)
				{
					opened_mask |= UINT32_C(1) << a;
					run_preagg = arm_star_open(ists[a], &plans[a], st->spec);
				}
				if (run_preagg && hash != NULL)
				{
					plans[a].spine_hash = hash;
					plans[a].arm_desc = ExecGetResultType((PlanState *) list_nth(st->arms, a));
				}
				if (run_preagg && is_pair)
				{
					if (a == pair_a0)
					{
						struct TwoGranSet *pgs = ists[a]->sources[0].ops->jsonb->two_gran_set_new(st->gcx);
						if (fold == NULL)
							fold = two_open_fold(st);
						id_group = sift_two_fold_ids(st->spec, plans[pair_a0].base.rewrite_dist_id | plans[pair_a1].base.rewrite_dist_id,
													 st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
						plans[pair_a0].id_group = plans[pair_a1].id_group = id_group;
						plans[pair_a0].pair_disjoint_ecol = pair_sub_ecol;
						plans[pair_a0].pair_ok_grans = plans[pair_a1].pair_check_grans = pgs;
					}
					plans[a].bail_no_cube = defer && a == pair_a0 && rem_arms == NIL;
					run_preagg = run_preagg_arm(st, estate, subs[a], csss[a], ists[a], st->spec, &plans[a],
											   hash, fold, plans[a].bail_no_cube);
					if (!run_preagg)
					{
						sift_agg_group_free(st->group);
						st->group = NULL;
						fold = NULL;
						if (id_group != NULL)
							sift_agg_group_free(id_group);
						id_group = NULL;
					}
				}
				else if (run_preagg)
				{
					SiftAggSpec *outer_spec = sift_two_fold_outer_spec(st->spec, &plans[a],
													st->ndims == 1 && st->dim_kind[0] == 1, st->gcx);
					TwoFold    *afold = sift_two_fold_new(outer_spec, st->inputs, st->fold_cx, st->gcx,
														  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
					const bool	allow_bail = defer || (!multi && hash == NULL);

					plans[a].bail_no_cube = defer;

					active_grp = sift_two_fold_group(afold);
					if (!multi)
					{
						fold = afold;
						st->group = active_grp;
					}
					run_preagg = two_try_scope(st, estate, ists[a], csss[a], outer_spec, active_grp, &plans[a], hash,
											  ExecGetResultType((PlanState *) list_nth(st->arms, a))) ||
						run_preagg_arm(st, estate, subs[a], csss[a], ists[a], outer_spec, &plans[a], hash, afold, allow_bail);
					if (!run_preagg)
					{
						st->group = NULL;
						sift_agg_group_free(active_grp);
					}
					if (run_preagg && multi)
					{
						st->cells += sift_two_fold_cells(afold);
						if (st->n_preagg_groups < lengthof(st->preagg_groups))
							st->preagg_groups[st->n_preagg_groups++] = sift_two_fold_finish(afold);
					}
					active_grp = NULL;
				}
				if ((opened_mask >> a) & 1)
				{
					arm_star_close(ists[a]);
					opened_mask &= ~(UINT32_C(1) << a);
				}
				if (!run_preagg)
				{
					PlanState  *arm = (PlanState *) list_nth(st->arms, a);

					if (!multi && hash == NULL)
					{
						bailed = true;
						break;
					}
					if (has_pair && a == pair_a0)
						eligible_mask &= ~(UINT32_C(1) << pair_a1);
					if (defer && !sift_two_fold_arm_projection_raises(arm))
					{
						rem_arms = lappend(rem_arms, arm);
						rem_ids = lappend_int(rem_ids, list_nth_int(st->arm_id_attnos, a));
						continue;
					}
					for (int b = oi + 1; b < nord; b++)
						if ((eligible_mask >> order[b]) & 1)
							sift_agg_fuse_detach(&ists[order[b]]->arm);
					if (fold == NULL)
						fold = two_open_fold(st);
					foreach_ptr(PlanState, pending, rem_arms)
						sift_two_fold_arm(fold, pending, hash);
					list_free(rem_arms);
					list_free(rem_ids);
					rem_arms = rem_ids = NIL;
					sift_two_fold_arm(fold, arm, hash);
				}
			}
			if (!bailed)
			{
				if (id_group != NULL)
				{
					st->id_map = sift_two_id_map_drain(st->gcx, st->spec, st->css.ss.ss_ScanTupleSlot,
													   id_group, plans[pair_a0].base.rewrite_dist_id | plans[pair_a1].base.rewrite_dist_id);
					sift_agg_group_free(id_group);
					id_group = NULL;
				}
				TwoFold *stream_fold = fold == NULL && list_length(rem_arms) >= 2
					? sift_two_stream(st->spec, st->inputs, rem_arms, rem_ids, hash ? linitial(st->dims) : NIL,
									  NULL, st->fold_cx, st->hash_cx, st->gcx,
									  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, hash, &st->streamed) : NULL;

				if (stream_fold != NULL)
					fold = stream_fold;
				else
				{
					if (fold == NULL)
						fold = two_open_fold(st);
					foreach_ptr(PlanState, arm, rem_arms)
						sift_two_fold_arm(fold, arm, hash);
				}
				st->group = sift_two_fold_group(fold);
				if (hash != NULL && sift_two_hash_left(hash))
					fold_unmatched(st, fold, hash);
			}
		}
	}
	PG_FINALLY();
	{
		if (id_group != NULL)
			sift_agg_group_free(id_group);
		if (active_grp != NULL && active_grp != st->group)
			sift_agg_group_free(active_grp);
		if (hash != NULL)
			sift_two_hash_close(hash);
		for (int a = 0; a < narms; a++)
			if ((opened_mask >> a) & 1)
				arm_star_close(ists[a]);
		list_free(rem_arms);
		list_free(rem_ids);
	}
	PG_END_TRY();
	if (bailed)
		return false;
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
	st->cells = 0;
	st->n_preagg_groups = 0;
	st->preagg_at = 0;
	st->id_map = NULL;
	if (!two_run_preagg(st, estate, &fold))
	{
		fold = st->ndims <= 1 && st->post == NULL && (st->ndims == 0 || st->dim_kind[0] != 2)
			? sift_two_stream(st->spec, st->inputs, st->arms, st->arm_id_attnos, st->ndims ? linitial(st->dims) : NIL,
							  st->ndims ? linitial(st->css.custom_ps) : NULL, st->fold_cx, st->hash_cx, st->gcx,
							  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, NULL, &st->streamed) : NULL;
		if (fold == NULL)
		{
			fold = two_open_fold(st);
			fold_arms(st, fold);
		}
	}
	st->group = sift_two_fold_finish(fold);
	st->stream_parallel_batches = sift_two_fold_stream_parallel_batches(fold);
	st->cells += sift_two_fold_cells(fold);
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
	while (st->preagg_at < st->n_preagg_groups)
	{
		if (sift_agg_group_next(st->preagg_groups[st->preagg_at], slot->tts_values, slot->tts_isnull))
			return ExecStoreVirtualTuple(slot);
		st->preagg_at++;
	}
	if (!two_next_group_tuple(st, slot))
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
	for (int i = 0; i < st->n_preagg_groups; i++)
		if (st->preagg_groups[i] != NULL)
			sift_agg_group_free(st->preagg_groups[i]);
	st->n_preagg_groups = 0;
	st->preagg_at = 0;
	st->id_map = NULL;
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	st->gcx = NULL;
	st->group = NULL;
	st->cells = 0;
	st->preagg_grans = 0;
	st->scope_served = false;
	st->scope_dirty = false;
	st->streamed = 0;
	st->stream_parallel_batches = 0;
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
	foreach_ptr(PlanState, arm, st->arms)
		sift_agg_rescan_child(&node->ss.ps, arm);
	sift_cscan_rescan(node);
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
		if (st->scope_served)
		{
			ExplainPropertyText("Scope Source", "Stored summary", es);
			ExplainPropertyText("Summary Coverage", st->scope_dirty ? "Corrected with changes" : "Current", es);
		}
		ExplainPropertyUInteger("Intermediate Groups", NULL, st->cells, es);
		sift_two_stream_explain(st->streamed, st->stream_parallel_batches, es);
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

SIFT_CSCAN_CREATE_STATE(two_create_state, TwoState, two_exec_methods, NULL)

const CustomScanMethods sift_agg_two_plan_methods = {"Sift Two-Level Aggregate", two_create_state};
