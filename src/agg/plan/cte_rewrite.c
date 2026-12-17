#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"

#include "agg/agg.h"
#include "agg/order/order.h"
#include "agg/plan_id.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_rewrite.h"
#include "agg/plan/distinct_scope.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/key_push.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/lineage.h"
#include "agg/plan/mark_join.h"
#include "agg/plan/pk_strip.h"
#include "agg/plan/shared_reduce.h"
#include "agg/plan/union_partial.h"
#include "agg/safety.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/unnest/exists_lookup.h"

#define SIFT_CTE_REWRITE_MAX_ROUNDS	3

enum
{
	SUBLINK = 1 << 0,
	SUBQUERY = 1 << 1,
	LATERAL = 1 << 2,
	SETOPS = 1 << 3,
	WINDOW = 1 << 4,
	DISTINCT = 1 << 5,
	LEFT_JOIN = 1 << 6,
	CTE = 1 << 7
};

static bool
query_features(Node *node, uint8 *features)
{
	if (node == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(node, false);
	if (IsA(node, Query))
	{
		Query	   *q = castNode(Query, node);

		if (q->hasSubLinks)
			*features |= SUBLINK;
		if (q->setOperations != NULL)
			*features |= SETOPS;
		if (q->hasWindowFuncs)
			*features |= WINDOW;
		if (q->distinctClause != NIL)
			*features |= DISTINCT;
		if (q->cteList != NIL)
			*features |= CTE;
		return query_tree_walker(q, query_features, features, QTW_EXAMINE_RTES_BEFORE);
	}
	if (IsA(node, RangeTblEntry))
	{
		const RangeTblEntry *rte = castNode(RangeTblEntry, node);

		if (rte->rtekind == RTE_SUBQUERY)
			*features |= SUBQUERY;
		if (rte->lateral)
			*features |= LATERAL;
		return false;
	}
	if (IsA(node, SubLink))
		*features |= SUBLINK;
	if (IsA(node, JoinExpr) && castNode(JoinExpr, node)->jointype == JOIN_LEFT)
		*features |= LEFT_JOIN;
	return expression_tree_walker(node, query_features, features);
}

static bool
mark_joins(Query *q)
{
	return sift_agg_mark_join_unnest(q, true);
}

CteRewrites
sift_cte_rewrite(Query *q, int inlined, int scope_keys, bool union_collapsed)
{
	enum { ROWS, PRICED, KEYS, SCOPE };
	static const struct
	{
		bool	  (*fn) (Query *q);
		uint8		role;
		uint8		required;
	}			passes[] = {
		{sift_agg_all_sublink_rewrite, PRICED, SUBLINK},
		{sift_agg_having_to_where, ROWS, SUBLINK},
		{sift_agg_having_filter_push, ROWS, 0},
		{sift_agg_distinct_key_presence, ROWS, 0},
		{sift_agg_cte_lineage_rewrite, PRICED, CTE | SUBLINK},
		{sift_agg_inline_laterals, ROWS, SUBQUERY},
		{sift_agg_inline_mappings, PRICED, LATERAL | SUBQUERY | LEFT_JOIN},
		{sift_agg_place_dimension_unnests, PRICED, LATERAL | LEFT_JOIN},
		{sift_agg_flat_decorrelate, PRICED, 0},
		{mark_joins, PRICED, SUBLINK},
		{sift_agg_exists_lookup_rewrite, PRICED, SUBLINK},
		{sift_agg_invert_parents, PRICED, SUBLINK},
		{sift_agg_left_join_partials, PRICED, LEFT_JOIN},
		{sift_agg_factor_constants, PRICED, 0},
		{sift_agg_lateral_union, PRICED, LATERAL},
		{sift_agg_shared_fact_reduce, PRICED, CTE | SETOPS},
		{sift_agg_union_partials, PRICED, SETOPS},
		{sift_agg_window_cut, PRICED, WINDOW},
		{sift_agg_first_value_distinct, PRICED, WINDOW | DISTINCT},
		{sift_agg_key_push, KEYS, 0},
		{sift_agg_pk_strip, ROWS, 0},
		{sift_agg_scope_rewrite, SCOPE, SUBLINK},
		{sift_agg_distinct_semi_scope, PRICED, DISTINCT},
	};
	CteRewrites r = {.priced = union_collapsed || inlined > scope_keys, .rows = scope_keys > 0};
	uint8		features = 0;
	bool		dirty = true;

	for (int round = 0; round < SIFT_CTE_REWRITE_MAX_ROUNDS; round++)
	{
		bool		round_changed = false;

		for (int i = 0; i < lengthof(passes); i++)
		{
			const uint8 required = passes[i].required;

			CHECK_FOR_INTERRUPTS();
			if (passes[i].role == SCOPE && !sift_agg_scope)
				continue;
			if (dirty && required != 0)
			{
				features = 0;
				query_features((Node *) q, &features);
				dirty = false;
			}
			if ((features & required) != required || !passes[i].fn(q))
				continue;
			dirty = true;
			round_changed = true;
			r.left_partials |= passes[i].fn == sift_agg_left_join_partials;
			switch (passes[i].role)
			{
				case ROWS:   r.rows = true; break;
				case PRICED: r.priced = true; break;
				case KEYS:   r.keyed = true; break;
				case SCOPE:  r.scoped = !r.priced && scope_keys == 0; break;
			}
		}
		if (!round_changed)
			break;
	}
	if ((dirty || (features & CTE) != 0) && sift_cte_prune_materialized_outputs(q))
		r.priced = true;
	r.priced |= r.scoped | r.keyed;
	return r;
}
