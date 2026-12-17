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
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "agg/engine.h"
#include "agg/cscan.h"
#include "agg/exec/int.h"
#include "agg/explain.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "agg/two/exec_int.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_two.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "agg/two/two.h"
#include "core/compat.h"
#include "core/sift.h"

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
	foreach_int(a, (List *) list_nth(cs->custom_private, 6))
		st->disjoint_arms = bms_add_member(st->disjoint_arms, a);
	st->arm_id_attnos = list_length(cs->custom_private) >= 8 ? (List *) list_nth(cs->custom_private, 7) : NIL;
	fix_opfuncids((Node *) st->inputs);
	if (dims_priv != NIL)
	{
		Node	   *post = copyObject(lsecond(dims_priv));

		st->dim_kind = palloc_array(int, st->ndims);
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
	st->jexpr_cache = palloc0_array(struct SiftAggPgExpr **, narms);
	foreach_ptr(Plan, arm, cs->custom_plans)
		if (foreach_current_index(arm) >= narms)
			node->custom_ps = lappend(node->custom_ps, ExecInitNode(arm, estate, eflags));
		else
			st->arms = lappend(st->arms, ExecInitNode(arm, estate, eflags));
	if (st->ndims >= 2 || (st->ndims == 1 && st->dim_kind[0] != TWO_DIM_INNER && st->dim_kind[0] != TWO_DIM_SPINE_LEFT))
	{
		TupleDesc	td;
		int			attno = 1;

		st->dim_off = palloc_array(int, st->ndims);
		st->dim_ncols = palloc_array(int, st->ndims);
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

static bool
two_next_group_tuple(TwoState *st, TupleTableSlot *slot)
{
	ExecClearTuple(slot);
	return sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull);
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
	for (int i = 0; i < st->n_arm_groups; i++)
		for (ExecClearTuple(slot); sift_agg_group_next(st->arm_groups[i], slot->tts_values, slot->tts_isnull); ExecClearTuple(slot))
			tuplesort_puttupleslot(st->sorted, ExecStoreVirtualTuple(slot));
	while (two_next_group_tuple(st, slot))
		tuplesort_puttupleslot(st->sorted, ExecStoreVirtualTuple(slot));
	tuplesort_performsort(st->sorted);
}

static bool
cohort_star_shareable(const SiftAggState *lead, const SiftAggState *cand)
{
	const SiftAggExt *x = lead->spec->ext,
			   *y = cand->spec->ext;

	if (lead->star == NULL || cand->star == NULL || x == NULL || y == NULL || x->ndims != y->ndims)
		return false;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d],
				   *yd = &y->dim[d];

		if (xd->mode != yd->mode || xd->nkeys != yd->nkeys || xd->null_safe != yd->null_safe)
			return false;
		if (sift_star_keeps_fact(xd->mode))
			continue;
		for (int k = 0; k < xd->nkeys; k++)
			if (xd->fsrc[k] != yd->fsrc[k] || xd->fatt[k] != yd->fatt[k] || xd->ftype[k] != yd->ftype[k])
				return false;
	}
	return true;
}

static bool
arm_star_open(SiftAggState *ist, const SiftTwoExtPlan *plan)
{
	const SiftAggExt *x = ist->spec->ext;
	int d = plan->dead_left_dim;

	if (ist->star == NULL)
		return true;
	for (int g = 0; d >= 0 && g < x->ndims; g++)
		if ((x->dim[g].guard_dims >> d) & 1)
			d = -1;
	if (d >= 0 && !OidIsValid(plan->dead_lookup.plan.lookup_relid) &&
		agg_lookup_skip_unsafe(list_nth(ist->css.custom_ps, d), x->dim[d].probed, NULL))
		d = -1;
	if (sift_agg_star_open_deferred(ist->star, ist->nsources, d) != SSO_SCAN ||
		!sift_agg_star_one_pass(ist->star) ||
		!ist->sources[0].ops->jsonb->two_lookup_distinct_ok(ist->star, plan))
		return false;
	sift_agg_scope_route_bind_star(ist->spec, ist->sources, ist->nsources, ist->star,
								   ist->css.ss.ps.state->es_snapshot, ist->css.ss.ps.state->es_query_cxt);
	return true;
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

	if (id_attno < 0)
		return false;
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
	plan_out->dead_lookup.dim_states = css->custom_ps;
	if (plan_out->mapped_raw_leaf >= 0)
		sift_two_bind_dead_lookup_plan(&ist->spec->ext->dim[plan_out->dead_left_dim],
									  list_nth(css->custom_ps, plan_out->dead_left_dim),
									  ist->nsources == 1 ? &ist->sources[0] : NULL, &plan_out->dead_lookup, st->gcx);
	*sub_out = sub;
	*css_out = css;
	*ist_out = ist;
	return true;
}
static void
drain_inner_group(TwoState *st, SubqueryScanState *sub, CustomScanState *css, SiftAggGroup *igroup,
				  TwoHash *hash, TwoFold *fold)
{
	TupleTableSlot *iscan = css->ss.ss_ScanTupleSlot;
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
				sift_two_fold_pair(st, fold, out_slot, sp);
		}
		else
			sift_two_fold_cell(fold, out_slot, NULL);
	}
}

static void
two_note_inner_group(TwoState *st, const SiftAggGroup *g)
{
	uint64		puts = 0,
				bytes = 0;

	if (g == NULL)
		return;
	sift_agg_group_spill_stats(g, &puts, &bytes);
	st->inner_spill_count += puts;
	st->inner_spill_bytes += bytes;
	st->inner_spill_parts += sift_agg_group_spill_parts(g);
	st->inner_peak_bytes = Max(st->inner_peak_bytes, sift_agg_group_bytes(g));
	st->inner_budget_bytes = Max(st->inner_budget_bytes, sift_agg_group_budget(g));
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
		ErrorData *volatile raised = NULL;

		SIFT_PG_TRY_QUIET();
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
					sift_two_run_raw(ist, src, igroup, keys, nkeys, estate->es_snapshot);
					used_fallback = true;
				}
			}
			if (used_fallback)
				drain_inner_group(st, sub, css, igroup, hash, fold);
		}
		SIFT_PG_CATCH_QUIET();
		{
			/* a cast error's strings live in icx; copy them out before that context is deleted */
			MemoryContextSwitchTo(old_cx);
			raised = CopyErrorData();
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
		MemoryContextSwitchTo(old_cx);
		two_note_inner_group(st, igroup);
		sift_agg_group_free(igroup);
		MemoryContextDelete(icx);
		if (raised != NULL)
			sift_error_rethrow(raised);
		if (bailed_inner)
			return false;
	}
	sift_agg_fuse_detach(&ist->arm);
	st->preagg_grans += ist->stats.grans_preagg - grans0;
	st->stored_preagg_arms += ist->stats.derived_preagg_used;
	return true;
}

static TwoFold *two_drop_fold(TwoState *st) { sift_agg_group_free(st->group); st->group = NULL; return NULL; }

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
	Bitmapset  *eligible = NULL;
	Bitmapset  *non_disjoint;
	MemoryContext old;
	bool		candidate_pair;
	volatile int opened_arm = -1;
	SubqueryScanState **subs;
	CustomScanState **csss;
	SiftAggState **ists;
	SiftTwoExtPlan *plans;
	List	   *spine_cell_keys = NIL;
	List	   *spine_join_keys = NIL;
	TwoFold *volatile fold = NULL;
	TwoHash *volatile hash = NULL;
	SiftAggGroup *volatile active_grp = NULL;
	volatile bool bailed = false;
	List *volatile rem_arms = NIL, *volatile rem_ids = NIL;
	bool		has_pair = false;
	int			pair_a0 = -1,
				pair_a1 = -1,
				pair_sub_ecol = -1;
	int		   *order;
	int			nord = 0;

	if (narms < 1)
		return false;
	if (st->ndims != 0 && !(st->ndims == 1 && (st->dim_kind[0] == TWO_DIM_INNER || st->dim_kind[0] == TWO_DIM_SPINE_LEFT) && st->post == NULL))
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
	old = MemoryContextSwitchTo(st->gcx);
	non_disjoint = bms_del_members(bms_add_range(NULL, 0, narms - 1), st->disjoint_arms);
	candidate_pair = bms_num_members(non_disjoint) == 2;
	subs = palloc_array(SubqueryScanState *, narms);
	csss = palloc_array(CustomScanState *, narms);
	ists = palloc_array(SiftAggState *, narms);
	plans = palloc0_array(SiftTwoExtPlan, narms);
	for (int a = 0; a < narms; a++)
	{
		const bool	arm_disjoint = !multi || bms_is_member(a, st->disjoint_arms);
		const int	raw_id = !multi ? st->id_attno
			: (a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0);
		const int	id_att = (arm_disjoint || candidate_pair) ? raw_id : 0;

		if (preagg_arm_plan(st, (PlanState *) list_nth(st->arms, a), id_att,
							spine_cell_keys, spine_join_keys,
							&subs[a], &csss[a], &ists[a], &plans[a]))
		{
			if (plans[a].njexpr > 0 && st->jexpr_cache[a] == NULL)
				st->jexpr_cache[a] = MemoryContextAllocZero(estate->es_query_cxt, plans[a].njexpr * sizeof(*st->jexpr_cache[a]));
			plans[a].jexpr_cache = st->jexpr_cache[a];
			eligible = bms_add_member(eligible, a);
		}
	}
	if (multi && !bms_is_empty(non_disjoint))
	{
		has_pair = sift_two_find_per_gran_pair(st->spec, st->inputs, st->dims, st->ndims, st->dim_kind,
											   non_disjoint, eligible, plans,
											   &pair_a0, &pair_a1, &pair_sub_ecol);
		if (!has_pair)
		{
			int			a = -1;

			while ((a = bms_next_member(non_disjoint, a)) >= 0)
			{
				if (!bms_is_member(a, eligible) || plans[a].base.rewrite_dist_id == 0)
					continue;
				if (!preagg_arm_plan(st, (PlanState *) list_nth(st->arms, a), 0,
									 spine_cell_keys, spine_join_keys,
									 &subs[a], &csss[a], &ists[a], &plans[a]) ||
					plans[a].base.rewrite_dist_id != 0)
					eligible = bms_del_member(eligible, a);
			}
		}
	}
	bms_free(non_disjoint);
	if (bms_is_empty(eligible))
	{
		MemoryContextSwitchTo(old);
		return false;
	}
	order = palloc_array(int, narms);
	if (has_pair)
	{
		order[nord++] = pair_a0;
		order[nord++] = pair_a1;
	}
	for (int a = 0; a < narms; a++)
		if (!has_pair || (a != pair_a0 && a != pair_a1))
			order[nord++] = a;
	MemoryContextSwitchTo(old);
	PG_TRY();
	{
		if (st->ndims == 1)
		{
			hash = sift_two_hash_new(linitial(st->dims), linitial(st->css.custom_ps), st->hash_cx, st->gcx, true);
			if (sift_two_hash_spilled(hash))
			{
				eligible = NULL;
				has_pair = false;
			}
			else
			{
				const bool	unique_spine = sift_two_hash_unique_keys(hash);

				if (!unique_spine)
					for (int a = 0; a < narms; a++)
						if (bms_is_member(a, eligible) && plans[a].base.rewrite_dist_id != 0)
						{
							if (!preagg_arm_plan(st, (PlanState *) list_nth(st->arms, a), 0,
												 spine_cell_keys, spine_join_keys,
												 &subs[a], &csss[a], &ists[a], &plans[a]) ||
								plans[a].base.rewrite_dist_id != 0)
								eligible = bms_del_member(eligible, a);
							else if (plans[a].njexpr > 0)
							{
								if (st->jexpr_cache[a] == NULL)
									st->jexpr_cache[a] = MemoryContextAllocZero(estate->es_query_cxt, plans[a].njexpr * sizeof(*st->jexpr_cache[a]));
								plans[a].jexpr_cache = st->jexpr_cache[a];
							}
						}
				if (has_pair && (!bms_is_member(pair_a0, eligible) || !bms_is_member(pair_a1, eligible)))
				{
					eligible = bms_del_member(bms_del_member(eligible, pair_a0), pair_a1);
					has_pair = false;
				}
			}
			if (bms_is_empty(eligible))
			{
				fold = two_open_fold(st);
				sift_two_fold_hashed(st, fold, hash);
			}
		}
		if (!bms_is_empty(eligible))
		{
			Bitmapset  *shared_done = NULL;
			Bitmapset  *shared_bailed = NULL;
			bool		data_bailed = false;

			if (has_pair)
			{
				struct TwoGranSet *pgs = ists[pair_a0]->sources[0].ops->jsonb->two_gran_set_new(st->gcx);

				plans[pair_a0].pair_disjoint_ecol = pair_sub_ecol;
				plans[pair_a0].pair_ok_grans = plans[pair_a1].pair_check_grans = pgs;
			}
			if (multi && bms_num_members(eligible) >= 2)
			{
				int		   *cohort_of = palloc_array(int, narms);
				int		   *cohort_sz = palloc0_array(int, narms);
				const int	ncohorts = sift_two_partition_cohorts(order, nord, narms, eligible, csss, ists,
																  has_pair, pair_a0, pair_a1, cohort_of, cohort_sz);

				for (int c = 0; c < ncohorts; c++)
				{
					int		   *cohort;
					int			ncohort = 0;
					const bool	fold_was_null = fold == NULL;
					bool		any_non_disj_ok = false;
					bool		stars_ok = true;
					bool		cohort_stream_ok = false;
					List	   *cohort_arms = NIL,
							   *cohort_ids = NIL;
					SiftTwoCoverage *cov = NULL;
					int			n_opened = 0;

					if (cohort_sz[c] < 2)
						continue;
					cohort = palloc_array(int, cohort_sz[c]);
					for (int oi = 0; oi < nord; oi++)
						if (cohort_of[order[oi]] == c)
							cohort[ncohort++] = order[oi];
					SiftAggScanSrc *src0 = &ists[cohort[0]]->sources[0];
					SiftTwoSharedArm *sarms = palloc0_array(SiftTwoSharedArm, ncohort);
					TwoFold   **afolds = palloc0_array(TwoFold *, ncohort);
					MemoryContext *icxs = palloc0_array(MemoryContext, ncohort);
					uint64	   *grans0 = palloc0_array(uint64, ncohort);
					ScanKey		keys = src0->keys;
					int			nkeys = src0->nkeys;
					volatile bool ok_multi = false;

					bool		share_star = ists[cohort[0]]->star != NULL;

					for (int i = 1; i < ncohort && share_star; i++)
						share_star = cohort_star_shareable(ists[cohort[0]], ists[cohort[i]]);
					if (share_star)
					{
						n_opened = 1;
						stars_ok = arm_star_open(ists[cohort[0]], &plans[cohort[0]]);
						for (int i = 1; i < ncohort && stars_ok; i++)
						{
							const int	a = cohort[i];

							if (!ists[a]->sources[0].ops->jsonb->two_lookup_distinct_ok(ists[cohort[0]]->star, &plans[a]))
								stars_ok = false;
						}
					}
					else
					{
						for (int i = 0; i < ncohort; i++)
						{
							const int	a = cohort[i];

							n_opened = i + 1;
							if (!arm_star_open(ists[a], &plans[a]))
							{
								stars_ok = false;
								break;
							}
						}
					}
					if (!stars_ok)
					{
						for (int i = n_opened - 1; i >= 0; i--)
							arm_star_close(ists[cohort[i]]);
						continue;
					}
					if (fold_was_null && ncohort >= 2)
					{
						bool		can = true;

						for (int i = 0; i < ncohort && can; i++)
						{
							const int	a = cohort[i];
							PlanState  *arm = (PlanState *) list_nth(st->arms, a);
							const int	id_att = a < list_length(st->arm_id_attnos) ? list_nth_int(st->arm_id_attnos, a) : 0;

							if (id_att <= 0 || sift_two_fold_arm_projection_raises(arm))
								can = false;
							else if (cohort_arms != NIL && !sift_two_stream_can_add(cohort_arms, cohort_ids, arm, id_att, st->gcx))
								can = false;
							else
							{
								cohort_arms = lappend(cohort_arms, arm);
								cohort_ids = lappend_int(cohort_ids, id_att);
							}
						}
						if (can && list_length(cohort_arms) == ncohort)
						{
							cohort_stream_ok = true;
							cov = MemoryContextAllocZero(st->gcx, sizeof(*cov));
							cov->cx = st->gcx;
							cov->date_leaf = -1;
						}
						else
						{
							list_free(cohort_arms);
							list_free(cohort_ids);
							cohort_arms = cohort_ids = NIL;
						}
					}
					for (int i = 0; i < ncohort; i++)
					{
						const int	a = cohort[i];
						const bool	disj = !cohort_stream_ok && bms_is_member(a, st->disjoint_arms);
						SiftAggSpec *ospec = disj ? sift_two_fold_outer_spec(st->spec, &plans[a],
																			 st->ndims == 1 && st->dim_kind[0] == TWO_DIM_SPINE_LEFT, st->gcx)
							: st->spec;

						if (hash != NULL)
						{
							plans[a].spine_hash = hash;
							plans[a].arm_desc = ExecGetResultType((PlanState *) list_nth(st->arms, a));
						}
						if (disj)
							afolds[i] = sift_two_fold_new(ospec, st->inputs, st->fold_cx, st->gcx,
														  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
						else
						{
							if (fold == NULL)
								fold = two_open_fold(st);
							if (cohort_stream_ok && plans[a].base.rewrite_dist_id != 0)
								sift_two_fold_add_dist_pieces(fold, plans[a].base.rewrite_dist_id);
							else if (has_pair && (a == pair_a0 || a == pair_a1))
								sift_two_fold_add_dist_pieces(fold, plans[pair_a0].base.rewrite_dist_id | plans[pair_a1].base.rewrite_dist_id);
							afolds[i] = fold;
						}
						icxs[i] = sift_mem_allocset_create(st->gcx, "sift agg two shared inner");
						grans0[i] = ists[a]->stats.grans_preagg;
						sarms[i] = (SiftTwoSharedArm) {
							.outer_spec = ospec,
							.outer_group = sift_two_fold_group(afolds[i]),
							.plan = &plans[a].base,
							.inner_spec = ists[a]->sources[0].spec,
							.inner_group = sift_agg_group_new(ists[a]->sources[0].spec, icxs[i],
															  csss[a]->ss.ss_ScanTupleSlot->tts_tupleDescriptor),
							.stats = &ists[a]->stats,
							.star = share_star ? ists[cohort[0]]->star : ists[a]->star,
							.cov = cov,
							.allow_bail = fold_was_null,
							.allow_partial = cohort_stream_ok
						};
					}
					if (ists[cohort[0]]->star != NULL && src0->index != NULL)
						keys = sift_agg_star_scan_keys(ists[cohort[0]]->star, src0->index, src0->keys, 0, src0->ops->zone->in_keys_max, &nkeys);
					PG_TRY();
					{
						ok_multi = src0->ops->jsonb->unnest_two_level_multi(sarms, ncohort, src0->heap, src0->index,
																			keys, nkeys, estate->es_snapshot, src0->router);
					}
					PG_FINALLY();
					{
						for (int i = n_opened - 1; i >= 0; i--)
							arm_star_close(ists[cohort[i]]);
					}
					PG_END_TRY();
					if (ok_multi && cohort_stream_ok && sarms[0].needs_stream)
					{
						uint64		added_grans = 0;
						int			added_stored_arms = 0;
						TwoFold    *sf;

						for (int i = 0; i < ncohort; i++)
						{
							const int	a = cohort[i];

							added_grans += ists[a]->stats.grans_preagg - grans0[i];
							added_stored_arms += ists[a]->stats.derived_preagg_used;
							two_note_inner_group(st, sarms[i].inner_group);
							sift_agg_group_free(sarms[i].inner_group);
							MemoryContextDelete(icxs[i]);
						}
						sf = sift_two_stream_cov(st->spec, st->inputs, cohort_arms, cohort_ids,
												 hash ? linitial(st->dims) : NIL, NULL,
												 st->fold_cx, st->hash_cx, st->gcx,
												 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor,
												 hash, fold, cov, &st->streamed);
						if (sf != NULL)
						{
							fold = sf;
							st->preagg_grans += added_grans;
							st->stored_preagg_arms += added_stored_arms;
							for (int i = 0; i < ncohort; i++)
								shared_done = bms_add_member(shared_done, cohort[i]);
						}
						else
						{
							fold = two_drop_fold(st);
							for (int i = 0; i < ncohort; i++)
								shared_bailed = bms_add_member(shared_bailed, cohort[i]);
						}
					}
					else
					{
						for (int i = 0; i < ncohort; i++)
						{
							const int	a = cohort[i];
							const bool	disj = !cohort_stream_ok && bms_is_member(a, st->disjoint_arms);

							if (ok_multi && sarms[i].handled)
							{
								if (sarms[i].used_fallback)
									drain_inner_group(st, subs[a], csss[a], sarms[i].inner_group, hash, afolds[i]);
								sift_agg_fuse_detach(&ists[a]->arm);
								st->preagg_grans += ists[a]->stats.grans_preagg - grans0[i];
								st->stored_preagg_arms += ists[a]->stats.derived_preagg_used;
								if (disj)
								{
									st->cells += sift_two_fold_cells(afolds[i]);
									st->arm_groups[st->n_arm_groups++] = sift_two_fold_finish(afolds[i]);
								}
								else
									any_non_disj_ok = true;
								shared_done = bms_add_member(shared_done, a);
							}
							else
							{
								if (sarms[i].bailed)
									shared_bailed = bms_add_member(shared_bailed, a);
								if (disj)
									sift_agg_group_free(sift_two_fold_group(afolds[i]));
							}
							two_note_inner_group(st, sarms[i].inner_group);
							sift_agg_group_free(sarms[i].inner_group);
							MemoryContextDelete(icxs[i]);
						}
						if (fold_was_null && fold != NULL && !any_non_disj_ok)
							fold = two_drop_fold(st);
					}
					list_free(cohort_arms);
					list_free(cohort_ids);
				}
			}
			for (int oi = 0; oi < nord; oi++)
			{
				const int	a = order[oi];
				const bool	is_pair = has_pair && (a == pair_a0 || a == pair_a1);
				const bool	is_overlap = multi && !bms_is_member(a, st->disjoint_arms) && !is_pair;
				const bool	defer = multi && fold == NULL;
				bool		run_preagg = bms_is_member(a, eligible) && !bms_is_member(a, shared_bailed);

				if (bms_is_member(a, shared_done))
					continue;
				if (run_preagg && defer && data_bailed && rem_arms != NIL)
				{
					PlanState  *arm = (PlanState *) list_nth(st->arms, a);

					if (!sift_two_fold_arm_projection_raises(arm) &&
						sift_two_stream_can_add(rem_arms, rem_ids, arm, list_nth_int(st->arm_id_attnos, a), st->gcx))
						run_preagg = false;
				}
				plans[a].data_bailed = &data_bailed;

				if (run_preagg)
				{
					opened_arm = a;
					run_preagg = arm_star_open(ists[a], &plans[a]);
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
						if (fold == NULL)
							fold = two_open_fold(st);
						sift_two_fold_add_dist_pieces(fold, plans[pair_a0].base.rewrite_dist_id | plans[pair_a1].base.rewrite_dist_id);
					}
					plans[a].bail_no_cube = defer && a == pair_a0;
					run_preagg = run_preagg_arm(st, estate, subs[a], csss[a], ists[a], st->spec, &plans[a],
											   hash, fold, plans[a].bail_no_cube);
					if (!run_preagg)
						fold = two_drop_fold(st);
				}
				else if (run_preagg && is_overlap)
				{
					if (fold == NULL)
						fold = two_open_fold(st);
					plans[a].bail_no_cube = defer;
					run_preagg = run_preagg_arm(st, estate, subs[a], csss[a], ists[a], st->spec, &plans[a], hash, fold, defer);
					if (!run_preagg && defer)
						fold = two_drop_fold(st);
				}
				else if (run_preagg)
				{
					SiftAggSpec *outer_spec = sift_two_fold_outer_spec(st->spec, &plans[a],
													st->ndims == 1 && st->dim_kind[0] == TWO_DIM_SPINE_LEFT, st->gcx);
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
						st->arm_groups[st->n_arm_groups++] = sift_two_fold_finish(afold);
					}
					active_grp = NULL;
				}
				if (opened_arm >= 0)
				{
					arm_star_close(ists[a]);
					opened_arm = -1;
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
						eligible = bms_del_member(eligible, pair_a1);
					if ((defer || (multi && bms_is_member(a, shared_bailed))) && !sift_two_fold_arm_projection_raises(arm))
					{
						rem_arms = lappend(rem_arms, arm);
						rem_ids = lappend_int(rem_ids, list_nth_int(st->arm_id_attnos, a));
						continue;
					}
					for (int b = oi + 1; b < nord; b++)
						if (bms_is_member(order[b], eligible))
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
				TwoFold *stream_fold = list_length(rem_arms) >= 2
					? (fold == NULL
					   ? sift_two_stream(st->spec, st->inputs, rem_arms, rem_ids, hash ? linitial(st->dims) : NIL,
										 NULL, st->fold_cx, st->hash_cx, st->gcx,
										 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, hash, &st->streamed)
					   : sift_two_stream_cov(st->spec, st->inputs, rem_arms, rem_ids, hash ? linitial(st->dims) : NIL,
											 NULL, st->fold_cx, st->hash_cx, st->gcx,
											 st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, hash, fold, NULL, &st->streamed))
					: NULL;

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
					sift_two_fold_unmatched(st, fold, hash);
			}
		}
	}
	PG_FINALLY();
	{
		if (active_grp != NULL && active_grp != st->group)
			sift_agg_group_free(active_grp);
		if (hash != NULL)
			sift_two_hash_close(hash);
		if (opened_arm >= 0)
			arm_star_close(ists[opened_arm]);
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
	st->arm_groups = MemoryContextAlloc(st->gcx, list_length(st->arms) * sizeof(*st->arm_groups));
	st->preagg_grans = 0;
	st->stored_preagg_arms = 0;
	st->disjoint_folds = 0;
	st->cells = 0;
	st->n_arm_groups = 0;
	st->arm_group_at = 0;
	if (!two_run_preagg(st, estate, &fold))
	{
		fold = st->ndims <= 1 && st->post == NULL && (st->ndims == 0 || st->dim_kind[0] != TWO_DIM_LEFT)
			? sift_two_stream(st->spec, st->inputs, st->arms, st->arm_id_attnos, st->ndims ? linitial(st->dims) : NIL,
							  st->ndims ? linitial(st->css.custom_ps) : NULL, st->fold_cx, st->hash_cx, st->gcx,
							  st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, NULL, &st->streamed) : NULL;
		if (fold == NULL)
		{
			fold = two_open_fold(st);
			sift_two_fold_arms(st, fold);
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
	while (st->arm_group_at < st->n_arm_groups)
	{
		if (sift_agg_group_next(st->arm_groups[st->arm_group_at], slot->tts_values, slot->tts_isnull))
			return ExecStoreVirtualTuple(slot);
		st->arm_group_at++;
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
	for (int i = 0; i < st->n_arm_groups; i++)
		if (st->arm_groups[i] != NULL)
			sift_agg_group_free(st->arm_groups[i]);
	st->n_arm_groups = 0;
	st->arm_group_at = 0;
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	st->gcx = NULL;
	st->group = NULL;
	st->cells = 0;
	st->preagg_grans = 0;
	st->stored_preagg_arms = 0;
	st->scope_served = false;
	st->scope_dirty = false;
	st->streamed = 0;
	st->stream_parallel_batches = 0;
	st->inner_peak_bytes = 0;
	st->inner_budget_bytes = 0;
	st->inner_spill_count = 0;
	st->inner_spill_bytes = 0;
	st->inner_spill_parts = 0;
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
	sift_two_explain_routes(st, es);
	if (es->analyze)
	{
		if (st->scope_served)
		{
			ExplainPropertyText("Scope Source", "Stored summary", es);
			ExplainPropertyText("Summary Coverage", st->scope_dirty ? "Corrected with changes" : "Current", es);
		}
		ExplainPropertyUInteger("Intermediate Groups", NULL, st->cells, es);
		sift_two_stream_explain(st->streamed, st->stream_parallel_batches, es);
		if (st->disjoint_folds > 0)
			ExplainPropertyInteger("Disjoint Arms", NULL, st->disjoint_folds, es);
		if (st->preagg_grans > 0)
			ExplainPropertyUInteger("Pre-Aggregated Granules", NULL, st->preagg_grans, es);
		if (st->stored_preagg_arms > 0)
			ExplainPropertyInteger("Stored Preaggregate Arms", NULL, st->stored_preagg_arms, es);
		sift_two_explain_arms(st, es);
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
