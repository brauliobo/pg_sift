/*
 * agg/plan/topn_rows.c - the path of Sift Aggregate for ORDER BY columns LIMIT K of the rows of one table: the rows of the winners come from the scan of the index.
 */
/* check-memory: allow-allocs every array here follows the sort keys of one statement, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "parser/parsetree.h"
#include "utils/spccache.h"

#include "agg/star/cost.h"
#include "agg/budget.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/plan/unnest.h"
#include "agg/unnest/exists.h"
#include "agg/group/topk.h"
#include "agg/jsonb_check.h"
#include "agg/engine.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/join/pairs.h"
#include "agg/join/plan.h"
#include "agg/plan/rewrite.h"
#include "agg/par/pg.h"
#include "agg/topn/rows.h"
#include "agg/source_rel.h"
#include "agg/topn/topn.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/vexpr.h"
#include "bm25/planner/planner.h"
#include "core/compat.h"
#include "core/limits.h"
#include "core/store/ops.h"

/* the sort expressions of the query as the keys of the spec: columns of the index and what PostgreSQL's own expression machinery computes from them. The keys past the first that the scan
 * cannot read (a column of the heap the index does not hold) are sorted above the node, which keeps every row that ties its K-th on the keys before them */
static bool
rows_keys(AggPlan *p)
{
	const Query *q = p->root->parse;

	if (list_length(q->sortClause) > sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS))
		return false;
	p->spec.key = palloc(SIFT_AGG_MAX_KEYS * sizeof(SiftAggCol));
	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		Expr	   *e = (Expr *) get_sortgroupclause_expr(sgc, q->targetList);
		SiftAggCol  *k = &p->spec.key[p->spec.nkeys];

		if (IsA(e, Const) || !sift_agg_compile_sort_key(p, e, k) ||
			(p->spec.ntopk == 0 && !q->hasWindowFuncs && k->attno == SIFT_AGG_SCORE_ATTNO))
		{
			p->spec.topk_ties = p->spec.ntopk > 0;
			return p->spec.topk_ties;
		}
		p->spec.topk_item[p->spec.ntopk++] = (SiftAggTopKItem) {.pos = p->spec.nkeys++,.sortop = sgc->sortop,.collid = exprCollation((const Node *) e),.nulls_first = sgc->nulls_first};
	}
	p->spec.topk_ties = q->limitOption == LIMIT_OPTION_WITH_TIES;
	return true;
}

/* what PostgreSQL's expression machinery costs for the sort expressions of every row the scan keeps */
static Cost
sort_exprs_cost(PlannerInfo *root, double rows)
{
	const Query *q = root->parse;
	Cost		cost = 0;

	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		QualCost	qc;
		const Node *e = (Node *) get_sortgroupclause_expr(sgc, q->targetList);

		if (IsA(e, Var))
			continue;
		cost_qual_eval_node(&qc, (Node *) e, root);
		cost += qc.startup + qc.per_tuple * rows;
	}
	return cost;
}

void
sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *spec)
{
	const int64 bound = spec->topk_count != NIL ? sift_agg_topn_bound(linitial(spec->topk_count), lsecond(spec->topk_count)) :
		spec->topk == SIFT_AGG_ROWS_ALL ? -2 : (int64) spec->topk;

	List	   *aggregates = NIL;

	sift_agg_topn_explain(es, spec->topn_desc, bound, spec->topk_ties, spec->topk_ties);
	foreach_node(String, agg, spec->agg_desc)
		aggregates = lappend(aggregates, strVal(agg));
	if (aggregates != NIL)
		ExplainPropertyList("Aggregates", aggregates, es);
}

/* the format keeps the best rows of the relation, and what the spec asks beyond them (the aggregates of the whole set, the keys computed from columns, the dimensions of a join, a text match) when it serves that;
 * a key computed from columns, and a column the node gives from its scan, is the value of the column in the heap row, which only a store that reads its values exactly gives */
static bool
rows_tests_ok(const AggPlan *p)
{
	return !p->is_table && p->ops != NULL && p->ops->order != NULL &&
		(p->ops->order->rows_serves & SIFT_ROWS_MORSELS) != 0 &&
		p->ops->jsonb != NULL && p->ops->jsonb->unnest_raise_rows;
}

static bool
rows_served(const AggPlan *p)
{
	const SiftOrderOps *order = p->ops->order;
	const SiftAggRel rel = sift_agg_plan_rel(p);
	const uint8 asks = (p->spec.naggs > 0 ? SIFT_ROWS_TOTALS : 0) | (p->spec.nderive > 0 ? SIFT_ROWS_DERIVED : 0) | (p->spec.ext != NULL ? SIFT_ROWS_STAR : 0) |
		(OidIsValid(p->spec.text_indexoid) ? SIFT_ROWS_TEXT : 0);

	if (p->spec.ext != NULL && p->spec.ext->unnest && (!p->spec.ext->row_tests || !rows_tests_ok(p) || OidIsValid(p->spec.text_indexoid)))
		return false;
	return order != NULL && order->scan_rows != NULL && (order->rows_serves & asks) == asks && ((p->spec.nderive == 0 && !p->rows_from_store) || sift_agg_values_exact(&rel));
}

/* the WHERE of the rows as quals of the scan; a condition it cannot test is the refusal of the single arm */
static bool
rows_quals(AggPlan *p)
{
	const bool	seeded = p->xseed == NULL && rows_tests_ok(p) && sift_agg_unnest_exists_seed(p, NULL);
	bool		ok;

	if (seeded)
		p->spec.ext = p->xseed;
	ok = sift_agg_compile_quals(p);
	if (ok && seeded)
		ok = sift_agg_unnest_ready(p);
	if (!ok)
		sift_agg_single_refused(p);
	return ok;
}

typedef struct RowPartCx
{
	Index		relid;
	bool		scored;
} RowPartCx;

/* n with no window function or scan-computed score: the scan computes those from the rows it reads */
static Node *
no_windows(Node *n, void *cx)
{
	const RowPartCx *rcx = cx;
	bool		is_max;

	if (n != NULL && IsA(n, WindowFunc))
		return (Node *) makeNullConst(exprType(n), exprTypmod(n), exprCollation(n));
	if (n != NULL && rcx != NULL && rcx->scored && sift_is_score_expr(n, rcx->relid, &is_max) && !is_max)
		return (Node *) makeNullConst(FLOAT4OID, -1, InvalidOid);
	return expression_tree_mutator(n, no_windows, cx);
}

/*
 * what of n may raise for one row and not another, the rest NULL: a window function, what reads no column of the row (a parameter, an outer value), which raises for every row alike,
 * and a hashed sub-plan, which runs once and tests each row by its comparison; but in a branch PostgreSQL may skip (CASE, AND, OR, COALESCE, RowCompare, JsonExpr) all of it, which it computes for the rows
 * that enter the branch alone
 */
static Node *
row_part(Node *n, void *cx)
{
	const RowPartCx *rcx = cx;
	bool		is_max;

	if (n != NULL && (IsA(n, CaseExpr) || (IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop != NOT_EXPR) || IsA(n, CoalesceExpr) || IsA(n, RowCompareExpr) || IsA(n, JsonExpr)))
		return no_windows(n, cx);
	if (n != NULL && IsA(n, SubPlan) && ((SubPlan *) n)->useHashTable)
		return row_part(((SubPlan *) n)->testexpr, cx);
	if (n != NULL && rcx != NULL && rcx->scored && sift_is_score_expr(n, rcx->relid, &is_max) && !is_max)
		return (Node *) makeNullConst(FLOAT4OID, -1, InvalidOid);
	if (n != NULL && (IsA(n, WindowFunc) || (!IsA(n, List) && !IsA(n, TargetEntry) && !IsA(n, Const) && !contain_var_clause(n))))
		return (Node *) makeNullConst(exprType(n), exprTypmod(n), exprCollation(n));
	return expression_tree_mutator(n, row_part, cx);
}

/* an output other than the keys that PostgreSQL computes after its Limit, for the rows it keeps alone: an expensive one (make_sort_input_target) */
static bool
output_late(PlannerInfo *root, Node *e)
{
	QualCost	cost;

	cost_qual_eval_node(&cost, e, root);
	return cost.per_tuple > 10 * cpu_operator_cost;
}

/* n, an output or a sort key of the query, may raise for one row its WHERE keeps and not another; for any row of them, an init plan's parameter too, when the scan skips the rows of an OFFSET,
 * which PostgreSQL computes */
static bool
row_raises(AggPlan *p, Node *n)
{
	RowPartCx	cx = {.relid = p->rel->relid,.scored = p->text != NULL && list_length(p->text_queries) == 1};
	Node	   *e = p->root->parse->limitOffset != NULL ? no_windows(n, &cx) : row_part(n, &cx);

	return agg_planned_expr_may_raise(p->root, sift_agg_strip_safe_json_casts(p, e));
}

static bool
rows_rinfos_raise(AggPlan *p)
{
	List	   *clauses = NIL;

	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
		if (!ri->pseudoconstant)
			clauses = lappend(clauses, sift_agg_strip_safe_json_casts(p, (Node *) ri->clause));
	return clauses != NIL && agg_planned_qual_may_raise(p->root, (Node *) clauses);
}

/* a path that sorts every row of its input: a Sort, under a projection or a Gather Merge */
static bool
sorts_all(Path *path)
{
	while (IsA(path, ProjectionPath) || IsA(path, GatherMergePath))
		path = IsA(path, ProjectionPath) ? ((ProjectionPath *) path)->subpath : ((GatherMergePath *) path)->subpath;
	return IsA(path, SortPath);
}

/* PostgreSQL may read the rows in the order of the statement and stop at the K-th: an ordered plan of its own (not disabled) reads them presorted, by an index of the first sort keys */
static bool
reads_in_order(const RelOptInfo *out)
{
	bool		in_order = false;

	foreach_ptr(Path, path, out->pathlist)
		in_order |= !IsA(path, CustomPath) && !sift_path_disabled(path) && !sorts_all(path);
	return in_order;
}

/*
 * PostgreSQL computes the WHERE, the outputs and the sort keys of every row it sorts, and of the rows of its OFFSET; the scan computes the outputs other than the keys for the best K alone,
 * the keys of none of the rows of the granules it skips past the bound of its first key when that is a column of the table (agg/topn/rows.c), those after the ones it sorts by for the
 * rows that tie on them, and none of the rows of the OFFSET, nor of the row past the K-th that the Limit of WITH TIES reads: none of those may raise. A WHERE or a sort key that may raise
 * ((doc ->> 'k')::float8) turns the bound off (rows_unbounded): the scan tests the WHERE and computes the keys on every row, as PostgreSQL does unless it reads the rows in the order of an
 * index and stops at the K-th
 */
static bool
rows_quiet(AggPlan *p)
{
	Query	   *q = p->root->parse;
	const SiftAggCol *lead = &p->spec.key[p->spec.topk_item[0].pos];
	const List *sorted = list_copy_head(q->sortClause, p->spec.ntopk);
	const bool	unbounded = rows_rinfos_raise(p) ||
		row_raises(p, (Node *) get_sortgrouplist_exprs((List *) sorted, q->targetList));
	const bool	bounded = !unbounded && lead->derive == 0 && lead->src != SAGG_SRC_DIM;
	const List *tied = list_copy_tail(q->sortClause, p->spec.ntopk);
	bool		raises = (unbounded && reads_in_order(p->out)) || (p->spec.ext != NULL && p->spec.ext->jexpr_row);

	p->spec.rows_unbounded = unbounded;
	foreach_node(TargetEntry, te, q->targetList)
	{
		const SortGroupClause *key = get_sortgroupref_clause_noerr(te->ressortgroupref, q->sortClause);

		raises |= (unbounded && contain_window_function((Node *) te->expr) && agg_planned_expr_may_raise(p->root, sift_agg_strip_safe_json_casts(p, (Node *) te->expr))) ||
			((key != NULL ? bounded || list_member_ptr(tied, key) : q->limitOffset != NULL || q->limitOption == LIMIT_OPTION_WITH_TIES || !output_late(p->root, (Node *) te->expr)) &&
			 row_raises(p, (Node *) te->expr));
	}
	return !raises || agg_refused_at(p, AGG_REFUSE_TOPN_SHAPE, NULL);
}

bool
sift_agg_rows_compile(AggPlan *p, uint32 k)
{
	p->spec = (SiftAggSpec) {.relid = p->relid,.is_table = p->is_table,.rows = true,.topk = k,.topk_count = sift_agg_rows_count_of(p->root->parse),
		.ext = sift_agg_spec_ext(p),.jmembers = p->spec.jmembers};
	p->freg = sift_freg_create(CurrentMemoryContext);
	p->cap_aggs = p->cap_funcs = 0;
	p->why = AGG_REFUSE_NONE;
	p->why_at = NULL;
	return p->ops != NULL && sift_agg_index_complete(p) && rows_keys(p) && sift_agg_rows_outputs(p) && rows_quals(p) && rows_quiet(p) && rows_served(p) &&
		(!sift_agg_json_type_clash(&p->spec) || agg_refused_at(p, AGG_REFUSE_JSONB, NULL)) &&
		(sift_agg_json_cast_order_ok(p) || agg_refused_at(p, AGG_REFUSE_JSON_ORDER, NULL));
}

/* the rows of the node in the order of the statement: a node that keeps the rows tying on the keys it reads is sorted on the others above it */
static Path *
rows_sorted(PlannerInfo *root, RelOptInfo *out, Path *path, double tie_rows)
{
	int			presorted;

	if (pathkeys_count_contained_in(root->sort_pathkeys, path->pathkeys, &presorted))
		return path;
	if (presorted == 0)
		return (Path *) create_sort_path(root, out, path, root->sort_pathkeys, root->limit_tuples);
	Path	   *sort = (Path *) create_incremental_sort_path(root, out, path, root->sort_pathkeys, presorted, root->limit_tuples);
	const double first_rows = Max(Min(tie_rows, path->rows), 1.0);
	const Cost first_input = path->startup_cost + (path->total_cost - path->startup_cost) * first_rows / Max(path->rows, 1.0);
	Path		first = {0};

	/* The shortlist retains a full boundary group. Estimating groups from just the shortlist can underprice the first group. */
	sift_cost_internal_sort(&first, root, first_input, first_rows, path->pathtarget->width, 0, work_mem, root->limit_tuples);
	sort->startup_cost = Max(sort->startup_cost, first.startup_cost);
	sort->total_cost = Max(sort->total_cost, first.total_cost + path->total_cost - first_input);
	return sort;
}

/* The best K plus the boundary group, sized from the original input. */
static double
rows_kept(const AggPlan *p, uint32 k, double offered, double *tie_rows)
{
	List	   *exprs = NIL;

	*tie_rows = 0;
	if (!p->spec.topk_ties)
		return Min((double) k, offered);
	foreach_node(SortGroupClause, sgc, list_copy_head(p->root->parse->sortClause, p->spec.ntopk))
		exprs = lappend(exprs, get_sortgroupclause_expr(sgc, p->root->parse->targetList));
	*tie_rows = offered / estimate_num_groups(p->root, exprs, offered, NULL, NULL);
	return Min(offered, k + *tie_rows);
}

/* rows of the heap of rel read by their address: a tuple each, and a random page for each page they are on (one a row, at most the table's) that the cache does not hold */
static Cost
heap_fetch_cost(const RelOptInfo *rel, double rows)
{
	Cost		spc_random;

	get_tablespace_page_costs(rel->reltablespace, &spc_random, NULL);
	return rows * sift_agg_fetch_cost(false) + sift_agg_cold_share(rel->pages) * Min(rows, (double) rel->pages) * spc_random;
}

/* the fetch of the winners by their address, when the node gives a column of their heap row */
static Cost
fetch_cost(const AggPlan *p, double rows)
{
	if (!sift_agg_spec_rows_fetch(&p->spec))
		return 0;
	return p->is_table ? rows * sift_agg_fetch_cost(true) : heap_fetch_cost(p->rel, rows);
}

/* the column att of rel */
static bool
is_att(const Node *n, const RelOptInfo *rel, int att)
{
	return IsA(n, Var) && ((const Var *) n)->varno == rel->relid && ((const Var *) n)->varattno == att && ((const Var *) n)->varlevelsup == 0;
}

/* an equality of rel binds att to a constant */
static bool
bound_by_eq(const RelOptInfo *rel, int att)
{
	bool		bound = false;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;

		bound |= IsA(op, OpExpr) && list_length(op->args) == 2 && get_oprrest(op->opno) == F_EQSEL &&
			((is_att(linitial(op->args), rel, att) && IsA(lsecond(op->args), Const)) || (IsA(linitial(op->args), Const) && is_att(lsecond(op->args), rel, att)));
	}
	return bound;
}

/*
 * the rows reach the heap of the winners worst first: an equality binds the first key of the parts, which keep their rows in the order of the first sort key after it, and the statement takes
 * that key descending, so each row displaces the worst winner
 */
static bool
worst_first(const AggPlan *p)
{
	const int	lead = p->ops != NULL && p->ops->order != NULL ? p->ops->order->lead_att(p->relid, p->is_table) : 0;
	int			atts[2] = {lead, p->spec.ntopk > 0 ? p->spec.key[p->spec.topk_item[0].pos].attno : 0};
	bool		desc = false;

	return lead > 0 && atts[1] > 0 && atts[1] != lead && OidIsValid(get_equality_op_for_ordering_op(p->spec.topk_item[0].sortop, &desc)) && desc && bound_by_eq(p->rel, lead) &&
		sift_agg_rel_sorted_by(p->relid, p->is_table, atts, 2);
}

/* the heap of the kept winners of the rows: as PostgreSQL prices its bounded sort (two operators a comparison, log2(2 * kept) a row) when every row displaces a winner, else a descent a row */
static Cost
heap_cost(const AggPlan *p, double kept, double fed)
{
	if (worst_first(p))
		return 2.0 * cpu_operator_cost * fed * log2(2.0 * Max(kept, 1.0));
	return cpu_operator_cost * fed * log2(kept + 1.0);
}

/* the rows of the OFFSET of the query, when it is a constant */
static double
offset_rows(const Query *q)
{
	const Const *c = (const Const *) q->limitOffset;

	return c != NULL && IsA(c, Const) && !c->constisnull ? (double) DatumGetInt64(c->constvalue) : 0.0;
}

static Cost
rows_order_cost(const AggPlan *p, double bound, double kept, double fed, double page)
{
	Path		sort = {0};
	int			width = sizeof(uint64);
	Size		copied = 0;

	for (int i = 0; i < p->spec.nkeys; i++)
	{
		const Oid type = p->spec.key[i].typid;
		int16		len;
		bool		byval;
		const int	avg = get_typavgwidth(type, -1);

		get_typlenbyval(type, &len, &byval);
		width += avg;
		if (!byval)
			copied += MAXALIGN(avg);
	}
	if (kept * sift_gtopk_row_bytes(p->spec.nkeys + 1, copied) > (double) sift_work_budget())
	{
		sift_cost_internal_sort(&sort, p->root, 0, fed, width, cpu_operator_cost * (p->spec.ntopk - 1),
					  work_mem, p->spec.topk_ties ? -1 : bound);
		return sort.startup_cost;
	}
	return Max(heap_cost(p, bound, fed), cpu_operator_cost * fed * log2(page + 1.0) + sift_agg_topk_offset_cost(fed, bound, page));
}

/* the path of the best K of the rows offered (those of the relation, or of its join) the scan of cost scan keeps: the heap of the winners priced at the K rows it holds, or at the rows of
 * the page and what the rows of a deep OFFSET add to the heap when that is more, and the rows that tie the last fetched beside it to be ordered by the keys that follow */
static Path *
rows_path(AggPlan *p, uint32 k, double offered, Cost scan, double fed, List *dims, Cost dims_startup, Cost dims_total)
{
	PlannerInfo *root = p->root;
	double		tie_rows;
	const double bound = Min((double) k, offered),
				kept = rows_kept(p, k, offered, &tie_rows),
				page = Min(Max(k - offset_rows(root->parse), 1.0), offered);
	List	   *order = p->spec.ntopk < list_length(root->parse->sortClause) ? make_pathkeys_for_sortclauses(root, list_copy_head(root->parse->sortClause, p->spec.ntopk), root->parse->targetList) : root->sort_pathkeys;
	const QualCost target = p->out->reltarget->cost;
	Path		price;
	CustomPath *path;

	p->spec.topn_desc = sift_agg_topn_desc(root, p->spec.ntopk);
	if (p->tests != NIL && dims == NIL)
		scan += sift_agg_unnest_exists_cost(p) * (p->spec.key_share > 0.0 ? p->spec.key_share : 1.0);
	scan += rows_order_cost(p, bound, kept, fed, page) + sort_exprs_cost(root, fed) +
		sift_agg_fetch_cost(p->is_table) * (kept - bound) + target.startup;
	price = (Path) {.startup_cost = scan + dims_startup,
		.total_cost = scan + (cpu_tuple_cost + target.per_tuple) * kept + fetch_cost(p, Max(kept - offset_rows(root->parse), 0.0)) + dims_total};
	path = (CustomPath *) sift_agg_make_path(p->out, sift_agg_group_methods(), price.startup_cost, price.total_cost, kept, order,
												 NIL, dims);
	if (k != SIFT_AGG_ROWS_ALL && (p->ops->order->rows_serves & SIFT_ROWS_MORSELS) && order == root->sort_pathkeys &&
		(p->spec.ext == NULL || !p->spec.ext->unnest))
		p->spec.serial_because = sift_agg_par_add_rows(root, p->rel, &p->spec, sift_agg_plan_bound_scan(p), path, p->scan_tlist, scan, dims_startup);
	else
		p->spec.serial_because = sift_agg_par_rows_serial_why(root, p->rel, dims != NIL);
	sift_agg_force_price(&path->path);
	path->custom_private = list_make3(sift_agg_spec_pack(&p->spec), p->scan_tlist, NIL);
	return rows_sorted(root, p->out, &path->path, tie_rows);
}

void
sift_agg_rows_add(AggPlan *p, uint32 k, double offered, double fed, Cost scan, List *dims, Cost dims_startup, Cost dims_total)
{
	double passes;
	const Cost extra = sift_agg_star_pass_cost(p->spec.ext, dims, scan, &passes);

	if (extra >= 0)
		add_path(p->out, rows_path(p, k, offered, scan, fed, dims, dims_startup + extra, dims_total + extra));
}

/* the plan of the rows over the sift_table relid and the cost of its scan */
static bool
rows_table_scan(AggPlan *p, Oid relid, uint32 k, Cost *scan)
{
	Cost		open;
	SiftAggCostIn in;

	if (!sift_agg_plan_table(p, relid) || !sift_agg_rows_compile(p, k))
		return false;
	in = (SiftAggCostIn) {.open = SIFT_OPEN_OPS * cpu_operator_cost,.tuples = p->rel->tuples,.rows = p->rel->rows,.pages = p->rel->pages,.f_prune = sift_agg_clause_prune(p->root, p->rel->baserestrictinfo, p->ops->order != NULL ? p->ops->order->lead_att(p->relid, true) : 0),.groups = k,
	.row_frac = sift_agg_rel_row_frac(p->relid),.ncols_read = sift_agg_spec_ncols_read(&p->spec),.natts = p->rel->max_attr,
	.qual_row = sift_agg_table_qual_cost(p->root, relid, p->spec.vqual)};
	sift_agg_scan_cost(&in, &open, scan);
	return true;
}

static void
rows_target_add(const RelOptInfo *rel, const IndexOptInfo *ix, SiftAggCol col, PathTarget *target)
{
	const AttrNumber heap_att = col.src == SAGG_SRC_ATTR && col.attno > 0 ?
		(ix != NULL ? (col.attno <= ix->ncolumns ? ix->indexkeys[col.attno - 1] : 0) : col.attno) : 0;

	if (heap_att <= 0)
		return;
	foreach_ptr(Expr, e, target->exprs)
		if (IsA(e, Var) && ((const Var *) e)->varattno == heap_att)
			return;
	target->exprs = lappend(target->exprs, makeVar(rel->relid, heap_att, INT4OID, -1, InvalidOid, 0));
}

/*
 * Target expressions of a row Top-N scan: only columns the columnar scan decodes (sort keys,
 * join FKs, window aggregates, derived sort inputs); SAGG_OUT_HEAP payload columns pay fetch_cost
 * on the winners alone.
 */
static PathTarget *
rows_scan_target(const RelOptInfo *rel, const IndexOptInfo *ix, const SiftAggSpec *spec, PathTarget *target)
{
	if (!sift_agg_spec_rows_fetch(spec))
		return rel->reltarget;
	for (int i = 0; i < spec->nkeys; i++)
		rows_target_add(rel, ix, spec->key[i], target);
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_reads_column(spec->agg[j].kind))
		{
			rows_target_add(rel, ix, spec->agg[j].arg, target);
			rows_target_add(rel, ix, spec->agg[j].arg2, target);
			for (int c = 0; c < spec->agg[j].nxcols; c++)
				rows_target_add(rel, ix, spec->agg[j].xcol[c], target);
		}
	for (int i = 0; i < spec->nderive; i++)
		if (spec->derive[i].kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, &spec->derive[i], &it);
			for (int k = 0; k < it.nin; k++)
				rows_target_add(rel, ix, it.col[k], target);
		}
		else
		{
			rows_target_add(rel, ix, spec->derive[i].src, target);
			for (int c = 0; c < spec->derive[i].ncond; c++)
				rows_target_add(rel, ix, spec->derive[i].cond[c], target);
		}
	if (spec->ext != NULL)
	{
		for (int d = 0; d < spec->ext->ndims; d++)
			for (int k = 0; k < spec->ext->dim[d].nkeys; k++)
				if (spec->ext->dim[d].fsrc[k] == SAGG_SRC_ATTR && spec->ext->dim[d].fatt[k] > 0)
					rows_target_add(rel, ix, (SiftAggCol) {.src = SAGG_SRC_ATTR,.attno = spec->ext->dim[d].fatt[k]}, target);
		for (int i = 0; i < spec->ext->nrcol; i++)
			rows_target_add(rel, ix, spec->ext->rcol[i], target);
	}
	return target;
}

void
sift_agg_rows_source_scan_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggRelSource *s, const SiftAggSpec *spec, Cost *open, Cost *total)
{
	PathTarget	target = {.exprs = NIL};
	RelOptInfo	scan_rel = *rel;

	if (spec->rows)
		scan_rel.reltarget = rows_scan_target(rel, s->ix, spec, &target);
	sift_agg_source_scan_price(root, &scan_rel, s, 0, open, total);
}

/* the price of the scan of index ix of rel for the best rows of spec, and the rows that reach the heap of the winners: those of the order its format walks, each confirmed on the heap, else every
 * row; walks: the scan walks the order, and emits no groups */
double
sift_agg_rows_index_price(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ix, const SiftAggSpec *spec, Cost *open, Cost *scan, bool *walks)
{
	const SiftOrderOps *order = sift_store_order_ops(ix->indexoid, false);
	const bool can_walk = order != NULL && order->walk_rows != NULL;
	const double walked = can_walk ? order->walk_rows(spec, Max(rel->rows / Max(rel->tuples, 1.0), 1e-9)) : -1,
				fed = walked >= 0 ? Min(walked, rel->tuples) : rel->rows;
	PathTarget	target = {.exprs = NIL};
	RelOptInfo	scan_rel = *rel;

	scan_rel.reltarget = rows_scan_target(rel, ix, spec, &target);
	sift_agg_scan_price(root, &scan_rel, ix, 0, spec->vqual, open, scan);
	*walks = walked >= 0;
	if (*walks)
		*scan = *open + heap_fetch_cost(rel, fed);
	if (can_walk)
		*scan += SIFT_OPEN_PART_OPS * cpu_operator_cost;
	return fed;
}

/* the plan of the rows over the index p->index, the cost of its scan and the rows that reach the heap of the winners */
static bool
rows_index_scan(AggPlan *p, uint32 k, Cost *scan, double *fed)
{
	Relation	irel;
	Cost		open;
	bool		ok,
				walks;

	if (!sift_agg_index_owned(p->index))
		return false;
	irel = index_open(p->index->indexoid, AccessShareLock);
	sift_agg_plan_index(p, irel);
	ok = sift_agg_rows_compile(p, k);
	index_close(irel, NoLock);
	if (ok)
		*fed = sift_agg_rows_index_price(p->root, p->rel, p->index, &p->spec, &open, scan, &walks);
	return ok;
}

/* the path of the best K rows of the one relation of the statement: over its own store when it is a sift_table, else over the cheapest of its indexes that serve it; NULL for none */
static Path *
rows_rel_path(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, uint32 k, bool from_store)
{
	const Oid	relid = planner_rt_fetch(rel->relid, root)->relid;
	Cost		scan;
	Path	   *best = NULL;

	const double limit = k - offset_rows(root->parse);

	if (k != SIFT_AGG_ROWS_ALL && k > sift_limit(agg_topk_k, SIFT_TOPK_MAX_K) && limit >= rel->rows && !root->parse->hasWindowFuncs)
		return NULL;

	if (sift_agg_rel_owned(relid, true))
	{
		AggPlan		p = {.root = root,.rel = rel,.out = out,.relid = relid,.score_ok = true,.batch_ok = true,.rows_from_store = from_store};

		return rows_table_scan(&p, relid, k, &scan) ? rows_path(&p, k, rel->rows, scan, rel->rows, NIL, 0, 0) : NULL;
	}
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		AggPlan		p = {.root = root,.rel = rel,.out = out,.relid = ix->indexoid,.index = ix,.score_ok = true,.batch_ok = true,.rows_from_store = from_store};
		double		fed;
		Path	   *path;

		if (!rows_index_scan(&p, k, &scan, &fed))
			continue;
		path = rows_path(&p, k, rel->rows, scan, fed, NIL, 0, 0);
		if (best == NULL || path->total_cost < best->total_cost)
			best = path;
	}
	return best;
}

static void
rebind_path_parent(Path *p, RelOptInfo *rel)
{
	while (p != NULL)
	{
		p->parent = rel;
		if (IsA(p, SortPath) || IsA(p, IncrementalSortPath))
			p = ((SortPath *) p)->subpath;
		else if (IsA(p, ProjectionPath))
			p = ((ProjectionPath *) p)->subpath;
		else
			break;
	}
}

Path *
sift_agg_rows_store_path(PlannerInfo *root, RelOptInfo *rel)
{
	const Query *q = root->parse;

	if (q->sortClause == NIL || q->hasTargetSRFs || q->rowMarks != NIL)
		return NULL;
	if (rel->reloptkind == RELOPT_JOINREL)
	{
		RelOptInfo	tmp = *rel;
		const Relids cut = sift_agg_join_cut_rels(root, rel);
		Path	   *best = NULL;

		if (q->hasWindowFuncs)
			return NULL;
		tmp.pathlist = NIL;
		tmp.cheapest_startup_path = tmp.cheapest_total_path = NULL;
		sift_agg_star_rows_paths(root, rel, &tmp, SIFT_AGG_ROWS_ALL, cut);
		sift_agg_join_rows_paths(root, rel, &tmp, SIFT_AGG_ROWS_ALL, cut);
		foreach_ptr(Path, p, tmp.pathlist)
			if (best == NULL || p->total_cost < best->total_cost)
				best = p;
		if (best != NULL)
			rebind_path_parent(best, rel);
		return best;
	}
	if (rel->reloptkind != RELOPT_BASEREL || !sift_agg_base_rel_ok(root, rel))
		return NULL;
	return rows_rel_path(root, rel, rel, SIFT_AGG_ROWS_ALL, true);
}

/* the rows of the best K of the rows of one table, or of a fact table joined to its dimensions, with every qual pushed to the scan: the rows go to a heap of the best K (agg/topn/rows.h); the
 * window totals over the whole set are computed by the node, from the rows of the join (the input of the window stage) */
void
sift_agg_add_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	const Query *q = root->parse;
	const uint32 k = sift_agg_rows_k_of(q);
	RelOptInfo *rel;
	Path	   *path;

	if (q->sortClause != NIL && q->limitCount != NULL && ((q->distinctClause != NIL && !q->hasDistinctOn) || q->setOperations != NULL))
	{
		sift_agg_arm_refused_by(SIFT_AGG_ARM_TOPN, AGG_REFUSE_TOPN_SHAPE, "the query has DISTINCT or a set operation");
		return;
	}
	if (k == 0 || q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->hasTargetSRFs || q->hasDistinctOn || q->setOperations != NULL || q->rowMarks != NIL)
		return;
	if (bms_membership(root->all_baserels) == BMS_MULTIPLE)
	{
		RelOptInfo *join = q->hasWindowFuncs ? find_join_rel(root, root->all_query_rels) : input_rel;

		if (join != NULL && join->reloptkind == RELOPT_JOINREL)
		{
			const Relids cut = sift_agg_join_cut_rels(root, output_rel);

			sift_agg_stage_target(root, UPPERREL_ORDERED, output_rel);
			sift_agg_star_rows_paths(root, join, output_rel, k, cut);
			sift_agg_join_rows_paths(root, join, output_rel, k, cut);
		}
		return;
	}
	rel = find_base_rel(root, bms_singleton_member(root->all_baserels));
	if (sift_agg_proj_sort_offered(rel))
		return;
	if (sift_agg_partitioned_rel_ok(root, rel))
	{
		if (q->hasWindowFuncs)
			return;
		sift_agg_stage_target(root, UPPERREL_ORDERED, output_rel);
		sift_agg_add_rows_partition_paths(root, rel, output_rel, k);
		return;
	}
	if (!sift_agg_base_rel_ok(root, rel))
		return;
	sift_agg_stage_target(root, UPPERREL_ORDERED, output_rel);
	if ((path = rows_rel_path(root, rel, output_rel, k, false)) != NULL)
		add_path(output_rel, path);
}
