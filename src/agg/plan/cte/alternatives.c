/*
 * agg/plan/cte/alternatives.c - the trial plans of a statement and the alternatives priced against its plain plan: the CTEs inlined, the dimensions inlined, a lateral
 * CTE shared, and the union bucketed
 */
#include "postgres.h"

#include "agg/plan/cte/int.h"

static bool is_agg_scan_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p); }
static bool is_agg_family_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p); }
static bool is_par_append_node(const Plan *p, const void *arg) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static bool has_parallel_append_stmt(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_par_append_node, NULL); }
bool cte_runs_agg_scan(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_agg_scan_node, NULL); }
static bool runs_agg_family(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_agg_family_node, NULL); }

static void
trial_refresh(CteTrial *t, PlannedStmt *stmt)
{
	t->stmt = stmt;
	t->has_agg = stmt != NULL && cte_runs_agg_scan(stmt);
	t->has_family = stmt != NULL && runs_agg_family(stmt);
	t->has_scope = stmt != NULL && sift_agg_scope_planned(stmt);
	t->has_par_append = stmt != NULL && has_parallel_append_stmt(stmt);
}

static void
trial_reset_arms(CteTrial *t, double scan_cost, double normal_cost)
{
	sift_agg_arms_restore(t->saved, NULL, 0, scan_cost, normal_cost);
	t->saved = sift_agg_arms_save();
}

static void
trial_discard(CteTrial *t, const char *cost_arm, unsigned propagate_mask, double normal_cost)
{
	if (t->saved != NULL)
	{
		sift_agg_arms_restore(t->saved, cost_arm, propagate_mask,
							  t->stmt != NULL ? t->stmt->planTree->total_cost : 0, normal_cost);
		t->saved = NULL;
	}
	if (t->cx != NULL)
		MemoryContextDelete(t->cx);
	t->cx = NULL;
	t->stmt = NULL;
}

PlannedStmt *cte_plan_query(SIFT_PLANNER_PARAMS)
{ return cte_prev_planner_hook ? cte_prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse)); }

/*
 * The plan a priced rewrite has to beat: the statement with its scope-key CTEs inline when that plan runs the aggregate scan (they plan no worse), else the statement
 */
static PlannedStmt *
plan_scope_keys_inline(SIFT_PLANNER_PARAMS, CteWalk *w)
{
	Query	   *keys;
	PlannedStmt *stmt;
	CteWalk		kw = {.memo = w->memo};
	void	   *saved;

	if (w->scope_keys == 0)
		return cte_plan_query(SIFT_PLANNER_ARGS(parse));
	keys = copyObject(parse);
	cte_inline_ctes(keys, &kw, true, false);
	saved = sift_agg_arms_save();
	stmt = cte_plan_query(SIFT_PLANNER_ARGS(keys));
	if (cte_runs_agg_scan(stmt))
		return stmt;
	sift_agg_arms_restore(saved, NULL, 0, stmt->planTree->total_cost, 0);
	return cte_plan_query(SIFT_PLANNER_ARGS(parse));
}

static void
plan_with_fences(SIFT_PLANNER_PARAMS, Query *alt_orig, const List *fences, CteWalk *w,
				 CteRewrites *rewrites, CteTrial *trial, MemoryContext caller, double plain_cost, bool save_arms)
{
	const int	n = list_length(fences);
	Bitmapset  *hits;
	PlannedStmt *rewritten;

	if (save_arms)
		trial->saved = sift_agg_arms_save();
	MemoryContextSwitchTo(trial->cx);
	if (w->full_join_order_needed)
		sift_cte_tag_join_inputs(parse, w->join_origins);
	sift_cte_move_readers(parse);
	rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));

	for (int pass = 0; pass < 2 && fences != NIL && (hits = sift_cte_hit_deferred_fences(rewritten, n)) != NULL; pass++)
	{
		const bool	partial = pass == 0 && bms_num_members(hits) < n;
		Query	   *plan_q = alt_orig;

		if (trial->saved != NULL)
			trial_reset_arms(trial, rewritten->planTree->total_cost, plain_cost);
		sift_cte_wrap_deferred_fences(fences, hits);
		if (partial)
		{
			sift_cte_tag_deferred_fences(fences, hits);
			plan_q = copyObject(alt_orig);
			sift_cte_restore_deferred_fences(fences);
		}
		bms_free(hits);
		*rewrites = sift_cte_rewrite(plan_q, w->found, w->scope_keys, w->union_collapsed);
		if (w->full_join_order_needed)
			sift_cte_tag_join_inputs(plan_q, w->join_origins);
		sift_cte_move_readers(plan_q);
		rewritten = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(plan_q));
		if (!partial)
			break;
	}
	MemoryContextSwitchTo(caller);
	trial_refresh(trial, rewritten);
}

static void
trial_plan_base(SIFT_PLANNER_PARAMS, CteTrial *trial, MemoryContext caller)
{
	trial->saved = sift_agg_arms_save();
	MemoryContextSwitchTo(trial->cx);
	trial_refresh(trial, sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse)));
	MemoryContextSwitchTo(caller);
}

static Query *
prepare_fences(Query *alt, CteWalk *w, List **fences)
{
	*fences = sift_cte_collect_deferred_fences(alt, w->deferred_fence_rtes);
	list_free(w->deferred_fence_rtes);
	w->deferred_fence_rtes = NIL;
	if (*fences == NIL)
		return alt;
	sift_cte_tag_deferred_fences(*fences, NULL);
	Query *copy = copyObject(alt);
	sift_cte_restore_deferred_fences(*fences);
	return copy;
}

bool sift_planning_without_sift_agg = false;

static PlannedStmt *
plan_postgres(SIFT_PLANNER_PARAMS)
{
	PlannedStmt *stmt;

	sift_cte_move_readers(parse);
	sift_planning_without_sift_agg = true;
	PG_TRY();
	{ stmt = cte_plan_query(SIFT_PLANNER_ARGS(parse)); }
	PG_FINALLY();
	{ sift_planning_without_sift_agg = false; }
	PG_END_TRY();
	return stmt;
}

static PlannedStmt *
plan_in_cx(SIFT_PLANNER_PARAMS, MemoryContext caller, const char *name, bool postgres_only, MemoryContext *cx_out)
{
	*cx_out = sift_mem_allocset_create(caller, name);
	MemoryContextSwitchTo(*cx_out);
	Query	   *q = copyObject(parse);
	PlannedStmt *stmt = postgres_only ? plan_postgres(SIFT_PLANNER_ARGS(q)) : cte_plan_query(SIFT_PLANNER_ARGS(q));

	MemoryContextSwitchTo(caller);
	return stmt;
}

static bool bounded_union(const CteWalk *w) { return w->union_exact_bounded && w->union_raising_rels == NIL; }

static bool
alternative_order_ok(const CteWalk *w, const PlannedStmt *plain, const CteTrial *trial)
{
	return (!w->serial_append_needed || !trial->has_par_append) &&
		(!w->full_join_order_needed || (w->hoisted == 0 &&
			(bounded_union(w) || sift_cte_same_join_order(plain, trial->stmt, w->join_origins))));
}

static bool
cte_alt_agg_ok(const CteWalk *w, const CteRewrites *rewrites, const CteTrial *plain, const CteTrial *trial)
{
	return (trial->has_agg && sift_agg_union_scans_safe(trial->stmt, w->union_raising_rels, false)) ||
		(!w->union_collapsed && rewrites->left_partials && trial->has_family && !plain->has_family);
}

PlannedStmt *
cte_plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext caller, MemoryContext *plain_cx,
				  CteWalk *w, Query *postgres, bool scope_inline, bool isolate)
{
	PlannedStmt *plain;

	if (isolate)
	{
		*plain_cx = sift_mem_allocset_create(caller, "sift plain plan");
		MemoryContextSwitchTo(*plain_cx);
	}
	if (postgres != NULL)
	{
		postgres = copyObject(postgres);
		sift_cte_tag_join_inputs(postgres, w->join_origins);
		plain = plan_postgres(SIFT_PLANNER_ARGS(postgres));
	}
	else if (scope_inline)
		plain = plan_scope_keys_inline(SIFT_PLANNER_ARGS(isolate ? copyObject(parse) : parse), w);
	else
		plain = cte_plan_query(SIFT_PLANNER_ARGS(isolate ? copyObject(parse) : parse));
	if (isolate)
		MemoryContextSwitchTo(caller);
	return plain;
}

Query *
cte_prepare_cte_variant(const Query *parse, MemoryContext caller, const char *cx_name,
						bool has_cte, bool mark_dimensions, CteWalk *w, MemoryContext *cx_out)
{
	Query	   *q;

	*cx_out = sift_mem_allocset_create(caller, cx_name);
	MemoryContextSwitchTo(*cx_out);
	q = copyObject(unconstify(Query *, parse));
	if (has_cte)
	{
		w->keep_materialized = sift_cte_prepare_filters(q, true);
		w->union_collapsed = sift_agg_union_cte_collapse(q, &w->union_raising_rels, &w->union_exact_bounded);
		cte_inline_ctes(q, w, false, mark_dimensions);
	}
	return q;
}

static bool adaptive_route_ok(const CteWalk *w, const List *fences)
{ return w->union_collapsed && fences == NIL && !w->full_join_order_needed && w->union_raising_rels == NIL && !sift_agg_force; }

/* The adaptive key route plans its own copy of the statement with the CTEs inlined again, in a context dropped once it has chosen. */
static PlannedStmt *
plan_adaptive_alternative(SIFT_PLANNER_PARAMS, CteWalk *w, bool mark_dimensions, MemoryContext cx, MemoryContext caller,
						  const PlannedStmt *plain, const PlannedStmt *rewritten)
{
	CteWalk		aw = {.memo = w->memo};
	MemoryContext acx = NULL;
	Query	   *alt_snap = cte_prepare_cte_variant(parse, caller, "sift adaptive alt snap", true, mark_dimensions, &aw, &acx);
	PlannedStmt *routed;

	sift_cte_rewrite(alt_snap, aw.found, aw.scope_keys, aw.union_collapsed);
	MemoryContextSwitchTo(caller);
	routed = sift_agg_try_adaptive_key_plan(SIFT_PLANNER_ARGS(parse), alt_snap, cx, caller, plain, rewritten, cte_runs_agg_scan);
	MemoryContextDelete(acx);
	return routed;
}

PlannedStmt *
cte_plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *alt_orig, CteWalk *w, MemoryContext caller, MemoryContext cx,
						 PlannedStmt **plain_out,
						 MemoryContext *plain_cx, MemoryContext *best_cx, Query *postgres)
{
	List	   *fences;
	Query	   *alt = prepare_fences(alt_orig, w, &fences);
	PlannedStmt *plain = *plain_out;
	CteTrial	trial = {.cx = cx}, plain_trial = {0};
	CteRewrites rewrites = sift_cte_rewrite(alt, w->found, w->scope_keys, w->union_collapsed);
	const bool changed = (rewrites.rows || rewrites.priced) && !equal(alt, parse);
	const bool forced = sift_agg_force && (!w->union_collapsed || bounded_union(w));

	if (postgres == NULL && !rewrites.priced && rewrites.rows && changed)
	{
		plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, w, &rewrites, &trial, caller, 0, true);
		if (trial.has_agg)
			return (*best_cx = trial.cx), trial.stmt;
		trial_discard(&trial, NULL, 0, 0);
		*best_cx = NULL;
		if (plain == NULL)
			*plain_out = plain = cte_plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, NULL, false, false);
		return plain;
	}
	MemoryContextSwitchTo(caller);
	if (!rewrites.priced || !changed)
	{
		trial_discard(&trial, NULL, 0, 0);
		*best_cx = NULL;
		if (plain == NULL)
			*plain_out = plain = cte_plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, postgres, postgres == NULL, false);
		return plain;
	}
	if (plain == NULL)
		*plain_out = plain = cte_plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, postgres, postgres == NULL, true);
	trial_refresh(&plain_trial, plain);
	if (!sift_agg_union_scans_safe(plain, w->union_raising_rels, true) ||
		(rewrites.scoped && !rewrites.keyed && w->found == 0 && plain_trial.has_scope))
	{
		trial_discard(&trial, NULL, 0, 0);
		return (*best_cx = NULL), plain;
	}
	Query	   *alt_retry = w->full_join_order_needed && w->hoisted == 0 && enable_hashjoin ? copyObject(alt) : NULL;

	plan_with_fences(SIFT_PLANNER_ARGS(alt), alt_orig, fences, w, &rewrites, &trial, caller, plain->planTree->total_cost, true);
	bool		agg_ok = cte_alt_agg_ok(w, &rewrites, &plain_trial, &trial);
	bool		order_ok = alternative_order_ok(w, plain, &trial);

	if (agg_ok && !order_ok && alt_retry != NULL &&
		sift_cte_swapped_join_order(plain, trial.stmt, w->join_origins))
	{
		const bool	save_hj = enable_hashjoin;

		trial_reset_arms(&trial, trial.stmt->planTree->total_cost, plain->planTree->total_cost);
		enable_hashjoin = false;
		PG_TRY();
		{ plan_with_fences(SIFT_PLANNER_ARGS(alt_retry), alt_orig, fences, w, &rewrites, &trial, caller, plain->planTree->total_cost, false); }
		PG_FINALLY();
		{ enable_hashjoin = save_hj; }
		PG_END_TRY();
		agg_ok = cte_alt_agg_ok(w, &rewrites, &plain_trial, &trial);
		order_ok = alternative_order_ok(w, plain, &trial);
	}
	double		plain_cost = plain->planTree->total_cost;

	if (order_ok &&
		(agg_ok ? (!rewrites.scoped || trial.has_scope) &&
		 (forced || (!w->union_collapsed && !rewrites.priced) ||
		  sift_agg_plan_no_costlier_plain(trial.stmt, plain, (w->union_collapsed || w->materialized_agg) ? 1.0 : CTE_COST_FUZZ, &plain_cost)) :
		 !w->union_collapsed && rewrites.keyed && !sift_agg_force &&
		 !sift_agg_plan_no_costlier(plain->planTree, trial.stmt->planTree, CTE_COST_FUZZ)))
		return (*best_cx = trial.cx), trial.stmt;
	if (order_ok && adaptive_route_ok(w, fences) && (!rewrites.scoped || trial.has_scope))
	{
		PlannedStmt *routed = plan_adaptive_alternative(SIFT_PLANNER_ARGS(parse), w, false, trial.cx, caller, plain, trial.stmt);

		if (routed != NULL)
			return (*best_cx = trial.cx), routed;
	}
	const char *cost_arm = order_ok ? (trial.has_scope && !plain_trial.has_scope ? "scope" :
		 agg_ok && !plain_trial.has_agg && (!rewrites.scoped || trial.has_scope) ? SIFT_AGG_ARM_SINGLE : NULL) : NULL;
	const unsigned prop = order_ok ? ((!plain_trial.has_agg ? CTE_PROPAGATE_SINGLE : 0U) |
		 (!plain_trial.has_scope ? CTE_PROPAGATE_SCOPE : 0U)) : 0U;

	trial_discard(&trial, cost_arm, prop, plain_cost);
	return (*best_cx = NULL), plain;
}

PlannedStmt *
cte_plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *orig_parse, CteWalk *w, MemoryContext cx,
							   PlannedStmt *plain, PlannedStmt **plain_out, MemoryContext *plain_cx)
{
	CteTrial	trial = {.cx = cx}, plain_trial = {0};
	MemoryContext pcx = NULL;
	List	   *fences;
	Query	   *alt;
	PlannedStmt *result;
	CteRewrites rewrites;
	bool		own_plain = false;
	MemoryContext caller = MemoryContextSwitchTo(trial.cx);

	alt = prepare_fences(parse, w, &fences);
	rewrites = sift_cte_rewrite(alt, w->found, w->scope_keys, w->union_collapsed);
	MemoryContextSwitchTo(caller);

	const bool	probe_once = plain == NULL && sift_cte_probe_once_begin();

	plan_with_fences(SIFT_PLANNER_ARGS(alt), parse, fences, w, &rewrites,
					 &trial, caller, plain != NULL ? plain->planTree->total_cost : 0, true);
	if (plain == NULL)
	{
		if (plain_out != NULL && *plain_out != NULL)
		{
			plain = *plain_out;
			own_plain = true;
		}
		else if (alternative_order_ok(w, NULL, &trial) &&
				 sift_agg_union_scans_safe(trial.stmt, w->union_raising_rels, false) &&
				 trial.has_agg && !sift_cte_fact_has_competing_index(trial.stmt, orig_parse))
		{
			if (probe_once)
				sift_cte_probe_once_end(false);
			return trial.stmt;
		}
		else
		{
			plain = plan_in_cx(SIFT_PLANNER_ARGS(unconstify(Query *, orig_parse)), caller, "sift plain plan", true, &pcx);
			own_plain = true;
			if (plain_out != NULL && plain_cx != NULL)
			{
				*plain_out = plain;
				*plain_cx = pcx;
				pcx = NULL;
			}
		}
	}
	if (probe_once)
		sift_cte_probe_once_end(false);
	trial_refresh(&plain_trial, plain);
	const bool	new_scope = trial.has_scope && !plain_trial.has_scope;
	const bool	cheaper_union = w->scope_dimensions && !w->plain_dimension && !sift_agg_force &&
		!sift_agg_plan_no_costlier(plain->planTree, trial.stmt->planTree, CTE_COST_FUZZ);
	const bool	safe = alternative_order_ok(w, plain, &trial) &&
		sift_agg_union_scans_safe(plain, w->union_raising_rels, true) &&
		sift_agg_union_scans_safe(trial.stmt, w->union_raising_rels, false);

	double		plain_cost = plain->planTree->total_cost;

	if (safe &&
		(new_scope || ((w->union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg)) &&
		sift_agg_plan_no_costlier_plain(trial.stmt, plain, w->union_collapsed ? 1.0 : CTE_COST_FUZZ, &plain_cost))
		result = trial.stmt;
	else if (safe && adaptive_route_ok(w, fences) &&
			 (result = plan_adaptive_alternative(SIFT_PLANNER_ARGS(unconstify(Query *, orig_parse)), w, sift_agg_scope,
												 trial.cx, caller, plain, trial.stmt)) != NULL)
		;
	else
	{
		trial_discard(&trial, NULL, 0, plain_cost);
		result = own_plain ? NULL : plain;
	}
	if (pcx != NULL)
		MemoryContextDelete(pcx);
	return result;
}

PlannedStmt *
cte_plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lat, MemoryContext lcx, ScanMemo *memo,
								   const SiftJoinOrigins *join_origins, MemoryContext caller,
								   PlannedStmt *best, MemoryContext best_cx, const PlannedStmt *plain)
{
	CteWalk		lw = {.memo = memo, .share_lateral = true, .join_origins = join_origins};
	CteTrial	trial = {.cx = lcx};
	Query	   *alt, *plain_q;
	List	   *fences;
	CteRewrites rewrites;
	double		cs, cb, extra;
	int			ds, db;
	bool		order_ok;

	MemoryContextSwitchTo(trial.cx);
	plain_q = plain == NULL && join_origins != NULL ? copyObject(lat) : NULL;
	lw.keep_materialized = sift_cte_prepare_filters(lat, true);
	cte_inline_ctes(lat, &lw, false, false);
	if (!lw.materialized_lateral)
	{
		MemoryContextSwitchTo(caller);
		trial_discard(&trial, NULL, 0, 0);
		return best;
	}
	alt = prepare_fences(lat, &lw, &fences);
	rewrites = sift_cte_rewrite(alt, lw.found, lw.scope_keys, false);
	plan_with_fences(SIFT_PLANNER_ARGS(alt), lat, fences, &lw, &rewrites,
					 &trial, caller, best->planTree->total_cost, true);
	if (lw.full_join_order_needed && plain == NULL)
	{
		MemoryContextSwitchTo(trial.cx);
		sift_cte_tag_join_inputs(plain_q, join_origins);
		plain = plan_postgres(SIFT_PLANNER_ARGS(plain_q));
		MemoryContextSwitchTo(caller);
	}
	extra = sift_cte_tuplestore_cost(trial.stmt, lw.shared_lateral_names);
	order_ok = alternative_order_ok(&lw, plain, &trial);
	ds = sift_plan_disabled(trial.stmt->planTree, &cs);
	db = sift_plan_disabled(best->planTree, &cb);
	if (order_ok && (ds != db ? ds < db : (cs + extra) * CTE_COST_FUZZ < cb))
	{
		if (best_cx != NULL)
			MemoryContextDelete(best_cx);
		return trial.stmt;
	}
	trial_discard(&trial, NULL, 0, best->planTree->total_cost);
	return best;
}

PlannedStmt *
cte_plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext caller)
{
	CteTrial	trial = {.cx = sift_mem_allocset_create(caller, "sift union buckets plan")};
	MemoryContext pcx;
	Query	   *alt;
	PlannedStmt *plain;
	int			max_arms = 0;

	MemoryContextSwitchTo(trial.cx);
	alt = copyObject(parse);
	if (!sift_agg_union_buckets_rewrite(alt, &max_arms))
	{
		MemoryContextSwitchTo(caller);
		trial_discard(&trial, NULL, 0, 0);
		return NULL;
	}
	if (max_arms < 4)
	{
		plain = plan_in_cx(SIFT_PLANNER_ARGS(parse), caller, "sift union buckets base", false, &pcx);
		trial_plan_base(SIFT_PLANNER_ARGS(alt), &trial, caller);
		double		plain_cost = plain->planTree->total_cost;

		if (trial.has_agg &&
			(sift_agg_force || sift_agg_plan_no_costlier_plain(trial.stmt, plain, 1.0, &plain_cost)))
		{
			MemoryContextDelete(pcx);
			return trial.stmt;
		}
		trial_discard(&trial, NULL, 0, plain_cost);
		return plain;
	}
	trial_plan_base(SIFT_PLANNER_ARGS(alt), &trial, caller);
	if (!trial.has_agg)
	{
		trial_discard(&trial, NULL, 0, 0);
		return NULL;
	}
	if (sift_agg_force)
		return trial.stmt;
	plain = plan_in_cx(SIFT_PLANNER_ARGS(parse), caller, "sift union buckets base", true, &pcx);
	{
		double		plain_cost = plain->planTree->total_cost;

		if (sift_agg_plan_no_costlier_plain(trial.stmt, plain, 1.0, &plain_cost))
		{
			MemoryContextDelete(pcx);
			return trial.stmt;
		}
		trial_discard(&trial, NULL, 0, plain_cost);
	}
	MemoryContextDelete(pcx);
	return NULL;
}
