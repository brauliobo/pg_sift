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

extern SiftStatus sift_ile_alloc(MemoryContext ctx, uint64 size, bool zero, uint64 *out, SiftErrBuf *err);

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
sift_ap_list1(void *a, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_List, 1, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].ptr_value = a;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make1(a);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_list2(void *a, void *b, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_List, 2, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].ptr_value = a;
		l->elements[1].ptr_value = b;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make2(a, b);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_list3(void *a, void *b, void *c, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_List, 3, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].ptr_value = a;
		l->elements[1].ptr_value = b;
		l->elements[2].ptr_value = c;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make3(a, b, c);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_list4(void *a, void *b, void *c, void *d, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_List, 4, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].ptr_value = a;
		l->elements[1].ptr_value = b;
		l->elements[2].ptr_value = c;
		l->elements[3].ptr_value = d;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make4(a, b, c, d);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_list5(void *a, void *b, void *c, void *d, void *e, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_List, 5, 8, err);

	if (likely(l != NULL))
	{
		l->elements[0].ptr_value = a;
		l->elements[1].ptr_value = b;
		l->elements[2].ptr_value = c;
		l->elements[3].ptr_value = d;
		l->elements[4].ptr_value = e;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make5(a, b, c, d, e);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_int_list(int64 index, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_IntList, 1, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].int_value = (int) index;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make1_int((int) index);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_oid_list(uint64 oid, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *l = ap_alloc_list_fast(T_OidList, 1, 4, err);

	if (likely(l != NULL))
	{
		l->elements[0].oid_value = (Oid) oid;
		*out = l;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_make1_oid((Oid) oid);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_copy_list(List *list, List **out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (list == NIL)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	{
		List	   *nl = ap_alloc_list_fast(list->type, list->length, list->length, err);

		if (likely(nl != NULL))
		{
			memcpy(nl->elements, list->elements, (Size) list->length * sizeof(ListCell));
			*out = nl;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_copy(list);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_copy_head(List *list, int64 index, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	int			len = (int) index;

	if (list == NIL || len <= 0)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	if (len > list->length)
		len = list->length;
	{
		List	   *nl = ap_alloc_list_fast(list->type, len, len, err);

		if (likely(nl != NULL))
		{
			memcpy(nl->elements, list->elements, (Size) len * sizeof(ListCell));
			*out = nl;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = list_copy_head(list, (int) index);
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
sift_ap_delete_last(List *list, List **out, SiftErrBuf *err)
{
	(void) err;
	*out = list_delete_last(list);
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
sift_ap_free_deep(List *list, List **out, SiftErrBuf *err)
{
	(void) err;
	list_free_deep(list);
	*out = list;
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ap_bms_singleton(int64 member, Bitmapset **out, SiftErrBuf *err)
{
	SiftStatus	st;
	int			x = (int) member;

	if (likely(x >= 0))
	{
		int			wordnum = x / BITS_PER_BITMAPWORD;
		int			bitnum = x % BITS_PER_BITMAPWORD;
		Size		sz = offsetof(Bitmapset, words) + (Size) (wordnum + 1) * sizeof(bitmapword);
		Bitmapset  *res = (Bitmapset *) sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, sz, 0, true, err);

		if (likely(res != NULL))
		{
			res->type = T_Bitmapset;
			res->nwords = wordnum + 1;
			res->words[wordnum] = ((bitmapword) 1) << bitnum;
			*out = res;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = bms_make_singleton(x);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_bms_del_member(Bitmapset *set, int64 member, Bitmapset **out, SiftErrBuf *err)
{
	(void) err;
	*out = bms_del_member(set, (int) member);
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ap_bms_del_members(Bitmapset *set, const Bitmapset *other, Bitmapset **out, SiftErrBuf *err)
{
	(void) err;
	*out = bms_del_members(set, other);
	return SIFT_STATUS_OK;
}

SiftStatus
sift_ap_alloc(uint64 bytes, void **out, SiftErrBuf *err)
{
	uint64		p = 0;
	SiftStatus	st = sift_ile_alloc(NULL, bytes, false, &p, err);

	*out = (void *) (uintptr_t) p;
	return st;
}

SiftStatus
sift_ap_context_alloc(MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err)
{
	uint64		p = 0;
	SiftStatus	st = sift_ile_alloc(context, bytes, false, &p, err);

	*out = (void *) (uintptr_t) p;
	return st;
}

SiftStatus
sift_ap_context_zero(MemoryContext context, uint64 bytes, void **out, SiftErrBuf *err)
{
	uint64		p = 0;
	SiftStatus	st = sift_ile_alloc(context, bytes, true, &p, err);

	*out = (void *) (uintptr_t) p;
	return st;
}

SiftStatus
sift_ap_duplicate(const char *value, void **out, SiftErrBuf *err)
{
	SiftStatus	st;
	size_t		len = strlen(value) + 1;
	void	   *cp = sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, len, 0, false, err);

	if (likely(cp != NULL))
	{
		memcpy(cp, value, len);
		*out = cp;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = pstrdup(value);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_duplicate_n(const char *value, uint64 bytes, void **out, SiftErrBuf *err)
{
	SiftStatus	st;
	size_t		len = strnlen(value, (size_t) bytes);
	char	   *cp = (char *) sift_host_alloc((HostMemCtx *) CurrentMemoryContext, NULL, len + 1, 0, false, err);

	if (likely(cp != NULL))
	{
		memcpy(cp, value, len);
		cp[len] = '\0';
		*out = cp;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = pnstrdup(value, bytes);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_ap_allocated(MemoryContext context, uint64 recurse, uint64 *out, SiftErrBuf *err)
{
	MemoryContext cx = context ? context : CurrentMemoryContext;

	(void) err;
	*out = MemoryContextMemAllocated(cx, recurse != 0);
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

static inline List *
ap_copy_nonnull_list(List *src, SiftErrBuf *err)
{
	int			n = 0;
	List	   *l;

	if (src == NIL || src->type != T_List)
		return NIL;
	foreach_ptr(void, p, src)
	{
		if (p != NULL)
			n++;
	}
	if (n == 0)
		return NIL;
	l = ap_alloc_list_fast(T_List, n, n, err);
	if (unlikely(l == NULL))
		return NULL;
	n = 0;
	foreach_ptr(void, p, src)
	{
		if (p != NULL)
			l->elements[n++].ptr_value = p;
	}
	return l;
}

static inline List *
ap_make_nonnull_pair(void *a, void *b, void *c, SiftErrBuf *err)
{
	int			n = (a != NULL) + (b != NULL) + (c != NULL);
	List	   *l;

	if (n == 0)
		return NIL;
	l = ap_alloc_list_fast(T_List, n, 4, err);
	if (unlikely(l == NULL))
		return NULL;
	n = 0;
	if (a != NULL)
		l->elements[n++].ptr_value = a;
	if (b != NULL)
		l->elements[n++].ptr_value = b;
	if (c != NULL)
		l->elements[n++].ptr_value = c;
	return l;
}

extern SiftStatus sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err);
SiftStatus
sift_ap_walk_expr_children(Node *node, List **out, SiftErrBuf *err)
{
	SiftStatus	st;
	List	   *src = NIL;
	void	   *a = NULL;
	void	   *b = NULL;
	void	   *c = NULL;
	bool		use_list = false;
	bool		handled = false;

	if (node == NULL)
	{
		*out = NIL;
		return SIFT_STATUS_OK;
	}
	switch (nodeTag(node))
	{
		case T_Var:
		case T_Const:
		case T_Param:
		case T_RangeTblRef:
		case T_SortGroupClause:
		case T_CaseTestExpr:
		case T_CoerceToDomainValue:
		case T_SetToDefault:
		case T_CurrentOfExpr:
		case T_SQLValueFunction:
		case T_NextValueExpr:
			*out = NIL;
			return SIFT_STATUS_OK;
		case T_List:
			src = (List *) node;
			use_list = true;
			break;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			src = ((OpExpr *) node)->args;
			use_list = true;
			break;
		case T_FuncExpr:
			src = ((FuncExpr *) node)->args;
			use_list = true;
			break;
		case T_BoolExpr:
			src = ((BoolExpr *) node)->args;
			use_list = true;
			break;
		case T_ScalarArrayOpExpr:
			src = ((ScalarArrayOpExpr *) node)->args;
			use_list = true;
			break;
		case T_CoalesceExpr:
			src = ((CoalesceExpr *) node)->args;
			use_list = true;
			break;
		case T_MinMaxExpr:
			src = ((MinMaxExpr *) node)->args;
			use_list = true;
			break;
		case T_RowExpr:
			src = ((RowExpr *) node)->args;
			use_list = true;
			break;
		case T_GroupingFunc:
			src = ((GroupingFunc *) node)->args;
			use_list = true;
			break;
		case T_ArrayExpr:
			src = ((ArrayExpr *) node)->elements;
			use_list = true;
			break;
		case T_TargetEntry:
			a = ((TargetEntry *) node)->expr;
			handled = true;
			break;
		case T_RelabelType:
			a = ((RelabelType *) node)->arg;
			handled = true;
			break;
		case T_NullTest:
			a = ((NullTest *) node)->arg;
			handled = true;
			break;
		case T_BooleanTest:
			a = ((BooleanTest *) node)->arg;
			handled = true;
			break;
		case T_CoerceViaIO:
			a = ((CoerceViaIO *) node)->arg;
			handled = true;
			break;
		case T_FieldSelect:
			a = ((FieldSelect *) node)->arg;
			handled = true;
			break;
		case T_CollateExpr:
			a = ((CollateExpr *) node)->arg;
			handled = true;
			break;
		case T_CoerceToDomain:
			a = ((CoerceToDomain *) node)->arg;
			handled = true;
			break;
		case T_PlaceHolderVar:
			a = ((PlaceHolderVar *) node)->phexpr;
			handled = true;
			break;
		case T_RestrictInfo:
			a = ((RestrictInfo *) node)->clause;
			handled = true;
			break;
		case T_CaseWhen:
			a = ((CaseWhen *) node)->expr;
			b = ((CaseWhen *) node)->result;
			handled = true;
			break;
		case T_SubLink:
			a = ((SubLink *) node)->testexpr;
			b = ((SubLink *) node)->subselect;
			handled = true;
			break;
		case T_JoinExpr:
			a = ((JoinExpr *) node)->larg;
			b = ((JoinExpr *) node)->rarg;
			c = ((JoinExpr *) node)->quals;
			handled = true;
			break;
		default:
			break;
	}
	if (use_list)
	{
		if (src == NIL)
		{
			*out = NIL;
			return SIFT_STATUS_OK;
		}
		if (src->type == T_List)
		{
			List	   *l = ap_copy_nonnull_list(src, err);

			if (likely(l != NULL || src->length == 0))
			{
				*out = l;
				return SIFT_STATUS_OK;
			}
		}
	}
	else if (handled)
	{
		if (a == NULL && b == NULL && c == NULL)
		{
			*out = NIL;
			return SIFT_STATUS_OK;
		}
		{
			List	   *l = ap_make_nonnull_pair(a, b, c, err);

			if (likely(l != NULL))
			{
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
