/*
 * agg/plan/cte.c - a CTE that several readers share, or that the statement writes MATERIALIZED, planned inline when that puts the readers in the aggregate scan: PostgreSQL keeps such a
 * CTE as one shared copy (a CTE Scan), which no scan of the index reads. The statement is planned both ways and the inline plan stays when it runs the scan and costs less. An IN
 * sub-select of the inlined body that aggregates and reads nothing of the query around it would run once per copy: it becomes a MATERIALIZED CTE of the same WITH, computed once;
 * one that restates the condition the CTE it reads keeps its rows by drops it (agg/plan/lineage.h).
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/planner.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rls.h"

#include "core/dispatch.h"
#include "core/steps.h"
#include "agg/agg.h"
#include "agg/cost/card.h"
#include "agg/hybrid/hybrid.h"
#include "agg/plan_id.h"
#include "agg/plan/adaptive_keys.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_join_order.h"
#include "agg/plan/cte_policy.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_rewrite.h"
#include "agg/plan/cte_scan.h"
#include "agg/plan/cte_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/union_buckets.h"
#include "agg/plan/union_collapse.h"
#include "agg/join/batch_agg.h"
#include "agg/order/order.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/sql/sql.h"

static planner_hook_type prev_planner_hook;

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): its planner takes plans this close as costing the same */
#define CTE_COST_FUZZ	1.01
#define CTE_PROPAGATE_SINGLE	1U
#define CTE_PROPAGATE_SCOPE		2U

static void mark_cte(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w);

/* Replacing at least one shared body with N readers adds at most N - 1 copies of each inline inside it. */
static int
cte_copy_cap(const CteRead *read)
{
	const int	cap = read->copies > 1 ? CTE_MAX_NESTED_COPIES : CTE_MAX_COPIES;
	int			max_copies = Max(cap / read->copies, 1);

	foreach_ptr(const CteCopies, entry, read->body_copies)
		max_copies = Min(max_copies, 1 + (CTE_MAX_COPIES - entry->read->expanded_copies) / entry->copies);
	return max_copies;
}

static void
charge_cte_copies(CteRead *read, int copies)
{
	read->expanded_copies = copies;
	if (copies <= 1)
		return;
	foreach_ptr(const CteCopies, entry, read->body_copies)
		entry->read->expanded_copies += (copies - 1) * entry->copies;
}

static bool
plain_agg_cte_body(const Query *body)
{
	return body->commandType == CMD_SELECT && body->rowMarks == NIL && body->setOperations == NULL &&
		(body->hasAggs || body->groupClause != NIL || body->groupingSets != NIL);
}

static bool
share_not_materialized_agg_cte(const CommonTableExpr *cte, const CteRead *read)
{
	const Query *body = castNode(Query, cte->ctequery);

	return !cte->cterecursive && cte->ctematerialized == CTEMaterializeNever &&
		cte->cterefcount > 1 && plain_agg_cte_body(body) &&
		(read->scannable || read->mat_agg_producer) &&
		!read->raises && !read->raises_below &&
		!contain_volatile_functions((Node *) body);
}

/*
 * a CTE that PostgreSQL keeps as a shared copy, over a table an aggregate scan reads, that locks no row and whose inline plan raises what the copy raises (agg/plan/cte_read.h);
 * inlined with the shared CTEs below it, its readers make at most CTE_MAX_COPIES copies of a body (c1 read twice, by c2 read twice, by c3 read twice, inline; a fourth level does not). PostgreSQL itself refuses to inline the volatile, writing and self-referencing ones.
 * The readers of a CTE below that may raise are proven with this one kept as a copy that computes all of them: one over such a CTE stays a copy
 */
static bool
shared_cte(const CommonTableExpr *cte, const Query *owner, const CteRead *read, CteWalk *w,
		   int *copies_out, List **mat_barriers_out, List **fence_rtes_out, List **deferred_fence_rtes_out)
{
	const Query *body = castNode(Query, cte->ctequery);
	List	   *eval_safe = NIL;
	bool		force_where_raises = false;
	bool		ok,
				need_serial = false;

	if (cte->cterecursive || cte->ctematerialized == CTEMaterializeNever || (cte->cterefcount <= 1 && cte->ctematerialized != CTEMaterializeAlways) ||
		(cte->cterefcount > 1 && plain_agg_cte_body(body)) ||
		body->commandType != CMD_SELECT || body->rowMarks != NIL ||
		sift_cte_needs_materialization(body, read->deps, cte->cterefcount > 1) ||
		!(read->scannable || read->mat_agg_producer))
		return false;
	const int	max_copies = cte_copy_cap(read);

	if (cte->cterefcount > max_copies)
		return false;
	MemoryContext old_cx = sift_cte_enter_proof_cx(w);

	if ((sift_agg_scope && sift_cte_dimension_candidate(cte, w->top)) ||
		!sift_cte_prepare_safe_queries(w->top, owner, body, read->deps, read->raises_below, w->safe_queries, &eval_safe, &force_where_raises))
	{
		MemoryContextSwitchTo(old_cx);
		return false;
	}
	const bool	union_body = w->union_collapsed || (body->setOperations != NULL && sift_cte_union_all(body->setOperations));
	const SiftCteReaders proof = union_body ? SIFT_CTE_READERS_UNION : SIFT_CTE_READERS_TAKE_OR_EVALUATE;

	ok = sift_cte_readers_raise_alike(w->top, owner, cte, w->folded_cache, proof, max_copies, copies_out, eval_safe, force_where_raises,
									  &need_serial,
									  w->join_origins != NULL ? &w->full_join_order_needed : NULL,
									  mat_barriers_out, fence_rtes_out, deferred_fence_rtes_out);
	MemoryContextSwitchTo(old_cx);
	if (ok)
		w->serial_append_needed |= need_serial;
	list_free(eval_safe);
	return ok;
}
/* Each body is visited after earlier siblings and its own nested WITH dependencies. */
static void
mark_cte(Query *q, CommonTableExpr *cte, CteRead *read, CteWalk *w)
{
	Query	   *body = castNode(Query, cte->ctequery);
	int			copies;
	List	   *barriers = NIL,
			   *fence = NIL,
			   *deferred = NIL;

	if (list_member_ptr(w->keep_materialized, cte))
		return;
	if (sift_cte_keep_shared_non_scope_dim(cte, read, w))
	{
		cte->ctematerialized = CTEMaterializeAlways;
		read->inlined = false;
		return;
	}

	const bool	shared = !w->scope_only && shared_cte(cte, q, read, w, &copies, &barriers, &fence, &deferred);
	bool		scope_key = false;

	if (!shared && !read->scannable)
	{
		MemoryContext old_cx = sift_cte_enter_proof_cx(w);

		scope_key = sift_cte_scope_key(cte, q, w->top, w->safe_queries, w->folded_cache);
		MemoryContextSwitchTo(old_cx);
	}
	const bool	materialize = !w->scope_only && !shared && !scope_key && share_not_materialized_agg_cte(cte, read);
	const bool	check_lateral = !w->scope_only && !shared && !scope_key && !materialize &&
		(w->share_lateral || !w->lateral_share_eligible);
	bool		lateral_eligible = false;

	if (check_lateral)
	{
		MemoryContext old_cx = sift_cte_enter_proof_cx(w);

		lateral_eligible = sift_cte_lateral_share_eligible(cte, q, w->top, read);
		MemoryContextSwitchTo(old_cx);
	}
	const bool	mat_lateral = w->share_lateral && lateral_eligible;

	if (lateral_eligible)
		w->lateral_share_eligible = true;

	if (shared || scope_key)
	{
		w->found++;
		w->scope_keys += scope_key;
		cte->ctematerialized = CTEMaterializeNever;
		if (shared)
		{
			w->safe_queries = lappend(w->safe_queries, body);
			w->keep_materialized = list_concat_unique_ptr(w->keep_materialized, barriers);
			w->fence_rtes = list_concat_unique_ptr(w->fence_rtes, fence);
			w->deferred_fence_rtes = list_concat_unique_ptr(w->deferred_fence_rtes, deferred);
			w->hoist_reads = lappend(w->hoist_reads, read);
		}
	}
	else if (materialize)
	{
		w->found++;
		w->materialized_agg = true;
		cte->ctematerialized = CTEMaterializeAlways;
	}
	else if (mat_lateral)
	{
		w->found++;
		w->materialized_lateral = true;
		w->shared_lateral_names = lappend(w->shared_lateral_names, cte->ctename);
		cte->ctematerialized = CTEMaterializeAlways;
	}
	else if (sift_explain_refusals && !w->scope_only && read->scannable && !sift_cte_inlined(cte) &&
			 cte->cterefcount > 1 && !body->hasAggs && body->groupClause == NIL &&
			 body->groupingSets == NIL && body->havingQual == NULL)
		sift_agg_refuse(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, "multi-referenced CTE could not be inlined safely for aggregate pushdown", 0, -1);
	read->inlined = sift_cte_inlined(cte);
	if (shared && read->inlined)
		charge_cte_copies(read, copies);
	list_free(barriers);
	list_free(fence);
	list_free(deferred);
}

static bool
mark_scope_dimensions(Query *q, CteWalk *w, bool mark)
{
	bool		found = false;

	SIFT_LINEAR_WALK(cte_w, list_length(q->cteList));
	foreach_node(CommonTableExpr, cte, q->cteList)
	{
		const CteKey key = {q, cte};
		const CteRead *read = hash_search(w->memo->ctes, &key, HASH_FIND, NULL);

		SIFT_WALK_STEP(cte_w);

		if (read == NULL || list_member_ptr(w->keep_materialized, cte))
			continue;
		MemoryContext old_cx = sift_cte_enter_proof_cx(w);
		const CteDimension kind = sift_cte_quiet_dimension(cte, w->top, q, w->safe_queries, w->folded_cache);

		MemoryContextSwitchTo(old_cx);

		if (kind == CTE_DIMENSION_NONE)
			continue;
		if (!mark)
			return true;
		w->plain_dimension |= kind == CTE_DIMENSION_PLAIN;
		cte->ctematerialized = CTEMaterializeNever;
		w->found++;
		found = true;
	}
	return found;
}

static void
clear_cte_memo(ScanMemo *memo)
{
	HASH_SEQ_STATUS seq;
	CteRead    *read;

	if (memo->ctes == NULL)
		return;
	hash_seq_init(&seq, memo->ctes);
	while ((read = hash_seq_search(&seq)) != NULL)
		if (read->body_copy_index != NULL)
		{
			list_free(read->body_copies);
			hash_destroy(read->body_copy_index);
		}
	hash_destroy(memo->ctes);
	hash_destroy(memo->names);
	memo->ctes = memo->names = NULL;
}

/* mark the CTEs of every WITH of q that its plan inlines (scope_only: the scope-key ones alone) */
static void
inline_ctes(Query *q, CteWalk *w, bool scope_only, bool mark_dimensions)
{
	ScanWalk	scan = {.memo = w->memo, .rewrite = w, .mark_cte = mark_cte};

	w->top = q;
	w->scope_only = scope_only;
	w->proof_cx = NULL;
	w->folded_cache = NULL;
	/* Collapsing an arm can copy a nested filter CTE. */
	if (w->union_collapsed && w->keep_materialized != NIL)
	{
		list_free(w->keep_materialized);
		w->keep_materialized = sift_cte_prepare_filters(q, false);
	}
	sift_cte_reads_scannable_walker((Node *) q, &scan);
	/* Shared reader decisions determine which scans and copies the dimension will reach. */
	if (!scope_only && sift_agg_scope)
		foreach_ptr(Query, with, w->memo->with_queries)
			if (mark_scope_dimensions(with, w, mark_dimensions))
			{
				w->scope_dimensions = true;
				if (!mark_dimensions)
					break;
			}
	if (w->proof_cx != NULL)
	{
		MemoryContextDelete(w->proof_cx);
		w->proof_cx = NULL;
		w->folded_cache = NULL;
	}
	list_free(w->memo->with_queries);
	w->memo->with_queries = NIL;
	list_free(w->keep_materialized);
	w->keep_materialized = NIL;
	if (!scope_only)
	{
		/* Prove readers with each filter still in the body whose evaluation it controls. */
		foreach_ptr(CteRead, read, w->hoist_reads)
			sift_cte_hoist_in_body_and_deps(q, unconstify(Query *, read->key.owner), read->key.cte, read->deps, &w->hoisted);
		list_free(w->hoist_reads);
		w->hoist_reads = NIL;
		foreach_ptr(RangeTblEntry, rte, w->fence_rtes)
			sift_cte_wrap_rte_offset_zero(rte);
		list_free(w->fence_rtes);
		w->fence_rtes = NIL;
	}
	clear_cte_memo(w->memo);
}

static bool is_agg_scan_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_scan_excl_join_filter((const CustomScan *) p); }
static bool is_agg_family_node(const Plan *p, const void *arg) { return IsA(p, CustomScan) && sift_is_agg_family_scan((const CustomScan *) p); }
static bool is_par_append_node(const Plan *p, const void *arg) { return (IsA(p, Append) || IsA(p, MergeAppend)) && p->parallel_aware; }

static bool has_parallel_append_stmt(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_par_append_node, NULL); }
static bool runs_agg_scan(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_agg_scan_node, NULL); }
static bool runs_agg_family(const PlannedStmt *stmt) { return sift_agg_stmt_has_node(stmt, is_agg_family_node, NULL); }

typedef struct CteTrial
{
	PlannedStmt *stmt;
	MemoryContext cx;
	void	   *saved;
	bool		has_agg, has_family, has_scope, has_par_append;
} CteTrial;

static void
trial_refresh(CteTrial *t, PlannedStmt *stmt)
{
	t->stmt = stmt;
	t->has_agg = stmt != NULL && runs_agg_scan(stmt);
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

static PlannedStmt *plan_query(SIFT_PLANNER_PARAMS)
{ return prev_planner_hook ? prev_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse)); }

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
		return plan_query(SIFT_PLANNER_ARGS(parse));
	keys = copyObject(parse);
	inline_ctes(keys, &kw, true, false);
	saved = sift_agg_arms_save();
	stmt = plan_query(SIFT_PLANNER_ARGS(keys));
	if (runs_agg_scan(stmt))
		return stmt;
	sift_agg_arms_restore(saved, NULL, 0, stmt->planTree->total_cost, 0);
	return plan_query(SIFT_PLANNER_ARGS(parse));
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

static PlannedStmt *
plan_postgres(SIFT_PLANNER_PARAMS)
{
	PlannedStmt *stmt;

	sift_cte_move_readers(parse);
	sift_enable_agg = false;
	PG_TRY();
	{ stmt = plan_query(SIFT_PLANNER_ARGS(parse)); }
	PG_FINALLY();
	{ sift_enable_agg = true; }
	PG_END_TRY();
	return stmt;
}

static PlannedStmt *
plan_in_cx(SIFT_PLANNER_PARAMS, MemoryContext caller, const char *name, bool postgres_only, MemoryContext *cx_out)
{
	*cx_out = sift_mem_allocset_create(caller, name);
	MemoryContextSwitchTo(*cx_out);
	Query	   *q = copyObject(parse);
	PlannedStmt *stmt = postgres_only ? plan_postgres(SIFT_PLANNER_ARGS(q)) : plan_query(SIFT_PLANNER_ARGS(q));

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

static PlannedStmt *
plan_plain_in(SIFT_PLANNER_PARAMS, MemoryContext caller, MemoryContext *plain_cx,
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
		plain = plan_query(SIFT_PLANNER_ARGS(isolate ? copyObject(parse) : parse));
	if (isolate)
		MemoryContextSwitchTo(caller);
	return plain;
}

static Query *
prepare_cte_variant(const Query *parse, MemoryContext caller, const char *cx_name,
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
		inline_ctes(q, w, false, mark_dimensions);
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
	Query	   *alt_snap = prepare_cte_variant(parse, caller, "sift adaptive alt snap", true, mark_dimensions, &aw, &acx);
	PlannedStmt *routed;

	sift_cte_rewrite(alt_snap, aw.found, aw.scope_keys, aw.union_collapsed);
	MemoryContextSwitchTo(caller);
	routed = sift_agg_try_adaptive_key_plan(SIFT_PLANNER_ARGS(parse), alt_snap, cx, caller, plain, rewritten, runs_agg_scan);
	MemoryContextDelete(acx);
	return routed;
}

static PlannedStmt *
plan_cte_alternative(SIFT_PLANNER_PARAMS, Query *alt_orig, CteWalk *w, MemoryContext caller, MemoryContext cx,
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
			*plain_out = plain = plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, NULL, false, false);
		return plain;
	}
	MemoryContextSwitchTo(caller);
	if (!rewrites.priced || !changed)
	{
		trial_discard(&trial, NULL, 0, 0);
		*best_cx = NULL;
		if (plain == NULL)
			*plain_out = plain = plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, postgres, postgres == NULL, false);
		return plain;
	}
	if (plain == NULL)
		*plain_out = plain = plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, plain_cx, w, postgres, postgres == NULL, true);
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
	if (order_ok &&
		(agg_ok ? (!rewrites.scoped || trial.has_scope) &&
		 (forced || (!w->union_collapsed && !rewrites.priced) ||
		  sift_agg_plan_no_costlier_plain(trial.stmt, plain, (w->union_collapsed || w->materialized_agg) ? 1.0 : CTE_COST_FUZZ)) :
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

	trial_discard(&trial, cost_arm, prop, plain->planTree->total_cost);
	return (*best_cx = NULL), plain;
}

static PlannedStmt *
plan_dimension_alternative(SIFT_PLANNER_PARAMS, const Query *orig_parse, CteWalk *w, MemoryContext cx, PlannedStmt *plain)
{
	CteTrial	trial = {.cx = cx}, plain_trial = {0};
	MemoryContext pcx = NULL;
	List	   *fences;
	Query	   *alt;
	PlannedStmt *result;
	CteRewrites rewrites;
	MemoryContext caller = MemoryContextSwitchTo(trial.cx);

	alt = prepare_fences(parse, w, &fences);
	rewrites = sift_cte_rewrite(alt, w->found, w->scope_keys, w->union_collapsed);
	MemoryContextSwitchTo(caller);

	const bool	probe_once = plain == NULL && sift_cte_probe_once_begin();

	plan_with_fences(SIFT_PLANNER_ARGS(alt), parse, fences, w, &rewrites,
					 &trial, caller, plain != NULL ? plain->planTree->total_cost : 0, true);
	if (probe_once)
		sift_cte_probe_once_end(false);
	if (plain == NULL)
	{
		if (alternative_order_ok(w, NULL, &trial) &&
			sift_agg_union_scans_safe(trial.stmt, w->union_raising_rels, false) &&
			trial.has_agg && !sift_cte_fact_has_competing_index(trial.stmt, orig_parse))
			return trial.stmt;
		plain = plan_in_cx(SIFT_PLANNER_ARGS(unconstify(Query *, orig_parse)), caller, "sift plain plan", true, &pcx);
	}
	trial_refresh(&plain_trial, plain);
	const bool	new_scope = trial.has_scope && !plain_trial.has_scope;
	const bool	cheaper_union = w->scope_dimensions && !w->plain_dimension && !sift_agg_force &&
		!sift_agg_plan_no_costlier(plain->planTree, trial.stmt->planTree, CTE_COST_FUZZ);
	const bool	safe = alternative_order_ok(w, plain, &trial) &&
		sift_agg_union_scans_safe(plain, w->union_raising_rels, true) &&
		sift_agg_union_scans_safe(trial.stmt, w->union_raising_rels, false);

	if (safe &&
		(new_scope || ((w->union_collapsed || cheaper_union || !plain_trial.has_agg) && trial.has_agg)) &&
		sift_agg_plan_no_costlier_plain(trial.stmt, plain, w->union_collapsed ? 1.0 : CTE_COST_FUZZ))
		result = trial.stmt;
	else if (safe && adaptive_route_ok(w, fences) &&
			 (result = plan_adaptive_alternative(SIFT_PLANNER_ARGS(unconstify(Query *, orig_parse)), w, sift_agg_scope,
												 trial.cx, caller, plain, trial.stmt)) != NULL)
		;
	else
	{
		trial_discard(&trial, NULL, 0, plain->planTree->total_cost);
		result = pcx != NULL ? NULL : plain;
	}
	if (pcx != NULL)
		MemoryContextDelete(pcx);
	return result;
}

static PlannedStmt *
plan_lateral_share_alternative(SIFT_PLANNER_PARAMS, Query *lat, MemoryContext lcx, ScanMemo *memo,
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
	inline_ctes(lat, &lw, false, false);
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

static PlannedStmt *
plan_union_buckets_alternative(SIFT_PLANNER_PARAMS, MemoryContext caller)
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
		if (trial.has_agg &&
			(sift_agg_force || sift_agg_plan_no_costlier_plain(trial.stmt, plain, 1.0)))
		{
			MemoryContextDelete(pcx);
			return trial.stmt;
		}
		trial_discard(&trial, NULL, 0, plain->planTree->total_cost);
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
	if (sift_agg_plan_no_costlier_plain(trial.stmt, plain, 1.0))
	{
		MemoryContextDelete(pcx);
		return trial.stmt;
	}
	trial_discard(&trial, NULL, 0, plain->planTree->total_cost);
	MemoryContextDelete(pcx);
	return NULL;
}

static PlannedStmt *
plan_statement(SIFT_PLANNER_PARAMS)
{
	ScanMemo	memo = {0};
	ScanDiscovery discovery = {.memo = &memo};
	CteWalk		w = {.memo = &memo}, dw = {.memo = &memo};
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext cx = NULL, dcx = NULL;
	Query	   *alt = NULL, *dimensions = NULL, *postgres = NULL;
	PlannedStmt *best = NULL, *plain = NULL;

	if (!sift_enable_agg || parse->rowMarks != NIL || parse->hasModifyingCTE || parse->commandType == CMD_UTILITY)
		return plan_query(SIFT_PLANNER_ARGS(parse));
	memo.rels = sift_cte_scan_memo_table("sift scannable relations", sizeof(Oid), sizeof(RelRead));
	sift_cte_discover_scans((Node *) parse, &discovery);
	if (!discovery.scannable)
	{
		hash_destroy(memo.rels);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	sift_agg_normalize_or_membership(parse);
	const bool	has_cte = discovery.has_cte;

	if (has_cte && parse->commandType == CMD_SELECT)
	{
		w.join_origins = dw.join_origins = sift_cte_mark_join_origins(parse);
		if (w.join_origins != NULL)
		{
			postgres = parse;
			parse = copyObject(parse);
		}
	}

	if (parse->commandType == CMD_SELECT)
	{
		sift_agg_drop_unused_laterals(parse);
		sift_agg_plain_grouping_sets(parse);
	}
	if (parse->commandType == CMD_SELECT && sift_json_build_object_calls(parse))
		sift_json_build_object_swap(parse);
	if (agg_query_reads_rls(parse))
	{
		hash_destroy(memo.rels);
		return plan_query(SIFT_PLANNER_ARGS(parse));
	}
	if (parse->commandType == CMD_SELECT && sift_agg_prune_grouping_sets(parse))
		sift_agg_plain_grouping_sets(parse);
	if (parse->commandType == CMD_SELECT &&
		(best = plan_union_buckets_alternative(SIFT_PLANNER_ARGS(parse), caller)) != NULL)
		goto done;
	dimensions = prepare_cte_variant(parse, caller, "sift inlined dimensions plan",
									 has_cte, sift_agg_scope, &dw, &dcx);
	if (dw.union_collapsed &&
		dw.scope_keys == 0 && dw.union_raising_rels == NIL &&
		!dw.full_join_order_needed && !sift_agg_force)
	{
		MemoryContextSwitchTo(caller);
		best = plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), parse, &dw, dcx, NULL);
		if (best != NULL)
			goto done;
		dimensions = NULL;
		dcx = NULL;
	}
	else if (!dw.scope_dimensions)
	{
		w = dw;
		alt = dimensions;
		cx = dcx;
		dimensions = NULL;
		dcx = NULL;
		if (!w.full_join_order_needed)
			postgres = NULL;
	}
	const bool	try_lateral = has_cte && parse->commandType == CMD_SELECT && !sift_agg_force &&
		dw.lateral_share_eligible;
	MemoryContext best_cx = NULL,
				plain_cx = NULL,
				lcx = NULL;
	Query	   *lat = NULL;

	if (try_lateral)
	{
		lcx = sift_mem_allocset_create(caller, "sift shared lateral cte plan");
		MemoryContextSwitchTo(lcx);
		SIFT_PLAN_COUNT(lateral_copies);
		lat = copyObject(parse);
	}
	MemoryContextSwitchTo(caller);
	if (dimensions != NULL)
	{
		if (!dw.full_join_order_needed)
			postgres = NULL;
		plain = plan_plain_in(SIFT_PLANNER_ARGS(parse), caller, &plain_cx, &dw, postgres, postgres == NULL, true);
		best = plan_dimension_alternative(SIFT_PLANNER_ARGS(dimensions), parse, &dw, dcx, plain);
		if (best != plain)
			best_cx = dcx;
		else
		{
			dimensions = NULL;
			dcx = NULL;
		}
	}
	if (dimensions == NULL)
	{
		if (alt == NULL)
		{
			if (plain != NULL && !sift_agg_union_scans_safe(plain, dw.union_raising_rels, true))
				best = plain;
			else
			{
				alt = prepare_cte_variant(parse, caller, "sift rewritten plan",
										  has_cte, false, &w, &cx);
				if (w.full_join_order_needed || dw.full_join_order_needed)
					w.full_join_order_needed = dw.full_join_order_needed = true;
				else
					postgres = NULL;
			}
		}
		if (alt != NULL)
		{
			MemoryContextSwitchTo(cx);
			best = plan_cte_alternative(SIFT_PLANNER_ARGS(parse), alt, &w, caller, cx,
										&plain, &plain_cx, &best_cx, postgres);
		}
	}
	if (lat != NULL)
	{
		if (sift_cte_plan_has_repeated_lateral_work(best, &memo))
			best = plan_lateral_share_alternative(SIFT_PLANNER_ARGS(parse), lat, lcx, &memo, dw.join_origins,
												  caller, best, best_cx, plain);
		else
			MemoryContextDelete(lcx);
	}
	if (plain_cx != NULL && best != plain)
		MemoryContextDelete(plain_cx);
done:
	hash_destroy(memo.rels);
	if (dw.join_origins != NULL)
		sift_cte_restore_join_origins(best, dw.join_origins);
	return best;
}

/* a planning validates the statistics of each column index once, and reads its directory only when it changed (sift_col_plan_begin) */
static PlannedStmt *
agg_planner(SIFT_PLANNER_PARAMS)
{
	const bool	col_plan = sift_col_plan_begin();
	const bool	probing = sift_cte_probe_once_open();
	PlannedStmt *stmt;

	PG_TRY();
	{
		if (col_plan)
			agg_refusals_begin();
		stmt = plan_statement(SIFT_PLANNER_ARGS(parse));
		if (runs_agg_scan(stmt))
			sift_agg_rank_sorts(stmt);
		if (col_plan)
			agg_explain_planned(stmt);
	}
	PG_FINALLY();
	{
		sift_col_plan_end(col_plan);
		sift_cte_probe_once_end(probing);
	}
	PG_END_TRY();
	return stmt;
}

void
sift_agg_cte_init(void)
{
	RegisterCustomScanMethods(&sift_agg_batch_agg_plan_methods);
	prev_planner_hook = planner_hook;
	planner_hook = agg_planner;
}
