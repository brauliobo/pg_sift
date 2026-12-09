/*
 * agg/join/push.c - the path and the node of Sift Join Key Aggregate (agg/join/push.h).
 */
/* check-memory: allow-allocs the arrays follow the statement and the values of the small side of the join, which the planner bounded */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/stratnum.h"
#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "common/int.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "miscadmin.h"
#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/selfuncs.h"
#include "utils/array.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/spccache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/plan_id.h"
#include "agg/int_bounds.h"
#include "agg/safety.h"
#include "agg/agg.h"
#include "agg/plan/int.h"
#include "agg/engine.h"
#include "agg/explain.h"
#include "agg/group/order.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/dim_keys.h"
#include "agg/join/join.h"
#include "agg/join/lookup.h"
#include "agg/settings.h"
#include "agg/join/push.h"
#include "agg/qual/qual.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/source_rel.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "agg/unique_key.h"
#include "agg/vexpr.h"
#include "col/am.h"
#include "col/col.h"
#include "core/store/ops.h"
#include "core/compat.h"
#include "core/cpu.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "port/pg_bitutils.h"
#include "table/dispatch.h"
#include "core/cmp.h"

#define PUSH_HASH_MIN_VALS 4096

/* Small-side key limit bounded by the memory a hash may take (work_mem * hash_mem_multiplier) */
static double
push_rows_max(void)
{
	const uint64 lim = sift_hash_budget() / (4 * sizeof(int64));

	return (double) Max(lim, UINT64CONST(1024));
}

typedef struct PushJoin
{
	RelOptInfo *fact;
	RelOptInfo *dim;
	Path	   *dim_path;		/* the plan the small side is read with */
	Var		   *dim_var;
	AttrNumber	fact_attno;
	Oid			opno;
	bool		semi;
	Relids		semi_rhs;		/* the relations under the EXISTS or IN of a semi join */
	double		rows;			/* of the join: the fact rows its keys keep, which reach the aggregates */
} PushJoin;

/* A join column the scan reads as integers: an integer, or a date (its days) */
static bool
key_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == DATEOID;
}

/* The operators of the equality of a join column: its btree family (an integer's holds the equalities of the other integers) */
static Oid
key_family(Oid t)
{
	return lookup_type_cache(t, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
}

static bool
plain_table(PlannerInfo *root, RelOptInfo *rel)
{
	const RangeTblEntry *rte;

	if (rel->reloptkind != RELOPT_BASEREL || rel->lateral_relids != NULL)
		return false;
	rte = planner_rt_fetch(rel->relid, root);
	return sift_agg_rte_stored(rte) && !rte->inh && rte->tablesample == NULL && agg_rel_security_ok(root, rel);
}

static bool
join_vars(const Var *a, const Var *b, PushJoin *j)
{
	const bool	fact_first = (Index) a->varno == j->fact->relid;
	const Var  *f = fact_first ? a : b,
			   *d = fact_first ? b : a;

	if ((Index) f->varno != j->fact->relid || (Index) d->varno != j->dim->relid || !key_type(f->vartype) || !key_type(d->vartype))
		return false;
	j->opno = get_opfamily_member(key_family(f->vartype), f->vartype, d->vartype, BTEqualStrategyNumber);
	j->fact_attno = f->varattno;
	j->dim_var = copyObject((Var *) d);
	return OidIsValid(j->opno);
}

static bool
class_joins(const EquivalenceClass *ec, const PushJoin *j)
{
	return !ec->ec_has_const && bms_is_member(j->fact->relid, ec->ec_relids) && bms_is_member(j->dim->relid, ec->ec_relids);
}

static bool
class_vars(const EquivalenceClass *ec, PushJoin *j)
{
	const Expr *a,
			   *b;

	if (ec->ec_has_volatile || list_length(ec->ec_members) != 2)
		return false;
	foreach_node(RestrictInfo, ri, ec->ec_sources)
		if (!IsA(ri->clause, OpExpr) || ((const OpExpr *) ri->clause)->opno >= FirstNormalObjectId)
			return false;
	a = ((EquivalenceMember *) linitial(ec->ec_members))->em_expr;
	b = ((EquivalenceMember *) lsecond(ec->ec_members))->em_expr;
	return IsA(a, Var) && IsA(b, Var) && list_member_oid(ec->ec_opfamilies, key_family(((const Var *) a)->vartype)) &&
		join_vars((const Var *) a, (const Var *) b, j);
}

static bool
equal_vars(const OpExpr *op, PushJoin *j)
{
	return IsA(op, OpExpr) && list_length(op->args) == 2 && op->opno < FirstNormalObjectId && IsA(linitial(op->args), Var) && IsA(lsecond(op->args), Var) &&
		get_op_opfamily_strategy(op->opno, key_family(exprType(linitial(op->args)))) == BTEqualStrategyNumber && join_vars(linitial(op->args), lsecond(op->args), j);
}

/* The join of the two relations is one clause, fact.col = dim.col over integers or dates, that the key of the scan decides: every other clause that holds a column of each (a class of an expression or a third column, an inequality, an OR) stays with PostgreSQL's join. The clause is the one equivalence class that holds both relations, or the one clause of the semi-join of an IN (sub-select) that no class holds */
static bool
find_join(PlannerInfo *root, PushJoin *j)
{
	const EquivalenceClass *joining = NULL;
	int			clauses = list_length(j->dim->joininfo);

	j->semi_rhs = root->join_info_list != NIL ? ((const SpecialJoinInfo *) linitial(root->join_info_list))->syn_righthand : NULL;
	j->semi = j->semi_rhs != NULL;
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		if (class_joins(ec, j))
		{
			joining = ec;
			clauses++;
		}
	if (clauses != 1 || list_length(j->fact->joininfo) != list_length(j->dim->joininfo))
		return false;
	if (joining == NULL)
		return j->semi && equal_vars((const OpExpr *) ((RestrictInfo *) linitial(j->dim->joininfo))->clause, j);
	return class_vars(joining, j);
}

/* Does the small side hold each value of the join column once (agg/unique_key.h) */
static bool
dim_unique(const PushJoin *j)
{
	return sift_agg_rel_unique_on(j->dim, 1, &(SiftAggKey) {.expr = (const Node *) j->dim_var,.opno = j->opno,.collid = j->dim_var->varcollid});
}

/* The small side of a semi join is the relation under the EXISTS or IN: the aggregates read the rows of the other one */
static bool
semi_inner(const PushJoin *j)
{
	return bms_is_member(j->dim->relid, j->semi_rhs);
}

/* The position (0-based) in the index of the column attno, -1 when it is not a key column */
static int
index_pos(const IndexOptInfo *ix, AttrNumber attno)
{
	for (int i = 0; i < ix->ncolumns; i++)
		if (ix->indexkeys[i] == attno)
			return i;
	return -1;
}

/* Is the fact a sift_table of format major 2 whose join column the scan reads as integers */
static bool
table_holds_join_column(PlannerInfo *root, const PushJoin *j)
{
	const Oid	relid = planner_rt_fetch(j->fact->relid, root)->relid;
	const SiftStoreOps *ops = sift_store_ops_for_oid(relid, true);

	return ops != NULL && ops->zone != NULL && ops->leaf_holds(relid, true, j->fact_attno, SAGG_C_I64);
}

/* The scan of the index ix of the fact (ix NULL: of the sift_table) that the statement's quals and aggregates compile to, and the join column as a column of the index the scan reads as integers */
static bool
compile_fact(PlannerInfo *root, const PushJoin *j, RelOptInfo *out, void *extra, IndexOptInfo *ix, int *int_col, SiftAggSpec *spec, List **scan_tlist)
{
	const SiftStoreOps *ops;

	if (ix == NULL)
	{
		*int_col = j->fact_attno - 1;
		return table_holds_join_column(root, j) && sift_agg_compile_fact(root, j->fact, out, NULL, extra, spec, scan_tlist);
	}
	if (!sift_agg_index_owned(ix))
		return false;
	*int_col = index_pos(ix, j->fact_attno);
	ops = sift_store_ops_for_oid(ix->indexoid, false);
	return *int_col >= 0 && ops != NULL && ops->zone != NULL && ops->leaf_holds(ix->indexoid, false, *int_col + 1, SAGG_C_I64) &&
		sift_agg_compile_fact(root, j->fact, out, ix, extra, spec, scan_tlist);
}

static ScalarArrayOpExpr *
key_template(const PushJoin *j, int int_col, Oid fact_type)
{
	ScalarArrayOpExpr *q = makeNode(ScalarArrayOpExpr);
	Oid			arrtype = get_array_type(j->dim_var->vartype);

	q->opno = j->opno;
	q->opfuncid = get_opcode(j->opno);
	q->useOr = true;
	q->inputcollid = InvalidOid;
	q->location = -1;
	q->args = list_make2(makeVar(INDEX_VAR, int_col + 1, fact_type, -1, InvalidOid, 0), makeNullConst(arrtype, -1, InvalidOid));
	return q;
}

static Plan *push_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_push_path_methods = {"Sift Join Key Aggregate", push_plan_path, NULL};

const CustomPathMethods *
sift_agg_push_methods(void)
{
	return &sift_agg_push_path_methods;
}

/* The scope of the index whose summary keeps the scan to the granules of the keys the statement binds the small side to: (ordinal, keys expression), NIL for none */
static List *
scope_route(PlannerInfo *root, const PushJoin *j, IndexOptInfo *ix)
{
	int			ord;
	Expr	   *key;

	const SiftStoreOps *ops = ix != NULL ? sift_store_ops_for_oid(ix->indexoid, false) : NULL;

	if (ops == NULL || ops->scope == NULL || ops->scope->route_key == NULL || !ops->scope->route_key(root, j->fact, j->dim, ix, j->fact_attno, j->dim_var->varattno, &ord, &key, NULL))
		return NIL;
	return list_make2(makeInteger(ord), copyObject(key));
}

/* the share of the fact the keys of the small side keep, when the parts of the index are sorted by the join column first (sift_agg_join_key_share) */
static void
key_prune(PlannerInfo *root, const PushJoin *j, const IndexOptInfo *ix, SiftAggSpec *spec)
{
	Oid			typid,
				collid;
	int32		typmod;
	Var		   *fvar;

	get_atttypetypmodcoll(planner_rt_fetch(j->fact->relid, root)->relid, j->fact_attno, &typid, &typmod, &collid);
	fvar = makeVar(j->fact->relid, j->fact_attno, typid, typmod, collid, 0);
	spec->key_share = sift_agg_join_key_share(root, j->fact, ix, fvar, j->dim, j->dim_var, &spec->key_runs);
}

static void
add_push_path(PlannerInfo *root, const PushJoin *j, RelOptInfo *out, void *extra, IndexOptInfo *ix)
{
	SiftAggSpec	spec;
	List	   *scan_tlist = NIL,
			   *group_exprs = NIL;
	int			int_col;
	CustomPath *cp;
	double		groups,
				need;
	Cost		open,
				scan,
				spill;
	const Path *dim_path = j->dim_path;
	List	   *having = (List *) ((GroupPathExtraData *) extra)->havingQual;

	if (!compile_fact(root, j, out, extra, ix, &int_col, &spec, &scan_tlist) || OidIsValid(spec.text_indexoid))
		return;
	group_exprs = sift_agg_group_exprs_of(root);
	groups = spec.nkeys == 0 ? 1.0 : estimate_num_groups(root, group_exprs, j->rows, NULL, NULL);
	if (ix != NULL)
	{
		key_prune(root, j, ix, &spec);
		sift_agg_agg_cost(root, j->fact, ix, &spec, groups, &open, &scan);
	}
	else
		sift_agg_table_spec_cost(root, j->fact, planner_rt_fetch(j->fact->relid, root)->relid, &spec, groups, &open, &scan);
	spill = sift_agg_group_spill_cost(&spec, groups, j->rows, &need);
	cp = (CustomPath *) sift_agg_make_path(out, &sift_agg_push_path_methods, dim_path->total_cost + open + spill,
		dim_path->total_cost + scan + spill + cpu_operator_cost * (dim_path->rows + 2.0 * j->fact->rows * (spec.key_runs > 0 ? spec.key_share : 1.0)) +
		sift_agg_aggs_row_cost(root, &spec) * j->rows,
		groups * (having == NIL ? 1.0 : sift_agg_quals_sel(root, having, 0)), NIL,
		list_make5(sift_agg_spec_pack(&spec), scan_tlist, having,
				   list_make3(key_template(j, int_col, get_atttype(planner_rt_fetch(j->fact->relid, root)->relid, j->fact_attno)), copyObject(j->dim_var),
							  makeBoolean(j->semi)),
				   scope_route(root, j, ix)),
		list_make1((Path *) dim_path));
	sift_agg_force_price(&cp->path);
	sift_agg_order_push_paths(root, out, cp);
	add_path(out, &cp->path);
}

bool
sift_agg_push_small_side(PlannerInfo *root, RelOptInfo *rel)
{
	return plain_table(root, rel) && rel->cheapest_total_path != NULL && rel->rows <= push_rows_max();
}


/* The scan of the fact a path probes once for each key of a join (a nested loop, under aggregation, sorts, projections, materialization, memoization and gathers): NULL for any other */
static const Path *
fact_probe(const Path *p, const RelOptInfo *fact, double *loops)
{
	for (;;)
		switch (nodeTag(p))
		{
			case T_AggPath:
				p = ((const AggPath *) p)->subpath;
				break;
			case T_GroupPath:
				p = ((const GroupPath *) p)->subpath;
				break;
			case T_GroupingSetsPath:
				p = ((const GroupingSetsPath *) p)->subpath;
				break;
			case T_SortPath:
				p = ((const SortPath *) p)->subpath;
				break;
			case T_IncrementalSortPath:
				p = ((const IncrementalSortPath *) p)->spath.subpath;
				break;
			case T_ProjectionPath:
				p = ((const ProjectionPath *) p)->subpath;
				break;
			case T_MaterialPath:
				p = ((const MaterialPath *) p)->subpath;
				break;
			case T_MemoizePath:
				p = ((const MemoizePath *) p)->subpath;
				break;
			case T_GatherPath:
				p = ((const GatherPath *) p)->subpath;
				break;
			case T_GatherMergePath:
				p = ((const GatherMergePath *) p)->subpath;
				break;
			case T_NestPath:
				{
					const JoinPath *join = (const JoinPath *) p;
					const Path *inner = join->innerjoinpath;

					if (IsA(inner, MemoizePath))
						inner = ((const MemoizePath *) inner)->subpath;
					*loops = join->outerjoinpath->rows;
					return (IsA(inner, IndexPath) || IsA(inner, BitmapHeapPath)) && inner->param_info != NULL && inner->parent == fact ? inner : NULL;
				}
			default:
				return NULL;
		}
}

/* The keys a query passes own this many times the mean rows of a key and no fewer than twice it: a statistics sample and a mild unevenness of a column are not skew */
#define PUSH_SKEW_FLOOR	2.0

double
sift_agg_skew_charge(PlannerInfo *root, RelOptInfo *fact, AttrNumber att, const RelOptInfo *small, double input_rows)
{
	if (small->rows > push_rows_max())
		return 1.0;
	return Min(Max(sift_agg_key_skew(root, fact, att) / PUSH_SKEW_FLOOR, 1.0), Max(fact->rows / Max(input_rows, 1.0), 1.0));
}

static Cost
btree_index_only_row_cost(const IndexOptInfo *index)
{
	Cost		page_cost;

	get_tablespace_page_costs(index->reltablespace, &page_cost, NULL);
	return cpu_index_tuple_cost + cpu_tuple_cost + index->pages / Max(index->tuples, 1.0) * page_cost;
}

void
sift_agg_charge_probes(const RelOptInfo *fact, double g, double *charged, RelOptInfo *out)
{
	const double step = g / *charged;

	if (step <= 1.0)
		return;
	foreach_ptr(Path, p, out->pathlist)
	{
		double		loops;
		const Path *probe = fact_probe(p, fact, &loops);

		if (probe == NULL)
			continue;
		if (probe->pathtype == T_IndexOnlyScan && fact->allvisfrac == 1.0 && ((const IndexPath *) probe)->indexinfo->relam == BTREE_AM_OID)
		{
			const IndexOptInfo *index = ((const IndexPath *) probe)->indexinfo;
			const double extra = (g - *charged) * loops * probe->rows * btree_index_only_row_cost(index);

			p->startup_cost += p->total_cost > 0 ? extra * (p->startup_cost / p->total_cost) : 0;
			p->total_cost += extra;
		}
		else
		{
			p->startup_cost *= step;
			p->total_cost *= step;
		}
	}
	*charged = g;
}

/*
 * The plans that probe the fact once for each key of the small side are priced by PostgreSQL for the mean rows of a key; a small side it has statistics of passes the keys its rows hold,
 * which own the skew of the column, so those plans cost that many times more, up to the rows the fact's own filters keep. One it guesses is charged by the star (sift_agg_lookup_keys_guess).
 */
static void
price_probes(PlannerInfo *root, const PushJoin *j, RelOptInfo *input_rel, RelOptInfo *out)
{
	double		charged = 1.0;

	if (sift_agg_lookup_keys_guess(root, j->fact, j->fact_attno, j->dim) > 1.0)
		return;
	sift_agg_charge_probes(j->fact, sift_agg_skew_charge(root, j->fact, j->fact_attno, j->dim, input_rel->rows), &charged, out);
}

/* True when n is now()/current_timestamp +/- bounded interval that stays strictly inside valid timestamptz range. */
static bool
safe_now_ts_op(PlannerInfo *root, const Node *n, TimestampTz *out)
{
	Oid			fid = InvalidOid;
	List	   *args = NIL;
	const Node *ts_arg = NULL;
	Node	   *iv_arg = NULL;
	TimestampTz now_ts;
	int64		iv_lo,
				iv_hi,
				lo,
				hi;
	const int64 margin = INT64CONST(3650) * USECS_PER_DAY;
	bool		ok = false,
				ts_ok = false;

	if (IsA(n, OpExpr))
		fid = get_opcode(((const OpExpr *) n)->opno), args = ((const OpExpr *) n)->args;
	else if (IsA(n, FuncExpr))
		fid = ((const FuncExpr *) n)->funcid, args = ((const FuncExpr *) n)->args;
	if (list_length(args) == 2 &&
		(fid == F_TIMESTAMPTZ_PL_INTERVAL || fid == F_TIMESTAMPTZ_MI_INTERVAL || fid == F_INTERVAL_PL_TIMESTAMPTZ))
	{
		ts_arg = fid == F_INTERVAL_PL_TIMESTAMPTZ ? lsecond(args) : linitial(args);
		iv_arg = fid == F_INTERVAL_PL_TIMESTAMPTZ ? linitial(args) : lsecond(args);
		while (ts_arg != NULL && IsA(ts_arg, RelabelType))
			ts_arg = (const Node *) ((const RelabelType *) ts_arg)->arg;
		if (ts_arg != NULL && IsA(ts_arg, FuncExpr))
		{
			const FuncExpr *f = (const FuncExpr *) ts_arg;

			ts_ok = f->args == NIL && (f->funcid == F_NOW || f->funcid == F_TRANSACTION_TIMESTAMP || f->funcid == F_STATEMENT_TIMESTAMP);
		}
		else if (ts_arg != NULL && IsA(ts_arg, SQLValueFunction))
			ts_ok = ((const SQLValueFunction *) ts_arg)->op == SVFOP_CURRENT_TIMESTAMP;
	}
	if (ts_ok && IsTransactionState() && !TIMESTAMP_NOT_FINITE((now_ts = GetCurrentTransactionStartTimestamp())) &&
		agg_interval_day_bounds(iv_arg, root->parse->rtable, list_make1(root->parse), &iv_lo, &iv_hi))
	{
		if (fid == F_TIMESTAMPTZ_MI_INTERVAL)
		{
			const int64 t = -iv_hi;

			iv_hi = -iv_lo;
			iv_lo = t;
		}
		ok = iv_lo >= -365000 && iv_hi <= 365000 &&
			!pg_add_s64_overflow(now_ts, iv_lo * USECS_PER_DAY, &lo) && !pg_sub_s64_overflow(lo, margin, &lo) &&
			!pg_add_s64_overflow(now_ts, iv_hi * USECS_PER_DAY, &hi) && !pg_add_s64_overflow(hi, margin, &hi) &&
			lo >= MIN_TIMESTAMP && hi < END_TIMESTAMP;
		if (ok)
			*out = now_ts;
	}
	return ok;
}

static Node *
strip_safe_now_mutator(Node *n, PlannerInfo *root)
{
	TimestampTz ts;

	if (n == NULL)
		return NULL;
	if (safe_now_ts_op(root, n, &ts))
	{
		int16		typlen;
		bool		typbyval;

		get_typlenbyval(TIMESTAMPTZOID, &typlen, &typbyval);
		return (Node *) makeConst(TIMESTAMPTZOID, -1, InvalidOid, typlen, TimestampTzGetDatum(ts), false, typbyval);
	}
	return expression_tree_mutator(n, strip_safe_now_mutator, root);
}

static bool
fact_rinfos_may_raise(PlannerInfo *root, const List *rinfos)
{
	bool		raises = false;

	foreach_node(RestrictInfo, ri, rinfos)
		if (!raises && !ri->pseudoconstant && agg_planned_qual_may_raise(root, (Node *) ri->clause) &&
			agg_planned_qual_may_raise(root, strip_safe_now_mutator((Node *) ri->clause, root)))
			raises = true;
	return raises;
}

void
sift_agg_join_push_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, void *extra)
{
	const Query *parse = root->parse;
	const int	a = bms_next_member(input_rel->relids, -1),
				b = bms_next_member(input_rel->relids, a);

	if (!sift_enable_agg || !parse->hasAggs || agg_query_has_rls(root) || parse->hasDistinctOn || parse->hasTargetSRFs || parse->hasWindowFuncs || parse->groupingSets != NIL ||
		bms_num_members(input_rel->relids) != 2 || out->reltarget == NULL ||
		(root->join_info_list != NIL && !(list_length(root->join_info_list) == 1 && ((SpecialJoinInfo *) linitial(root->join_info_list))->jointype == JOIN_SEMI)))
		return;
	for (int swap = 0; swap < 2; swap++)
	{
		PushJoin	j = {.fact = root->simple_rel_array[swap ? b : a],.dim = root->simple_rel_array[swap ? a : b],.rows = input_rel->rows};

		if (j.fact == NULL || j.dim == NULL || !plain_table(root, j.fact) || sift_agg_reads_other_score(root, j.fact->relid) || fact_rinfos_may_raise(root, j.fact->baserestrictinfo) || !sift_agg_push_small_side(root, j.dim) || !find_join(root, &j) || !(j.semi ? semi_inner(&j) : dim_unique(&j)))
			continue;
		j.dim_path = sift_agg_dim_path(root, j.fact, j.dim, j.semi ? SAGG_J_SEMI_EQUI : SAGG_J_INNER_EQUI, 1, &j.fact_attno, (const Var *const *) &j.dim_var);
		price_probes(root, &j, input_rel, out);
		add_push_path(root, &j, out, extra, NULL);
		foreach_ptr(IndexOptInfo, ix, j.fact->indexlist)
			add_push_path(root, &j, out, extra, ix);
	}
}

static Plan *
push_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	SiftAggSpec *spec = sift_agg_spec_unpack(linitial(best->custom_private), NULL);
	List	   *join = lfourth(best->custom_private);
	List	   *scope = list_nth(best->custom_private, 4);
	const Var  *dim_var = lsecond(join);
	const int	resno = sift_agg_child_resno(((Plan *) linitial(custom_plans))->targetlist, dim_var);

	SIFT_INVARIANT(resno != 0, "sift: the small side of the join does not give its join column");
	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->custom_private = list_make2(linitial(best->custom_private),
									list_make5(linitial(join), makeInteger(resno), makeInteger(dim_var->vartype), makeInteger(scope == NIL ? 0 : intVal(linitial(scope))),
											   makeBoolean(scope != NIL)));
	cs->custom_private = lappend(cs->custom_private, lthird(join));
	cs->custom_exprs = scope == NIL ? NIL : list_make1(lsecond(scope));
	sift_agg_spec_collect_params(spec, &cs->custom_exprs);
	cs->methods = &sift_agg_push_plan_methods;
	cs->scan.plan.qual = lthird(best->custom_private);
	root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->relid);
	return &cs->scan.plan;
}

/* ---------------------------------------------------------------------------
 * Execution
 * ------------------------------------------------------------------------- */

typedef struct PushState
{
	CustomScanState css;
	SiftAggSpec *spec;
	ScalarArrayOpExpr *key;
	int			resno;
	Oid			elemtype;
	int			scope_ord;		/* with scope_key: the scope whose summary routes the scan */
	ExprState  *scope_key;		/* the keys the statement binds the small side to, NULL when the scan is not routed */
	const SiftStoreOps *ops;
	const struct SiftScopeRouter *router;
	Relation	heap;
	Relation	index;
	MemoryContext gcx;
	SiftAggGroup *group;
	SiftAggOrder *order;		/* the groups sorted for the pathkeys of the path (agg/group/order.h) */
	SiftAggScanStats stats;
	int			nvalues;
	bool		ran;
	bool		semi;			/* the small side is that of a semi join, else a unique key of an inner join */
} PushState;

static void
push_begin(CustomScanState *node, EState *estate, int eflags)
{
	PushState  *st = (PushState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List	   *join = lsecond(cs->custom_private);

	st->spec = sift_agg_spec_unpack(linitial(cs->custom_private), estate->es_param_list_info);
	sift_agg_exec_begin(st->spec, &node->ss.ps);
	st->key = linitial(join);
	st->resno = intVal(lsecond(join));
	st->elemtype = (Oid) intVal(lthird(join));
	st->scope_ord = intVal(lfourth(join));
	st->semi = boolVal(lthird(cs->custom_private));
	if (boolVal(list_nth(join, 4)))
		st->scope_key = ExecInitExpr(linitial(cs->custom_exprs), &node->ss.ps);
	st->ops = sift_store_ops_require(st->spec->relid, st->spec->is_table);
	st->index = st->spec->is_table ? NULL : index_open(st->spec->relid, AccessShareLock);
	st->heap = table_open(st->spec->is_table ? st->spec->relid : st->index->rd_index->indrelid, AccessShareLock);
	if (!(eflags & EXEC_FLAG_EXPLAIN_ONLY))
		sift_agg_source_enter(st->spec->is_table ? st->heap : st->index, st->spec->is_table, estate->es_snapshot);
	foreach_ptr(Plan, child, cs->custom_plans)
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(child, estate, eflags));
}

static int64
value_of(Oid typid, Datum d)
{
	return typid == INT2OID ? (int64) DatumGetInt16(d) : typid == INT4OID || typid == DATEOID ? (int64) DatumGetInt32(d) : DatumGetInt64(d);
}

static Datum
datum_of(Oid typid, int64 v)
{
	return typid == INT2OID ? Int16GetDatum((int16) v) : typid == INT4OID || typid == DATEOID ? Int32GetDatum((int32) v) : Int64GetDatum(v);
}

/* The sorted distinct values of the join column of the small side (n of them, in cx) whatever the plan estimated: the values held are bounded by hash memory (work_mem * hash_mem_multiplier) */
static int64 *
small_side(PushState *st, MemoryContext cx, int *n)
{
	PlanState  *child = linitial(st->css.custom_ps);
	Size		cap = 256 * sizeof(int64);
	int64	   *v = MemoryContextAlloc(cx, cap);
	int			u = 0;

	*n = 0;
	for (;;)
	{
		TupleTableSlot *slot = ExecProcNode(child);
		bool		isnull;
		Datum		x;

		CHECK_FOR_INTERRUPTS();
		if (TupIsNull(slot))
			break;
		x = slot_getattr(slot, st->resno, &isnull);
		if (isnull)
			continue;
		if ((Size) (*n + 1) * sizeof(int64) > cap)
		{
			cap = sift_alloc_grow(cap, (Size) (*n + 1) * sizeof(int64), "the join keys of the small side of a push");
			sift_hash_budget_check(cap, "the join keys of the small side of a push", NULL);
			v = repalloc(v, cap);
		}
		v[(*n)++] = value_of(st->elemtype, x);
	}
	qsort(v, *n, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < *n; i++)
		if (u == 0 || v[i] != v[u - 1])
			v[u++] = v[i];
	*n = u;
	return v;
}

/* The values v[0 .. n - 1] as the array of the list among the keys of the scan of the fact */
static ArrayType *
values_array(const PushState *st, const int64 *v, int n)
{
	Datum	   *d = palloc(n * sizeof(Datum));
	int16		len;
	bool		byval;
	char		align;

	for (int i = 0; i < n; i++)
		d[i] = datum_of(st->elemtype, v[i]);
	get_typlenbyvalalign(st->elemtype, &len, &byval, &align);
	return construct_array(d, n, st->elemtype, len, byval, align);
}

/* The granules of the keys that the summary of the scope names; NULL when the scan is not routed, the keys are NULL, or the summary cannot route */
static const struct SiftScopeRouter *
scope_router(PushState *st, EState *estate)
{
	if (st->scope_key == NULL)
		return NULL;
	return sift_agg_scope_route_build(st->ops, st->index, InvalidOid, st->scope_ord, st->scope_key, st->css.ss.ps.ps_ExprContext, estate->es_snapshot, st->gcx);
}

/* One scan of the fact for the values of ids: each value is in one batch only, so the rows of the batches are the rows of the join */
static void
push_scan(PushState *st, EState *estate, MemoryContext cx, ArrayType *ids)
{
	ScalarArrayOpExpr *q = copyObject(st->key);
	List	   *quals = list_copy(st->spec->indexqual);
	IndexRuntimeKeyInfo *rtkeys = NULL;
	ScanKey		keys;
	int			nkeys,
				nrt = 0;

	lsecond(q->args) = makeConst(get_array_type(st->elemtype), -1, InvalidOid, -1, PointerGetDatum(ids), false, false);
	quals = lappend(quals, q);
	if (st->spec->is_table)
	{
		struct SiftStoreQuals *sq = st->ops->zone->compile_quals(st->heap, quals, st->spec->jsonqual, cx);

		st->ops->zone->bind_quals(st->heap, sq, st->css.ss.ps.ps_ExprContext);
		st->ops->zone->scan_table(st->spec, st->group, st->heap, sq, estate->es_snapshot, NULL, 0, &st->stats, NULL, NULL, NULL);
	}
	else
	{
		sift_agg_qual_scankeys(&st->css.ss.ps, st->spec->jsonqual, st->index, quals, 0, &keys, &nkeys, &rtkeys, &nrt);
		if (nrt > 0)
			ExecIndexEvalRuntimeKeys(st->css.ss.ps.ps_ExprContext, rtkeys, nrt);
		st->ops->zone->scan_run(st->spec, st->group, st->heap, st->index, keys, nkeys, estate->es_snapshot, NULL, 0, st->router, &st->stats, NULL, NULL, NULL);
	}
}

/* Stream large small-side key sets via an O(1) hash filter without materializing a huge PG ArrayType */
static void
push_scan_hash(PushState *st, EState *estate, MemoryContext cx, const int64 *v, int n)
{
	const Var  *fvar = (const Var *) linitial(st->key->args);
	const Oid	ftype = fvar->vartype;
	const uint64 cap = Min(pg_nextpower2_64(2 * (uint64) Max(n, 1)), UINT64CONST(1) << 31);
	SiftScopeWeights weights = {
		.col = {.attno = fvar->varattno,.typid = ftype},
		.byval = true,
		.mask = (uint32) (cap - 1),
	};
	SiftAggSpec spec = *st->spec;
	uint32		added = 0;

	weights.entries = MemoryContextAllocExtended(cx, (Size) cap * sizeof(*weights.entries), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	for (int i = 0; i < n; i++)
	{
		Datum		d;
		uint32		h;

		CHECK_FOR_INTERRUPTS();

		if (ftype == INT2OID && (v[i] < PG_INT16_MIN || v[i] > PG_INT16_MAX))
			continue;
		if ((ftype == INT4OID || ftype == DATEOID) && (v[i] < PG_INT32_MIN || v[i] > PG_INT32_MAX))
			continue;
		d = datum_of(ftype, v[i]);
		h = (uint32) sift_fmix64(d) & weights.mask;
		while (weights.entries[h].count != 0 && weights.entries[h].member != d)
			h = (h + 1) & weights.mask;
		if (weights.entries[h].count == 0)
		{
			weights.entries[h] = (SiftScopeMemberWeight) {d, 1};
			added++;
		}
	}
	if (added == 0)
		return;
	spec.scope_weights = &weights;
	if (spec.is_table)
	{
		struct SiftStoreQuals *sq = st->ops->zone->compile_quals(st->heap, spec.indexqual, spec.jsonqual, cx);

		st->ops->zone->bind_quals(st->heap, sq, st->css.ss.ps.ps_ExprContext);
		st->ops->zone->scan_table(&spec, st->group, st->heap, sq, estate->es_snapshot, NULL, 0, &st->stats, NULL, NULL, NULL);
	}
	else
	{
		IndexRuntimeKeyInfo *rtkeys = NULL;
		ScanKey		keys;
		int			nkeys,
					nrt = 0;

		sift_agg_qual_scankeys(&st->css.ss.ps, spec.jsonqual, st->index, spec.indexqual, 0, &keys, &nkeys, &rtkeys, &nrt);
		if (nrt > 0)
			ExecIndexEvalRuntimeKeys(st->css.ss.ps.ps_ExprContext, rtkeys, nrt);
		st->ops->zone->scan_run(&spec, st->group, st->heap, st->index, keys, nkeys, estate->es_snapshot, NULL, 0, st->router, &st->stats, NULL, NULL, NULL);
	}
}

static void
push_run(PushState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	TupleDesc	desc = st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	MemoryContext chunk_cx;
	const int	chunk = (int) Min((uint64) 65536, Max(sift_work_budget() / (4 * sizeof(Datum)), UINT64CONST(1024)));
	SiftMemTracker mt;
	int64	   *v;
	int			n;

	st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg push groups");
	st->ran = true;
	st->router = scope_router(st, estate);
	sift_mem_init(&mt, "agg_lookup", estate->es_query_cxt, true, SIFT_BUDGET_HASH_MEM, 1, 2);
	v = small_side(st, mt.root_cx, &n);
	sift_mem_assert_within(&mt);
	st->nvalues = n;
	st->group = sift_agg_group_new(st->spec, st->gcx, desc);
	chunk_cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg push chunk");
	MemoryContextSwitchTo(chunk_cx);
	if (n > PUSH_HASH_MIN_VALS && (st->spec->ext == NULL || !st->spec->ext->unnest))
		push_scan_hash(st, estate, chunk_cx, v, n);
	else
		for (int from = 0; from < n; from += chunk)
		{
			CHECK_FOR_INTERRUPTS();
			MemoryContextReset(chunk_cx);
			push_scan(st, estate, chunk_cx, values_array(st, v + from, Min(chunk, n - from)));
		}
	MemoryContextSwitchTo(estate->es_query_cxt);
	MemoryContextDelete(chunk_cx);
	sift_mem_end(&mt);
	sift_agg_group_finish(st->group);
	MemoryContextSwitchTo(old);
}

static bool
push_group_next(void *arg, TupleTableSlot *slot)
{
	return sift_agg_group_next(((PushState *) arg)->group, slot->tts_values, slot->tts_isnull);
}

static TupleTableSlot *
push_next(ScanState *ss)
{
	PushState  *st = (PushState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		push_run(st, ss->ps.state);
	if (st->spec->nord > 0 && st->order == NULL)
		st->order = sift_agg_order_run(st->gcx, st->spec, slot, NULL, push_group_next, st);
	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (st->order != NULL ? !sift_agg_order_next(st->order, slot) : !push_group_next(st, slot))
		return NULL;
	return ExecStoreVirtualTuple(slot);
}

static bool
push_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
push_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&node->ss, push_next, push_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
push_release(PushState *st)
{
	if (st->order != NULL)
		sift_agg_order_end(st->order);
	st->order = NULL;
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	st->group = NULL;
	st->gcx = NULL;
	st->router = NULL;
}

static void
push_end(CustomScanState *node)
{
	PushState  *st = (PushState *) node;

	push_release(st);
	foreach_ptr(PlanState, child, node->custom_ps)
		ExecEndNode(child);
	table_close(st->heap, AccessShareLock);
	if (st->index != NULL)
		index_close(st->index, AccessShareLock);
}

static void
push_rescan(CustomScanState *node)
{
	PushState  *st = (PushState *) node;

	push_release(st);
	sift_agg_exec_reset(st->spec);
	st->ran = false;
	st->nvalues = 0;
	st->stats = (SiftAggScanStats) {0};
	sift_cscan_rescan(node);
}

static void
push_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	PushState  *st = (PushState *) node;

	sift_agg_explain_index(es, RelationGetRelid(st->spec->is_table ? st->heap : st->index), st->spec->is_table);
	ExplainPropertyText("Join Key Filter", "Pushed into source scan", es);
	sift_agg_explain_join_names(node->custom_ps, st->semi ? SAGG_J_SEMI_EQUI : SAGG_J_INNER_EQUI, es);
	if (st->ran)
	{
		ExplainPropertyInteger("Join Key Values Pushed", NULL, st->nvalues, es);
		ExplainPropertyInteger("Join Key Filters", NULL, 1, es);
	}
	sift_agg_explain_groups(st->spec, st->order, 0, es);
	sift_agg_explain_lookup_reads(node->custom_ps, es);
	if (st->router != NULL)
	{
		int64		kept,
					total;

		st->ops->scope->router_counts(st->router, &kept, &total);
		ExplainPropertyInteger("Scope Granules Kept", NULL, kept, es);
		ExplainPropertyInteger("Scope Granules Total", NULL, total, es);
	}
	if (es->analyze && st->ran)
	{
		SiftAggExplainStats ex = {0};

		sift_agg_explain_scan_stats(&st->stats, &ex);
		sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
	}
}

static const CustomExecMethods push_exec_methods = {
	.CustomName = "Sift Join Key Aggregate",
	.BeginCustomScan = push_begin,
	.ExecCustomScan = push_exec,
	.EndCustomScan = push_end,
	.ReScanCustomScan = push_rescan,
	.ExplainCustomScan = push_explain,
};

SIFT_CSCAN_CREATE_STATE(push_create_state, PushState, push_exec_methods, NULL)

const CustomScanMethods sift_agg_push_plan_methods = {"Sift Join Key Aggregate", push_create_state};
