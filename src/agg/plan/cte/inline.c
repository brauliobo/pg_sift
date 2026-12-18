/*
 * agg/plan/cte/inline.c - which CTE of the statement each reader reads inline: the copies a shared CTE may have, the dimensions marked for the scope route, and the walk that
 * inlines them in a copy of the statement
 */
#include "postgres.h"

#include "agg/plan/cte/int.h"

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
void
cte_inline_ctes(Query *q, CteWalk *w, bool scope_only, bool mark_dimensions)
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
