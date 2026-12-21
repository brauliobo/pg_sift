/*
 * agg/plan/rewrite.c - the rewrites of the planner of Sift Aggregate (agg/plan/rewrite.h).
 */
/* check-memory: allow-allocs every node here follows the expressions of one statement, not the rows of the table */
#include "postgres.h"

#include <float.h>

#include "access/stratnum.h"
#include "access/transam.h"
#include "catalog/namespace.h"
#include "catalog/pg_namespace_d.h"
#include "common/int.h"
#include "mb/pg_wchar.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/pathnode.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"

#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/group/topk.h"
#include "agg/plan/ast.h"
#include "agg/plan/rewrite.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/datum.h"
#include "agg/jsonpath.h"
#include "core/compat.h"

static bool
func_named(Oid funcid, const char *name)
{
	char	   *fname = get_func_name(funcid);

	return fname != NULL && get_func_namespace(funcid) == PG_CATALOG_NAMESPACE && strcmp(fname, name) == 0;
}

/* ---- SUM(x + C) ---- */

/* sum(x + C) or sum(x - C) with x an int2 column and C an int4 constant small enough that x + C cannot overflow int4: x and the delta */
static bool
offset_sum_of(const Aggref *a, const Var **x, int64 *delta)
{
	const OpExpr *op;
	const Const *k;
	const char *fn;

	if (a->aggfnoid == F_SUM_INT2 || !func_named(a->aggfnoid, "sum") || a->aggfilter != NULL || a->aggdistinct != NIL || a->aggorder != NIL || list_length(a->args) != 1)
		return false;
	op = (const OpExpr *) ((const TargetEntry *) linitial(a->args))->expr;
	if (!IsA(op, OpExpr) || list_length(op->args) != 2 || get_opname(op->opno) == NULL)
		return false;
	fn = get_func_name(get_opcode(op->opno));
	if (fn == NULL)
		return false;
	if (strcmp(fn, "int24pl") == 0 && IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Const))
	{
		*x = linitial(op->args);
		k = lsecond(op->args);
		*delta = k->constisnull ? 0 : DatumGetInt32(k->constvalue);
	}
	else if (strcmp(fn, "int42pl") == 0 && IsA(linitial(op->args), Const) && IsA(lsecond(op->args), Var))
	{
		*x = lsecond(op->args);
		k = linitial(op->args);
		*delta = k->constisnull ? 0 : DatumGetInt32(k->constvalue);
	}
	else if (strcmp(fn, "int24mi") == 0 && IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Const))
	{
		*x = linitial(op->args);
		k = lsecond(op->args);
		*delta = k->constisnull ? 0 : -(int64) DatumGetInt32(k->constvalue);
	}
	else
		return false;
	return !k->constisnull && (*x)->vartype == INT2OID && (*x)->varlevelsup == 0 && *delta <= (int64) PG_INT32_MAX - PG_INT16_MAX && *delta >= (int64) PG_INT32_MIN - PG_INT16_MIN;
}

static Oid
int8_op(const char *name)
{
	return OpernameGetOprid(list_make1(makeString((char *) name)), INT8OID, INT8OID);
}

static Expr *
int8_opexpr(const char *name, Expr *l, Expr *r, Oid rettype)
{
	OpExpr	   *e = (OpExpr *) make_opclause(int8_op(name), rettype, false, l, r, InvalidOid, InvalidOid);

	e->opfuncid = get_opcode(e->opno);
	return (Expr *) e;
}

/* CASE WHEN count(x) = 0 THEN NULL ELSE sum(x) + delta * count(x) END, over the aggregates sum(x) and count(x) of an int2 column */
static Node *
collapsed(const Aggref *a, const Var *x, int64 delta)
{
	Aggref	   *sum = copyObject((Aggref *) a),
			   *cnt = copyObject((Aggref *) a);
	CaseWhen   *w = makeNode(CaseWhen);
	CaseExpr   *c = makeNode(CaseExpr);

	sum->aggfnoid = F_SUM_INT2;
	sum->aggargtypes = list_make1_oid(INT2OID);
	sum->args = sift_agg_arg_list((Expr *) copyObject(x));
	sum->aggno = sum->aggtransno = -1;
	cnt->aggno = cnt->aggtransno = -1;
	cnt->aggfnoid = F_COUNT_ANY;
	cnt->aggtype = INT8OID;
	cnt->aggtranstype = INT8OID;
	cnt->aggargtypes = list_make1_oid(INT2OID);
	cnt->args = sift_agg_arg_list((Expr *) copyObject(x));
	w->expr = int8_opexpr("=", (Expr *) copyObject(cnt), (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, true), BOOLOID);
	w->result = (Expr *) makeNullConst(INT8OID, -1, InvalidOid);
	c->casetype = INT8OID;
	c->args = list_make1(w);
	c->defresult = int8_opexpr("+", (Expr *) sum,
							   int8_opexpr("*", (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(delta), false, true), (Expr *) cnt, INT8OID), INT8OID);
	return (Node *) c;
}

static Node *
collapse_mutator(Node *n, void *context)
{
	const Var  *x;
	int64		delta;

	if (n == NULL)
		return NULL;
	if (IsA(n, Aggref) && offset_sum_of((const Aggref *) n, &x, &delta))
		return collapsed((const Aggref *) n, x, delta);
	return expression_tree_mutator(n, collapse_mutator, context);
}

Node *
sift_agg_collapse_offset_sums(Node *expr)
{
	return collapse_mutator(expr, NULL);
}

/* ---- count(x) of every row ---- */

static bool
widen_cast(Oid fn)
{
	return fn == F_INT4_INT2 || fn == F_INT8_INT2 || fn == F_INT8_INT4 ||
		fn == F_INT2_NUMERIC || fn == F_INT4_NUMERIC || fn == F_INT8_NUMERIC || fn == F_FLOAT8_FLOAT4;
}

/* Unwraps strict, error-free 1:1 injective casts/relabels around a Var, preserving NULL iff the Var is NULL. */
static const Var *
injective_var(const Expr *e, bool *mapped)
{
	for (*mapped = false; e != NULL; *mapped = true)
	{
		if (IsA(e, Var))
			return (const Var *) e;
		if (IsA(e, RelabelType))
		{
			const Oid	c = exprCollation((const Node *) e);

			if (OidIsValid(c) && c != exprCollation((const Node *) ((const RelabelType *) e)->arg) && !get_collation_isdeterministic(c))
				return NULL;
			e = ((const RelabelType *) e)->arg;
		}
		else if (IsA(e, FuncExpr) && list_length(((const FuncExpr *) e)->args) == 1 && widen_cast(((const FuncExpr *) e)->funcid))
			e = linitial(((const FuncExpr *) e)->args);
		else if (IsA(e, CoerceViaIO))
		{
			const CoerceViaIO *io = (const CoerceViaIO *) e;
			const Oid	src = exprType((const Node *) io->arg);

			if ((src != INT2OID && src != INT4OID && src != INT8OID && src != UUIDOID) ||
				(io->resulttype != TEXTOID && io->resulttype != VARCHAROID) || (OidIsValid(io->resultcollid) && !get_collation_isdeterministic(io->resultcollid)))
				return NULL;
			e = io->arg;
		}
		else
			return NULL;
	}
	return NULL;
}

static bool
is_rel_var(const Expr *e, Index relid, AttrNumber att, bool *mapped)
{
	const Var  *v = injective_var(e, mapped);

	return v != NULL && v->varlevelsup == 0 && bms_is_empty(v->varnullingrels) && v->varno == relid && v->varattno == att;
}

static bool
fixed_by_restrict(const RelOptInfo *rel, AttrNumber att, Oid opfamily, Oid coll)
{
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		bool		m;
		const Expr *other;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2 || !op_strict(op->opno))
			continue;
		other = is_rel_var(linitial(op->args), rel->relid, att, &m) ? lsecond(op->args) :
			is_rel_var(lsecond(op->args), rel->relid, att, &m) ? linitial(op->args) : NULL;
		if (other == NULL || contain_var_clause((Node *) other) || contain_volatile_functions((Node *) other))
			continue;
		if (!m && OidIsValid(opfamily) && get_op_opfamily_strategy(op->opno, opfamily) == BTEqualStrategyNumber && (!OidIsValid(coll) || op->inputcollid == coll))
			return true;
		if (m && op->opno < FirstNormalObjectId && (op->inputcollid == coll || agg_coll_det(op->inputcollid)) && (op_mergejoinable(op->opno, exprType((const Node *) other)) || op_hashjoinable(op->opno, exprType((const Node *) other))))
			return true;
	}
	return false;
}

static bool
in_all_sets(const List *sets, int ref)
{
	foreach_ptr(List, set, sets)
		if (!list_member_int(set, ref))
			return false;
	return true;
}

static bool
col_fixed(const PlannerInfo *root, const RelOptInfo *rel, AttrNumber att, Oid opfamily, Oid coll, bool nulls_not_distinct)
{
	if (fixed_by_restrict(rel, att, opfamily, coll))
		return true;
	if (root == NULL)
		return false;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		if (ec->ec_has_const && !ec->ec_has_volatile && list_member_oid(ec->ec_opfamilies, opfamily) && (!OidIsValid(coll) || ec->ec_collation == coll))
			foreach_node(EquivalenceMember, em, ec->ec_members)
			{
				bool		m;

				if (!em->em_is_child && bms_equal(em->em_relids, rel->relids) && is_rel_var(em->em_expr, rel->relid, att, &m) && !m)
					return true;
			}
	if (!nulls_not_distinct && !bms_is_member(att, rel->notnullattnums))
		return false;
	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
	{
		const Expr *e = (const Expr *) get_sortgroupclause_expr(sgc, root->parse->targetList);
		bool		m;

		if (is_rel_var(e, rel->relid, att, &m) && in_all_sets(root->parse->groupingSets, (int) sgc->tleSortGroupRef) &&
			((m && (exprCollation((const Node *) e) == coll || agg_coll_det(exprCollation((const Node *) e)))) || (OidIsValid(sgc->eqop) && get_op_opfamily_strategy(sgc->eqop, opfamily) == BTEqualStrategyNumber && (!OidIsValid(coll) || exprCollation((const Node *) e) == coll))))
			return true;
	}
	return false;
}

/* the column of x is a NOT NULL key of a unique index of rel (or composite PK with all other key columns fixed per group): no two rows in a group have its value */
static bool
unique_key(const PlannerInfo *root, const RelOptInfo *rel, const Var *x, bool cast_noncoll, Oid eqop, Oid coll)
{
	if (!bms_is_member(x->varattno, rel->notnullattnums) || !OidIsValid(eqop))
		return false;
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		bool		has_x = false, ok = true;

		if (!ix->unique || !ix->immediate || ix->hypothetical || ix->nkeycolumns < 1 ||
			!(ix->indpred == NIL || (ix->predOK && predicate_implied_by(ix->indpred, extract_actual_clauses(rel->baserestrictinfo, false), false))))
			continue;
		for (int k = 0; k < ix->nkeycolumns && ok; k++)
			ok = ix->indexkeys[k] > 0 && (ix->indexkeys[k] == x->varattno ?
				(has_x = (cast_noncoll && !OidIsValid(ix->indexcollations[k])) ||
					(get_op_opfamily_strategy(eqop, ix->opfamily[k]) == BTEqualStrategyNumber &&
					 (!OidIsValid(ix->indexcollations[k]) || coll == ix->indexcollations[k]))) :
				col_fixed(root, rel, (AttrNumber) ix->indexkeys[k], ix->opfamily[k], ix->indexcollations[k], sift_index_nulls_not_distinct(ix)));
		if (ok && has_x)
			return true;
	}
	return false;
}

bool
sift_agg_count_counts_rows(PlannerInfo *root, const Aggref *a)
{
	const Expr *arg = list_length(a->args) == 1 ? ((const TargetEntry *) linitial(a->args))->expr : NULL;
	bool		mapped = false;
	const Var  *x;
	const RelOptInfo *rel;

	if (arg != NULL && IsA(arg, Const))
		return a->aggdistinct == NIL && !((const Const *) arg)->constisnull;
	x = injective_var(arg, &mapped);
	if (x == NULL || x->varlevelsup != 0 || !bms_is_empty(x->varnullingrels) || a->aggorder != NIL || x->varno >= root->simple_rel_array_size)
		return false;
	if ((rel = root->simple_rel_array[x->varno]) == NULL || rel->rtekind != RTE_RELATION || x->varattno < 0)
		return false;
	if (a->aggdistinct != NIL)
	{
		const SortGroupClause *sgc = list_length(a->aggdistinct) == 1 ? linitial_node(SortGroupClause, a->aggdistinct) : NULL;

		return bms_membership(root->all_baserels) == BMS_SINGLETON && x->varattno > 0 && sgc != NULL &&
			unique_key(root, rel, x, mapped && exprType((const Node *) arg) != x->vartype, sgc->eqop, exprCollation((const Node *) arg));
	}
	return (!mapped && x->varattno == 0) || bms_is_member(x->varattno, rel->notnullattnums);
}

bool
sift_agg_distinct_key_of_row(const Aggref *a, const RelOptInfo *rel)
{
	const Expr *arg0 = list_length(a->args) == 1 ? ((const TargetEntry *) linitial(a->args))->expr : NULL;
	const Expr *arg = arg0;
	const SortGroupClause *sgc = list_length(a->aggdistinct) == 1 ? linitial_node(SortGroupClause, a->aggdistinct) : NULL;
	const Var  *x;

	while (arg != NULL && IsA(arg, RelabelType))
		arg = ((const RelabelType *) arg)->arg;
	x = (const Var *) arg;
	return sgc != NULL && a->aggorder == NIL && x != NULL && IsA(x, Var) && x->varlevelsup == 0 &&
		x->varno == rel->relid && x->varattno > 0 && unique_key(NULL, rel, x, false, sgc->eqop, exprCollation((const Node *) arg0));
}

/* the columns of rel a strict equality of the ON clause of an outer join that nulls it reads: a row the join keeps of rel passed the equality, a row it completes has them NULL */
static Bitmapset *
on_key_columns(const RelOptInfo *rel)
{
	Bitmapset  *cols = NULL;

	foreach_node(RestrictInfo, ri, rel->joininfo)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;

		if (ri->is_pushed_down || bms_is_empty(ri->outer_relids) || bms_is_member(rel->relid, ri->outer_relids) || !IsA(op, OpExpr) || list_length(op->args) != 2 ||
			!op_strict(op->opno) || !op_mergejoinable(op->opno, exprType(linitial(op->args))))
			continue;
		foreach_ptr(Node, arg, op->args)
			if (IsA(arg, Var) && ((const Var *) arg)->varno == rel->relid && ((const Var *) arg)->varattno > 0)
				cols = bms_add_member(cols, ((const Var *) arg)->varattno);
	}
	return cols;
}

List *
sift_agg_count_present_vars(PlannerInfo *root, const Aggref *a)
{
	Var		   *x = list_length(a->args) == 1 ? (Var *) ((const TargetEntry *) linitial(a->args))->expr : NULL;
	const RelOptInfo *rel;
	Bitmapset  *present;
	List	   *vars;
	int			att = 0;

	if (x == NULL || !IsA(x, Var) || x->varlevelsup != 0 || bms_is_empty(x->varnullingrels) || a->aggdistinct != NIL || a->aggorder != NIL ||
		x->varno >= root->simple_rel_array_size || (rel = root->simple_rel_array[x->varno]) == NULL || rel->rtekind != RTE_RELATION || x->varattno < 0)
		return NIL;
	present = bms_union(rel->notnullattnums, on_key_columns(rel));
	if (x->varattno > 0 && !bms_is_member(x->varattno, rel->notnullattnums))
		return NIL;
	vars = x->varattno > 0 ? list_make1(copyObject(x)) : NIL;
	while ((att = bms_next_member(present, att)) > 0)
	{
		Var		   *y = copyObject(x);

		y->varattno = (AttrNumber) att;
		get_atttypetypmodcoll(planner_rt_fetch(rel->relid, root)->relid, y->varattno, &y->vartype, &y->vartypmod, &y->varcollid);
		vars = lappend(vars, y);
	}
	return vars;
}

/* ---- the first key plus a constant ---- */

const Var *
sift_agg_affine_of(const Expr *e, int64 *delta, Oid *type)
{
	const OpExpr *op = (const OpExpr *) e;
	const char *fn;
	const Var  *v;
	const Const *k;
	bool		plus;

	if (!IsA(e, OpExpr) || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Const))
		return NULL;
	fn = get_func_name(get_opcode(op->opno));
	if (fn == NULL || !((plus = strcmp(fn, "int4pl") == 0) || strcmp(fn, "int4mi") == 0 || (plus = strcmp(fn, "int8pl") == 0) || strcmp(fn, "int8mi") == 0))
		return NULL;
	v = linitial(op->args);
	k = lsecond(op->args);
	if (k->constisnull || v->varlevelsup != 0 || (v->vartype != INT4OID && v->vartype != INT8OID) || k->consttype != v->vartype)
		return NULL;
	*type = v->vartype;
	*delta = v->vartype == INT4OID ? DatumGetInt32(k->constvalue) : DatumGetInt64(k->constvalue);
	if (!plus)
	{
		if (*delta == PG_INT64_MIN || (v->vartype == INT4OID && *delta == PG_INT32_MIN))
			return NULL;
		*delta = -*delta;
	}
	return v;
}

void
sift_agg_affine_range(Oid type, int64 delta, int64 *lo, int64 *hi)
{
	const int64 tmin = type == INT4OID ? PG_INT32_MIN : PG_INT64_MIN,
				tmax = type == INT4OID ? PG_INT32_MAX : PG_INT64_MAX;

	if (delta > 0)
		*hi = Min(*hi, tmax - delta);
	else if (delta < 0)
		*lo = Max(*lo, tmin - delta);
}

/* date_trunc(unit, date column)::date (or date_trunc(unit, date::timestamp)::date) for day/week/month/quarter/year */
static bool
date_trunc_date_cast_bin(const SiftAggResolver *rs, const Expr *e, SiftAggCol *src, int64 *stride_us)
{
	const FuncExpr *out = (const FuncExpr *) e;
	const FuncExpr *trunc,
			   *cast;
	int64		us;

	if (!IsA(e, FuncExpr) ||
		(out->funcid != F_DATE_TIMESTAMPTZ && out->funcid != F_DATE_TIMESTAMP) ||
		list_length(out->args) != 1 || !IsA(linitial(out->args), FuncExpr))
		return false;
	trunc = linitial(out->args);
	if (list_length(trunc->args) != 2 || !IsA(linitial(trunc->args), Const) || !IsA(lsecond(trunc->args), FuncExpr))
		return false;
	cast = lsecond(trunc->args);
	if (list_length(cast->args) != 1 ||
		!((out->funcid == F_DATE_TIMESTAMPTZ && trunc->funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ && cast->funcid == F_TIMESTAMPTZ_DATE) ||
		  (out->funcid == F_DATE_TIMESTAMP && trunc->funcid == F_DATE_TRUNC_TEXT_TIMESTAMP && cast->funcid == F_TIMESTAMP_DATE)))
		return false;
	if (!sift_agg_date_trunc_unit(linitial(trunc->args), &us) ||
		us == SIFT_DATEBIN_QUARTER || (us > 0 && us < SIFT_DATEBIN_DAY))
		return false;
	if (!rs->column(rs->ctx, linitial(cast->args), false, src) || src->typid != DATEOID)
		return false;
	*stride_us = us;
	return true;
}

bool
sift_agg_date_trunc_bin(const SiftAggResolver *rs, const Expr *e, SiftAggCol *src, int64 *stride_us, bool *date_source)
{
	const Expr *arg;

	if (date_trunc_date_cast_bin(rs, e, src, stride_us))
	{
		*date_source = true;
		return true;
	}
	arg = sift_agg_date_trunc_source((const Expr *) sift_agg_strip_zero_interval((const Node *) e), stride_us);
	if (arg == NULL || !rs->column(rs->ctx, arg, false, src))
		return false;
	*date_source = src->typid == DATEOID;
	src->typid = exprType((const Node *) e);
	return true;
}

/* ---- + - * of float8 ---- */

typedef struct Arith
{
	const SiftAggResolver *rs;
	SiftAggDerive *d;
	int			ncols;			/* the columns so far: the source and the conditions */
	int			ntok;
	bool		has_const;
	int			depth;
	int			max_depth;
} Arith;

static bool
arith_token(Arith *a, uint8 tok)
{
	if (a->ntok >= sift_limit(arith_tokens, SIFT_ARITH_MAX_TOKENS))
		return false;
	a->d->cval[a->ntok / 8] |= (int64) tok << (8 * (a->ntok % 8));
	a->ntok++;
	return true;
}

static SiftAggCol *
arith_slot(Arith *a, int i)
{
	return i == 0 ? &a->d->src : &a->d->cond[i - 1];
}

static bool
arith_col(Arith *a, const Expr *e)
{
	SiftAggCol	col;
	int			at;

	if (!a->rs->column(a->rs->ctx, e, false, &col) || (col.typid != FLOAT8OID && col.typid != INT2OID && col.typid != INT4OID && col.typid != INT8OID))
		return false;
	for (at = 0; at < a->ncols; at++)
		if (memcmp(arith_slot(a, at), &col, sizeof(col)) == 0)
			break;
	if (at == a->ncols)
	{
		if (a->ncols >= sift_limit(agg_case_conds, SIFT_AGG_MAX_CASE) + 1)
			return false;
		*arith_slot(a, a->ncols++) = col;
	}
	return ++a->depth <= sift_limit(arith_stack, SIFT_ARITH_MAX_STACK) && arith_token(a, (uint8) (SIFT_ARITH_COL + at)) && (a->max_depth = Max(a->max_depth, a->depth)) > 0;
}

static bool
arith_walk(Arith *a, const Expr *e)
{
	const OpExpr *op = (const OpExpr *) e;
	const FuncExpr *f = (const FuncExpr *) e;
	const Const *c = (const Const *) e;

	if (IsA(e, OpExpr) && list_length(op->args) == 2)
	{
		const Oid	fn = get_opcode(op->opno);

		if ((fn != F_FLOAT8PL && fn != F_FLOAT8MI && fn != F_FLOAT8MUL) || !arith_walk(a, linitial(op->args)) || !arith_walk(a, lsecond(op->args)))
			return false;
		a->depth--;
		return arith_token(a, fn == F_FLOAT8PL ? SIFT_ARITH_ADD : fn == F_FLOAT8MI ? SIFT_ARITH_SUB : SIFT_ARITH_MUL);
	}
	if (IsA(e, FuncExpr) && list_length(f->args) == 1 && (f->funcid == F_FLOAT8_INT2 || f->funcid == F_FLOAT8_INT4 || f->funcid == F_FLOAT8_INT8))
		return arith_col(a, linitial(f->args));
	if (IsA(e, Const) && !c->constisnull && c->consttype == FLOAT8OID && !a->has_const)
	{
		const double v = DatumGetFloat8(c->constvalue);

		a->has_const = true;
		memcpy(&a->d->aux, &v, sizeof(v));
		return ++a->depth <= sift_limit(arith_stack, SIFT_ARITH_MAX_STACK) && arith_token(a, SIFT_ARITH_CONST) && (a->max_depth = Max(a->max_depth, a->depth)) > 0;
	}
	return exprType((const Node *) e) == FLOAT8OID && arith_col(a, e);
}

/* e is float8 arithmetic over at most five columns of the batches: an operation of at least one operator, so that a column alone stays the column */
static bool
arith_of(const SiftAggResolver *rs, const Expr *e, SiftAggDerive *d)
{
	Arith		a = {.rs = rs,.d = d};

	if (!rs->arith_ok || !IsA(e, OpExpr) || exprType((const Node *) e) != FLOAT8OID || !arith_walk(&a, e) || a.ncols == 0 || a.depth != 1 || a.ntok > 8 * (a.ncols - 1))
		return false;
	d->ncond = a.ncols - 1;
	return true;
}

/* ---- the computed keys and arguments ---- */

static bool
text_const(const Expr *e, const char *want)
{
	const Const *c = (const Const *) e;

	return IsA(e, Const) && !c->constisnull && strcmp(TextDatumGetCString(c->constvalue), want) == 0;
}

static bool
utf8_or_single_byte(void)
{
	return GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() == 1;
}

/* regexp_replace(text column, '^https?://(?:www\.)?([^/]+)/.*$', '\1') with no flags */
static bool
host_of(const SiftAggResolver *rs, const FuncExpr *f, SiftAggDerive *d)
{
	return list_length(f->args) == 3 && func_named(f->funcid, "regexp_replace") && text_const(lsecond(f->args), "^https?://(?:www\\.)?([^/]+)/.*$") &&
		text_const(lthird(f->args), "\\1") && rs->column(rs->ctx, linitial(f->args), false, &d->src) && sift_agg_class(d->src.typid) == SAGG_C_TEXT;
}

/* extract(minute | hour FROM timestamp column) */
static bool
extract_of(const SiftAggResolver *rs, const FuncExpr *f, SiftAggDerive *d)
{
	if (list_length(f->args) != 2 || !func_named(f->funcid, "extract") || !rs->column(rs->ctx, lsecond(f->args), false, &d->src) || d->src.typid != TIMESTAMPOID)
		return false;
	d->aux = text_const(linitial(f->args), "minute") ? 60000000 : text_const(linitial(f->args), "hour") ? 3600000000 : 0;
	return d->aux != 0;
}

/* CASE WHEN c1 = k1 [AND ..] THEN text column ELSE text constant END, the conditions on integer columns */
static bool
case_of(const SiftAggResolver *rs, const CaseExpr *c, SiftAggDerive *d)
{
	const CaseWhen *w;
	const Const *els;
	List	   *conds;
	text	   *t;
	int			max_conds = (int) sift_limit(agg_case_conds, SIFT_AGG_MAX_CASE);

	if (c->arg != NULL || list_length(c->args) != 1 || c->defresult == NULL || !IsA(c->defresult, Const))
		return false;
	w = linitial(c->args);
	els = (const Const *) c->defresult;
	if (els->constisnull || !rs->column(rs->ctx, w->result, false, &d->src) || sift_agg_class(d->src.typid) != SAGG_C_TEXT)
		return false;
	t = DatumGetTextPP(els->constvalue);
	d->else_len = VARSIZE_ANY_EXHDR(t);
	if (d->else_len > SIFT_AGG_ELSE_BYTES)
		return false;
	memcpy(d->else_bytes, VARDATA_ANY(t), d->else_len);
	conds = IsA(w->expr, BoolExpr) && ((const BoolExpr *) w->expr)->boolop == AND_EXPR ? ((const BoolExpr *) w->expr)->args : list_make1(w->expr);
	foreach_ptr(Expr, q, conds)
	{
		const OpExpr *op = (const OpExpr *) q;
		const Const *k;
		const char *fn;

		if (!IsA(q, OpExpr) || list_length(op->args) != 2 || d->ncond >= max_conds || !IsA(lsecond(op->args), Const))
			return false;
		fn = get_func_name(get_opcode(op->opno));
		k = lsecond(op->args);
		if (k->constisnull || fn == NULL || strlen(fn) < 4 || strcmp(fn + strlen(fn) - 2, "eq") != 0 || strncmp(fn, "int", 3) != 0 ||
			!rs->column(rs->ctx, linitial(op->args), false, &d->cond[d->ncond]) || sift_agg_class(d->cond[d->ncond].typid) != SAGG_C_I32)
			return false;
		d->cval[d->ncond++] = getBaseType(k->consttype) == INT2OID ? DatumGetInt16(k->constvalue) : getBaseType(k->consttype) == INT4OID ? DatumGetInt32(k->constvalue) : DatumGetInt64(k->constvalue);
	}
	return d->ncond > 0;
}

bool
sift_agg_derive_of(const SiftAggResolver *rs, const Expr *e, bool key, SiftAggDerive *d, Oid *restype)
{
	const FuncExpr *f = (const FuncExpr *) e;

	*d = (SiftAggDerive) {0};
	if (key && IsA(e, FuncExpr) && host_of(rs, f, d))
		d->kind = SVD_URL_HOST;
	else if (key && IsA(e, FuncExpr) && extract_of(rs, f, d))
		d->kind = SVD_EXTRACT;
	else if (key && IsA(e, CaseExpr) && case_of(rs, (const CaseExpr *) e, d))
		d->kind = SVD_CASE_STR;
	else if (!key && arith_of(rs, e, d))
		d->kind = SVD_ARITH;
	else if (!key && IsA(e, FuncExpr) && list_length(f->args) == 1 && func_named(f->funcid, "length") && utf8_or_single_byte() &&
			 rs->column(rs->ctx, linitial(f->args), false, &d->src) && sift_agg_class(d->src.typid) == SAGG_C_TEXT)
	{
		d->kind = SVD_STRLEN;
		d->utf8 = GetDatabaseEncoding() == PG_UTF8;
	}
	else if (!key && sift_vn_derive_of(rs, e, d))
		d->kind = SVD_NUM_EXPR;
	else
		return false;
	*restype = exprType((const Node *) e);
	return true;
}

/* ---- the spec in the plan ---- */

static List *
put64(List *ints, int64 v)
{
	return lappend_int(lappend_int(ints, (int) (uint32) (uint64) v), (int) (uint32) ((uint64) v >> 32));
}

static int64
get64(const List *ints, int at)
{
	return (int64) (((uint64) (uint32) list_nth_int(ints, at + 1) << 32) | (uint32) list_nth_int(ints, at));
}

/* what a column reads of a document, as one int: the type of a key, the cast of its jsonb, the integer cast of its text and the member of a map */
static int
json_flags(const SiftAggCol *c)
{
	return (int) c->jtype | (int) c->jsonb_cast << 1 | (int) c->jint << 2 | c->jmember << 3;
}

static void
json_unflag(SiftAggCol *c, int flags)
{
	c->jtype = (flags & 1) != 0;
	c->jsonb_cast = (flags & 2) != 0;
	c->jint = (flags & 4) != 0;
	c->jmember = flags >> 3;
}

/* sort items as their count, then four ints each */
static List *
items_pack(List *ints, int n, const SiftAggTopKItem *item)
{
	ints = lappend_int(ints, n);
	for (int i = 0; i < n; i++)
		ints = list_concat(ints, list_make4_int(item[i].pos, (int) item[i].sortop, (int) item[i].collid, item[i].nulls_first));
	return ints;
}

static int
items_unpack(const List *ints, int at, int *n, SiftAggTopKItem *item)
{
	*n = list_nth_int(ints, at++);
	for (int i = 0; i < *n; i++, at += 4)
		item[i] = (SiftAggTopKItem) {.pos = list_nth_int(ints, at),.sortop = (Oid) list_nth_int(ints, at + 1),.collid = (Oid) list_nth_int(ints, at + 2),.nulls_first = list_nth_int(ints, at + 3)};
	return at;
}

List *
sift_agg_derive_pack(List *ints, const SiftAggSpec *s)
{
	ints = lappend_int(ints, s->nderive);
	for (int i = 0; i < s->nderive; i++)
	{
		const SiftAggDerive *d = &s->derive[i];

		ints = list_concat(ints, list_make5_int(d->kind, d->src.attno, (int) d->src.typid, d->ncond, d->else_len));
		ints = list_concat(ints, list_make5_int((int) d->src.src, d->src.slot, d->src.scale, d->src.jleaf, json_flags(&d->src)));
		ints = put64(lappend_int(ints, d->utf8), d->aux);
		for (int c = 0; c < d->ncond; c++)
			ints = put64(list_concat(lappend_int(lappend_int(ints, d->cond[c].attno), (int) d->cond[c].typid), list_make4_int((int) d->cond[c].src, d->cond[c].slot, d->cond[c].jleaf, json_flags(&d->cond[c]))), d->cval[c]);
		for (int b = 0; b < SIFT_AGG_ELSE_BYTES; b++)
			ints = lappend_int(ints, d->else_bytes[b]);
	}
	for (int i = 0; i < s->nkeys; i++)
		ints = lappend_int(ints, s->key[i].derive);
	for (int j = 0; j < s->naggs; j++)
		ints = lappend_int(ints, s->agg[j].arg.derive);
	for (int i = 0; i < s->nfcols; i++)
		ints = lappend_int(ints, s->fcol[i].derive);
	ints = lappend_int(lappend_int(ints, s->affine), (int) s->aff_type);
	ints = put64(put64(ints, s->aff_lo), s->aff_hi);
	ints = items_pack(list_concat(ints, list_make5_int(s->rows, (int) s->groups_est, (int) s->topk, s->topk_ties, s->rows_unbounded)), s->ntopk, s->topk_item);
	ints = lappend_int(ints, s->nout);
	for (int i = 0; i < s->nout; i++)
		ints = list_concat(ints, list_make2_int(s->out[i].from, s->out[i].at));
	return items_pack(lappend_int(lappend_int(ints, (int) s->lock_k), s->having), s->nord, s->ord);
}

void
sift_agg_derive_unpack(SiftAggSpec *s, const List *ints, int at)
{
	s->nderive = list_nth_int(ints, at++);
	for (int i = 0; i < s->nderive; i++)
	{
		SiftAggDerive *d = &s->derive[i];

		d->kind = list_nth_int(ints, at);
		d->src = (SiftAggCol) {.attno = list_nth_int(ints, at + 1),.typid = (Oid) list_nth_int(ints, at + 2),.src = (SiftAggSrc) list_nth_int(ints, at + 5),.slot = list_nth_int(ints, at + 6),
			.scale = list_nth_int(ints, at + 7),.jleaf = list_nth_int(ints, at + 8)};
		json_unflag(&d->src, list_nth_int(ints, at + 9));
		d->ncond = list_nth_int(ints, at + 3);
		d->else_len = list_nth_int(ints, at + 4);
		d->utf8 = list_nth_int(ints, at + 10);
		d->aux = get64(ints, at + 11);
		at += 13;
		for (int c = 0; c < d->ncond; c++, at += 8)
		{
			d->cond[c] = (SiftAggCol) {.attno = list_nth_int(ints, at),.typid = (Oid) list_nth_int(ints, at + 1),.src = (SiftAggSrc) list_nth_int(ints, at + 2),.slot = list_nth_int(ints, at + 3),
			.jleaf = list_nth_int(ints, at + 4)};
			json_unflag(&d->cond[c], list_nth_int(ints, at + 5));
			d->cval[c] = get64(ints, at + 6);
		}
		for (int b = 0; b < SIFT_AGG_ELSE_BYTES; b++)
			d->else_bytes[b] = (uint8) list_nth_int(ints, at++);
		sift_vn_derive_restore(d);
	}
	for (int i = 0; i < s->nkeys; i++)
		s->key[i].derive = list_nth_int(ints, at++);
	for (int j = 0; j < s->naggs; j++)
		s->agg[j].arg.derive = list_nth_int(ints, at++);
	for (int i = 0; i < s->nfcols; i++)
		s->fcol[i].derive = list_nth_int(ints, at++);
	s->affine = list_nth_int(ints, at);
	s->aff_type = (Oid) list_nth_int(ints, at + 1);
	s->aff_lo = get64(ints, at + 2);
	s->aff_hi = get64(ints, at + 4);
	s->rows = list_nth_int(ints, at + 6);
	s->groups_est = (uint32) list_nth_int(ints, at + 7);
	s->topk = (uint32) list_nth_int(ints, at + 8);
	s->topk_ties = list_nth_int(ints, at + 9);
	s->rows_unbounded = list_nth_int(ints, at + 10);
	at = items_unpack(ints, at + 11, &s->ntopk, s->topk_item);
	s->nout = list_nth_int(ints, at++);
	s->out = palloc(Max(s->nout, 1) * sizeof(SiftAggRowOut));
	for (int i = 0; i < s->nout; i++, at += 2)
		s->out[i] = (SiftAggRowOut) {.from = (SiftAggRowFrom) list_nth_int(ints, at),.at = list_nth_int(ints, at + 1)};
	s->lock_k = (uint32) list_nth_int(ints, at);
	s->having = list_nth_int(ints, at + 1);
	items_unpack(ints, at + 2, &s->nord, s->ord);
}

/* ---- ORDER BY .. LIMIT of the groups ---- */

/* LIMIT + OFFSET of constants of a query that has no DISTINCT or set-returning function, at most max_k (0: the query has no such limit, or one the node cannot take) */
static uint32
limit_plus_offset(const Query *q, int64 max_k, bool with_ties)
{
	int64		limit,
				offset = 0,
				sum;

	if (q->distinctClause != NIL || q->hasTargetSRFs || (!with_ties && q->limitOption != LIMIT_OPTION_COUNT) || q->limitCount == NULL || !IsA(q->limitCount, Const))
		return 0;
	if (((const Const *) q->limitCount)->constisnull)
		return 0;
	limit = DatumGetInt64(((const Const *) q->limitCount)->constvalue);
	if (q->limitOffset != NULL)
	{
		if (!IsA(q->limitOffset, Const) || ((const Const *) q->limitOffset)->constisnull)
			return 0;
		offset = DatumGetInt64(((const Const *) q->limitOffset)->constvalue);
	}
	return limit < 1 || offset < 0 || pg_add_s64_overflow(limit, offset, &sum) || sum > max_k ? 0 : (uint32) sum;
}

/* the K of the query: ORDER BY and LIMIT + OFFSET of constants */
uint32
sift_agg_topk_of(const Query *q)
{
	if (q->sortClause == NIL || q->hasWindowFuncs)
		return 0;
	const uint32 k = limit_plus_offset(q, (uint32) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K), false);

	return k == 0 && sift_agg_rows_count_of(q) != NIL ? SIFT_AGG_PARAM_ROWS : k;
}

/* a part of a LIMIT or OFFSET that no execution of the plan can give: a column, a sub-select or an executor parameter */
static bool
not_given(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param))
		return ((const Param *) n)->paramkind != PARAM_EXTERN;
	return IsA(n, Var) || IsA(n, SubLink) || IsA(n, SubPlan) || expression_tree_walker(n, not_given, context);
}

/* a count the execution gives: absent, a constant, or an expression of external parameters with no volatile function */
static bool
given_count(Node *n)
{
	return n == NULL || IsA(n, Const) || (!not_given(n, NULL) && !contain_volatile_functions(n));
}

List *
sift_agg_rows_count_of(const Query *q)
{
	if (q->sortClause == NIL || q->distinctClause != NIL || q->hasTargetSRFs || q->limitOption != LIMIT_OPTION_COUNT || q->limitCount == NULL ||
		!agg_node_has_extern_param((Node *) list_make2(q->limitCount, q->limitOffset)) || !given_count(q->limitCount) || !given_count(q->limitOffset))
		return NIL;
	return list_make2(q->limitCount, q->limitOffset);
}

/*
 * The row heap sizes itself at execution and spills to a bounded sort when it reaches work_mem.
 */
uint32
sift_agg_rows_k_of(const Query *q)
{
	const uint32 k = q->sortClause == NIL ? 0 : limit_plus_offset(q, SIFT_AGG_ROWS_ALL - 1, true);

	return k == 0 && sift_agg_rows_count_of(q) != NIL ? SIFT_AGG_PARAM_ROWS : k;
}

uint32
sift_agg_limit_of(Query *q)
{
	if (q->sortClause != NIL || q->hasWindowFuncs || q->groupClause == NIL || q->groupingSets != NIL || q->havingQual != NULL || q->hasDistinctOn || q->setOperations != NULL || q->rowMarks != NIL ||
		agg_query_aggs_may_raise(q))
		return 0;
	return limit_plus_offset(q, (uint32) sift_limit(agg_lock_k, SIFT_LOCK_MAX_K), false);
}

/* the expression a COLLATE clause sorts in another collation (the sort item keeps the clause's collation), or e itself */
static const Expr *
collated(const Expr *e)
{
	const Expr *arg = IsA(e, CollateExpr) ? ((const CollateExpr *) e)->arg : IsA(e, RelabelType) ? ((const RelabelType *) e)->arg : NULL;

	return arg != NULL && exprType((const Node *) arg) == exprType((const Node *) e) ? arg : e;
}

/* the sort columns of clauses as positions of the scan tuple; false when one is not a key or an aggregate the node makes */
static bool
order_items(const Query *q, const List *clauses, const List *scan_tlist, SiftAggSpec *s)
{
	if (list_length(clauses) > sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS))
		return false;
	foreach_node(SortGroupClause, sgc, clauses)
	{
		const Expr *e = (const Expr *) get_sortgroupclause_expr(sgc, q->targetList);
		int			pos = 0;
		bool		found = false;

		foreach_node(TargetEntry, te, scan_tlist)
		{
			found = equal(te->expr, collated(e));
			if (found)
				break;
			pos++;
		}
		if (!found || !OidIsValid(sgc->sortop) || (pos < s->nkeys && sift_agg_key_generic(s, &s->key[pos])))
			return false;
		s->topk_item[s->ntopk++] = (SiftAggTopKItem) {.pos = pos,.sortop = sgc->sortop,.collid = exprCollation((const Node *) e),.nulls_first = sgc->nulls_first};
	}
	return true;
}

bool
sift_agg_topk_items(const Query *q, const List *scan_tlist, SiftAggSpec *s)
{
	return order_items(q, q->sortClause, scan_tlist, s);
}

/* the path of the same node that gives the best k groups of path in the order of clauses (pathkeys), at extra over its cost; NULL: the node cannot give them so */
static Path *
ordered_group_path(PlannerInfo *root, Path *path, RelOptInfo *out, PathTarget *target, uint32 k, const List *clauses, List *pathkeys, Cost extra)
{
	const CustomPath *cp = (const CustomPath *) path;
	SiftAggSpec *s;
	CustomPath *top;

	if (!IsA(path, CustomPath) || cp->methods != sift_agg_group_methods() || !equal(path->pathtarget->exprs, target->exprs))
		return NULL;
	s = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
	top = NULL;
	if (s->nsets == 0 && s->topk == 0 && s->nord == 0 && s->nparts == 0 && !path->parallel_aware &&
		sift_agg_spec_path_avgs(s) == 0 && !sift_agg_has_numeric_paths(s) &&
		order_items(root->parse, clauses, lsecond(cp->custom_private), s))
	{
		s->topk = k;
		s->topk_count = sift_agg_rows_count_of(root->parse);
		s->having = lthird(cp->custom_private) != NIL;
		top = sift_agg_copy_custom_path(cp);
		top->path.parent = out;
		top->path.pathtarget = target;
		top->path.pathkeys = pathkeys;
		top->path.rows = Min(clamp_row_est(path->rows), (double) k);
		top->path.total_cost = path->total_cost + extra;
		top->custom_private = list_make3(sift_agg_spec_pack(s), lsecond(cp->custom_private), lthird(cp->custom_private));
	}
	sift_agg_spec_free(s);
	return top != NULL ? &top->path : NULL;
}

void
sift_agg_topk_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	const uint32 k = sift_agg_topk_of(root->parse);
	PathTarget *target = root->upper_targets[UPPERREL_ORDERED];
	Cost		cheapest_custom = DBL_MAX;

	if (k == 0 || target == NULL || input_rel->reloptkind != RELOPT_UPPER_REL) return;
	if (sift_agg_force)
		foreach_ptr(Path, path, input_rel->pathlist)
			if (IsA(path, CustomPath) && path->total_cost < cheapest_custom)
				cheapest_custom = path->total_cost;
	foreach_ptr(Path, path, input_rel->pathlist)
	{
		if (sift_agg_force && IsA(path, CustomPath) && path->total_cost > cheapest_custom * 1.01)
			continue;
		Path	   *top = ordered_group_path(root, path, output_rel, target, k, root->parse->sortClause, root->sort_pathkeys, sift_agg_forced(0.0001 * path->rows));

		if (top != NULL)
			add_path(output_rel, top);
	}
}

/* the pathkey is on a column the sub-select rti gives as a constant: the member of its class for rti is one, or a Var of rti whose target entry is one */
static bool
constant_for(const RelOptInfo *rel, PathKey *pk, Index rti)
{
	EquivalenceMemberIterator it;
	EquivalenceMember *em;

	setup_eclass_member_iterator(&it, pk->pk_eclass, bms_make_singleton(rti));
	while ((em = eclass_member_iterator_next(&it)) != NULL)
	{
		const Node *x = sift_strip_relabel((Node *) em->em_expr);

		if (IsA(x, Const) && bms_is_member(rti, em->em_relids))
			return true;
		if (IsA(x, Var) && ((const Var *) x)->varno == rti && ((const Var *) x)->varlevelsup == 0 && ((const Var *) x)->varattno > 0 &&
			((const Var *) x)->varattno <= list_length(rel->subroot->parse->targetList) &&
			IsA(sift_strip_relabel((Node *) list_nth_node(TargetEntry, rel->subroot->parse->targetList, ((const Var *) x)->varattno - 1)->expr), Const))
			return true;
	}
	return false;
}

/* the longest prefix of the query's pathkeys a scan of the sub-select ordered by pathkeys gives: its own, and between them those on columns it gives as constants */
static int
ordered_prefix(PlannerInfo *root, const RelOptInfo *rel, Index rti, const List *pathkeys)
{
	int			n = 0, own = 0;

	foreach_node(PathKey, pk, root->query_pathkeys)
	{
		if (own < list_length(pathkeys) && list_nth(pathkeys, own) == pk)
			own++;
		else if (!constant_for(rel, pk, rti))
			break;
		n++;
	}
	return own == list_length(pathkeys) ? n : 0;
}

void
sift_agg_subquery_ordered(PlannerInfo *root, RelOptInfo *rel, Index rti)
{
	List	   *more = NIL;

	if (root->query_pathkeys == NIL || rel->subroot == NULL)
		return;
	foreach_ptr(Path, p, rel->pathlist)
	{
		const Path *sub = IsA(p, SubqueryScanPath) ? ((const SubqueryScanPath *) p)->subpath : NULL;
		int			n;
		SubqueryScanPath *np;

		if (sub != NULL && IsA(sub, ProjectionPath))
			sub = ((const ProjectionPath *) sub)->subpath;
		if (sub == NULL || !IsA(sub, CustomPath) || ((const CustomPath *) sub)->methods != sift_agg_group_methods() || p->pathkeys == NIL ||
			(n = ordered_prefix(root, rel, rti, p->pathkeys)) <= list_length(p->pathkeys))
			continue;
		np = makeNode(SubqueryScanPath);
		*np = *(const SubqueryScanPath *) p;
		np->path.pathkeys = list_copy_head(root->query_pathkeys, n);
		more = lappend(more, np);
	}
	foreach_ptr(Path, p, more)
		add_path(rel, p);
}
