#include "postgres.h"

#include "access/parallel.h"
#include "access/transam.h"
#include "access/xact.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "agg/agg.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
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

typedef struct FoldedEntry { const Query *q; Query *folded; } FoldedEntry;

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
		entry->folded = sift_cte_folded_query(q);
	return entry->folded;
}
