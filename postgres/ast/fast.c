#include "postgres.h"

#include "catalog/pg_language_d.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "postgres/pg_plan.h"

typedef struct ApDeepMut
{
	uint32		(*visit) (Node *, void *, Node **);
	void	   *ctx;
	bool		failed;
} ApDeepMut;

static Node *
ap_deep_mut_cb(Node *n, ApDeepMut *m)
{
	Node	   *repl = NULL;
	uint32		ctrl;

	if (n == NULL || m->failed)
		return NULL;
	ctrl = m->visit(n, m->ctx, &repl);
	if (ctrl == 1)
		return repl;
	if (ctrl == 2)
	{
		m->failed = true;
		return NULL;
	}
	return expression_tree_mutator(n, ap_deep_mut_cb, m);
}

SiftStatus
sift_ap_deep_mutate(Node *node, bool is_query, int flags, uint32 (*callback) (Node *, void *, Node **), void *context, Node **out, SiftErrBuf *err)
{
	SiftStatus	st;
	ApDeepMut	m = {callback, context, false};

	if (node == NULL)
	{
		*out = NULL;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = is_query ? (Node *) query_tree_mutator((Query *) node, ap_deep_mut_cb, &m, flags)
			: ap_deep_mut_cb(node, &m);
	}
	SIFT_HOST_CATCH();
	return st;
}

static inline bool
expr_visit_list(List *args, bool flatten_lists, bool (*cb) (Node *, void *), void *ctx)
{
	if (!flatten_lists)
		return cb((Node *) args, ctx);
	foreach_ptr(Node, item, args)
	{
		if (cb(item, ctx))
			return true;
	}
	return false;
}

bool
sift_expr_visit_children(Node *node, bool flatten_lists, bool (*cb) (Node *, void *), void *ctx, bool *stopped)
{
	List	   *args;
	Node	   *child;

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
			*stopped = false;
			return true;
		case T_List:
			*stopped = expr_visit_list((List *) node, true, cb, ctx);
			return true;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			args = ((OpExpr *) node)->args;
			break;
		case T_FuncExpr:
			args = ((FuncExpr *) node)->args;
			break;
		case T_BoolExpr:
			args = ((BoolExpr *) node)->args;
			break;
		case T_ScalarArrayOpExpr:
			args = ((ScalarArrayOpExpr *) node)->args;
			break;
		case T_CoalesceExpr:
			args = ((CoalesceExpr *) node)->args;
			break;
		case T_MinMaxExpr:
			args = ((MinMaxExpr *) node)->args;
			break;
		case T_RowExpr:
			args = ((RowExpr *) node)->args;
			break;
		case T_GroupingFunc:
			args = ((GroupingFunc *) node)->args;
			break;
		case T_ArrayExpr:
			args = ((ArrayExpr *) node)->elements;
			break;
		case T_TargetEntry:
			child = (Node *) ((TargetEntry *) node)->expr;
			*stopped = cb(child, ctx);
			return true;
		case T_RelabelType:
			child = (Node *) ((RelabelType *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_NullTest:
			child = (Node *) ((NullTest *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_BooleanTest:
			child = (Node *) ((BooleanTest *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_CoerceViaIO:
			child = (Node *) ((CoerceViaIO *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_FieldSelect:
			child = (Node *) ((FieldSelect *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_CollateExpr:
			child = (Node *) ((CollateExpr *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_CoerceToDomain:
			child = (Node *) ((CoerceToDomain *) node)->arg;
			*stopped = cb(child, ctx);
			return true;
		case T_PlaceHolderVar:
			child = (Node *) ((PlaceHolderVar *) node)->phexpr;
			*stopped = cb(child, ctx);
			return true;
		case T_RestrictInfo:
			child = (Node *) ((RestrictInfo *) node)->clause;
			*stopped = cb(child, ctx);
			return true;
		case T_CaseWhen:
			*stopped = cb((Node *) ((CaseWhen *) node)->expr, ctx) ||
				cb((Node *) ((CaseWhen *) node)->result, ctx);
			return true;
		case T_CaseExpr:
			*stopped = cb((Node *) ((CaseExpr *) node)->arg, ctx) ||
				expr_visit_list(((CaseExpr *) node)->args, flatten_lists, cb, ctx) ||
				cb((Node *) ((CaseExpr *) node)->defresult, ctx);
			return true;
		case T_FromExpr:
			*stopped = expr_visit_list(((FromExpr *) node)->fromlist, flatten_lists, cb, ctx) ||
				cb(((FromExpr *) node)->quals, ctx);
			return true;
		case T_JoinExpr:
			*stopped = cb(((JoinExpr *) node)->larg, ctx) ||
				cb(((JoinExpr *) node)->rarg, ctx) ||
				cb(((JoinExpr *) node)->quals, ctx);
			return true;
		case T_SubLink:
			*stopped = cb(((SubLink *) node)->testexpr, ctx) ||
				cb(((SubLink *) node)->subselect, ctx);
			return true;
		case T_Aggref:
			*stopped = expr_visit_list(((Aggref *) node)->aggdirectargs, flatten_lists, cb, ctx) ||
				expr_visit_list(((Aggref *) node)->args, flatten_lists, cb, ctx) ||
				expr_visit_list(((Aggref *) node)->aggorder, flatten_lists, cb, ctx) ||
				expr_visit_list(((Aggref *) node)->aggdistinct, flatten_lists, cb, ctx) ||
				cb((Node *) ((Aggref *) node)->aggfilter, ctx);
			return true;
		case T_WindowFunc:
			*stopped = expr_visit_list(((WindowFunc *) node)->args, flatten_lists, cb, ctx) ||
				cb((Node *) ((WindowFunc *) node)->aggfilter, ctx);
			return true;
		default:
			return false;
	}
	*stopped = expr_visit_list(args, flatten_lists, cb, ctx);
	return true;
}

extern bool sift_ap_walk_expr_fast(Node *node, bool (*cb) (Node *, void *), void *ctx, bool *out);
bool
sift_ap_walk_expr_fast(Node *node, bool (*cb) (Node *, void *), void *ctx, bool *out)
{
	if (unlikely(InterruptPending))
		return false;
	return sift_expr_visit_children(node, false, cb, ctx, out);
}

static bool
ap_expr_info_fast(const Node *node, ApExpressionInfo *out)
{
	if (node == NULL)
		return false;
	switch (nodeTag(node))
	{
		case T_Var:
			*out = (ApExpressionInfo) {((const Var *) node)->vartype, ((const Var *) node)->varcollid, InvalidOid, ((const Var *) node)->vartypmod};
			return true;
		case T_Const:
			*out = (ApExpressionInfo) {((const Const *) node)->consttype, ((const Const *) node)->constcollid, InvalidOid, ((const Const *) node)->consttypmod};
			return true;
		case T_Param:
			*out = (ApExpressionInfo) {((const Param *) node)->paramtype, ((const Param *) node)->paramcollid, InvalidOid, ((const Param *) node)->paramtypmod};
			return true;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			if (((const OpExpr *) node)->opresulttype == InvalidOid)
				return false;
			*out = (ApExpressionInfo) {((const OpExpr *) node)->opresulttype, ((const OpExpr *) node)->opcollid, ((const OpExpr *) node)->inputcollid, -1};
			return true;
		case T_FuncExpr:
			if (((const FuncExpr *) node)->funcformat != COERCE_EXPLICIT_CALL)
				return false;
			*out = (ApExpressionInfo) {((const FuncExpr *) node)->funcresulttype, ((const FuncExpr *) node)->funccollid, ((const FuncExpr *) node)->inputcollid, -1};
			return true;
		case T_RelabelType:
			*out = (ApExpressionInfo) {((const RelabelType *) node)->resulttype, ((const RelabelType *) node)->resultcollid, InvalidOid, ((const RelabelType *) node)->resulttypmod};
			return true;
		case T_BoolExpr:
		case T_NullTest:
		case T_BooleanTest:
			*out = (ApExpressionInfo) {BOOLOID, InvalidOid, InvalidOid, -1};
			return true;
		case T_ScalarArrayOpExpr:
			*out = (ApExpressionInfo) {BOOLOID, InvalidOid, ((const ScalarArrayOpExpr *) node)->inputcollid, -1};
			return true;
		case T_Aggref:
			*out = (ApExpressionInfo) {((const Aggref *) node)->aggtype, ((const Aggref *) node)->aggcollid, ((const Aggref *) node)->inputcollid, -1};
			return true;
		default:
			return false;
	}
}

SiftStatus
sift_ap_expression_info(const Node *node, ApExpressionInfo *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (ap_expr_info_fast(node, out))
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		*out = (ApExpressionInfo) {exprType(node), exprCollation(node), exprInputCollation(node), exprTypmod(node)};
	}
	SIFT_HOST_CATCH();
	return st;
}

typedef struct ApProcCache
{
	Oid			oid;
	ApProcedure val;
} ApProcCache;
static ApProcCache ap_proc_cache[256];

SiftStatus
sift_ap_lookup_procedure(uint64 oid, ApProcedure *out, SiftErrBuf *err)
{
	SiftStatus	st;
	Oid			fn = (Oid) oid;

	if (fn == InvalidOid && sift_catalog_state != SIFT_CATALOG_UNKNOWN)
	{
		*out = (ApProcedure){0, 0, 0, sift_catalog()->json_build_object_func};
		return SIFT_STATUS_OK;
	}
	if (fn != InvalidOid && fn < FirstNormalObjectId)
	{
		ApProcCache *c = &ap_proc_cache[fn & 255];

		if (c->oid == fn)
		{
			*out = c->val;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		HeapTuple	tp = SearchSysCache1(PROCOID, ObjectIdGetDatum(oid));
		Form_pg_proc pf = HeapTupleIsValid(tp) ? (Form_pg_proc) GETSTRUCT(tp) : NULL;

		*out = pf ? (ApProcedure){1, (pf->proisstrict ? 1ULL : 0ULL) | (pf->provolatile == PROVOLATILE_IMMUTABLE ? 2ULL : 0ULL) |
								  (pf->prolang == SQLlanguageId ? 4ULL : 0ULL) | (pf->pronamespace == PG_CATALOG_NAMESPACE ? 8ULL : 0ULL) |
								  (pf->proleakproof ? 16ULL : 0ULL) | (sift_agg_jsonb_srf_want_type(oid) != NULL ? 32ULL : 0ULL),
								  pf->pronamespace, sift_catalog()->json_build_object_func, strcmp(NameStr(pf->proname), "generate_series") == 0}
			: (ApProcedure){0, 0, 0, sift_catalog()->json_build_object_func};
		if (HeapTupleIsValid(tp))
			ReleaseSysCache(tp);
		if (fn != InvalidOid && fn < FirstNormalObjectId && out->found)
		{
			ap_proc_cache[fn & 255].val = *out;
			ap_proc_cache[fn & 255].oid = fn;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

ApStoreFeatures
sift_ap_features(const SiftStoreOps *p)
{
	static const SiftStoreOps *c_ptr[2];
	static ApStoreFeatures c_val[2];
	const SiftStoreOps *ops = p;
	const SiftZoneOps *z;
	const SiftOrderOps *o;
	const SiftJsonbOps *j;
	const SiftScopeOps *sc;
	ApStoreFeatures out;

	if (p == NULL)
		return (ApStoreFeatures){0};
	if (c_ptr[0] == p)
		return c_val[0];
	if (c_ptr[1] == p)
		return c_val[1];
	z = ops->zone;
	o = ops->order;
	j = ops->jsonb;
	sc = ops->scope;
	out = (ApStoreFeatures){
			z ? ((uint64) z->table_text | ((uint64) z->table_star << 1) | ((uint64) z->table_json << 2) |
				 ((uint64) (uint32) z->batch_cols << 32))
			  : 0,
			o ? ((uint64) o->rows_serves | ((uint64) (o->scan_rows != NULL) << 8) |
				 ((uint64) (o->walk_rows != NULL) << 9) | ((uint64) (o->lead_att != NULL) << 10))
			  : 0,
			j ? ((uint64) j->exact_values | ((uint64) j->doc_presence << 1) | ((uint64) j->int_casts << 2) |
				 ((uint64) j->unnest_raise_rows << 3) | ((uint64) (j->unnest_par != NULL) << 4) |
				 ((uint64) j->unnest_keys << 5) | ((uint64) j->array_length << 6) |
				 ((uint64) (j->paths_exact != NULL) << 7) | ((uint64) (j->path_declared != NULL) << 8) |
				 ((uint64) j->table_elems << 9) | ((uint64) j->row_quals << 10) | ((uint64) j->streams << 11) |
				 ((uint64) j->where_flags << 12) | ((uint64) (j->float8_paths_bounded != NULL) << 13) |
				 ((uint64) (j->key_leaf != NULL) << 14))
			  : 0,
			(ops && ops->par != NULL ? 1ULL : 0ULL) | (sc && sc->topk_paths ? 2ULL : 0ULL) |
				(ops && ops->cached_open != NULL ? 4ULL : 0ULL) | (sc != NULL ? 8ULL : 0ULL)};
	c_ptr[1] = c_ptr[0];
	c_val[1] = c_val[0];
	c_ptr[0] = p;
	c_val[0] = out;
	return out;
}

typedef struct AstFnPropCache
{
	Oid			oid;
	uint8		flags;
} AstFnPropCache;
static AstFnPropCache ast_fn_cache[256];

#define AST_FN_PSAFE   1u
#define AST_FN_NONVOL  2u
#define AST_FN_IMM     4u

static bool
ap_leader_only_fn_fast(Oid fid, void *ctx pg_attribute_unused())
{
	return func_parallel(fid) != PROPARALLEL_SAFE;
}

static inline bool
ast_fn_cache_has(Oid fid, uint8 bit)
{
	return fid < FirstNormalObjectId && ast_fn_cache[fid & 255].oid == fid &&
		(ast_fn_cache[fid & 255].flags & bit) != 0;
}

static inline void
ast_fn_cache_set(Oid fid, uint8 bit)
{
	if (fid != InvalidOid && fid < FirstNormalObjectId)
	{
		AstFnPropCache *c = &ast_fn_cache[fid & 255];

		if (c->oid != fid)
		{
			c->oid = fid;
			c->flags = 0;
		}
		c->flags |= bit;
	}
}

static inline Oid
ast_fn_node_oid(const Node *node, List **args_out)
{
	switch (nodeTag(node))
	{
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			if (args_out)
				*args_out = ((const OpExpr *) node)->args;
			return ((const OpExpr *) node)->opfuncid;
		case T_FuncExpr:
			if (args_out)
				*args_out = ((const FuncExpr *) node)->args;
			return ((const FuncExpr *) node)->funcid;
		case T_ScalarArrayOpExpr:
			if (args_out)
				*args_out = ((const ScalarArrayOpExpr *) node)->args;
			return ((const ScalarArrayOpExpr *) node)->opfuncid;
		default:
			return InvalidOid;
	}
}

static void
ast_record_fn_prop_tree(const Node *node, uint8 bit, int depth)
{
	List	   *args = NIL;
	Oid			fid;

	if (node == NULL || depth > 32)
		return;
	fid = ast_fn_node_oid(node, &args);
	if (fid != InvalidOid)
		ast_fn_cache_set(fid, bit);
	else
	{
		switch (nodeTag(node))
		{
			case T_BoolExpr:
				args = ((const BoolExpr *) node)->args;
				break;
			case T_RelabelType:
				ast_record_fn_prop_tree((const Node *) ((const RelabelType *) node)->arg, bit, depth + 1);
				return;
			case T_NullTest:
				ast_record_fn_prop_tree((const Node *) ((const NullTest *) node)->arg, bit, depth + 1);
				return;
			case T_TargetEntry:
				ast_record_fn_prop_tree((const Node *) ((const TargetEntry *) node)->expr, bit, depth + 1);
				return;
			default:
				return;
		}
	}
	foreach_ptr(Node, arg, args)
		ast_record_fn_prop_tree(arg, bit, depth + 1);
}

static bool
ast_known_fn_prop(const Node *node, uint8 bit, int depth)
{
	List	   *args = NIL;
	Oid			fid;

	if (node == NULL)
		return true;
	if (depth > 32)
		return false;
	fid = ast_fn_node_oid(node, &args);
	if (fid != InvalidOid)
	{
		if (!ast_fn_cache_has(fid, bit))
			return false;
	}
	else
	{
		switch (nodeTag(node))
		{
			case T_Var:
			case T_Const:
			case T_Param:
				return true;
			case T_RelabelType:
				return ast_known_fn_prop((const Node *) ((const RelabelType *) node)->arg, bit, depth + 1);
			case T_NullTest:
				return ast_known_fn_prop((const Node *) ((const NullTest *) node)->arg, bit, depth + 1);
			case T_BooleanTest:
				return ast_known_fn_prop((const Node *) ((const BooleanTest *) node)->arg, bit, depth + 1);
			case T_TargetEntry:
				return ast_known_fn_prop((const Node *) ((const TargetEntry *) node)->expr, bit, depth + 1);
			case T_BoolExpr:
				args = ((const BoolExpr *) node)->args;
				break;
			default:
				return false;
		}
	}
	foreach_ptr(Node, arg, args)
	{
		if (!ast_known_fn_prop(arg, bit, depth + 1))
			return false;
	}
	return true;
}

static bool
ast_single_node_psafe(const Node *node)
{
	Oid			fid;

	if (node == NULL)
		return true;
	fid = ast_fn_node_oid(node, NULL);
	if (fid != InvalidOid)
		return ast_fn_cache_has(fid, AST_FN_PSAFE);
	switch (nodeTag(node))
	{
		case T_Var:
		case T_Const:
		case T_Param:
		case T_RelabelType:
		case T_NullTest:
		case T_BooleanTest:
		case T_TargetEntry:
		case T_BoolExpr:
			return true;
		default:
			return false;
	}
}

static void
ast_record_single_node_psafe(const Node *node)
{
	if (node != NULL)
		ast_fn_cache_set(ast_fn_node_oid(node, NULL), AST_FN_PSAFE);
}

SiftStatus
sift_ap_ast_leader_only(Node *n, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (ast_single_node_psafe(n))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		bool		bad = check_functions_in_node(n, ap_leader_only_fn_fast, NULL);

		*out = (uint64) bad;
		if (!bad)
			ast_record_single_node_psafe(n);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_ast_volatile(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_volatile(Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (ast_known_fn_prop(node, AST_FN_NONVOL, 0))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		bool		vol = contain_volatile_functions(node);

		*out = vol;
		if (!vol)
			ast_record_fn_prop_tree(node, AST_FN_NONVOL, 0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_ast_mutable(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_mutable(Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (ast_known_fn_prop(node, AST_FN_IMM, 0))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		bool		mut = contain_mutable_functions(node);

		*out = mut;
		if (!mut)
			ast_record_fn_prop_tree(node, AST_FN_IMM, 0);
	}
	SIFT_HOST_CATCH();
	return st;
}

typedef struct IleTypeCache
{
	Oid			oid;
	uint8		typtype;
	uint8		flags;
	Oid			range_sub;
	Oid			multirange;
	Oid			subscript;
	Oid			base_type;
} IleTypeCache;
static IleTypeCache ile_type_cache[256];

extern SiftStatus sift_ile_type_info(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_type_info(uint64 arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;
	Oid			oid = (Oid) arg1;

	if (arg0 == 7)
	{
		out[0] = IsPolymorphicType(oid);
		return SIFT_STATUS_OK;
	}
	if (oid != InvalidOid && oid < FirstNormalObjectId)
	{
		IleTypeCache *c = &ile_type_cache[oid & 255];

		if (c->oid == oid)
		{
			out[0] = arg0 == 0 ? c->typtype
				: arg0 == 1 ? c->range_sub
				: arg0 == 2 ? c->multirange
				: arg0 == 3 ? ((c->flags >> 0) & 1)
				: arg0 == 4 ? ((c->flags >> 1) & 1)
				: arg0 == 5 ? ((c->flags >> 2) & 1)
				: arg0 == 6 ? c->subscript
				: c->base_type;
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, status)
		{
			Oid			elem = InvalidOid;

			c->typtype = (uint8) get_typtype(oid);
			c->range_sub = get_range_subtype(oid);
			c->multirange = get_multirange_range(oid);
			c->flags = (uint8) ((type_is_range(oid) ? 1 : 0) |
								(type_is_multirange(oid) ? 2 : 0) |
								(type_is_array_domain(oid) ? 4 : 0));
			c->subscript = get_typsubscript(oid, &elem);
			c->base_type = getBaseType(oid);
			c->oid = oid;
			out[0] = arg0 == 0 ? c->typtype
				: arg0 == 1 ? c->range_sub
				: arg0 == 2 ? c->multirange
				: arg0 == 3 ? ((c->flags >> 0) & 1)
				: arg0 == 4 ? ((c->flags >> 1) & 1)
				: arg0 == 5 ? ((c->flags >> 2) & 1)
				: arg0 == 6 ? c->subscript
				: c->base_type;
		}
		SIFT_HOST_CATCH();
		return status;
	}
	SIFT_HOST_TRY(err, status)
	{
		Oid			a = InvalidOid;

		out[0] = (arg0 == 0 ? (uint64) (uint8) get_typtype(oid)
				  : arg0 == 1 ? get_range_subtype(oid)
				  : arg0 == 2 ? get_multirange_range(oid)
				  : arg0 == 3 ? type_is_range(oid)
				  : arg0 == 4 ? type_is_multirange(oid)
				  : arg0 == 5 ? type_is_array_domain(oid)
				  : arg0 == 6 ? get_typsubscript(oid, &a)
				  : getBaseType(oid));
	}
	SIFT_HOST_CATCH();
	return status;
}

typedef struct IleOpCache
{
	Oid			oid;
	uint8		kind;
	uint64		v0;
	uint64		v1;
	uint64		v2;
} IleOpCache;
static IleOpCache ile_op_cache[256];

static inline uint64
fast_p2(uint64 *o, uint64 a, uint64 b)
{
	o[0] = a;
	o[1] = b;
	return a;
}

static inline uint64
fast_p3(uint64 *o, uint64 a, uint64 b, uint64 c)
{
	o[0] = a;
	o[1] = b;
	o[2] = c;
	return a;
}

extern SiftStatus sift_ile_operators(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_operators(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	status;
	Oid			op = (Oid) arg1;

	if (arg0 <= 2 && op != InvalidOid && op < FirstNormalObjectId)
	{
		IleOpCache *c = &ile_op_cache[(op ^ ((uint32) arg0 * 73u)) & 255];

		if (c->oid == op && c->kind == (uint8) arg0)
		{
			out[0] = arg0 == 0 ? fast_p3(out, c->v0, c->v1, c->v2) : fast_p2(out, c->v0, c->v1);
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, status)
		{
			Oid			a = InvalidOid;
			Oid			b = InvalidOid;
			uint64		rv = 0;

			if (arg0 == 0)
			{
				rv = get_op_hash_functions(op, &a, &b);
				c->v0 = rv;
				c->v1 = a;
				c->v2 = b;
				out[0] = fast_p3(out, rv, a, b);
			}
			else if (arg0 == 1)
			{
				rv = get_compatible_hash_operators(op, NULL, &b);
				c->v0 = rv;
				c->v1 = b;
				out[0] = fast_p2(out, rv, b);
			}
			else
			{
				op_input_types(op, &a, &b);
				c->v0 = a;
				c->v1 = b;
				out[0] = fast_p2(out, a, b);
			}
			c->kind = (uint8) arg0;
			c->oid = op;
		}
		SIFT_HOST_CATCH();
		return status;
	}
	SIFT_HOST_TRY(err, status)
	{
		Oid			a = InvalidOid;
		Oid			b = InvalidOid;
		uint64		rv = 0;

		out[0] = (arg0 == 0 ? ((rv = get_op_hash_functions(op, &a, &b)), fast_p3(out, rv, a, b))
				  : arg0 == 1 ? ((rv = get_compatible_hash_operators(op, NULL, &b)), fast_p2(out, rv, b))
				  : arg0 == 2 ? (op_input_types(op, &a, &b), fast_p2(out, a, b))
				  : arg0 == 3 ? (uint64) (uintptr_t) get_mergejoin_opfamilies(op)
							  : get_opfamily_proc(op, (Oid) arg2, (Oid) arg3, (int16) arg4));
	}
	SIFT_HOST_CATCH();
	return status;
}
