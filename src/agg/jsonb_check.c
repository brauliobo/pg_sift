/*
 * agg/jsonb_check.c - validated table CHECK constraints for safe JSONB numeric casts.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_class.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/engine.h"
#include "agg/jsonb_check.h"
#include "agg/plan/qual.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "core/compat.h"
#include "optimizer/tlist.h"

static bool
jpi_is_current(JsonPathItem *v)
{
	return v->type == jpiCurrent && !jspHasNext(v);
}

static bool
jpi_is_current_type(JsonPathItem *v)
{
	JsonPathItem next;

	return v->type == jpiCurrent && jspGetNext(v, &next) && next.type == jpiType && !jspHasNext(&next);
}

static bool
jpi_is_str(JsonPathItem *v, const char *want)
{
	int32		len;
	const char *s;

	if (v->type != jpiString || jspHasNext(v))
		return false;
	s = jspGetString(v, &len);
	return len == (int32) strlen(want) && memcmp(s, want, len) == 0;
}

static bool
jpi_type_cmp(JsonPathItem *cmp, JsonPathItemType op, const char *want)
{
	JsonPathItem l,
				r;

	if (cmp->type != op)
		return false;
	jspGetLeftArg(cmp, &l);
	jspGetRightArg(cmp, &r);
	return (jpi_is_current_type(&l) && jpi_is_str(&r, want)) ||
		(jpi_is_current_type(&r) && jpi_is_str(&l, want));
}

/* Matches `(@.type() != "number" && @.type() != "null")` or `!(@.type() == "number" || @.type() == "null")`. */
static bool
filter_rejects_non_numeric(JsonPathItem *f)
{
	JsonPathItem a,
				b;

	if (f->type == jpiAnd)
	{
		jspGetLeftArg(f, &a);
		jspGetRightArg(f, &b);
		return (jpi_type_cmp(&a, jpiNotEqual, "number") && jpi_type_cmp(&b, jpiNotEqual, "null")) ||
			(jpi_type_cmp(&a, jpiNotEqual, "null") && jpi_type_cmp(&b, jpiNotEqual, "number"));
	}
	if (f->type == jpiNot)
	{
		JsonPathItem or_node;

		jspGetArg(f, &or_node);
		if (or_node.type != jpiOr)
			return false;
		jspGetLeftArg(&or_node, &a);
		jspGetRightArg(&or_node, &b);
		return (jpi_type_cmp(&a, jpiEqual, "number") && jpi_type_cmp(&b, jpiEqual, "null")) ||
			(jpi_type_cmp(&a, jpiEqual, "null") && jpi_type_cmp(&b, jpiEqual, "number"));
	}
	return false;
}

static const Node *
strip_rel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static bool
is_empty_jsonb_const(const Node *n)
{
	const Const *c = (const Const *) strip_rel(n);

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == JSONBOID &&
		JB_ROOT_COUNT(DatumGetJsonbP(c->constvalue)) == 0;
}

static bool
is_var_att(const Node *n, AttrNumber attno)
{
	const Var  *v = (const Var *) strip_rel(n);

	return v != NULL && IsA(v, Var) && v->varno == 1 && v->varlevelsup == 0 && v->varattno == attno;
}

static bool
path_check_matches(const Node *conjunct, AttrNumber attno, const List *path)
{
	const Expr *inner;
	const List *args;
	Oid			fid;
	const Const *jp_const;
	JsonPath   *jp;
	JsonPathItem v,
				next,
				flt;
	int			matched = 0;
	const int	plen = list_length(path);
	bool		more;

	if (!is_notclause(conjunct))
		return false;
	inner = get_notclausearg((const Expr *) conjunct);
	if (IsA(inner, OpExpr))
	{
		fid = get_opcode(((const OpExpr *) inner)->opno);
		args = ((const OpExpr *) inner)->args;
	}
	else if (IsA(inner, FuncExpr))
	{
		fid = ((const FuncExpr *) inner)->funcid;
		args = ((const FuncExpr *) inner)->args;
	}
	else
		return false;
	if (!((fid == F_JSONB_PATH_EXISTS_OPR && list_length(args) == 2) ||
		  ((fid == F_JSONB_PATH_EXISTS || fid == F_JSONB_PATH_EXISTS_TZ) &&
		   (list_length(args) == 2 || (list_length(args) == 4 && is_empty_jsonb_const(list_nth(args, 2)))))))
		return false;
	if (!is_var_att(linitial(args), attno))
		return false;
	jp_const = (const Const *) strip_rel(lsecond(args));
	if (jp_const == NULL || !IsA(jp_const, Const) || jp_const->constisnull || jp_const->consttype != JSONPATHOID)
		return false;
	jp = DatumGetJsonPathP(jp_const->constvalue);
	if (!(jp->header & JSONPATH_LAX))
		return false;
	jspInit(&v, jp);
	while ((more = jspGetNext(&v, &next)) && next.type == jpiKey && matched < plen)
	{
		int32		klen;
		const char *k = jspGetString(&next, &klen);
		const char *want = strVal(list_nth(path, matched));

		if (klen != (int32) strlen(want) || memcmp(k, want, klen) != 0)
			return false;
		matched++;
		v = next;
	}
	if (!more)
		return false;
	if (next.type == jpiAnyKey && (matched + 1 == plen || plen == 0))
	{
		if (!jspGetNext(&next, &next))
			return false;
	}
	else if (matched != plen || plen == 0)
		return false;
	if (next.type != jpiFilter || jspHasNext(&next))
		return false;
	jspGetArg(&next, &flt);
	(void) jpi_is_current;
	return filter_rejects_non_numeric(&flt);
}

static bool
is_text_const(const Node *n, const char *want)
{
	const Const *c = (const Const *) strip_rel(n);
	char	   *s;
	bool		eq;

	if (c == NULL || !IsA(c, Const) || c->constisnull || c->consttype != TEXTOID)
		return false;
	s = TextDatumGetCString(c->constvalue);
	eq = strcmp(s, want) == 0;
	pfree(s);
	return eq;
}

static bool
is_typeof_chain(const Node *n, AttrNumber attno, const List *path)
{
	const FuncExpr *f = (const FuncExpr *) strip_rel(n);
	const Node *cur;
	int			idx = list_length(path) - 1;

	if (f == NULL || !IsA(f, FuncExpr) || f->funcid != F_JSONB_TYPEOF || list_length(f->args) != 1 || path == NIL)
		return false;
	cur = linitial(f->args);
	for (; idx >= 0; idx--)
	{
		const OpExpr *op = (const OpExpr *) strip_rel(cur);

		if (op == NULL || !IsA(op, OpExpr) || get_opcode(op->opno) != F_JSONB_OBJECT_FIELD || list_length(op->args) != 2)
			return false;
		if (!is_text_const(lsecond(op->args), strVal(list_nth(path, idx))))
			return false;
		cur = linitial(op->args);
	}
	return is_var_att(cur, attno);
}

static bool
typeof_check_matches(const Node *conjunct, AttrNumber attno, const List *path)
{
	const OpExpr *op = (const OpExpr *) strip_rel(conjunct);

	if (op != NULL && IsA(op, OpExpr) && get_opcode(op->opno) == F_TEXTEQ && agg_coll_det(op->inputcollid) && list_length(op->args) == 2)
		return (is_typeof_chain(linitial(op->args), attno, path) && is_text_const(lsecond(op->args), "number")) ||
			(is_typeof_chain(lsecond(op->args), attno, path) && is_text_const(linitial(op->args), "number"));
	return false;
}

static bool
all_children_checked(const RangeTblEntry *rte, Relation heap)
{
	if (!rte->inh)
		return true;
	if (heap->rd_rel->relkind != RELKIND_PARTITIONED_TABLE)
		return !heap->rd_rel->relhassubclass;
	foreach_oid(child, find_all_inheritors(RelationGetRelid(heap), AccessShareLock, NULL))
		if (get_rel_relkind(child) == RELKIND_FOREIGN_TABLE)
			return false;
	return true;
}

static bool
col_target_info(const AggPlan *p, const SiftAggCol *c, AttrNumber *heap_att, int *leaf, List **path)
{
	const SiftColSchema *sch = p->leaves.schema;

	*path = NIL;
	if (c->typid != FLOAT8OID && c->typid != FLOAT4OID)
		return false;
	if (c->jmember > 0)
	{
		if (c->jleaf <= 0 || sch == NULL || c->jleaf > sch->ncols)
			return false;
		*leaf = c->jleaf - 1;
		*path = sift_agg_member_path(&p->spec, c->jmember);
		*heap_att = p->is_table ? c->attno : p->index->indexkeys[c->attno - 1];
		return *path != NIL && *heap_att > 0;
	}
	if (c->jleaf > 0 && !c->jtype)
	{
		const SiftColDef *d;
		const char *dot;

		*leaf = c->jleaf - 1;
		if (sch == NULL || *leaf >= sch->ncols)
			return false;
		d = &sch->cols[*leaf];
		*heap_att = p->is_table ? d->attno : p->index->indexkeys[d->attno - 1];
		if (d->path == NULL || (dot = strchr(d->path, '.')) == NULL)
			return false;
		*path = list_make1(makeString(pstrdup(dot + 1)));
		return *heap_att > 0;
	}
	return false;
}

static bool
numeric_cast_type(Oid type)
{
	return type == FLOAT8OID || type == FLOAT4OID || type == NUMERICOID;
}

static bool
numeric_cast_path(AggPlan *p, Node *n, SiftAggCol *col)
{
	SiftAggRel	rel = sift_agg_plan_rel(p);
	List	   *path;

	rel.numeric_paths = true;
	return (IsA(n, CoerceViaIO) || IsA(n, FuncExpr)) && numeric_cast_type(exprType(n)) &&
		(sift_agg_json_read(&rel, (Expr *) n, col) || sift_agg_json_map_member(&rel, (Expr *) n, col, &path));
}

typedef struct NumericPaths
{
	AggPlan    *plan;
	Bitmapset  *leaves;
	bool		found;
} NumericPaths;

static bool
fact_numeric_paths_walker(Node *n, NumericPaths *paths)
{
	SiftAggCol	col;

	if (n != NULL && numeric_cast_path(paths->plan, n, &col))
	{
		paths->leaves = bms_add_member(paths->leaves, col.jleaf - 1);
		paths->found = true;
	}
	return n != NULL && expression_tree_walker(n, fact_numeric_paths_walker, paths);
}

static bool
partial_indpred_tested_before(AggPlan *p, double min_cast_cost)
{
	if (p->index == NULL || p->index->indpred == NIL)
		return true;
	if (!p->index->predOK)
		return false;
	foreach_ptr(Node, raw_pred, p->index->indpred)
	{
		Node	   *pred = copyObject(raw_pred);
		bool		matched = false;

		ChangeVarNodes(pred, 1, p->rel->relid, 0);
		foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		{
			QualCost	qc;

			if (ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause) ||
				agg_planned_qual_may_raise(p->root, (Node *) ri->clause) || !equal(ri->clause, pred))
				continue;
			cost_qual_eval_node(&qc, (Node *) ri->clause, p->root);
			if (qc.startup + qc.per_tuple < min_cast_cost)
			{
				matched = true;
				break;
			}
		}
		if (!matched)
			return false;
	}
	return true;
}

List *
sift_agg_fact_numeric_paths(AggPlan *p)
{
	NumericPaths paths = {.plan = p};
	Relation	host;
	List	   *leaves = NIL;
	double		min_cast_cost = 1e100;

	if (p->pg_input == NULL || p->spec.ext == NULL ||
		p->ops == NULL || p->ops->jsonb == NULL || p->ops->jsonb->paths_exact == NULL)
		return NIL;
	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
	{
		if (ri->pseudoconstant)
			continue;
		paths.found = false;
		fact_numeric_paths_walker((Node *) ri->clause, &paths);
		if (paths.found)
		{
			QualCost	qc;

			cost_qual_eval_node(&qc, (Node *) ri->clause, p->root);
			if (qc.startup + qc.per_tuple < min_cast_cost)
				min_cast_cost = qc.startup + qc.per_tuple;
		}
	}
	if (paths.leaves == NULL || !partial_indpred_tested_before(p, min_cast_cost))
	{
		bms_free(paths.leaves);
		return NIL;
	}
	host = relation_open(p->relid, AccessShareLock);
	if (p->ops->jsonb->paths_exact(host, p->is_table, paths.leaves))
		for (int leaf = bms_next_member(paths.leaves, -1); leaf >= 0; leaf = bms_next_member(paths.leaves, leaf))
			leaves = lappend_int(leaves, leaf);
	relation_close(host, NoLock);
	bms_free(paths.leaves);
	return leaves;
}

static bool
guarded_numeric_path(const AggPlan *p, const SiftAggCol *c)
{
	return numeric_cast_type(c->typid) && c->jleaf > 0 && !c->jtype &&
		list_member_int(p->spec.exact_numeric_paths, c->jleaf - 1);
}

bool
sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c)
{
	AttrNumber	heap_att;
	int			leaf;
	List	   *path;
	const RangeTblEntry *rte;
	Relation	heap,
				host;
	const TupleConstr *constr;
	bool		checked = false,
				exact = false;
	Bitmapset  *paths;

	if (p == NULL || c == NULL || p->ops == NULL || p->ops->jsonb == NULL || p->ops->jsonb->paths_exact == NULL)
		return false;
	if (guarded_numeric_path(p, c))
		return true;
	if (!col_target_info(p, c, &heap_att, &leaf, &path))
		return false;
	rte = planner_rt_fetch(p->rel->relid, p->root);
	if (rte->rtekind != RTE_RELATION)
		return false;
	heap = table_open(rte->relid, AccessShareLock);
	constr = heap->rd_att->constr;
	if (constr != NULL && all_children_checked(rte, heap))
	{
		for (int i = 0; !checked && i < constr->num_check; i++)
		{
			if (!constr->check[i].ccvalid || !sift_check_enforced(&constr->check[i]) || (rte->inh && constr->check[i].ccnoinherit))
				continue;
			foreach_ptr(Node, conj, make_ands_implicit((Expr *) stringToNode(constr->check[i].ccbin)))
				if (path_check_matches(conj, heap_att, path) || typeof_check_matches(conj, heap_att, path))
				{
					checked = true;
					break;
				}
		}
	}
	table_close(heap, NoLock);
	if (!checked)
		return false;
	host = relation_open(p->relid, AccessShareLock);
	paths = bms_make_singleton(leaf);
	exact = p->ops->jsonb->paths_exact(host, p->is_table, paths);
	bms_free(paths);
	relation_close(host, NoLock);
	return exact;
}

bool
sift_agg_json_check_vatt_safe(const AggPlan *p, int attno)
{
	SiftAggCol	c;

	if (p == NULL)
		return false;
	if (sift_agg_vatt_is_member(attno))
		c = sift_agg_member_col(&p->spec, attno);
	else if (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JB_VATT)
	{
		const int	leaf = sift_agg_vatt_leaf(attno);

		if (p->leaves.schema == NULL || leaf < 0 || leaf >= p->leaves.schema->ncols)
			return false;
		c = sift_agg_vatt_col(attno, p->leaves.schema->cols[leaf].attno, FLOAT8OID, 0);
	}
	else
		return false;
	return sift_agg_json_check_safe(p, &c);
}

Node *
sift_agg_quiet_param(const Node *n)
{
	Param	   *param = makeNode(Param);

	param->paramkind = PARAM_EXTERN;
	param->paramid = 1;
	param->paramtype = exprType(n);
	param->paramtypmod = exprTypmod(n);
	param->paramcollid = exprCollation(n);
	param->location = -1;
	return (Node *) param;
}

static Node *
strip_safe_mutator(Node *n, AggPlan *p)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if ((sift_agg_vatt_is_member(v->varattno) || sift_agg_vatt_raises(v->varattno)) &&
			sift_agg_json_check_vatt_safe(p, v->varattno))
			return sift_agg_quiet_param(n);
	}
	if (IsA(n, FuncExpr) || IsA(n, CoerceViaIO))
	{
		SiftAggCol	col;
		Expr	   *jv;

		if (p->spec.exact_numeric_paths != NIL && numeric_cast_path(p, n, &col) && guarded_numeric_path(p, &col))
			return sift_agg_quiet_param(n);
		jv = sift_agg_plan_json_vars(p, (const Expr *) n, true);
		if (IsA(jv, Var) && sift_agg_json_check_vatt_safe(p, ((const Var *) jv)->varattno))
			return sift_agg_quiet_param(n);
	}
	return expression_tree_mutator(n, strip_safe_mutator, p);
}

Node *
sift_agg_strip_safe_json_casts(AggPlan *p, Node *node)
{
	return p == NULL ? node : strip_safe_mutator(node, p);
}

const char *
sift_agg_jsonb_srf_want_type(Oid funcid)
{
	if (funcid == F_JSONB_ARRAY_ELEMENTS || funcid == F_JSONB_ARRAY_ELEMENTS_TEXT)
		return "array";
	if (funcid == F_JSONB_EACH || funcid == F_JSONB_EACH_TEXT || funcid == F_JSONB_OBJECT_KEYS)
		return "object";
	return NULL;
}

static bool
is_typeof_match(const Node *n, AttrNumber attno, const List *path, const char *want_type)
{
	const OpExpr *op = (const OpExpr *) strip_rel(n);
	const Node *lhs;
	const FuncExpr *f;
	const Expr *doc_expr;
	const Var  *v;
	List	   *cpath = NIL;

	if (op == NULL || !IsA(op, OpExpr) || get_opcode(op->opno) != F_TEXTEQ || !agg_coll_det(op->inputcollid) || list_length(op->args) != 2)
		return false;
	if (is_text_const(lsecond(op->args), want_type))
		lhs = linitial(op->args);
	else if (is_text_const(linitial(op->args), want_type))
		lhs = lsecond(op->args);
	else
		return false;
	f = (const FuncExpr *) strip_rel(lhs);
	if (f == NULL || !IsA(f, FuncExpr) || f->funcid != F_JSONB_TYPEOF || list_length(f->args) != 1)
		return false;
	doc_expr = (const Expr *) strip_rel(linitial(f->args));
	if (doc_expr == NULL || exprType((const Node *) doc_expr) != JSONBOID)
		return false;
	v = sift_agg_doc_chain(doc_expr, &cpath);
	return v != NULL && v->varno == 1 && v->varlevelsup == 0 && v->varattno == attno && equal(cpath, path);
}

static bool
is_null_prefix(const Node *n, AttrNumber attno, const List *path)
{
	const NullTest *nt = (const NullTest *) strip_rel(n);
	const Expr *arg;
	const Var  *v;
	List	   *cpath = NIL;

	if (nt == NULL || !IsA(nt, NullTest) || nt->argisrow || nt->nulltesttype != IS_NULL)
		return false;
	arg = (const Expr *) strip_rel((const Node *) nt->arg);
	if (arg == NULL || exprType((const Node *) arg) != JSONBOID)
		return false;
	v = sift_agg_doc_chain(arg, &cpath);
	if (v == NULL || v->varno != 1 || v->varlevelsup != 0 || v->varattno != attno ||
		list_length(cpath) > list_length(path))
		return false;
	for (int i = 0; i < list_length(cpath); i++)
		if (!equal(list_nth(cpath, i), list_nth(path, i)))
			return false;
	return true;
}

static bool
typeof_expr_conj_matches(const Node *conjunct, AttrNumber attno, const List *path, const char *want_type)
{
	const BoolExpr *be = (const BoolExpr *) strip_rel(conjunct);

	if (is_typeof_match(conjunct, attno, path, want_type))
		return true;
	if (be != NULL && is_orclause(be) && list_length(be->args) == 2)
		return (is_null_prefix(linitial(be->args), attno, path) && is_typeof_match(lsecond(be->args), attno, path, want_type)) ||
			(is_null_prefix(lsecond(be->args), attno, path) && is_typeof_match(linitial(be->args), attno, path, want_type));
	return false;
}

bool
sift_agg_jsonb_rte_path_checked(const RangeTblEntry *rte, AttrNumber attno, const List *path, const char *want_type)
{
	Relation	heap;
	const TupleConstr *constr;
	bool		checked = false;

	if (rte == NULL || rte->rtekind != RTE_RELATION || attno <= 0 || want_type == NULL)
		return false;
	heap = table_open(rte->relid, AccessShareLock);
	constr = heap->rd_att->constr;
	if (constr != NULL && all_children_checked(rte, heap))
		for (int i = 0; !checked && i < constr->num_check; i++)
		{
			if (!constr->check[i].ccvalid || !sift_check_enforced(&constr->check[i]) || (rte->inh && constr->check[i].ccnoinherit))
				continue;
			foreach_ptr(Node, conj, make_ands_implicit((Expr *) stringToNode(constr->check[i].ccbin)))
				if (typeof_expr_conj_matches(conj, attno, path, want_type))
				{
					checked = true;
					break;
				}
		}
	table_close(heap, NoLock);
	return checked;
}

bool
sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type)
{
	const Expr *stripped = (const Expr *) strip_rel((const Node *) expr);
	List	   *path = NIL;
	const Var  *doc;

	if (stripped == NULL || want_type == NULL || exprType((const Node *) stripped) != JSONBOID)
		return false;
	doc = sift_agg_doc_chain(stripped, &path);
	if (doc == NULL || doc->varno != fact_varno || doc->varlevelsup != 0 || doc->varattno <= 0)
		return false;
	return sift_agg_jsonb_rte_path_checked(planner_rt_fetch(fact->relid, root), doc->varattno, path, want_type);
}

typedef struct StripCheckedCx
{
	List	   *stack;
	const Query *owner;
	const Query *body;
	const char *cte_name;
} StripCheckedCx;

static const Query *
cte_body_for(const RangeTblEntry *rte, const List *stk, const StripCheckedCx *cx)
{
	const Query *qowner;

	if (rte->self_reference || (int) rte->ctelevelsup >= list_length(stk))
		return NULL;
	qowner = list_nth_node(Query, stk, rte->ctelevelsup);
	if (cx->body != NULL && cx->owner != NULL && cx->cte_name != NULL &&
		qowner == cx->owner && strcmp(rte->ctename, cx->cte_name) == 0)
		return cx->body;
	foreach_node(CommonTableExpr, cte, qowner->cteList)
		if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
			return (const Query *) cte->ctequery;
	return NULL;
}

const RangeTblEntry *
sift_agg_var_level_rte(const Var *v, List **stack)
{
	const Query *q;

	if ((int) v->varlevelsup >= list_length(*stack))
		return NULL;
	q = list_nth_node(Query, *stack, v->varlevelsup);
	if (v->varlevelsup > 0)
	{
		List	   *next = list_copy_tail(*stack, v->varlevelsup);

		list_free(*stack);
		*stack = next;
	}
	if (v->varno < 1 || v->varno > list_length(q->rtable))
		return NULL;
	return rt_fetch(v->varno, q->rtable);
}

static bool
srf_arg_checked_for(const Expr *arg, const char *want_type, const StripCheckedCx *cx)
{
	List	   *path = NIL;
	const Var  *v;
	List	   *stk = list_copy(cx->stack);
	bool		checked = false;

	if (arg == NULL || exprType((const Node *) arg) != JSONBOID)
	{
		list_free(stk);
		return false;
	}
	v = sift_agg_doc_chain(arg, &path);
	for (int hop = 0; hop < 16 && v != NULL; hop++)
	{
		const RangeTblEntry *rte;
		const Query *sub = NULL;
		const TargetEntry *te;
		List	   *subpath = NIL;

		if ((rte = sift_agg_var_level_rte(v, &stk)) == NULL)
			break;
		if (rte->rtekind == RTE_RELATION)
		{
			checked = v->varattno > 0 && sift_agg_jsonb_rte_path_checked(rte, v->varattno, path, want_type);
			break;
		}
		if (rte->rtekind == RTE_SUBQUERY)
			sub = rte->subquery;
		else if (rte->rtekind == RTE_CTE)
			sub = cte_body_for(rte, stk, cx);
		if (sub == NULL || v->varattno <= 0 || sub->setOperations != NULL)
			break;
		te = get_tle_by_resno(sub->targetList, v->varattno);
		if (te == NULL || te->resjunk || exprType((const Node *) te->expr) != JSONBOID)
			break;
		v = sift_agg_doc_chain((const Expr *) te->expr, &subpath);
		path = list_concat(subpath, path);
		if (rte->rtekind == RTE_CTE && rte->ctelevelsup > 0)
		{
			List	   *next_stk = list_copy_tail(stk, rte->ctelevelsup);

			list_free(stk);
			stk = next_stk;
		}
		stk = lcons(unconstify(Query *, sub), stk);
	}
	list_free(stk);
	return checked;
}

static bool strip_checked_srfs_walker(Node *n, StripCheckedCx *cx);

static void
strip_checked_srfs_query(Query *q, StripCheckedCx *cx)
{
	if (q == NULL)
		return;
	check_stack_depth();
	cx->stack = lcons(q, cx->stack);
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
			strip_checked_srfs_query(rte->subquery, cx);
		else if (rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1)
		{
			const RangeTblFunction *rtf = linitial_node(RangeTblFunction, rte->functions);

			if (IsA(rtf->funcexpr, FuncExpr))
			{
				const FuncExpr *fe = (const FuncExpr *) rtf->funcexpr;
				const char *want = sift_agg_jsonb_srf_want_type(fe->funcid);

				if (want != NULL && list_length(fe->args) == 1 &&
					srf_arg_checked_for(linitial(fe->args), want, cx))
					rte->functions = NIL;
			}
		}
	}
	query_tree_walker(q, strip_checked_srfs_walker, cx, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
	cx->stack = list_delete_first(cx->stack);
}

static bool
strip_checked_srfs_walker(Node *n, StripCheckedCx *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		strip_checked_srfs_query((Query *) n, cx);
		return false;
	}
	return expression_tree_walker(n, strip_checked_srfs_walker, cx);
}

static bool
has_jsonb_srf_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
		return sift_agg_has_jsonb_srf((const Query *) n);
	return expression_tree_walker(n, has_jsonb_srf_walker, cx);
}

bool
sift_agg_has_jsonb_srf(const Query *q)
{
	if (q == NULL)
		return false;
	check_stack_depth();
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL && sift_agg_has_jsonb_srf(rte->subquery))
			return true;
		if (rte->rtekind == RTE_FUNCTION && list_length(rte->functions) == 1)
		{
			const RangeTblFunction *rtf = linitial_node(RangeTblFunction, rte->functions);

			if (IsA(rtf->funcexpr, FuncExpr) &&
				sift_agg_jsonb_srf_want_type(((const FuncExpr *) rtf->funcexpr)->funcid) != NULL)
				return true;
		}
	}
	return q->hasSubLinks &&
		query_tree_walker(unconstify(Query *, q), has_jsonb_srf_walker, NULL,
						  QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES);
}

void
sift_agg_strip_checked_jsonb_srfs(Query *q, const List *stack, const Query *owner, const Query *body, const char *cte_name)
{
	StripCheckedCx cx = {.stack = list_copy(stack),.owner = owner,.body = body,.cte_name = cte_name};

	strip_checked_srfs_query(q, &cx);
	list_free(cx.stack);
}
