/*
 * agg/scope/ast_int.h - shared AST, RTE, and predicate helpers for src/agg/scope/.
 */
#ifndef SIFT_AGG_SCOPE_AST_INT_H
#define SIFT_AGG_SCOPE_AST_INT_H

#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/lsyscache.h"

#include "agg/scope/scope.h"

static inline bool
scope_is_int_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static inline bool
scope_is_var_att(const Node *n, int varno, AttrNumber attno)
{
	n = sift_strip_relabel((Node *) n);
	return n != NULL && IsA(n, Var) &&
		((const Var *) n)->varno == varno &&
		((const Var *) n)->varattno == attno &&
		((const Var *) n)->varlevelsup == 0;
}

static inline bool
scope_is_not_null(const Node *c, int varno, AttrNumber attno)
{
	return IsA(c, NullTest) &&
		((const NullTest *) c)->nulltesttype == IS_NOT_NULL &&
		!((const NullTest *) c)->argisrow &&
		scope_is_var_att((const Node *) ((const NullTest *) c)->arg, varno, attno);
}

static inline bool
scope_is_int_eq_op(const OpExpr *op)
{
	return list_length(op->args) == 2 &&
		scope_is_int_type(exprType(linitial(op->args))) &&
		scope_is_int_type(exprType(lsecond(op->args))) &&
		get_op_opfamily_strategy(op->opno, INTEGER_BTREE_FAM_OID) == BTEqualStrategyNumber;
}

extern const Node *scope_any_sublink_lhs(const SubLink *sl);
extern bool scope_plain_rel_rte(const Query *q, int rtindex, Oid expected_rel);
extern bool scope_plain_select(const Query *q, bool allow_sublinks, bool allow_distinct);
extern bool scope_only_varno(const Node *c, int varno);
extern List *scope_strip_pred_nn(List *pred, int varno, AttrNumber a1, AttrNumber a2);
extern bool scope_pred_exact(List *pred, List *clauses, int varno,
							 AttrNumber nn1, AttrNumber nn2,
							 Node **extra_out, List **missing_out);

#endif
