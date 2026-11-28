/*
 * agg/dim_keys.c - the plan of a dimension that probes its index by the constant keys of the fact table's filter or joins two dimensions (agg/dim_keys.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "nodes/makefuncs.h"
#include "optimizer/cost.h"
#include "optimizer/pathnode.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/snapmgr.h"
#include "utils/typcache.h"

#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/dim_keys.h"
#include "agg/safety.h"
#include "core/compat.h"

/* fact.col = ANY (constant array) of the fact table's filter, col being the column attno: the equality of the type, so that what it keeps of the column is what a join on the column keeps */
static const ScalarArrayOpExpr *
fact_key_list(const RelOptInfo *fact, AttrNumber attno)
{
	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) ri->clause;
		const Var  *v;
		const Const *c;

		if (!IsA(ri->clause, ScalarArrayOpExpr) || !sa->useOr || list_length(sa->args) != 2)
			continue;
		v = (const Var *) linitial(sa->args);
		c = (const Const *) lsecond(sa->args);
		if (IsA(v, Var) && IsA(c, Const) && !c->constisnull && v->varno == fact->relid && v->varattno == attno && v->varlevelsup == 0 &&
			sa->opno == lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr && sa->inputcollid == v->varcollid)
			return sa;
	}
	return NULL;
}

/* a probe a key reads rows scattered over the pages of the table: a list of more than half of the distinct keys reads it whole through the index, and plans the index for nothing */
#define KEYED_MAX_FRACTION	0.5

static bool
list_is_selective(PlannerInfo *root, const Var *key, const ScalarArrayOpExpr *sa)
{
	const ArrayType *keys = DatumGetArrayTypeP(((const Const *) lsecond(sa->args))->constvalue);
	VariableStatData vardata;
	bool		isdefault;
	double		ndistinct;

	examine_variable(root, (Node *) key, 0, &vardata);
	ndistinct = get_variable_numdistinct(&vardata, &isdefault);
	ReleaseVariableStats(vardata);
	return !isdefault && ArrayGetNItems(ARR_NDIM(keys), ARR_DIMS(keys)) <= ndistinct * KEYED_MAX_FRACTION;
}

/* key = ANY (the array of sa) as a condition of the dimension, when the key is of the column's type */
static RestrictInfo *
key_condition(PlannerInfo *root, const ScalarArrayOpExpr *sa, const Var *key)
{
	ScalarArrayOpExpr *cond;
	const Var  *col = (const Var *) linitial(sa->args);

	if (key->vartype != col->vartype || key->varcollid != col->varcollid)
		return NULL;
	cond = makeNode(ScalarArrayOpExpr);
	*cond = *sa;
	cond->args = list_make2(copyObject((Var *) key), lsecond(sa->args));
	return make_simple_restrictinfo(root, (Expr *) cond);
}

/* the relation as the planner left it, but for the conditions: its own plans are made again with them, and its indexes belong to it */
static RelOptInfo *
restricted_rel(PlannerInfo *root, const RelOptInfo *dim, List *conds)
{
	RelOptInfo *rel = makeNode(RelOptInfo);

	*rel = *dim;
	rel->pathlist = rel->ppilist = rel->partial_pathlist = rel->cheapest_parameterized_paths = NIL;
	rel->cheapest_startup_path = rel->cheapest_total_path = NULL;
	rel->baserestrictinfo = list_concat(list_copy(dim->baserestrictinfo), conds);
	rel->indexlist = NIL;
	foreach_ptr(IndexOptInfo, ix, dim->indexlist)
	{
		IndexOptInfo *own = makeNode(IndexOptInfo);

		*own = *ix;
		own->rel = rel;
		rel->indexlist = lappend(rel->indexlist, own);
	}
	set_baserel_size_estimates(root, rel);
	check_index_predicates(root, rel);
	return rel;
}

/* a plan the process of the scan runs alone: not a Gather of workers, which the node prices as a cold read of every page of the table */
static bool
serial_plan(const Path *p)
{
	return p->param_info == NULL && p->pathtype != T_Gather && p->pathtype != T_GatherMerge;
}

/* the cheapest plan of rel that the process of the scan runs alone, best if none is cheaper */
static Path *
cheapest_serial(const RelOptInfo *rel, Path *best)
{
	foreach_ptr(Path, p, rel->pathlist)
		if (serial_plan(p) && (!serial_plan(best) || p->total_cost < best->total_cost))
			best = p;
	return best;
}

/* CPU work per B-tree entry and heap row, in units of a sequentially read heap row. */
#define KEYED_TUPLE_COST 2.1
#define KEYED_SAMPLE_KEYS 16
#define KEYED_SAMPLE_ENTRIES 1024

/* Sample evenly spaced keys without statistics. Bound the planning work even when one key has many entries. */
static double
sample_entries(Oid relid, const IndexOptInfo *ix, const ScalarArrayOpExpr *sa, ArrayType *keys, double cutoff)
{
	Relation	heap = table_open(relid, NoLock);
	Relation	index = index_open(ix->indexoid, AccessShareLock);
	IndexScanDesc scan = sift_index_beginscan(heap, index, GetActiveSnapshot(), 1);
	TypeCacheEntry *type = lookup_type_cache(ARR_ELEMTYPE(keys), 0);
	Datum	   *values;
	bool	   *nulls;
	int			nkeys;
	double		entries = 0;

	deconstruct_array(keys, type->type_id, type->typlen, type->typbyval, type->typalign, &values, &nulls, &nkeys);
	const int samples = Min(nkeys, KEYED_SAMPLE_KEYS);
	const double limit = Min(KEYED_SAMPLE_ENTRIES, cutoff * samples / nkeys);

	for (int i = 0; i < samples && entries <= limit; i++)
	{
		const int k = ((2 * (int64) i + 1) * nkeys) / (2 * samples);
		ScanKeyData skey;

		if (nulls[k])
			continue;
		ScanKeyEntryInitialize(&skey, 0, 1, BTEqualStrategyNumber, type->type_id, sa->inputcollid, get_opcode(sa->opno), values[k]);
		index_rescan(scan, &skey, 1, NULL, 0);
		while (entries <= limit && index_getnext_tid(scan, ForwardScanDirection) != NULL)
			entries++;
	}
	index_endscan(scan);
	index_close(index, AccessShareLock);
	table_close(heap, NoLock);
	pfree(nulls);
	pfree(values);
	return entries > limit ? cutoff : entries * nkeys / samples;
}

static bool
key_index(const IndexOptInfo *ix, const Var *key, const ScalarArrayOpExpr *sa)
{
	return ix->relam == BTREE_AM_OID && !ix->hypothetical && (ix->indpred == NIL || ix->predOK) &&
		ix->indexkeys[0] == key->varattno && ix->indexcollations[0] == key->varcollid &&
		get_op_opfamily_strategy(sa->opno, ix->opfamily[0]) == BTEqualStrategyNumber;
}

static Path *
key_path(PlannerInfo *root, const IndexOptInfo *ix, RestrictInfo *cond, double entries)
{
	RelOptInfo *rel = makeNode(RelOptInfo);
	IndexOptInfo *index = makeNode(IndexOptInfo);
	IndexClause *clause = makeNode(IndexClause);
	IndexPath  *path;
	const double cold = sift_agg_cold_share(ix->rel->pages + ix->pages);

	*rel = *ix->rel;
	*index = *ix;
	index->rel = rel;
	index->indrestrictinfo = lappend(list_copy(ix->indrestrictinfo), cond);
	rel->baserestrictinfo = lappend(list_copy(rel->baserestrictinfo), cond);
	rel->rows = clamp_row_est(Min(rel->rows, entries));
	clause->rinfo = cond;
	clause->indexquals = list_make1(cond);
	path = create_index_path(root, index, list_make1(clause), NIL, NIL, NIL, ForwardScanDirection, false, NULL, 1.0, false);
	const Cost cpu = entries * (KEYED_TUPLE_COST * cpu_tuple_cost + rel->baserestrictcost.per_tuple);

	path->path.total_cost = path->path.startup_cost + cpu + cold * Max(path->path.total_cost - path->path.startup_cost - cpu, 0);
	return &path->path;
}

static Path *
analyzed_dim_path(PlannerInfo *root, const RelOptInfo *fact, RelOptInfo *dim, int nkeys, const AttrNumber *probe_attno, const Var *const *key, Path *best)
{
	List	   *conds = NIL;
	RelOptInfo *rel;

	for (int k = 0; k < nkeys; k++)
	{
		const ScalarArrayOpExpr *sa = probe_attno[k] == 0 ? NULL : fact_key_list(fact, probe_attno[k]);
		RestrictInfo *cond = sa != NULL && list_is_selective(root, key[k], sa) ? key_condition(root, sa, key[k]) : NULL;

		if (cond != NULL)
			conds = lappend(conds, cond);
	}
	if (conds == NIL)
		return best;
	rel = restricted_rel(root, dim, conds);
	create_index_paths(root, rel);
	return cheapest_serial(rel, best);
}

static Path *
unanalyzed_dim_path(PlannerInfo *root, const RelOptInfo *fact, RelOptInfo *dim, Oid relid, int nkeys, const AttrNumber *probe_attno, const Var *const *key, Path *best)
{

	for (int k = 0; k < nkeys; k++)
	{
		const ScalarArrayOpExpr *sa = probe_attno[k] == 0 ? NULL : fact_key_list(fact, probe_attno[k]);
		RestrictInfo *cond = sa == NULL ? NULL : key_condition(root, sa, key[k]);

		if (cond == NULL)
			continue;
		foreach_ptr(IndexOptInfo, ix, dim->indexlist)
		{
			const Cost budget = sift_v6_dim_cost(best);
			const double cutoff = dim->tuples / KEYED_TUPLE_COST;

			if (!key_index(ix, key[k], sa))
				continue;
			ArrayType *keys = DatumGetArrayTypeP(lsecond_node(Const, sa->args)->constvalue);
			const int count = ArrayGetNItems(ARR_NDIM(keys), ARR_DIMS(keys));
			const double entries = count == 0 || (ix->unique && ix->nkeycolumns == 1) ? count :
				sample_entries(relid, ix, sa, keys, cutoff);

			if (entries < cutoff)
			{
				Path	   *p = key_path(root, ix, cond, entries);

				if (p->total_cost < budget)
					best = p;
			}
		}
	}
	return best;
}

Path *
sift_v6_dim_path(PlannerInfo *root, const RelOptInfo *fact, RelOptInfo *dim, SiftV6JoinMode mode, int nkeys, const AttrNumber *probe_attno, const Var *const *key)
{
	Path	   *best = cheapest_serial(dim, dim->cheapest_total_path);

	if (dim->reloptkind != RELOPT_BASEREL || dim->indexlist == NIL || planner_rt_fetch(dim->relid, root)->rtekind != RTE_RELATION ||
		(mode != SV6J_INNER_EQUI && mode != SV6J_LEFT_EQUI && mode != SV6J_SEMI_EQUI && mode != SV6J_ANTI_EQUI))
		return best;

	/* A constant list on a join key is the only shape that can use a keyed dimension scan. */
	bool has_keys = false;

	for (int k = 0; k < nkeys && !has_keys; k++)
		has_keys = probe_attno[k] != 0 && fact_key_list(fact, probe_attno[k]) != NULL;
	if (!has_keys)
		return best;

	const Oid relid = planner_rt_fetch(dim->relid, root)->relid;
	Relation heap = table_open(relid, NoLock);
	const bool estimated = heap->rd_rel->reltuples >= 0;

	table_close(heap, NoLock);
	if (estimated)
		return analyzed_dim_path(root, fact, dim, nkeys, probe_attno, key, best);
	if (!enable_indexscan || dim->lateral_relids != NULL || !agg_rel_security_ok(root, dim))
		return best;
	return unanalyzed_dim_path(root, fact, dim, relid, nkeys, probe_attno, key, best);
}

/* the conditions of the inner join of outer and inner into joinrel: the equalities of the classes of the query that join them, and the clauses of either that the two decide */
static List *
join_restrictlist(PlannerInfo *root, const RelOptInfo *joinrel, RelOptInfo *outer, RelOptInfo *inner, SpecialJoinInfo *sj)
{
	List	   *clauses = generate_join_implied_equalities(root, joinrel->relids, outer->relids, inner, sj);

	foreach_node(RestrictInfo, ri, list_concat_copy(outer->joininfo, inner->joininfo))
		if (bms_is_subset(ri->required_relids, joinrel->relids))
			clauses = list_append_unique_ptr(clauses, ri);
	return clauses;
}

/* the nested loop of outer over inner: a plan that reads inner whole for each row of outer, or one that probes its index by the columns of outer */
static Path *
nested_loop(PlannerInfo *root, RelOptInfo *joinrel, Path *outer, Path *inner)
{
	SpecialJoinInfo sj;
	JoinPathExtraData extra = {0};
	JoinCostWorkspace ws;

	init_dummy_sjinfo(&sj, outer->parent->relids, inner->parent->relids);
	extra.sjinfo = &sj;
	extra.restrictlist = join_restrictlist(root, joinrel, outer->parent, inner->parent, &sj);
	sift_initial_cost_nestloop(root, &ws, joinrel, outer, inner, &extra);
	return (Path *) create_nestloop_path(root, joinrel, JOIN_INNER, &ws, &extra, outer, inner, extra.restrictlist, NIL, NULL);
}

/* the nested loops of outer over inner, and over each plan of the relation of inner that probes an index by columns of outer alone */
static List *
nested_loops(PlannerInfo *root, RelOptInfo *joinrel, Path *outer, Path *inner)
{
	List	   *joins = list_make1(nested_loop(root, joinrel, outer, inner));

	foreach_ptr(Path, p, inner->parent->pathlist)
		if (p->param_info != NULL && (IsA(p, IndexPath) || IsA(p, BitmapHeapPath)) && bms_is_subset(PATH_REQ_OUTER(p), outer->parent->relids))
			joins = lappend(joins, nested_loop(root, joinrel, outer, p));
	return joins;
}

List *
sift_v6_dim_join_paths(PlannerInfo *root, RelOptInfo *joinrel, Path *a, Path *b, bool inner)
{
	List	   *paths = NIL;

	foreach_ptr(Path, p, joinrel->pathlist)
		if (p->param_info == NULL)
			paths = lappend(paths, p);
	if (!inner || !sift_nestloop_allowed(joinrel))
		return paths;
	return list_concat(paths, list_concat(nested_loops(root, joinrel, a, b), nested_loops(root, joinrel, b, a)));
}
