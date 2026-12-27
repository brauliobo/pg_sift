/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "catalog/pg_inherits.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "agg/ffi.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "catalog/pg_namespace_d.h"
#include "utils/lsyscache.h"
#include "nodes/makefuncs.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "core/pg.h"

extern int sift_pg_node_tag_code(const Node *n);

#define NODE_READ(signature, value) \
    extern uint64 signature; \
    uint64 signature \
    { \
        return (value); \
    }

#define NODE_CALL(signature, value) \
    extern SiftStatus signature; \
    SiftStatus signature \
    { \
        SiftStatus st; \
        SIFT_HOST_TRY(err, st) \
        { \
            *out = (value); \
        } \
        SIFT_HOST_CATCH(); \
        return st; \
    }

static uint64
aggregate_name(Oid id)
{
    const char *name = get_func_namespace(id) == PG_CATALOG_NAMESPACE ? get_func_name(id) : NULL;
    static const char *const names[] = {"sum", "count", "min", "max", "avg"};

    if (name)
        for (int i = 0; i < lengthof(names); i++)
            if (strcmp(name, names[i]) == 0)
                return i + 1;
    return 0;
}
static uint64 arithmetic_name(Oid id) {
    const char *name = get_func_namespace(get_opcode(id)) == PG_CATALOG_NAMESPACE ? get_opname(id) : NULL;

    if (!name || name[1])
        return 0;
    return name[0] == '+' ? 1 : name[0] == '-' ? 2 : name[0] == '*' ? 3 : 0;
}

NODE_READ(sift_ast_length(const List *node),
    (uint64) list_length(node))
NODE_READ(sift_ast_nth(const List *node, int index),
    SIFT_U64_PTR(list_nth(node, index)))
extern SiftStatus sift_ast_equal(const Node *node, const Node *other, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_equal(const Node *node, const Node *other, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == other) {
		*out = 1;
		return SIFT_STATUS_OK;
	}
	if (node == NULL || other == NULL || nodeTag(node) != nodeTag(other)) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (IsA(node, Var)) {
		const Var *a = (const Var *) node;
		const Var *b = (const Var *) other;

		if (a->varno != b->varno || a->varattno != b->varattno ||
			a->vartype != b->vartype || a->vartypmod != b->vartypmod ||
			a->varcollid != b->varcollid || a->varlevelsup != b->varlevelsup)
		{
			*out = 0;
			return SIFT_STATUS_OK;
		}
		if (a->varnullingrels == b->varnullingrels) {
			*out = 1;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = equal(node, other);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_ap_ast_copy(Node *n, void **out, SiftErrBuf *err);
SiftStatus
sift_ast_copy(const Node *node, uint64 *out, SiftErrBuf *err)
{
	void	   *cp = NULL;
	SiftStatus	st = sift_ap_ast_copy((Node *) node, &cp, err);

	*out = SIFT_U64_PTR(cp);
	return st;
}
NODE_READ(sift_ast_strip(Node *node),
    SIFT_U64_PTR(sift_strip_relabel(node)))
extern SiftStatus sift_ast_type(const Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_type(const Node *node, uint64 *out, SiftErrBuf *err)
{
    SiftStatus st;

    switch (node ? nodeTag(node) : T_Invalid) {
        case T_Var:
            *out = ((const Var *) node)->vartype;
            break;
        case T_Const:
            *out = ((const Const *) node)->consttype;
            break;
        case T_Param:
            *out = ((const Param *) node)->paramtype;
            break;
        case T_Aggref:
            *out = ((const Aggref *) node)->aggtype;
            break;
        case T_FuncExpr:
            *out = ((const FuncExpr *) node)->funcresulttype;
            break;
        case T_OpExpr:
            *out = ((const OpExpr *) node)->opresulttype;
            break;
        case T_RelabelType:
            *out = ((const RelabelType *) node)->resulttype;
            break;
        case T_BoolExpr:
        case T_ScalarArrayOpExpr:
        case T_NullTest:
        case T_BooleanTest:
            *out = BOOLOID;
            break;
        default:
            SIFT_HOST_TRY(err, st)
            {
                *out = exprType(node);
            }
            SIFT_HOST_CATCH();
            return st;
    }
    return SIFT_STATUS_OK;
}
SiftStatus sift_ast_typmod(const Node *node, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;

	if (node == NULL) {
		*out = (uint64) (int64) -1;
		return SIFT_STATUS_OK;
	}
	switch (nodeTag(node)) {
		case T_Var:
			*out = (uint64) (int64) ((const Var *) node)->vartypmod;
			return SIFT_STATUS_OK;
		case T_Const:
			*out = (uint64) (int64) ((const Const *) node)->consttypmod;
			return SIFT_STATUS_OK;
		case T_Param:
			*out = (uint64) (int64) ((const Param *) node)->paramtypmod;
			return SIFT_STATUS_OK;
		case T_RelabelType:
			*out = (uint64) (int64) ((const RelabelType *) node)->resulttypmod;
			return SIFT_STATUS_OK;
		default:
			break;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = (uint64) (int64) exprTypmod(node);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_ast_collation(const Node *node, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;

	if (node == NULL) {
		*out = InvalidOid;
		return SIFT_STATUS_OK;
	}
	switch (nodeTag(node)) {
		case T_Var:
			*out = ((const Var *) node)->varcollid;
			return SIFT_STATUS_OK;
		case T_Const:
			*out = ((const Const *) node)->constcollid;
			return SIFT_STATUS_OK;
		case T_Param:
			*out = ((const Param *) node)->paramcollid;
			return SIFT_STATUS_OK;
		case T_OpExpr:
			*out = ((const OpExpr *) node)->opcollid;
			return SIFT_STATUS_OK;
		case T_FuncExpr:
			*out = ((const FuncExpr *) node)->funccollid;
			return SIFT_STATUS_OK;
		case T_RelabelType:
			*out = ((const RelabelType *) node)->resultcollid;
			return SIFT_STATUS_OK;
		default:
			break;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = exprCollation(node);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_ast_base_type(Oid id, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_base_type(Oid id, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (id == BOOLOID || id == INT8OID || id == INT2OID || id == INT4OID ||
		id == TEXTOID || id == OIDOID || id == FLOAT4OID || id == FLOAT8OID ||
		id == VARCHAROID || id == BPCHAROID || id == BYTEAOID || id == NAMEOID ||
		id == DATEOID || id == TIMESTAMPOID || id == TIMESTAMPTZOID ||
		id == INTERVALOID || id == NUMERICOID || id == UUIDOID || id == JSONBOID)
	{
		*out = id;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = getBaseType(id);
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_CALL(sift_ast_implicit(Expr *node, uint64 *out, SiftErrBuf *err),
    (node ? SIFT_U64_PTR(make_ands_implicit(node)) : 0))
NODE_CALL(sift_ast_explicit(List *node, uint64 *out, SiftErrBuf *err),
    (node ? SIFT_U64_PTR(make_ands_explicit(node)) : 0))
NODE_CALL(sift_ast_conjunction(void *node, void *other, uint64 *out, SiftErrBuf *err),
    SIFT_U64_PTR(make_andclause(list_make2(node, other))))
NODE_CALL(sift_ast_clauses(Node *node, uint64 *out, SiftErrBuf *err),
    (node == 0 ? 0 : SIFT_U64_PTR(IsA(node, BoolExpr) && ((BoolExpr *) node)->boolop == AND_EXPR ? ((BoolExpr *) node)->args : list_make1(node))))
/* `sift_ast_volatile` and `sift_ast_mutable` live in `postgres/ast/fast.c`. */

extern SiftStatus sift_ast_subplans(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus sift_ast_subplans(Node *node, uint64 *out, SiftErrBuf *err) {
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param)) {
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = contain_subplans(node);
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_CALL(sift_ast_raises(Node *node, uint64 *out, SiftErrBuf *err),
    agg_node_may_raise(node))
NODE_CALL(sift_ast_quiet(Node *node, uint64 *out, SiftErrBuf *err),
    agg_node_quiet(node))
NODE_CALL(sift_ast_extern_param(Node *node, uint64 *out, SiftErrBuf *err),
    agg_query_has_extern_param(node))
NODE_READ(sift_ast_tag(const Node *node),
    (uint64) sift_pg_node_tag_code(node))
NODE_READ(sift_ast_var_info(const Var *node),
    ((uint64) (uint16) node->varno |
    ((uint64) (uint16) node->varattno << 16) |
    ((uint64) (uint16) node->varlevelsup << 32) |
    ((uint64) bms_is_empty(node->varnullingrels) << 48)))
NODE_READ(sift_ast_var_type(const Var *node),
    node->vartype)
NODE_READ(sift_ast_var_collation(const Var *node),
    node->varcollid)
NODE_READ(sift_ast_const_info(const Const *node),
    ((uint64) node->consttype |
    ((uint64) node->constisnull << 32)))
NODE_READ(sift_ast_const_int(const Const *node),
    (uint64) (node->consttype == INT2OID ? (int64) DatumGetInt16(node->constvalue) : node->consttype == INT4OID ? (int64) DatumGetInt32(node->constvalue) : DatumGetInt64(node->constvalue)))
NODE_READ(sift_ast_operator(const OpExpr *node),
    ((uint64) node->opno |
    ((uint64) node->opfuncid << 32)))
NODE_READ(sift_ast_op_args(const OpExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_op_collation(const OpExpr *node),
    node->inputcollid)
extern SiftStatus sift_ast_opcode(const OpExpr *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_opcode(const OpExpr *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (node->opfuncid != InvalidOid)
	{
		*out = node->opfuncid;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = get_opcode(node->opno);
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_READ(sift_ast_function(const FuncExpr *node),
    ((uint64) node->funcid |
    ((uint64) node->funcretset << 32)))
NODE_READ(sift_ast_func_args(const FuncExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_func_collation(const FuncExpr *node),
    node->inputcollid)
NODE_READ(sift_ast_result_type(const FuncExpr *node),
    node->funcresulttype)
NODE_READ(sift_ast_bool_kind(const BoolExpr *node),
    (uint64) node->boolop)
NODE_READ(sift_ast_bool_args(const BoolExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_null_test(const NullTest *node),
    ((uint64) node->nulltesttype |
    ((uint64) node->argisrow << 8)))
NODE_READ(sift_ast_null_arg(const NullTest *node),
    SIFT_U64_PTR(node->arg))
NODE_READ(sift_ast_agg_info(const Aggref *node),
    ((uint64) node->aggfnoid |
    ((uint64) node->aggtype << 32)))
NODE_READ(sift_ast_agg_args(const Aggref *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_agg_filter(const Aggref *node),
    SIFT_U64_PTR(node->aggfilter))
NODE_READ(sift_ast_agg_flags(const Aggref *node),
    ((uint64) (uint8) node->aggkind |
    ((uint64) node->aggstar << 8) |
    ((uint64) node->aggvariadic << 9) |
    ((uint64) (node->aggorder != NIL) << 10) |
    ((uint64) (node->aggdistinct != NIL) << 11)))
NODE_READ(sift_ast_case_arg(const CaseExpr *node),
    SIFT_U64_PTR(node->arg))
NODE_READ(sift_ast_case_arms(const CaseExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_case_default(const CaseExpr *node),
    SIFT_U64_PTR(node->defresult))
NODE_READ(sift_ast_case_type(const CaseExpr *node),
    ((uint64) node->casetype |
    ((uint64) node->casecollid << 32)))
NODE_READ(sift_ast_when_expr(const CaseWhen *node),
    SIFT_U64_PTR(node->expr))
NODE_READ(sift_ast_when_result(const CaseWhen *node),
    SIFT_U64_PTR(node->result))
NODE_READ(sift_ast_target_expr(const TargetEntry *node),
    SIFT_U64_PTR(node->expr))
NODE_READ(sift_ast_target_info(const TargetEntry *node),
    ((uint64) node->resjunk |
    ((uint64) node->ressortgroupref << 1) |
    ((uint64) (uint16) node->resno << 33)))
NODE_READ(sift_ast_param(const Param *node),
    ((uint64) node->paramkind |
    ((uint64) (uint16) node->paramid << 8) |
    ((uint64) node->paramtype << 32)))
NODE_READ(sift_ast_link_type(const SubLink *node),
    (uint64) node->subLinkType)
NODE_READ(sift_ast_subselect(const SubLink *node),
    SIFT_U64_PTR(node->subselect))
NODE_READ(sift_ast_link_test(const SubLink *node),
    SIFT_U64_PTR(node->testexpr))
NODE_READ(sift_ast_rtable(const Query *node),
    SIFT_U64_PTR(node->rtable))
NODE_READ(sift_ast_targets(const Query *node),
    SIFT_U64_PTR(node->targetList))
NODE_READ(sift_ast_fromlist(const Query *node),
    (node->jointree ? SIFT_U64_PTR(node->jointree->fromlist) : 0))
NODE_READ(sift_ast_quals(const Query *node),
    (node->jointree ? SIFT_U64_PTR(node->jointree->quals) : 0))
NODE_READ(sift_ast_windows(const Query *node),
    SIFT_U64_PTR(node->windowClause))
NODE_READ(sift_ast_distinct(const Query *node),
    SIFT_U64_PTR(node->distinctClause))
NODE_READ(sift_ast_sort(const Query *node),
    SIFT_U64_PTR(node->sortClause))
NODE_READ(sift_ast_groups(const Query *node),
    SIFT_U64_PTR(node->groupClause))
NODE_READ(sift_ast_limit(const Query *node),
    SIFT_U64_PTR(node->limitCount))
NODE_READ(sift_ast_query_flags(const Query *node),
    ((uint64) (node->commandType == CMD_SELECT) |
    ((uint64) (node->jointree != NULL) << 1) |
    ((uint64) node->hasWindowFuncs << 2) |
    ((uint64) node->hasAggs << 3) |
    ((uint64) node->hasSubLinks << 4) |
    ((uint64) (node->rowMarks != NIL) << 5) |
    ((uint64) node->hasDistinctOn << 6) |
    ((uint64) node->hasTargetSRFs << 7) |
    ((uint64) (node->limitOption == LIMIT_OPTION_WITH_TIES) << 8) |
    ((uint64) (node->setOperations != NULL) << 9) |
    ((uint64) (node->groupingSets != NIL) << 10) |
    ((uint64) node->hasRecursive << 11) |
    ((uint64) (node->cteList != NIL) << 12) |
    ((uint64) (node->limitOffset != NULL) << 13) |
    ((uint64) (node->havingQual != NULL) << 14) |
    ((uint64) node->hasForUpdate << 15)))
NODE_READ(sift_ast_rte(const Query *node, Oid other),
    SIFT_U64_PTR(rt_fetch(other, node->rtable)))
extern SiftStatus sift_ast_rte_flags(const RangeTblEntry *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_rte_flags(const RangeTblEntry *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;
	uint64		base = ((uint64) node->rtekind |
						((uint64) (uint8) node->relkind << 8) |
						((uint64) node->inh << 16) |
						((uint64) (node->securityQuals != NIL) << 17) |
						((uint64) (node->tablesample != NULL) << 18) |
						((uint64) node->lateral << 19));

	if (!node->inh || !OidIsValid(node->relid))
	{
		*out = base;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = base | ((uint64) has_subclass(node->relid) << 20);
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_READ(sift_ast_relid(const RangeTblEntry *node),
    node->relid)
NODE_READ(sift_ast_subquery(const RangeTblEntry *node),
    SIFT_U64_PTR(node->subquery))
NODE_READ(sift_ast_rtindex(const RangeTblRef *node),
    node->rtindex)
NODE_READ(sift_ast_join_type(const JoinExpr *node),
    node->jointype)
NODE_READ(sift_ast_join_left(const JoinExpr *node),
    SIFT_U64_PTR(node->larg))
NODE_READ(sift_ast_join_right(const JoinExpr *node),
    SIFT_U64_PTR(node->rarg))
NODE_READ(sift_ast_partition(const WindowClause *node),
    SIFT_U64_PTR(node->partitionClause))
NODE_READ(sift_ast_order(const WindowClause *node),
    SIFT_U64_PTR(node->orderClause))
NODE_READ(sift_ast_frame(const WindowClause *node),
    (node->winref |
    ((uint64) (node->frameOptions == FRAMEOPTION_DEFAULTS) << 32)))
NODE_CALL(sift_ast_sort_expr(SortGroupClause *node, List *other, uint64 *out, SiftErrBuf *err),
    SIFT_U64_PTR(get_sortgroupclause_expr(node, other)))
NODE_READ(sift_ast_has_sortref(Oid id, List *other),
    (get_sortgroupref_clause_noerr(id, other) != NULL))
NODE_READ(sift_ast_sortref(const SortGroupClause *node),
    node->tleSortGroupRef)
NODE_READ(sift_ast_window(const WindowFunc *node),
    ((uint64) node->winfnoid |
    ((uint64) (node->aggfilter != NULL) << 32) |
    ((uint64) node->winref << 33)))
NODE_READ(sift_ast_window_args(const WindowFunc *node),
    SIFT_U64_PTR(node->args))
NODE_CALL(sift_ast_builtin(Oid id, uint64 *out, SiftErrBuf *err),
    (get_func_namespace(id) == PG_CATALOG_NAMESPACE))
NODE_CALL(sift_ast_aggregate_name(Oid id, uint64 *out, SiftErrBuf *err),
    aggregate_name(id))
NODE_CALL(sift_ast_arithmetic(Oid id, uint64 *out, SiftErrBuf *err),
    arithmetic_name(id))
NODE_CALL(sift_ast_strict(Oid id, uint64 *out, SiftErrBuf *err),
    op_strict(id))
typedef struct AstMergeCache
{
	Oid			op;
	Oid			other;
	uint8		val;
} AstMergeCache;
static AstMergeCache ast_merge_cache[256];

extern SiftStatus sift_ast_mergeable(Oid id, Oid other, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_mergeable(Oid id, Oid other, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (id != InvalidOid && id < FirstNormalObjectId && other < FirstNormalObjectId)
	{
		AstMergeCache *c = &ast_merge_cache[(id ^ (other * 31u)) & 255];

		if (c->op == id && c->other == other)
		{
			*out = c->val;
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, st)
		{
			bool		m = op_mergejoinable(id, other);

			c->op = id;
			c->other = other;
			c->val = (uint8) m;
			*out = m;
		}
		SIFT_HOST_CATCH();
		return st;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = op_mergejoinable(id, other);
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_CALL(sift_ast_typlen(Oid id, uint64 *out, SiftErrBuf *err),
    (uint64) (int64) get_typlen(id))
NODE_CALL(sift_ast_array_type(Oid id, uint64 *out, SiftErrBuf *err),
    get_array_type(id))
typedef struct AstTypeFlagCache
{
	Oid			oid;
	uint8		flags;
} AstTypeFlagCache;
static AstTypeFlagCache ast_type_flag_cache[256];

extern SiftStatus sift_ast_type_flags(Oid id, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_type_flags(Oid id, uint64 *out, SiftErrBuf *err)
{
	SiftStatus	st;

	if (id != InvalidOid && id < FirstNormalObjectId)
	{
		AstTypeFlagCache *c = &ast_type_flag_cache[id & 255];

		if (c->oid == id)
		{
			*out = c->flags;
			return SIFT_STATUS_OK;
		}
		SIFT_HOST_TRY(err, st)
		{
			uint8		fl = (uint8) ((type_is_array(id) ? 1 : 0) | (type_is_rowtype(id) ? 2 : 0));

			c->oid = id;
			c->flags = fl;
			*out = fl;
		}
		SIFT_HOST_CATCH();
		return st;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = ((uint64) type_is_array(id) | ((uint64) type_is_rowtype(id) << 1));
	}
	SIFT_HOST_CATCH();
	return st;
}
NODE_CALL(sift_ast_byte_equal(Oid id, uint64 *out, SiftErrBuf *err),
    sift_text_bytes_equal(id))
NODE_CALL(sift_ast_image_equal(Oid id, Oid other, uint64 *out, SiftErrBuf *err),
    agg_type_equal_image(id, other))
NODE_CALL(sift_ast_type_class(Oid id, uint64 *out, SiftErrBuf *err),
    (uint64) sift_agg_class(id))
NODE_CALL(sift_ast_element_type(Oid id, uint64 *out, SiftErrBuf *err),
    get_element_type(id))
NODE_CALL(sift_ast_commutator(Oid id, uint64 *out, SiftErrBuf *err),
    get_commutator(id))
NODE_CALL(sift_ast_negator(Oid id, uint64 *out, SiftErrBuf *err),
    get_negator(id))
NODE_CALL(sift_ast_strategy(Oid id, Oid other, uint64 *out, SiftErrBuf *err),
    (uint64) get_op_opfamily_strategy(id, other))
NODE_CALL(sift_ast_deterministic(Oid id, uint64 *out, SiftErrBuf *err),
    (OidIsValid(id) && get_collation_isdeterministic(id)))
NODE_READ(sift_ast_coalesce_args(const CoalesceExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_coalesce_type(const CoalesceExpr *node),
    node->coalescetype)
NODE_READ(sift_ast_scalar_op(const ScalarArrayOpExpr *node),
    ((uint64) node->opno |
    ((uint64) node->useOr << 32)))
NODE_READ(sift_ast_scalar_args(const ScalarArrayOpExpr *node),
    SIFT_U64_PTR(node->args))
NODE_READ(sift_ast_scalar_collation(const ScalarArrayOpExpr *node),
    node->inputcollid)

/* check-memory: allow-allocs statement-scoped leaf primitives only */
#ifdef SIFT_TESTING
#include "core/span.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "postgres/pg_exec_group.h"

static inline uint32 sift_spill_part_of(uint64 hash, uint32 nparts) { return (uint32) (hash >> 32) & (nparts - 1); }

static inline uint32 sift_spill_level_part(uint64 hash, uint32 level, uint32 nparts) {
	const uint64 mixed = level == 0 ? hash : sift_fmix64(hash + (uint64) level * SIFT_FIB64);

	return sift_spill_part_of(mixed, nparts);
}

static uint64
th_keys_hash(const R3TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull)
{
	uint64 hash = 0;
	for (int k = 0; k < h->nkeys; k++)
		out[k] = ExecEvalExpr(keys[k], h->pg_keys->econtext, &isnull[k]),
		hash = sift_fold64(
			hash, (uint64)(isnull[k] ? 0u : DatumGetUInt32(FunctionCall1Coll(&fns[k], h->coll[k], out[k]))));
	return sift_fmix64(hash);
}
static bool
th_can_match(const R3TwoHash *h, const bool *isnull)
{
	for (int k = 0; k < h->nkeys; k++)
		if (isnull[k] && !h->null_safe[k])
			return false;
	return true;
}
static bool
th_spine_eq_raw(const R3TwoHash *h, const R3HashRow *r0, const R3HashRow *r1)
{
	if (r0->hash != r1->hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
		if (r0->isnull[k] || r1->isnull[k]) {
			if (!(h->null_safe[k] && r0->isnull[k] && r1->isnull[k]))
				return false;
		}
		else if (OidIsValid(h->pg_keys->spine_eq[k].fn_oid) &&
				 !DatumGetBool(
					 FunctionCall2Coll(&h->pg_keys->spine_eq[k], h->coll[k], r0->key[k], r1->key[k])))
			return false;
	return true;
}

SiftStatus
sift_pg_th_init(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		List *dim = ptr0, *ck = lsecond(dim), *sk = lthird(dim), *ol = lfourth(dim), *ops = linitial(ol),
			 *colls = lsecond(ol), *ns = lthird(ol);
		R3TwoHash *h = ptr4;
		R3TwoHashPg *pg;
		int nk = list_length(ck);
		{
			MemoryContextSwitchTo(ptr3);
			pg = palloc0(sizeof(R3TwoHashPg));
		}
		{
			h->left = (intVal(linitial(dim)) == TWO_DIM_SPINE_LEFT);
			h->budget = sift_hash_budget();
			h->rows_cx = sift_mem_allocset_create(ptr3, "sift spine rows");
			h->eval_cx = AllocSetContextCreate(ptr3, "sift spine keys", ALLOCSET_SMALL_SIZES);
			h->probe_cx = AllocSetContextCreate(ptr3, "sift spine probe", ALLOCSET_SMALL_SIZES);
		}
		{
			h->nkeys = nk;
			h->pg_keys = pg;
			pg->econtext = ptr2;
			pg->cell_key = palloc(nk * sizeof(ExprState *));
			pg->spine_key = palloc(nk * sizeof(ExprState *));
			pg->eq = palloc0(nk * sizeof(FmgrInfo));
			pg->spine_eq = palloc0(nk * sizeof(FmgrInfo));
			pg->cell_hash = palloc(nk * sizeof(FmgrInfo));
			pg->spine_hash = palloc(nk * sizeof(FmgrInfo));
		}
		{
			h->coll = palloc(nk * sizeof(Oid));
			h->null_safe = palloc(nk * sizeof(bool));
			h->key_len = palloc(nk * sizeof(int16));
			h->key_byval = palloc(nk * sizeof(bool));
			h->spine_typid = palloc(nk * sizeof(Oid));
			h->cell_len = palloc(nk * sizeof(int16));
			h->cell_byval = palloc(nk * sizeof(bool));
			h->probe = palloc(nk * sizeof(Datum));
			h->probe_null = palloc(nk * sizeof(bool));
			h->keys = palloc0(nk * sizeof(Datum));
			h->key_nulls = palloc(nk * sizeof(bool));
		}
		for (int k = 0; k < nk; k++) {
			const Oid o = list_nth_oid(ops, k);
			Oid l, r, req = InvalidOid;
			{
				pg->cell_key[k] = ExecInitExpr(list_nth(ck, k), NULL);
				pg->spine_key[k] = ExecInitExpr(list_nth(sk, k), NULL);
				h->spine_typid[k] = exprType(list_nth(sk, k));
			}
			{
				get_typlenbyval(h->spine_typid[k], &h->key_len[k], &h->key_byval[k]);
				get_typlenbyval(exprType(list_nth(ck, k)), &h->cell_len[k], &h->cell_byval[k]);
			}
			fmgr_info(get_opcode(o), &pg->eq[k]);
			if (get_compatible_hash_operators(o, NULL, &req))
				fmgr_info(get_opcode(req), &pg->spine_eq[k]);
			SIFT_INVARIANT(get_op_hash_functions(o, &l, &r),
						   "an equality of the spine of a two-level aggregate has no hash function");
			{
				fmgr_info(l, &pg->cell_hash[k]);
				fmgr_info(r, &pg->spine_hash[k]);
				h->coll[k] = list_nth_oid(colls, k);
				h->null_safe[k] = (list_nth_int(ns, k) != 0);
			}
		}
		{
			pg->match = ExecInitQual(lfourth(ol), NULL);
			h->has_match = (pg->match != NULL);
			h->slot = MakeSingleTupleTableSlot(ExecGetResultType(ptr1), &TTSOpsMinimalTuple);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

SiftStatus
sift_pg_th_eval_spine(void *ptr0, void *ptr1, void **ptr2, uint64 *value0, uint64 *value1, uint64 *value2,
					  uint64 *value3, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		TupleTableSlot *s = ptr1;
		{
			MemoryContextSwitchTo(h->eval_cx);
			h->pg_keys->econtext->ecxt_outertuple = s;
		}
		{
			(*value0) = th_keys_hash(h, h->pg_keys->spine_key, h->pg_keys->spine_hash, h->keys, h->key_nulls);
			(*value3) = (h->left || th_can_match(h, h->key_nulls));
		}
		if ((*value3)) {
			MinimalTuple mt = ExecCopySlotMinimalTuple(s);
			Size b =
				sizeof(R3HashRow) + mt->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(int64);
			for (int k = 0; k < h->nkeys; k++)
				if (!h->key_nulls[k] && !h->key_byval[k])
					b = add_size(b, datumGetSize(h->keys[k], false, h->key_len[k]));
			{
				(*ptr2) = mt;
				(*value1) = mt->t_len;
				(*value2) = (uint64)b;
			}
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

SiftStatus
sift_pg_th_eq_probe(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const R3TwoHash *h = ptr0;
		const R3HashRow *r = ptr1;
		bool eq = (r->hash == h->probe_hash);
		for (int k = 0; eq && k < h->nkeys; k++)
			eq =
				(h->probe_null[k] || r->isnull[k])
					? (h->null_safe[k] && h->probe_null[k] && r->isnull[k])
					: DatumGetBool(FunctionCall2Coll(&h->pg_keys->eq[k], h->coll[k], h->probe[k], r->key[k]));
		(*value1) = eq;
	); }

static void th_prepare_probe(R3TwoHash *h, TupleTableSlot *slot) {
	MemoryContextReset(h->probe_cx);
	MemoryContextSwitchTo(h->probe_cx);
	h->pg_keys->econtext->ecxt_scantuple = slot;
	h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
}
SiftStatus
sift_pg_th_probe_eval(void *ptr0, void *ptr1, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		th_prepare_probe(h, ptr1);
		for (int k = 0; k < h->nkeys; k++)
			if (!h->probe_null[k] && !h->cell_byval[k])
				h->probe[k] = datumCopy(h->probe[k], false, h->cell_len[k]);
		{
			(*value0) = th_can_match(h, h->probe_null);
			ResetExprContext(h->pg_keys->econtext);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

SiftStatus
sift_pg_th_spill_row(void *ptr0, void *ptr1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		R3TwoHash *h = ptr0;
		const R3HashRow *r = ptr1;
		Size sz = r->tuple->t_len;
		char *at;
		for (int k = 0; k < h->nkeys; k++)
			sz = add_size(sz, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
		if (sz > h->record_cap) {
			h->record = sift_pg_resize_huge(h->cx, h->record, sz);
			h->record_cap = sz;
		}
		{
			memcpy(h->record, r->tuple, r->tuple->t_len);
			at = (char *)h->record + r->tuple->t_len;
		}
		for (int k = 0; k < h->nkeys; k++)
			datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
		sift_spill_put(h->spill, sift_spill_level_part(r->hash, 0, h->nparts), r->hash, h->record, sz);
	); }

SiftStatus sift_pg_th_put_cell(void *ptr0, void *ptr1, SiftErrBuf *err) {
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		th_prepare_probe(h, ptr1);
		if (th_can_match(h, h->probe_null)) {
			bool sf = false;
			MinimalTuple mt = ExecFetchSlotMinimalTuple(ptr1, &sf);
			MemoryContextSwitchTo(h->cx);
			if (!h->cell_spill)
				h->cell_spill = sift_spill_create(h->cx, h->nparts);
			sift_spill_put(h->cell_spill, sift_spill_level_part(h->probe_hash, 0, h->nparts), h->probe_hash,
						   mt, mt->t_len);
			if (sf)
				pfree(mt);
		}
		ResetExprContext(h->pg_keys->econtext);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

SiftStatus
sift_pg_th_save_row(void *ptr0, void *ptr1, void *ptr2, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		R3HashRow *dst = ptr2;
		Size tlen = (Size)value0;

		{
			MemoryContextSwitchTo(h->rows_cx);
			dst->tuple = palloc(tlen);
			memcpy(dst->tuple, ptr1, tlen);
			dst->key = palloc(h->nkeys * sizeof(Datum));
			dst->isnull = palloc(h->nkeys * sizeof(bool));
		}
		memcpy(dst->isnull, h->key_nulls, h->nkeys * sizeof(bool));
		for (int k = 0; k < h->nkeys; k++)
			dst->key[k] = h->key_nulls[k] ? (Datum)0 : datumCopy(h->keys[k], h->key_byval[k], h->key_len[k]);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

SiftStatus
sift_pg_th_restore_row(void *ptr0, void *ptr1, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		R3HashRow *dst = ptr1;
		Size tlen = ((MinimalTuple)h->buf)->t_len;
		char *at = (char *)h->buf + tlen;
		{
			MemoryContextSwitchTo(h->rows_cx);
			dst->tuple = palloc(tlen);
			memcpy(dst->tuple, h->buf, tlen);
			dst->key = palloc(h->nkeys * sizeof(Datum));
			dst->isnull = palloc(h->nkeys * sizeof(bool));
		}
		{
			dst->hash = value0;
			dst->matched = false;
			dst->next = -1;
		}
		for (int k = 0; k < h->nkeys; k++)
			dst->key[k] = datumRestore(&at, &dst->isnull[k]);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}
SiftStatus sift_pg_th_eq_spine(void *ptr0, void *ptr1, void *ptr2, uint64 *value1, SiftErrBuf *err) { SIFT_LEAF_TRY((*value1) = th_spine_eq_raw(ptr0, ptr1, ptr2)); }
SiftStatus sift_pg_th_eq_match(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((R3TwoHash *)ptr0)->pg_keys->econtext->ecxt_outertuple =
			ExecStoreMinimalTuple(ptr1, ((R3TwoHash *)ptr0)->slot, false);
		(*value1) = ExecQual(((R3TwoHash *)ptr0)->pg_keys->match, ((R3TwoHash *)ptr0)->pg_keys->econtext);
		ResetExprContext(((R3TwoHash *)ptr0)->pg_keys->econtext);
	); }

SiftStatus sift_pg_tf_put_strview(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_result_put(TEXTOID, ptr0, (uint16)value0, datumCopy((Datum)value1, false, -1))); }
SiftStatus sift_pg_tf_eval_expr(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value0, uint64 *value1, uint64 *value2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool nl = false;
		if (ptr1) {
			(void)(((ExprContext *)ptr0)->ecxt_scantuple = ptr1);
		}
		else {
			(void)0;
		}
		if ((ptr2 || ptr1)) {
			(void)(((ExprContext *)ptr0)->ecxt_outertuple = ptr2);
		}
		else {
			(void)0;
		}
		(*value1) = (uint64)ExecEvalExpr(ptr3, ptr0, &nl);
		(*value2) = nl;
		if (value0) {
			ResetExprContext((ExprContext *)ptr0);
		}
	); }

SiftStatus sift_pg_tf_slot_getattr(int64 num0, void *ptr0, uint64 *value0, uint64 *value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool nl = false;
		(*value0) = (uint64)slot_getattr(ptr0, (int)num0, &nl);
		(*value1) = nl;
	); }
