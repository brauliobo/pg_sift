/*
 * agg/dim_keys.c - the plan of a dimension that probes its index by the constant keys of the fact table's filter or joins two dimensions (agg/dim_keys.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planmain.h"
#include "optimizer/planner.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/subselect.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/snapmgr.h"
#include "utils/typcache.h"

#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/dim_keys.h"
#include "agg/join/shape.h"
#include "agg/plan/int.h"
#include "agg/safety.h"
#include "bm25/planner/planner.h"
#include "core/compat.h"

/* fact.col = ANY (constant array) of the fact table's filter, col being the column attno: the equality of the type, so that what it keeps of the column is what a join on the column keeps */
static const ScalarArrayOpExpr *
fact_key_list(const RelOptInfo *fact, AttrNumber attno)
{
	foreach_node(RestrictInfo, ri, fact->baserestrictinfo)
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) ri->clause;
		const Var  *v;
		const Node *arr;

		if (!IsA(ri->clause, ScalarArrayOpExpr) || !sa->useOr || list_length(sa->args) != 2)
			continue;
		v = (const Var *) linitial(sa->args);
		arr = lsecond(sa->args);
		if (IsA(v, Var) && ((IsA(arr, Const) && !((const Const *) arr)->constisnull) ||
						   (IsA(arr, Param) && ((const Param *) arr)->paramkind == PARAM_EXTERN)) &&
			v->varno == fact->relid && v->varattno == attno && v->varlevelsup == 0 &&
			sa->opno == lookup_type_cache(v->vartype, TYPECACHE_EQ_OPR)->eq_opr && sa->inputcollid == v->varcollid)
			return sa;
	}
	return NULL;
}

/* a probe a key reads rows scattered over the pages of the table: a list of more than half of the distinct keys reads it whole through the index, and plans the index for nothing */
#define KEYED_MAX_FRACTION	0.5

/* the distinct values the statistics give the key: 0 when they have none */
static double
key_ndistinct(PlannerInfo *root, const Var *key, bool require_stats)
{
	VariableStatData vardata;
	bool		isdefault = true;
	double		ndistinct;

	examine_variable(root, (Node *) key, 0, &vardata);
	ndistinct = !require_stats || HeapTupleIsValid(vardata.statsTuple) ? get_variable_numdistinct(&vardata, &isdefault) : 0;
	ReleaseVariableStats(vardata);
	return isdefault ? 0 : ndistinct;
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

/* key = ANY (keys), keys an array of the key's type: the equality of the type, which the join of the key to the fact column is */
static RestrictInfo *
any_condition(PlannerInfo *root, const Var *key, Expr *keys)
{
	ScalarArrayOpExpr *cond = makeNode(ScalarArrayOpExpr);

	cond->opno = lookup_type_cache(key->vartype, TYPECACHE_EQ_OPR)->eq_opr;
	cond->opfuncid = get_opcode(cond->opno);
	cond->useOr = true;
	cond->inputcollid = key->varcollid;
	cond->args = list_make2(copyObject((Var *) key), keys);
	cond->location = -1;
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

/* the cheapest plan of rel without parameters that reads its index, with extra on top, when it costs less than best */
static Path *
cheapest_index_path(PlannerInfo *root, RelOptInfo *rel, Path *best, Cost extra)
{
	Path	   *found = best;
	Cost		cost = best->total_cost;

	create_index_paths(root, rel);
	foreach_ptr(Path, p, rel->pathlist)
		if (serial_plan(p) && (!serial_plan(found) || p->total_cost + extra < cost))
		{
			found = p;
			cost = p->total_cost + extra;
		}
	if (found != best)
	{
		found->startup_cost += extra;
		found->total_cost += extra;
	}
	return found;
}

static Path *
sampled_key_path(PlannerInfo *root, RelOptInfo *dim, Path *best, const Var *key, const ScalarArrayOpExpr *sa, RestrictInfo *cond, ArrayType *keys, int count)
{
	const Oid	relid = planner_rt_fetch(dim->relid, root)->relid;
	const double cutoff = dim->tuples / KEYED_TUPLE_COST;

	foreach_ptr(IndexOptInfo, ix, dim->indexlist)
	{
		if (!key_index(ix, key, sa))
			continue;
		const double entries = count == 0 || (ix->unique && ix->nkeycolumns == 1) ? count :
			sample_entries(relid, ix, sa, keys, cutoff);

		if (entries < cutoff)
		{
			Path	   *p = key_path(root, ix, cond, entries);

			if (p->total_cost < sift_agg_dim_cost(best))
				best = p;
		}
	}
	return best;
}

/*
 * a read of the whole table when it costs less than the index path best: add_path drops it for an index path of a cost the same within its fuzz and an order the node does
 * not use, which PostgreSQL 17 does whenever both scans are disabled (each pays disable_cost). Another best is a path the table needs, such as the scan that scores its rows
 * for sift.score()
 */
static Path *
whole_read(PlannerInfo *root, RelOptInfo *dim, Path *best)
{
	const RangeTblEntry *rte = planner_rt_fetch(dim->relid, root);
	Path	   *seq;

	if (!IsA(best, IndexPath) || dim->reloptkind != RELOPT_BASEREL || rte->rtekind != RTE_RELATION || rte->inh || rte->tablesample != NULL || dim->lateral_relids != NULL ||
		(rte->relkind != RELKIND_RELATION && rte->relkind != RELKIND_MATVIEW))
		return best;
	seq = create_seqscan_path(root, dim, NULL, 0);
	return compare_path_costs(seq, best, TOTAL_COST) < 0 ? seq : best;
}

/* a plan of the dimension no index read replaces: a BM25 scan, which answers a text query or scores the rows for sift.score() */
static bool
replaceable(Path *p)
{
	return !sift_bm25_scans_only(p);
}

/* a table of indexes of its own: the parent of partitions or of inheritance children has none that a scan reads (a partitioned index has no costs) */
static bool
indexed_table(PlannerInfo *root, const RelOptInfo *rel)
{
	return rel->reloptkind == RELOPT_BASEREL && rel->indexlist != NIL && planner_rt_fetch(rel->relid, root)->rtekind == RTE_RELATION && !planner_rt_fetch(rel->relid, root)->inh;
}

Path *
sift_agg_dim_path(PlannerInfo *root, const RelOptInfo *fact, RelOptInfo *dim, SiftAggJoinMode mode, int nkeys, const AttrNumber *probe_attno, const Var *const *key)
{
	Path	   *best = whole_read(root, dim, cheapest_serial(dim, dim->cheapest_total_path));
	List	   *conds = NIL;

	if (!replaceable(best) || !indexed_table(root, dim) ||
		(mode != SAGG_J_INNER_EQUI && mode != SAGG_J_LEFT_EQUI && mode != SAGG_J_SEMI_EQUI && mode != SAGG_J_ANTI_EQUI))
		return best;

	for (int k = 0; k < nkeys; k++)
	{
		const ScalarArrayOpExpr *sa = probe_attno[k] == 0 ? NULL : fact_key_list(fact, probe_attno[k]);
		RestrictInfo *cond = sa == NULL ? NULL : key_condition(root, sa, key[k]);

		if (cond == NULL)
			continue;
		if (IsA(lsecond(sa->args), Param))
		{
			conds = lappend(conds, cond);
			continue;
		}
		ArrayType  *keys = DatumGetArrayTypeP(lsecond_node(Const, sa->args)->constvalue);
		const int	count = ArrayGetNItems(ARR_NDIM(keys), ARR_DIMS(keys));
		const double ndistinct = key_ndistinct(root, key[k], true);

		if (ndistinct > 0 && count <= ndistinct * KEYED_MAX_FRACTION)
			conds = lappend(conds, cond);
		else if (ndistinct == 0 && enable_indexscan && dim->lateral_relids == NULL && agg_rel_security_ok(root, dim))
			best = sampled_key_path(root, dim, best, key[k], sa, cond, keys, count);
	}
	return conds == NIL ? best : cheapest_index_path(root, restricted_rel(root, dim, conds), best, 0);
}

/* a condition of the other table that its own query can take: no parameter, sub-select or placeholder of the statement, nothing volatile */
static bool
foreign_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param))
		return ((Param *) n)->paramkind != PARAM_EXTERN;
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar))
		return true;
	return expression_tree_walker(n, foreign_walker, ctx);
}

/* SELECT key FROM rel WHERE its conditions, as a query of its own: NULL when a condition reads something outside the table */
static Query *
keys_query(PlannerInfo *root, const RelOptInfo *rel, const Var *key)
{
	RangeTblEntry *rte = copyObject(planner_rt_fetch(rel->relid, root));
	Query	   *q = makeNode(Query);
	RangeTblRef *ref = makeNode(RangeTblRef);
	Var		   *col = makeVar(1, key->varattno, key->vartype, key->vartypmod, key->varcollid, 0);
	List	   *quals = NIL;

	if (rte->rtekind != RTE_RELATION || rte->inh || rte->securityQuals != NIL || rel->lateral_relids != NULL)
		return NULL;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		Node	   *c = (Node *) copyObject(ri->clause);

		if (foreign_walker(c, NULL) || contain_volatile_functions(c))
			return NULL;
		ChangeVarNodes(c, rel->relid, 1, 0);
		quals = lappend(quals, c);
	}
	q->rteperminfos = list_make1(copyObject(getRTEPermissionInfo(root->parse->rteperminfos, rte)));
	rte->perminfoindex = 1;
	ref->rtindex = 1;
	q->commandType = CMD_SELECT;
	q->canSetTag = true;
	q->rtable = list_make1(rte);
	q->jointree = makeFromExpr(list_make1(ref), quals == NIL ? NULL : (Node *) make_ands_explicit(quals));
	q->targetList = list_make1(makeTargetEntry((Expr *) col, 1, pstrdup("key"), false));
	return q;
}

/* the plan of dim by the keys of the relation from (its column from_key) when cheaper than best: its rows a share of the table, the read of the keys charged to it */
static Path *
keys_of_path(PlannerInfo *root, RelOptInfo *dim, const Var *key, const RelOptInfo *from, const Var *from_key, Path *best)
{
	const Oid	arr = get_array_type(key->vartype);
	const double ndistinct = key_ndistinct(root, key, false);
	Query	   *q;
	PlannerInfo *sub;
	Path	   *keys;
	RelOptInfo *rel;
	Path	   *p;

	if (!OidIsValid(arr) || from_key->vartype != key->vartype || from_key->varcollid != key->varcollid || from->rows > ndistinct * KEYED_MAX_FRACTION ||
		(q = keys_query(root, from, from_key)) == NULL)
		return best;
	sub = sift_subquery_planner(root->glob, q, root, "keys");
	keys = fetch_upper_rel(sub, UPPERREL_FINAL, NULL)->cheapest_total_path;
	rel = restricted_rel(root, dim, list_make1(any_condition(root, key, (Expr *) SS_make_initplan_output_param(root, arr, -1, key->varcollid))));
	rel->rows = clamp_row_est(Min(dim->rows, keys->rows * dim->rows / ndistinct));
	p = cheapest_index_path(root, rel, best, keys->total_cost);
	if (p != best)
		rel->subroot = sub;
	return p;
}

/* a dimension whose rows only the fact rows of one key match: an equality of one column of a table to a fact column */
static bool
keyed_dim(const SiftAggJoinShape *sh, const SiftAggJoinDim *jd)
{
	const Var  *v = sift_agg_plain_var(jd->probe[0]);

	return jd->nkeys == 1 && jd->kexpr[0] == NULL && !jd->lateral && bms_membership(jd->rels) == BMS_SINGLETON && jd->rel->reloptkind == RELOPT_BASEREL &&
		v != NULL && v->varno == sh->fact->relid;
}

/* the joins that keep only the dimension rows a fact row matches, and no fact row without one in an inner or semi join */
static bool
keys_shape(const SiftAggJoinShape *sh)
{
	if (sh->elem != NULL)
		return false;
	for (int d = 0; d < sh->nd; d++)
		if (sh->dim[d].mode != SAGG_J_INNER_EQUI && sh->dim[d].mode != SAGG_J_LEFT_EQUI && sh->dim[d].mode != SAGG_J_SEMI_EQUI && sh->dim[d].mode != SAGG_J_ANTI_EQUI)
			return false;
	return true;
}

/* the inner or semi joined dimension of the fewest rows on the fact column of dimension d, other than d: -1 when there is none */
static int
keys_source(const SiftAggJoinShape *sh, int d)
{
	const Var  *probe = sift_agg_plain_var(sh->dim[d].probe[0]);
	int			best = -1;

	for (int e = 0; e < sh->nd; e++)
	{
		const SiftAggJoinDim *je = &sh->dim[e];

		if (e != d && (je->mode == SAGG_J_INNER_EQUI || je->mode == SAGG_J_SEMI_EQUI) && keyed_dim(sh, je) &&
			sift_agg_plain_var(je->probe[0])->varattno == probe->varattno && (best < 0 || je->rel->rows < sh->dim[best].rel->rows))
			best = e;
	}
	return best;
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
sift_agg_dim_join_paths(PlannerInfo *root, RelOptInfo *joinrel, Path *a, Path *b, bool inner)
{
	List	   *paths = NIL;

	foreach_ptr(Path, p, joinrel->pathlist)
		if (p->param_info == NULL)
			paths = lappend(paths, p);
	if (!inner || !sift_nestloop_allowed(joinrel))
		return paths;
	return list_concat(paths, list_concat(nested_loops(root, joinrel, a, b), nested_loops(root, joinrel, b, a)));
}

void
sift_agg_dim_keys_join(PlannerInfo *root, SiftAggJoinShape *sh)
{
	if (!keys_shape(sh))
		return;
	for (int d = 0; d < sh->nd; d++)
	{
		SiftAggJoinDim *jd = &sh->dim[d];
		const int	e = keyed_dim(sh, jd) && jd->path->parent == jd->rel && replaceable(jd->path) && indexed_table(root, jd->rel) ? keys_source(sh, d) : -1;

		if (e >= 0)
			jd->path = keys_of_path(root, jd->rel, jd->key[0], sh->dim[e].rel, sh->dim[e].key[0], jd->path);
	}
}

/* the Param of the keys of the relation: the array of its last condition */
static Param *
keys_param(const RelOptInfo *rel)
{
	const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) ((const RestrictInfo *) llast(rel->baserestrictinfo))->clause;

	return castNode(Param, lsecond(sa->args));
}

void
sift_agg_dim_keys_plan(PlannerInfo *root, const List *dim_paths)
{
	foreach_ptr(Path, path, dim_paths)
	{
		RelOptInfo *rel = path->parent;
		PlannerInfo *sub = rel->subroot;

		if (rel->rtekind != RTE_RELATION || sub == NULL)
			continue;
		SS_make_initplan_from_plan(root, sub, create_plan(sub, fetch_upper_rel(sub, UPPERREL_FINAL, NULL)->cheapest_total_path), keys_param(rel));
		llast_node(SubPlan, root->init_plans)->subLinkType = ARRAY_SUBLINK;
	}
}
