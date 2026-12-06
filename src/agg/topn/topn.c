/*
 * agg/topn/topn.c - the path and the node of Sift Top-N: the query is recognized at UPPERREL_ORDERED, the keys and the clauses are checked against the index, and the node runs the
 * tournament (agg/topn/tourn.h) over the units the format opens, then gives the winners' columns in order.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "common/int.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"
#include "agg/plan_id.h"
#include "agg/test_gucs.h"

#include "agg/agg.h"
#include "agg/jsonpath.h"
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
static bool
tournament_keys_ok(const SiftAggTopNSpec *spec)
{
	const SiftStoreOps *ops = spec->is_table ? sift_store_ops_for_oid(spec->indexoid, true) : NULL;

	if (spec->is_table && (ops == NULL || strcmp(ops->name, "f2") != 0))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
		if (!int_order_type(spec->key[k].typid))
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

/* The value of a count; false: it is NULL (LIMIT ALL, no offset). A parameter has the value of this execution */
static bool
count_value(const ParamListInfo params, const Node *n, int64 *out)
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

/* offset + limit for the tournament; false when a run must sort the rows it is given: LIMIT ALL, WITH TIES, a sum past SIFT_TOURN_MAX_K */
static bool
tournament_rows(const ParamListInfo params, const SiftAggTopNSpec *spec, uint64 *rows)
{
	int64		limit,
				offset = 0,
				sum;

	if (!count_value(params, spec->limit, &limit))
		return false;
	count_value(params, spec->offset, &offset);
	if (limit < 0 || offset < 0 || pg_add_s64_overflow(limit, offset, &sum) || sum > SIFT_TOURN_MAX_K)
		return false;
	*rows = limit == 0 ? 0 : (uint64) sum;
	return true;
}

static double
plan_rows(const Node *limit, const Node *offset)
{
	const Const *l = (const Const *) limit,
			   *o = (const Const *) offset;

	return (IsA(limit, Const) && !l->constisnull ? (double) DatumGetInt64(l->constvalue) : SIFT_AGG_PARAM_ROWS) +
		(offset == NULL ? 0 : IsA(offset, Const) && !o->constisnull ? (double) DatumGetInt64(o->constvalue) : 0);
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
		agg_planned_expr_may_raise(root, (Node *) q->targetList) || (IsA(l, Const) && (l->constisnull || DatumGetInt64(l->constvalue) <= 0)))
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

static bool
compile_keys(TopNPlan *p)
{
	const Query *q = p->root->parse;

	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		const Node *sort = (Node *) get_sortgroupclause_expr(sgc, q->targetList);
		const Node *e = strip_relabel((Node *) sort);
		SiftAggTopNSpec *s = &p->spec;
		bool		reverse;

		if (!IsA(e, Var) || exprType(sort) != exprType(e) || ((Var *) e)->varno != p->rel->relid || !OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &reverse)) ||
			!key_col(p, (Var *) e, &s->key[s->nkeys]))
			return false;
		s->order[s->nkeys] = (SiftTournKey) {.desc = reverse,.nulls_first = sgc->nulls_first};
		s->sortop[s->nkeys] = sgc->sortop;
		s->collation[s->nkeys] = exprCollation(sort);
		if (s->nkeys++ == 0)
			p->lead = (Var *) e;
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
		if (tlist_pos(p->scan_tlist, &p->in, p->spec.key[k].attno) < 0)
			return false;
	return p->scan_tlist != NIL;
}

/* the tournament tests the WHERE on the rows of the granules it reads alone, PostgreSQL on every row it sorts or reads in the order of an index: a WHERE that may raise keeps its plan */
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
static bool
leading_key_ordered(const SiftAggTopNSpec *spec)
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
	return leading_key_ordered(&p->spec) ? 1.0 : sift_agg_var_clustered(p->root, (Node *) p->lead, 0);
}

/* The walk estimate counts OFFSET entries even when the tournament source can skip their heap fetches. */
static double
index_walk_rows(TopNPlan *p, double k, bool allow_quals)
{
	const SiftOrderOps *order = p->spec.is_table ? NULL : sift_store_order_ops(p->spec.indexoid, false);
	SiftAggSpec	walk;
	const double sel = allow_quals && p->quals != NIL ? Max(p->rel->rows / Max(p->rel->tuples, 1.0), 1e-9) : 1.0;

	if (order == NULL || order->walk_rows == NULL || (!allow_quals && p->quals != NIL) || k <= 0 || k > SIFT_TOURN_MAX_K || p->spec.with_ties)
		return -1;
	walk = (SiftAggSpec) {.relid = p->spec.indexoid,.rows = true,.nkeys = p->spec.nkeys,.key = p->spec.key,.topk = (uint32) k,.ntopk = p->spec.nkeys,
		.topk_item[0] = {.sortop = p->spec.sortop[0],.collid = p->spec.collation[0],.nulls_first = p->spec.order[0].nulls_first}};
	return order->walk_rows(&walk, sel);
}

static double
index_total(TopNPlan *p, double k, double page)
{
	const double sel = Max(p->rel->rows / Max(p->rel->tuples, 1.0), 1e-9);
	const bool	ordered = leading_key_ordered(&p->spec);
	const double clustered = leading_key_clustered(p);
	const double walked = index_walk_rows(p, k, false);
	const double read = clustered * Min(p->rel->tuples, k / sel + 4.0 * SIFT_VEC_LEN) + (1.0 - clustered) * p->rel->tuples;
	Cost		open,
				scan;

	p->spec.is_table ? sift_agg_source_scan_price(p->root, p->rel, p->src, 0, &open, &scan) : sift_agg_scan_price(p->root, p->rel, p->index, 0, NIL, &open, &scan);
	if (walked >= 0)
		return open + (sift_agg_fetch_cost(false) + cpu_operator_cost) * Min(walked, p->rel->tuples) + cpu_tuple_cost * k;
	if (!p->spec.is_table && !p->spec.with_ties && !ordered && sift_agg_gpu_topn_forced(&p->spec))
		return open + cpu_tuple_cost * k;
	return open + (scan - open) * read / Max(p->rel->tuples, 1.0) + cpu_tuple_cost * k + cpu_operator_cost * read * (p->spec.nkeys + list_length(p->quals)) +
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

	for (int i = 0; i < p->spec.nkeys; i++)
	{
		const int avg = get_attavgwidth(relid, sift_agg_input_attno(&p->in, p->spec.key[i].attno));

		width += avg > 0 ? avg : get_typavgwidth(p->spec.key[i].typid, -1);
	}
	sift_agg_source_scan_price(p->root, p->rel, p->src, 0, &open, &scan);
	sift_cost_internal_sort(&sort, p->root, scan + fetch * rows + cpu_operator_cost * p->rel->tuples * list_length(p->quals),
			  rows, width + (payload ? sizeof(uint64) : 0), 0, work_mem, p->spec.with_ties ? -1 : k);
	return sort.startup_cost + (sort.total_cost - sort.startup_cost) * Min(k, rows) / rows + (cpu_tuple_cost + (payload ? fetch : 0)) * page;
}

static void
topn_add_path(TopNPlan *p)
{
	const double k = plan_rows(p->spec.limit, p->spec.offset);
	const double limit = plan_rows(p->spec.limit, NULL);
	const double page = p->spec.with_ties ? Min(k, p->rel->rows) : Min(limit, Max(p->rel->rows - (k - limit), 0.0));
	const bool tournament = k <= SIFT_TOURN_MAX_K && tournament_keys_ok(&p->spec);
	const double total = tournament ? index_total(p, k, limit) : rows_total(p, k, page);
	const double emit = tournament ? Min(k, p->rel->rows) : page;

	sift_agg_arm_priced("topn", total, sift_agg_normal_cost(p->out, k));
	sift_agg_arm_refused_by("topn", AGG_REFUSE_COST, "the normal plan with the LIMIT reads fewer rows");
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
		pushed = memcpy(makeNode(CustomPath), cp, sizeof(CustomPath));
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
		sift_agg_refuse("topn", AGG_REFUSE_NO_SOURCE, NULL, 0, -1);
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

Plan *
sift_agg_topn_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	const SiftAggTopNSpec *spec = sift_agg_topn_spec_unpack(linitial(best->custom_private));

	sift_agg_arm_used("topn");
	return sift_agg_plan_scan(root, best, tlist, &sift_agg_topn_plan_methods, spec->indexoid, (Node *) list_make3(spec->limit, spec->offset, lthird(best->custom_private)));
}

List *
sift_agg_topn_spec_pack(const SiftAggTopNSpec *s)
{
	List	   *l = list_make4_int((int) s->indexoid, (int) s->rti, s->nkeys, s->is_table);

	for (int i = 0; i < s->nkeys; i++)
	{
		l = lappend_int(lappend_int(l, s->key[i].attno), (int) s->key[i].typid);
		l = lappend_int(lappend_int(l, s->key[i].scale), s->order[i].desc | (s->order[i].nulls_first << 1));
		l = lappend_int(lappend_int(l, (int) s->sortop[i]), (int) s->collation[i]);
	}
	return list_make2(l, lappend(list_make5(s->limit, s->offset, makeBoolConst(s->with_ties, false), s->desc,
											s->serial_because != NULL ? makeString(pstrdup(s->serial_because)) : NULL), makeBoolConst(s->skips_offset, false)));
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
	}
	s->limit = linitial(rest);
	s->offset = lsecond(rest);
	s->with_ties = DatumGetBool(((Const *) lthird(rest))->constvalue);
	s->desc = lfourth(rest);
	s->serial_because = list_nth(rest, 4) != NULL ? strVal(list_nth(rest, 4)) : NULL;
	s->skips_offset = DatumGetBool(((Const *) list_nth(rest, 5))->constvalue);
	return s;
}

static SiftTournament *
topn_tournament(MemoryContext cxt, const SiftAggTopNSpec *spec, SiftAggTopNSource *src)
{
	SiftTournSpec ts = {.nkeys = (uint8) spec->nkeys,.offset = 0,.limit = spec->rows,.with_ties = spec->with_ties};
	SiftTournament *t;

	for (int i = 0; i < spec->nkeys; i++)
		ts.keys[i] = spec->order[i];
	t = sift_tourn_create(cxt, &ts, (uint64) work_mem * 1024 / 4, NULL);
	if (spec->rows != 0)
	{
		src->seed(src->src, t);
		sift_tourn_run(t, &src->ops, src->src);
	}
	sift_tourn_finish(t);
	return t;
}

typedef struct TopNState
{
	CustomScanState css;
	SiftAggTopNSpec *spec;
	AttrNumber *attnos;
	int			nattrs;
	List	   *quals;
	MemoryContext cx;
	SiftAggTopNSource src;
	SiftTournament *tourn;
	SiftAggSource *sort_src;
	TupleTableSlot *sort_in;
	AttrNumber *payload;
	int			npayload;
	int		   *payload_pos;
	Datum	   *payload_values;
	bool	   *payload_nulls;
	int64		skip;			/* the OFFSET rows the node passes over */
	ExprState  *offset;			/* the OFFSET the node skips itself (skips_offset), evaluated at each run */
	SiftAggGpu	gpu;
	bool		ran;
	Tuplesortstate *sort;		/* the run that sorted its rows */
	TupleTableSlot *sorted;
	int64		ties_at;		/* WITH TIES: offset + limit, the rows given before only ties of the last follow (-1: no ties) */
	int64		given;
	TupleTableSlot *last;		/* WITH TIES: the last row given */
	int		   *keycol;
	FmgrInfo	eq[SIFT_TOURN_MAX_KEYS];
} TopNState;

static void
topn_begin(CustomScanState *node, EState *estate, int eflags)
{
	TopNState  *st = (TopNState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List	   *tlist = lsecond(cs->custom_private);
	sift_agg_test_wait();

	st->spec = sift_agg_topn_spec_unpack(linitial(cs->custom_private));
	st->quals = lthird(cs->custom_private);
	st->offset = st->spec->skips_offset ? ExecInitExpr((Expr *) st->spec->offset, &node->ss.ps) : NULL;
	st->nattrs = list_length(tlist);
	st->attnos = palloc(st->nattrs * sizeof(AttrNumber));
	foreach_node(TargetEntry, te, tlist)
		st->attnos[foreach_current_index(te)] = ((Var *) te->expr)->varattno;
}

static void
topn_release(TopNState *st)
{
	if (st->tourn != NULL)
		sift_tourn_free(st->tourn);
	if (st->sort != NULL)
	{
		tuplesort_end(st->sort);
		ExecDropSingleTupleTableSlot(st->sort_in);
		ExecDropSingleTupleTableSlot(st->sorted);
		ExecDropSingleTupleTableSlot(st->last);
		st->sort_src->close(st->sort_src);
	}
	st->last = NULL;
	st->sort = NULL;
	st->sorted = NULL;
	sift_agg_gpu_end(&st->gpu);
	st->gpu = (SiftAggGpu) {0};
	if (st->src.close != NULL)
		st->src.close(st->src.src);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->tourn = NULL;
	st->src = (SiftAggTopNSource) {0};
	st->cx = NULL;
	st->ran = false;
	st->npayload = 0;
}

static void
topn_sort_rows(TopNState *st, EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals)
{
	const SiftAggTopNSpec *spec = st->spec;
	TupleDesc	desc;
	AttrNumber	keys[SIFT_TOURN_MAX_KEYS],
				attnos[SIFT_TOURN_MAX_KEYS];
	bool		nullsfirst[SIFT_TOURN_MAX_KEYS];
	SiftAggBatch b;
	int64		limit,
				offset = 0,
				bound;
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	st->sort_src = sift_agg_rel_open(estate, in, quals, false);
	st->payload = palloc_array(AttrNumber, st->nattrs);
	st->payload_pos = palloc_array(int, st->nattrs);
	st->payload_values = palloc_array(Datum, st->nattrs);
	st->payload_nulls = palloc_array(bool, st->nattrs);
	st->keycol = palloc_array(int, st->nattrs);
	for (int k = 0; k < spec->nkeys; k++)
	{
		const AttrNumber attno = sift_agg_input_attno(in, spec->key[k].attno);

		keys[k] = k + 1;
		attnos[k] = attno;
		nullsfirst[k] = spec->order[k].nulls_first;
		fmgr_info(get_opcode(get_equality_op_for_ordering_op(spec->sortop[k], NULL)), &st->eq[k]);
	}
	for (int i = 0; i < st->nattrs; i++)
	{
		int			k = 0;

		while (k < spec->nkeys && st->attnos[i] != attnos[k])
			k++;
		st->keycol[i] = k + 1;
		if (k == spec->nkeys)
		{
			st->payload[st->npayload] = st->attnos[i];
			st->payload_pos[st->npayload++] = i;
		}
	}
	desc = CreateTemplateTupleDesc(spec->nkeys + (st->npayload > 0));
	for (int k = 0; k < spec->nkeys; k++)
		TupleDescInitEntry(desc, keys[k], NULL, spec->key[k].typid, -1, 0);
	if (st->npayload > 0)
		TupleDescInitEntry(desc, spec->nkeys + 1, NULL, INT8OID, -1, 0);
	sift_tupdesc_finalize(desc);
	st->sort = tuplesort_begin_heap(desc, spec->nkeys, keys, (Oid *) spec->sortop, (Oid *) spec->collation, nullsfirst,
									work_mem, NULL, TUPLESORT_ALLOWBOUNDED | TUPLESORT_RANDOMACCESS);
	st->sort_in = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	st->sorted = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	st->last = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(old);
	count_value(estate->es_param_list_info, spec->offset, &offset);
	st->ties_at = -1;
	if (count_value(estate->es_param_list_info, spec->limit, &limit) && !pg_add_s64_overflow(limit, offset, &bound))
	{
		if (spec->with_ties)
			st->ties_at = limit == 0 ? 0 : bound;
		else if (bound >= 0 && bound <= INT_MAX)
			tuplesort_set_bound(st->sort, bound);
	}
	while (st->sort_src->next(st->sort_src, &b))
	{
		TupleTableSlot *input = st->sort_in;

		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < (b.n + 63) / 64; w++)
			for (uint64 bits = b.mask != NULL ? b.mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
			{
				const int	r = w * 64 + __builtin_ctzll(bits);

				if (r >= b.n)
					break;
				ExecClearTuple(input);
				if (!st->sort_src->fetch(st->sort_src, b.tag[r], attnos, spec->nkeys, input->tts_values, input->tts_isnull))
					continue;
				if (st->npayload > 0)
				{
					input->tts_values[spec->nkeys] = Int64GetDatum((int64) b.tag[r]);
					input->tts_isnull[spec->nkeys] = false;
				}
				tuplesort_puttupleslot(st->sort, ExecStoreVirtualTuple(input));
			}
	}
	tuplesort_performsort(st->sort);
}

/* the row of the sort ties with the last row given: equal in every sort key, NULL equal to NULL */
static bool
topn_tie(TopNState *st)
{
	int			k = 0;

	for (; k < st->spec->nkeys; k++)
	{
		bool		null_a,
					null_b;
		const Datum a = slot_getattr(st->last, k + 1, &null_a),
					b = slot_getattr(st->sorted, k + 1, &null_b);

		if (null_a != null_b || (!null_a && !DatumGetBool(FunctionCall2Coll(&st->eq[k], st->spec->collation[k], a, b))))
			break;
	}
	return k == st->spec->nkeys;
}

/* the next row of the sort; WITH TIES, past offset + limit rows only those that tie with the last one given */
static TupleTableSlot *
topn_sorted_next(TopNState *st, TupleTableSlot *slot)
{
	const int	nkeys = st->spec->nkeys;
	bool		isnull;

	if (st->ties_at == 0 || !tuplesort_gettupleslot(st->sort, true, false, st->sorted, NULL) ||
		(st->ties_at >= 0 && st->given >= st->ties_at && !topn_tie(st)))
		return NULL;
	if (++st->given == st->ties_at)
		ExecCopySlot(st->last, st->sorted);
	if (st->npayload > 0)
	{
		const uint64 tag = (uint64) DatumGetInt64(slot_getattr(st->sorted, nkeys + 1, &isnull));
		SiftAggSource *src = st->sort_src;
		const bool	fetched = src->fetch(src, tag, st->payload, st->npayload, st->payload_values, st->payload_nulls);

		SIFT_INVARIANT(fetched, "a row of the Top-N sort could not be fetched");
		for (int i = 0; i < st->npayload; i++)
		{
			slot->tts_values[st->payload_pos[i]] = st->payload_values[i];
			slot->tts_isnull[st->payload_pos[i]] = st->payload_nulls[i];
		}
	}
	for (int i = 0; i < st->nattrs; i++)
		if (st->keycol[i] <= nkeys)
			slot->tts_values[i] = slot_getattr(st->sorted, st->keycol[i], &slot->tts_isnull[i]);
	return ExecStoreVirtualTuple(slot);
}

/* ORDER BY one key LIMIT n that the order of the parts cannot answer early: the device takes the best rows of the parts it reads, and the tournament the rest */
static void
topn_device(TopNState *st, EState *estate, Relation index, SiftAggInput *in)
{
	SiftAggTopNDevice dev;
	Relation	heap;
	bool		taken;

	if (st->spec->is_table || st->spec->with_ties || st->src.device == NULL || st->spec->nkeys != 1)
		return;
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	taken = sift_agg_gpu_topn(st->spec, in, st->quals, heap, index, estate->es_snapshot, leading_key_ordered(st->spec), st->cx, &st->gpu, &dev);
	table_close(heap, NoLock);
	if (taken)
		st->src.device(st->src.src, &dev);
}

/* the first row the node returns, past the rows it skips */
static void
topn_rewind(TopNState *st)
{
	st->given = st->skip;
	if (st->sort != NULL)
		tuplesort_skiptuples(st->sort, st->skip, true);
	else
		sift_tourn_rewind(st->tourn, (uint64) st->skip);
}

static void
topn_run(TopNState *st, EState *estate)
{
	SiftAggInput in;
	SiftAggVexpr quals;
	bool		compiled,
				opened;
	bool		(*topn_open) (EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);
	Relation	source = sift_agg_source_open(st->spec->indexoid, st->spec->is_table, AccessShareLock, &in);
	const SiftOrderOps *order = st->spec->is_table ? NULL : sift_store_order_ops(st->spec->indexoid, false);

	st->spec->skip = (uint64) (st->skip = sift_agg_offset_value(st->offset, st->css.ss.ps.ps_ExprContext));
	sift_agg_source_enter(source, st->spec->is_table, estate->es_snapshot);
	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg topn");
	sift_agg_input_bind(&in, estate);
	compiled = sift_agg_vexpr_quals(st->cx, st->quals, st->spec->rti, estate->es_param_list_info, &in, &quals);
	SIFT_INVARIANT(compiled, "the quals of the Top-N scan of relation %u are not compiled", st->spec->indexoid);
	st->ran = true;
	topn_open = !tournament_keys_ok(st->spec) ? NULL : st->spec->is_table ? sift_agg_topn_table_open : order != NULL ? order->topn_open : NULL;
	opened = topn_open != NULL && tournament_rows(estate->es_param_list_info, st->spec, &st->spec->rows) &&
		topn_open(estate, st->spec, &in, st->quals == NIL ? NULL : &quals, st->quals, &st->src);
	if (!opened)
	{
		sift_agg_source_close(source, st->spec->is_table, NoLock);
		topn_sort_rows(st, estate, &in, st->quals == NIL ? NULL : &quals);
		topn_rewind(st);
		return;
	}
	topn_device(st, estate, source, &in);
	sift_agg_source_close(source, st->spec->is_table, NoLock);
	st->tourn = topn_tournament(st->cx, st->spec, &st->src);
	st->skip -= (int64) st->src.skipped;
	topn_rewind(st);
}

static TupleTableSlot *
topn_next(ScanState *ss)
{
	TopNState  *st = (TopNState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;
	SiftErrCtx	ctx;
	SiftTopNWinRow winner;
	bool		fetched;

	if (!st->ran)
	{
		sift_errctx_push(&ctx, st->spec->indexoid);
		topn_run(st, ss->ps.state);
		sift_errctx_pop(&ctx);
	}
	ExecClearTuple(slot);
	if (st->sort != NULL)
		return topn_sorted_next(st, slot);
	if (!sift_tourn_next(st->tourn, &winner))
		return NULL;
	fetched = st->src.fetch(st->src.src, &winner, st->attnos, st->nattrs, slot->tts_values, slot->tts_isnull);
	SIFT_INVARIANT(fetched, "a winner of the Top-N scan of index %u has no row", st->spec->indexoid);
	return ExecStoreVirtualTuple(slot);
}

static bool
topn_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
topn_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, topn_next, topn_recheck);
}

static void
topn_end(CustomScanState *node)
{
	topn_release((TopNState *) node);
}

/* a scan again with the same parameters gives the same rows: the winners are kept; other parameters make another tournament */
static void
topn_rescan(CustomScanState *node)
{
	TopNState  *st = (TopNState *) node;

	if (node->ss.ps.chgParam != NULL)
		topn_release(st);
	if (st->sort != NULL)
		tuplesort_rescan(st->sort);
	if (st->ran)
		topn_rewind(st);
}

void
sift_agg_topn_explain_fetches(ExplainState *es, uint64 n)
{
	SiftExplainLine ln;

	sift_explain_begin(&ln, es, "Ordered Read");
	sift_explain_int(&ln, "Heap Fetches", NULL, "heap fetches", (int64) n, SIFT_XI_KEEP);
	sift_explain_end(&ln);
}

static void
topn_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	TopNState  *st = (TopNState *) node;

	sift_agg_explain_index(es, st->spec->indexoid, st->spec->is_table);
	sift_agg_topn_explain(es, st->spec->desc, sift_agg_topn_bound(st->spec->limit, st->spec->offset), false, st->spec->with_ties);
	if (es->verbose && st->spec->serial_because != NULL)
		ExplainPropertyText("Parallel Restriction", st->spec->serial_because, es);
	sift_agg_gpu_explain(&st->gpu, es);
	if (st->tourn != NULL && st->src.global_order)
		ExplainPropertyText("Read Order", "Global index order", es);
	if (es->analyze && st->src.fetches != NULL)
		sift_agg_topn_explain_fetches(es, st->src.fetches(st->src.src));
	if (st->tourn != NULL)
	{
		const SiftTournStats *ts = sift_tourn_stats(st->tourn);
		const SiftAggSkipStats none = {0}, *skips = st->src.skips != NULL ? st->src.skips : &none;

		sift_agg_explain_count(es, "Top-N Candidate Rows", (int64) st->spec->rows);
		sift_agg_explain_count(es, "Partitions Skipped", (int64) (ts->partitions_pruned + skips->partitions));
		sift_agg_explain_count(es, "Storage Parts Skipped", (int64) (ts->parts_pruned + skips->parts));
		sift_agg_explain_count(es, "Granules Scanned", (int64) ts->granules_scanned);
		sift_agg_explain_count(es, "Granules Pruned", (int64) (ts->granules_pruned + skips->granules));
	}
}

static const CustomExecMethods topn_exec_methods = {
	.CustomName = "Sift Top-N", .BeginCustomScan = topn_begin, .ExecCustomScan = topn_exec,
	.EndCustomScan = topn_end, .ReScanCustomScan = topn_rescan, .ExplainCustomScan = topn_explain,
};

static Node *
topn_create_state(CustomScan *cscan)
{
	TopNState  *st = (TopNState *) newNode(sizeof(TopNState), T_CustomScanState);

	st->css.methods = &topn_exec_methods;
	return (Node *) st;
}

const CustomScanMethods sift_agg_topn_plan_methods = {"Sift Top-N", topn_create_state};
