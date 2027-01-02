/* Non-throwing fast paths for PG List, Bitmapset, Node, and MemoryContext helpers. */
#include "postgres.h"

#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "nodes/plannodes.h"
#include "nodes/primnodes.h"
#include "optimizer/clauses.h"
#include "utils/memutils.h"

#include "agg/ffi.h"
#include "core/ffi.h"
#include "postgres/pg_plan.h"

static inline List *
ap_alloc_list_fast(NodeTag kind, int len, int cap, SiftErrBuf *err)
{
	int			alloc_len = cap < 4 ? 4 : cap;
	Size		sz = offsetof(List, initial_elements) + (Size) alloc_len * sizeof(ListCell);
	List	   *l = (List *) sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, sz, 0, false, err);

	if (likely(l != NULL))
	{
		l->type = kind;
		l->length = len;
		l->max_length = alloc_len;
		l->elements = l->initial_elements;
	}
	return l;
}

SiftStatus
sift_ap_make_or_copy(uint64 kind, const void *src, void **out, SiftErrBuf *err)
{
	static const Size sz[] = {
		0, sizeof(Query), sizeof(RangeTblEntry), sizeof(RangeTblRef), sizeof(FromExpr), sizeof(JoinExpr),
		sizeof(CommonTableExpr), sizeof(SortGroupClause), sizeof(Param), sizeof(NullTest), sizeof(BooleanTest),
		sizeof(CaseExpr), sizeof(CaseWhen), sizeof(CoalesceExpr), sizeof(BoolExpr), sizeof(RowCompareExpr),
		sizeof(JsonExpr), sizeof(JsonBehavior), sizeof(ScalarArrayOpExpr), sizeof(SubLink), sizeof(Aggref),
		sizeof(CustomPath), sizeof(CustomScan), sizeof(WindowAggPath), sizeof(SubqueryScanPath),
		sizeof(IndexOptInfo), sizeof(RelOptInfo), sizeof(AggPath), sizeof(GroupPath), sizeof(GroupingSetsPath),
		sizeof(ProjectionPath), sizeof(PathTarget), sizeof(SetOperationStmt), sizeof(CaseTestExpr),
		sizeof(CoerceViaIO), sizeof(PlannerInfo), sizeof(RelabelType), sizeof(RestrictInfo), sizeof(GroupingFunc), sizeof(PlannerGlobal), sizeof(JoinDomain), sizeof(AggState)
	};
	static const NodeTag tg[] = {
		0, T_Query, T_RangeTblEntry, T_RangeTblRef, T_FromExpr, T_JoinExpr,
		T_CommonTableExpr, T_SortGroupClause, T_Param, T_NullTest, T_BooleanTest,
		T_CaseExpr, T_CaseWhen, T_CoalesceExpr, T_BoolExpr, T_RowCompareExpr,
		T_JsonExpr, T_JsonBehavior, T_ScalarArrayOpExpr, T_SubLink, T_Aggref,
		T_CustomPath, T_CustomScan, T_WindowAggPath, T_SubqueryScanPath,
		T_IndexOptInfo, T_RelOptInfo, T_AggPath, T_GroupPath, T_GroupingSetsPath,
		T_ProjectionPath, T_PathTarget, T_SetOperationStmt, T_CaseTestExpr,
		T_CoerceViaIO, T_PlannerInfo, T_RelabelType, T_RestrictInfo, T_GroupingFunc, T_PlannerGlobal, T_JoinDomain, T_AggState
	};
	SiftStatus	st;
	uint32		k = (uint32) kind;

	if (k > 0 && k < lengthof(sz))
	{
		void	   *dst = sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, sz[k], 0, src == NULL, err);

		if (likely(dst != NULL))
		{
			if (src != NULL)
				memcpy(dst, src, sz[k]);
			else
				((Node *) dst)->type = tg[k];
			*out = dst;
			return SIFT_STATUS_OK;
		}
	}
	if (src == NULL && (k == 0 || k >= lengthof(sz)))
	{
		*out = NULL;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		if (k == 0 || k >= lengthof(sz))
			*out = copyObjectImpl(src);
		else if (src != NULL)
			*out = memcpy(palloc(sz[k]), src, sz[k]);
		else
		{
			void	   *dst = palloc0(sz[k]);

			((Node *) dst)->type = tg[k];
			*out = dst;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}


SiftStatus
sift_ap_copy_tail(List *list, int64 index, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	int			nskip = (int) index;

	if (list == NIL || nskip >= list->length)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	if (nskip < 0)
		nskip = 0;
	{
		int			len = list->length - nskip;
		List	   *nl = ap_alloc_list_fast(list->type, len, len, err);

		if (likely(nl != NULL))
		{
			memcpy(nl->elements, list->elements + nskip, (Size) len * sizeof(ListCell));
			*out = nl;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_copy_tail(list, (int) index);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_delete_ptr(List *list, void *item, List **out, SiftErrBuf *err)
{
	(void) err;
	*out = list_delete_ptr(list, item);
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ap_truncate(List *list, int64 index, List **out, SiftErrBuf *err)
{
	(void) err;
	*out = list_truncate(list, (int) index);
	return SIFT_STATUS_OK;
}


SiftStatus
sift_ap_ast_ands_implicit(Node *n, void **out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (n == NULL)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	if (!IsA(n, BoolExpr))
	{
		List	   *l = ap_alloc_list_fast(T_List, 1, 4, err);

		if (likely(l != NULL))
		{
			l->elements[0].ptr_value = n;
			*out = l;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = (void *) make_ands_implicit((Expr *) n);
	}
	SIFT_HOST_CATCH();
	return st;
}

static bool
ap_alloc_collect_cb(Node *n, List **out)
{
	if (n != NULL)
		*out = lappend(*out, n);
	return false;
}

typedef struct ApChildBuf
{
	Node	   *items[64];
	int			n;
} ApChildBuf;

static bool
ap_child_buf_cb(Node *child, void *ctx)
{
	ApChildBuf *b = (ApChildBuf *) ctx;

	if (child == NULL)
		return false;
	if (b->n >= (int) lengthof(b->items))
		return true;
	b->items[b->n++] = child;
	return false;
}

extern SiftStatus sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err);
SiftStatus
sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	ApChildBuf	buf;
	bool		overflow = false;

	if (node == NULL)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	buf.n = 0;
	if ((!IsA(node, List) || ((List *) node)->type == T_List) &&
		!IsA(node, CaseExpr) && !IsA(node, FromExpr) &&
		!IsA(node, Aggref) && !IsA(node, WindowFunc) &&
		sift_expr_visit_children(node, true, ap_child_buf_cb, &buf, &overflow) && !overflow)
	{
		if (buf.n == 0)
		{
			*out = NIL;
			return SIFT_STATUS_OK;
		}
		{
			List	   *l = ap_alloc_list_fast(T_List, buf.n, buf.n, err);

			if (likely(l != NULL))
			{
				for (int i = 0; i < buf.n; i++)
					l->elements[i].ptr_value = buf.items[i];
				*out = l;
				return SIFT_STATUS_OK;
			}
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		List	   *kids = NIL;

		expression_tree_walker(node, ap_alloc_collect_cb, &kids);
		*out = kids;
	}
	SIFT_HOST_CATCH();
	return st;
}
