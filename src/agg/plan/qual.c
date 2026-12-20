/*
 * agg/plan/qual.c - the WHERE clauses of a Sift Aggregate statement: the quals of the index scan (a comparison, an IN list or a null test of one column with a constant or a parameter) and
 * the test that the index holds every row the statement reads.
 */
/* check-memory: allow-allocs every list here follows the quals of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_operator_d.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parse_coerce.h"
#include "rewrite/rewriteManip.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "core/opclass.h"

#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/qual/bqual.h"
#include "agg/qual/contains.h"
#include "agg/qual/pg.h"
#include "agg/qual/qual.h"
#include "agg/refuse.h"
#include "agg/scope/marker.h"
#include "agg/unnest/array_len.h"
#include "agg/unnest/jsonb.h"
#include "col/am/preds.h"
#include "col/col.h"
#include "core/store/table_qual.h"

/* an expression of constants and stable functions: its value is the same for the whole scan, which reads it when it starts */
static bool
stable_operand(const Node *n)
{
	return !IsA(n, Const) && !IsA(n, Param) && !contain_var_clause((Node *) n) && !contain_volatile_functions((Node *) n) && !contain_subplans((Node *) n) &&
		!expression_returns_set((Node *) n) && !agg_node_has_extern_param((Node *) n);
}

/*
 * a constant, a parameter, or a stable expression the scan reads when it starts (and again when it is rescanned); in a FILTER clause a constant or $n, which the node binds as a constant
 * before it binds the clause (sift_agg_bind_params)
 */
static bool
operand_usable(const AggPlan *p, const Node *n)
{
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind == PARAM_EXTERN || (!p->in_filter && ((const Param *) n)->paramkind == PARAM_EXEC);
	if (stable_operand(n))
		return !p->in_filter;
	return IsA(n, Const) && !((const Const *) n)->constisnull;
}

static bool
is_operand(const Node *n)
{
	return IsA(n, Const) || IsA(n, Param) || stable_operand(n);
}

/* a column of a domain or a binary-compatible relabel, which the operator reads through a relabeling */
static Node *
domain_column(Node *n)
{
	const RelabelType *r = (const RelabelType *) n;
	Oid			base;

	if (!IsA(n, RelabelType) || !IsA(r->arg, Var))
		return n;
	base = sift_base_type(exprType((Node *) r->arg));
	return (base == r->resulttype || IsBinaryCoercible(base, r->resulttype)) ? (Node *) r->arg : n;
}

/* the column col of the index that e (a column of the relation or an expression the index stores) is read from */
static Expr *
index_var(const Expr *e, int col)
{
	const bool	json = IsA(e, Var) && sift_agg_vatt_is_json(((const Var *) e)->varattno);

	return (Expr *) makeVar(INDEX_VAR, json ? ((const Var *) e)->varattno : col + 1, sift_base_type(exprType((const Node *) e)), exprTypmod((const Node *) e),
							exprCollation((const Node *) e), 0);
}

/* the operator family the comparisons of the column are of: what a key of a document reads as is a text or a float8 */
static Oid
col_opfamily(const AggPlan *p, const SiftAggCol *col)
{
	return col->jleaf > 0 ? get_opclass_family(sift_default_btree_opclass(col->typid)) : sift_agg_plan_opfamily(p, col->attno);
}

/*
 * A numeric column of an index decides a comparison with a constant of its scale range on the scaled integers; a NaN row is decided by the scan (col/f2/scan/verdict.c). A FILTER clause
 * compares the scaled integers of its rows with any constant (agg/filter/pg.c), for a column whose type modifier says the scale its leaf holds
 */
static bool
numeric_exact(const AggPlan *p, int strat, const SiftAggCol *col, const Node *column, const Node *operand)
{
	const int32 typmod = exprTypmod(column);

	if (p->in_filter)
		return typmod >= VARHDRSZ && sift_agg_numeric_typmod_scale(typmod) == col->scale;
	return !p->is_table && strat >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber && IsA(operand, Const) &&
		sift_col_numeric_key_fits(col->scale, ((const Const *) operand)->constvalue);
}

/* The strategy of a comparison of the column with a constant or parameter (a text of a table is no scan key: its leaf holds the cell, which only the batch decides): of the operator class, or, on an index, <> and NOT LIKE '%literal%' (agg/qual/qual.h) that only a scan outside a FILTER clause has; 0: not one the scan decides */
static int
compare_strategy(const AggPlan *p, const OpExpr *q, const SiftAggCol *col, const Node *operand)
{
	const bool	text = sift_agg_class(col->typid) == SAGG_C_TEXT;
	const Oid	family = col_opfamily(p, col);
	const bool	index = !p->is_table;
	int			strat = get_op_opfamily_strategy(q->opno, family);

	if (strat == 0 && (index || !text) && !stable_operand(operand))
		strat = sift_agg_qual_private_strategy(q->opno, family);
	if (text && (p->is_table || !sift_text_bytes_equal(q->inputcollid)))
		return 0;
	if (col->typid == NUMERICOID && !numeric_exact(p, strat, col, domain_column(linitial(q->args)), operand))
		return 0;
	if (p->in_filter && strat > BTMaxStrategyNumber && strat != COL_STRAT_NE)
		return 0;
	switch (strat)
	{
		case BTLessStrategyNumber:
		case BTLessEqualStrategyNumber:
		case BTGreaterEqualStrategyNumber:
		case BTGreaterStrategyNumber:
			return text ? 0 : strat;
		case BTEqualStrategyNumber:
			return strat;
		case COL_STRAT_NE:
			return sift_agg_class(col->typid) == SAGG_C_F64 || (exprType(operand) != col->typid && !sift_int_pair(col->typid, exprType(operand))) ? 0 : strat;
		case COL_STRAT_LIKE:
		case COL_STRAT_NOT_LIKE:
			return index && text && IsA(operand, Const) && sift_agg_qual_like_exact((const Const *) operand) ? strat : 0;
		default:
			return 0;
	}
}

/* a column the scan keys test on the stored rows, or in a FILTER a boolean expression the host stores: not a member of a map, which the scan finds in each row it reads */
static bool
key_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *col)
{
	return (sift_agg_plan_column(p, e, numeric_ok, col) && (col->jmember == 0 || p->in_filter)) ||
		(p->in_filter && exprType((const Node *) e) == BOOLOID && sift_agg_plan_expr_column(p, e, col));
}

/*
 * Normalize constant cross-type date <-> timestamp comparisons into exact same-type bounds using xtime_bound().
 * timestamptz is left untouched here because its conversion depends on the session TimeZone (STABLE, not IMMUTABLE),
 * so folding it at plan time would produce wrong results for cached plans executed under another TimeZone.
 */
static void
normalize_xtime_compare(Oid coltype, Oid opfamily, int strat, OpExpr *q)
{
	const Node *r = lsecond(q->args);
	const Const *c;
	Oid			rtype,
				opno;
	int64		v = 0;
	int			rc;
	Const	   *nc;

	if (!IsA(r, Const) || ((const Const *) r)->constisnull)
		return;
	c = (const Const *) r;
	rtype = sift_base_type(c->consttype);
	if (!((coltype == DATEOID && rtype == TIMESTAMPOID) || (coltype == TIMESTAMPOID && rtype == DATEOID)))
		return;
	rc = xtime_bound(coltype, rtype, c->constvalue, &strat, &v);
	if (rc == 3)
	{
		strat = BTLessStrategyNumber;
		v = coltype == DATEOID ? (int64) DATEVAL_NOBEGIN : DT_NOBEGIN;
	}
	else if (rc != 1)
		return;
	opno = get_opfamily_member(opfamily, coltype, coltype, strat);
	if (!OidIsValid(opno))
		return;
	nc = coltype == DATEOID
		? makeConst(DATEOID, -1, InvalidOid, sizeof(DateADT), DateADTGetDatum((DateADT) v), false, true)
		: makeConst(TIMESTAMPOID, -1, InvalidOid, sizeof(Timestamp), TimestampGetDatum((Timestamp) v), false, FLOAT8PASSBYVAL);
	q->opno = opno;
	q->opfuncid = get_opcode(opno);
	lsecond(q->args) = nc;
}

static Expr *
qual_compare(AggPlan *p, OpExpr *op)
{
	Node	   *l,
			   *r;
	OpExpr	   *q = copyObject(op);
	SiftAggCol	col;
	int			strat;

	if (list_length(op->args) != 2)
		return NULL;
	l = domain_column(linitial(q->args));
	r = domain_column(lsecond(q->args));
	if (IsA(r, Var) && is_operand(l))
	{
		Node	   *t = l;

		q->opno = get_commutator(q->opno);
		if (!OidIsValid(q->opno))
			return NULL;
		l = r;
		r = t;
		q->args = list_make2(l, r);
	}
	if (!key_column(p, (Expr *) l, true, &col) || !operand_usable(p, r) || (strat = compare_strategy(p, q, &col, r)) == 0 ||
		(p->is_table && !p->in_filter && !sift_store_table_operand_exact(col.typid, col.scale, r, strat == BTEqualStrategyNumber)))
		return NULL;
	linitial(q->args) = index_var((Expr *) l, col.attno - 1);
	q->opfuncid = get_opcode(q->opno);
	normalize_xtime_compare(col.typid, col_opfamily(p, &col), strat, q);
	return (Expr *) q;
}

/*
 * the array of an IN list: a constant; $n of the WHERE of an unnest, which the node binds to the value of its execution before it reads (sift_agg_bind_params); or, on an index,
 * any other parameter, stable expression or list of the values of the outer row of a LATERAL probe, a runtime key the scan evaluates when it starts (and again when it is rescanned)
 */
static bool
in_array_usable(const AggPlan *p, const Node *arr)
{
	if (IsA(arr, Const))
		return !((const Const *) arr)->constisnull;
	if (p->is_table)
		return IsA(arr, Param) && ((const Param *) arr)->paramkind == PARAM_EXTERN;
	if (IsA(arr, Param) && p->xseed != NULL && p->xseed->unnest)
		return ((const Param *) arr)->paramkind == PARAM_EXTERN && !p->in_filter;
	return operand_usable(p, arr);
}

static Expr *
qual_in_list(AggPlan *p, ScalarArrayOpExpr *sa)
{
	ScalarArrayOpExpr *q = copyObject(sa);
	SiftAggCol	col;

	if ((!sa->useOr && !p->in_filter) || (p->index != NULL && !p->index->amsearcharray) || list_length(sa->args) != 2 || !in_array_usable(p, lsecond(sa->args)) ||
		!key_column(p, (Expr *) domain_column(linitial(sa->args)), p->in_filter, &col) || sift_agg_class(col.typid) == SAGG_C_F64 ||
		(col.typid == NUMERICOID && !numeric_exact(p, BTEqualStrategyNumber, &col, domain_column(linitial(sa->args)), lsecond(sa->args))) ||
		(!p->in_filter && xtime_pair(col.typid, sift_base_type(get_element_type(sift_base_type(exprType(lsecond(sa->args))))))) ||
		get_op_opfamily_strategy(sa->useOr ? sa->opno : get_negator(sa->opno), col_opfamily(p, &col)) != BTEqualStrategyNumber ||
		(sift_agg_class(col.typid) == SAGG_C_TEXT && (p->is_table || !sift_text_bytes_equal(sa->inputcollid))))
		return NULL;
	linitial(q->args) = index_var((Expr *) domain_column(linitial(sa->args)), col.attno - 1);
	return (Expr *) q;
}

/* the leaf "<doc>#present" of the column att of the index or the table, true where the document is not SQL NULL, which a scan key IS [NOT] NULL of the document reads (col/am/preds.c); -1: none */
static int
present_leaf(const AggPlan *p, int att)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	const SiftColSchema *sch = p->colrel != NULL ? p->colrel->schema : sift_agg_rel_leaves(&rel);

	for (int c = 0; c < sch->ncols; c++)
		if (sch->cols[c].attno == att && sift_col_def_is_present(&sch->cols[c]))
			return c;
	return -1;
}

/* IS [NOT] NULL of a document is the test of its presence leaf (SiftJsonbOps.doc_presence); an unnest reads it beside the elements where it reads documents as the heap does */
static bool
doc_presence_ok(const AggPlan *p)
{
	const SiftJsonbOps *j = p->ops->jsonb;

	return j != NULL && j->doc_presence && (j->exact_values || p->xseed == NULL || !p->xseed->unnest);
}

Var *
sift_agg_doc_present_var(const AggPlan *p, const Expr *doc, int *att)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	int			leaf;

	if ((!p->is_table && p->colrel == NULL) || !doc_presence_ok(p) || !sift_agg_json_doc_att(&rel, doc, att) || (leaf = present_leaf(p, *att)) < 0)
		return NULL;
	return makeVar(p->rel->relid, SIFT_AGG_JHELD_VATT + leaf, INT8OID, -1, InvalidOid, 0);
}

/*
 * IS [NOT] NULL of a shredded document (or of its presence leaf leaf, which the tests of a document name), to a format that tests it on the presence leaf (SiftJsonbOps.doc_presence): of a WHERE, a scan key of the
 * column att of the index, which its presence leaf decides; of a FILTER, the test of the value the presence leaf holds, which the scan reads as a column
 */
static Expr *
present_null_test(AggPlan *p, NullTest *nt, int att, int leaf)
{
	NullTest   *q = copyObject(nt);
	Var		   *present = makeVar(p->rel->relid, SIFT_AGG_JHELD_VATT + leaf, INT8OID, -1, InvalidOid, 0);
	SiftAggCol	col;

	if (p->in_filter && !key_column(p, (Expr *) present, false, &col))
		return NULL;
	q->arg = p->in_filter ? index_var((Expr *) present, att - 1) : (Expr *) makeVar(INDEX_VAR, att, JSONBOID, -1, InvalidOid, 0);
	return (Expr *) q;
}

/* the document a NullTest reads, as its column att of the index and its presence leaf; false: the index has no such leaf, or the format tests no document on it */
static bool
doc_present_of(AggPlan *p, const NullTest *nt, int *att, int *leaf)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	const Var  *v = (const Var *) nt->arg;

	if (p->is_table || p->colrel == NULL || !doc_presence_ok(p) || nt->argisrow || !IsA(v, Var))
		return false;
	if (v->vartype == JSONBOID)
		return sift_agg_json_doc_att(&rel, nt->arg, att) && (*leaf = present_leaf(p, *att)) >= 0;
	*leaf = v->varattno - SIFT_AGG_JHELD_VATT;
	if (v->varattno < SIFT_AGG_JHELD_VATT || *leaf >= p->colrel->schema->ncols || !sift_col_def_is_present(&p->colrel->schema->cols[*leaf]))
		return false;
	*att = p->colrel->schema->cols[*leaf].attno;
	return true;
}

static Expr *
qual_null_test(AggPlan *p, NullTest *nt)
{
	NullTest   *q = copyObject(nt);
	SiftAggCol	col;
	int			att,
				leaf;

	if (doc_present_of(p, nt, &att, &leaf))
		return present_null_test(p, nt, att, leaf);
	if (nt->argisrow)
		return NULL;
	if (IsA(nt->arg, Var) && ((const Var *) nt->arg)->vartype == JSONBOID)
	{
		const Var *v = (const Var *) nt->arg;

		if (!p->is_table || p->ops->jsonb == NULL || !p->ops->jsonb->exact_values || p->in_filter ||
			v->varno != p->rel->relid || v->varlevelsup != 0 || v->varattno < 1 || v->varattno > p->sch.natts)
			return NULL;
		q->arg = index_var(nt->arg, v->varattno - 1);
		return (Expr *) q;
	}
	if (!key_column(p, nt->arg, true, &col))
		return NULL;
	q->arg = index_var(nt->arg, col.attno - 1);
	return (Expr *) q;
}

/* doc ->> 'key' = 'constant' where the batches of the scan are the elements of an unnest, whose quals are evaluated on them and not by an index scan */
static Expr *
qual_json_text(AggPlan *p, OpExpr *op)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);

	return p->xseed != NULL && p->xseed->unnest && !p->is_table ? sift_agg_json_text_qual(&rel, op) : NULL;
}

static bool
has_numeric_var(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Var) && ((Var *) n)->vartype == NUMERICOID) || expression_tree_walker(n, has_numeric_var, context));
}

static Expr *
bool_equals(AggPlan *p, Expr *e, bool value)
{
	return qual_compare(p, (OpExpr *) make_opclause(BooleanEqualOperator, BOOLOID, false, e, (Expr *) makeBoolConst(value, false), InvalidOid, InvalidOid));
}

/*
 * a boolean column or stored expression is its comparison with true; its negation (NOT, or what negate_clause makes of an expression: IS NULL of an IS NOT NULL, the
 * AND of an OR) the comparison with false: NULL keeps no row in either
 */
static Expr *
qual_bool_column(AggPlan *p, Expr *clause)
{
	Expr	   *q;

	if (exprType((Node *) clause) != BOOLOID)
		return NULL;
	if (is_notclause(clause))
		return bool_equals(p, get_notclausearg(clause), false);
	if ((q = bool_equals(p, clause, true)) != NULL || IsA(clause, Var))
		return q;
	return bool_equals(p, (Expr *) negate_clause((Node *) copyObject(clause)), false);
}

Expr *
sift_agg_index_qual(AggPlan *p, Expr *clause)
{
	Expr	   *q;

	/* a table has no scan to decide the rows whose stored value is a NaN in a WHERE clause: PostgreSQL's own comparison of the datums does */
	if (p->is_table && !p->in_filter && has_numeric_var((Node *) clause, NULL))
		return NULL;

	switch (nodeTag(clause))
	{
		case T_OpExpr:
			if ((q = qual_compare(p, (OpExpr *) clause)) != NULL || (q = qual_json_text(p, (OpExpr *) clause)) != NULL)
				return q;
			return qual_bool_column(p, clause);
		case T_ScalarArrayOpExpr:
			return qual_in_list(p, (ScalarArrayOpExpr *) clause);
		case T_NullTest:
			return (q = qual_null_test(p, (NullTest *) clause)) != NULL ? q : qual_bool_column(p, clause);
		default:
			return qual_bool_column(p, clause);
	}
}

/* a qual no scan key says (a column against a column, an OR, a numeric against a constant): the scan runs it over the columns of each batch (agg/qual/bqual.h) */
/* the index qual a batch qual implies, and the key of the lengths of a list it compares: the scan prunes its units by them too */
static void
add_implied_qual(AggPlan *p, Expr *clause, int *imply_idx)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	Expr	   *implied = p->ops == NULL || p->ops->zone == NULL ? NULL : sift_agg_implied_qual(p->root, clause);
	Expr	   *q = implied == NULL ? NULL : sift_agg_index_qual(p, implied);
	List	   *length = p->ops == NULL || p->ops->zone == NULL || sift_agg_plan_unnest_keys(p) ? NIL : sift_agg_json_length_qual(&rel, clause);

	if (q != NULL)
	{
		p->spec.indexqual = lappend(p->spec.indexqual, q);
		(*imply_idx)++;
	}
	if (length != NIL)
	{
		p->spec.jsonqual = lappend(p->spec.jsonqual, length);
		(*imply_idx)++;
	}
}

/*
 * An AlternativeSubPlan of the clause as the sub-plan PostgreSQL's setrefs picks for the rows tested (a correlated EXISTS is also a hashed ANY): the scan keeps the clause in its own data, which
 * setrefs does not visit, so neither sub-plan is marked an unused alternative and dropped
 */
static Node *
chosen_alternatives(Node *n, double *rows)
{
	SubPlan    *best = NULL;

	if (n == NULL || !IsA(n, AlternativeSubPlan))
		return expression_tree_mutator(n, chosen_alternatives, rows);
	foreach_node(SubPlan, sp, ((AlternativeSubPlan *) n)->subplans)
		if (best == NULL || sp->startup_cost + *rows * sp->per_call_cost < best->startup_cost + *rows * best->per_call_cost)
			best = sp;
	return copyObject((Node *) best);
}

static bool
batch_clause(AggPlan *p, Expr *where, bool allow_imply, int *imply_idx, int *bq_stage)
{
	SiftAggInput in = {.indexoid = p->relid,.is_table = p->is_table,.nkeys = p->is_table ? p->sch.natts : 0,.part_att = p->tab_att};
	double		rows = Max(p->rel->tuples, 1.0);
	Expr	   *clause;
	int			st;

	if (!p->batch_ok || contain_volatile_functions((Node *) where))
		return false;
	if (!p->is_table)
		sift_agg_input_init_info(&in, p->index);
	clause = sift_agg_unnest_length_vars(p, sift_agg_doc_nulls_as_presence(p, sift_agg_plan_json_test(p, where, true)));
	clause = (Expr *) chosen_alternatives((Node *) clause, &rows);
	ChangeVarNodes((Node *) clause, p->rel->relid, SIFT_AGG_BQ_RELID, 0);
	if (p->xseed != NULL && p->xseed->unnest)
		foreach_node(Var, var, pull_var_clause((Node *) clause, PVC_RECURSE_PLACEHOLDERS))
			if (var->vartype == JSONBOID)
				return false;
	if ((st = sift_agg_bq_plan_stage(p->root, &in, clause)) < 0)
		return false;
	if (bq_stage != NULL)
		*bq_stage = st;
	p->spec.vqual = lappend(p->spec.vqual, clause);
	if (allow_imply)
		add_implied_qual(p, where, imply_idx);
	return true;
}

static bool
qual_batch(AggPlan *p, RestrictInfo *ri, Expr *clause, bool allow_imply, int *imply_idx, int *bq_stage)
{
	const bool	batch = !sift_agg_text_clause(p->rel, ri) && batch_clause(p, clause, allow_imply, imply_idx, bq_stage);

	if (batch)
		p->batch_quals = lappend(p->batch_quals, ri);
	return batch;
}

/* the clauses of the query imply the predicate of a partial index: every row the query reads is in the index */
bool
sift_agg_index_complete(const AggPlan *p)
{
	List	   *clauses = NIL;

	if (p->index == NULL || p->index->indpred == NIL)
		return true;
	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		clauses = lappend(clauses, ri->clause);
	return predicate_implied_by(p->index->indpred, clauses, false);
}

/* the parameter is a value of a row of an outer query a sub-select reads (PlannerParamItem): evaluating it runs nothing */
static bool
outer_value(PlannerInfo *root, int paramid)
{
	for (PlannerInfo *r = root->parent_root; r != NULL; r = r->parent_root)
		foreach_node(PlannerParamItem, it, r->plan_params)
			if (it->paramId == paramid)
				return true;
	return false;
}

/* an executor parameter that is the output of an InitPlan of the query or of a query above it that may not run at the start of the scan, or of nothing the planner knows (the
 * parameters of the test of a sub-plan are its own outputs) */
static bool
unsafe_initplan_walker(Node *n, PlannerInfo *root)
{
	if (n == NULL)
		return false;
	if (IsA(n, SubPlan))
		return unsafe_initplan_walker((Node *) ((SubPlan *) n)->args, root);
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC)
	{
		for (PlannerInfo *r = root; r != NULL; r = r->parent_root)
			foreach_ptr(SubPlan, sp, r->init_plans)
				if (list_member_int(sp->setParam, ((Param *) n)->paramid))
					return !initplan_ok(r, (Param *) n);
		return !outer_value(root, ((Param *) n)->paramid);
	}
	return expression_tree_walker(n, unsafe_initplan_walker, root);
}

/* a test of the leaves of a document that a WHERE clause is the conjunction of (agg/qual/contains.h): a scan key or a batch qual */
static bool
compile_lowered(AggPlan *p, const List *tests, bool allow_imply, int *imply_idx)
{
	foreach_ptr(Expr, t, tests)
	{
		Expr	   *q = IsA(t, NullTest) ? qual_null_test(p, (NullTest *) t) : NULL;

		if (q != NULL)
			p->spec.indexqual = lappend(p->spec.indexqual, q);
		else if (!batch_clause(p, t, allow_imply, imply_idx, NULL))
			return false;
	}
	return true;
}

/* the tests of the leaves a clause is the conjunction of: of a containment (agg/qual/contains.h), or of the presence of keys and the test of a document that may be NULL (sift_agg_json_vars) */
static List *
lowered_tests(AggPlan *p, const SiftAggRel *rel, Expr *clause)
{
	List	   *tests = sift_agg_contains_quals(rel, clause);
	Expr	   *lowered;

	if (tests != NIL)
		return tests;
	lowered = sift_agg_plan_json_test(p, clause, true);
	return equal(lowered, clause) ? NIL : sift_agg_conjuncts(lowered);
}

/* the tests of the leaves of a clause, or of a containment whose lists of strings the tests of the plan read: the quals of their flags and the tests of the other members */
static bool
compile_tests(AggPlan *p, const SiftAggRel *rel, Expr *clause, bool allow_imply, int *imply_idx)
{
	Expr	   *rest;
	List	   *flags = sift_agg_tests_contains_quals(p, clause, &rest);
	List	   *tests = flags == NIL ? lowered_tests(p, rel, clause) : rest != NULL ? lowered_tests(p, rel, rest) : NIL;

	if (tests == NIL && (flags == NIL || rest != NULL))
		return false;
	p->spec.indexqual = list_concat(p->spec.indexqual, flags);
	return compile_lowered(p, tests, allow_imply, imply_idx);
}

List *
sift_agg_conjuncts(Expr *clause)
{
	List	   *out = NIL;

	if (clause == NULL)
		return NIL;
	check_stack_depth();
	if (!is_andclause(clause))
		return list_make1(clause);
	foreach_ptr(Expr, arg, ((BoolExpr *) clause)->args)
		out = list_concat(out, sift_agg_conjuncts(arg));
	return out;
}

/* the scan of an unnest of a table can read every row again by its address, where the quals of the statement decide it (sift_agg_unnest_where): a clause the executor evaluates alone needs no scan key there */
static bool
heap_decides(const AggPlan *p, const Expr *clause)
{
	return p->is_table && p->xseed != NULL && p->xseed->unnest && !contain_subplans((Node *) clause) &&
		!agg_node_has_param((const Node *) clause);
}

static bool
key_column_qual(const AggPlan *p, const Expr *q)
{
	const Node *arg = IsA(q, NullTest) ? (const Node *) ((const NullTest *) q)->arg :
		IsA(q, OpExpr) ? linitial(((const OpExpr *) q)->args) : IsA(q, ScalarArrayOpExpr) ? linitial(((const ScalarArrayOpExpr *) q)->args) : NULL;

	return p->index != NULL && arg != NULL && IsA(arg, Var) && ((const Var *) arg)->varattno >= 1 && ((const Var *) arg)->varattno <= p->index->nkeycolumns;
}

/* A guarded WHERE can use a native test after its identical, quiet scan restrictions. */
Expr *
sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri)
{
	const CaseExpr *ce = (const CaseExpr *) ri->clause;
	const CaseWhen *when;

	if (!IsA(ce, CaseExpr) || ce->arg != NULL || list_length(ce->args) != 1 ||
		!IsA(ce->defresult, Const) || !((const Const *) ce->defresult)->constisnull)
		return ri->clause;
	when = linitial_node(CaseWhen, ce->args);
	foreach_ptr(Expr, guard, make_ands_implicit(when->expr))
	{
		bool		found = false;

		foreach_node(RestrictInfo, g, rel->baserestrictinfo)
			if (!g->pseudoconstant && g->security_level == ri->security_level && equal(g->clause, guard))
			{
				found = !contain_volatile_functions((Node *) guard) && !agg_planned_qual_may_raise(root, (Node *) guard);
				break;
			}
		if (!found)
			return ri->clause;
	}
	return when->result;
}

/* a clause of the WHERE that is none of the special ones: a scan key, a key of the JSON leaves, a batch qual, tests of the leaves of a document, or one the heap decides */
static bool
compile_clause(AggPlan *p, const SiftAggRel *rel, RestrictInfo *ri, bool allow_imply, int *imply_idx, int *bq_stage)
{
	Expr	   *clause = sift_agg_guarded_qual(p->root, p->rel, ri);
	Expr	   *q = ri->pseudoconstant || p->ops == NULL || p->ops->zone == NULL ? NULL : sift_agg_index_qual(p, clause);

	if (q == NULL && !ri->pseudoconstant)
		q = sift_agg_tests_bool_qual(p, clause);
	List	   *jq = ri->pseudoconstant || q != NULL || heap_decides(p, clause) || (p->is_table && !p->ops->zone->table_json) || sift_agg_plan_unnest_keys(p) ? NIL :
		sift_agg_json_qual(rel, clause);

	if (q != NULL && key_column_qual(p, q))
		p->key_quals = lappend(p->key_quals, ri);
	if (q != NULL)
		p->spec.indexqual = list_concat(p->spec.indexqual, sift_agg_conjuncts(q));
	else if (jq != NIL)
		p->spec.jsonqual = lappend(p->spec.jsonqual, jq);
	else if (qual_batch(p, ri, clause, allow_imply, imply_idx, bq_stage))
		return true;
	else if (heap_decides(p, clause))
		p->heap_rows = true;
	else
		return !ri->pseudoconstant && compile_tests(p, rel, clause, allow_imply, imply_idx);
	return true;
}

/* PostgreSQL tests the pseudo-constant conditions once, before it reads a row (a gating Result): the scan tests them on each row, and a join tests them after the scan, so none may stand beside a condition that may raise */
static bool
gate_raises(PlannerInfo *root, const List *rinfos, bool has_ext)
{
	List	   *clauses = NIL;
	bool		gated = has_ext && root->hasPseudoConstantQuals;

	foreach_node(RestrictInfo, ri, rinfos)
	{
		gated |= ri->pseudoconstant;
		clauses = lappend(clauses, ri->clause);
	}
	return gated && agg_planned_qual_may_raise(root, (Node *) clauses);
}

/* BM25 index-matched clauses run as the search driver (SIFT_BQ_SCAN) before row filters, regardless of @@>'s high SeqScan cost */
static List *
quals_in_order(const AggPlan *p)
{
	List	   *text = NIL,
			   *rest = NIL,
			   *branches;

	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, p->rel->baserestrictinfo))
	{
		if (!ri->pseudoconstant && p->rel->reloptkind == RELOPT_BASEREL &&
			sift_agg_text_match(p->rel, ri, &branches) != NULL)
			text = lappend(text, ri);
		else
			rest = lappend(rest, ri);
	}
	return list_concat(text, rest);
}

/* execution stage range [min_st, max_st] of the clause just compiled into p; imply_idx and batch_only ignore non-raising implied keys added by add_implied_qual */
static void
qual_stage_range(const AggPlan *p, const SiftAggInput *bq_in, int idx_before, int imply_idx, int vq_before, int text_before, bool tid_before, bool batch_only, int bq_stage, int *min_st, int *max_st)
{
	const bool	scan = !batch_only && (list_length(p->spec.indexqual) + list_length(p->spec.jsonqual) - imply_idx > idx_before ||
		list_length(p->text_quals) > text_before || (!tid_before && p->spec.tid_range));
	const int	vq_after = list_length(p->spec.vqual);

	*min_st = scan ? SIFT_BQ_SCAN : SIFT_BQ_HEAP;
	*max_st = scan ? SIFT_BQ_SCAN : SIFT_BQ_HEAP;
	for (int k = vq_before; k < vq_after; k++)
	{
		const int	st = (bq_stage >= 0 && vq_after == vq_before + 1) ? bq_stage :
			sift_agg_bq_clause_stage(bq_in, (const Expr *) list_nth(p->spec.vqual, k));

		*min_st = scan ? SIFT_BQ_SCAN : k == vq_before ? st : Min(*min_st, st);
		*max_st = k == vq_before && !scan ? st : Max(*max_st, st);
	}
}

static const Var *
document_arg(const Expr *clause)
{
	const List *args = IsA(clause, OpExpr) ? ((const OpExpr *) clause)->args :
		IsA(clause, FuncExpr) ? ((const FuncExpr *) clause)->args : NIL;

	foreach_ptr(Node, arg, args)
		if (IsA(arg, Var) && ((const Var *) arg)->vartype == JSONBOID)
			return (const Var *) arg;
	return NULL;
}

bool
sift_agg_compile_quals(AggPlan *p)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);
	SiftAggInput bq_in = {.indexoid = p->relid,.is_table = p->is_table,.nkeys = p->is_table ? p->sch.natts : 0,.part_att = p->tab_att};
	List	   *vars;
	Expr	   *document_batch = NULL;
	bool		batch_fits;
	int			prev_max_stage = -1,
				prev_max_raising = -1;

	p->spec.fact_quals = NIL;
	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		if (!ri->pseudoconstant && bms_is_empty(ri->outer_relids) && bms_equal(ri->clause_relids, p->rel->relids) &&
			!sift_agg_unnest_test_ri(p, ri))
			p->spec.fact_quals = lappend(p->spec.fact_quals, copyObject(ri->clause));
	ChangeVarNodes((Node *) p->spec.fact_quals, p->rel->relid, 1, 0);
	p->spec.marker = NULL;
	p->spec.vqual_ordered = false;
	p->spec.vqual_prune_n = 0;
	p->batch_quals = NIL;
	if (!p->is_table && p->index != NULL)
		sift_agg_input_init_info(&bq_in, p->index);
	if (gate_raises(p->root, p->rel->baserestrictinfo, p->xseed != NULL))
	{
		p->why = AGG_REFUSE_WHERE;
		return false;
	}
	foreach_node(RestrictInfo, ri, quals_in_order(p))
	{
		const int	idx_before = list_length(p->spec.indexqual) + list_length(p->spec.jsonqual),
					vq_before = list_length(p->spec.vqual),
					bq_before = list_length(p->batch_quals),
					text_before = list_length(p->text_quals);
		const bool	tid_before = p->spec.tid_range;
		bool		ri_raises;
		int			imply_idx = 0,
					bq_stage = -1,
					min_st,
					max_st;

		if (unsafe_initplan_walker((Node *) ri->clause, p->root))
			return false;
		if (sift_agg_unnest_test_ri(p, ri))
			continue;
		if (p->index != NULL && p->index->indpred != NIL && predicate_implied_by(list_make1(ri->clause), p->index->indpred, false))
			continue;
		if (sift_agg_marker_take(p, ri))
			min_st = max_st = SIFT_BQ_SCAN;
		else if ((!ri->pseudoconstant && (sift_agg_tid_qual(p, ri) || sift_agg_text_qual(p, ri))) ||
				 compile_clause(p, &rel, ri, prev_max_raising <= SIFT_BQ_SCAN, &imply_idx, &bq_stage))
			qual_stage_range(p, &bq_in, idx_before, imply_idx, vq_before, text_before, tid_before, list_length(p->batch_quals) > bq_before, bq_stage, &min_st, &max_st);
		else
		{
			p->why = AGG_REFUSE_WHERE;
			p->why_at = (Node *) ri->clause;
			return false;
		}
		if (document_batch == NULL && list_length(p->spec.vqual) > vq_before && document_arg(ri->clause) != NULL)
			document_batch = ri->clause;
		ri_raises = !ri->pseudoconstant && agg_planned_qual_may_raise(p->root, (Node *) ri->clause);
		if (min_st < prev_max_raising ||
			(ri_raises && (min_st < prev_max_stage || min_st < max_st ||
						  (prev_max_raising >= SIFT_BQ_VX && max_st > prev_max_raising))))
		{
			if (min_st >= SIFT_BQ_VX && max_st <= SIFT_BQ_PGX && prev_max_stage <= SIFT_BQ_PGX && prev_max_raising <= SIFT_BQ_PGX)
			{
				p->spec.vqual_ordered = true;
				min_st = max_st = Max(prev_max_stage, max_st);
			}
			else
			{
				p->why = AGG_REFUSE_WHERE;
				p->why_at = (Node *) ri->clause;
				return false;
			}
		}
		if (!ri_raises && prev_max_raising < 0)
			p->spec.vqual_prune_n = list_length(p->spec.vqual);
		prev_max_stage = Max(prev_max_stage, max_st);
		if (ri_raises)
			prev_max_raising = Max(prev_max_raising, max_st);
	}
	if (p->spec.vqual_ordered)
	{
		if (document_batch != NULL)
		{
			p->why = AGG_REFUSE_WHERE;
			p->why_at = (Node *) document_batch;
			return false;
		}
		foreach_ptr(Expr, q, p->spec.vqual)
			if (!sift_agg_pgqual_plan_ok(p->root, &bq_in, q))
			{
				p->why = AGG_REFUSE_WHERE;
				p->why_at = (Node *) q;
				return false;
			}
	}
	if (prev_max_raising >= 0 && !p->spec.vqual_ordered && p->spec.vqual != NIL && !sift_agg_bq_vx_stable(&bq_in, p->spec.vqual))
	{
		p->why = AGG_REFUSE_WHERE;
		return false;
	}
	batch_fits = sift_agg_pgexpr_vars((const Expr *) p->spec.vqual, SIFT_AGG_BQ_RELID, 0, &vars);
	list_free_deep(vars);
	if (!batch_fits)
	{
		p->why = AGG_REFUSE_WHERE;
		return false;
	}
	sift_agg_marker_joins(p);
	return sift_agg_compile_text(p) && !(p->spec.tid_range && p->text != NULL);
}
