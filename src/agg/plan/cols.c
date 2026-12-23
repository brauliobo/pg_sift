/*
 * agg/plan/cols.c - the columns of a statement Sift Aggregate reads: a column of the host (the index or the table), a datum, an index or generated expression, and what the scan computes from them.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "access/amapi.h"
#include "access/genam.h"
#include "access/attmap.h"
#include "access/table.h"
#include "access/transam.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteHandler.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/relcache.h"
#include "utils/selfuncs.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/lateral_union.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/par/pg.h"
#include "agg/ext.h"
#include "agg/engine.h"
#include "agg/join/push.h"
#include "agg/cost/card.h"
#include "agg/distinct/distinct.h"
#include "agg/vexpr.h"
#include "agg/expr/num.h"
#include "agg/argext/argext.h"
#include "agg/argext/sql.h"
#include "agg/cost/card.h"
#include "agg/distinct/distinct.h"
#include "agg/cost/cost.h"
#include "agg/filter/pg.h"
#include "agg/gen/gen.h"
#include "agg/pct.h"
#include "agg/plan/rewrite.h"
#include "agg/refuse.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "agg/join/plan.h"
#include "agg/plan/shape.h"
#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/col.h"
#include "table/dispatch.h"
#include "core/catname.h"
#include "core/limits.h"


/* The attributes no row of the scan has NULL: the NOT NULL ones of the table, and the document whose array under a key the inner unnest of the statement takes apart (doc -> 'key'), an object in every row */
Bitmapset *
sift_agg_plan_rows_notnull(const AggPlan *p)
{
	const SiftAggXElem *e = p->elem_rel != NULL && p->xseed != NULL && p->xseed->unnest && !p->is_table ? &p->xseed->elem : NULL;
	const int	att = e != NULL && !e->left && !e->semi && e->key != NULL ? p->index->indexkeys[e->attno - 1] : 0;

	Bitmapset  *notnull = p->rel->notnullattnums;

	if (att > 0 || p->pair_doc > 0)
		notnull = bms_copy(notnull);
	if (att > 0)
		notnull = bms_add_member(notnull, att);
	if (p->pair_doc > 0)
		notnull = bms_add_member(notnull, p->pair_doc);
	return notnull;
}

/* The attribute of the host a column of the table is: the column of the index, or the attribute of the table; 0: the host does not hold it */
static int
host_attno(const AggPlan *p, AttrNumber attno)
{
	if (p->is_table)
		return attno > 0 && attno <= p->sch.natts ? attno : 0;
	for (int i = 0; attno > 0 && i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == attno)
			return i + 1;
	return 0;
}

/* the attribute of the store a host attribute is: of a sift_table partition read by the plan of its partitioned table, its own attribute (AggPlan.tab_att) */
static int
store_att(const AggPlan *p, int att)
{
	return p->tab_att != NULL && att > 0 ? p->tab_att[att - 1] : att;
}

typedef struct UnheldCtx
{
	const AggPlan *p;
	AttrNumber	att;
} UnheldCtx;

static bool
unheld_walker(Node *n, UnheldCtx *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var) && ((Var *) n)->varno == c->p->rel->relid && ((Var *) n)->varlevelsup == 0 && ((Var *) n)->varattno > 0 &&
		host_attno(c->p, ((Var *) n)->varattno) == 0)
	{
		c->att = ((Var *) n)->varattno;
		return true;
	}
	return expression_tree_walker(n, unheld_walker, c);
}

/* what makes the WHERE condition clause one the scan cannot test, as the statement says it: a column the index does not hold, or a volatile function it calls; NULL: neither */
static char *
sift_agg_where_detail(const AggPlan *p, Node *clause)
{
	UnheldCtx	c = {p, InvalidAttrNumber};

	if (unheld_walker(clause, &c))
		return psprintf("the index does not hold the column \"%s\"", get_attname(planner_rt_fetch(p->rel->relid, p->root)->relid, c.att, false));
	return contain_volatile_functions(clause) ? pstrdup("the condition calls a volatile function, which PostgreSQL evaluates for every row") : NULL;
}

/*
 * the expression the compile refused as the statement names it, or for a WHERE condition what makes it one the scan cannot test (sift_agg_where_detail); NULL when it names none or reads another
 * relation than the one planned (a sub-plan reads its own)
 */
static char *
refused_text(AggPlan *p)
{
	const Oid	relid = planner_rt_fetch(p->rel->relid, p->root)->relid;
	char	   *detail = p->why == AGG_REFUSE_WHERE && p->why_at != NULL ? sift_agg_where_detail(p, p->why_at) : NULL;
	Node	   *e;

	if (detail != NULL)
		return detail;
	if (p->why_at == NULL || !bms_is_subset(pull_varnos(p->root, p->why_at), p->rel->relids) || sift_agg_pgexpr_exec(p->why_at))
		return NULL;
	sift_agg_placeholder_values(p, p->why_at, &e);
	ChangeVarNodes(e, p->rel->relid, 1, 0);
	return deparse_expression(e, deparse_context_for(get_rel_name(relid), relid), false, false);
}

void
sift_agg_single_refused(AggPlan *p)
{
	if (sift_agg_arms_noted())
		sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, p->why, refused_text(p), p->rel->tuples);
}

/* the relation holds attribute att in one leaf the scan decodes as the class says */
static bool
host_holds(const AggPlan *p, int att, SiftAggClass cls)
{
	return att > 0 && store_att(p, att) > 0 && p->ops->leaf_holds(p->relid, p->is_table, store_att(p, att), cls);
}

/* the digits after the point of the scaled integer a numeric attribute is stored as */
static int
host_scale(const AggPlan *p, int att)
{
	return p->sch.leaves != NULL ? p->sch.leaves->cols[p->sch.att_first[att]].scale : p->sch.atts[att - 1].scale;
}

Oid
sift_agg_plan_opfamily(const AggPlan *p, int att)
{
	return p->is_table ? p->sch.att_opfamily[att] : p->index->opfamily[att - 1];
}

/* the leaves of the store of a table whose format reads the elements of its arrays from them */
static void
table_leaves(AggPlan *p, Oid relid)
{
	bool	   *json = palloc0((p->sch.natts + 1) * sizeof(bool));

	if (p->sch.leaves == NULL || p->ops->jsonb == NULL || !p->ops->jsonb->table_elems)
		return;
	for (int a = 1; a <= p->sch.natts; a++)
		json[a] = get_atttype(relid, (AttrNumber) a) == JSONBOID;
	p->leaves = (SiftAggLeaves) {.schema = p->sch.leaves,.first = p->sch.att_first,.nleaves = p->sch.att_nleaves,.json = json};
}

/* The schema of a partition that numbers its columns otherwise, by the attributes of its partitioned table (AggPlan.tab_att); an attribute it does not have has no leaf */
static void
schema_as_parent(AggPlan *p)
{
	const SiftStoreSchema own = p->sch;
	const int	natts = p->rel->max_attr;
	int		   *first = palloc((natts + 1) * sizeof(int));
	int		   *nleaves = palloc0((natts + 1) * sizeof(int));
	Oid		   *opfamily = palloc0((natts + 1) * sizeof(Oid));
	SiftStoreAtt *atts = own.atts != NULL ? palloc0(Max(natts, 1) * sizeof(SiftStoreAtt)) : NULL;

	first[0] = -1;
	for (int a = 1; a <= natts; a++)
	{
		const int	s = p->tab_att[a - 1];

		first[a] = s > 0 ? own.att_first[s] : -1;
		nleaves[a] = s > 0 ? own.att_nleaves[s] : 0;
		opfamily[a] = s > 0 ? own.att_opfamily[s] : InvalidOid;
		if (atts != NULL && s > 0)
		{
			atts[a - 1] = own.atts[s - 1];
			atts[a - 1].attno = (AttrNumber) a;
		}
	}
	p->sch.natts = natts;
	p->sch.atts = atts;
	p->sch.att_first = first;
	p->sch.att_nleaves = nleaves;
	p->sch.att_opfamily = opfamily;
}

bool
sift_agg_plan_table(AggPlan *p, Oid relid)
{
	p->ops = sift_store_ops_for_oid(relid, true);
	p->is_table = p->ops != NULL && p->ops->schema(relid, true, &p->sch);
	if (p->is_table && p->tab_att != NULL)
		schema_as_parent(p);
	else if (p->is_table)
		table_leaves(p, relid);
#ifdef SIFT_TESTING
	if (sift_test_col_rel_inval)
		RelationCacheInvalidateEntry(relid);	/* the catalog lookups of the rest of the plan can take a lock that reloads the entry and drops its store */
#endif
	return p->is_table;
}

void
sift_agg_plan_index(AggPlan *p, Relation irel)
{
	p->colrel = sift_col_is_index(irel) ? sift_col_plan_rel(irel) : NULL;
	if (p->colrel != NULL)
		p->leaves = (SiftAggLeaves) {.schema = p->colrel->schema,.first = p->colrel->first,.nleaves = p->colrel->nleaves,.json = p->colrel->json};
	p->ops = p->colrel != NULL && p->colrel->stale ? NULL : sift_store_ops_for_oid(RelationGetRelid(irel), false);
	if (p->ops != NULL && !p->ops->schema(RelationGetRelid(irel), false, &p->sch))
		p->ops = NULL;
#ifdef SIFT_TESTING
	sift_col_test_inval(irel);	/* the catalog lookups of the rest of the plan can take a lock that reloads the entry */
#endif
}

/* column att of the index, an expression of the query of type typid: what the index stored of it */
static bool
index_column(const AggPlan *p, int att, Oid typid, SiftAggCol *out)
{
	const bool	held = typid != NUMERICOID && host_holds(p, att, sift_agg_class(typid));

	if (held)
		*out = (SiftAggCol) {.attno = att,.typid = typid};
	return held;
}

static bool
column_of(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	const Var  *v = (const Var *) e;
	Oid			typid;
	int			att;

	if (e == NULL || !IsA(e, Var) || v->varno != p->rel->relid || v->varlevelsup != 0)
		return false;
	typid = getBaseType(v->vartype);
	if (typid == NUMERICOID && (!numeric_ok || v->vartype != NUMERICOID))
		return false;
	if (v->varattno > SIFT_AGG_IXPR_VATT && v->varattno <= SIFT_AGG_IXPR_VATT + INDEX_MAX_KEYS)
		return index_column(p, v->varattno - SIFT_AGG_IXPR_VATT, typid, out);
	if (v->varattno >= SIFT_AGG_XFLAG_VATT && v->varattno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS)
	{
		*out = (SiftAggCol) {.attno = v->varattno,.typid = BOOLOID};
		return true;
	}
	if (sift_agg_vatt_is_member(v->varattno))
	{
		*out = sift_agg_member_col(&p->spec, v->varattno);
		return true;
	}
	if (sift_agg_vatt_is_json(v->varattno))
	{
		const SiftAggRel rel = sift_agg_plan_rel(p);

		return sift_agg_json_type_col(&rel, v, out);
	}
	att = host_attno(p, v->varattno);
	if (att == 0 || !host_holds(p, att, sift_agg_class(typid)))
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = typid,.scale = typid == NUMERICOID ? host_scale(p, att) : 0};
	return true;
}

bool
sift_agg_plan_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	return column_of(p, e, numeric_ok, out);
}

/* A column of a type no native vector holds, or a numeric of any form: its values are read as datums, so a NaN, an infinity or a numeric of any digits is the value it is */
static bool
datum_column_of(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	const Var  *v = (const Var *) e;
	int			att;

	if (e == NULL || !IsA(e, Var) || v->varno != p->rel->relid || v->varlevelsup != 0 || sift_agg_type_native(v->vartype) || v->vartype == JSONBOID)
		return false;
	att = host_attno(p, v->varattno);
	if (att == 0 || !host_holds(p, att, SAGG_C_DATUM))
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = v->vartype,.scale = SIFT_AGG_SCALE_DATUM};
	return true;
}

/* A column the scan reads as a value of any type: the columns of the kernels, the datums, and the payload of a dimension or the element of the unnest */
bool
sift_agg_plan_read_column(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	return column_of(p, e, numeric_ok, out) || datum_column_of(p, e, out) ||
		sift_agg_star_column(p, e, out) || sift_agg_unnest_column(p, e, out);
}

static bool
unmatched_nonstrict(const AggPlan *p, const Expr *e)
{
	const SiftAggExt *x = p->xseed;

	for (int d = 0; x != NULL && !p->unmatched_null && d < x->ndims; d++)
		if (sift_star_preserves_dim(x->dim[d].mode))
			return agg_node_nonstrict(sift_agg_placeholder_above_join((Node *) e));
	return false;
}

/* the jsonb documents of e that are shredded expression columns of the index, as their virtual columns: the reads of their keys are reads of the leaves of the column */
static Node *
index_docs_mutator(Node *n, AggPlan *p)
{
	int			k = 0;

	if (n == NULL || IsA(n, Var) || p->index->indexprs == NIL)
		return n;
	for (int i = 0; i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == 0 && equal(n, list_nth(p->index->indexprs, k++)) &&
			p->colrel->json[i + 1] && !unmatched_nonstrict(p, (const Expr *) n))
			return (Node *) makeVar(p->rel->relid, (AttrNumber) (SIFT_AGG_IXPR_VATT + i + 1), JSONBOID, -1, InvalidOid, 0);
	return expression_tree_mutator(n, index_docs_mutator, p);
}

static const Expr *
index_docs_as_columns(AggPlan *p, const Expr *e)
{
	return p->colrel == NULL ? e : (const Expr *) index_docs_mutator((Node *) e, p);
}

static Node *member_value_vars(Node *n, AggPlan *p);
static int member_vatt(void *arg, const Expr *e, Oid *typid);
static int map_member_vatt(void *arg, const Expr *e, Oid *typid);

bool
sift_agg_plan_unnest_keys(const AggPlan *p)
{
	return p->xseed != NULL && p->xseed->unnest && p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->unnest_keys;
}

static Expr *
json_vars(AggPlan *p, const Expr *e, bool values, bool truth)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);

	if (p->xseed != NULL && p->xseed->unnest && !sift_agg_plan_unnest_keys(p))
		return (Expr *) e;
	return sift_agg_json_vars(&rel, p->xseed != NULL && p->xseed->unnest ? e : index_docs_as_columns(p, e), values, truth, member_vatt, p);
}

Expr *
sift_agg_plan_json_vars(AggPlan *p, const Expr *e, bool values)
{
	if (values && p->elem_rel != NULL && p->xseed->elem.fn >= SAGG_E_EACH && exprType((const Node *) e) == NUMERICOID)
		e = (const Expr *) member_value_vars((Node *) e, p);
	return json_vars(p, e, values, false);
}

Expr *
sift_agg_plan_json_test(AggPlan *p, const Expr *test, bool values)
{
	return json_vars(p, test, values, true);
}

/* An expression of the query that is a column of the index (its indexprs entry, which PostgreSQL has built over the same range table entry): the scan reads what the index stored of it */
static bool
index_expr_of(const AggPlan *p, const Expr *e, SiftAggCol *out)
{
	int			k = 0;
	const Oid	typid = exprType((const Node *) e);

	if (p->index == NULL || p->index->indexprs == NIL || sift_agg_class(typid) == SAGG_C_NONE)
		return false;
	for (int i = 0; i < p->index->ncolumns; i++)
		if (p->index->indexkeys[i] == 0 && equal(e, list_nth(p->index->indexprs, k++)))
			return !unmatched_nonstrict(p, e) && index_column(p, i + 1, typid, out);
	return false;
}

/* the calls (functions and operators) of e the index holds as expression columns, as virtual columns of the relation: the expressions the scan computes read the stored values, not the document they call */
static Node *
index_exprs_mutator(Node *n, AggPlan *p)
{
	SiftAggCol	col;

	if (n == NULL)
		return NULL;
	if ((IsA(n, FuncExpr) || IsA(n, OpExpr)) && index_expr_of(p, (const Expr *) n, &col))
		return (Node *) makeVar(p->rel->relid, (AttrNumber) (SIFT_AGG_IXPR_VATT + col.attno), exprType(n), exprTypmod(n), exprCollation(n), 0);
	return expression_tree_mutator(n, index_exprs_mutator, p);
}

static Expr *
index_exprs_as_columns(AggPlan *p, Expr *e)
{
	return p->index == NULL || p->index->indexprs == NIL ? e : (Expr *) index_exprs_mutator((Node *) e, p);
}

typedef struct GeneratedColumn
{
	Node	   *expr;
	Var		   *var;
} GeneratedColumn;

/* the attribute of the relation of the plan each attribute of the host is (AggPlan.tab_att inverted), 0: none */
static AttrMap *
host_as_plan(const AggPlan *p, int natts)
{
	AttrMap    *map = make_attrmap(natts);

	for (int a = 1; a <= natts; a++)
		map->attnums[a - 1] = (AttrNumber) a;
	if (p->tab_att != NULL)
	{
		memset(map->attnums, 0, natts * sizeof(AttrNumber));
		for (int a = 1; a <= p->rel->max_attr; a++)
			if (p->tab_att[a - 1] > 0)
				map->attnums[p->tab_att[a - 1] - 1] = (AttrNumber) a;
	}
	return map;
}

/* the relation of the plan has every column the expression of the host reads */
static bool
plan_has_atts(const AttrMap *map, Node *expr)
{
	Bitmapset  *atts = NULL;

	pull_varattnos(expr, 1, &atts);
	for (int k = -1; (k = bms_next_member(atts, k)) >= 0;)
		if (k + FirstLowInvalidHeapAttributeNumber <= 0 || map->attnums[k + FirstLowInvalidHeapAttributeNumber - 1] == 0)
			return false;
	return true;
}

static void
load_generated(AggPlan *p)
{
	Relation rel = table_open(p->relid, NoLock);
	TupleDesc desc = RelationGetDescr(rel);
	AttrMap    *map = host_as_plan(p, desc->natts);

	for (int a = 1; a <= desc->natts; a++)
	{
		const Form_pg_attribute att = TupleDescAttr(desc, a - 1);
		GeneratedColumn *g;
		Node	   *expr;
		bool		whole_row;

		if (att->attgenerated != ATTRIBUTE_GENERATED_STORED || att->attisdropped || map->attnums[a - 1] == 0)
			continue;
		expr = (Node *) expression_planner((Expr *) build_column_default(rel, a));
		if (!plan_has_atts(map, expr))
			continue;
		g = palloc(sizeof(*g));
		g->expr = map_variable_attnos(expr, 1, 0, map, InvalidOid, &whole_row);
		ChangeVarNodes(g->expr, 1, p->rel->relid, 0);
		g->var = makeVar(p->rel->relid, map->attnums[a - 1], att->atttypid, att->atttypmod, att->attcollation, 0);
		p->generated = lappend(p->generated, g);
	}
	p->generated_loaded = true;
	table_close(rel, NoLock);
}

static bool
generated_expr_of(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	if (!p->is_table || IsA(e, Var))
		return false;
	if (!p->generated_loaded)
		load_generated(p);
	foreach_ptr(GeneratedColumn, g, p->generated)
		if (equal(e, g->expr) && !unmatched_nonstrict(p, e) && column_of(p, (Expr *) g->var, false, out))
			return true;
	return false;
}

/* An expression of the query that is a column of the host: an index expression or a stored generated column */
bool
sift_agg_plan_expr_column(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	return index_expr_of(p, e, out) || generated_expr_of(p, e, out);
}

/* jsonb_array_length(doc) or of doc -> 'key', of a list the paths option declares: the member whose leaf is the group of the list, which holds the number of its elements */
static bool
array_length_of(const AggPlan *p, const SiftAggRel *rel, const Expr *e, SiftAggCol *out, List **path)
{
	const FuncExpr *f = (const FuncExpr *) e;
	const Var  *doc;
	int			att,
				group;

	if (!IsA(e, FuncExpr) || f->funcid != F_JSONB_ARRAY_LENGTH || rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->array_length ||
		(doc = sift_agg_doc_chain(linitial(f->args), path)) == NULL || list_length(*path) > 1 || !sift_agg_json_doc_att(rel, (const Expr *) doc, &att) ||
		(group = sift_agg_unnest_group_of(&p->leaves, att, *path != NIL ? strVal(linitial(*path)) : NULL)) < 0)
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = INT4OID,.jleaf = group + 1};
	return true;
}

static bool
unnest_member_type_ok(Oid typid)
{
	return typid == FLOAT8OID || typid == FLOAT4OID || typid == INT8OID || typid == INT4OID || typid == INT2OID;
}

/* a member of a document read by a path, or the length of a list: the column, the member in the spec (sift_agg_member_col); the value of a path the index declares is its leaf alone */
static bool
member_of(AggPlan *p, const SiftAggRel *rel, const Expr *e, SiftAggCol *out)
{
	List	   *path;
	List	   *member;
	int			at = 0;
	const bool	length = array_length_of(p, rel, e, out, &path);

	if (!length && (!(p->members || (rel->ops != NULL && rel->ops->jsonb != NULL && rel->ops->jsonb->exact_values)) || !sift_agg_json_map_member(rel, e, out, &path)))
		return false;
	const bool	numeric_match = path != NIL && IsA(llast(path), Const);

	/* Unnest map_member() decodes map value leaves as SVEC_F64; integer/text maps cannot be read there. */
	if (p->xseed != NULL && p->xseed->unnest && !length &&
		sift_agg_rel_leaves(rel)->cols[out->jleaf - 1].parent >= 0 &&
		sift_agg_rel_leaves(rel)->cols[out->jleaf - 1].store != SIFT_COLS_F8 &&
		sift_agg_rel_leaves(rel)->cols[out->jleaf - 1].store != SIFT_COLS_F4)
		return false;
	if (p->xseed != NULL && p->xseed->unnest && !numeric_match && out->typid != FLOAT8OID && !out->jsonb_cast &&
		sift_agg_rel_leaves(rel)->cols[out->jleaf - 1].parent >= 0 &&
		(!sift_agg_plan_unnest_keys(p) || sift_agg_rel_leaves(rel)->cols[out->jleaf - 1].store != SIFT_COLS_F8 || !unnest_member_type_ok(out->typid)))
		return false;
	if (path == NIL && !length)
		return true;
	if (p->xseed != NULL && p->xseed->unnest && !sift_agg_plan_unnest_keys(p) && !length && !out->jsonb_cast && !numeric_match &&
		(out->typid == BOOLOID || out->typid == INT2OID || out->typid == INT4OID || out->typid == INT8OID))
		return false;
	member = list_concat(list_make3(makeInteger(out->attno), makeInteger(out->jleaf - 1), makeInteger((int) out->typid)), path);
	foreach_ptr(List, known, p->spec.jmembers)
	{
		at++;
		if (equal(known, member))
		{
			out->jmember = at;
			return true;
		}
	}
	if (list_length(p->spec.jmembers) == SIFT_AGG_MAX_JMEMBERS)
		return false;
	p->spec.jmembers = lappend(p->spec.jmembers, member);
	out->jmember = list_length(p->spec.jmembers);
	return true;
}

/* the virtual attribute of the member of a map e reads; InvalidAttrNumber: none */
static int
map_member_vatt(void *arg, const Expr *e, Oid *typid)
{
	AggPlan	   *p = arg;
	const SiftAggRel rel = sift_agg_plan_rel(p);
	SiftAggCol	col;

	if (!member_of(p, &rel, e, &col))
		return InvalidAttrNumber;
	*typid = col.typid;
	return sift_agg_col_input_attno(&col);
}

/* the flag of the test of the elements e is, or the member of a map it reads */
static int
member_vatt(void *arg, const Expr *e, Oid *typid)
{
	const int	flag = sift_agg_unnest_test_vatt(arg, e);

	if (flag == InvalidAttrNumber)
		return map_member_vatt(arg, e, typid);
	*typid = BOOLOID;
	return flag;
}

bool
sift_agg_read_numeric_path(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	SiftAggRel rel = sift_agg_plan_rel(p);
	List *path;

	rel.numeric_paths = p->numeric_paths && rel.ops != NULL && rel.ops->jsonb != NULL && rel.ops->jsonb->paths_exact != NULL;
	return rel.numeric_paths && e != NULL && exprType((const Node *) e) == NUMERICOID &&
		(sift_agg_json_read(&rel, index_docs_as_columns(p, e), out) || sift_agg_json_map_member(&rel, e, out, &path));
}

/* A column the scan reads as a value: a column of the index, the text or the float8 of a key of a jsonb document, a payload column of a dimension or the element of the unnest */
bool
sift_agg_read_of(AggPlan *p, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	const SiftAggRel rel = sift_agg_plan_rel(p);

	return column_of(p, e, numeric_ok, out) || sift_agg_plan_expr_column(p, e, out) ||
		sift_agg_json_read(&rel, index_docs_as_columns(p, e), out) || member_of(p, &rel, e, out) || sift_agg_plan_read_column(p, e, numeric_ok, out);
}

bool
sift_agg_resolve_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	return column_of(ctx, e, numeric_ok, out) || sift_agg_unnest_column(ctx, e, out);
}

/* A jsonb document attribute the format hands over whole, as the Datum of its row, to the expressions PostgreSQL evaluates over it */
bool
sift_agg_plan_doc_column(const AggPlan *p, const Expr *e, SiftAggCol *out)
{
	const Var  *v = (const Var *) e;
	int			att;

	if (e == NULL || !IsA(e, Var) || v->varno != p->rel->relid || v->varlevelsup != 0 || v->vartype != JSONBOID)
		return false;
	att = host_attno(p, v->varattno);
	if (att == 0 || !host_holds(p, att, SAGG_C_DATUM))
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = JSONBOID};
	return true;
}

/* the columns of an expression PostgreSQL computes: a numeric and a type the native vectors do not hold are datums, so a NaN is the value it is */
static bool
resolve_datum_column(void *ctx, const Expr *e, bool numeric_ok, SiftAggCol *out)
{
	return datum_column_of(ctx, e, out) || sift_agg_plan_doc_column(ctx, e, out) || sift_agg_plan_read_column(ctx, e, numeric_ok, out) || sift_agg_unnest_column(ctx, e, out);
}

static int
add_derive(AggPlan *p, const SiftAggDerive *d)
{
	for (int i = 0; i < p->spec.nderive; i++)
		if (memcmp(&p->spec.derive[i], d, sizeof(SiftAggDerive)) == 0)
			return i + 1;
	if (p->spec.nderive >= sift_limit(agg_derived, SIFT_AGG_MAX_DERIVE))
		return 0;
	p->spec.derive[p->spec.nderive] = *d;
	return ++p->spec.nderive;
}

bool
sift_agg_gen_raises(const List *aggs)
{
	foreach_ptr(Aggref, a, aggs)
		if (agg_node_may_raise((Node *) a->args) || agg_node_may_raise((Node *) a->aggdirectargs) ||
			agg_node_may_raise((Node *) a->aggfilter) || agg_sort_raises(a->aggorder, a->args) ||
			agg_sort_raises(a->aggdistinct, a->args) || a->aggfnoid >= FirstNormalObjectId ||
			(a->aggkind != AGGKIND_NORMAL && a->aggdirectargs != NIL) || agg_aggref_trans_raises(a))
			return true;
	return false;
}

/*
 * A piped join keeps every fact row (no series, residual or ON conditions, computed keys, or non-LEFT/lateral dimensions) and has no raising post-join expression or generic aggregate that would reorder errors against a pre-join derivation.
 */
bool
sift_agg_piped_keeps_fact(const AggPlan *p)
{
	const SiftAggExt *x = p->xseed;

	if (x->series.lo > 0 || x->resid != NIL || x->kexpr != NIL ||
		(x->jexpr != NIL && (p->root != NULL ? agg_planned_virtual_expr_may_raise(p->root, (Node *) x->jexpr) : agg_node_may_raise((Node *) x->jexpr))) ||
		sift_agg_gen_raises(p->spec.gen_written) || sift_agg_gen_raises(p->spec.genref))
		return false;
	for (int d = 0; d < x->ndims; d++)
		if ((x->dim[d].mode != SAGG_J_LEFT_EQUI && x->dim[d].mode != SAGG_J_RANGE_LEFT) ||
			x->on[d] != NIL || x->dim[d].first_row || x->dim[d].probed)
			return false;
	return true;
}

static bool
expr_may_raise(const AggPlan *p, const Expr *e)
{
	return p->root != NULL ? agg_planned_expr_may_raise(p->root, (Node *) e) : agg_node_may_raise((Node *) e);
}

/*
 * the derivations the scan computes before the pipe of a join are those of PostgreSQL's evaluator (agg/expr/pg.h) over columns of the fact table and of the element of its unnest: the pipe has a vector
 * for each, which the rows of a RIGHT or FULL join's dimension that no fact row matched have NULL, as an expression that is NULL on NULL inputs has them. Any other is one of the joined rows
 * (sift_agg_star_joined_col)
 */
static bool
join_derive_ok(const AggPlan *p, const Expr *e)
{
	if (p->xseed == NULL)
		return true;
	if (sift_agg_ext_piped(p->xseed) && !sift_agg_piped_keeps_fact(p) && expr_may_raise(p, e))
		return false;
	if (unmatched_nonstrict(p, e))
		return false;
	foreach_ptr(Var, v, pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS))
		if (v->varno != p->rel->relid && (p->elem_rel == NULL || v->varno != p->elem_rel->relid))
			return false;
	return true;
}

/* the pipe of a star join carries the vector of a derivation through the dimensions, so it needs one type for the whole scan (the unnest's carries its own) */
static bool
pipe_carries(const AggPlan *p, const SiftAggDerive *d)
{
	return p->xseed == NULL || p->xseed->unnest || sift_agg_derive_vec_typed(d);
}

/* e is a key or argument the scan computes (agg/plan/rewrite.h): col is its column, typed as e */
bool
sift_agg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col)
{
	const SiftAggResolver rs = {sift_agg_resolve_column, p, p->xseed != NULL && p->xseed->unnest};
	SiftAggDerive d;
	Oid			restype;
	int			at;

	if (p->pg_derive || !join_derive_ok(p, e) || !sift_agg_derive_of(&rs, e, key, &d, &restype) || !pipe_carries(p, &d) || (at = add_derive(p, &d)) == 0)
		return false;
	p->derive_raises |= expr_may_raise(p, e);
	*col = (SiftAggCol) {.attno = d.src.attno,.typid = restype,.scale = d.kind == SVD_NUM_EXPR ? (int) d.aux : 0,.derive = at};
	return true;
}

/* the attribute of the host the document is: of an index, also its expression column that index_docs_as_columns made a column */
static int
doc_attno(const AggPlan *p, const Var *doc)
{
	const int	col = doc->varattno - SIFT_AGG_IXPR_VATT;

	return !p->is_table && col > 0 && col <= p->index->ncolumns ? col : host_attno(p, doc->varattno);
}

/* a use of a jsonb document in e that is no chain of -> and ->> over a path the index declares: the index does not hold what it reads (a format that declares no paths holds the keys it shreds); a format that cannot read the value of a key its leaf cannot hold leaves every use to its legacy planner */
static bool
undeclared_doc_walker(Node *n, const AggPlan *p)
{
	List	   *path;
	const Var  *doc;

	if (n == NULL)
		return false;
	doc = sift_agg_doc_chain((const Expr *) n, &path);
	if (doc == NULL || doc->varno != p->rel->relid || doc->varlevelsup != 0)
		return expression_tree_walker(n, undeclared_doc_walker, (void *) p);
	if (sift_agg_vatt_is_member(doc->varattno) || p->ops->jsonb == NULL || p->ops->jsonb->path_declared == NULL || p->is_table)
		return false;
	return path == NIL || !p->ops->jsonb->path_declared(p->relid, p->is_table, store_att(p, doc_attno(p, doc)), path);
}

/*
 * a cast of the jsonb of a key of a document to a number in e where a JSON null raises (before PostgreSQL 18): the member read of the key takes no such cast, and PostgreSQL's evaluator would raise
 * the error of the first row of the batches, which are not in the order of the heap
 */
static bool
casts_key_jsonb(Node *n, void *context)
{
	List	   *path;

	if (n == NULL)
		return false;
	if (IsA(n, FuncExpr) && list_length(((FuncExpr *) n)->args) == 1 && sift_agg_jsonb_number_cast(((FuncExpr *) n)->funcid) &&
		sift_agg_doc_chain(linitial(((FuncExpr *) n)->args), &path) != NULL)
		return true;
	return expression_tree_walker(n, casts_key_jsonb, context);
}

/* IS [NOT] NULL of a shredded document as the test of the value of its presence leaf, which the scan reads as a column, where the document is read no other way */
static Node *
doc_nulls_mutator(Node *n, const AggPlan *p)
{
	int			att;
	Var		   *present;

	if (n != NULL && IsA(n, NullTest) && !((const NullTest *) n)->argisrow && (present = sift_agg_doc_present_var(p, ((const NullTest *) n)->arg, &att)) != NULL)
	{
		NullTest   *nt = copyObject((NullTest *) n);

		nt->arg = (Expr *) present;
		return (Node *) nt;
	}
	return expression_tree_mutator(n, doc_nulls_mutator, (void *) p);
}

Expr *
sift_agg_doc_nulls_as_presence(const AggPlan *p, Expr *e)
{
	return (Expr *) doc_nulls_mutator((Node *) e, p);
}

typedef struct MemberVarCtx
{
	AggPlan	   *p;
	int			in_short;
} MemberVarCtx;

/* n with each read of the value of a member of jsonb_each that a column of the element holds (its cast, or its type test and cast) as the virtual Var of that column, which the evaluator reads as an input */
static Node *
member_value_vars_mutator(Node *n, MemberVarCtx *c)
{
	SiftAggCol	col;

	if (n == NULL)
		return NULL;
	if (!(c->in_short > 0 && agg_node_may_raise(n)) &&
		(IsA(n, FuncExpr) || IsA(n, CoerceViaIO) || IsA(n, CaseExpr)) &&
		sift_agg_unnest_column(c->p, (const Expr *) n, &col) && col.src == SAGG_SRC_ELEM)
		return (Node *) makeVar(c->p->elem_rel->relid, (AttrNumber) (SIFT_AGG_ELEM_VATT + col.slot), col.typid, -1, exprCollation(n), 0);
	return sift_agg_short_mutator(n, (Node *(*)(Node *, void *)) member_value_vars_mutator, c, c->p->root, &c->in_short);
}

static Node *
member_value_vars(Node *n, AggPlan *p)
{
	MemberVarCtx c = {.p = p};

	return member_value_vars_mutator(n, &c);
}

/* e is a key or argument PostgreSQL's executor computes from columns of the scan (agg/expr/pg.h): col is its column, typed as e; an argument has a native vector or holds datums an exact distinct
 * set takes (sift_dkey_datum_type), a key may be of any type that can be grouped */
bool
sift_agg_pg_derived_col(AggPlan *p, Expr *e, bool key, SiftAggCol *col)
{
	const SiftAggResolver rs = {p->elem_rel != NULL ? sift_agg_resolve_column : resolve_datum_column, p, false, p->elem_rel != NULL ? p->elem_rel->relid : 0};
	const SiftAggRel rel = sift_agg_plan_rel(p);
	SiftAggDerive d = {0};
	Oid			restype;
	bool		datum;
	int			at;
	bool		below;

	e = index_exprs_as_columns(p, e);
	if (p->elem_rel != NULL && p->xseed->elem.fn >= SAGG_E_EACH)
		e = (Expr *) member_value_vars((Node *) e, p);
	if (SIFT_JSON_NULL_CAST_RAISES && casts_key_jsonb((Node *) e, NULL))
		return false;
	e = (Expr *) doc_nulls_mutator((Node *) sift_agg_elem_reads_as_vars(p, sift_agg_json_vars(&rel, sift_agg_tests_split(p, e), true, false, member_vatt, p)), p);
	if (undeclared_doc_walker((Node *) e, p))
		return false;
	if (!join_derive_ok(p, e))
		return !p->unmatched_null && !sift_agg_placeholder_below_join((Node *) e) && sift_agg_star_joined_col(p, e, key, col);
	below = !equal(e, sift_agg_placeholder_above_join((Node *) e));
	e = (Expr *) sift_agg_placeholder_strip((Node *) e);
	if (!sift_agg_pgexpr_derive_of(p->root, &rs, p->rel->relid, e, !below && (key || p->xseed != NULL), &d, &restype, &p->spec.pgexpr))
		return false;
	datum = !key && !sift_agg_type_native(restype) && sift_dkey_datum_type(restype);
	if (!(sift_agg_type_native(restype) || datum || (key && sift_agg_type_generic(restype) && sift_genkey_supported(restype))) || (at = add_derive(p, &d)) == 0)
		return false;
	p->derive_raises |= expr_may_raise(p, e);
	*col = (SiftAggCol) {.attno = d.src.attno,.typid = restype,.scale = datum ? SIFT_AGG_SCALE_DATUM : 0,.derive = at,.collid = exprCollation((Node *) e)};
	return true;
}
