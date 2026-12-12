/*
 * agg/scope/marker.c - the scope conjunct of a scan of Sift Aggregate (agg/scope/marker.h). The marker sift.in_scope(index, key_name, fk, key or keys) of the testing extension is true for the rows
 * whose fk has a pair with one of the keys in the scope relation under the snapshot: the scan reads it as `fk = ANY (members)`, the members the format gives the keys when the scan begins, in
 * the granules of the keys when it routes them. The scan reads one marker: of the relation it scans, the conjunct itself, of the scanned index, the keys constants. A marker anywhere else stays
 * an ordinary filter and EXPLAIN says why: in the ON clause of a join that keeps the scanned rows (it filters the matches, not the rows), over the rows an outer join made of the other side's
 * unmatched ones, inside another expression, a second one, or keys that are not constants.
 */
/* check-memory: allow-allocs the keys of one statement and the members of its keys */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_class_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/plan/int.h"
#include "agg/scope/marker.h"
#include "agg/scope/scope.h"
#include "col/scope/scope.h"
#include "core/memtrack.h"

static bool
is_marker(const Node *n)
{
	const FuncExpr *f = (const FuncExpr *) n;
	const char *name = IsA(n, FuncExpr) && list_length(f->args) == 4 ? get_func_name(f->funcid) : NULL;

	return name != NULL && strcmp(name, "in_scope") == 0 && get_func_namespace(f->funcid) == get_namespace_oid("sift", true);
}

static bool
holds_marker(Node *n, void *context)
{
	return n != NULL && (is_marker(n) || expression_tree_walker(n, holds_marker, context));
}

static SiftAggMarker *
marker_of(AggPlan *p)
{
	if (p->spec.marker == NULL)
	{
		p->spec.marker = palloc0(sizeof(SiftAggMarker));
		p->spec.marker->ord = -1;
	}
	return p->spec.marker;
}

static void
stays(AggPlan *p, const char *why)
{
	SiftAggMarker *m = marker_of(p);

	if (m->why == NULL)
		m->why = why;
}

static Const *
arg_const(const FuncExpr *f, int i)
{
	Node	   *a = sift_agg_strip_relabel(list_nth(f->args, i));

	return IsA(a, Const) && !((Const *) a)->constisnull ? (Const *) a : NULL;
}

/* the index column of the fk the marker names, a column of the scanned relation (0: none) */
static int
fk_col(const AggPlan *p, const FuncExpr *f)
{
	const Var  *v = (const Var *) sift_agg_strip_relabel(lthird(f->args));

	if (!IsA(v, Var) || v->varno != p->rel->relid || v->varlevelsup != 0)
		return 0;
	for (int i = 0; i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == v->varattno)
			return i + 1;
	return 0;
}

/* the scope of the index named key_name whose member is column col: its ordinal, or -1 */
static int
scope_ord(const AggPlan *p, Relation irel, const char *key_name, int col)
{
	const SiftScopeSpecs *specs = sift_scope_specs(irel);
	SiftScopeLayout layout;

	for (int o = 0; specs != NULL && o < specs->n; o++)
		if (strcmp(specs->s[o]->key_name, key_name) == 0)
			return p->ops->scope->layout(irel, o, &layout) && layout.member_col == col ? o : -1;
	return -1;
}

/* the marker f read by the scan: NULL, or why it is not */
static const char *
take(AggPlan *p, const FuncExpr *f)
{
	const Const *idx = arg_const(f, 0),
			   *name = arg_const(f, 1),
			   *keys = arg_const(f, 3);
	const int	col = fk_col(p, f);
	Relation	irel;
	int			ord;
	SiftAggMarker *m;

	if (idx == NULL || name == NULL || keys == NULL)
		return "scope index, name or keys are not constants";
	if (DatumGetObjectId(idx->constvalue) != p->relid)
		return "scope index is not the scanned index";
	if (keys->consttype == INT8ARRAYOID && array_contains_nulls(DatumGetArrayTypeP(keys->constvalue)))
		return "a scope key is NULL";
	if (col == 0)
		return "member key is not a column of the scanned index";
	irel = index_open(p->relid, NoLock);
	ord = p->ops->scope->readable(irel) ? scope_ord(p, irel, TextDatumGetCString(name->constvalue), col) : -2;
	index_close(irel, NoLock);
	if (ord < 0)
		return ord == -2 ? "the scope summary of the index is not current" : "no scope of that name is declared on the member key";
	m = marker_of(p);
	m->ord = ord;
	m->member_col = col;
	m->keys = (Const *) copyObject(keys);
	return NULL;
}

/* the scan of a plain table through its sift_col index of a format that reads scopes */
static bool
scan_reads_scopes(const AggPlan *p)
{
	return p->index != NULL && !p->in_filter && p->ops != NULL && p->ops->scope != NULL && p->ops->zone != NULL &&
		planner_rt_fetch(p->rel->relid, p->root)->relkind == RELKIND_RELATION;
}

bool
sift_agg_marker_take(AggPlan *p, const RestrictInfo *ri)
{
	const char *why;

	if (!holds_marker((Node *) ri->clause, NULL))
		return false;
	if (!sift_agg_scope)
		why = "disabled";
	else if (!scan_reads_scopes(p))
		why = "the scan reads no scope";
	else if (!is_marker((Node *) ri->clause))
		why = "scope qual inside another expression";
	else if (marker_of(p)->ord >= 0)
	{
		p->spec.marker->left = p->spec.marker->left != NULL ? p->spec.marker->left : "second scope qual: a scan reads one scope";
		return false;
	}
	else if ((why = take(p, (const FuncExpr *) ri->clause)) == NULL)
		return true;
	stays(p, why);
	return false;
}

void
sift_agg_marker_joins(AggPlan *p)
{
	foreach_node(RestrictInfo, ri, p->rel->joininfo)
		if (holds_marker((Node *) ri->clause, NULL))
			stays(p, !sift_agg_scope ? "disabled" : ri->is_pushed_down ? "scope qual under an outer join that can null it" :
				  "scope qual in the ON clause of a join that keeps the scanned rows");
}

static List *
reason(const char *why)
{
	return why != NULL ? list_make1(makeString(pstrdup(why))) : NIL;
}

List *
sift_agg_marker_pack(const SiftAggMarker *m)
{
	return m == NULL ? NIL : list_make5(list_make2_int(m->ord, m->member_col), m->keys, reason(m->why), reason(m->left), NIL);
}

SiftAggMarker *
sift_agg_marker_unpack(const List *l)
{
	SiftAggMarker *m;

	if (l == NIL)
		return NULL;
	m = palloc0(sizeof(SiftAggMarker));
	m->ord = linitial_int(linitial(l));
	m->member_col = lsecond_int(linitial(l));
	m->keys = lsecond(l);
	m->why = lthird(l) != NIL ? strVal(linitial(lthird(l))) : NULL;
	m->left = lfourth(l) != NIL ? strVal(linitial(lfourth(l))) : NULL;
	return m;
}

/* the keys of the marker: the one key, or the elements of the array */
static Datum *
marker_keys(const Const *c, int *n)
{
	Datum	   *vals;

	if (c->consttype != INT8ARRAYOID)
	{
		*n = 1;
		vals = palloc(sizeof(Datum));
		vals[0] = c->constvalue;
		return vals;
	}
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), INT8OID, sizeof(int64), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, &vals, NULL, n);
	return vals;
}

/* member_col = ANY (members): the qual of an IN list of the scan */
static Expr *
member_qual(Form_pg_attribute att, int col, const SiftScopeMembers *mem)
{
	ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
	ArrayType  *arr = construct_array(mem->member, (int) mem->n, att->atttypid, att->attlen, att->attbyval, att->attalign);

	sa->opno = lookup_type_cache(att->atttypid, TYPECACHE_EQ_OPR)->eq_opr;
	sa->opfuncid = get_opcode(sa->opno);
	sa->useOr = true;
	sa->inputcollid = att->attcollation;
	sa->args = list_make2(makeVar(INDEX_VAR, col, att->atttypid, att->atttypmod, att->attcollation, 0),
						  makeConst(get_array_type(att->atttypid), -1, InvalidOid, -1, PointerGetDatum(arr), false, false));
	return (Expr *) sa;
}

void
sift_agg_marker_begin(SiftAggSpec *spec, EState *estate, int eflags)
{
	SiftAggMarker *m = spec->marker;
	Relation	index,
				heap;
	Form_pg_attribute att;
	SiftScopeMembers mem;
	Datum	   *keys;
	int			nkeys;
	int64		kept,
				total;
	Size		need;

	if (m == NULL || m->ord < 0 || (eflags & EXEC_FLAG_EXPLAIN_ONLY))
		return;
	index = index_open(spec->relid, AccessShareLock);
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	att = TupleDescAttr(RelationGetDescr(index), m->member_col - 1);
	keys = marker_keys(m->keys, &nkeys);
	sift_store_ops_require(spec->relid, false)->scope->key_members(heap, index, m->ord, estate->es_snapshot, INT8OID, keys, nkeys, att->atttypid, NULL, 0, estate->es_query_cxt, false, &mem, &m->router);
	need = (Size) mem.n * (sizeof(Datum) + sizeof(uint32));
	/* no array: the members passed the budget of work_mem, and n (capped at UINT32_MAX) only estimates them */
	sift_budget_check(mem.n > 0 && mem.member == NULL ? Max(need, (Size) work_mem * 1024 + 1) : need, work_mem, "the members of the scope keys", "work_mem", NULL);
	m->members = mem.n;
	m->qual = member_qual(att, m->member_col, &mem);
	spec->indexqual = lappend(spec->indexqual, m->qual);
	if (m->router != NULL)
	{
		sift_store_ops_require(spec->relid, false)->scope->router_counts(m->router, &kept, &total);
		m->units_skipped = total - kept;
	}
	table_close(heap, NoLock);
	index_close(index, NoLock);
}

void
sift_agg_marker_explain(const SiftAggMarker *m, Oid indexoid, ExplainState *es)
{
	const SiftScopeSpecs *specs;
	Relation	index;

	if (m == NULL)
		return;
	if (m->ord >= 0)
	{
		index = index_open(indexoid, AccessShareLock);
		specs = sift_scope_specs(index);
		ExplainPropertyText("Scope Index", psprintf("%s (%s)", RelationGetRelationName(index), specs->s[m->ord]->key_name), es);
		index_close(index, AccessShareLock);
		ExplainPropertyInteger("Scope Key Count", NULL, sift_agg_scope_const_keys(m->keys), es);
		ExplainPropertyText("Scope Row Matching", "Once per member", es);
		if (es->analyze && m->qual != NULL)
		{
			ExplainPropertyInteger("Scope Members", NULL, m->members, es);
			ExplainPropertyInteger("Scope Storage Units Skipped", NULL, m->units_skipped, es);
		}
	}
	if (m->ord < 0 && m->why != NULL)
		ExplainPropertyText("Scope Fallback", m->why, es);
	if (m->left != NULL)
		ExplainPropertyText("Remaining Scope Filter", m->left, es);
}
