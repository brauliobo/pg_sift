#include "postgres.h"

#include "access/parallel.h"
#include "access/transam.h"
#include "access/xact.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "agg/agg.h"
#include "agg/jsonb_check.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/sift.h"
#include "core/subxact.h"

typedef enum FoldMode { FOLD_BEST_EFFORT, FOLD_REQUIRED, FOLD_SPINE } FoldMode;

typedef struct FoldConstsCtx { Node *n; Node *out; } FoldConstsCtx;

static void fold_consts_cb(void *arg) { FoldConstsCtx *ctx = arg; ctx->out = eval_const_expressions(NULL, ctx->n); }
static bool
has_user_func_walker(Node *n, void *cx)
{
	if (n == NULL || sift_const_list(n))
		return false;
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;

		if (f->funcid >= FirstNormalObjectId && f->funcid != sift_catalog()->json_build_object_func)
			return true;
	}
	if (IsA(n, CoerceViaIO))
	{
		const CoerceViaIO *cv = (const CoerceViaIO *) n;

		if (cv->resulttype >= FirstNormalObjectId || exprType((Node *) cv->arg) >= FirstNormalObjectId)
			return true;
	}
	if (IsA(n, RowCompareExpr))
		foreach_oid(op, ((const RowCompareExpr *) n)->opnos)
			if (op >= FirstNormalObjectId)
				return true;
	return IsA(n, CoerceToDomain) ||
		((IsA(n, OpExpr) || IsA(n, DistinctExpr) || IsA(n, NullIfExpr)) && ((const OpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) n)->opno >= FirstNormalObjectId) ||
		(IsA(n, Query) ? cx != NULL : expression_tree_walker(n, has_user_func_walker, cx));
}

bool
sift_cte_run_caught(SiftSubxactFn fn, void *arg)
{
	ErrorData  *e;

	if (IsParallelWorker() || !IsTransactionState())
		return false;
	e = sift_run_in_subxact(fn, arg, NULL, NULL, 0);
	if (e != NULL)
		FreeErrorData(e);
	return e == NULL;
}

/* Fold in a subtransaction, as even a branch the outer planner can drop may raise here. */
static bool
fold_consts(Node *n, Node **out, FoldMode mode, int depth)
{
	FoldConstsCtx ctx = {.n = n,.out = n};

	*out = n;
	if (n == NULL)
		return true;
	if (mode == FOLD_SPINE && (sift_cte_planner_replaces(n, NULL) || agg_node_has_outer_ref(n, depth) ||
				  contain_volatile_functions(n) || !sift_cte_no_sql_func(n)))
		return false;
	if (has_user_func_walker(n, mode == FOLD_SPINE ? &mode : NULL))
		return mode == FOLD_BEST_EFFORT;
	if (!sift_cte_run_caught(fold_consts_cb, &ctx))
		return false;
	*out = ctx.out;
	return true;
}

bool sift_cte_fold_consts(Node *n, Node **out) { return fold_consts(n, out, FOLD_BEST_EFFORT, 0); }
bool sift_cte_fold_spine_expr_at_depth(Node *n, Node **out, int depth) { return fold_consts(n, out, FOLD_SPINE, depth); }
bool sift_cte_fold_spine_expr(Node *n, Node **out) { return sift_cte_fold_spine_expr_at_depth(n, out, 0); }

Query *
sift_cte_folded_query(const Query *q)
{
	Query	   *f;
	List	   *parts;
	ListCell   *lc;

	if (!fold_consts((Node *) list_make3(q->targetList, q->jointree, q->havingQual), (Node **) &parts, FOLD_REQUIRED, 0))
		return NULL;
	f = palloc(sizeof(Query));
	*f = *q;
	f->targetList = linitial(parts);
	f->jointree = lsecond(parts);
	f->havingQual = lthird(parts);
	f->rtable = list_copy(q->rtable);
	foreach(lc, f->rtable)
	{
		const RangeTblEntry *rte = lfirst_node(RangeTblEntry, lc);
		RangeTblEntry *frte;

		if (rte->values_lists == NIL && rte->functions == NIL && rte->securityQuals == NIL &&
			rte->tablesample == NULL && rte->tablefunc == NULL)
			continue;
		if (!fold_consts((Node *) list_make5(rte->values_lists, rte->functions, rte->securityQuals,
											rte->tablesample, rte->tablefunc), (Node **) &parts, FOLD_REQUIRED, 0))
			return NULL;
		frte = palloc(sizeof(RangeTblEntry));
		*frte = *rte;
		frte->values_lists = linitial(parts);
		frte->functions = lsecond(parts);
		frte->securityQuals = lthird(parts);
		frte->tablesample = lfourth(parts);
		frte->tablefunc = list_nth(parts, 4);
		lfirst(lc) = frte;
	}
	return f;
}

typedef struct FoldedEntry
{
	const Query *q;
	Query	   *folded;
	uint8		own_known;
	uint8		own_raises;
	uint8		own_pre_scan;
} FoldedEntry;

HTAB *
sift_cte_folded_cache(void)
{
	HASHCTL		fctl = {.keysize = sizeof(const Query *),.entrysize = sizeof(FoldedEntry),.hcxt = CurrentMemoryContext};

	return hash_create("sift cte folded cache", 32, &fctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

Query *
sift_cte_folded_query_cached(struct HTAB *folded_cache, const Query *q)
{
	bool		found;
	FoldedEntry *entry = hash_search(folded_cache, &q, HASH_ENTER, &found);

	if (!found)
	{
		entry->folded = sift_cte_folded_query(q);
		entry->own_known = 0;
		entry->own_raises = 0;
		entry->own_pre_scan = 0;
	}
	return entry->folded;
}

bool
sift_cte_own_raises_lookup(struct HTAB *folded_cache, const Query *q, uint8 flags, bool *raises_out, bool *pre_scan_out)
{
	const FoldedEntry *entry = folded_cache != NULL ? hash_search(folded_cache, &q, HASH_FIND, NULL) : NULL;
	const uint8 bit = (uint8) (1U << flags);

	if (entry == NULL || (entry->own_known & bit) == 0)
		return false;
	*raises_out = (entry->own_raises & bit) != 0;
	*pre_scan_out = (entry->own_pre_scan & bit) != 0;
	return true;
}

void
sift_cte_own_raises_store(struct HTAB *folded_cache, const Query *q, uint8 flags, bool raises, bool pre_scan)
{
	FoldedEntry *entry = folded_cache != NULL ? hash_search(folded_cache, &q, HASH_FIND, NULL) : NULL;
	const uint8 bit = (uint8) (1U << flags);

	if (entry == NULL)
		return;
	entry->own_known |= bit;
	if (raises)
		entry->own_raises |= bit;
	else
		entry->own_raises &= (uint8) ~bit;
	if (pre_scan)
		entry->own_pre_scan |= bit;
	else
		entry->own_pre_scan &= (uint8) ~bit;
}

static bool
query_has_top_jsonb_srf(const Query *q)
{
	foreach_node(RangeTblEntry, rte, q->rtable)
		if (rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1)
		{
			const RangeTblFunction *rtf = linitial_node(RangeTblFunction, rte->functions);

			if (IsA(rtf->funcexpr, FuncExpr) &&
				sift_agg_jsonb_srf_want_type(((const FuncExpr *) rtf->funcexpr)->funcid) != NULL)
				return true;
		}
	return false;
}

static bool
query_needs_own_raises_copy(const Query *q, bool *has_dummy_rte)
{
	*has_dummy_rte = false;
	if (q->hasSubLinks || query_has_top_jsonb_srf(q))
		return true;
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->securityQuals != NIL)
			return true;
		if (rte->rtekind == RTE_SUBQUERY || (rte->rtekind == RTE_CTE && !rte->self_reference))
			*has_dummy_rte = true;
	}
	return false;
}

static bool
rte_exprs_may_raise(Query *no_quals, const RangeTblEntry *rte)
{
	return (rte->functions != NIL && agg_query_expr_may_raise(no_quals, (Node *) rte->functions)) ||
		(rte->values_lists != NIL && agg_query_expr_may_raise(no_quals, (Node *) rte->values_lists)) ||
		(rte->securityQuals != NIL && agg_query_expr_may_raise(no_quals, (Node *) rte->securityQuals)) ||
		(rte->tablesample != NULL && agg_query_expr_may_raise(no_quals, (Node *) rte->tablesample)) ||
		(rte->tablefunc != NULL && agg_query_expr_may_raise(no_quals, (Node *) rte->tablefunc));
}

/* True if query level q has a raising expression of its own (other than plain Aggrefs over quiet inputs and child subqueries/CTEs). */
static bool
query_own_raises(const Query *q, Index direct, bool rest_covered, bool skip_tlist, bool *pre_scan_raises, const CteOwnRaisesCx *rw)
{
	Query		chk_val;
	Query	   *chk;
	Query		no_quals;
	const bool	rest_only = rw->rest_only;
	bool		has_dummy_rte = false;
	bool		copied_rtable = false;
	bool		result;
	List	   *other;

	if (query_needs_own_raises_copy(q, &has_dummy_rte))
	{
		chk = copyObject(unconstify(Query *, q));
		sift_agg_strip_checked_jsonb_srfs(chk, list_copy_tail(rw->stack, 1), rw->owner, rw->body, rw->name);
		chk->cteList = NIL;
		sift_cte_strip_sublinks((Node *) chk, true);
	}
	else
	{
		chk_val = *q;
		chk_val.cteList = NIL;
		if (has_dummy_rte)
		{
			RangeTblEntry *dummy = sift_cte_dummy_cte_rte(NIL);
			List	   *rtable = NIL;

			foreach_node(RangeTblEntry, rte, q->rtable)
				rtable = lappend(rtable,
								 (rte->rtekind == RTE_SUBQUERY ||
								  (rte->rtekind == RTE_CTE && !rte->self_reference)) ? dummy : rte);
			chk_val.rtable = rtable;
			copied_rtable = true;
		}
		chk = &chk_val;
	}
	no_quals = *chk;
	no_quals.jointree = NULL;
	foreach_node(RangeTblEntry, rte, chk->rtable)
		if (rte_exprs_may_raise(&no_quals, rte))
		{
			if (copied_rtable)
				list_free(chk_val.rtable);
			return (*pre_scan_raises = true), true;
		}
	if (sift_cte_groups_raise(q, chk, &no_quals, rw->body, direct, direct && rest_covered && !rw->where_raises))
	{
		if (copied_rtable)
			list_free(chk_val.rtable);
		return (*pre_scan_raises = true), true;
	}
	other = list_make5(chk->rtable, chk->jointree, chk->setOperations, chk->limitOffset, chk->limitCount);
	if (agg_limit_raises(chk->limitCount) || agg_limit_raises(chk->limitOffset) ||
		agg_query_qual_may_raise(chk, (Node *) other))
	{
		if (copied_rtable)
			list_free(chk_val.rtable);
		return (*pre_scan_raises = true), true;
	}
	*pre_scan_raises = false;
	if (!skip_tlist && agg_query_sorts_raise(chk))
	{
		if (copied_rtable)
			list_free(chk_val.rtable);
		return true;
	}
	result = sift_cte_postagg_raises(chk, skip_tlist, rest_only, !rw->where_raises && (rest_only || rest_covered));
	if (copied_rtable)
		list_free(chk_val.rtable);
	return result;
}

bool
sift_cte_query_own_raises(const Query *orig_q, const Query *f, Index direct, bool rest_covered,
						  bool skip_tlist, bool *pre_scan_raises, const CteOwnRaisesCx *rw)
{
	const bool	rest_only = rw->rest_only;
	const bool	float_fold = !rw->where_raises && (rest_only || rest_covered);
	const bool	cacheable = direct == 0 && rw->folded_cache != NULL && !query_has_top_jsonb_srf(f);
	const uint8 flags = (skip_tlist ? 1U : 0U) | (rest_only ? 2U : 0U) | (float_fold ? 4U : 0U);
	bool		raises;

	if (cacheable && sift_cte_own_raises_lookup(rw->folded_cache, orig_q, flags, &raises, pre_scan_raises))
		return raises;
	raises = query_own_raises(f, direct, rest_covered, skip_tlist, pre_scan_raises, rw);
	if (cacheable)
		sift_cte_own_raises_store(rw->folded_cache, orig_q, flags, raises, *pre_scan_raises);
	return raises;
}
