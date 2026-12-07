/*
 * agg/jsonb_check.c - validated table CHECK constraints for safe JSONB numeric casts.
 */
#include "postgres.h"

#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_class.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/jsonb_check.h"
#include "agg/plan/qual.h"
#include "agg/qual/qual.h"
#include "core/compat.h"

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

	if (op != NULL && IsA(op, OpExpr) && get_opcode(op->opno) == F_TEXTEQ && list_length(op->args) == 2)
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
			return (Node *) makeNullConst(v->vartype, v->vartypmod, v->varcollid);
	}
	if (IsA(n, FuncExpr) || IsA(n, CoerceViaIO))
	{
		Expr	   *jv = sift_agg_plan_json_vars(p, (const Expr *) n, true);

		if (IsA(jv, Var) && sift_agg_json_check_vatt_safe(p, ((const Var *) jv)->varattno))
			return (Node *) makeNullConst(exprType(n), exprTypmod(n), exprCollation(n));
	}
	return expression_tree_mutator(n, strip_safe_mutator, p);
}

Node *
sift_agg_strip_safe_json_casts(AggPlan *p, Node *node)
{
	return p == NULL ? node : strip_safe_mutator(node, p);
}
