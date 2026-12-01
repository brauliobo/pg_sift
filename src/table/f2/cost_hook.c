/*
 * table/f2/cost_hook.c - the price of the rows an index path of a sift_table of Format 2.0 fetches (f2_cost_hook.h). It is added to the cost the access method of the index estimates, so that every
 * path built on the index (an index scan, a bitmap index scan, a parameterized scan of a nested loop) carries it when the planner compares it with the others, and none is thrown away as dearer than a
 * path it was priced too cheaply against.
 */
#include "postgres.h"

#include "access/amapi.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "nodes/pathnodes.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "col/f2/store/store.h"
#include "core/catalog.h"
#include "table/dispatch.h"
#include "table/f2/cost_hook.h"
#include "table/f2/tbl.h"

/* Before 19 the routine of an access method is a copy the caller owns; from 19 it is the one the server keeps */
static void
release_am_routine(const IndexAmRoutine *am)
{
#if PG_VERSION_NUM < 190000
	pfree((void *) am);
#endif
}

static bool
bounded_key_range(const IndexPath *path)
{
	const IndexOptInfo *index = path->indexinfo;
	bool		lower = false,
				upper = false;

	if (index->relam != BTREE_AM_OID || index->indexkeys[0] <= 0 || index->indpred != NIL || path->path.param_info != NULL)
		return false;
	foreach_node(IndexClause, clause, path->indexclauses)
	{
		if (clause->indexcol != 0 || clause->lossy)
			return false;
		foreach_node(RestrictInfo, qual, clause->indexquals)
		{
			int			strategy;

			if (!IsA(qual->clause, OpExpr))
				return false;
			strategy = get_op_opfamily_strategy(castNode(OpExpr, qual->clause)->opno, index->opfamily[0]);
			lower |= strategy >= BTEqualStrategyNumber && strategy <= BTGreaterStrategyNumber;
			upper |= strategy >= BTLessStrategyNumber && strategy <= BTEqualStrategyNumber;
		}
	}
	return lower && upper;
}

static bool
follows_storage_key(PlannerInfo *root, const IndexOptInfo *index)
{
	Relation	rel = table_open(planner_rt_fetch(index->rel->relid, root)->relid, NoLock);
	const SiftF2Store *store = sift_f2_store_open(rel);
	AttrNumber	key = store->nkey > 0 ? store->leaf_attno[store->key_cols[0]] : InvalidAttrNumber;
	bool		matches = key == index->indexkeys[0] && store->opfamily[key] == index->opfamily[0];

	table_close(rel, NoLock);
	return matches;
}

static Cost
fetch_cost(PlannerInfo *root, const IndexPath *path, double rows)
{
	double		row_us = SIFT_TBL_F2_FETCH_ROW_US;
	int			attrs = Max(1, list_length(path->path.pathtarget->exprs));
	double		cell_us = attrs * SIFT_TBL_F2_FETCH_ATTR_US;

	if (rows > 1 && cell_us < row_us && bounded_key_range(path) && follows_storage_key(root, path->indexinfo))
	{
		double		blocks = 1 + (rows - 1) / SIFT_TBL_ROWS_PER_VBLOCK;

		return (blocks * row_us + (rows - blocks) * cell_us) / SIFT_TBL_COST_UNIT_US;
	}
	return rows * row_us / SIFT_TBL_COST_UNIT_US;
}

static void
f2_index_costestimate(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages)
{
	IndexOptInfo *index = path->indexinfo;
	const IndexAmRoutine *am = GetIndexAmRoutineByAmId(index->relam, false);

	am->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, pages);
	if (path->path.pathtype != T_IndexOnlyScan)
		*total += fetch_cost(root, path, clamp_row_est(*selectivity * index->rel->tuples));
	release_am_routine(am);
}

static void
price_fetches(Oid relid, RelOptInfo *rel)
{
	ListCell   *lc;
	bool		is_f2;

	if (!sift_relid_is_sift_table(relid))
		return;
	is_f2 = sift_tbl_is_f2_oid(relid);
	foreach(lc, rel->indexlist)
	{
		IndexOptInfo *index = lfirst_node(IndexOptInfo, lc);

		if (index->relam == BRIN_AM_OID)
			rel->indexlist = foreach_delete_current(rel->indexlist, lc);
		else if (is_f2)
			index->amcostestimate = f2_index_costestimate;
	}
}

#if PG_VERSION_NUM < 190000
static get_relation_info_hook_type prev_info_hook;

static void
f2_get_relation_info(PlannerInfo *root, Oid relid, bool inhparent, RelOptInfo *rel)
{
	if (prev_info_hook)
		prev_info_hook(root, relid, inhparent, rel);
	price_fetches(relid, rel);
}

void
sift_tbl_f2_cost_hook_init(void)
{
	prev_info_hook = get_relation_info_hook;
	get_relation_info_hook = f2_get_relation_info;
}
#else
static build_simple_rel_hook_type prev_simple_rel_hook;

static void
f2_build_simple_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte)
{
	if (prev_simple_rel_hook)
		prev_simple_rel_hook(root, rel, rte);
	if (rte->rtekind == RTE_RELATION)
		price_fetches(rte->relid, rel);
}

void
sift_tbl_f2_cost_hook_init(void)
{
	prev_simple_rel_hook = build_simple_rel_hook;
	build_simple_rel_hook = f2_build_simple_rel;
}
#endif
