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
#include "host_pg/ffi_pg.h"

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

static uint64
arithmetic_name(Oid id)
{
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

	if (node == other)
	{
		*out = 1;
		return SIFT_STATUS_OK;
	}
	if (node == NULL || other == NULL || nodeTag(node) != nodeTag(other))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	if (IsA(node, Var))
	{
		const Var *a = (const Var *) node;
		const Var *b = (const Var *) other;

		if (a->varno != b->varno || a->varattno != b->varattno ||
			a->vartype != b->vartype || a->vartypmod != b->vartypmod ||
			a->varcollid != b->varcollid || a->varlevelsup != b->varlevelsup)
		{
			*out = 0;
			return SIFT_STATUS_OK;
		}
		if (a->varnullingrels == b->varnullingrels)
		{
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
NODE_CALL(sift_ast_copy(const Node *node, uint64 *out, SiftErrBuf *err),
    SIFT_U64_PTR(copyObject(node)))
NODE_READ(sift_ast_strip(Node *node),
    SIFT_U64_PTR(sift_strip_relabel(node)))
extern SiftStatus sift_ast_type(const Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_type(const Node *node, uint64 *out, SiftErrBuf *err)
{
    SiftStatus st;

    switch (node ? nodeTag(node) : T_Invalid)
    {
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
extern SiftStatus sift_ast_typmod(const Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_typmod(const Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == NULL)
	{
		*out = (uint64) (int64) -1;
		return SIFT_STATUS_OK;
	}
	switch (nodeTag(node))
	{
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
extern SiftStatus sift_ast_collation(const Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_collation(const Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == NULL)
	{
		*out = InvalidOid;
		return SIFT_STATUS_OK;
	}
	switch (nodeTag(node))
	{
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
NODE_CALL(sift_ast_base_type(Oid id, uint64 *out, SiftErrBuf *err),
    getBaseType(id))
NODE_CALL(sift_ast_implicit(Expr *node, uint64 *out, SiftErrBuf *err),
    (node ? SIFT_U64_PTR(make_ands_implicit(node)) : 0))
NODE_CALL(sift_ast_explicit(List *node, uint64 *out, SiftErrBuf *err),
    (node ? SIFT_U64_PTR(make_ands_explicit(node)) : 0))
NODE_CALL(sift_ast_conjunction(void *node, void *other, uint64 *out, SiftErrBuf *err),
    SIFT_U64_PTR(make_andclause(list_make2(node, other))))
NODE_CALL(sift_ast_clauses(Node *node, uint64 *out, SiftErrBuf *err),
    (node == 0 ? 0 : SIFT_U64_PTR(IsA(node, BoolExpr) && ((BoolExpr *) node)->boolop == AND_EXPR ? ((BoolExpr *) node)->args : list_make1(node))))
extern SiftStatus sift_ast_volatile(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_volatile(Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = contain_volatile_functions(node);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_ast_mutable(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_mutable(Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param))
	{
		*out = 0;
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		*out = contain_mutable_functions(node);
	}
	SIFT_HOST_CATCH();
	return st;
}
extern SiftStatus sift_ast_subplans(Node *node, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ast_subplans(Node *node, uint64 *out, SiftErrBuf *err)
{
	SiftStatus st;

	if (node == NULL || IsA(node, Var) || IsA(node, Const) || IsA(node, Param))
	{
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
NODE_CALL(sift_ast_opcode(const OpExpr *node, uint64 *out, SiftErrBuf *err),
    get_opcode(node->opno))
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
NODE_CALL(sift_ast_rte_flags(const RangeTblEntry *node, uint64 *out, SiftErrBuf *err),
    ((uint64) node->rtekind |
    ((uint64) (uint8) node->relkind << 8) |
    ((uint64) node->inh << 16) |
    ((uint64) (node->securityQuals != NIL) << 17) |
    ((uint64) (node->tablesample != NULL) << 18) |
    ((uint64) node->lateral << 19) |
    ((uint64) (node->inh && OidIsValid(node->relid) && has_subclass(node->relid)) << 20)))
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
NODE_CALL(sift_ast_mergeable(Oid id, Oid other, uint64 *out, SiftErrBuf *err),
    op_mergejoinable(id, other))
NODE_CALL(sift_ast_typlen(Oid id, uint64 *out, SiftErrBuf *err),
    (uint64) (int64) get_typlen(id))
NODE_CALL(sift_ast_array_type(Oid id, uint64 *out, SiftErrBuf *err),
    get_array_type(id))
NODE_CALL(sift_ast_type_flags(Oid id, uint64 *out, SiftErrBuf *err),
    ((uint64) type_is_array(id) |
    ((uint64) type_is_rowtype(id) << 1)))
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
