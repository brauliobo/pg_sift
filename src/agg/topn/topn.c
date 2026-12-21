/*
 * agg/topn/topn.c - the path of Sift Top-N: the query is recognized at UPPERREL_ORDERED, the keys (columns, or members of a jsonb document) and the clauses are checked against the index, and
 * the plan carries them to the node (agg/topn/node.c).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/transam.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "common/int.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"
#include "agg/plan_id.h"
#include "agg/test_gucs.h"

#include "agg/agg.h"
#include "agg/jsonpath.h"
#include "agg/plan/ast.h"
#include "core/compat.h"
#include "agg/safety.h"
#include "agg/source_rel.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/gpu.h"
#include "agg/ht/ht.h"
#include "agg/explain.h"
#include "agg/refuse.h"
#include "agg/par/pg.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/unique_key.h"
#include "agg/settings.h"
#include "core/errctx.h"
#include "core/explain.h"
#include "core/memtrack.h"


/* the key types whose int64 is in the order of the type: integers and dates and timestamps as they are, float8 by sift_f64_order_i64, a numeric of at most 18 digits as its scaled integer */
static bool
int_order_type(Oid typid)
{
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case FLOAT8OID:
			return true;
		default:
			return false;
	}
}

/* the parameter of an initplan as the initplan that sets it: a plan that is not made yet has no ancestors to name the parameter by */
static Node *
initplan_mutator(Node *n, PlannerInfo *root)
{
	if (n != NULL && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC)
		foreach_node(SubPlan, sp, root->init_plans)
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return copyObject((Node *) sp);
	return expression_tree_mutator(n, initplan_mutator, root);
}

/* a sort key as the statement names it, whichever of its relations the key reads */
static char *
sort_key_text(PlannerInfo *root, Node *e)
{
	return sift_agg_deparse_planning(root, initplan_mutator(e, root), false);
}

List *
sift_agg_topn_desc(PlannerInfo *root, int nkeys)
{
	const Query *q = root->parse;
	List	   *keys = NIL;

	foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, nkeys))
	{
		bool		desc;

		get_equality_op_for_ordering_op(sgc->sortop, &desc);
		keys = lappend(keys, makeString(psprintf("%s%s%s", sort_key_text(root, (Node *) get_sortgroupclause_expr(sgc, q->targetList)),
								desc ? " DESC" : "", sgc->nulls_first == desc ? "" : sgc->nulls_first ? " NULLS FIRST" : " NULLS LAST")));
	}
	return keys;
}

int64
sift_agg_topn_bound(const Node *limit, const Node *offset)
{
	const Const *l = (const Const *) limit,
			   *o = (const Const *) offset;
	int64		sum;

	if (limit != NULL && IsA(limit, Const) && !l->constisnull && (offset == NULL || (IsA(offset, Const) && !o->constisnull)) &&
		!pg_add_s64_overflow(DatumGetInt64(l->constvalue), offset == NULL ? 0 : DatumGetInt64(o->constvalue), &sum))
		return sum;
	return -1;
}

void
sift_agg_topn_explain(ExplainState *es, const List *keys, int64 bound, bool prefix, bool ties)
{
	List	   *labels = NIL;

	foreach_node(String, key, keys)
		labels = lappend(labels, strVal(key));
	ExplainPropertyList(prefix ? "Presorted Key" : "Sort Key", labels, es);
	if (bound >= 0)
		ExplainPropertyInteger("Row Bound", NULL, bound, es);
	else if (bound == -1)
		ExplainPropertyText("Row Bound Source", "Query parameters", es);
	if (ties)
		ExplainPropertyBool("Includes Ties", true, es);
}

/* the key types a sift_table orders as the rows of its table: the sort of its winners is the query's own, whose comparator and collation order the stored value exactly */
static bool
table_key_type_ok(Oid typid)
{
	switch (typid)
	{
		case UUIDOID:
		case BYTEAOID:
		case TEXTOID:
		case VARCHAROID:
		case BPCHAROID:
		case NAMEOID:
		case NUMERICOID:
			return true;
		default:
			return int_order_type(typid);
	}
}

static bool
index_key_type_ok(const SiftAggInCol *c)
{
	return c->typid == NUMERICOID ? c->type == SVEC_NUM64 : c->type == SVEC_STRVIEW || int_order_type(c->typid);
}

/* Text and numeric keys use the query's comparator and collation. Format 1 sift_table stays on Sift Ordered Scan for sorted run heads. */
bool
sift_agg_topn_tournament_keys_ok(const SiftAggTopNSpec *spec)
{
	const SiftStoreOps *ops = spec->is_table ? sift_store_ops_for_oid(spec->indexoid, true) : NULL;

	if (spec->is_table && (ops == NULL || strcmp(ops->name, "f2") != 0))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
		if (spec->keyexpr[k] != NULL || !int_order_type(spec->key[k].typid))
			return false;
	return true;
}

/* The external parameter a count is: bare, or under the implicit cast to int8 of an int2 or int4 one (PREPARE q(int) .. LIMIT $1) */
static const Param *
count_param(const Node *n)
{
	if (IsA(n, FuncExpr) && (((const FuncExpr *) n)->funcid == F_INT8_INT4 || ((const FuncExpr *) n)->funcid == F_INT8_INT2))
		n = linitial(((const FuncExpr *) n)->args);
	return IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN ? (const Param *) n : NULL;
}

/* A count the query gives as an int8 constant or an external parameter of an integer type (NULL: not given) */
static bool
count_ok(const Node *n)
{
	const Param *prm;

	if (n == NULL || IsA(n, Const))
		return n == NULL || ((const Const *) n)->consttype == INT8OID;
	prm = count_param(n);
	return prm != NULL && (prm->paramtype == INT8OID || prm->paramtype == INT4OID || prm->paramtype == INT2OID);
}

bool
sift_agg_topn_count_value(const ParamListInfo params, const Node *n, int64 *out)
{
	const Param *param;
	ParamExternData work;
	const ParamExternData *prm;

	if (n == NULL)
		return false;
	if (IsA(n, Const))
	{
		*out = ((const Const *) n)->constisnull ? 0 : DatumGetInt64(((const Const *) n)->constvalue);
		return !((const Const *) n)->constisnull;
	}
	param = count_param(n);
	prm = params->paramFetch != NULL ? params->paramFetch(params, param->paramid, false, &work) : &params->params[param->paramid - 1];
	*out = prm->isnull ? 0 : param->paramtype == INT8OID ? DatumGetInt64(prm->value) : param->paramtype == INT4OID ? DatumGetInt32(prm->value) : DatumGetInt16(prm->value);
	return !prm->isnull;
}

static double
plan_rows(const Node *limit, const Node *offset)
{
	const Const *l = (const Const *) limit,
			   *o = (const Const *) offset;

	return (IsA(limit, Const) && !l->constisnull ? (double) DatumGetInt64(l->constvalue) : SIFT_AGG_PARAM_ROWS) +
		(offset == NULL ? 0 : IsA(offset, Const) && !o->constisnull ? (double) DatumGetInt64(o->constvalue) : 0);
}

/* an output the node does not sort by may raise: PostgreSQL computes it for every row it sorts, the projection above the node for the winners alone (a sort key is checked with the key) */
static bool
outputs_may_raise(PlannerInfo *root, const Query *q)
{
	foreach_node(TargetEntry, te, q->targetList)
		if (get_sortgroupref_clause_noerr(te->ressortgroupref, q->sortClause) == NULL && agg_planned_expr_may_raise(root, (Node *) te->expr))
			return true;
	return false;
}

static bool
shape_ok(PlannerInfo *root, SiftAggTopNSpec *spec)
{
	const Query *q = root->parse;
	const Const *l = (const Const *) q->limitCount,
			   *o = (const Const *) q->limitOffset;

	if (!sift_enable_agg || q->commandType != CMD_SELECT || q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->hasWindowFuncs ||
		q->hasTargetSRFs || q->distinctClause != NIL || q->setOperations != NULL || q->rowMarks != NIL || q->sortClause == NIL ||
		list_length(q->sortClause) > SIFT_TOURN_MAX_KEYS || q->limitCount == NULL || !count_ok(q->limitCount) || !count_ok(q->limitOffset) ||
		outputs_may_raise(root, q) || (IsA(l, Const) && (l->constisnull || DatumGetInt64(l->constvalue) <= 0)))
		return false;
	if (q->limitOffset != NULL && IsA(o, Const) && !o->constisnull && DatumGetInt64(o->constvalue) < 0)
		return false;
	spec->limit = q->limitCount;
	spec->offset = q->limitOffset;
	spec->with_ties = q->limitOption == LIMIT_OPTION_WITH_TIES;
	return q->limitOption == LIMIT_OPTION_COUNT || spec->with_ties;
}

typedef struct TopNPlan
{
	PlannerInfo *root;
	RelOptInfo *rel;
	RelOptInfo *out;
	const SiftAggRelSource *src;
	const IndexOptInfo *index;	/* NULL for a sift_table */
	SiftAggTopNSpec spec;
	SiftAggInput in;
	List	   *scan_tlist;
	List	   *quals;
	Var		   *lead;			/* the first sort key */
} TopNPlan;

/* the key of a Var: of a table the column to fetch, of an index the column of the input the tournament reads */
static bool
key_col(TopNPlan *p, const Var *v, SiftAggCol *key)
{
	int			slot;

	if (p->spec.is_table)
	{
		*key = (SiftAggCol) {.attno = v->varattno,.typid = v->vartype};
		return table_key_type_ok(v->vartype);
	}
	slot = v->vartype == TEXTOID || v->vartype == VARCHAROID ? sift_agg_input_add_text(&p->in, v) : sift_agg_input_add_var(&p->in, v);
	if (slot < 0 || !index_key_type_ok(&p->in.col[slot]))
		return false;
	*key = (SiftAggCol) {.attno = p->in.col[slot].attno,.typid = p->in.col[slot].typid,.scale = p->in.col[slot].scale};
	return true;
}

static bool json_member(const Node *n, Index relid, Oid fn);

/* a jsonb document of the relation: its column, or a member `doc -> 'k'` of one */
static bool
json_doc(const Node *n, Index relid)
{
	const Var  *v = (const Var *) n;

	if (IsA(n, Var))
		return v->varno == relid && v->varlevelsup == 0 && v->varattno > 0 && v->vartype == JSONBOID;
	return json_member(n, relid, F_JSONB_OBJECT_FIELD);
}

/* `doc -> 'k'` (fn F_JSONB_OBJECT_FIELD) or `doc ->> 'k'` (F_JSONB_OBJECT_FIELD_TEXT) of a document of the relation, by a constant key */
static bool
json_member(const Node *n, Index relid, Oid fn)
{
	const OpExpr *op = (const OpExpr *) n;

	return IsA(n, OpExpr) && get_opcode(op->opno) == fn && IsA(lsecond(op->args), Const) && !((const Const *) lsecond(op->args))->constisnull &&
		json_doc(linitial(op->args), relid);
}

/* what a builtin cast takes its value of: (doc ->> 'k')::float8 by its text, (doc -> 'k')::numeric(10, 2) by a cast function and constants of its typmod; n when it is no cast */
static const Node *
uncast(const Node *n)
{
	const FuncExpr *f = (const FuncExpr *) n;

	if (IsA(n, RelabelType) || IsA(n, CoerceViaIO))
		return uncast((Node *) (IsA(n, RelabelType) ? ((const RelabelType *) n)->arg : ((const CoerceViaIO *) n)->arg));
	if (!IsA(n, FuncExpr) || f->funcformat == COERCE_EXPLICIT_CALL || f->funcid >= FirstNormalObjectId)
		return n;
	foreach_ptr(Node, arg, list_copy_tail(f->args, 1))
		if (!IsA(arg, Const))
			return n;
	return uncast(linitial(f->args));
}

/* PostgreSQL may read the rows in the order of the statement and stop at the K-th: a plan of its own (not disabled) that does not sort every row of its input */
static bool
pg_reads_in_order(const RelOptInfo *out)
{
	foreach_ptr(Path, path, out->pathlist)
	{
		Path	   *in = path;

		while (IsA(in, ProjectionPath) || IsA(in, GatherMergePath))
			in = IsA(in, ProjectionPath) ? ((ProjectionPath *) in)->subpath : ((GatherMergePath *) in)->subpath;
		if (!IsA(path, CustomPath) && !sift_path_disabled(path) && !IsA(in, SortPath))
			return true;
	}
	return false;
}

/* A key that is a member of a jsonb document of the relation, or a builtin cast of one, of a builtin type: the sort run computes it with PostgreSQL's expression on every row the WHERE keeps,
 * as PostgreSQL's sort does, so a cast that raises for a row raises here too; unless PostgreSQL reads the rows in the order of the key (an index of the expression) and stops at the K-th */
static bool
json_key(TopNPlan *p, Node *sort, int k)
{
	const Oid	typid = exprType(sort);

	if ((!json_member(uncast(sort), p->rel->relid, F_JSONB_OBJECT_FIELD_TEXT) && !json_member(uncast(sort), p->rel->relid, F_JSONB_OBJECT_FIELD)) ||
		typid >= FirstNormalObjectId || contain_volatile_functions(sort) || (agg_planned_expr_may_raise(p->root, sort) && pg_reads_in_order(p->out)))
		return false;
	p->spec.key[k] = (SiftAggCol) {.typid = typid};
	p->spec.keyexpr[k] = copyObject(sort);
	return true;
}

static bool
compile_keys(TopNPlan *p)
{
	const Query *q = p->root->parse;

	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		Node	   *sort = (Node *) get_sortgroupclause_expr(sgc, q->targetList);
		const Node *e = sift_strip_relabel(sort);
		SiftAggTopNSpec *s = &p->spec;
		bool		reverse;

		if (!OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &reverse)))
			return false;
		if (IsA(e, Var) ? exprType(sort) != exprType(e) || ((Var *) e)->varno != p->rel->relid || !key_col(p, (Var *) e, &s->key[s->nkeys]) :
			!json_key(p, sort, s->nkeys))
			return false;
		s->order[s->nkeys] = (SiftTournKey) {.desc = reverse,.nulls_first = sgc->nulls_first};
		s->sortop[s->nkeys] = sgc->sortop;
		s->collation[s->nkeys] = exprCollation(sort);
		if (s->nkeys == 0)
		{
			p->lead = IsA(e, Var) ? (Var *) e : NULL;
			if (sift_agg_var_nonnull(p->root, p->rel, p->lead))
				s->order[0].nulls_first = reverse;
		}
		s->nkeys++;
	}
	return true;
}

/* The place (0-based) in the tuples the node outputs of the column of the index whose number is col (1-based); -1: it is not one of them */
static int
tlist_pos(const List *tlist, const SiftAggInput *in, int col)
{
	int			i = 0;

	foreach_node(TargetEntry, te, (List *) tlist)
	{
		if (((Var *) te->expr)->varattno == sift_agg_input_attno(in, col))
			return i;
		i++;
	}
	return -1;
}

/* the columns the node outputs are those of the table, read by the source from wherever it holds them: any plain column of the relation */
static bool
compile_outputs(TopNPlan *p)
{
	p->scan_tlist = sift_agg_scan_tlist(p->out->reltarget->exprs, p->rel->relid, T_Invalid);
	foreach_node(TargetEntry, te, p->scan_tlist)
		if (((Var *) te->expr)->varattno <= 0)
			return false;
	for (int k = 0; k < p->spec.nkeys; k++)
		if (p->spec.keyexpr[k] == NULL && tlist_pos(p->scan_tlist, &p->in, p->spec.key[k].attno) < 0)
			return false;
	return p->scan_tlist != NIL;
}

/* the tournament tests the WHERE on the rows of the granules it reads alone, PostgreSQL on every row it sorts or reads in the order of an index: a WHERE that may raise keeps its plan */
static Plan *sift_agg_topn_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

static bool
compile_quals(TopNPlan *p)
{
	SiftAggVexpr probe;

	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
	{
		if (ri->pseudoconstant)
			return false;
		p->quals = lappend(p->quals, ri->clause);
	}
	return !agg_planned_rinfos_may_raise(p->root, p->rel->baserestrictinfo) && sift_agg_vexpr_quals(CurrentMemoryContext, p->quals, p->rel->relid, NULL, &p->in, &probe);
}

const CustomPathMethods sift_agg_topn_path_methods = {"Sift Top-N", sift_agg_topn_plan_path, NULL};

/* Whether the leading key reads in the order of the parts, or in the reverse of it (NULLs at the other end): the tournament then reads from the best granule on and stops where the rows are enough */
bool
sift_agg_topn_leading_key_ordered(const SiftAggTopNSpec *spec)
{
	const int	att = spec->key[0].attno;

	return !spec->is_table && sift_agg_col_order_ok(spec->key[0].typid, spec->collation[0], true) && sift_agg_rel_sorted_by(spec->indexoid, false, &att, 1) &&
		spec->order[0].desc == spec->order[0].nulls_first;
}

/* How far the granules follow the leading key, best first: all the way when the parts are sorted by it, else as far as its column follows the order of the rows (the zones of the granules
 * then hold ranges of it that barely overlap, and the tournament stops as soon as one of the next cannot beat the rows it holds) */
static double
leading_key_clustered(const TopNPlan *p)
{
	const int	att = p->spec.key[0].attno;

	if (!p->spec.is_table && sift_agg_col_order_ok(p->spec.key[0].typid, p->spec.collation[0], true) &&
		sift_agg_rel_sorted_by(p->spec.indexoid, false, &att, 1))
		return 1.0;
	return sift_agg_var_clustered(p->root, (Node *) p->lead, 0);
}

static List *
keyexprs(const SiftAggTopNSpec *spec)
{
	List	   *l = NIL;

	for (int k = 0; k < spec->nkeys; k++)
		if (spec->keyexpr[k] != NULL)
			l = lappend(l, spec->keyexpr[k]);
	return l;
}

/* The walk estimate counts OFFSET entries even when the tournament source can skip their heap fetches. */
static double
index_walk_rows(TopNPlan *p, double k, bool allow_quals)
{
	const SiftOrderOps *order = p->spec.is_table ? NULL : sift_store_order_ops(p->spec.indexoid, false);
	SiftAggSpec	walk;
	const double sel = allow_quals && p->quals != NIL ? Max(p->rel->rows / Max(p->rel->tuples, 1.0), 1e-9) : 1.0;

	if (order == NULL || order->walk_rows == NULL || keyexprs(&p->spec) != NIL || (!allow_quals && p->quals != NIL) || k <= 0 || k > SIFT_TOURN_MAX_K || p->spec.with_ties)
		return -1;
	walk = (SiftAggSpec) {.relid = p->spec.indexoid,.rows = true,.nkeys = p->spec.nkeys,.key = p->spec.key,.topk = (uint32) k,.ntopk = p->spec.nkeys,
		.topk_item[0] = {.sortop = p->spec.sortop[0],.collid = p->spec.collation[0],.nulls_first = p->spec.order[0].nulls_first}};
	return order->walk_rows(&walk, sel);
}

static double
index_total(TopNPlan *p, double k, double page)
{
	const double sel = Max(p->rel->rows / Max(p->rel->tuples, 1.0), 1e-9);
	const bool	ordered = sift_agg_topn_leading_key_ordered(&p->spec);
	const double clustered = leading_key_clustered(p);
	const double walked = index_walk_rows(p, k, false);
	const double read = clustered * Min(p->rel->tuples, k / sel + 4.0 * SIFT_VEC_LEN) + (1.0 - clustered) * p->rel->tuples;
	const Query *q = p->root->parse;
	PathTarget target = {.exprs = get_sortgrouplist_exprs(q->sortClause, q->targetList)};
	RelOptInfo scan_rel = *p->rel;
	Cost		open,
				scan;

	const bool	has_param = p->quals != NIL && agg_node_has_param((const Node *) p->quals);
	const SiftStoreOps *ops = sift_store_ops_for_oid(p->spec.indexoid, p->spec.is_table);
	const bool	defers_secondary = !p->spec.is_table && ops != NULL && strcmp(ops->name, "f2") == 0;
	double		keys_cost = has_param ? 1.0 : (double) p->spec.nkeys;

	if (!has_param && defers_secondary && p->spec.nkeys > 1 && p->lead != NULL)
	{
		VariableStatData vd;
		bool		isdefault = false;
		double		nd;

		examine_variable(p->root, (Node *) p->lead, 0, &vd);
		nd = get_variable_numdistinct(&vd, &isdefault);
		ReleaseVariableStats(vd);
		if (!isdefault && nd > 1.0)
			keys_cost = 1.0 + (p->spec.nkeys - 1) * Min(1.0, (p->rel->tuples / nd) / Max(k, 1.0));
	}
	const double prune = has_param ?
		sift_agg_clause_prune(p->root, p->rel->baserestrictinfo,
			p->spec.is_table ? sift_agg_table_lead(p->spec.indexoid) : sift_agg_lead_heap_att(p->src->ix)) : 1.0;

	scan_rel.reltarget = &target;
	sift_agg_source_scan_price(p->root, &scan_rel, p->src, 0, &open, &scan);
	if (walked >= 0)
		return open + (sift_agg_fetch_cost(false) + cpu_operator_cost) * Min(walked, p->rel->tuples) + cpu_tuple_cost * k;
	if (!p->spec.is_table && !p->spec.with_ties && !ordered && sift_agg_gpu_topn_forced(&p->spec))
		return open + cpu_tuple_cost * k;
	return open + (scan - open) * read / Max(p->rel->tuples, 1.0) + (cpu_tuple_cost + sift_agg_fetch_cost(p->spec.is_table)) * k +
		cpu_operator_cost * read * prune * (keys_cost + list_length(p->quals)) +
		sift_agg_topk_offset_cost(ordered ? Min(k, p->rel->rows) : p->rel->rows, k, page);
}

static double
rows_total(const TopNPlan *p, double k, double page)
{
	Path		sort = {0};
	Cost		open,
				scan;
	const double fetch = sift_agg_fetch_cost(p->spec.is_table);
	const double rows = p->rel->rows;
	int			width = 0;
	const bool payload = list_length(p->scan_tlist) > p->spec.nkeys;
	const Oid relid = planner_rt_fetch(p->rel->relid, p->root)->relid;
	QualCost	keys = {0};

	for (int i = 0; i < p->spec.nkeys; i++)
	{
		const int avg = p->spec.keyexpr[i] != NULL ? 0 : get_attavgwidth(relid, sift_agg_input_attno(&p->in, p->spec.key[i].attno));

		width += avg > 0 ? avg : get_typavgwidth(p->spec.key[i].typid, -1);
	}
	cost_qual_eval_node(&keys, (Node *) keyexprs(&p->spec), p->root);
	sift_agg_source_scan_price(p->root, p->rel, p->src, 0, &open, &scan);
	sift_cost_internal_sort(&sort, p->root, scan + (fetch + keys.per_tuple) * rows + cpu_operator_cost * p->rel->tuples * list_length(p->quals),
			  rows, width + (payload ? sizeof(uint64) : 0), 0, work_mem, p->spec.with_ties ? -1 : k);
	return sort.startup_cost + (sort.total_cost - sort.startup_cost) * Min(k, rows) / rows + (cpu_tuple_cost + (payload ? fetch : 0)) * page;
}

static List *sift_agg_topn_spec_pack(const SiftAggTopNSpec *s);

static void
topn_add_path(TopNPlan *p)
{
	const double k = plan_rows(p->spec.limit, p->spec.offset);
	const double limit = plan_rows(p->spec.limit, NULL);
	const double page = p->spec.with_ties ? Min(k, p->rel->rows) : Min(limit, Max(p->rel->rows - (k - limit), 0.0));
	const bool tournament = k <= SIFT_TOURN_MAX_K && sift_agg_topn_tournament_keys_ok(&p->spec);
	const double total = tournament ? index_total(p, k, limit) : rows_total(p, k, page);
	const double emit = tournament ? Min(k, p->rel->rows) : page;

	sift_agg_arm_priced(SIFT_AGG_ARM_TOPN, total, sift_agg_normal_cost(p->out, k));
	sift_agg_arm_refused_by(SIFT_AGG_ARM_TOPN, AGG_REFUSE_COST, "the normal plan with the LIMIT reads fewer rows");
	sift_agg_add_path(p->out, &sift_agg_topn_path_methods, sift_agg_forced(total - cpu_tuple_cost * emit),
					 sift_agg_forced(total), Min(k, p->rel->rows), p->root->sort_pathkeys,
					 list_make3(sift_agg_topn_spec_pack(&p->spec), p->scan_tlist, p->quals), NIL);
}

/* the Top-N scan a path of the final relation reads, through the projection that computes the output columns from its rows: this node's, or the row Top-N of Sift Aggregate; NULL: none */
static CustomPath *
topn_under(Path *p)
{
	if (IsA(p, ProjectionPath))
		p = ((ProjectionPath *) p)->subpath;
	return IsA(p, CustomPath) && (((CustomPath *) p)->methods == &sift_agg_topn_path_methods || ((CustomPath *) p)->methods == sift_agg_group_methods()) ? (CustomPath *) p : NULL;
}

/* the spec of the scan cp that passes over the rows of offset itself; NIL when its rows are not a Top-N's, or WITH TIES needs them in the Limit */
static List *
offset_spec(const CustomPath *cp, Node *offset)
{
	SiftAggTopNSpec *topn;
	SiftAggSpec *rows;

	if (cp->methods == &sift_agg_topn_path_methods)
	{
		topn = sift_agg_topn_spec_unpack(linitial(cp->custom_private));
		topn->skips_offset = true;
		return topn->with_ties ? NIL : sift_agg_topn_spec_pack(topn);
	}
	rows = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
	rows->skip = offset;
	return rows->rows ? sift_agg_spec_pack(rows) : NIL;
}

/* the OFFSET of a Limit over a Top-N scan goes into the scan, which passes over those rows itself, when the scan evaluates it alone; the Limit keeps the check of its sign: the lesser of it and 0
 * (LIMIT 0 runs no scan). The paths under the Limit are copied: other paths share them */
static void
push_offsets(RelOptInfo *final_rel)
{
	foreach_ptr(Path, path, final_rel->pathlist)
	{
		LimitPath  *lp = (LimitPath *) path;
		CustomPath *cp,
				   *pushed;
		List	   *spec;

		if (!IsA(path, LimitPath) || lp->limitOffset == NULL || !agg_node_alone(lp->limitOffset) || (cp = topn_under(lp->subpath)) == NULL || (spec = offset_spec(cp, lp->limitOffset)) == NIL)
			continue;
		pushed = sift_agg_copy_custom_path(cp);
		pushed->custom_private = lcons(spec, list_copy_tail(cp->custom_private, 1));
		if (IsA(lp->subpath, ProjectionPath))
			lp->subpath = memcpy(makeNode(ProjectionPath), lp->subpath, sizeof(ProjectionPath));
		*(IsA(lp->subpath, ProjectionPath) ? &((ProjectionPath *) lp->subpath)->subpath : &lp->subpath) = &pushed->path;
		lp->limitOffset = (Node *) makeFuncExpr(F_INT8SMALLER, INT8OID, list_make2(lp->limitOffset, makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(0), false, FLOAT8PASSBYVAL)),
												InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	}
}

void
sift_agg_topn_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	SiftAggTopNSpec shape = {0};
	SiftAggRelSource *src;
	int			nsrc;

	if (stage == UPPERREL_FINAL)
		push_offsets(output_rel);
	if (stage != UPPERREL_ORDERED || !sift_agg_base_rel_ok(root, input_rel) || !shape_ok(root, &shape))
		return;
	if (root->glob->boundParams != NULL && IsA(shape.limit, Const) && plan_rows(shape.limit, NULL) >= input_rel->rows &&
		plan_rows(shape.limit, shape.offset) > SIFT_TOURN_MAX_K)
		return;
	sift_agg_stage_target(root, stage, output_rel);
	src = sift_agg_rel_sources_alloc(root, input_rel, &nsrc);
	if (nsrc == 0)
		sift_agg_refuse(SIFT_AGG_ARM_TOPN, AGG_REFUSE_NO_SOURCE, NULL, 0, -1);
	for (int i = 0; i < nsrc; i++)
	{
		TopNPlan	p = {.root = root,.rel = input_rel,.out = output_rel,.src = &src[i],.index = src[i].ix,.spec = shape,.in = src[i].input};

		if (!sift_agg_source_usable(&src[i]) || (!src[i].is_table && !sift_agg_rel_ordered(src[i].reloid, false)))
			continue;
		p.spec.indexoid = src[i].reloid;
		p.spec.is_table = src[i].is_table;
		p.spec.rti = input_rel->relid;
		if (compile_keys(&p) && compile_outputs(&p) && compile_quals(&p) &&
			(p.spec.is_table || !OidIsValid(p.spec.collation[0]) || index_walk_rows(&p, plan_rows(p.spec.limit, p.spec.offset), true) < 0))
		{
			p.spec.desc = sift_agg_topn_desc(root, list_length(root->parse->sortClause));
			p.spec.serial_because = sift_agg_par_rows_serial_why(root, input_rel, false);
			topn_add_path(&p);
		}
	}
}

static Plan *
sift_agg_topn_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	const SiftAggTopNSpec *spec = sift_agg_topn_spec_unpack(linitial(best->custom_private));

	sift_agg_arm_used(root->query_level, SIFT_AGG_ARM_TOPN);
	return sift_agg_plan_scan(root, best, tlist, &sift_agg_topn_plan_methods, spec->indexoid, (Node *) list_make3(spec->limit, spec->offset, lthird(best->custom_private)));
}

static List *
sift_agg_topn_spec_pack(const SiftAggTopNSpec *s)
{
	List	   *l = list_make4_int((int) s->indexoid, (int) s->rti, s->nkeys, s->is_table);
	List	   *exprs = NIL;

	for (int i = 0; i < s->nkeys; i++)
	{
		l = lappend_int(lappend_int(l, s->key[i].attno), (int) s->key[i].typid);
		l = lappend_int(lappend_int(l, s->key[i].scale), s->order[i].desc | (s->order[i].nulls_first << 1));
		l = lappend_int(lappend_int(l, (int) s->sortop[i]), (int) s->collation[i]);
		exprs = lappend(exprs, s->keyexpr[i]);
	}
	return list_make2(l, lappend(lappend(list_make5(s->limit, s->offset, makeBoolConst(s->with_ties, false), s->desc,
													s->serial_because != NULL ? makeString(pstrdup(s->serial_because)) : NULL), makeBoolConst(s->skips_offset, false)), exprs));
}

SiftAggTopNSpec *
sift_agg_topn_spec_unpack(const List *l)
{
	const List *ints = linitial(l);
	const List *rest = lsecond(l);
	SiftAggTopNSpec *s = palloc0(sizeof(SiftAggTopNSpec));

	s->indexoid = (Oid) list_nth_int(ints, 0);
	s->rti = (Index) list_nth_int(ints, 1);
	s->nkeys = list_nth_int(ints, 2);
	s->is_table = list_nth_int(ints, 3);
	for (int i = 0; i < s->nkeys; i++)
	{
		const int	at = 4 + 6 * i;

		s->key[i] = (SiftAggCol) {.attno = list_nth_int(ints, at),.typid = (Oid) list_nth_int(ints, at + 1),.scale = list_nth_int(ints, at + 2)};
		s->order[i] = (SiftTournKey) {.desc = list_nth_int(ints, at + 3) & 1,.nulls_first = (list_nth_int(ints, at + 3) >> 1) & 1};
		s->sortop[i] = (Oid) list_nth_int(ints, at + 4);
		s->collation[i] = (Oid) list_nth_int(ints, at + 5);
		s->keyexpr[i] = list_nth(list_nth(rest, 6), i);
	}
	s->limit = linitial(rest);
	s->offset = lsecond(rest);
	s->with_ties = DatumGetBool(((Const *) lthird(rest))->constvalue);
	s->desc = lfourth(rest);
	s->serial_because = list_nth(rest, 4) != NULL ? strVal(list_nth(rest, 4)) : NULL;
	s->skips_offset = DatumGetBool(((Const *) list_nth(rest, 5))->constvalue);
	return s;
}
